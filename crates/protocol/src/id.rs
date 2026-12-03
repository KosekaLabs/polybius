//! What names a record for good: twelve lowercase letters and digits (`k3j9x0aq2m7b`), never digits alone, made as the
//! record is and never changed. An identifier is a name, not a count: it has no order and no arithmetic, so nothing can
//! read it as a place in a list or work one out from another. What happened first is said by a record's moment.
//!
//! Records made before identifiers were numbered instead; each such number names its record still, through the
//! identifier made from it (`Id::of_number`), the same everywhere and at every time, so an old link keeps its target
//! without anything to look up.

use std::fmt;
use std::str::FromStr;

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};

/// The characters an identifier is made of.
const CHARS: &[u8; 36] = b"abcdefghijklmnopqrstuvwxyz0123456789";

/// A record's identifier (see the module's words).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Id([u8; Id::LENGTH]);

impl Id {
    /// How many characters an identifier has.
    pub const LENGTH: usize = 12;

    /// The identifier `bytes` make, each byte one character (the first `LENGTH` of them; fewer is padded with `a`).
    /// Digits alone are still possible here: `drawn` and `made_from` draw again rather than return them.
    fn of_bytes(bytes: &[u8]) -> Id {
        let mut out = [b'a'; Id::LENGTH];
        out.iter_mut().zip(bytes).for_each(|(c, b)| *c = CHARS[usize::from(*b) % CHARS.len()]);
        Id(out)
    }

    /// The identifier drawn from bytes at random (`bytes` gives `LENGTH` new ones each time it is called): drawn again
    /// in the rare case it would be digits alone.
    pub fn drawn(mut bytes: impl FnMut() -> [u8; Id::LENGTH]) -> Id {
        loop {
            let id = Id::of_bytes(&bytes());
            if id.has_a_letter() {
                return id;
            }
        }
    }

    /// The identifier made from `seed`: the same each time, another for another seed, never digits alone. For what is
    /// named once and for all by something else, so that nothing needs to keep it.
    pub fn made_from(seed: &str) -> Id {
        let mut digest = Sha256::digest(seed.as_bytes());
        loop {
            let id = Id::of_bytes(&digest[..Id::LENGTH]);
            if id.has_a_letter() {
                return id;
            }
            digest = Sha256::digest(digest);
        }
    }

    /// The identifier of the record of `kind` that was numbered `number` before identifiers: the one it carries now.
    pub fn of_number(kind: Kind, number: i64) -> Id {
        Id::made_from(&format!("polybius {} {number}", kind.word()))
    }

    /// The identifier `text` writes, known when the program is built (a fixed one: a placeholder, a test's party):
    /// `LENGTH` lowercase letters and digits, a letter among them, or the build fails.
    pub const fn constant(text: &str) -> Id {
        let bytes = text.as_bytes();
        assert!(bytes.len() == Id::LENGTH, "an identifier has twelve characters");
        let mut out = [0_u8; Id::LENGTH];
        let mut letter = false;
        let mut i = 0;
        while i < Id::LENGTH {
            let b = bytes[i];
            assert!(b.is_ascii_lowercase() || b.is_ascii_digit(), "an identifier has lowercase letters and digits");
            letter |= b.is_ascii_lowercase();
            out[i] = b;
            i += 1;
        }
        assert!(letter, "an identifier has a letter");
        Id(out)
    }

    /// The identifier written in `text` (letters' case aside), if it is one: `LENGTH` letters and digits, a letter
    /// among them.
    pub fn parse(text: &str) -> Option<Id> {
        let bytes = text.as_bytes();
        if bytes.len() != Id::LENGTH {
            return None;
        }
        let mut out = [0_u8; Id::LENGTH];
        for (c, b) in out.iter_mut().zip(bytes) {
            let b = b.to_ascii_lowercase();
            if !CHARS.contains(&b) {
                return None;
            }
            *c = b;
        }
        let id = Id(out);
        id.has_a_letter().then_some(id)
    }

