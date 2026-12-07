//! What the server keeps of each agent's session while a keeper holds it (see `crate::keeper`), so that the server back
//! from a restart (an update's, or a crash's) takes it again where it was (see `super::adopt`): the keeper's socket,
//! whose requests were open since its copies last came in and the request it works on now (whose, where), the messages
//! it was given and not answered yet (each with its place), its state as its events said, how long it has lived, its
//! copies and where each started, what its tools and approvals were made with (and the fingerprint of the tools it was
//! started with), where its work is under way, and the subagents it runs. Written as it changes (so a crash finds it
//! nearly as it was) and as the server lets it go for a restart; gone when the session closes.
//!
//! Kept in the workspace's database, one record for each agent (`agent_kept_session`).

use std::path::PathBuf;

use polybius_protocol::{Id, LineAnchor};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{db::Db, jobs::Place};

/// A message given to the session and not answered yet (see `super::Ask`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::work) enum KeptAsk {
    Request { message: Id, anchor: Option<LineAnchor>, place: Place, asker: Id },
    /// Polybius's own word: a scheduled wake-up for the head who set it (`head`), a follow-up of someone's work
    /// (`follows`), or a plain note (neither). Fields with defaults, left out when empty, so a record reads both ways: a
    /// version that knows them not reads a plain note, as it wrote one, and one written by it reads as a plain note here.
    Note {
        place: Place,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        head: Option<Id>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        follows: Option<KeptFollowUp>,
    },
    LastCall,
}

/// Whose work a note kept follows up (see `KeptAsk::Note`): their request of the message `request`, when known.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::work) struct KeptFollowUp {
    pub asker: Id,
    #[serde(default)]
    pub request: Option<Id>,
}

/// One of its copies (see `super::super::Copy`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::work) struct KeptCopy {
    pub channel: Id,
    pub path: PathBuf,
    pub name: String,
    pub main: String,
    pub base: String,
    pub writable: bool,
    pub asked_for: Option<Id>,
    pub askers: Vec<Id>,
    pub in_their_name: bool,
    /// The session's own copy (else the shared one, read only).
    pub own: bool,
}

/// A session a keeper holds, as kept.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(in crate::work) struct Record {
    /// The commit of the server that kept it (see `deploy::COMMIT`): a session taken back by another version renews
    /// itself once idle.
    pub version: Option<String>,
    /// The harness this session's process runs through (`Kind::id`; none in a record kept by an older version).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    /// Its keeper's socket.
    pub socket: PathBuf,
    /// Whose requests were open in it since all its copies held last came in (see `Shared::asked`; each with when it was
    /// kept), and whose request it works on now, where.
    pub people: Vec<(Id, i64)>,
    pub now: Id,
    pub place: Place,
    /// The place its process began in: its own copies are named after it.
    pub home: Place,
    pub asks: Vec<KeptAsk>,
    pub taken: usize,
    /// What its task had of its state (see `super::Shared`): the messages sent in and not taken yet, whether a turn
    /// runs, whether its background tasks do.
    pub task_pending: u32,
    pub task_running: bool,
    pub task_background: bool,
    /// Its state as its events said (see `resident::State`).
    pub pending: u32,
    pub running: bool,
    pub background: bool,
    pub began: bool,
    pub warned: bool,
    pub finishing: bool,
    /// How long it had lived, in milliseconds.
    pub age_ms: u64,
    pub copies: Vec<KeptCopy>,
    pub speaks: bool,
    pub notices: bool,
    /// What its workspace tools were made with (none: it had none).
    pub tools: Option<KeptTools>,
    /// Its work was under way (see `under_way`), in these places.
    pub under_way: bool,
    pub under_way_in: Vec<Place>,
    /// Its subagents, as the ledger had them (see `subagents::snapshot`).
    pub subagents: Value,
}

