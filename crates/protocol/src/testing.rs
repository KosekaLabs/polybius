//! The identifiers tests name records by: the one the record once numbered `n` carries (`Id::of_number`), so that a
//! test reads as plainly as numbers did, and every crate's tests name the same record the same way. For tests only:
//! the protocol's own, and those of the crates that turn its `testing` feature on (the server's and the web's).

use crate::{Id, Kind, MessageAt};

/// The parties once numbered 1 to 9, as constants (`PARTY[n - 1]` is `u(n)`): for a test that names its fixture's
/// parties by constants (`const ADA: Id = PARTY[0];`).
pub const PARTY: [Id; 9] = [
    Id::constant("1whtsi9ed62m"),
    Id::constant("8bha1d9o3190"),
    Id::constant("i0yofyljcuf5"),
    Id::constant("5ombsnk6zjkk"),
    Id::constant("67m3q4tdhbqk"),
    Id::constant("vg92myjs23la"),
    Id::constant("bb5pbwgabcbs"),
    Id::constant("vk3alz68zstl"),
    Id::constant("9oxzf32sj53a"),
];

/// The party (a person or an agent) once numbered `n`.
pub fn u(n: i64) -> Id {
    Id::of_number(Kind::User, n)
}

/// The workspace once numbered `n`: an installation's first is `w(1)`.
pub fn w(n: i64) -> Id {
    Id::of_number(Kind::Workspace, n)
}

/// The channel (or direct conversation) once numbered `n`.
pub fn c(n: i64) -> Id {
    Id::of_number(Kind::Channel, n)
}

/// The message (or, as `Kind::Message` says, the thread or the request) once numbered `n`.
pub fn m(n: i64) -> Id {
    Id::of_number(Kind::Message, n)
}

/// The file once numbered `n`.
pub fn f(n: i64) -> Id {
    Id::of_number(Kind::Attachment, n)
}

/// The terminal once numbered `n`.
pub fn terminal(n: i64) -> Id {
    Id::of_number(Kind::Terminal, n)
}

/// The model provider once numbered `n`.
pub fn provider(n: i64) -> Id {
    Id::of_number(Kind::Provider, n)
}

/// The device once numbered `n`.
pub fn device(n: i64) -> Id {
    Id::of_number(Kind::Device, n)
}

/// The memory once numbered `n`.
pub fn memory(n: i64) -> Id {
    Id::of_number(Kind::Memory, n)
}

/// The message once numbered `n`, posted at the moment `n`: as a read mark names it.
pub fn at(n: i64) -> MessageAt {
    MessageAt { id: m(n), at: n }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_constant_parties_are_those_once_numbered_one_to_nine() {
        for (n, party) in (1..).zip(PARTY) {
            assert_eq!(party, u(n), "{n}");
        }
    }
}