    /// This identifier and `other` in a fixed order that means nothing (their text's): to break a tie between records
    /// alike in all that orders them (two made in the same millisecond), the same way each time, on the server as in
    /// the app. Never an order of their own: an identifier is not a count.
    pub fn fixed_order(&self, other: &Id) -> std::cmp::Ordering {
        self.as_str().cmp(other.as_str())
    }

    /// The identifier as text.
    pub fn as_str(&self) -> &str {
        // (Only the characters of `CHARS` are ever kept, all of them ASCII.)
        std::str::from_utf8(&self.0).unwrap_or_default()
    }

    fn has_a_letter(&self) -> bool {
        self.0.iter().any(u8::is_ascii_lowercase)
    }
}

impl fmt::Display for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Debug for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Id({})", self.as_str())
    }
}

/// Why a text is no identifier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotAnId(pub String);

impl fmt::Display for NotAnId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "“{}” is not an identifier (twelve letters and digits)", self.0)
    }
}

impl std::error::Error for NotAnId {}

impl FromStr for Id {
    type Err = NotAnId;

    fn from_str(text: &str) -> Result<Id, NotAnId> {
        Id::parse(text).ok_or_else(|| NotAnId(text.to_owned()))
    }
}

impl Serialize for Id {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for Id {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Id, D::Error> {
        struct Text;

        impl Visitor<'_> for Text {
            type Value = Id;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an identifier: twelve letters and digits")
            }

            fn visit_str<E: de::Error>(self, text: &str) -> Result<Id, E> {
                Id::parse(text).ok_or_else(|| E::custom(NotAnId(text.to_owned())))
            }

            fn visit_i64<E: de::Error>(self, n: i64) -> Result<Id, E> {
                Err(E::custom(format!("{n} is an old number, not an identifier")))
            }

            fn visit_u64<E: de::Error>(self, n: u64) -> Result<Id, E> {
                Err(E::custom(format!("{n} is an old number, not an identifier")))
            }
        }

        deserializer.deserialize_any(Text)
    }
}

/// What kind of record an old number named: each kind numbered its records apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    User,
    Workspace,
    Channel,
    Message,
    Attachment,
    Pull,
    Memory,
    Notice,
    Job,
    Device,
    Provider,
    WorkspaceMove,
    SlugBatch,
    Terminal,
}

impl Kind {
    /// The word that names the kind in what an old number's identifier is made from. A channel's is the one its folder
    /// was always named from, so that a channel's identifier and its folder's name are one.
    pub fn word(self) -> &'static str {
        match self {
            Kind::User => "user",
            Kind::Workspace => "workspace",
            Kind::Channel => "channel",
            Kind::Message => "message",
            Kind::Attachment => "attachment",
            Kind::Pull => "pull",
            Kind::Memory => "memory",
            Kind::Notice => "notice",
            Kind::Job => "job",
            Kind::Device => "device",
            Kind::Provider => "provider",
            Kind::WorkspaceMove => "workspace move",
            Kind::SlugBatch => "slug batch",
            Kind::Terminal => "terminal",
        }
    }
}

/// How something was named where an identifier is asked for: by its identifier, or by the number that named it before
/// identifiers (which old links, notes and logs still carry).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Named {
    Id(Id),
    Number(i64),
}

impl Named {
    /// How `text` names something: digits alone are an old number, else an identifier (letters' case aside).
    pub fn parse(text: &str) -> Option<Named> {
        let text = text.trim();
        if !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) {
            return text.parse().ok().map(Named::Number);
        }
        Id::parse(text).map(Named::Id)
    }

    /// The old number `text` writes in digits alone, if it is one (a key, a file's or a mention's name kept before
    /// identifiers); none for an identifier, or anything else.
    pub fn old_number(text: &str) -> Option<i64> {
        match Named::parse(text)? {
            Named::Number(n) => Some(n),
            Named::Id(_) => None,
        }
    }

    /// The identifier it names, for a record of `kind`: an old number's is the one made from it.
    pub fn id(self, kind: Kind) -> Id {
        match self {
            Named::Id(id) => id,
            Named::Number(n) => Id::of_number(kind, n),
        }
    }
}

