//! The identifiers Polybius gives what must keep one name for good, whatever it is called or wherever it stands: twelve
//! lowercase letters and digits (`k3j9x0aq2m7b`), drawn at random (`random`) or made from what names it once and for all
//! (`made_from`). A workspace's folder and a channel's are named by one (see `layout`), and so is each task (see
//! `tasks`): unlike a number, such an identifier never reads as a count or a place in a list.
//!
//! Bytes written in hexadecimal are here too (`hex`, `sha256_hex`, `random_hex`): the one way Polybius writes a
//! fingerprint, a checksum or a name drawn at random in hexadecimal.

use polybius_protocol::Id;
use sha2::{Digest, Sha256};

/// A new identifier, drawn at random (see `Id::drawn`).
pub fn new() -> Id {
    Id::drawn(|| {
        let mut bytes = [0_u8; Id::LENGTH];
        drawn(&mut bytes);
        bytes
    })
}

/// A new identifier, drawn at random, as text: never digits alone, so it never reads as a number.
pub fn random() -> String {
    new().to_string()
}

/// The message (or, as `Kind::Message` says, the thread or the request) the tests' workspaces number `n`: the
/// identifier made from that number, as an old message's (see `Id::of_number`). The one helper every test names a
/// message of its fixtures by.
#[cfg(test)]
pub fn m(n: i64) -> Id {
    Id::of_number(polybius_protocol::Kind::Message, n)
}

/// The channel the tests number `n` (see `m`).
#[cfg(test)]
pub fn c(n: i64) -> Id {
    Id::of_number(polybius_protocol::Kind::Channel, n)
}

/// The file the tests number `n` (see `m`).
#[cfg(test)]
pub fn f(n: i64) -> Id {
    Id::of_number(polybius_protocol::Kind::Attachment, n)
}

/// The party (a person or an agent) the tests number `n` (see `m`).
#[cfg(test)]
pub fn u(n: i64) -> Id {
    Id::of_number(polybius_protocol::Kind::User, n)
}

/// The model provider the tests number `n` (see `m`).
#[cfg(test)]
pub fn provider(n: i64) -> Id {
    Id::of_number(polybius_protocol::Kind::Provider, n)
}

/// The device the tests number `n` (see `m`).
#[cfg(test)]
pub fn device(n: i64) -> Id {
    Id::of_number(polybius_protocol::Kind::Device, n)
}

/// The memory the tests number `n` (see `m`).
#[cfg(test)]
pub fn memory(n: i64) -> Id {
    Id::of_number(polybius_protocol::Kind::Memory, n)
}

/// The terminal the tests number `n` (see `m`).
#[cfg(test)]
pub fn terminal(n: i64) -> Id {
    Id::of_number(polybius_protocol::Kind::Terminal, n)
}

/// The workspace the tests number `n` (see `m`): an installation's first is `w(1)`.
#[cfg(test)]
pub fn w(n: i64) -> Id {
    Id::of_number(polybius_protocol::Kind::Workspace, n)
}

/// Two identifiers in a fixed order that means nothing (their text's): to break a tie between records alike in all
/// that orders them (two made in the same millisecond), the same way each time. Never an order of their own: an
/// identifier is not a count.
pub fn fixed_order(a: &Id, b: &Id) -> std::cmp::Ordering {
    a.as_str().cmp(b.as_str())
}

/// `ids` with each identifier once, where it first stands.
pub fn each_once(ids: &mut Vec<Id>) {
    let mut seen = std::collections::HashSet::new();
    ids.retain(|id| seen.insert(*id));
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

/// Whether `name` is such an identifier, written as Polybius writes them (lowercase).
#[cfg(test)]
pub fn is_id(name: &str) -> bool {
    Id::parse(name).is_some_and(|id| id.as_str() == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The parties the tests name by a constant (`const ADA: Id = Id::constant(…)`) are those `u` numbers.
    #[test]
    fn the_tests_constant_parties_are_their_numbers() {
        let constants = ["1whtsi9ed62m", "8bha1d9o3190", "i0yofyljcuf5", "5ombsnk6zjkk", "67m3q4tdhbqk"];
        for (n, text) in (1..).zip(constants) {
            assert_eq!(Id::constant(text), u(n));
        }
        assert_eq!(Id::constant("9oxzf32sj53a"), u(9));
    }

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
        assert_eq!(Id::made_from("polybius channel 7"), Id::made_from("polybius channel 7"));
        assert_ne!(Id::made_from("polybius channel 7"), Id::made_from("polybius channel 8"));
        for name in [random(), Id::made_from("anything").to_string()] {
            assert!(is_id(&name), "{name}");
        }
        assert!((0..1000).map(|_| random()).all(|id| id.parse::<u64>().is_err()), "a drawn identifier is never a number");
        for name in ["design", "acme-labs", "ABCDEFGHIJKL", "abcdefghijk", "abcdefghijk-", "42"] {
            assert!(!is_id(name), "{name}");
        }
    }
}
