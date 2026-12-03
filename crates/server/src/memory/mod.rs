//! The agents' memory, kept by Polybius in its database, each agent its own (see `polybius_protocol::memory`):
//! episodes (what happened), facts (what is true now, under a key: written again, they replace, the old text kept as a
//! revision) and skills (how things are done here, under a slug), each with an audience (the workspace, a channel, a
//! member, or the agent itself) and maybe a subject (whom it is about).
//!
//! - **Reaching a session.** Nothing is drawn from what the agent thinks: a session gets a short **core** (`core_text`,
//!   about `CORE_TOKENS` at most), written where its harness reads its instructions (for Claude Code, `CLAUDE.md` in
//!   its folder, bound read only over the agent's own: see `session`), and the agent reaches the rest with its tools
//!   (`remember`, `recall`, `forget`, `memory_core`: see `tools`), whose search is BM25 (`search`) over what may be
//!   recalled for the person it works for.
//! - **Who recalls what.** Working for someone, the agent recalls the workspace's memories, those of the channels they
//!   are in (all, for a head), their own private ones, and its own notes: never another member's private memories,
//!   never a proposal or a forgotten one (`recalls`).
//! - **Who sees what in the app** (`reads`, `edits`, `erases`): the workspace's memories, everyone (the heads change
//!   them); a channel's, its members and the heads (its leads and the heads change them); a member's private ones,
//!   that member alone (the heads see how many); the agent's own, the heads; and whoever a memory is about can always
//!   see, correct and erase it.
//! - **Proposals.** What the agent writes for the workspace while it works for someone who is not a head is proposed,
//!   and recalled only once a head accepts it; everything an import brings is proposed, each decided by whoever may
//!   change its audience (`decide`).
//! - **Where an agent's memory comes from** is the heads' choice for each agent (`session`): Polybius's, or the agent's
//!   own file as before (its default for the agents there were before this memory came; Polybius's for new ones).
//!   Its old file can be imported (`import`): one job of the agent itself, the file read only, its entries proposed.

use std::collections::HashSet;

use polybius_protocol::{
    Channel, ChannelKind, Id, User,
    access::{self, Role},
    memory::{Audience, Memory, MemoryKind, MemoryRevision, MemoryStatus},
};

use crate::{
    db::{Db, RowIds, now},
    error::{ApiError, ApiResult},
};

pub mod api;
pub mod core_text;
pub mod import;
pub mod search;
pub mod session;
pub mod tools;

/// The columns of a memory, in the order `from_row` reads them.
const COLUMNS: &str = "id, agent_id, kind, key, summary, text, audience, audience_id, subject_id, due_at, source_channel, \
                       source_thread, source_message, asked_by, written_by, pinned, status, imported, revision, reason, \
                       created_at, updated_at";

/// A memory as kept (what the one asking may do with it is set apart: see `for_viewer`).
fn from_row(row: &turso::Row) -> Result<Memory, turso::Error> {
    let kind: String = row.get(2)?;
    let audience: String = row.get(6)?;
    let status: String = row.get(16)?;
    let pinned: i64 = row.get(15)?;
    let imported: i64 = row.get(17)?;
    let revision: i64 = row.get(18)?;
    Ok(Memory {
        id: row.id(0)?,
        agent_id: row.id(1)?,
        kind: MemoryKind::from_id(&kind).unwrap_or(MemoryKind::Fact),
        key: row.get(3)?,
        summary: row.get(4)?,
        text: row.get(5)?,
        audience: Audience::from_id(&audience).unwrap_or(Audience::Agent),
        audience_id: row.id_if_any(7)?,
        subject_id: row.id_if_any(8)?,
        due_at: row.get(9)?,
        source_channel: row.id_if_any(10)?,
        source_thread: row.id_if_any(11)?,
        source_message: row.id_if_any(12)?,
        asked_by: row.id_if_any(13)?,
        written_by: row.id_if_any(14)?,
        pinned: pinned != 0,
        status: MemoryStatus::from_id(&status).unwrap_or(MemoryStatus::Forgotten),
        imported: imported != 0,
        revision: u32::try_from(revision).unwrap_or(1),
        reason: row.get(19)?,
        created_at: row.get(20)?,
        updated_at: row.get(21)?,
        may_edit: false,
        may_erase: false,
        may_decide: false,
    })
}

