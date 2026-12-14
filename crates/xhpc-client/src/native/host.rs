use std::path::Path;

use ring::hmac;
use russh::client;
use russh::keys::ssh_key::known_hosts::{Entry, HostPatterns, Marker};
use russh::keys::{Algorithm, PublicKey, PublicKeyOrCertificate};
use xhpc_config::Endpoint;

pub(super) struct HostKeys(Vec<PublicKey>);

impl HostKeys {
    pub(super) fn load(path: Option<&Path>, endpoint: &Endpoint) -> Result<Self, String> {
        let default_path;
        let path = match path {
            Some(path) => path,
            None => {
                default_path = dirs::home_dir()
                    .ok_or("cannot locate the user's SSH directory")?
                    .join(".ssh/known_hosts");
                &default_path
            }
        };
        let contents = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read SSH known_hosts {}: {e}", path.display()))?;
        let mut host = endpoint.host.to_ascii_lowercase();
        if endpoint.port != 22 {
            host = format!("[{host}]:{}", endpoint.port);
        }
        let mut trusted = Vec::new();
        let mut revoked = Vec::new();
        for line in contents.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Ok(entry) = line.parse::<Entry>() else {
                // Unrelated entries can use unsupported key types. Never skip a revocation.
                if line.starts_with("@revoked") {
                    return Err("invalid revocation in SSH known_hosts".into());
                }
                continue;
            };
            if matches_host(entry.host_patterns(), &host) {
                match entry.marker() {
                    Some(Marker::Revoked) => revoked.push(PublicKey::from(entry)),
                    Some(Marker::CertAuthority) => continue,
                    None => trusted.push(PublicKey::from(entry)),
                }
            }
        }
        trusted.retain(|key| !revoked.iter().any(|bad| bad.key_data() == key.key_data()));
        if trusted.is_empty() {
            return Err(format!(
                "no trusted SSH host key for {host} in {}",
                path.display()
            ));
        }
        Ok(Self(trusted))
    }

    // A server can offer several host key types. Negotiate only types we can verify.
    pub(super) fn preferred(&self) -> russh::Preferred {
        let mut preferred = russh::Preferred::default();
        preferred.key.to_mut().retain(|algorithm| {
            self.0.iter().any(|key| {
                let trusted = key.algorithm();
                trusted == *algorithm
                    || (trusted.is_rsa() && matches!(algorithm, Algorithm::Rsa { .. }))
            })
        });
        preferred
    }
}

impl client::Handler for HostKeys {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        offered: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        Ok(
            matches!(offered, PublicKeyOrCertificate::PublicKey { key, .. }
            if self.0.iter().any(|known| known.key_data() == key.key_data())),
        )
    }
}

fn matches_host(patterns: &HostPatterns, host: &str) -> bool {
    match patterns {
        HostPatterns::HashedName { salt, hash } => {
            let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, salt);
            hmac::verify(&key, host.as_bytes(), hash).is_ok()
        }
        HostPatterns::Patterns(list) => {
            let mut positive = false;
            for pattern in list {
                let negated = pattern.strip_prefix('!');
                if wildcard(negated.unwrap_or(pattern).as_bytes(), host.as_bytes()) {
                    if negated.is_some() {
                        return false;
                    }
                    positive = true;
                }
            }
            positive
        }
    }
}

// OpenSSH recognizes only '*' and '?'. In particular, [host]:port has literal brackets.
fn wildcard(mut pattern: &[u8], mut host: &[u8]) -> bool {
    let mut star = None;
    while let Some((ch, rest)) = host.split_first() {
        match pattern.split_first() {
            Some((b'*', tail)) => {
                pattern = tail;
                star = Some((tail, host));
            }
            Some((p, tail)) if *p == b'?' || p.eq_ignore_ascii_case(ch) => {
                pattern = tail;
                host = rest;
            }
            _ => {
                let Some((tail, [_, remaining @ ..])) = star else {
                    return false;
                };
                pattern = tail;
                host = remaining;
                star = Some((tail, remaining));
            }
        }
    }
    pattern.iter().all(|p| *p == b'*')
}
