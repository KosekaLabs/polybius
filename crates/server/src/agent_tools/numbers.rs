//! Messages an agent names by their numbers. People never see a message's number: "message 4942" tells them nothing,
//! and leads nowhere. So an agent's message (`post`, `send`, `edit`) that names a message by its number is refused,
//! saying which, before anyone sees it, and saying how to link the message instead (`[your message of 28 Nov](/?m=4942)`,
//! which shows as a link that takes them to it): a rule the agent may forget is kept here. What is in code (`` `…` ``,
//! fenced blocks) is left alone.

/// The words that name a message, before its number (in English and in French).
const WORDS: [&str; 4] = ["messages", "message", "msgs", "msg"];

/// The messages `text` names by their numbers, as written (the first few): one of `WORDS`, then its number of three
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
        let starts = !fenced && !inline && (at == 0 || !bytes[at - 1].is_ascii_alphanumeric());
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

/// Where a message named by its number ends, when `text` starts with one.
fn numbered(text: &str) -> Option<usize> {
    let lower = text.get(..text.len().min(9))?.to_ascii_lowercase();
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
    let digits = after.bytes().take_while(u8::is_ascii_digit).count();
    let next = after.as_bytes().get(digits);
    (digits >= 3 && !next.is_some_and(|b| b.is_ascii_alphanumeric() || *b == b':')).then_some(used + digits)
}

/// The refusal for a message that names messages by their numbers, or nothing when it names none.
pub fn refused(text: &str, what: &str) -> Result<(), String> {
    let named = message_numbers(text);
    if named.is_empty() {
        return Ok(());
    }
    let listed = named.iter().map(|t| format!("\"{t}\"")).collect::<Vec<_>>().join(", ");
    let number: String = named[0].chars().rev().take_while(char::is_ascii_digit).collect::<Vec<_>>().into_iter().rev().collect();
    Err(format!(
        "Not {what}: it names {listed}. People never see messages' numbers: a number tells them nothing. Say whose \
         message it was, when and what it was about, and link it: \"[your message of 28 Nov, about the report](/?m={number})\" \
         shows as a link that takes them to it, however far back. Only what is not a message's number goes in \
         backticks, which this check skips."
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
    }

    #[test]
    fn a_link_a_small_count_or_code_passes() {
        for text in [
            "See [your message of 28 Nov](/?m=4942).",
            "The second message 2 of 3, a message of 12 lines, messages: 1200 of them.",
            "Run `read before=4942 message 4942` and\n```\nmessage 4942\n```\n.",
            "A message4942 id, the messaging 4942, message 12:30.",
            "",
        ] {
            assert!(message_numbers(text).is_empty(), "{text}: {:?}", message_numbers(text));
        }
    }
}
