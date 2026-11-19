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

use std::{
    collections::HashSet,
    sync::{LazyLock, Mutex, PoisonError},
};

use crate::jobs::Seat;

/// What the agent is told, before the next input after a turn that ended with text outside a tool call.
pub const NOTE: &str = "Your last turn ended with text written outside a tool call; nobody saw it. Speak only through \
                        your tools, or say nothing.";

/// The seats whose session's last turn ended with text outside a tool call, not told yet.
static NOTED: LazyLock<Mutex<HashSet<Seat>>> = LazyLock::new(Default::default);

fn noted() -> std::sync::MutexGuard<'static, HashSet<Seat>> {
    NOTED.lock().unwrap_or_else(PoisonError::into_inner)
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
        noted().insert(at);
    }
}

/// Whether the next input to the session in `at` is to carry the note; forgotten then (see `keep` if that input could
/// not be sent).
pub fn take(at: Seat) -> bool {
    noted().remove(&at)
}

/// The input that was to carry the note for `at` could not be sent: the next one carries it.
pub fn keep(at: Seat) {
    noted().insert(at);
}

/// `input` as the session receives it: after the note, when one is due (`due`).
pub fn with_note(due: bool, input: &str) -> String {
    if due { format!("A note from Polybius: {NOTE}\n\n{input}") } else { input.to_owned() }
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
            assert!(!take(at), "{said:?}");
        }
        // Words: noted, and nothing is sent for it now; the next input carries the note, the one after does not.
        turn_ended(at, "Done: the logo is updated.");
        assert!(take(at));
        assert_eq!(with_note(true, "Ada wrote to you."), format!("A note from Polybius: {NOTE}\n\nAda wrote to you."),);
        assert!(!take(at), "told once");
        assert_eq!(with_note(false, "Ada wrote to you."), "Ada wrote to you.");
        // An input that could not be sent leaves it for the next one.
        turn_ended(at, "Sent.");
        assert!(take(at));
        keep(at);
        assert!(take(at) && !take(at));
        // Each seat's session apart: another place's, another agent's in the same place.
        turn_ended(at, "Here.");
        assert!(!take(Seat::new((93_001, None), 7)) && !take(Seat::new((93_001, Some(5)), 8)) && take(at));
        assert!(NOTE.starts_with("Your last turn ended with text written outside a tool call; nobody saw it."));
    }
}
