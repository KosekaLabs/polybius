//! Messages an agent names by their identifiers, or by the numbers they had before. People never see either: "message
//! k3j9x0aq2m7b" or "message 4942" tells them nothing, and leads nowhere. So an agent's message (`post`, `send`, `edit`)
//! that names a message so is refused, saying which, before anyone sees it, and saying how to link the message instead
//! (`[your message of 28 Nov](/?m=k3j9x0aq2m7b)`, which shows as a link that takes them to it): a rule the agent may
//! forget is kept here. What is in code (`` `…` ``, fenced blocks) is left alone.

use polybius_protocol::Id;

/// The words that name a message, before its number (in English and in French).
const WORDS: [&str; 4] = ["messages", "message", "msgs", "msg"];

/// The messages `text` names by their identifiers or numbers, as written (the first few): one of `WORDS`, then an
/// identifier with a digit in it (`message k3j9x0aq2m7b`: a word of as many letters is not one) or a number of three
/// digits or more (`message 4942`, `msg #4942`, `messages 4942`).
pub fn message_numbers(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut at = 0;
    let mut fenced = false;
    let mut inline = false;
    while at < bytes.len() && found.len() < 3 {
        if bytes[at] == b'`' {
            let run = bytes[at..].iter().take_while(|b| **b == b'`').count();
            if run >= 3 && !inline {
                fenced = !fenced;
            } else if !fenced {
                inline = !inline;
            }
            at += run;
            continue;
        }
        if bytes[at] == b'\n' && inline && bytes.get(at + 1) == Some(&b'\n') {
            // An unclosed backtick does not hide the paragraphs after it.
            inline = false;
        }
        // (Only where a character starts, after none that is part of a word: a letter of any language.)
        let starts = !fenced
            && !inline
            && text.is_char_boundary(at)
            && !text[..at].chars().next_back().is_some_and(char::is_alphanumeric);
        match starts.then(|| numbered(&text[at..])).flatten() {
            Some(end) => {
                found.push(&text[at..at + end]);
                at += end;
            }
            None => at += 1,
        }
    }
    found
}

/// Where a message named by its identifier or number ends, when `text` starts with one.
fn numbered(text: &str) -> Option<usize> {
    let mut end = text.len().min(9);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let lower = text[..end].to_ascii_lowercase();
    let word = WORDS.iter().find(|w| lower.starts_with(**w))?;
    let rest = &text[word.len()..];
    let spaces = rest.bytes().take_while(|b| *b == b' ').count();
    if spaces == 0 || spaces > 2 {
        return None;
    }
    let mut after = &rest[spaces..];
    let mut used = word.len() + spaces;
    for sign in ["#", "no. ", "n° ", "n°"] {
        if let Some(stripped) = after.strip_prefix(sign) {
            after = stripped;
            used += sign.len();
            break;
        }
    }
    let ends = |at: usize| !after[at..].chars().next().is_some_and(|c| c.is_alphanumeric() || c == ':');
    let named = after.bytes().take_while(u8::is_ascii_alphanumeric).count();
    let identifier = named == Id::LENGTH
        && after[..named].bytes().any(|b| b.is_ascii_digit())
        && Id::parse(&after[..named]).is_some();
    if identifier && ends(named) {
        return Some(used + named);
    }
    let digits = after.bytes().take_while(u8::is_ascii_digit).count();
    (digits >= 3 && ends(digits)).then_some(used + digits)
}

/// The refusal for a message that names messages by their identifiers or numbers, or nothing when it names none.
pub fn refused(text: &str, what: &str) -> Result<(), String> {
    let named = message_numbers(text);
    if named.is_empty() {
        return Ok(());
    }
    let listed = named.iter().map(|t| format!("\"{t}\"")).collect::<Vec<_>>().join(", ");
    let link = named[0].rsplit(|c: char| !c.is_ascii_alphanumeric()).next().unwrap_or_default().to_ascii_lowercase();
    Err(format!(
        "Not {what}: it names {listed}. People never see messages' identifiers or numbers: they tell them nothing. Say \
         whose message it was, when and what it was about, and link it: \"[your message of 28 Nov, about the \
         report](/?m={link})\" shows as a link that takes them to it, however far back. Only what does not name a \
         message goes in backticks, which this check skips."
    ))
}

#[cfg(test)]
mod tests {
    use super::{message_numbers, refused};

    #[test]
    fn a_message_named_by_its_number_is_found() {
        assert_eq!(message_numbers("In my message 4942, I said so."), ["message 4942"]);
        assert_eq!(message_numbers("See msg #3513 and Message 3519, then messages 3525."), ["msg #3513", "Message 3519", "messages 3525"]);
        assert_eq!(message_numbers("Mon message n° 4942 le dit."), ["message n° 4942"]);
        assert!(refused("my msg 4942", "posted").unwrap_err().contains("(/?m=4942)"));
        assert_eq!(message_numbers("As message k3j9x0aq2m7b says, and msg #K3J9X0AQ2M7B."), ["message k3j9x0aq2m7b", "msg #K3J9X0AQ2M7B"]);
        assert!(refused("my message k3j9x0aq2m7b", "posted").unwrap_err().contains("(/?m=k3j9x0aq2m7b)"));
    }

    #[test]
    fn a_link_a_small_count_or_code_passes() {
        for text in [
            "See [your message of 28 Nov](/?m=4942).",
            "The second message 2 of 3, a message of 12 lines, messages: 1200 of them.",
            "Run `read before=4942 message 4942` and\n```\nmessage 4942\n```\n.",
            "A message4942 id, the messaging 4942, message 12:30.",
            "A message notification, a message acknowledged, message k3j9x0aq2m7bx, message k3j9x0.",
            "See [your message of 28 Nov](/?m=k3j9x0aq2m7b).",
            "",
        ] {
            assert!(message_numbers(text).is_empty(), "{text}: {:?}", message_numbers(text));
        }
    }

    #[test]
    fn any_language_and_any_character_is_read_safely() {
        // (Every character at every place: accents, dashes, curly quotes, emoji, around a number named or not.)
        for text in [
            "Voilà, c'est fait.",
            "ok 👍 done",
            "Déjà — « fini » … “quoted” ’s",
            "msg 4942é",
            "é",
            "日本語のメッセージ 4942",
            "Ton msg 4942 👍",
        ] {
            for end in (0..=text.len()).filter(|i| text.is_char_boundary(*i)) {
                let _ = message_numbers(&text[..end]);
                let _ = refused(&text[..end], "posted");
            }
        }
        assert_eq!(message_numbers("Ton msg 4942 👍, déjà vu"), ["msg 4942"]);
        assert_eq!(message_numbers("Voilà — message #4942."), ["message #4942"]);
        assert!(message_numbers("émessage 4942").is_empty(), "inside a word, whatever its letters");
        assert!(message_numbers("msg 4942é").is_empty(), "a number run on into a word");
    }
}