/// Read from an identifier, or from an old number, as text (a path's segment, `/api/files/42`) or as a number: what
/// old pages, links and notes still send.
impl<'de> Deserialize<'de> for Named {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Named, D::Error> {
        struct Either;

        impl Visitor<'_> for Either {
            type Value = Named;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an identifier (twelve letters and digits) or an old number")
            }

            fn visit_str<E: de::Error>(self, text: &str) -> Result<Named, E> {
                Named::parse(text).ok_or_else(|| E::custom(NotAnId(text.to_owned())))
            }

            fn visit_i64<E: de::Error>(self, n: i64) -> Result<Named, E> {
                Ok(Named::Number(n))
            }

            fn visit_u64<E: de::Error>(self, n: u64) -> Result<Named, E> {
                i64::try_from(n).map(Named::Number).map_err(|_| E::custom(format!("{n} is no number of a record")))
            }
        }

        deserializer.deserialize_any(Either)
    }
}

/// `value`, in a JSON record kept before identifiers, naming a record of `kind` by its identifier where it named it by
/// its old number (`Id::of_number`); whether it did (else it is left as it is).
pub fn name_kept_number(value: &mut serde_json::Value, kind: Kind) -> bool {
    match value.as_i64() {
        Some(n) => {
            *value = serde_json::Value::String(Id::of_number(kind, n).to_string());
            true
        }
        None => false,
    }
}

/// A channel as a record kept before channels had identifiers may name it: by its identifier, or by its old number
/// (`#[serde(deserialize_with = "polybius_protocol::id::channel_as_kept")]`, for what is kept, never what people send).
pub fn channel_as_kept<'de, D: Deserializer<'de>>(kept: D) -> Result<Id, D::Error> {
    Ok(Named::deserialize(kept)?.id(Kind::Channel))
}

/// A channel or none, as `channel_as_kept` reads it (with `#[serde(default)]`, a record without it has none).
pub fn channel_if_kept<'de, D: Deserializer<'de>>(kept: D) -> Result<Option<Id>, D::Error> {
    Ok(Option::<Named>::deserialize(kept)?.map(|named| named.id(Kind::Channel)))
}

/// A party as a record kept before people had identifiers may name them, as `channel_as_kept` reads a channel.
pub fn user_as_kept<'de, D: Deserializer<'de>>(kept: D) -> Result<Id, D::Error> {
    Ok(Named::deserialize(kept)?.id(Kind::User))
}

/// A party or none, as `user_as_kept` reads it (with `#[serde(default)]`, a record without it has none).
pub fn user_if_kept<'de, D: Deserializer<'de>>(kept: D) -> Result<Option<Id>, D::Error> {
    Ok(Option::<Named>::deserialize(kept)?.map(|named| named.id(Kind::User)))
}

/// Parties, as `user_as_kept` reads each (with `#[serde(default)]`, a record without them has none).
pub fn users_as_kept<'de, D: Deserializer<'de>>(kept: D) -> Result<Vec<Id>, D::Error> {
    Ok(Vec::<Named>::deserialize(kept)?.into_iter().map(|named| named.id(Kind::User)).collect())
}

/// A terminal as a record kept before terminals had identifiers may name it (its number then, the moment it opened),
/// as `channel_as_kept` reads a channel.
pub fn terminal_as_kept<'de, D: Deserializer<'de>>(kept: D) -> Result<Id, D::Error> {
    Ok(Named::deserialize(kept)?.id(Kind::Terminal))
}

/// A place or none, as a record kept before identifiers may name it: its channel and its thread (a message) by their
/// identifiers, or by the numbers they had (with `#[serde(default)]`, a record without it has none).
pub fn place_if_kept<'de, D: Deserializer<'de>>(kept: D) -> Result<Option<crate::Place>, D::Error> {
    let place: Option<(Named, Option<Named>)> = Option::deserialize(kept)?;
    Ok(place.map(|(channel, thread)| (channel.id(Kind::Channel), thread.map(|thread| thread.id(Kind::Message)))))
}