/// Every memory of the agent `agent`, forgotten ones too, oldest first. (An agent has a few thousand at most: who may
/// see each is worked out from them, here, rather than in each query.)
pub async fn of_agent(db: &Db, agent: Id) -> ApiResult<Vec<Memory>> {
    let conn = db.conn().await;
    let sql = format!("SELECT {COLUMNS} FROM memories WHERE agent_id = ?1 ORDER BY created_at, id");
    let mut rows = conn.query(&sql, [agent]).await?;
    let mut memories = Vec::new();
    while let Some(row) = rows.next().await? {
        memories.push(from_row(&row)?);
    }
    Ok(memories)
}

/// Every memory of every agent, forgotten ones too, oldest first.
async fn every(db: &Db) -> ApiResult<Vec<Memory>> {
    let conn = db.conn().await;
    let mut rows = conn.query(&format!("SELECT {COLUMNS} FROM memories ORDER BY created_at, id"), ()).await?;
    let mut memories = Vec::new();
    while let Some(row) = rows.next().await? {
        memories.push(from_row(&row)?);
    }
    Ok(memories)
}

/// One memory, if it exists.
pub async fn by_id(db: &Db, id: Id) -> ApiResult<Option<Memory>> {
    let conn = db.conn().await;
    let mut rows = conn.query(&format!("SELECT {COLUMNS} FROM memories WHERE id = ?1"), [id]).await?;
    Ok(match rows.next().await? {
        Some(row) => Some(from_row(&row)?),
        None => None,
    })
}

/// The earlier texts of a memory, newest first.
pub async fn history(db: &Db, id: Id) -> ApiResult<Vec<MemoryRevision>> {
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            "SELECT revision, text, summary, written_by, written_at, replaced_by, replaced_at, reason, by_polybius
             FROM memory_revisions WHERE memory_id = ?1 ORDER BY revision DESC",
            [id],
        )
        .await?;
    let mut revisions = Vec::new();
    while let Some(row) = rows.next().await? {
        let revision: i64 = row.get(0)?;
        revisions.push(MemoryRevision {
            revision: u32::try_from(revision).unwrap_or(1),
            text: row.get(1)?,
            summary: row.get(2)?,
            written_by: row.id_if_any(3)?,
            written_at: row.get(4)?,
            replaced_by: row.id_if_any(5)?,
            replaced_at: row.get(6)?,
            reason: row.get(7)?,
            by_polybius: row.get::<i64>(8)? != 0,
        });
    }
    Ok(revisions)
}

/// Who is looking at memories, or for whom the agent recalls them: who they are, whether they are a head, the channels
/// they are in and those they lead.
#[derive(Clone, Debug)]
pub struct Viewer {
    pub id: Id,
    pub head: bool,
    pub channels: HashSet<Id>,
    pub leads: HashSet<Id>,
}

impl Viewer {
    /// `user`, among `channels` (the workspace's).
    pub fn among(user: &User, channels: &[Channel]) -> Self {
        let channels: Vec<&Channel> = channels.iter().filter(|c| c.kind == ChannelKind::Channel).collect();
        Viewer {
            id: user.id,
            head: access::workspace_role(user) == Role::Head,
            channels: channels.iter().filter(|c| c.members.contains(&user.id)).map(|c| c.id).collect(),
            leads: channels.iter().filter(|c| access::leads(c, user.id)).map(|c| c.id).collect(),
        }
    }

    /// `user`, as the workspace stands now.
    pub async fn of(db: &Db, user: &User) -> ApiResult<Self> {
        Ok(Self::among(user, &crate::chat::all_channels(db).await?))
    }

    /// Whether they are in the channel `id`, or reach it as a head.
    fn reaches(&self, id: Option<Id>) -> bool {
        id.is_some_and(|id| self.head || self.channels.contains(&id))
    }
}

