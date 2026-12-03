//! An agent's memory, as Polybius keeps it for each of its agents: what happened (**episodes**: who, when, where, with
//! links), what is true now (**facts**: each under a key, and writing the same key again replaces the text, the old one
//! kept as a revision) and how things are done here (**skills**: a slug, a line saying what it is for, a Markdown
//! body). Each memory has an **audience**, whose sessions may recall it: the whole workspace, one channel, one member
//! (private to them), or the agent itself; and it may be **about** someone (its subject), who can always see, correct
//! and erase it. A memory written for the workspace while the agent works for someone who is not a head is
//! **proposed**, and is recalled only once a head accepts it; so is everything an import brings.
//!
//! Who sees what, in the app: the workspace's memories, everyone (heads change them); a channel's, its members and
//! the heads (its leads and the heads change them); a member's private ones, that member alone (the heads see only how
//! many there are); the agent's own, the heads. The server says, with each memory it sends, what the one asking may do
//! with it (`may_edit`, `may_erase`).

use serde::{Deserialize, Serialize};

use crate::{OldId, Timestamp};

/// What a memory is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryKind {
    /// What happened: never changed, a correction is a new one.
    Episode,
    /// What is true now, under a key: written again, it replaces.
    Fact,
    /// How to do something here, under a slug: written again, it replaces.
    Skill,
}

impl MemoryKind {
    /// As it is kept, and as the tools name it: `episode`, `fact`, `skill`.
    pub fn id(self) -> &'static str {
        match self {
            MemoryKind::Episode => "episode",
            MemoryKind::Fact => "fact",
            MemoryKind::Skill => "skill",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "episode" => Some(MemoryKind::Episode),
            "fact" => Some(MemoryKind::Fact),
            "skill" => Some(MemoryKind::Skill),
            _ => None,
        }
    }

    /// Whether writing it again under its key replaces it (facts and skills).
    pub fn replaces(self) -> bool {
        self != MemoryKind::Episode
    }
}

/// Whose sessions may recall a memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Audience {
    /// Everyone's.
    Workspace,
    /// One channel's members' (and the heads').
    Channel,
    /// One member's alone.
    Member,
    /// The agent's own notes, recalled whoever it works for.
    Agent,
}

impl Audience {
    /// As it is kept: `workspace`, `channel`, `member`, `agent`.
    pub fn id(self) -> &'static str {
        match self {
            Audience::Workspace => "workspace",
            Audience::Channel => "channel",
            Audience::Member => "member",
            Audience::Agent => "agent",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "workspace" => Some(Audience::Workspace),
            "channel" => Some(Audience::Channel),
            "member" => Some(Audience::Member),
            "agent" => Some(Audience::Agent),
            _ => None,
        }
    }
}

/// Where a memory stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryStatus {
    /// Recalled.
    Active,
    /// Waiting for someone who may to accept it (a head, for the workspace's): not recalled until then.
    Proposed,
    /// Forgotten (with why): never recalled again, kept for its history.
    Forgotten,
}

impl MemoryStatus {
    pub fn id(self) -> &'static str {
        match self {
            MemoryStatus::Active => "active",
            MemoryStatus::Proposed => "proposed",
            MemoryStatus::Forgotten => "forgotten",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "active" => Some(MemoryStatus::Active),
            "proposed" => Some(MemoryStatus::Proposed),
            "forgotten" => Some(MemoryStatus::Forgotten),
            _ => None,
        }
    }
}

