use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use ring::hmac;
use russh::client::Handler;
use russh::keys::{PrivateKey, ssh_key::private::Ed25519Keypair};
use russh::{ChannelId, server};

fn test_key(seed: u8) -> PrivateKey {
    Ed25519Keypair::from_seed(&[seed; 32]).into()
}

fn lookup(contents: &str, host: &str, port: u16) -> Result<HostKeys, String> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hosts");
    std::fs::write(&path, contents).unwrap();
    HostKeys::load(
        Some(&path),
        &Endpoint {
            host: host.into(),
            port,
        },
    )
}

#[test]
fn pins_are_scoped_to_endpoint_and_revocations_win() {
    let key = test_key(1).public_key().to_openssh().unwrap();
    let contents = format!("[login.example.invalid]:2222\t{key} comment\n");
    assert!(lookup(&contents, "login.example.invalid", 22).is_err());
    assert!(lookup(&contents, "dtn.example.invalid", 2222).is_err());
    assert!(lookup(&contents, "login.example.invalid", 2222).is_ok());

    let contents = format!("*.example.invalid,!dtn.example.invalid {key}\n");
    assert!(lookup(&contents, "login.example.invalid", 22).is_ok());
    assert!(lookup(&contents, "dtn.example.invalid", 22).is_err());
    let revoked = format!("{contents}@revoked * {key} different-comment\n");
    assert!(lookup(&revoked, "login.example.invalid", 22).is_err());
    assert!(
        lookup(
            &format!("@cert-authority * {key}"),
            "login.example.invalid",
            22
        )
        .is_err()
    );
}

#[tokio::test]
async fn hashed_host_rejects_a_changed_key() {
    let mut keys = spawn_blocking(|| {
        let salt = [17; 20];
        let mac = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, &salt);
        let hash = hmac::sign(&mac, b"[files.example.invalid]:2345");
        let public = test_key(2).public_key().to_openssh().unwrap();
        let contents = format!(
            "|1|{}|{} {public}",
            STANDARD.encode(salt),
            STANDARD.encode(hash.as_ref())
        );
        lookup(&contents, "files.example.invalid", 2345).unwrap()
    })
    .await
    .unwrap();
    assert!(
        keys.check_server_key(&test_key(2).public_key().clone().into())
            .await
            .unwrap()
    );
    assert!(
        !keys
            .check_server_key(&test_key(3).public_key().clone().into())
            .await
            .unwrap()
    );
}

#[derive(Default)]
struct Peer {
    received: usize,
    report_status: bool,
}

impl server::Handler for Peer {
    type Error = russh::Error;

    async fn auth_none(&mut self, _: &str) -> Result<server::Auth, Self::Error> {
        Ok(server::Auth::Accept)
    }

    async fn channel_open_session(
        &mut self,
        _: Channel<server::Msg>,
        reply: server::ChannelOpenHandle,
        _: &mut server::Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        _: Channel<server::Msg>,
        host: &str,
        port: u32,
        origin: &str,
        _: u32,
        reply: server::ChannelOpenHandle,
        _: &mut server::Session,
    ) -> Result<(), Self::Error> {
        if (host, port, origin) == ("compute7", 6006, "127.0.0.1") {
            reply.accept().await;
        }
        Ok(())
    }

    async fn exec_request(
        &mut self,
        id: ChannelId,
        command: &[u8],
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        if command.starts_with(b"exec squeue --me ") {
            session.channel_success(id)?;
            session.data(id, b"123_2|RUNNING|compute7|2026-12-14T20:00:24\n".to_vec())?;
            session.exit_status_request(id, 0)?;
            session.eof(id)?;
            return session.close(id);
        }
        self.received = 0;
        self.report_status = command == b"count";
        session.channel_success(id)
    }

    async fn data(
        &mut self,
        id: ChannelId,
        data: &[u8],
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        self.received += data.len();
        session.data(id, data.to_vec())
    }

    async fn channel_eof(
        &mut self,
        id: ChannelId,
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        session.extended_data(id, 1, self.received.to_string())?;
        session.eof(id)?;
        if self.report_status {
            session.exit_status_request(id, 17)?;
        }
        session.close(id)
    }
}

async fn connection_to_peer() -> Connection {
    let key = test_key(4);
    let public = key.public_key().to_openssh().unwrap();
    let keys = spawn_blocking(move || {
        lookup(&format!("local.invalid {public}"), "local.invalid", 22).unwrap()
    })
    .await
    .unwrap();
    let (client_io, server_io) = tokio::io::duplex(65536);
    let server = server::Config {
        keys: vec![key],
        window_size: 65536,
        ..Default::default()
    };
    let peer = tokio::spawn(server::run_stream(
        Arc::new(server),
        server_io,
        Peer::default(),
    ));
    let options = client::Config {
        preferred: keys.preferred(),
        channel_buffer_size: 2,
        ..Default::default()
    };
    let mut session = client::connect_stream(Arc::new(options), client_io, keys)
        .await
        .unwrap();
    let _server = peer.await.unwrap().unwrap();
    assert!(session.authenticate_none("tester").await.unwrap().success());
    Connection { session }
}

#[tokio::test]
async fn tunnel_checks_server_acceptance_relays_bytes_and_releases_port_on_close() {
    use crate::{api::Tunnel, tunnel::Tunnels};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };
    timeout(Duration::from_secs(5), async {
        let manager = Tunnels::default();
        let mut config = Config::default();
        config.permissions.tunnel = true;
        for port in [6007, 6006] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let result = manager
                .start(
                    connection_to_peer().await,
                    listener,
                    "123_2".into(),
                    None,
                    port,
                )
                .await;
            if port == 6007 {
                assert!(result.unwrap_err().contains("SSH forwarding"));
                assert_eq!(manager.active(), 0);
                continue;
            }
            let info = result.unwrap();
            assert_eq!(info["local_address"], address.to_string());
            assert_eq!(manager.list()[0]["node"], "compute7");
            let mut stream = TcpStream::connect(address).await.unwrap();
            stream.write_all(b"request").await.unwrap();
            let mut data = [0; 7];
            stream.read_exact(&mut data).await.unwrap();
            assert_eq!(&data, b"request");
            manager
                .manage(
                    &config,
                    Tunnel::Close {
                        id: info["id"].as_str().unwrap().to_owned(),
                    },
                )
                .await
                .unwrap();
            assert_eq!(manager.active(), 0);
            assert_eq!(stream.read(&mut data).await.unwrap(), 0);
            assert!(TcpStream::connect(address).await.is_err());
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn commands_drain_while_sending_and_require_exit_status() {
    timeout(Duration::from_secs(5), async {
        let connection = connection_to_peer().await;
        let input = vec![b'a'; 262144];
        let output = connection.run("count", Some(&input), 6).await.unwrap();
        assert_eq!(output.stdout, "aaaaaa");
        assert!(output.stdout_truncated);
        assert_eq!(output.stderr, "262144");
        assert!(!output.stderr_truncated);
        assert_eq!(output.exit_code, 17);
        let error = connection.run("missing", None, 0).await.unwrap_err();
        assert!(error.contains("without an exit status"));
        connection.close().await;
    })
    .await
    .unwrap();
}
