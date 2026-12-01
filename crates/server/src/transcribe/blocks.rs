//! Timed blocks: a transcript written as speech and pauses with their times, for voice messages,
//! files and the agents' `transcribe` alike. A block of speech runs from its first word to its last; a pause, from the
//! end of the speech before it to the start of the next, once no one speaks for `PAUSE` seconds; a block of speech that
//! runs long is cut at the end of a sentence. The quiet before the first word and after the last, from the start of the
//! stretch heard and to its end, is a pause too when it lasts as long, so the blocks span the whole stretch and show
//! where speech may have been missed. Each block is a line, its times first: `[0:12–0:31] …what was said.`, and a pause
//! `[0:31–0:36] …`. A recording heard as one block with no pause is written as its text alone: its times would say only
//! its length. Nothing heard is no block at all, however long the quiet.

use super::Word;

/// No word for this long, in seconds, is a pause.
pub const PAUSE: f64 = 2.0;
/// A block of speech this long, in seconds, ends at the next end of a sentence.
const LONG: f64 = 30.0;
/// A block of speech with no end of a sentence ends at a word past this, in seconds, whatever it is.
const LONGEST: f64 = 60.0;
/// What a pause says.
pub const QUIET: &str = "…";

/// A block: from and to, in seconds, and what was said (none for a pause).
#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub from: f64,
    pub to: f64,
    pub said: Option<String>,
}

/// Whether a word ends a sentence.
fn ends_sentence(word: &str) -> bool {
    word.trim_end_matches(['"', '\'', '»', '”', ')', '’']).ends_with(['.', '?', '!', '…', '。', '？', '！'])
}

/// The words (in the order said, their times from the recording's start) heard in the stretch `from` to `to` (in
/// seconds, as their times count them) as blocks of speech and pauses, the quiet at either end of it included.
pub fn blocks(words: &[Word], from: f64, to: f64) -> Vec<Block> {
    let mut blocks: Vec<Block> = Vec::new();
    let Some(first) = words.first() else { return blocks };
    if first.from - from >= PAUSE {
        blocks.push(Block { from, to: first.from, said: None });
    }
    let mut current: Option<(f64, f64, Vec<&str>)> = None;
    for word in words {
        if let Some((from, to, said)) = current.as_mut() {
            let length = *to - *from;
            let last = said.last().copied().unwrap_or_default();
            let pause = word.from - *to >= PAUSE;
            if pause || (length >= LONG && ends_sentence(last)) || length >= LONGEST {
                blocks.push(Block { from: *from, to: *to, said: Some(said.join(" ")) });
                if pause {
                    blocks.push(Block { from: *to, to: word.from, said: None });
                }
                current = None;
            }
        }
        match current.as_mut() {
            Some((_, to, said)) => {
                *to = word.to.max(*to);
                said.push(&word.text);
            }
            None => current = Some((word.from, word.to, vec![&word.text])),
        }
    }
    if let Some((from, last, said)) = current {
        blocks.push(Block { from, to: last, said: Some(said.join(" ")) });
        if to - last >= PAUSE {
            blocks.push(Block { from: last, to, said: None });
        }
    }
    blocks
}

/// Where to cut what was heard of a part of a file ending at `until` seconds, so that the next part starts at a whole
/// sentence: after the last end of a sentence in its last `tail` seconds (else at the longest silence between two words
/// there), midway to the next word. Answers how many of `words` to keep, and where the next part starts; all of them and
/// `until` when nothing was heard in that tail.
pub fn cut(words: &[Word], until: f64, tail: f64) -> (usize, f64) {
    let within = |i: &usize| words[*i].to >= until - tail;
    let next_start = |i: usize| words.get(i + 1).map_or(until, |next| next.from);
    let end = (0..words.len()).rev().filter(within).find(|i| ends_sentence(&words[*i].text)).or_else(|| {
        (0..words.len().saturating_sub(1))
            .filter(within)
            .max_by(|a, b| (words[a + 1].from - words[*a].to).total_cmp(&(words[b + 1].from - words[*b].to)))
    });
    match end {
        Some(i) => (i + 1, f64::midpoint(words[i].to, next_start(i)).min(until)),
        None => (words.len(), until),
    }
}

/// The blocks written out, a line each (`offset`: seconds added to their times); one block alone as its text.
pub fn written(blocks: &[Block], offset: f64) -> String {
    if let [Block { said: Some(said), .. }] = blocks {
        return said.clone();
    }
    lines(blocks, offset)
}