/// One memory, as the app shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Memory {
    pub id: OldId,
    /// The agent whose memory it is.
    pub agent_id: OldId,
    pub kind: MemoryKind,
    /// A fact's key, a skill's slug (none for an episode).
    pub key: Option<String>,
    /// A skill's line saying what it is for.
    #[serde(default)]
    pub summary: Option<String>,
    pub text: String,
    pub audience: Audience,
    /// The channel of a channel's memory, the member of a private one.
    pub audience_id: Option<OldId>,
    /// Whom it is about, if anyone: they can always see, correct and erase it.
    pub subject_id: Option<OldId>,
    /// When a commitment comes due ("tell Bo when the build passes"), if it is one.
    #[serde(default)]
    pub due_at: Option<Timestamp>,
    /// Where it was written: the conversation, its thread, a message.
    pub source_channel: Option<OldId>,
    pub source_thread: Option<OldId>,
    pub source_message: Option<OldId>,
    /// For whom the agent was working when it wrote it.
    pub asked_by: Option<OldId>,
    /// Who wrote its text as it is now: the agent, or a person who corrected it.
    pub written_by: Option<OldId>,
    /// Pinned facts are always in the agent's core memory.
    pub pinned: bool,
    pub status: MemoryStatus,
    /// Brought by an import of the agent's old memory file.
    #[serde(default)]
    pub imported: bool,
    /// How many times its text was written (1 at first).
    pub revision: u32,
    /// Why it was forgotten, for a forgotten one.
    #[serde(default)]
    pub reason: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    /// Whether the one asking may change it: correct, pin, forget, and decide it when proposed.
    #[serde(default)]
    pub may_edit: bool,
    /// Whether the one asking may erase it for good (it is about them, or theirs alone).
    #[serde(default)]
    pub may_erase: bool,
    /// Whether the one asking may change its audience's memories: pin it, and accept or reject it when proposed (whom
    /// it is about may correct, forget and erase it, but not that).
    #[serde(default)]
    pub may_decide: bool,
}

/// An earlier text of a memory (`GET /api/memories/{id}/history`, newest first): who wrote it and when, who replaced
/// it and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryRevision {
    pub revision: u32,
    pub text: String,
    #[serde(default)]
    pub summary: Option<String>,
    pub written_by: Option<OldId>,
    pub written_at: Timestamp,
    pub replaced_by: Option<OldId>,
    pub replaced_at: Timestamp,
    #[serde(default)]
    pub reason: Option<String>,
    /// Polybius wrote it (as its links followed a renamed channel), not `written_by`.
    #[serde(default)]
    pub by_polybius: bool,
}

/// How many private memories of a member's an agent has (the heads see the counts, never the memories).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrivateCount {
    pub member_id: OldId,
    pub count: u32,
}

/// What `GET /api/agents/{id}/memory` answers (the heads only): the memories they may see, as asked (by kind, by
/// audience, by status, searched), and how many private ones each member has.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryList {
    pub memories: Vec<Memory>,
    #[serde(default)]
    pub private: Vec<PrivateCount>,
    /// How many proposals wait for the one asking to decide them.
    #[serde(default)]
    pub proposed: u32,
}

/// What `PATCH /api/memories/{id}` takes: a corrected text (a fact's or a skill's: an episode is never changed), a
/// skill's new line, or pinned or not. What is left out stays.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditMemory {
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub pinned: Option<bool>,
}

/// What `POST /api/memories/{id}/forget` takes: why.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgetMemory {
    pub reason: String,
}

/// What `POST /api/agents/{id}/memory/decide` takes: proposals to accept, or to reject (a rejected one is erased).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecideMemories {
    pub ids: Vec<OldId>,
    pub accept: bool,
}

/// What deciding proposals did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decided {
    pub accepted: u32,
    pub rejected: u32,
    /// Those the one asking may not decide, or no longer proposals.
    pub skipped: u32,
}

/// Where an agent's memory comes from (`GET` and `PUT /api/agents/{id}/memory/source`, the heads only): Polybius's
/// (its core written for each session, its tools to remember, recall and forget), or the agent's own file, as before.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemorySource {
    pub polybius: bool,
    /// Whether the agent has an old memory file to import (only `polybius` is read when sent).
    #[serde(default)]
    pub old_file: bool,
    /// The latest import of that file, if any (ignored when sent).
    #[serde(default)]
    pub import: Option<MemoryImport>,
    /// How large its own memory file is, in bytes, while its memory is that file (ignored when sent).
    #[serde(default)]
    pub own_file: Option<u64>,
}

/// From how large an agent's own memory file, read whole into every session and each of its turns, it is said to be
/// large (to the agent, and to the heads): 32 KB, some 8,000 tokens.
pub const LARGE_MEMORY_FILE: u64 = 32 * 1024;