/// What a session's workspace tools were made with.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(in crate::work) struct KeptTools {
    pub folders: crate::agent_tools::Folders,
    pub reads_server: bool,
    pub memory: bool,
    /// What runs its jobs (see `agent_jobs`), if anything does.
    pub jail: Option<crate::agent_jobs::Jail>,
    /// The fingerprint of the tools it was started with (see `agent_tools::fingerprint`): none in a record from a
    /// version before it was kept.
    #[serde(default)]
    pub fingerprint: Option<String>,
}

impl KeptTools {
    /// Whether this version lists the session the tools it was started with (see `agent_tools::fingerprint`): one kept
    /// by a version that did not say, or whose tools differ, is not taken back (see `super::adopt`).
    pub fn current(&self) -> bool {
        let offered = crate::agent_tools::Offered::from_memory(self.memory);
        self.fingerprint.as_deref() == Some(crate::agent_tools::fingerprint(self.reads_server, offered).as_str())
    }
}

/// Keeps (or keeps anew) the record of the agent `agent`'s session.
pub(in crate::work) async fn keep(db: &Db, agent: Id, record: &Record) {
    let Ok(json) = serde_json::to_string(record) else { return };
    let conn = db.conn().await;
    let kept = conn
        .execute(
            "INSERT OR REPLACE INTO agent_kept_session (agent_id, record, updated_at) VALUES (?1, ?2, ?3)",
            (agent, json.as_str(), crate::db::now()),
        )
        .await;
    if let Err(e) = kept {
        tracing::warn!("Could not keep agent {agent}'s session for a restart: {e}");
    }
}

/// Writes the subagents of the agent `agent`'s session anew into its record, if it has one: what the ledger has of them
/// now (`subagents::snapshot`), each review counted for a task with it. The rest of the record as it was.
pub(in crate::work) async fn subagents(db: &Db, agent: Id, subagents: Value) {
    let conn = db.conn().await;
    let written = async {
        let mut rows = conn.query("SELECT record FROM agent_kept_session WHERE agent_id = ?1", [agent]).await?;
        let Some(row) = rows.next().await? else { return Ok(()) };
        let mut record: Value = serde_json::from_str(&row.get::<String>(0)?).unwrap_or(Value::Null);
        drop(rows);
        let Some(fields) = record.as_object_mut() else { return Ok(()) };
        fields.insert("subagents".into(), subagents);
        conn.execute(
            "UPDATE agent_kept_session SET record = ?2, updated_at = ?3 WHERE agent_id = ?1",
            (agent, record.to_string(), crate::db::now()),
        )
        .await?;
        Ok::<_, turso::Error>(())
    };
    if let Err(e) = written.await {
        tracing::warn!("Could not keep the subagents of agent {agent}'s session for a restart: {e}");
    }
}

/// The agent `agent`'s session closed: nothing of it is to be taken back.
pub(in crate::work) async fn forget(db: &Db, agent: Id) {
    let conn = db.conn().await;
    if let Err(e) = conn.execute("DELETE FROM agent_kept_session WHERE agent_id = ?1", [agent]).await {
        tracing::warn!("Could not forget agent {agent}'s session: {e}");
    }
}

/// The agent `agent`'s session kept, to be taken back. Read only: the record stays until the session taken back keeps
/// itself anew, or it could not be taken back (`forget`), so that a restart before either finds it again. One that
/// cannot be read is forgotten: no version of the server takes it back.
pub(in crate::work) async fn take(db: &Db, agent: Id) -> Option<Record> {
    let read = async {
        let conn = db.conn().await;
        let mut rows = conn.query("SELECT record FROM agent_kept_session WHERE agent_id = ?1", [agent]).await?;
        match rows.next().await? {
            Some(row) => Ok::<_, turso::Error>(Some(row.get::<String>(0)?)),
            None => Ok(None),
        }
    };
    let record = read.await.unwrap_or_else(|e| {
        tracing::warn!("Could not read agent {agent}'s kept session: {e}");
        None
    })?;
    match serde_json::from_str::<Record>(&record) {
        Ok(record) => Some(record),
        Err(e) => {
            tracing::warn!("The session kept for agent {agent} cannot be read ({e}): it is not taken back");
            forget(db, agent).await;
            None
        }
    }
}

