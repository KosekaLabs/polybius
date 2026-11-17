//! Word suggestions for the keyboard of Polybius's web client (`POST /api/suggest`), when its person chose the "smart"
//! ones: from what is typed before the caret in a conversation, up to three words to write next, or the end of the word
//! under way, which the server works out from the messages the person may read.

use serde::{Deserialize, Serialize};

use crate::Id;

/// How many characters before the caret the server reads, at most (the rest is left out from the start).
pub const MAX_BEFORE: usize = 400;
/// How many suggestions the server gives, at most.
pub const MAX_SUGGESTIONS: usize = 3;

/// What `POST /api/suggest` takes: the conversation written in (a thread of it, if `thread_root`), and the text of the
/// message being written up to the caret (its end, `MAX_BEFORE` characters at most). The server keeps none of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuggestRequest {
    pub channel_id: Id,
    #[serde(default)]
    pub thread_root: Option<Id>,
    pub before: String,
}

/// What it answers: up to `MAX_SUGGESTIONS` words, or short phrases, the best first, each as it is usually written;
/// each one completes the word under way (if the text does not end with a space) or comes after it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Suggestions {
    pub words: Vec<String>,
}
