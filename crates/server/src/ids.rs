//! The identifiers Polybius gives what must keep one name for good, whatever it is called or wherever it stands: twelve
//! lowercase letters and digits (`k3j9x0aq2m7b`), drawn at random (`random`) or made from what names it once and for all
//! (`made_from`). A workspace's folder and a channel's are named by one (see `layout`), and so is each task (see
//! `tasks`): unlike a number, such an identifier never reads as a count or a place in a list.
//!
//! Bytes written in hexadecimal are here too (`hex`, `sha256_hex`, `random_hex`): the one way Polybius writes a
//! fingerprint, a checksum or a name drawn at random in hexadecimal.

use sha2::{Digest, Sha256};

/// The characters an identifier is made of.
const CHARS: &[u8; 36] = b"abcdefghijklmnopqrstuvwxyz0123456789";
/// How many characters an identifier has.
const LENGTH: usize = 12;

/// A new identifier, drawn at random: never digits alone (drawn again in the rare case), so it never reads as a number.
pub fn random() -> String {
    loop {
        let mut bytes = [0_u8; LENGTH];
        drawn(&mut bytes);
        let id = of_bytes(&bytes);
        if id.bytes().any(|b| b.is_ascii_lowercase()) {
            return id;
        }
    }
}

/// The identifier made from `seed` (the same each time, another for another seed): for what is already named once and
/// for all by something else, so that nothing needs to keep it.
pub fn made_from(seed: &str) -> String {
    of_bytes(&Sha256::digest(seed.as_bytes())[..LENGTH])
}

/// Twelve bytes as an identifier.
fn of_bytes(bytes: &[u8]) -> String {
    bytes.iter().map(|b| char::from(CHARS[usize::from(*b) % CHARS.len()])).collect()
}

/// Fills `bytes` at random.
fn drawn(bytes: &mut [u8]) {
    if getrandom::fill(bytes).is_err() {
        // (No randomness from the system: the moment and the process's number, hashed, are as unlikely to meet.)
        let seed = format!("{}:{}:{:?}", std::process::id(), crate::db::now(), std::time::Instant::now());
        let digest = Sha256::digest(seed.as_bytes());
        bytes.iter_mut().zip(digest.iter().cycle()).for_each(|(byte, d)| *byte = *d);
    }
}

/// Bytes in hexadecimal: two lowercase digits each, nothing between (`0a1b…`).
pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(char::from(DIGITS[usize::from(b >> 4)]));
        out.push(char::from(DIGITS[usize::from(b & 0x0f)]));
    }
    out
}

/// The SHA-256 of `data`, in hexadecimal (see `hex`).
pub fn sha256_hex(data: impl AsRef<[u8]>) -> String {
    hex(&Sha256::digest(data))
}

/// `n` bytes drawn at random, in hexadecimal (see `hex`): a name no one else uses at the same time. Never for a secret,
/// which needs the system's randomness or none (this falls back on the moment when the system gives none).
pub fn random_hex(n: usize) -> String {
    let mut bytes = vec![0_u8; n];
    drawn(&mut bytes);
    hex(&bytes)
}

/// Whether `name` is such an identifier.
#[cfg(test)]
pub fn is_id(name: &str) -> bool {
    name.len() == LENGTH && name.bytes().all(|b| CHARS.contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_in_hexadecimal() {
        assert_eq!(hex(&[0x00, 0x0a, 0xff, 0x7f, 0x80]), "000aff7f80");
        assert_eq!(hex(&[]), "");
        let every: Vec<u8> = (0..=255).collect();
        let expected: String = every.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex(&every), expected);
        assert_eq!(sha256_hex(""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(sha256_hex(b"abc"), sha256_hex("abc"));
        let drawn = random_hex(12);
        assert!(drawn.len() == 24 && drawn.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        assert_ne!(random_hex(12), drawn);
    }

    #[test]
    fn identifiers_are_drawn_anew_or_made_the_same_each_time() {
        assert_ne!(random(), random());
        assert_eq!(made_from("polybius channel 7"), made_from("polybius channel 7"));
        assert_ne!(made_from("polybius channel 7"), made_from("polybius channel 8"));
        for name in [random(), made_from("anything")] {
            assert!(is_id(&name), "{name}");
        }
        assert!((0..1000).map(|_| random()).all(|id| id.parse::<u64>().is_err()), "a drawn identifier is never a number");
        for name in ["design", "acme-labs", "ABCDEFGHIJKL", "abcdefghijk", "abcdefghijk-", "42"] {
            assert!(!is_id(name), "{name}");
        }
    }
}