#[cfg(test)]
pub(in crate::work) mod tests {
    use super::*;
    use crate::ids::{c, m, u};


    /// A session kept for an agent, working for `now` (and for `before` earlier), its keeper at `socket`.
    pub(in crate::work) fn a_record(socket: &str, before: Id, now: Id) -> Record {
        Record {
            version: Some("abc1234".into()),
            harness: Some("claude-code".into()),
            socket: socket.into(),
            people: vec![(before, 10), (now, 20)],
            now,
            place: (c(5), Some(m(6))),
            home: (c(7), None),
            asks: vec![
                KeptAsk::Request { message: m(12), anchor: None, place: (c(5), Some(m(6))), asker: now },
                KeptAsk::Note { place: (c(7), None), head: None, follows: None },
            ],
            taken: 1,
            task_pending: 1,
            task_running: true,
            task_background: false,
            pending: 1,
            running: true,
            background: false,
            began: true,
            warned: false,
            finishing: false,
            age_ms: 60_000,
            copies: vec![KeptCopy {
                channel: c(4),
                path: "/data/copies/x".into(),
                name: "x".into(),
                main: "dev".into(),
                base: "a".repeat(40),
                writable: true,
                asked_for: None,
                askers: vec![before],
                in_their_name: true,
                own: true,
            }],
            speaks: true,
            notices: true,
            tools: None,
            under_way: true,
            under_way_in: vec![(c(5), Some(m(6)))],
            subagents: Value::Array(Vec::new()),
        }
    }

    /// A wake-up and a follow-up are kept as notes with what they were for: read back as they were, and read as plain
    /// notes by a version that knows nothing of it (as a plain note is written as it always was).
    #[test]
    fn a_wake_up_and_a_follow_up_are_kept_with_whom_they_are_for_and_read_both_ways() {
        let asks = vec![
            KeptAsk::Note { place: (c(7), None), head: None, follows: None },
            KeptAsk::Note { place: (c(7), None), head: Some(u(1)), follows: None },
            KeptAsk::Note {
                place: (c(5), Some(m(6))),
                head: None,
                follows: Some(KeptFollowUp { asker: u(2), request: Some(m(12)) }),
            },
        ];
        let written = serde_json::to_value(&asks).unwrap();
        assert_eq!(written[0], serde_json::json!({ "Note": { "place": [c(7), null] } }), "a plain note as before");
        assert_eq!(serde_json::from_value::<Vec<KeptAsk>>(written.clone()).unwrap(), asks);
        // As a version before them reads them: plain notes, in their places.
        #[derive(Debug, PartialEq, Deserialize)]
        enum Before {
            Note { place: Place },
        }
        let before: Vec<Before> = serde_json::from_value(written).unwrap();
        assert_eq!(before, [Before::Note { place: (c(7), None) }, Before::Note { place: (c(7), None) }, Before::Note { place: (c(5), Some(m(6))) }]);
        // A plain note written before them reads as one; a follow-up with no request, with none.
        let old: KeptAsk = serde_json::from_value(serde_json::json!({ "Note": { "place": [c(7), null] } })).unwrap();
        assert_eq!(old, KeptAsk::Note { place: (c(7), None), head: None, follows: None });
        let note = serde_json::json!({ "Note": { "place": [c(7), m(8)], "follows": { "asker": u(2) } } });
        let unknown: KeptAsk = serde_json::from_value(note).unwrap();
        let follows = Some(KeptFollowUp { asker: u(2), request: None });
        assert_eq!(unknown, KeptAsk::Note { place: (c(7), Some(m(8))), head: None, follows });
    }

