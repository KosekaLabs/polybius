//! Mentions as a message keeps them: each mention of a party is a reference to its id (`<@k3j9x0aq2m7b>`), never its
//! handle, so
//! a party renamed is renamed in every message that mentions it. What people and agents write and read holds
//! `@handle`: `encode` turns the handles of known parties into references as a message is kept, `decode` turns each
//! reference into its party's handle now as the message is read. A mention is `@` and a whole handle (letters, digits,
//! `.`, `_`, `-`, without a final `.`), letters' case aside, after no letter or digit, as `mentions` reads them.

use crate::{Id, Kind, Named};

/// The handle a mention at the start of `after` (what follows an `@`) names, as written: its length in bytes.
fn handle_len(after: &str) -> usize {
    let len = after.find(|c: char| !(c.is_ascii_alphanumeric() || "._-".contains(c))).unwrap_or(after.len());
    after[..len].trim_end_matches('.').len()
}

/// `body` with each mention of a party `party` knows (by its handle, lowercase, any case written) as a reference to its
/// id; every other `@` as it was.
pub fn encode(body: &str, party: impl Fn(&str) -> Option<Id>) -> String {
    each_mention(body, |handle| party(handle).map(|id| format!("<@{id}>")))
}

/// `body` (as it reads) with each mention of `old` (lowercase) as one of `new`: what a page shows when a party it
/// knows is renamed, before it reads the messages again.
pub fn renamed(body: &str, old: &str, new: &str) -> String {
    each_mention(body, |handle| (handle == old).then(|| format!("@{new}")))
}

/// `body` with each mention (its handle, lowercase) that `with` gives a text for replaced by that text, `@` included;
/// every other `@` as it was.
fn each_mention(body: &str, mut with: impl FnMut(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(body.len());
    let mut rest = body;
    // (The character before the `@` as written: a mention follows no letter or digit.)
    let mut before: Option<char> = None;
    while let Some(at) = rest.find('@') {
        out.push_str(&rest[..at]);
        before = rest[..at].chars().last().or(before);
        let after = &rest[at + 1..];
        let len = handle_len(after);
        let free = before.is_none_or(|c| !c.is_alphanumeric());
        match (free && len > 0).then(|| with(&after[..len].to_lowercase())).flatten() {
            Some(text) => out.push_str(&text),
            None => {
                out.push('@');
                out.push_str(&after[..len]);
            }
        }
        before = after[..len].chars().last().or(Some('@'));
        rest = &after[len..];
    }
    out.push_str(rest);
    out
}

/// The party a reference at the start of `after` (what follows `<@`) names, and its length up to its `>`: by its
/// identifier, or, kept before people had identifiers, by its number (`<@12>`).
fn reference(after: &str) -> Option<(Id, usize)> {
    let len = after.find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(after.len());
    after[len..].starts_with('>').then(|| Named::parse(&after[..len]))?.map(|named| (named.id(Kind::User), len))
}

/// `body` with each reference to a party (`<@id>`) as `@` and its handle now, as `handle` gives it; a reference to a
/// party it does not know stays as it is.
pub fn decode(body: &str, handle: impl Fn(Id) -> Option<String>) -> String {
    if !body.contains("<@") {
        return body.to_owned();
    }
    let mut out = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(start) = rest.find("<@") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        match reference(after).and_then(|(id, len)| Some((handle(id)?, len))) {
            Some((name, len)) => {
                out.push('@');
                out.push_str(&name);
                rest = &after[len + 1..];
            }
            None => {
                out.push_str("<@");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// The ids `body` (as kept) refers to, each once, in the order first referred to.
pub fn referred(body: &str) -> Vec<Id> {
    let mut ids = Vec::new();
    let mut rest = body;
    while let Some(start) = rest.find("<@") {
        let after = &rest[start + 2..];
        if let Some((id, _)) = reference(after)
            && !ids.contains(&id)
        {
            ids.push(id);
        }
        rest = after;
    }
    ids
}

/// `body` (as kept) with each reference to a party by its old number as one by its identifier: what a step of the
/// migrations makes of the messages kept before people had identifiers.
pub fn referring_by_identifier(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(start) = rest.find("<@") {
        out.push_str(&rest[..start + 2]);
        let after = &rest[start + 2..];
        let digits = after.find(|c: char| !c.is_ascii_digit()).unwrap_or(after.len());
        match (digits > 0 && after[digits..].starts_with('>')).then(|| after[..digits].parse::<i64>().ok()).flatten() {
            Some(n) => {
                out.push_str(Id::of_number(Kind::User, n).as_str());
                rest = &after[digits..];
            }
            None => rest = after,
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::u;

    fn party(handle: &str) -> Option<Id> {
        match handle {
            "ada" => Some(u(1)),
            "bo" => Some(u(2)),
            "claude" => Some(u(4)),
            _ => None,
        }
    }

    fn handle(id: Id) -> Option<String> {
        [(u(1), "ada"), (u(2), "bo"), (u(4), "claude-two")].iter().find(|(i, _)| *i == id).map(|(_, h)| (*h).to_owned())
    }

    #[test]
    fn handles_of_known_parties_become_references_and_nothing_else_does() {
        let (ada, bo, claude) = (u(1), u(2), u(4));
        assert_eq!(encode("hey @claude, ask @Ada.", party), format!("hey <@{claude}>, ask <@{ada}>."));
        assert_eq!(encode("(@bo) and @nobody", party), format!("(<@{bo}>) and @nobody"));
        // A longer handle is someone else; an address, an `@` alone and an `@` after a word are no mention.
        assert_eq!(encode("@claude.smith me@claude.ai @ x@bo", party), "@claude.smith me@claude.ai @ x@bo");
        assert_eq!(encode("@bo@ada", party), format!("<@{bo}>@ada"));
        assert_eq!(encode("no mention", party), "no mention");
        assert_eq!(encode("", party), "");
        assert_eq!(encode("é@bo ü @bo", party), format!("é@bo ü <@{bo}>"));
    }

    #[test]
    fn references_read_as_each_party_s_handle_now() {
        let (ada, claude) = (u(1), u(4));
        assert_eq!(decode(&format!("hey <@{claude}>, ask <@{ada}>."), handle), "hey @claude-two, ask @ada.");
        // Kept before people had identifiers, by their numbers: the same parties.
        assert_eq!(decode("hey <@4>, ask <@1>.", handle), "hey @claude-two, ask @ada.");
        // Unknown, or not a reference: as it is.
        assert_eq!(decode("<@9> <@> <@x> <@12 <@", handle), "<@9> <@> <@x> <@12 <@");
        assert_eq!(decode(&format!("a <b> <@{}>", u(2)), handle), "a <b> @bo");
        assert_eq!(decode(&encode("ping @ada and @bo", party), handle), "ping @ada and @bo");
        assert_eq!(referred(&format!("<@{claude}> <@1> <@4> <@x>")), vec![claude, ada]);
    }

    #[test]
    fn references_by_number_are_kept_by_identifier() {
        let (ada, claude) = (u(1), u(4));
        let kept = referring_by_identifier("hey <@4>, ask <@1>. <@x> <@12 <@");
        assert_eq!(kept, format!("hey <@{claude}>, ask <@{ada}>. <@x> <@12 <@"));
        let kept = format!("<@{ada}>");
        assert_eq!(referring_by_identifier(&kept), kept);
    }

    #[test]
    fn a_party_renamed_is_renamed_in_what_shows() {
        assert_eq!(renamed("@Bo, ask @bob and me@bo.", "bo", "bea"), "@bea, ask @bob and me@bo.");
    }
}
