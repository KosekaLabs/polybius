//! Mentions as a message keeps them: each mention of a party is a reference to its id (`<@12>`), never its handle, so
//! a party renamed is renamed in every message that mentions it. What people and agents write and read holds
//! `@handle`: `encode` turns the handles of known parties into references as a message is kept, `decode` turns each
//! reference into its party's handle now as the message is read. A mention is `@` and a whole handle (letters, digits,
//! `.`, `_`, `-`, without a final `.`), letters' case aside, after no letter or digit, as `mentions` reads them.

use crate::OldId;

/// The handle a mention at the start of `after` (what follows an `@`) names, as written: its length in bytes.
fn handle_len(after: &str) -> usize {
    let len = after.find(|c: char| !(c.is_ascii_alphanumeric() || "._-".contains(c))).unwrap_or(after.len());
    after[..len].trim_end_matches('.').len()
}

/// `body` with each mention of a party `party` knows (by its handle, lowercase, any case written) as a reference to its
/// id; every other `@` as it was.
pub fn encode(body: &str, party: impl Fn(&str) -> Option<OldId>) -> String {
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

/// `body` with each reference to a party (`<@12>`) as `@` and its handle now, as `handle` gives it; a reference to a
/// party it does not know stays as it is.
pub fn decode(body: &str, handle: impl Fn(OldId) -> Option<String>) -> String {
    if !body.contains("<@") {
        return body.to_owned();
    }
    let mut out = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(start) = rest.find("<@") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let digits = after.find(|c: char| !c.is_ascii_digit()).unwrap_or(after.len());
        let named = (digits > 0 && after[digits..].starts_with('>'))
            .then(|| after[..digits].parse::<OldId>().ok())
            .flatten()
            .and_then(&handle);
        match named {
            Some(name) => {
                out.push('@');
                out.push_str(&name);
                rest = &after[digits + 1..];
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
pub fn referred(body: &str) -> Vec<OldId> {
    let mut ids = Vec::new();
    let mut rest = body;
    while let Some(start) = rest.find("<@") {
        let after = &rest[start + 2..];
        let digits = after.find(|c: char| !c.is_ascii_digit()).unwrap_or(after.len());
        if digits > 0
            && after[digits..].starts_with('>')
            && let Ok(id) = after[..digits].parse::<OldId>()
            && !ids.contains(&id)
        {
            ids.push(id);
        }
        rest = after;
    }
    ids
}

#[cfg(test)]
mod tests {
    use super::*;

    fn party(handle: &str) -> Option<OldId> {
        match handle {
            "ada" => Some(1),
            "bo" => Some(2),
            "claude" => Some(4),
            _ => None,
        }
    }

    fn handle(id: OldId) -> Option<String> {
        match id {
            1 => Some("ada".into()),
            2 => Some("bo".into()),
            4 => Some("claude-two".into()),
            _ => None,
        }
    }

    #[test]
    fn handles_of_known_parties_become_references_and_nothing_else_does() {
        assert_eq!(encode("hey @claude, ask @Ada.", party), "hey <@4>, ask <@1>.");
        assert_eq!(encode("(@bo) and @nobody", party), "(<@2>) and @nobody");
        // A longer handle is someone else; an address, an `@` alone and an `@` after a word are no mention.
        assert_eq!(encode("@claude.smith me@claude.ai @ x@bo", party), "@claude.smith me@claude.ai @ x@bo");
        assert_eq!(encode("@bo@ada", party), "<@2>@ada");
        assert_eq!(encode("no mention", party), "no mention");
        assert_eq!(encode("", party), "");
        assert_eq!(encode("é@bo ü @bo", party), "é@bo ü <@2>");
    }

    #[test]
    fn references_read_as_each_party_s_handle_now() {
        assert_eq!(decode("hey <@4>, ask <@1>.", handle), "hey @claude-two, ask @ada.");
        // Unknown, or not a reference: as it is.
        assert_eq!(decode("<@9> <@> <@x> <@12 <@", handle), "<@9> <@> <@x> <@12 <@");
        assert_eq!(decode("a <b> <@2>", handle), "a <b> @bo");
        assert_eq!(decode(&encode("ping @ada and @bo", party), handle), "ping @ada and @bo");
        assert_eq!(referred("<@4> <@1> <@4> <@x>"), vec![4, 1]);
    }

    #[test]
    fn a_party_renamed_is_renamed_in_what_shows() {
        assert_eq!(renamed("@Bo, ask @bob and me@bo.", "bo", "bea"), "@bea, ask @bob and me@bo.");
    }
}
