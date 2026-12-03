//! The identifiers tests name messages and files by: the message or the file once numbered `n` (as the server's tests
//! name theirs, `ids::m` and `ids::f`), so that a test reads as plainly as numbers did.

use polybius_protocol::{Id, Kind, MessageAt};

/// The message once numbered `n`.
pub fn m(n: i64) -> Id {
    Id::of_number(Kind::Message, n)
}

/// The file once numbered `n`.
pub fn f(n: i64) -> Id {
    Id::of_number(Kind::Attachment, n)
}

/// The message once numbered `n`, posted at the moment `n`: as a read mark names it.
pub fn at(n: i64) -> MessageAt {
    MessageAt { id: m(n), at: n }
}
