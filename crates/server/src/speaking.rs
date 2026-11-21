//! Agents speak only through their tools. What an agent with its workspace tools writes outside any tool call as a turn
//! ends (its final text) is never posted, and no one sees it: it stays in its session's own record. Polybius never
//! forces an answer, and never tells people that an agent did not answer: answering at once is a rule of the agents'
//! conduct (see `conduct`), not something Polybius makes happen.
//!
//! When a turn ends with such text, Polybius says so to the agent, but never by starting a turn for it (that turn
//! could end the same way, and so on): it puts a short note of its own before the next input that seat's session
//! receives anyway (the notice of a message, a wake-up, a look, a note of Polybius's), once, and forgets it then. A
//! turn that ends with nothing, or only the word quiet, is no such text. An agent without its tools, or only talking,
//! has no other way to speak: its final text is still posted.
//!
//! Its last turn's end may also have found changes it left uncommitted in its copies: Polybius commits them as they
//! were, under a message of its own, and its next input says that too (`swept`), so it commits its work itself next
//! time, with a message that says what it is.

use std::{
    collections::{BTreeSet, HashMap},
    sync::{LazyLock, Mutex, PoisonError},
};

use crate::jobs::Seat;

/// What the agent is told, before the next input after a turn that ended with text outside a tool call.
pub const NOTE: &str = "Your last turn ended with text written outside a tool call; nobody saw it. Speak only through \
                        your tools, or say nothing.";

/// What its next input says of a seat's last turn, not told yet.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Due {
    /// The turn ended with text outside a tool call.
    free_text: bool,
    /// The channels where Polybius committed what it had left uncommitted (their names).
    swept: BTreeSet<String>,
}

impl Due {
    /// Whether there is anything to say.
    pub fn any(&self) -> bool {
        self.free_text || !self.swept.is_empty()
    }

    fn merge(&mut self, other: Self) {
        self.free_text |= other.free_text;
        self.swept.extend(other.swept);
    }
}

/// The seats whose session has something to be told, not told yet.
static DUE: LazyLock<Mutex<HashMap<Seat, Due>>> = LazyLock::new(Default::default);

fn due() -> std::sync::MutexGuard<'static, HashMap<Seat, Due>> {
    DUE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether a turn's final text is text the agent wrote outside a tool call: anything but nothing, or the word quiet.
pub fn is_free_text(text: &str) -> bool {
    !crate::agents::quiet(text)
}

/// A turn of the session in `at` ended with `text` as its final text (an agent that speaks through its tools, the turn
/// neither failed nor stopped): if it is text outside a tool call, the next input there carries the note. Nothing is
/// sent now.
pub fn turn_ended(at: Seat, text: &str) {
    if is_free_text(text) {
        due().entry(at).or_default().free_text = true;
    }
}

/// A turn of the session in `at` ended with changes left uncommitted in its copy of `channel` (its name), which
/// Polybius committed as they were: the next input there says so. Nothing is sent now.
pub fn swept(at: Seat, channel: &str) {
    due().entry(at).or_default().swept.insert(channel.to_owned());
}

/// What the next input to the session in `at` is to say first; forgotten then (see `keep` if that input could not be
/// sent).
pub fn take(at: Seat) -> Due {
    due().remove(&at).unwrap_or_default()
}

/// The input that was to say `said` for `at` could not be sent: the next one says it.
pub fn keep(at: Seat, said: Due) {
    if said.any() {
        due().entry(at).or_default().merge(said);
    }
}

/// `input` as the session receives it: after Polybius's notes, when any are due (`due`).
pub fn with_note(due: &Due, input: &str) -> String {
    let mut notes = Vec::new();
    if due.free_text {
        notes.push(format!("A note from Polybius: {NOTE}"));
    }
    if !due.swept.is_empty() {
        let channels: Vec<String> = due.swept.iter().map(|c| format!("#{c}")).collect();
        notes.push(format!(
            "A note from Polybius: your last turn ended with changes left uncommitted in {}: Polybius committed them as \
             they were, under a message of its own. Commit your work yourself before a turn ends, with a message that \
             says what it is (and nothing you do not mean to keep).",
            channels.join(", ")
        ));
    }
    if notes.is_empty() {
        return input.to_owned();
    }
    format!("{}\n\n{input}", notes.join("\n\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_text_is_noted_once_for_the_next_input() {
        let at = Seat::new((93_001, Some(5)), 7);
        // Nothing, or only quiet: no text outside a tool call, nothing to note.
        for said in ["", "  ", "quiet", "Quiet.", "**quiet**"] {
            turn_ended(at, said);
            assert!(!take(at).any(), "{said:?}");
        }
        // Words: noted, and nothing is sent for it now; the next input carries the note, the one after does not.
        turn_ended(at, "Done: the logo is updated.");
        let due = take(at);
        assert!(due.any());
        assert_eq!(with_note(&due, "Ada wrote to you."), format!("A note from Polybius: {NOTE}\n\nAda wrote to you."));
        assert!(!take(at).any(), "told once");
        assert_eq!(with_note(&Due::default(), "Ada wrote to you."), "Ada wrote to you.");
        // An input that could not be sent leaves it for the next one.
        turn_ended(at, "Sent.");
        let due = take(at);
        keep(at, due);
        assert!(take(at).any() && !take(at).any());
        // Each seat's session apart: another place's, another agent's in the same place.
        turn_ended(at, "Here.");
        assert!(!take(Seat::new((93_001, None), 7)).any() && !take(Seat::new((93_001, Some(5)), 8)).any() && take(at).any());
        assert!(NOTE.starts_with("Your last turn ended with text written outside a tool call; nobody saw it."));
    }

    #[test]
    fn changes_committed_for_it_are_said_once_with_their_channels() {
        let at = Seat::new((93_002, Some(5)), 7);
        swept(at, "engine");
        swept(at, "docs");
        swept(at, "engine");
        let due = take(at);
        let said = with_note(&due, "Ada wrote to you.");
        assert!(said.contains("left uncommitted in #docs, #engine: Polybius committed them"), "{said}");
        assert!(said.ends_with("\n\nAda wrote to you."), "{said}");
        assert!(!take(at).any(), "told once");
        // Both at once: the note on its final text first.
        turn_ended(at, "Done.");
        swept(at, "engine");
        let said = with_note(&take(at), "Go.");
        assert!(said.starts_with(&format!("A note from Polybius: {NOTE}\n\nA note from Polybius: your last turn")), "{said}");
        // Kept when it could not be sent, merged with what came since.
        swept(at, "docs");
        let due = take(at);
        turn_ended(at, "Hm.");
        keep(at, due);
        let said = with_note(&take(at), "Go.");
        assert!(said.contains(NOTE) && said.contains("in #docs:"), "{said}");
    }
}
