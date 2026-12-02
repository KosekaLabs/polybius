//! The identifiers Polybius gives what must keep one name for good, whatever it is called or wherever it stands: twelve
//! lowercase letters and digits (`k3j9x0aq2m7b`), drawn at random (`random`) or made from what names it once and for all
//! (`made_from`). A workspace's folder and a channel's are named by one (see `layout`), and so is each task (see
//! `tasks`): unlike a number, such an identifier never reads as a count or a place in a list.

use sha2::{Digest, Sha256};

/// The characters an identifier is made of.
const CHARS: &[u8; 36] = b"abcdefghijklmnopqrstuvwxyz0123456789";
/// How many characters an identifier has.
const LENGTH: usize = 12;

/// A new identifier, drawn at random: never digits alone (drawn again in the rare case), so it never reads as a number.
pub fn random() -> String {
    loop {
        let mut bytes = [0_u8; LENGTH];
        if getrandom::fill(&mut bytes).is_err() {
            // (No randomness from the system: the moment and the process's number, hashed, are as unlikely to meet.)
            let seed = format!("{}:{}:{:?}", std::process::id(), crate::db::now(), std::time::Instant::now());
            bytes.copy_from_slice(&Sha256::digest(seed.as_bytes())[..LENGTH]);
        }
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

/// Whether `name` is such an identifier.
#[cfg(test)]
pub fn is_id(name: &str) -> bool {
    name.len() == LENGTH && name.bytes().all(|b| CHARS.contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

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
