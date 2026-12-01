//! The admins' corrections (Settings → Transcription): a word or words the model writes wrongly, and what they should
//! be (a name it does not know, say: "Polybus" for "Polybius"), applied to every transcript before it is written:
//! voice messages, files and the agents' `transcribe` alike, what the server's command prints (`POLYBIUS_TRANSCRIBE`)
//! too. A voice message recorded live gets them once its parts are joined, so a correction may span two parts. A
//! correction matches whole words, whatever their case and the punctuation around them (kept), and its words may run
//! over several of the model's.

use polybius_protocol::Correction;

use super::Word;
use crate::{
    AppState,
    db::{set_setting, setting},
};

/// The installation's setting that keeps them (JSON).
pub(super) const SETTING: &str = "transcription_corrections";

/// The corrections the admins keep.
pub async fn kept(state: &AppState) -> Vec<Correction> {
    let text = setting(&state.accounts, SETTING).await.ok().flatten().unwrap_or_default();
    serde_json::from_str(&text).unwrap_or_default()
}

/// Keeps the corrections (none: the setting goes).
pub async fn keep(state: &AppState, corrections: &[Correction]) -> crate::error::ApiResult<()> {
    let text = serde_json::to_string(corrections).unwrap_or_default();
    set_setting(&state.accounts, SETTING, (!corrections.is_empty()).then_some(text.as_str())).await
}

/// A word as compared: its letters and digits, the punctuation around it left out, in lower case.
fn core(word: &str) -> String {
    word.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase()
}

/// The words, each correction applied where its words come in a row (the earliest first, the longest first where two
/// start at the same word): one word takes their place, from the first one's start to the last one's end, with the
/// punctuation before the first and after the last.
pub fn apply(corrections: &[Correction], words: &mut Vec<Word>) {
    let wanted: Vec<(Vec<String>, &str)> = corrections
        .iter()
        .map(|c| (c.wrong.split_whitespace().map(core).collect::<Vec<_>>(), c.right.trim()))
        .filter(|(wrong, right)| !wrong.is_empty() && wrong.iter().all(|w| !w.is_empty()) && !right.is_empty())
        .collect();
    if wanted.is_empty() {
        return;
    }
    let cores: Vec<String> = words.iter().map(|w| core(&w.text)).collect();
    let mut out = Vec::with_capacity(words.len());
    let mut i = 0;
    while i < words.len() {
        let found = wanted
            .iter()
            .filter(|(wrong, _)| cores.get(i..i + wrong.len()).is_some_and(|here| here == wrong.as_slice()))
            .max_by_key(|(wrong, _)| wrong.len());
        let Some((wrong, right)) = found else {
            out.push(words[i].clone());
            i += 1;
            continue;
        };
        let (first, last) = (&words[i], &words[i + wrong.len() - 1]);
        let before: String = first.text.chars().take_while(|c| !c.is_alphanumeric()).collect();
        let after: String = {
            let mut tail: Vec<char> = last.text.chars().rev().take_while(|c| !c.is_alphanumeric()).collect();
            tail.reverse();
            tail.into_iter().collect()
        };
        out.push(Word { from: first.from, to: last.to, text: format!("{before}{right}{after}") });
        i += wrong.len();
    }
    *words = out;
}

/// `text` (a transcript as plain text: what the server's command prints), each correction applied as `apply` does,
/// the spaces and line breaks between the words kept (those after a correction's last word follow it).
pub fn apply_to_text(corrections: &[Correction], text: &str) -> String {
    // Each word with the spaces before it, and where it is among them (its `from` and `to`), to find them again.
    let mut spaces = Vec::new();
    let mut words = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let word_at = rest.find(|c: char| !c.is_whitespace()).unwrap_or(rest.len());
        let (space, after) = rest.split_at(word_at);
        if after.is_empty() {
            spaces.push(space);
            break;
        }
        let word_len = after.find(char::is_whitespace).unwrap_or(after.len());
        #[allow(clippy::cast_precision_loss)]
        let at = words.len() as f64;
        spaces.push(space);
        words.push(Word { from: at, to: at, text: after[..word_len].to_owned() });
        rest = &after[word_len..];
    }
    let count = words.len();
    apply(corrections, &mut words);
    let mut out = String::with_capacity(text.len());
    for word in &words {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        out.push_str(spaces[word.from as usize]);
        out.push_str(&word.text);
    }
    // (What follows the last word: the text's end.)
    if spaces.len() > count {
        out.push_str(spaces[count]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<Word> {
        text.split_whitespace()
            .enumerate()
            .map(|(i, w)| Word { from: i as f64, to: i as f64 + 0.5, text: w.into() })
            .collect()
    }

    fn text(words: &[Word]) -> String {
        words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ")
    }

    fn correction(wrong: &str, right: &str) -> Correction {
        Correction { wrong: wrong.into(), right: right.into() }
    }

    #[test]
    fn a_correction_takes_whole_words_in_any_case_keeping_the_punctuation() {
        let corrections = [correction("polybus", "Polybius"), correction("Poly bius", "Polybius"), correction("Ada", "Ada Lovelace")];
        let mut heard = words("I use Polybus, and «poly bius» too. Polybuses are other things; ada?");
        apply(&corrections, &mut heard);
        assert_eq!(text(&heard), "I use Polybius, and «Polybius» too. Polybuses are other things; Ada Lovelace?");
        // The words joined into one span from the first's start to the last's end.
        let joined = heard.iter().find(|w| w.text == "«Polybius»").unwrap();
        assert_eq!((joined.from, joined.to), (4.0, 5.5));
    }

    #[test]
    fn the_longest_correction_starting_at_a_word_wins() {
        let corrections = [correction("Bo", "Beau"), correction("Bo Cy", "Bocy")];
        let mut heard = words("Bo Cy and Bo.");
        apply(&corrections, &mut heard);
        assert_eq!(text(&heard), "Bocy and Beau.");
        // Nothing to apply, or nothing that could match: unchanged.
        let mut same = words("Bo Cy");
        apply(&[], &mut same);
        apply(&[correction("  ", "x"), correction("Bo", " ")], &mut same);
        assert_eq!(text(&same), "Bo Cy");
    }

    #[test]
    fn a_plain_text_is_corrected_its_spaces_and_lines_kept() {
        let corrections = [correction("polybus", "Polybius"), correction("Bo Cy", "Bocy")];
        let printed = "  Polybus is here.\n\nAsk bo\ncy, and polybus!  \n";
        assert_eq!(apply_to_text(&corrections, printed), "  Polybius is here.\n\nAsk Bocy, and Polybius!  \n");
        assert_eq!(apply_to_text(&corrections, ""), "");
        assert_eq!(apply_to_text(&corrections, " \n "), " \n ");
        assert_eq!(apply_to_text(&[], "Polybus  stays"), "Polybus  stays");
    }
}
