use super::*;
use tokio::net::TcpListener;

async fn exchange(kind: ProxyType, response: &[u8]) -> io::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let proxy = Proxy {
        kind,
        host: "127.0.0.1".into(),
        port: listener.local_addr()?.port(),
    };
    let target = Endpoint {
        host: "node.invalid".into(),
        port: 2222,
    };
    let server = async {
        let (mut stream, _) = listener.accept().await.unwrap();
        let request = match kind {
            ProxyType::Socks5 => {
                let mut greeting = [0; 3];
                stream.read_exact(&mut greeting).await.unwrap();
                assert_eq!(greeting, [5, 1, 0]);
                stream.write_all(&[5, 0]).await.unwrap();
                &b"\x05\x01\x00\x03\x0cnode.invalid\x08\xae"[..]
            }
            ProxyType::Http => {
                b"CONNECT node.invalid:2222 HTTP/1.1\r\nHost: node.invalid:2222\r\n\r\n"
            }
        };
        let mut bytes = vec![0; request.len()];
        stream.read_exact(&mut bytes).await.unwrap();
        assert_eq!(bytes, request);
        stream.write_all(response).await.unwrap();
    };
    let client = async {
        let mut stream = connect(Some(&proxy), &target).await?;
        let mut banner = [0; 7];
        stream.read_exact(&mut banner).await?;
        assert_eq!(&banner, b"SSH-2.0");
        Ok(())
    };
    tokio::join!(server, client).1
}

#[tokio::test]
async fn tunnel_preserves_ssh_banner_after_proxy_headers() {
    exchange(
        ProxyType::Http,
        b"HTTP/1.1 200 OK\r\nVia: lab\r\n\r\nSSH-2.0",
    )
    .await
    .unwrap();
    exchange(ProxyType::Socks5, b"\x05\0\0\x03\x03lab\0\0SSH-2.0")
        .await
        .unwrap();
}

#[tokio::test]
async fn rejection_does_not_fall_back_or_echo_response_text() {
    let error = exchange(ProxyType::Http, b"HTTP/1.0 407 sensitive\r\n\r\n")
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("407") && !error.contains("sensitive"));
    let error = exchange(ProxyType::Socks5, &[5, 5, 0, 1])
        .await
        .unwrap_err();
    assert!(error.to_string().contains("code 5"));
    let error = exchange(ProxyType::Http, &[b'x'; 16384]).await.unwrap_err();
    assert!(error.to_string().contains("too large"));
}