/// The blocks written out, a line each with its times, even one alone (`offset`: seconds added to their times).
pub fn lines(blocks: &[Block], offset: f64) -> String {
    blocks
        .iter()
        .map(|b| {
            format!("[{}–{}] {}", clock(b.from + offset), clock(b.to + offset), b.said.as_deref().unwrap_or(QUIET))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The words of a transcript, its times and pauses left out (for what learns from what someone said).
pub fn plain(transcript: &str) -> String {
    transcript
        .lines()
        .map(|line| match timed(line) {
            Some((_, said)) if said == QUIET => "",
            Some((_, said)) => said,
            None => line,
        })
        .filter(|line| !line.trim().is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// A line's times and what it says, if it is a block (`[0:12–0:31] …`).
fn timed(line: &str) -> Option<(&str, &str)> {
    let rest = line.strip_prefix('[')?;
    let (times, said) = rest.split_once("] ")?;
    let (from, to) = times.split_once('–')?;
    let a_time = |t: &str| !t.is_empty() && t.chars().all(|c| c.is_ascii_digit() || c == ':') && t.contains(':');
    (a_time(from) && a_time(to)).then_some((times, said))
}

/// A moment as a clock reads it, to the second (`0:08`, `1:02:30`).
pub fn clock(seconds: f64) -> String {
    #[allow(clippy::cast_possible_truncation)]
    let seconds = seconds.max(0.0).floor() as i64;
    if seconds >= 3600 {
        format!("{}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60)
    } else {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(words: &[(f64, f64, &str)]) -> Vec<Word> {
        words.iter().map(|(from, to, text)| Word { from: *from, to: *to, text: (*text).into() }).collect()
    }

    #[test]
    fn speech_and_pauses_with_their_times() {
        let words = said(&[(0.5, 0.9, "Call"), (1.0, 1.4, "Bo."), (4.0, 4.5, "Then"), (4.6, 5.2, "Cy.")]);
        let got = blocks(&words, 0.0, 5.5);
        assert_eq!(
            got,
            [
                Block { from: 0.5, to: 1.4, said: Some("Call Bo.".into()) },
                Block { from: 1.4, to: 4.0, said: None },
                Block { from: 4.0, to: 5.2, said: Some("Then Cy.".into()) },
            ]
        );
        assert_eq!(written(&got, 0.0), "[0:00–0:01] Call Bo.\n[0:01–0:04] …\n[0:04–0:05] Then Cy.");
        // From where a part of a file starts.
        assert_eq!(lines(&got[2..], 3600.0), "[1:00:04–1:00:05] Then Cy.");
        assert_eq!(plain(&written(&got, 0.0)), "Call Bo. Then Cy.");
        // One block alone: its text, with no times.
        assert_eq!(written(&blocks(&words[..2], 0.0, 1.5), 0.0), "Call Bo.");
        assert_eq!(lines(&blocks(&words[..2], 0.0, 1.5), 0.0), "[0:00–0:01] Call Bo.");
        assert_eq!(plain("Call Bo.\nThen [Cy] came."), "Call Bo. Then [Cy] came.");
        // Nothing heard: no block, however long the quiet.
        assert!(blocks(&[], 0.0, 60.0).is_empty() && written(&[], 0.0).is_empty());
    }

    #[test]
    fn the_quiet_at_either_end_is_a_pause_too() {
        let words = said(&[(4.0, 4.5, "Call"), (4.6, 5.2, "Bo.")]);
        let speech = Block { from: 4.0, to: 5.2, said: Some("Call Bo.".into()) };
        // Four seconds of quiet before the first word.
        let got = blocks(&words, 0.0, 6.0);
        assert_eq!(got, [Block { from: 0.0, to: 4.0, said: None }, speech.clone()]);
        assert_eq!(written(&got, 0.0), "[0:00–0:04] …\n[0:04–0:05] Call Bo.");
        assert_eq!(plain(&written(&got, 0.0)), "Call Bo.");
        // Twenty after the last.
        let got = blocks(&said(&[(0.3, 0.9, "Call"), (1.0, 1.4, "Bo.")]), 0.0, 21.4);
        assert_eq!(written(&got, 0.0), "[0:00–0:01] Call Bo.\n[0:01–0:21] …");
        // Both, in a stretch of a file (from 5:30 to 6:10): its own edges.
        let got = blocks(&said(&[(341.0, 341.5, "Call"), (341.6, 342.0, "Bo.")]), 330.0, 370.0);
        assert_eq!(written(&got, 0.0), "[5:30–5:41] …\n[5:41–5:42] Call Bo.\n[5:42–6:10] …");
        // Under two seconds at either end: no pause, and one block alone is its text.
        let got = blocks(&words, 2.1, 7.1);
        assert_eq!(got, [speech]);
        assert_eq!(written(&got, 0.0), "Call Bo.");
    }

    #[test]
    fn a_part_of_a_file_ends_at_a_whole_sentence() {
        let words = said(&[(1.0, 1.5, "One."), (250.0, 251.0, "Two."), (280.0, 281.0, "Three"), (295.0, 299.5, "four")]);
        // After "Two.", the last end of a sentence in the last minute, midway to "Three".
        assert_eq!(cut(&words, 300.0, 60.0), (2, 265.5));
        // None in the last 30 s: at the longest silence between two words there.
        assert_eq!(cut(&words, 300.0, 30.0), (3, 288.0));
        // Nothing heard in the tail: all of it, and on from where the part ended.
        assert_eq!(cut(&words[..1], 300.0, 60.0), (1, 300.0));
        assert_eq!(cut(&[], 300.0, 60.0), (0, 300.0));
    }

    #[test]
    fn a_long_block_ends_at_a_whole_sentence() {
        // Words every half second for 50 s, a sentence ending every 10 words (5 s): cut after the first end past 30 s.
        let words: Vec<Word> = (0..100)
            .map(|i| {
                let from = f64::from(i) * 0.5;
                Word { from, to: from + 0.4, text: if i % 10 == 9 { "end.".into() } else { "word".into() } }
            })
            .collect();
        let got = blocks(&words, 0.0, 50.0);
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(got[0].said.as_deref().unwrap().ends_with("end."));
        assert!((got[0].to - 34.9).abs() < 1e-9 && (got[1].from - 35.0).abs() < 1e-9, "{got:?}");
        // With no end of a sentence at all, a block still ends past a minute.
        let flat: Vec<Word> =
            (0..300).map(|i| Word { from: f64::from(i) * 0.5, to: f64::from(i) * 0.5 + 0.4, text: "word".into() }).collect();
        assert!(blocks(&flat, 0.0, 150.0).iter().all(|b| b.to - b.from <= LONGEST + 0.5));
        assert!(ends_sentence("fini.»") && ends_sentence("why?") && !ends_sentence("Dr"));
    }
}