/// Whether the agent, working for `asker`, recalls `memory`: the workspace's, those of the channels they reach, their
/// own private ones and its own, only once accepted and never once forgotten.
pub fn recalls(memory: &Memory, asker: &Viewer) -> bool {
    memory.status == MemoryStatus::Active
        && match memory.audience {
            Audience::Workspace | Audience::Agent => true,
            Audience::Channel => asker.reaches(memory.audience_id),
            Audience::Member => memory.audience_id == Some(asker.id),
        }
}

/// Whether `viewer` may change `memory` in the app: correct it, pin it, forget it, decide it if proposed.
pub fn edits(memory: &Memory, viewer: &Viewer) -> bool {
    memory.subject_id == Some(viewer.id)
        || match memory.audience {
            Audience::Workspace | Audience::Agent => viewer.head,
            Audience::Channel => viewer.head || memory.audience_id.is_some_and(|c| viewer.leads.contains(&c)),
            Audience::Member => memory.audience_id == Some(viewer.id),
        }
}

/// Whether `viewer` sees `memory` in the app: as its audience reaches them (a proposal or a forgotten one, only if they
/// may change it), or because it is about them.
pub fn reads(memory: &Memory, viewer: &Viewer) -> bool {
    if memory.subject_id == Some(viewer.id) {
        return true;
    }
    let reached = match memory.audience {
        Audience::Workspace => true,
        Audience::Channel => viewer.reaches(memory.audience_id),
        Audience::Member => memory.audience_id == Some(viewer.id),
        Audience::Agent => viewer.head,
    };
    reached && (memory.status == MemoryStatus::Active || edits(memory, viewer))
}

/// Whether `viewer` may erase `memory` for good: it is about them, or theirs alone.
pub fn erases(memory: &Memory, viewer: &Viewer) -> bool {
    memory.subject_id == Some(viewer.id) || (memory.audience == Audience::Member && memory.audience_id == Some(viewer.id))
}

/// Whether `viewer` may change `memory`'s audience: pin it, decide it when proposed (whom it is about may correct,
/// forget and erase it, but not pin it for others, nor accept it for them).
pub fn decides(memory: &Memory, viewer: &Viewer) -> bool {
    edits(&Memory { subject_id: None, ..memory.clone() }, viewer)
}

/// `memory`, with what `viewer` may do with it.
pub fn for_viewer(mut memory: Memory, viewer: &Viewer) -> Memory {
    memory.may_edit = edits(&memory, viewer);
    memory.may_erase = erases(&memory, viewer);
    memory.may_decide = decides(&memory, viewer);
    memory
}

/// A memory to write.
#[derive(Clone, Debug)]
pub struct New {
    pub agent_id: Id,
    pub kind: MemoryKind,
    pub key: Option<String>,
    pub summary: Option<String>,
    pub text: String,
    pub audience: Audience,
    pub audience_id: Option<Id>,
    pub subject_id: Option<Id>,
    pub due_at: Option<i64>,
    pub source: (Option<Id>, Option<Id>, Option<Id>),
    pub asked_by: Option<Id>,
    pub written_by: Option<Id>,
    pub pinned: bool,
    pub status: MemoryStatus,
    pub imported: bool,
}