    /// A session's tools are its version's when it was started with the very tools this version lists it, by the same
    /// flags; not when they differ (an update changed one), nor when the version that kept it did not say.
    #[test]
    fn a_session_s_tools_are_current_only_with_the_fingerprint_of_those_this_version_lists() {
        use crate::agent_tools::{Offered, fingerprint};
        let tools = |reads_server: bool, memory: bool, fingerprint: Option<String>| KeptTools {
            folders: crate::agent_tools::Folders::default(),
            reads_server,
            memory,
            jail: None,
            fingerprint,
        };
        let (plain, with_memory) = (fingerprint(false, Offered::Workspace), fingerprint(false, Offered::WithMemory));
        assert_ne!(plain, with_memory, "the flags list other tools");
        assert_ne!(plain, fingerprint(true, Offered::Workspace));
        assert_eq!(plain, fingerprint(false, Offered::Workspace), "the same tools, the same fingerprint");
        assert!(tools(false, false, Some(plain.clone())).current());
        assert!(tools(false, true, Some(with_memory)).current());
        assert!(!tools(false, true, Some(plain.clone())).current(), "started with other tools");
        assert!(!tools(false, false, Some("a1b2".repeat(16))).current(), "an update changed them");
        assert!(!tools(false, false, None).current(), "kept by a version that did not say");
        // (A record from before it was kept reads, with none.)
        let mut written = serde_json::to_value(tools(true, false, Some(plain))).unwrap();
        written.as_object_mut().unwrap().remove("fingerprint");
        assert_eq!(serde_json::from_value::<KeptTools>(written).unwrap().fingerprint, None);
    }

    /// A record written by another version, with fields this one does not know (the version before wrote `desk`), is
    /// taken back all the same.
    #[test]
    fn a_record_with_fields_this_version_does_not_know_reads() {
        let mut written = serde_json::to_value(a_record("/run/s/keeper.sock", u(1), u(2))).unwrap();
        written["desk"] = Value::Bool(false);
        written["unknown"] = serde_json::json!({ "any": [1, 2] });
        let read: Record = serde_json::from_value(written).unwrap();
        assert_eq!((read.socket, read.now, read.place), (PathBuf::from("/run/s/keeper.sock"), u(2), (c(5), Some(m(6)))));
    }

    #[tokio::test]
    async fn a_kept_session_stays_until_it_is_kept_anew_or_forgotten() {
        let (state, data, users) = crate::agent_tools::tests::workspace("kept-sessions").await;
        let agent = users[3].id;
        let record = a_record("/run/s/keeper.sock", users[0].id, users[1].id);
        keep(&state.db, agent, &record).await;
        // Another agent's, kept then forgotten: not this one's.
        keep(&state.db, users[0].id, &record).await;
        forget(&state.db, users[0].id).await;
        // Its subagents written anew alone (a review counted for a task), the rest as it was; none for a session not kept.
        let reviewed = serde_json::json!({ "uses": [], "finished": [{ "began": 5, "description": "Review", "reviewed": 9 }] });
        subagents(&state.db, agent, reviewed.clone()).await;
        subagents(&state.db, users[0].id, reviewed.clone()).await;
        let taken = take(&state.db, agent).await.expect("its session kept");
        assert_eq!(taken.subagents, reviewed);
        assert_eq!((taken.asks.clone(), taken.copies.clone(), taken.place), (record.asks.clone(), record.copies.clone(), record.place));
        // Taking reads it only: a restart before the session taken back keeps itself anew finds it again.
        assert!(take(&state.db, agent).await.is_some(), "read, not removed");
        assert!(take(&state.db, users[0].id).await.is_none());
        forget(&state.db, agent).await;
        assert!(take(&state.db, agent).await.is_none(), "gone once forgotten");
        // One no version can read is forgotten as it is found.
        let conn = state.db.conn().await;
        conn.execute("INSERT INTO agent_kept_session (agent_id, record, updated_at) VALUES (?1, '{', 0)", [agent]).await.unwrap();
        drop(conn);
        assert!(take(&state.db, agent).await.is_none());
        {
            let conn = state.db.conn().await;
            let mut rows = conn.query("SELECT COUNT(*) FROM agent_kept_session WHERE agent_id = ?1", [agent]).await.unwrap();
            assert_eq!(rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap(), 0, "the unreadable record is gone");
        }
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