#[cfg(feature = "turso")]
impl From<Id> for turso::Value {
    fn from(id: Id) -> turso::Value {
        turso::Value::Text(id.as_str().to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_reads_from_an_identifier_or_an_old_number() {
        let id = Id::made_from("anything");
        assert_eq!(serde_json::from_value::<Named>(serde_json::json!(id.as_str())).unwrap(), Named::Id(id));
        assert_eq!(serde_json::from_value::<Named>(serde_json::json!("42")).unwrap(), Named::Number(42));
        assert_eq!(serde_json::from_value::<Named>(serde_json::json!(42)).unwrap(), Named::Number(42));
        assert!(serde_json::from_value::<Named>(serde_json::json!("nope")).is_err());
    }

    #[test]
    fn an_identifier_reads_back_as_itself_whatever_its_case() {
        let id = Id::made_from("anything");
        assert_eq!(id.as_str().len(), Id::LENGTH);
        assert_eq!(Id::parse(id.as_str()), Some(id));
        assert_eq!(Id::parse(&id.as_str().to_ascii_uppercase()), Some(id));
        assert_eq!(id.as_str().parse::<Id>(), Ok(id));
    }

    #[test]
    fn digits_alone_or_other_characters_are_no_identifier() {
        assert_eq!(Id::parse("123456789012"), None);
        assert_eq!(Id::parse("k3j9x0aq2m7"), None);
        assert_eq!(Id::parse("k3j9x0aq2m7bb"), None);
        assert_eq!(Id::parse("k3j9x0aq-m7b"), None);
        assert_eq!(Id::parse("k3j9x0aq2m7é"), None);
        assert!(Id::parse("k3j9x0aq2m7b").is_some());
    }

    #[test]
    fn drawing_never_gives_digits_alone() {
        let mut tries = [[30_u8; Id::LENGTH], [0_u8; Id::LENGTH]].into_iter();
        let id = Id::drawn(|| tries.next().unwrap_or([1; Id::LENGTH]));
        assert_eq!(id.as_str(), "aaaaaaaaaaaa");
    }

    #[test]
    fn an_old_number_names_the_same_identifier_every_time_and_each_kind_its_own() {
        let a = Id::of_number(Kind::Message, 4942);
        assert_eq!(a, Id::of_number(Kind::Message, 4942));
        assert_ne!(a, Id::of_number(Kind::Message, 4943));
        assert_ne!(a, Id::of_number(Kind::Channel, 4942));
        assert_eq!(Named::parse("4942").map(|n| n.id(Kind::Message)), Some(a));
        assert_eq!(Named::parse(a.as_str()), Some(Named::Id(a)));
        assert_eq!(Named::parse(""), None);
    }

    #[test]
    fn a_channel_keeps_the_name_its_folder_always_had() {
        // What its folder was named from, before identifiers: the first twelve bytes of the seed's SHA-256.
        let digest = Sha256::digest(b"polybius channel 7");
        let folder: String = digest[..Id::LENGTH].iter().map(|b| char::from(CHARS[usize::from(*b) % 36])).collect();
        assert_eq!(Id::of_number(Kind::Channel, 7).as_str(), folder);
    }

    #[test]
    fn an_identifier_travels_as_text_and_an_old_number_is_refused() {
        let id = Id::made_from("x");
        let json = format!("\"{id}\"");
        assert_eq!(serde_json::to_string(&id).ok(), Some(json.clone()));
        assert_eq!(serde_json::from_str::<Id>(&json).ok(), Some(id));
        let refused = serde_json::from_str::<Id>("4942").err().map(|e| e.to_string()).unwrap_or_default();
        assert!(refused.contains("4942 is an old number"), "{refused}");
    }
}
