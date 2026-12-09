//! The diagnostics install identity: a random install id (UUID v4) and a
//! random 32-byte secret (hex), in `app_dir()/diag_identity.json`.
//!
//! Created at first consent (or the first manual report). The server stores
//! only the secret's SHA-256 (registered by the first report) and checks the
//! bearer secret on every request. Not an account: nothing in it identifies
//! the user or the PC. "Delete my data" and a `410` from the server
//! [`rotate`] it.
use std::path::{Path, PathBuf};

use anyhow::Context;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const IDENTITY_FILE: &str = "diag_identity.json";

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub install_id: String,
    pub install_secret: String,
}

/// Never prints the secret (logs and panics stay safe to share).
impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity").field("install_id", &self.install_id).field("install_secret", &"<redacted>").finish()
    }
}

impl Identity {
    /// A fresh random identity.
    pub fn generate() -> anyhow::Result<Identity> {
        let mut secret = [0u8; 32];
        getrandom::fill(&mut secret).map_err(|e| anyhow::anyhow!("random secret: {e}"))?;
        Ok(Identity { install_id: uuid::Uuid::new_v4().to_string(), install_secret: hex::encode(secret) })
    }

    /// Hex SHA-256 of the secret (`install_secret_hash`).
    pub fn secret_hash(&self) -> String {
        hex::encode(Sha256::digest(self.install_secret.as_bytes()))
    }
}

fn path(dir: &Path) -> PathBuf {
    dir.join(IDENTITY_FILE)
}

/// The stored identity, if any (an unreadable file counts as none).
pub fn load(dir: &Path) -> Option<Identity> {
    let text = std::fs::read_to_string(path(dir)).ok()?;
    serde_json::from_str::<Identity>(&text)
        .ok()
        .filter(|i| !i.install_id.is_empty() && !i.install_secret.is_empty())
}

/// The stored identity, creating one if there is none.
pub fn load_or_create(dir: &Path) -> anyhow::Result<Identity> {
    match load(dir) {
        Some(i) => Ok(i),
        None => rotate(dir),
    }
}

/// Replace the identity with a new random one.
pub fn rotate(dir: &Path) -> anyhow::Result<Identity> {
    let id = Identity::generate()?;
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let tmp = path(dir).with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&id)?).with_context(|| format!("write {}", tmp.display()))?;
    std::fs::rename(&tmp, path(dir)).context("store diagnostics identity")?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_is_random_persistent_and_rotates() {
        let dir = std::env::temp_dir().join(format!("cliplite identity {}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(load(&dir).is_none());
        let a = load_or_create(&dir).unwrap();
        assert_eq!(uuid::Uuid::parse_str(&a.install_id).unwrap().get_version_num(), 4);
        assert_eq!(a.install_secret.len(), 64, "32 bytes, hex");
        assert!(a.install_secret.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(load_or_create(&dir).unwrap(), a, "created once");
        let b = rotate(&dir).unwrap();
        assert_ne!(a.install_id, b.install_id);
        assert_ne!(a.install_secret, b.install_secret);
        assert_eq!(load(&dir), Some(b.clone()));
        // sha256("abc")
        let abc = Identity { install_id: "x".into(), install_secret: "abc".into() };
        assert_eq!(abc.secret_hash(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        // Debug output never shows the secret.
        let shown = format!("{b:?}");
        assert!(shown.contains(&b.install_id) && !shown.contains(&b.install_secret), "{shown}");
        std::fs::remove_dir_all(&dir).ok();
    }
}
