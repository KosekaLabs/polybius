//! Secrets at rest: what Polybius keeps that must not be read from its database alone, the API keys of the model
//! providers first (see `providers`). Each is sealed with AES-256-GCM under one key of the installation's
//! (`Layout::secrets_key`, in Polybius's keys folder: 32 random bytes, mode 600, made the first time a secret is sealed),
//! with what it is for as its associated data (`provider:3`, say), so a sealed value copied to another row does not
//! open there. A sealed secret is `v1:` and the base64 of its nonce (12 random bytes), then its ciphertext and tag.
//!
//! The keys folder is never shown to an agent (its container holds none of it), and goes into the backups with the
//! other keys: a backup restored opens its secrets, a database copied alone does not. A secret is never sent back to a
//! browser: only its hint (`…a1b2`, see `hint`).

use std::path::Path;

use aes_gcm::{
    Aes256Gcm, Nonce,
    aead::{Aead, KeyInit, Payload},
};
use base64::{Engine, engine::general_purpose::STANDARD};

use crate::layout::Layout;

/// What a sealed secret starts with: the way it was sealed.
const VERSION: &str = "v1:";

/// The installation's key, made if it is not there yet.
fn key(layout: &Layout) -> Result<[u8; 32], String> {
    let path = layout.secrets_key();
    match std::fs::read(&path) {
        Ok(bytes) => bytes.try_into().map_err(|_| format!("{} is not a key of 32 bytes", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => make(&path),
        Err(e) => Err(format!("{} could not be read ({e})", path.display())),
    }
}

/// Makes the installation's key at `path` (only its owner may read it). Two made at once: the first one stays.
fn make(path: &Path) -> Result<[u8; 32], String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder).map_err(|e| format!("{} could not be made ({e})", folder.display()))?;
    }
    let mut key = [0u8; 32];
    getrandom::fill(&mut key).map_err(|_| "no randomness from the system".to_owned())?;
    let made = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path);
    match made {
        Ok(mut file) => {
            file.write_all(&key)
                .and_then(|()| file.sync_all())
                .map_err(|e| format!("{} could not be written ({e})", path.display()))?;
            Ok(key)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let bytes = std::fs::read(path).map_err(|e| format!("{} could not be read ({e})", path.display()))?;
            bytes.try_into().map_err(|_| format!("{} is not a key of 32 bytes", path.display()))
        }
        Err(e) => Err(format!("{} could not be made ({e})", path.display())),
    }
}

/// Seals `secret`, for what `purpose` names.
pub fn seal(layout: &Layout, purpose: &str, secret: &str) -> Result<String, String> {
    let key = key(layout)?;
    let mut nonce = [0u8; 12];
    getrandom::fill(&mut nonce).map_err(|_| "no randomness from the system".to_owned())?;
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|_| "the key is not a key".to_owned())?;
    let sealed = cipher
        .encrypt(Nonce::from_slice(&nonce), Payload { msg: secret.as_bytes(), aad: purpose.as_bytes() })
        .map_err(|_| "the secret could not be sealed".to_owned())?;
    let mut bytes = nonce.to_vec();
    bytes.extend_from_slice(&sealed);
    Ok(format!("{VERSION}{}", STANDARD.encode(bytes)))
}

/// Opens a secret sealed for what `purpose` names.
pub fn open(layout: &Layout, purpose: &str, sealed: &str) -> Result<String, String> {
    let encoded = sealed.strip_prefix(VERSION).ok_or("the secret was sealed in a way Polybius does not know")?;
    let bytes = STANDARD.decode(encoded).map_err(|_| "the sealed secret is damaged".to_owned())?;
    if bytes.len() < 12 + 16 {
        return Err("the sealed secret is damaged".into());
    }
    let (nonce, sealed) = bytes.split_at(12);
    let cipher = Aes256Gcm::new_from_slice(&key(layout)?).map_err(|_| "the key is not a key".to_owned())?;
    let opened = cipher
        .decrypt(Nonce::from_slice(nonce), Payload { msg: sealed, aad: purpose.as_bytes() })
        .map_err(|_| "the secret does not open with this installation's key".to_owned())?;
    String::from_utf8(opened).map_err(|_| "the secret is not text".to_owned())
}

/// What is shown of a secret: its last four characters (none for a short one).
pub fn hint(secret: &str) -> String {
    let chars: Vec<char> = secret.trim().chars().collect();
    if chars.len() < 12 {
        return "…".to_owned();
    }
    format!("…{}", chars[chars.len() - 4..].iter().collect::<String>())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(name: &str) -> (Layout, std::path::PathBuf) {
        let data = std::env::temp_dir().join(format!("polybius-secrets-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        (Layout::legacy(&data), data)
    }

    #[test]
    fn a_secret_seals_and_opens_only_for_its_purpose() {
        use std::os::unix::fs::PermissionsExt;
        let (layout, data) = layout("round");
        let secret = "sk-test-0123456789abcdef";
        let sealed = seal(&layout, "provider:1", secret).unwrap();
        assert!(sealed.starts_with("v1:") && !sealed.contains(secret) && !sealed.contains("abcdef"));
        // Each sealing has its own nonce.
        assert_ne!(sealed, seal(&layout, "provider:1", secret).unwrap());
        assert_eq!(open(&layout, "provider:1", &sealed).unwrap(), secret);
        // Not for another purpose, nor once damaged.
        assert!(open(&layout, "provider:2", &sealed).is_err());
        let mut damaged = sealed.clone();
        damaged.pop();
        damaged.push(if sealed.ends_with('A') { 'B' } else { 'A' });
        assert!(open(&layout, "provider:1", &damaged).is_err());
        assert!(open(&layout, "provider:1", "plain").is_err());
        // The key is the owner's alone, and another installation's does not open it.
        let mode = std::fs::metadata(layout.secrets_key()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let (other, other_data) = layout_other();
        assert!(open(&other, "provider:1", &sealed).is_err());
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&other_data);
    }

    fn layout_other() -> (Layout, std::path::PathBuf) {
        layout("other")
    }

    #[test]
    fn only_a_hint_of_a_secret_is_shown() {
        assert_eq!(hint("sk-ant-api03-abcdefghijklmnop-a1b2"), "…a1b2");
        assert_eq!(hint("short"), "…");
        assert_eq!(hint(""), "…");
    }
}