/// Writes a new memory as it is given: its identifier drawn, its moment now, or a millisecond after the newest memory's
/// if that is not later (its place in the order memories were written in, no two the same, as a message's: see
/// `chat::insert_message`). Answers it.
pub async fn insert(db: &Db, new: &New) -> ApiResult<Memory> {
    let at = now();
    let id = {
        let conn = db.conn().await;
        let mut values: Vec<turso::Value> = vec![
            new.agent_id.into(),
            new.kind.id().into(),
            new.key.clone().into(),
            new.summary.clone().into(),
            new.text.clone().into(),
            new.audience.id().into(),
            crate::db::key_of(new.audience_id),
            new.subject_id.into(),
            new.due_at.into(),
            new.source.0.into(),
            new.source.1.into(),
            new.source.2.into(),
            new.asked_by.into(),
            new.written_by.into(),
            i64::from(new.pinned).into(),
            new.status.id().into(),
            i64::from(new.imported).into(),
            at.into(),
        ];
        let id = crate::ids::new();
        values.insert(0, id.into());
        conn.execute(
            "INSERT INTO memories (id, agent_id, kind, key, summary, text, audience, audience_id, subject_id, due_at,
                 source_channel, source_thread, source_message, asked_by, written_by, pinned, status, imported, revision,
                 created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, 1,
                     MAX(?19, COALESCE((SELECT MAX(created_at) FROM memories), 0) + 1), ?19)",
            values,
        )
        .await?;
        id
    };
    by_id(db, id).await?.ok_or(ApiError::Internal)
}

/// Gives a fact written without a key its own (`fact-<id>`), so it can be replaced later.
async fn key_itself(db: &Db, memory: Memory) -> ApiResult<Memory> {
    if memory.key.is_some() || memory.kind == MemoryKind::Episode {
        return Ok(memory);
    }
    let key = format!("{}-{}", memory.kind.id(), memory.id);
    db.conn().await.execute("UPDATE memories SET key = ?2 WHERE id = ?1", (memory.id, key.as_str())).await?;
    Ok(Memory { key: Some(key), ..memory })
}

/// Ends a transaction begun on `conn`: kept if `done` went well, else taken back whole.
async fn finish(conn: &turso::Connection, done: Result<(), turso::Error>) -> ApiResult<()> {
    match done {
        Ok(()) => {
            conn.execute("COMMIT", ()).await?;
            Ok(())
        }
        Err(e) => {
            let _ = conn.execute("ROLLBACK", ()).await;
            Err(e.into())
        }
    }
}

/// Replaces a memory's text (and a skill's line, if given) by `by`, for `reason`: the text before goes into its
/// history (with whether Polybius wrote it, see `slugs`). `seen`, the revision the change was made on, if it must still
/// be the one there (a person's correction in the app, made on the text they read, which Polybius may have rewritten
/// since as its links followed a renamed channel or workspace): a conflict if it changed meanwhile. None for a
/// replacement (a fact remembered again under its key, a proposal accepted), which replaces whatever is there. Answers
/// it as it is now.
pub async fn rewrite(
    db: &Db,
    memory: &Memory,
    text: &str,
    summary: Option<&str>,
    by: Option<Id>,
    reason: Option<&str>,
    seen: Option<u32>,
) -> ApiResult<Memory> {
    let at = now();
    {
        let conn = db.conn().await;
        conn.execute("BEGIN", ()).await?;
        let seen = seen.map(i64::from);
        let done = async {
            if !keep_revision(&conn, memory.id, seen, by, at, reason).await? {
                return Ok(false);
            }
            conn.execute(
                "UPDATE memories SET text = ?2, summary = COALESCE(?3, summary), written_by = ?4, by_polybius = 0,
                     revision = revision + 1, updated_at = ?5
                 WHERE id = ?1",
                vec![turso::Value::from(memory.id), text.into(), summary.map(str::to_owned).into(), by.into(), at.into()],
            )
            .await?;
            Ok(true)
        }
        .await;
        match done {
            Ok(false) => {
                let _ = conn.execute("ROLLBACK", ()).await;
                return Err(match seen {
                    Some(_) => ApiError::Conflict("It changed meanwhile: look at it again.".into()),
                    None => ApiError::NotFound("This memory does not exist.".into()),
                });
            }
            done => finish(&conn, done.map(drop)).await?,
        }
    }
    by_id(db, memory.id).await?.ok_or(ApiError::Internal)
}

