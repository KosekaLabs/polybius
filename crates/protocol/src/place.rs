//! Places. A conversation is a tree: its messages outside threads, and under any of them a thread of replies (a reply
//! to a reply goes into the same thread: a thread does not nest). A place is one branch of it: the conversation outside
//! threads, or one thread. What is said of messages (who has read how far, what is new, what is being written, where an
//! agent works) is said once, of a place, by the server and the page alike. What differs between the two kinds of
//! place is here too: a thread's first message shows in both (`shows`), and a thread is followed only by some
//! (`follows_thread`), where everyone in a conversation follows it outside threads.

use crate::{Id, Message};

/// A place: a conversation, and the thread in it (its first message's id), or none for the conversation outside
/// threads.
pub type Place = (Id, Option<Id>);

/// Whether `place` shows the message `id`, written in the place `written`: a place shows what was written in it, and
/// a thread shows its first message too (written outside threads).
pub fn shows(place: Place, id: Id, written: Place) -> bool {
    place.0 == written.0 && (place.1 == written.1 || (written.1.is_none() && place.1 == Some(id)))
}

/// Two places in a fixed order, to list places the same way every time: by conversation, then the conversation outside
/// threads before its threads, then by thread (each by its identifier's text: an order that means nothing more).
pub fn listing_order(a: &Place, b: &Place) -> std::cmp::Ordering {
    (a.0.as_str(), a.1.as_ref().map(Id::as_str)).cmp(&(b.0.as_str(), b.1.as_ref().map(Id::as_str)))
}

impl Message {
    /// The place it was written in.
    pub fn place(&self) -> Place {
        (self.channel_id, self.thread_root)
    }

    /// Whether `place` shows it (`shows`).
    pub fn shown_in(&self, place: Place) -> bool {
        shows(place, self.id, self.place())
    }

    /// The places that show it: where it was written, and, for a message outside threads, the thread it begins (or
    /// may begin).
    pub fn places(&self) -> Vec<Place> {
        let mut places = vec![self.place()];
        if self.thread_root.is_none() {
            places.push((self.channel_id, Some(self.id)));
        }
        places
    }
}

/// Whether a thread is a person's, so that its replies may be new to them: any thread of a direct conversation
/// (`direct`); elsewhere, one whose first message they wrote (`began`) or one they have read in (`read_in`: opened,
/// or replied, so they have a read mark there). In a thread that is not theirs, only a reply that mentions them
/// (`mentions`) is new to them. The server and the page count what is unread by this one rule.
pub fn follows_thread(direct: bool, began: bool, read_in: bool) -> bool {
    direct || began || read_in
}

/// Whether `body` mentions `username`: `@` and the whole handle (letters, digits, `.`, `_`, `-`, without a final `.`),
/// letters' case aside, as the page marks them, so `@claude.smith` is someone else, and `me@claude.ai` is no mention at
/// all. No one is mentioned by an `@` alone.
pub fn mentions(body: &str, username: &str) -> bool {
    if username.is_empty() {
        return false;
    }
    let (lower, username) = (body.to_lowercase(), username.to_lowercase());
    lower.match_indices('@').any(|(at, _)| {
        let before_ok = lower[..at].chars().last().is_none_or(|c| !c.is_alphanumeric());
        let after = &lower[at + 1..];
        let len = after.find(|c: char| !(c.is_ascii_alphanumeric() || "._-".contains(c))).unwrap_or(after.len());
        before_ok && after[..len].trim_end_matches('.') == username
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thread_shows_its_first_message_and_its_replies() {
        let m = |n| crate::Id::of_number(crate::Kind::Message, n);
        let (c1, c2) = (crate::Id::of_number(crate::Kind::Channel, 1), crate::Id::of_number(crate::Kind::Channel, 2));
        // Outside threads: the conversation's messages that are no reply.
        assert!(shows((c1, None), m(3), (c1, None)));
        assert!(!shows((c1, None), m(2), (c1, Some(m(1)))));
        assert!(!shows((c1, None), m(3), (c2, None)));
        // A thread: its first message and its replies, nothing else.
        assert!(shows((c1, Some(m(1))), m(1), (c1, None)));
        assert!(shows((c1, Some(m(1))), m(2), (c1, Some(m(1)))));
        assert!(!shows((c1, Some(m(1))), m(3), (c1, None)));
        assert!(!shows((c1, Some(m(1))), m(5), (c1, Some(m(3)))));
        assert!(!shows((c2, Some(m(1))), m(1), (c1, None)));
    }

    #[test]
    fn a_whole_handle_is_a_mention() {
        assert!(mentions("hey @claude, help", "claude"));
        assert!(mentions("@Claude?", "claude"));
        assert!(mentions("thanks @claude.", "claude"));
        assert!(mentions("(@bo)", "bo"));
        // A longer handle is someone else, and an address is no mention.
        assert!(!mentions("@bob, the usual place?", "bo"));
        assert!(!mentions("@claudette hi", "claude"));
        assert!(!mentions("@claude.smith can you review it?", "claude"));
        assert!(!mentions("mail me at me@claude.ai", "claude"));
        assert!(!mentions("hello", "claude"));
        // Nor is an `@` alone anyone's.
        assert!(!mentions("see you @ noon", ""));
    }

    #[test]
    fn a_thread_is_ones_own_in_a_direct_conversation_or_begun_or_read_in() {
        assert!(follows_thread(true, false, false));
        assert!(follows_thread(false, true, false));
        assert!(follows_thread(false, false, true));
        assert!(!follows_thread(false, false, false));
    }
}
