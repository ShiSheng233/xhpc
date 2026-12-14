use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use russh::client::AuthResult;
use russh::keys::agent::{AgentIdentity, client::AgentClient};
use russh::keys::{self, HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKey};
use russh::{MethodKind, MethodSet};
use tokio::task::spawn_blocking;
use tokio::time::timeout;
use xhpc_config::Config;

use super::Session;

// An explicit identity restricts agent offers just as IdentitiesOnly does in OpenSSH.
// Even encrypted OpenSSH private keys contain a readable public key.
fn identity(path: &Path) -> (Option<PublicKey>, Option<PrivateKey>) {
    if let Some(key) = PrivateKey::read_openssh_file(path)
        .ok()
        .or_else(|| keys::load_secret_key(path, None).ok())
    {
        return (
            Some(key.public_key().clone()),
            (!key.is_encrypted()).then_some(key),
        );
    }
    let public = keys::load_public_key(path).ok().or_else(|| {
        let mut sidecar = path.as_os_str().to_os_string();
        sidecar.push(".pub");
        keys::load_public_key(sidecar).ok()
    });
    (public, None)
}

async fn signature_hash(session: &Session, key: &PublicKey) -> Result<Option<HashAlg>, String> {
    if !key.algorithm().is_rsa() {
        return Ok(None);
    }
    session
        .best_supported_rsa_hash()
        .await
        .map(|choice| choice.unwrap_or(Some(HashAlg::Sha256)))
        .map_err(|_| "SSH signature negotiation failed".into())
}

fn accepted(result: AuthResult, methods: &mut MethodSet) -> bool {
    match result {
        AuthResult::Success => true,
        AuthResult::Failure {
            remaining_methods, ..
        } => {
            *methods = remaining_methods;
            false
        }
    }
}

pub(super) async fn authenticate(session: &mut Session, config: Config) -> Result<(), String> {
    let (config, user, selected) = spawn_blocking(move || {
        let user = crate::ssh::username(&config);
        let selected = config.auth.identity_file.as_deref().map(identity);
        (config, user, selected)
    })
    .await
    .map_err(|_| "cannot load SSH identity")?;
    let user = user?;
    let mut methods = MethodSet::client_supported();
    let mut offered = HashSet::new();

    let discover = async {
        #[cfg(unix)]
        let mut agent = AgentClient::connect_env().await.ok()?;
        #[cfg(windows)]
        let mut agent = {
            let pipe = std::env::var("SSH_AUTH_SOCK")
                .ok()
                .filter(|p| p.starts_with(r"\\.\pipe\"))
                .unwrap_or_else(|| r"\\.\pipe\openssh-ssh-agent".into());
            AgentClient::connect_named_pipe(pipe).await.ok()?
        };
        if let Some(binding) = session.agent_session_binding() {
            // Older agents do not support session-bind and can still sign ordinary keys.
            let _ = agent.bind_session(binding, false).await;
        }
        let identities = agent.request_identities().await.ok()?;
        Some((agent, identities))
    };
    if let Ok(Some((mut agent, identities))) = timeout(Duration::from_secs(3), discover).await {
        for identity in identities {
            if !methods.contains(&MethodKind::PublicKey) {
                break;
            }
            let key = identity.public_key();
            if let Some((selected, _)) = &selected
                && selected
                    .as_ref()
                    .is_none_or(|k| k.key_data() != key.key_data())
            {
                continue;
            }
            let hash = signature_hash(session, &key).await?;
            let result = match identity {
                AgentIdentity::PublicKey { key, .. } => {
                    let fingerprint = key.fingerprint(HashAlg::Sha256);
                    if offered.contains(&fingerprint) {
                        continue;
                    }
                    let result = session
                        .authenticate_publickey_with(&user, key, hash, &mut agent)
                        .await;
                    // A signer error is local. A matching key on disk may still be usable.
                    if result.is_ok() {
                        offered.insert(fingerprint);
                    }
                    result
                }
                AgentIdentity::Certificate { certificate, .. } => {
                    session
                        .authenticate_certificate_with(&user, certificate, hash, &mut agent)
                        .await
                }
            };
            if result.is_ok_and(|result| accepted(result, &mut methods)) {
                return Ok(());
            }
        }
    }

    if methods.contains(&MethodKind::PublicKey) {
        let keys: Vec<PrivateKey> = match selected {
            Some((_, key)) => key.into_iter().collect(),
            None => spawn_blocking(|| {
                let Some(home) = dirs::home_dir() else {
                    return Vec::new();
                };
                let dir = home.join(".ssh");
                ["id_ed25519", "id_ecdsa", "id_rsa"]
                    .into_iter()
                    .filter_map(|name| keys::load_secret_key(dir.join(name), None).ok())
                    .collect()
            })
            .await
            .map_err(|_| "cannot load default SSH keys")?,
        };
        for key in keys {
            if !offered.insert(key.public_key().fingerprint(HashAlg::Sha256)) {
                continue;
            }
            let hash = signature_hash(session, key.public_key()).await?;
            let key = PrivateKeyWithHashAlg::new(Arc::new(key), hash);
            let result = session
                .authenticate_publickey(&user, key)
                .await
                .map_err(|_| "SSH public key authentication failed")?;
            if accepted(result, &mut methods) {
                return Ok(());
            }
            if !methods.contains(&MethodKind::PublicKey) {
                break;
            }
        }
    }

    if methods.contains(&MethodKind::Password)
        && let Some(password) = spawn_blocking(move || crate::ssh::password(&config))
            .await
            .map_err(|_| "cannot load SSH credentials")??
    {
        let reply = session
            .authenticate_password(user, password)
            .await
            .map_err(|_| "SSH password authentication failed")?;
        if reply.success() {
            return Ok(());
        }
    }
    Err(
        "SSH authentication failed (check your SSH agent, identity file or saved credentials)"
            .into(),
    )
}