/// Polybius replaces the memory `id`'s text and its line (empty for none) at `at`, for `reason` (as its links follow
/// a renamed channel or workspace), on `conn`, which the caller holds (in its transaction): the text before goes into
/// its history, and the memory stays as old as its author's text (`updated_at`), where it was among the others.
pub(crate) async fn rewrite_by_polybius(
    conn: &turso::Connection,
    id: Id,
    text: &str,
    summary: &str,
    at: i64,
    reason: &str,
) -> turso::Result<()> {
    keep_revision(conn, id, None, None, at, Some(reason)).await?;
    conn.execute(
        "UPDATE memories SET text = ?2, summary = NULLIF(?3, ''), written_by = NULL, by_polybius = 1, revision = revision + 1
         WHERE id = ?1",
        (id, text, summary),
    )
    .await?;
    Ok(())
}

/// Keeps the memory `id`'s text as it is now in its history, replaced at `at` by `by` for `reason`, if it is still at
/// `revision` (any, if none): false if it is not, or no longer exists. A text Polybius wrote is dated by when it did
/// (as it replaced the text before), not by its memory's time, which stays its author's (see `rewrite_by_polybius`).
async fn keep_revision(
    conn: &turso::Connection,
    id: Id,
    revision: Option<i64>,
    by: Option<Id>,
    at: i64,
    reason: Option<&str>,
) -> turso::Result<bool> {
    let kept = conn
        .execute(
            "INSERT INTO memory_revisions (memory_id, revision, text, summary, written_by, written_at, replaced_by,
                 replaced_at, reason, by_polybius)
             SELECT id, revision, text, summary, written_by,
                 CASE WHEN by_polybius = 1
                     THEN COALESCE((SELECT MAX(r.replaced_at) FROM memory_revisions r WHERE r.memory_id = memories.id),
                                   updated_at)
                     ELSE updated_at END,
                 ?3, ?4, ?5, by_polybius
             FROM memories WHERE id = ?1 AND (?2 IS NULL OR revision = ?2)",
            (id, revision, by, at, reason),
        )
        .await?;
    Ok(kept > 0)
}

/// Pins a fact, or no longer.
pub async fn set_pinned(db: &Db, id: Id, pinned: bool) -> ApiResult<()> {
    db.conn().await.execute("UPDATE memories SET pinned = ?2 WHERE id = ?1", (id, i64::from(pinned))).await?;
    Ok(())
}

/// Forgets a memory, for `reason`: it is never recalled again, and is kept for its history.
pub async fn forget(db: &Db, id: Id, reason: &str) -> ApiResult<()> {
    db.conn()
        .await
        .execute(
            "UPDATE memories SET status = 'forgotten', pinned = 0, reason = ?2, updated_at = ?3 WHERE id = ?1",
            (id, reason, now()),
        )
        .await?;
    Ok(())
}

/// Erases memories for good, with their histories.
pub async fn erase(db: &Db, ids: &[Id]) -> ApiResult<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let conn = db.conn().await;
    conn.execute("BEGIN", ()).await?;
    let done = async {
        for id in ids {
            conn.execute("DELETE FROM memory_revisions WHERE memory_id = ?1", [*id]).await?;
            conn.execute("DELETE FROM memories WHERE id = ?1", [*id]).await?;
        }
        Ok(())
    }
    .await;
    finish(&conn, done).await
}

/// The active memory a proposal or a new text under `key` would replace, if any: the same agent, kind, audience and key.
fn same_key<'a>(
    memories: &'a [Memory],
    agent: Id,
    kind: MemoryKind,
    audience: (Audience, Option<Id>),
    key: &str,
) -> Option<&'a Memory> {
    memories.iter().find(|m| {
        m.agent_id == agent
            && m.kind == kind
            && m.status == MemoryStatus::Active
            && (m.audience, m.audience_id) == audience
            && m.key.as_deref() == Some(key)
    })
}