/// An import of an agent's old memory file: one job of the agent itself, the file read only, sorting it into
/// proposals.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryImport {
    /// Whether it still runs.
    pub running: bool,
    pub started_at: Timestamp,
    #[serde(default)]
    pub finished_at: Option<Timestamp>,
    /// The file's parts, and how many are done.
    pub parts: u32,
    pub done: u32,
    /// How many proposals it made so far.
    pub proposed: u32,
    /// What the agent said at the end of each part (notes that belong in a channel's own files, say).
    #[serde(default)]
    pub notes: Vec<String>,
    /// What went wrong, if something did.
    #[serde(default)]
    pub problem: Option<String>,
}

/// What `GET /api/agents/{id}/memory/core` answers (the heads only): the core the agent would be given now, for a
/// place and the person it would work for. A member's private memories show only to themselves: for anyone else,
/// they are counted, not shown.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryCore {
    pub text: String,
    /// About how many tokens it holds (it is kept under `CORE_TOKENS`).
    pub tokens: u32,
    /// How many private memories of the person's were left out of this preview.
    #[serde(default)]
    pub hidden: u32,
}

/// About how many tokens a core may hold.
pub const CORE_TOKENS: usize = 1_500;
/// The longest a memory's text may be, in characters (a skill's body: `MAX_SKILL`).
pub const MAX_MEMORY: usize = 4_000;
pub const MAX_SKILL: usize = 16_000;
/// The longest a key or a slug may be.
pub const MAX_KEY: usize = 80;

/// A key or a slug as it is kept: trimmed, lowercase, made of letters, digits, `.`, `-` and `_` (a space becomes a
/// `-`), `MAX_KEY` characters at most, never empty.
pub fn clean_key(raw: &str) -> Result<String, &'static str> {
    let key: String = raw.trim().to_lowercase().chars().map(|c| if c.is_whitespace() { '-' } else { c }).collect();
    if key.is_empty() {
        return Err("A key cannot be empty.");
    }
    if key.chars().count() > MAX_KEY {
        return Err("A key is 80 characters at most.");
    }
    if !key.chars().all(|c| c.is_alphanumeric() || ".-_".contains(c)) {
        return Err("A key is made of letters, digits, dots, hyphens and underscores.");
    }
    Ok(key)
}

/// A memory's text as it is kept: trimmed, not empty, not longer than its kind allows.
pub fn clean_text(kind: MemoryKind, raw: &str) -> Result<String, &'static str> {
    let text = raw.trim();
    if text.is_empty() {
        return Err("A memory cannot be empty.");
    }
    let most = if kind == MemoryKind::Skill { MAX_SKILL } else { MAX_MEMORY };
    if text.chars().count() > most {
        return Err(if kind == MemoryKind::Skill {
            "A skill is 16,000 characters at most."
        } else {
            "A memory is 4,000 characters at most."
        });
    }
    Ok(text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_kept_tidy() {
        assert_eq!(clean_key(" Bo.Language "), Ok("bo.language".into()));
        assert_eq!(clean_key("release plan"), Ok("release-plan".into()));
        assert!(clean_key("").is_err());
        assert!(clean_key("a/b").is_err());
        assert!(clean_key(&"k".repeat(81)).is_err());
    }

    #[test]
    fn kinds_audiences_and_states_read_back() {
        for kind in [MemoryKind::Episode, MemoryKind::Fact, MemoryKind::Skill] {
            assert_eq!(MemoryKind::from_id(kind.id()), Some(kind));
        }
        for audience in [Audience::Workspace, Audience::Channel, Audience::Member, Audience::Agent] {
            assert_eq!(Audience::from_id(audience.id()), Some(audience));
        }
        for status in [MemoryStatus::Active, MemoryStatus::Proposed, MemoryStatus::Forgotten] {
            assert_eq!(MemoryStatus::from_id(status.id()), Some(status));
        }
        assert!(!MemoryKind::Episode.replaces() && MemoryKind::Fact.replaces() && MemoryKind::Skill.replaces());
    }

    #[test]
    fn texts_have_their_limits() {
        assert_eq!(clean_text(MemoryKind::Fact, "  Bo speaks French. "), Ok("Bo speaks French.".into()));
        assert!(clean_text(MemoryKind::Fact, " ").is_err());
        assert!(clean_text(MemoryKind::Fact, &"a".repeat(MAX_MEMORY + 1)).is_err());
        assert!(clean_text(MemoryKind::Skill, &"a".repeat(MAX_MEMORY + 1)).is_ok());
    }
}
