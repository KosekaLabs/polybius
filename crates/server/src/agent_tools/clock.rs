//! Times an agent writes without their zone. People read Polybius in their own time zones, and each reader's app shows
//! a time written in UTC (`17:00 UTC`, `5pm (UTC)`, `2026-11-19 23:30 UTC`) in their own time; a bare `17:00` is shown
//! as it is, and read as the reader's own time, which it is not. So an agent's message (`post`, `send`, `edit`) that
//! writes a clock time with no zone is refused, saying which, before anyone sees it: a rule the agent may forget is
//! kept here. What is in code (`` `…` ``, fenced blocks) is left alone, for what only looks like a time.

/// The clock times `text` writes with no zone, as written (the first few).
pub fn bare_times(text: &str) -> Vec<&str> {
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
        let starts = !fenced
            && !inline
            && bytes[at].is_ascii_digit()
            && (at == 0 || !(bytes[at - 1].is_ascii_alphanumeric() || b":./-_#@".contains(&bytes[at - 1])));
        match starts.then(|| clock(&text[at..])).flatten() {
            Some((end, zoned)) => {
                if !zoned {
                    found.push(&text[at..at + end]);
                }
                at += end;
            }
            None => at += 1,
        }
    }
    found
}

/// The clock time at the start of `text`, if it is one: where it ends (its zone included), and whether it has one.
fn clock(text: &str) -> Option<(usize, bool)> {
    let (hours, mut rest) = number(text, 2)?;
    let mut colon = false;
    if let Some(after) = rest.strip_prefix(':') {
        let (minutes, after) = number(after, 2).filter(|(_, a)| rest.len() - a.len() == 3)?;
        if minutes > 59 {
            return None;
        }
        colon = true;
        rest = after;
        if let Some((seconds, after)) =
            rest.strip_prefix(':').and_then(|r| number(r, 2)).filter(|(_, a)| rest.len() - a.len() == 3)
        {
            if seconds > 59 {
                return None;
            }
            rest = after;
        }
    }
    let spaced = rest.strip_prefix(' ').unwrap_or(rest);
    let half = ["am", "pm", "AM", "PM", "a.m.", "p.m."].iter().find(|h| spaced.starts_with(**h));
    if let Some(half) = half {
        if !(1..=12).contains(&hours) {
            return None;
        }
        let after = &spaced[half.len()..];
        if after.starts_with(|c: char| c.is_alphanumeric()) {
            return None;
        }
        rest = after;
    } else if !colon || hours > 23 {
        return None;
    }
    // Not a time when more digits or a word run on from it (`12:30:5`, `10:30x`).
    if rest.starts_with(|c: char| c.is_alphanumeric())
        || rest.starts_with(':') && rest[1..].starts_with(|c: char| c.is_ascii_digit())
    {
        return None;
    }
    let end = text.len() - rest.len();
    Some((end, zoned(rest)))
}

/// Whether what follows a time is its zone, as the reader's app reads it: ` UTC`, ` (UTC)` or ` UTC+1` (a reader's own
/// offset, already said).
fn zoned(rest: &str) -> bool {
    let Some(rest) = rest.strip_prefix(' ') else { return false };
    if rest.starts_with("(UTC)") {
        return true;
    }
    rest.strip_prefix("UTC").is_some_and(|after| !after.starts_with(|c: char| c.is_alphanumeric()))
}

/// A number of one to `most` digits at the start of `text`, and what follows (which must not be a digit).
fn number(text: &str, most: usize) -> Option<(u32, &str)> {
    let len = text.bytes().take_while(u8::is_ascii_digit).count();
    if len == 0 || len > most {
        return None;
    }
    Some((text[..len].parse().ok()?, &text[len..]))
}

/// The refusal for a message with bare times, or nothing when it has none.
pub fn refused(text: &str, what: &str) -> Result<(), String> {
    let bare = bare_times(text);
    if bare.is_empty() {
        return Ok(());
    }
    let listed = bare.iter().map(|t| format!("\"{t}\"")).collect::<Vec<_>>().join(", ");
    let first = bare[0];
    Err(format!(
        "Not {what}: it writes {listed} with no time zone. People read Polybius in their own time zones, and a bare time \
         is read as theirs. Write each time in UTC (\"{first} UTC\", the day too if it is not today: \"2026-11-22 {first} \
         UTC\"): each reader's app shows it in their own time. A range is two times, each with its zone (\"09:00 UTC to \
         10:00 UTC\"). Only what is not a clock time (a duration, a score) goes in backticks, which this check skips."
    ))
}

#[cfg(test)]
mod tests {
    use super::bare_times;

    #[test]
    fn a_time_without_its_zone_is_found() {
        assert_eq!(bare_times("The update is live since 00:04 (`473f7ed`)."), ["00:04"]);
        assert_eq!(bare_times("Done at 1:04 and 23:59:30, back at 5pm, or 6pm."), ["1:04", "23:59:30", "5pm"], "the first three");
        assert_eq!(bare_times("Back by 5 p.m."), ["5 p.m."]);
        assert_eq!(bare_times("2026-11-22 00:04 it went live"), ["00:04"]);
        assert_eq!(bare_times("from 09:00 to 10:00 UTC"), ["09:00"]);
    }

    #[test]
    fn a_time_with_its_zone_or_in_code_passes() {
        for text in [
            "Live since 00:04 UTC.",
            "At 5pm (UTC), then 2026-11-22 00:04 UTC, and 01:04 UTC+1 for you.",
            "Run `sleep 10:30` and\n```\nat 12:00\n```\nthen 10:00 UTC.",
            "Port localhost:8080, ratio 16:9, v1:20, id 3:4, build 1.2:30, 12:300, 25:00, 3pmx, 13pm.",
            "Message 3313, then msg 2:5 and 2 pmol.",
        ] {
            assert!(bare_times(text).is_empty(), "{text}: {:?}", bare_times(text));
        }
    }

    #[test]
    fn an_unclosed_backtick_hides_only_its_paragraph() {
        assert_eq!(bare_times("a ` b 10:00\n\nthen 11:00"), ["11:00"]);
    }
}