/// Accepts a proposal, as `by`: it becomes active, or, if an active one has its key, replaces that one's text (which goes
/// into its history) and is gone. Answers the memory now active.
pub async fn accept(db: &Db, proposal: &Memory, by: Id) -> ApiResult<Memory> {
    let memories = of_agent(db, proposal.agent_id).await?;
    let replaced = match &proposal.key {
        Some(key) if proposal.kind.replaces() => {
            same_key(&memories, proposal.agent_id, proposal.kind, (proposal.audience, proposal.audience_id), key).cloned()
        }
        _ => None,
    };
    match replaced {
        Some(old) => {
            let now = rewrite(
                db,
                &old,
                &proposal.text,
                proposal.summary.as_deref(),
                proposal.written_by,
                Some("a proposal accepted"),
                None,
            )
            .await?;
            if proposal.pinned && !now.pinned {
                set_pinned(db, now.id, true).await?;
            }
            erase(db, &[proposal.id]).await?;
            tracing::info!("Memory {} replaced memory {}'s text, accepted by {by}", proposal.id, now.id);
            by_id(db, now.id).await?.ok_or(ApiError::Internal)
        }
        None => {
            db.conn()
                .await
                .execute("UPDATE memories SET status = 'active', updated_at = ?2 WHERE id = ?1", (proposal.id, now()))
                .await?;
            tracing::info!("Memory {} accepted by {by}", proposal.id);
            by_id(db, proposal.id).await?.ok_or(ApiError::Internal)
        }
    }
}

/// The party `@username` names (`@` optional), if any.
pub fn party_named<'a>(users: &'a [User], given: &str) -> Option<&'a User> {
    let name = given.trim();
    let name = name.strip_prefix('@').or_else(|| name.strip_prefix('\u{FF20}')).unwrap_or(name).trim();
    users.iter().find(|u| u.username.eq_ignore_ascii_case(name))
}

/// How a memory's audience is said to the agent: `the workspace`, `#design`, `private to Bo`, `your own`.
pub fn audience_words(memory: &Memory, users: &[User], channels: &[Channel]) -> String {
    match memory.audience {
        Audience::Workspace => "the workspace".to_owned(),
        Audience::Agent => "your own".to_owned(),
        Audience::Channel => match channels.iter().find(|c| Some(c.id) == memory.audience_id) {
            Some(channel) => format!("#{}", channel.name),
            None => "a channel gone".to_owned(),
        },
        Audience::Member => match users.iter().find(|u| Some(u.id) == memory.audience_id) {
            Some(user) => format!("private to {}", user.display_name),
            None => "private to someone gone".to_owned(),
        },
    }
}

