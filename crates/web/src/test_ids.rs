//! The identifiers tests name people, workspaces, channels, messages, files and terminals by: the one once numbered `n` (as the
//! server's tests name theirs, `ids::u`, `ids::c`, `ids::m` and `ids::f`), so that a test reads as plainly as numbers
//! did.

use polybius_protocol::{Id, Kind, MessageAt};

/// The person (or agent) once numbered `n`.
pub fn u(n: i64) -> Id {
    Id::of_number(Kind::User, n)
}

/// The workspace once numbered `n`.
pub fn w(n: i64) -> Id {
    Id::of_number(Kind::Workspace, n)
}

/// The channel (or direct conversation) once numbered `n`.
pub fn c(n: i64) -> Id {
    Id::of_number(Kind::Channel, n)
}

/// The message once numbered `n`.
pub fn m(n: i64) -> Id {
    Id::of_number(Kind::Message, n)
}

/// The file once numbered `n`.
pub fn f(n: i64) -> Id {
    Id::of_number(Kind::Attachment, n)
}

/// The terminal once numbered `n`.
pub fn t(n: i64) -> Id {
    Id::of_number(Kind::Terminal, n)
}

/// The message once numbered `n`, posted at the moment `n`: as a read mark names it.
pub fn at(n: i64) -> MessageAt {
    MessageAt { id: m(n), at: n }
}