/// Erases every memory of the agent `agent` (a head's choice, from the settings). Answers how many.
pub async fn erase_all(db: &Db, agent: Id) -> ApiResult<usize> {
    let ids: Vec<Id> = of_agent(db, agent).await?.iter().map(|m| m.id).collect();
    erase(db, &ids).await?;
    Ok(ids.len())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::ids::{c, u};

    /// A memory of agent 4's, active, written now, to change in each test.
    pub(crate) fn memory(n: i64, kind: MemoryKind, audience: Audience, audience_id: Option<Id>, text: &str) -> Memory {
        Memory {
            id: crate::ids::memory(n),
            agent_id: u(4),
            kind,
            key: (kind != MemoryKind::Episode).then(|| format!("k{n}")),
            summary: None,
            text: text.to_owned(),
            audience,
            audience_id,
            subject_id: None,
            due_at: None,
            source_channel: None,
            source_thread: None,
            source_message: None,
            asked_by: None,
            written_by: Some(u(4)),
            pinned: false,
            status: MemoryStatus::Active,
            imported: false,
            revision: 1,
            reason: None,
            created_at: n * 1000,
            updated_at: n * 1000,
            may_edit: false,
            may_erase: false,
            may_decide: false,
        }
    }

    /// Ada (a head, id 1), Bo (2, in #general and #team) and Cy (3, in #design and #team, which Bo leads), as viewers.
    pub(crate) fn viewers() -> (Viewer, Viewer, Viewer) {
        let ada = Viewer { id: u(1), head: true, channels: [c(1)].into(), leads: [c(1)].into() };
        let bo = Viewer { id: u(2), head: false, channels: [c(1), c(3)].into(), leads: [c(3)].into() };
        let cy = Viewer { id: u(3), head: false, channels: [c(2), c(3)].into(), leads: HashSet::new() };
        (ada, bo, cy)
    }

    #[test]
    fn no_private_memory_is_recalled_for_anyone_else() {
        let (ada, bo, cy) = viewers();
        let bo_private = memory(1, MemoryKind::Fact, Audience::Member, Some(u(2)), "Bo prefers French.");
        assert!(recalls(&bo_private, &bo));
        assert!(!recalls(&bo_private, &cy), "another member never gets it");
        assert!(!recalls(&bo_private, &ada), "nor a head");
        // About Cy, it shows to Cy in the app (they may correct or erase it), but is still not recalled for them.
        let about_cy = Memory { subject_id: Some(u(3)), ..bo_private.clone() };
        assert!(!recalls(&about_cy, &cy));
        assert!(reads(&about_cy, &cy) && edits(&about_cy, &cy) && erases(&about_cy, &cy));
        assert!(!reads(&bo_private, &ada), "a head never reads a member's private memory");
        assert!(!reads(&bo_private, &cy));
    }

    #[test]
    fn channels_memories_go_to_their_members_and_the_heads() {
        let (ada, bo, cy) = viewers();
        let design = memory(1, MemoryKind::Fact, Audience::Channel, Some(c(2)), "The logo is final.");
        assert!(recalls(&design, &cy) && reads(&design, &cy));
        assert!(!recalls(&design, &bo) && !reads(&design, &bo), "Bo is not in #design");
        assert!(recalls(&design, &ada) && reads(&design, &ada), "a head reaches every channel");
        assert!(!edits(&design, &cy), "a member reads, a lead or a head changes");
        let team = memory(2, MemoryKind::Fact, Audience::Channel, Some(c(3)), "Lunch at noon.");
        assert!(edits(&team, &bo) && !edits(&team, &cy) && edits(&team, &ada));
    }

    #[test]
    fn the_workspace_and_the_agents_own_memories() {
        let (ada, bo, _) = viewers();
        let workspace = memory(1, MemoryKind::Fact, Audience::Workspace, None, "We release on Fridays.");
        assert!(recalls(&workspace, &bo) && reads(&workspace, &bo) && !edits(&workspace, &bo) && edits(&workspace, &ada));
        let own = memory(2, MemoryKind::Skill, Audience::Agent, None, "Build with nice.");
        assert!(recalls(&own, &bo), "its own notes go with it, whoever it works for");
        assert!(!reads(&own, &bo) && reads(&own, &ada), "only the heads see them in the app");
    }

    #[test]
    fn proposals_and_forgotten_ones_are_never_recalled() {
        let (ada, bo, _) = viewers();
        let proposed = Memory {
            status: MemoryStatus::Proposed,
            ..memory(1, MemoryKind::Fact, Audience::Workspace, None, "We moved to Fridays.")
        };
        assert!(!recalls(&proposed, &ada) && !recalls(&proposed, &bo));
        assert!(reads(&proposed, &ada) && !reads(&proposed, &bo), "a proposal shows to who decides it");
        let forgotten = Memory { status: MemoryStatus::Forgotten, ..proposed.clone() };
        assert!(!recalls(&forgotten, &ada) && !reads(&forgotten, &bo));
    }

    #[tokio::test]
    async fn facts_replace_with_their_history_and_proposals_replace_once_accepted() {
        let (state, _data, users) = crate::agent_tools::tests::workspace("memory-store").await;
        let agent = users[3].id;
        let new = New {
            agent_id: agent,
            kind: MemoryKind::Fact,
            key: Some("release.day".into()),
            summary: None,
            text: "We release on Fridays.".into(),
            audience: Audience::Workspace,
            audience_id: None,
            subject_id: None,
            due_at: None,
            source: (None, None, None),
            asked_by: Some(users[0].id),
            written_by: Some(agent),
            pinned: false,
            status: MemoryStatus::Active,
            imported: false,
        };
        let first = insert(&state.db, &new).await.unwrap();
        let seen = Some(first.revision);
        let second = rewrite(&state.db, &first, "We release on Thursdays.", None, Some(agent), None, seen).await.unwrap();
        assert_eq!((second.id, second.revision, second.text.as_str()), (first.id, 2, "We release on Thursdays."));
        let past = history(&state.db, first.id).await.unwrap();
        assert_eq!(past.len(), 1);
        assert_eq!((past[0].revision, past[0].text.as_str()), (1, "We release on Fridays."));
        // A correction made on what it was before (another rewrite came between) is a conflict, and nothing changes.
        let stale = rewrite(&state.db, &first, "We release on Tuesdays.", None, Some(agent), None, seen).await;
        assert!(matches!(stale, Err(ApiError::Conflict(_))), "{stale:?}");
        assert_eq!(by_id(&state.db, first.id).await.unwrap().unwrap(), second);
        assert_eq!(history(&state.db, first.id).await.unwrap(), past);
        // Polybius rewrites it (its links follow a renamed channel): a correction made on the text before is a
        // conflict, but a replacement (remembered again under its key) replaces it, made on whatever was read.
        {
            let conn = state.db.conn().await;
            rewrite_by_polybius(&conn, first.id, "We release on Thursdays, see #beta.", "", now(), "Links.").await.unwrap();
        }
        let seen = Some(second.revision);
        let stale = rewrite(&state.db, &second, "We release on Wednesdays.", None, Some(agent), None, seen).await;
        assert!(matches!(stale, Err(ApiError::Conflict(_))), "{stale:?}");
        let replaced = rewrite(&state.db, &second, "We release on Wednesdays.", None, Some(agent), None, None).await.unwrap();
        let now_kept = (replaced.revision, replaced.text.as_str(), replaced.written_by);
        assert_eq!(now_kept, (4, "We release on Wednesdays.", Some(agent)));
        let past = history(&state.db, first.id).await.unwrap();
        let kept: Vec<(u32, &str, bool)> = past.iter().map(|r| (r.revision, r.text.as_str(), r.by_polybius)).collect();
        assert_eq!(
            kept,
            [
                (3, "We release on Thursdays, see #beta.", true),
                (2, "We release on Thursdays.", false),
                (1, "We release on Fridays.", false)
            ]
        );
        // So is a proposal accepted while Polybius rewrites the one it replaces: made on what was read before.
        {
            let conn = state.db.conn().await;
            rewrite_by_polybius(&conn, first.id, "We release on Wednesdays, see #beta.", "", now(), "Links.").await.unwrap();
        }
        let raced = rewrite(&state.db, &replaced, "We release on Wednesdays.", None, None, Some("a proposal accepted"), None);
        assert_eq!(raced.await.unwrap().revision, 6);
        // A proposal under the same key replaces it once accepted, and is gone itself.
        let proposal = insert(
            &state.db,
            &New {
                text: "We release on Mondays.".into(),
                status: MemoryStatus::Proposed,
                asked_by: Some(users[1].id),
                ..new.clone()
            },
        )
        .await
        .unwrap();
        let accepted = accept(&state.db, &proposal, users[0].id).await.unwrap();
        assert_eq!((accepted.id, accepted.revision, accepted.text.as_str()), (first.id, 7, "We release on Mondays."));
        assert!(by_id(&state.db, proposal.id).await.unwrap().is_none());
        assert_eq!(history(&state.db, first.id).await.unwrap().len(), 6);
        // Episodes only ever add up.
        let episode = New { kind: MemoryKind::Episode, key: None, text: "Bo shipped the build.".into(), ..new.clone() };
        let one = insert(&state.db, &episode).await.unwrap();
        let two = insert(&state.db, &episode).await.unwrap();
        assert_ne!(one.id, two.id);
        let all = of_agent(&state.db, agent).await.unwrap();
        assert_eq!(all.iter().filter(|m| m.kind == MemoryKind::Episode).count(), 2);
        // Erased, a memory goes with its history.
        erase(&state.db, &[first.id]).await.unwrap();
        assert!(by_id(&state.db, first.id).await.unwrap().is_none());
        assert!(history(&state.db, first.id).await.unwrap().is_empty());
    }
}
