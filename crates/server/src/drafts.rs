//! Drafts: what each party is writing in a place (a conversation, or a thread in it). Its writer's client sends it over
//! the live connection as it changes, a few times a second at most (`DraftUpdate`). The server keeps it in memory and
//! writes it to the database within a second, so it survives a reload and a restart.
//!
//! While its writer shares their drafts (the default, in Settings → Profile), the place's other members see it live,
//! as a faded bubble at the bottom, with the files already uploaded for it (which they may open, as they will once it
//! is sent) and whether a voice message is being recorded. Otherwise they see only that the writer is typing. Typing
//! comes from here in any case: a change to a draft's words is typing, which stops four seconds after the last one.
//! Sending a message ends its draft for everyone.
//!
//! A draft belongs to one party in one place. A person's comes from their client; an agent's from its workspace tools
//! (`agent_tools`), which write it, add files to it and send it.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

use polybius_protocol::{Activity, Attachment, Draft, DraftUpdate, Event, Id, PlaceActivity, Timestamp};

use crate::{AppState, db::Db, presence::Audience};

/// Where a draft is written: its writer, the conversation, and the thread in it (or none).
pub type Key = (Id, Id, Option<Id>);

/// Where each file sits in a draft's text.
pub const OBJECT: char = '\u{FFFC}';
/// How long a draft's text may be: a message's, with a character for each of its files.
const MAX_BODY: usize = crate::chat::MAX_BODY + MAX_FILES;
/// How many files a draft holds at most (as a message).
pub const MAX_FILES: usize = 20;
/// How long typing lasts after a draft's words last changed.
pub const TYPING_LASTS: i64 = 4_000;
/// How often the drafts changed are written to the database.
const WRITE_EVERY: Duration = Duration::from_secs(1);

/// A draft as the server keeps it.
#[derive(Clone, Debug, PartialEq)]
struct Kept {
    body: String,
    attachments: Vec<Attachment>,
    /// The live connection recording a voice message there, if one is (only it can stop it, or its closing).
    recording: Option<u64>,
    started_at: Timestamp,
    updated_at: Timestamp,
    /// Who heard of it last: the place's other members then (its writer left out).
    audience: Arc<[Id]>,
}

impl Kept {
    fn is_empty(&self) -> bool {
        words(&self.body).trim().is_empty() && self.attachments.is_empty() && self.recording.is_none()
    }
}

/// A draft's words: its text without the characters where its files sit.
pub fn words(body: &str) -> String {
    body.chars().filter(|c| *c != OBJECT).collect()
}

/// What to tell, and to whom.
pub type Told = Vec<(Arc<[Id]>, Event)>;

/// What a change to a draft makes happen: what to tell whom, whether its writer is typing there (`Some(true)`: its
/// words changed; `Some(false)`: none are left), and whether the draft began: the message box went from empty (no
/// words, no files, no recording: no draft) to not empty, and someone starts writing there.
#[derive(Debug, Default, PartialEq)]
pub struct Outcome {
    pub told: Told,
    pub typing: Option<bool>,
    pub began: bool,
}

/// A draft as the database keeps it: its text, its files' ids, when it began and when it last changed.
pub type Stored = (String, Vec<Id>, Timestamp, Timestamp);

/// A draft as it is read back: where, its text, its files (still unsent), when it began and last changed, and the
/// members of its place.
pub type Restored = (Key, String, Vec<Attachment>, Timestamp, Timestamp, Vec<Id>);

/// Every draft, kept in memory (`Live` holds them).
#[derive(Default)]
pub struct Drafts {
    kept: HashMap<Key, Kept>,
    /// The parties who keep their drafts to themselves: the others see only that they type.
    private: HashSet<Id>,
    /// The drafts changed since they were last written.
    unwritten: HashSet<Key>,
}

fn shown(key: Key, kept: &Kept) -> Draft {
    Draft {
        user_id: key.0,
        channel_id: key.1,
        thread_root: key.2,
        body: kept.body.clone(),
        attachments: kept.attachments.clone(),
        recording: kept.recording.is_some(),
        started_at: kept.started_at,
        updated_at: kept.updated_at,
    }
}

fn ended(key: Key, posted: Option<Id>) -> Event {
    Event::DraftEnded { user_id: key.0, channel_id: key.1, thread_root: key.2, posted }
}

impl Drafts {
    fn shares(&self, user: Id) -> bool {
        !self.private.contains(&user)
    }

    /// Takes in a draft as its writer's client sends it over `connection`, with its files (the writer's own, not sent
    /// yet) and the place's members now. Nothing changes for someone who is not one of them.
    pub fn update(
        &mut self,
        user: Id,
        connection: u64,
        update: DraftUpdate,
        attachments: Vec<Attachment>,
        members: &[Id],
        now: Timestamp,
    ) -> Outcome {
        if !members.contains(&user) {
            return Outcome::default();
        }
        let key = (user, update.channel_id, update.thread_root);
        let audience: Arc<[Id]> = members.iter().copied().filter(|m| *m != user).collect();
        let before = self.kept.get(&key).cloned();
        let body: String = update.body.chars().take(MAX_BODY).collect();
        let attachments: Vec<Attachment> = attachments.into_iter().take(MAX_FILES).collect();
        // Recording stops only from the connection that records (or as it closes).
        let recording = match before.as_ref().and_then(|k| k.recording) {
            _ if update.recording => Some(connection),
            Some(other) if other != connection => Some(other),
            _ => None,
        };
        let new_words = words(&body);
        let old_words = before.as_ref().map(|k| words(&k.body)).unwrap_or_default();
        let typing = if new_words.trim().is_empty() {
            Some(false)
        } else if new_words != old_words {
            Some(true)
        } else {
            None
        };
        let next = Kept {
            body,
            attachments,
            recording,
            started_at: before.as_ref().map_or(now, |k| k.started_at),
            updated_at: now,
            audience: audience.clone(),
        };
        if next.is_empty() {
            return Outcome { told: self.end(key, None), typing, began: false };
        }
        // (An emptied draft is gone: there is none before only when the box was empty.)
        let began = before.is_none();
        let changed_content =
            before.as_ref().is_none_or(|k| k.body != next.body || ids(&k.attachments) != ids(&next.attachments));
        let changed = changed_content || before.as_ref().is_some_and(|k| k.recording.is_some() != next.recording.is_some());
        if !changed {
            // (The audience is kept as it was told.)
            return Outcome { told: Vec::new(), typing, began };
        }
        if changed_content {
            self.unwritten.insert(key);
        }
        let mut told = Vec::new();
        if self.shares(user) {
            // Those no longer in the place hear it is gone.
            if let Some(before) = &before {
                let gone: Arc<[Id]> = before.audience.iter().copied().filter(|m| !audience.contains(m)).collect();
                if !gone.is_empty() {
                    told.push((gone, ended(key, None)));
                }
            }
            told.push((audience, Event::Draft(shown(key, &next))));
        }
        self.kept.insert(key, next);
        Outcome { told, typing, began }
    }

    /// Ends a draft: it was emptied, or sent (`posted`: the message it became). Its audience hears it is gone.
    pub fn end(&mut self, key: Key, posted: Option<Id>) -> Told {
        let Some(kept) = self.kept.remove(&key) else { return Vec::new() };
        self.unwritten.insert(key);
        if self.shares(key.0) { vec![(kept.audience, ended(key, posted))] } else { Vec::new() }
    }

    /// `user` left the conversation `channel_id` (or was removed): their drafts there, its threads' too, are gone.
    pub fn left(&mut self, user: Id, channel_id: Id) -> Told {
        let mut keys: Vec<Key> = self.kept.keys().filter(|k| k.0 == user && k.1 == channel_id).copied().collect();
        keys.sort_unstable();
        keys.into_iter().flat_map(|key| self.end(key, None)).collect()
    }

    /// Whether `user` shares their drafts live. The others hear their drafts go, or come.
    pub fn share(&mut self, user: Id, shared: bool) -> Told {
        if self.shares(user) == shared {
            return Vec::new();
        }
        if shared {
            self.private.remove(&user);
        } else {
            self.private.insert(user);
        }
        let mut told: Told = self
            .kept
            .iter()
            .filter(|(key, _)| key.0 == user)
            .map(|(key, kept)| {
                let event = if shared { Event::Draft(shown(*key, kept)) } else { ended(*key, None) };
                (kept.audience.clone(), event)
            })
            .collect();
        told.sort_by_key(|(_, event)| format!("{event:?}"));
        told
    }

    /// A live connection of `user`'s closed: what it was recording stops.
    pub fn disconnected(&mut self, user: Id, connection: u64, now: Timestamp) -> Told {
        let recorded: Vec<Key> = self
            .kept
            .iter()
            .filter(|(key, kept)| key.0 == user && kept.recording == Some(connection))
            .map(|(k, _)| *k)
            .collect();
        let mut told = Vec::new();
        for key in recorded {
            let Some(kept) = self.kept.get_mut(&key) else { continue };
            kept.recording = None;
            kept.updated_at = now;
            if kept.is_empty() {
                told.extend(self.end(key, None));
            } else if self.shares(user) {
                let kept = &self.kept[&key];
                told.push((kept.audience.clone(), Event::Draft(shown(key, kept))));
            }
        }
        told
    }

    /// What `user` sees: their own drafts, and the drafts the others share in `channels` (the conversations they are
    /// in), by when they began.
    pub fn seen_by(&self, user: Id, channels: &HashSet<Id>) -> Vec<Draft> {
        let mut list: Vec<Draft> = self
            .kept
            .iter()
            .filter(|(key, _)| key.0 == user || (channels.contains(&key.1) && self.shares(key.0)))
            .map(|(key, kept)| shown(*key, kept))
            .collect();
        list.sort_by_key(|d| (d.started_at, d.user_id, d.channel_id, d.thread_root));
        list
    }

    /// The conversations where a draft `uploader` shares holds the file `attachment`: their members may open it.
    pub fn showing(&self, uploader: Id, attachment: Id) -> Vec<Id> {
        if !self.shares(uploader) {
            return Vec::new();
        }
        self.kept
            .iter()
            .filter(|(key, kept)| key.0 == uploader && kept.attachments.iter().any(|a| a.id == attachment))
            .map(|(key, _)| key.1)
            .collect()
    }

    /// The drafts changed since they were last written, each as it is now (`None`: gone), forgotten as changed.
    pub fn unwritten(&mut self) -> Vec<(Key, Option<Stored>)> {
        let mut list: Vec<(Key, Option<Stored>)> = self
            .unwritten
            .drain()
            .map(|key| {
                let stored = self.kept.get(&key).map(|k| (k.body.clone(), ids(&k.attachments), k.started_at, k.updated_at));
                (key, stored)
            })
            .collect();
        list.sort_by_key(|(key, _)| *key);
        list
    }

    /// Takes in what the database keeps: the drafts (with their files and the members of their places), and who keeps
    /// their drafts to themselves.
    pub fn restore(&mut self, drafts: Vec<Restored>, private: Vec<Id>) {
        self.private.extend(private);
        for (key, body, attachments, started_at, updated_at, members) in drafts {
            let audience: Arc<[Id]> = members.into_iter().filter(|m| *m != key.0).collect();
            let kept = Kept { body, attachments, recording: None, started_at, updated_at, audience };
            if !kept.is_empty() {
                self.kept.insert(key, kept);
            }
        }
    }

    /// The files' ids a draft holds now (to tell whether they changed).
    pub fn attachment_ids(&self, key: Key) -> Option<Vec<Id>> {
        self.kept.get(&key).map(|k| ids(&k.attachments))
    }

    /// The files a draft holds now.
    pub fn attachments(&self, key: Key) -> Vec<Attachment> {
        self.kept.get(&key).map(|k| k.attachments.clone()).unwrap_or_default()
    }

    /// A draft as it is now, if there is one.
    pub fn draft(&self, key: Key) -> Option<Draft> {
        self.kept.get(&key).map(|kept| shown(key, kept))
    }
}

fn ids(attachments: &[Attachment]) -> Vec<Id> {
    attachments.iter().map(|a| a.id).collect()
}

/// Tells what changed to whom.
pub fn tell(state: &AppState, told: Told) {
    for (audience, event) in told {
        if !audience.is_empty() {
            state.live.send(Some(audience.to_vec()), event);
        }
    }
}

/// Typing begins or goes on (`true`), or stops, for `user` in a place, as its members hear it (`audience`, with the
/// place's other party if it is a direct conversation).
async fn typing(state: &AppState, user: Id, channel_id: Id, thread_root: Option<Id>, on: bool, audience: Audience) {
    let activity = PlaceActivity { channel_id, thread_root, user_id: user, activity: Activity::Typing };
    let now = crate::db::now();
    let changes = state.live.track(|tracker| tracker.activity_for(activity, on, audience, now, TYPING_LASTS));
    crate::presence::tell(state, changes).await;
}

/// Takes in a draft from `me`'s client over `connection`, given the place's members (read lately, with its other party
/// if it is a direct conversation). Its files are read again only when they change.
pub async fn take(state: &AppState, connection: u64, me: Id, update: DraftUpdate, audience: impl Into<Audience>) {
    let audience: Audience = audience.into();
    if !audience.members.contains(&me) {
        return;
    }
    let key = (me, update.channel_id, update.thread_root);
    let wanted: Vec<Id> = update.attachments.iter().copied().take(MAX_FILES).collect();
    let attachments = match state.live.drafts(|d| d.attachment_ids(key)) {
        Some(known) if known == wanted => state.live.drafts(|d| d.attachments(key)),
        _ if wanted.is_empty() => Vec::new(),
        _ => crate::files::unsent_of(&state.db, me, &wanted).await.unwrap_or_default(),
    };
    let now = crate::db::now();
    let outcome = state.live.drafts(|d| d.update(me, connection, update, attachments, &audience.members, now));
    tell(state, outcome.told);
    // (An agent in the place may be told someone started writing there, see `writing`.)
    if outcome.began {
        crate::writing::began(state, me, key.1, key.2);
    }
    if let Some(on) = outcome.typing {
        typing(state, me, key.1, key.2, on, audience).await;
    }
}

/// A message was posted by `user` in a place (`thread_roots`: the thread as asked and as it is, which may differ): its
/// draft there is gone, it became the message, and typing there stops.
pub async fn posted(state: &AppState, user: Id, channel_id: Id, thread_roots: &[Option<Id>], message: Id) {
    for thread_root in thread_roots.iter().copied().collect::<HashSet<_>>() {
        let told = state.live.drafts(|d| d.end((user, channel_id, thread_root), Some(message)));
        tell(state, told);
        typing(state, user, channel_id, thread_root, false, Audience::default()).await;
    }
}

/// A live connection of `user`'s closed: what it was recording stops.
pub fn disconnected(state: &AppState, user: Id, connection: u64) {
    let now = crate::db::now();
    let told = state.live.drafts(|d| d.disconnected(user, connection, now));
    tell(state, told);
}

/// Whether `user` shares their drafts live, stored and told.
pub async fn share(state: &AppState, user: Id, shared: bool) -> crate::error::ApiResult<()> {
    state.db.conn().await.execute("UPDATE users SET live_drafts = ?1 WHERE id = ?2", (i64::from(shared), user)).await?;
    let told = state.live.drafts(|d| d.share(user, shared));
    tell(state, told);
    Ok(())
}

/// Whether `user` shares their drafts live, as stored.
pub async fn shares(db: &Db, user: Id) -> bool {
    let conn = db.conn().await;
    let Ok(mut rows) = conn.query("SELECT live_drafts FROM users WHERE id = ?1", [user]).await else { return true };
    match rows.next().await {
        Ok(Some(row)) => row.get::<i64>(0).map_or(true, |v| v != 0),
        _ => true,
    }
}

/// Writes drafts changed, on the database's connection `conn`.
async fn write_on(conn: &turso::Connection, changes: Vec<(Key, Option<Stored>)>) {
    for ((user, channel, thread), stored) in changes {
        let thread = thread.unwrap_or(0);
        let written = match stored {
            Some((body, files, started_at, updated_at)) => {
                let files = files.iter().map(Id::to_string).collect::<Vec<_>>().join(",");
                conn.execute(
                    "INSERT OR REPLACE INTO drafts (user_id, channel_id, thread_root, body, attachments, started_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    (user, channel, thread, body.as_str(), files.as_str(), started_at, updated_at),
                )
                .await
            }
            None => {
                conn.execute(
                    "DELETE FROM drafts WHERE user_id = ?1 AND channel_id = ?2 AND thread_root = ?3",
                    (user, channel, thread),
                )
                .await
            }
        };
        if let Err(e) = written {
            tracing::warn!("Could not keep the draft of user {user} in conversation {channel}: {e}");
        }
    }
}

/// Reads what the database keeps: the drafts (with their files still unsent, and their places' members), and who keeps
/// their drafts to themselves.
pub async fn read(db: &Db) -> (Vec<Restored>, Vec<Id>) {
    let mut rows_read: Vec<(Key, String, String, Timestamp, Timestamp)> = Vec::new();
    let mut private = Vec::new();
    {
        let conn = db.conn().await;
        if let Ok(mut rows) = conn
            .query("SELECT user_id, channel_id, thread_root, body, attachments, started_at, updated_at FROM drafts", ())
            .await
        {
            while let Ok(Some(row)) = rows.next().await {
                let read = (|| -> turso::Result<_> {
                    let thread: Id = row.get(2)?;
                    let key = (row.get(0)?, row.get(1)?, (thread != 0).then_some(thread));
                    Ok((key, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?))
                })();
                if let Ok(read) = read {
                    rows_read.push(read);
                }
            }
        }
        if let Ok(mut rows) = conn.query("SELECT id FROM users WHERE live_drafts = 0", ()).await {
            while let Ok(Some(row)) = rows.next().await {
                if let Ok(id) = row.get::<Id>(0) {
                    private.push(id);
                }
            }
        }
    }
    let mut members: HashMap<Id, Vec<Id>> = HashMap::new();
    let mut drafts = Vec::new();
    for (key, body, files, started_at, updated_at) in rows_read {
        let wanted: Vec<Id> = files.split(',').filter_map(|id| id.parse().ok()).collect();
        let attachments =
            if wanted.is_empty() { Vec::new() } else { crate::files::unsent_of(db, key.0, &wanted).await.unwrap_or_default() };
        let place = match members.get(&key.1) {
            Some(place) => place.clone(),
            None => {
                let channel = crate::chat::channel_by_id(db, key.1).await.ok().flatten();
                let place = channel.map(|c| c.members).unwrap_or_default();
                members.insert(key.1, place.clone());
                place
            }
        };
        // A draft in a conversation its writer has left is dropped.
        if place.contains(&key.0) {
            drafts.push((key, body, attachments, started_at, updated_at, place));
        }
    }
    (drafts, private)
}

/// Writes the drafts changed since they were last written, now (every second, and before the server stops).
pub async fn flush(state: &AppState) {
    let conn = state.db.conn().await;
    flush_on(state, &conn).await;
}

/// `flush`, on the database's connection `conn`, which the caller holds: a restart holds it from here until the process
/// is replaced, so nothing changed before is left unwritten. (The changes are taken only once the connection is held,
/// so none taken waits for it while a restart holds it, and is lost.)
pub async fn flush_on(state: &AppState, conn: &turso::Connection) {
    let changes = state.live.drafts(Drafts::unwritten);
    write_on(conn, changes).await;
}

/// Starts keeping the drafts: those stored are read first, then every second those changed are written.
pub async fn start(state: &AppState) {
    let (drafts, private) = read(&state.db).await;
    state.live.drafts(|d| d.restore(drafts, private));
    let state = state.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(WRITE_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            flush(&state).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use polybius_protocol::AttachmentKind;

    use super::*;

    const ADA: Id = 1;
    const BO: Id = 2;
    const CY: Id = 3;
    const HERE: Id = 7;

    fn members() -> Vec<Id> {
        vec![ADA, BO, CY]
    }

    fn update(body: &str) -> DraftUpdate {
        DraftUpdate { channel_id: HERE, thread_root: None, body: body.to_owned(), attachments: Vec::new(), recording: false }
    }

    fn file(id: Id) -> Attachment {
        Attachment {
            id,
            name: format!("f{id}.png"),
            mime: "image/png".into(),
            size: 3,
            kind: AttachmentKind::Image,
            duration_ms: None,
            transcript: None,
        }
    }

    fn audience(told: &Told) -> Vec<Vec<Id>> {
        told.iter().map(|(who, _)| who.to_vec()).collect()
    }

    #[test]
    fn a_draft_goes_to_the_others_in_its_place() {
        let mut drafts = Drafts::default();
        let outcome = drafts.update(ADA, 1, update("Hel"), Vec::new(), &members(), 1_000);
        assert_eq!((outcome.typing, outcome.began), (Some(true), true));
        assert_eq!(audience(&outcome.told), vec![vec![BO, CY]], "its writer is left out");
        let Event::Draft(draft) = &outcome.told[0].1 else { panic!("{:?}", outcome.told) };
        assert_eq!((draft.body.as_str(), draft.started_at, draft.recording), ("Hel", 1_000, false));

        // A change: told again, it began when it began.
        let outcome = drafts.update(ADA, 1, update("Hello"), Vec::new(), &members(), 1_250);
        let Event::Draft(draft) = &outcome.told[0].1 else { panic!() };
        assert_eq!((draft.body.as_str(), draft.started_at, draft.updated_at), ("Hello", 1_000, 1_250));
        assert!(!outcome.began);

        // The same again: nothing to tell, and no typing.
        assert_eq!(drafts.update(ADA, 1, update("Hello"), Vec::new(), &members(), 1_500), Outcome::default());

        // However long it lay untouched, a box that is not empty begins nothing when written in again.
        assert!(!drafts.update(ADA, 1, update("Hello?"), Vec::new(), &members(), 1_500 + 3_600_000).began);

        // Emptied, it is gone for everyone, and typing stops.
        let outcome = drafts.update(ADA, 1, update("  "), Vec::new(), &members(), 2_000);
        assert_eq!(outcome.typing, Some(false));
        assert_eq!(
            outcome.told,
            vec![(
                Arc::from(vec![BO, CY]),
                Event::DraftEnded { user_id: ADA, channel_id: HERE, thread_root: None, posted: None }
            )]
        );
        assert!(drafts.seen_by(BO, &HashSet::from([HERE])).is_empty());

        // Emptied, the next start begins it again: a word, a file, a recording alike.
        assert!(drafts.update(ADA, 1, update("Again"), Vec::new(), &members(), 3_000).began);
        drafts.update(ADA, 1, update(""), Vec::new(), &members(), 3_100);
        assert!(drafts.update(ADA, 1, update("\u{FFFC}"), vec![file(7)], &members(), 3_200).began);
        drafts.update(ADA, 1, update(""), Vec::new(), &members(), 3_300);
        assert!(drafts.update(ADA, 1, DraftUpdate { recording: true, ..update("") }, Vec::new(), &members(), 3_400).began);
    }

    #[test]
    fn only_members_write_and_see_drafts() {
        let mut drafts = Drafts::default();
        // Someone not in the place writes nothing there.
        assert_eq!(drafts.update(9, 1, update("Hi"), Vec::new(), &members(), 0), Outcome::default());
        assert!(drafts.seen_by(9, &HashSet::from([HERE])).is_empty());
        drafts.update(ADA, 1, update("Hi"), Vec::new(), &members(), 0);
        // Bo sees it where he is a member; someone who is not in the place does not.
        assert_eq!(drafts.seen_by(BO, &HashSet::from([HERE])).len(), 1);
        assert!(drafts.seen_by(9, &HashSet::from([8])).is_empty());
        // Its writer finds it, wherever they look from.
        assert_eq!(drafts.seen_by(ADA, &HashSet::new()).len(), 1);
        // Someone who left the place hears it is gone at its next change.
        let outcome = drafts.update(ADA, 1, update("Hi Bo"), Vec::new(), &[ADA, BO], 10);
        assert_eq!(audience(&outcome.told), vec![vec![CY], vec![BO]]);
        assert!(matches!(outcome.told[0].1, Event::DraftEnded { .. }));
    }

    #[test]
    fn drafts_show_in_the_order_they_began() {
        let mut drafts = Drafts::default();
        drafts.update(BO, 2, update("Second"), Vec::new(), &members(), 2_000);
        drafts.update(ADA, 1, update("First"), Vec::new(), &members(), 1_000);
        drafts.update(CY, 3, update("Third"), Vec::new(), &members(), 3_000);
        // A later change keeps each where it began.
        drafts.update(ADA, 1, update("First, changed"), Vec::new(), &members(), 4_000);
        let order: Vec<Id> = drafts.seen_by(CY, &HashSet::from([HERE])).iter().map(|d| d.user_id).collect();
        assert_eq!(order, vec![ADA, BO, CY]);
    }

    #[test]
    fn private_drafts_stay_with_their_writer() {
        let mut drafts = Drafts::default();
        drafts.update(ADA, 1, update("Visible"), vec![file(5)], &members(), 0);
        assert_eq!(drafts.showing(ADA, 5), vec![HERE]);
        // Turning sharing off: the others hear the draft go; it is kept for its writer.
        let told = drafts.share(ADA, false);
        assert_eq!(audience(&told), vec![vec![BO, CY]]);
        assert!(matches!(told[0].1, Event::DraftEnded { posted: None, .. }));
        assert!(drafts.seen_by(BO, &HashSet::from([HERE])).is_empty());
        assert_eq!(drafts.seen_by(ADA, &HashSet::new()).len(), 1);
        assert!(drafts.showing(ADA, 5).is_empty(), "its files are its writer's alone again");
        // Changes are not told, but typing still is.
        let outcome = drafts.update(ADA, 1, update("Hidden"), Vec::new(), &members(), 10);
        assert!(outcome.told.is_empty());
        assert_eq!(outcome.typing, Some(true));
        assert!(drafts.share(ADA, false).is_empty());
        // Back on: the others see it again, as it is now.
        let told = drafts.share(ADA, true);
        let Event::Draft(draft) = &told[0].1 else { panic!() };
        assert_eq!(draft.body, "Hidden");
    }

    #[test]
    fn files_and_typing() {
        let mut drafts = Drafts::default();
        // Only a file: a draft, but not typing.
        let outcome = drafts.update(ADA, 1, update("\u{FFFC}"), vec![file(5)], &members(), 0);
        assert_eq!(outcome.typing, Some(false));
        let Event::Draft(draft) = &outcome.told[0].1 else { panic!() };
        assert_eq!(draft.attachments, vec![file(5)]);
        assert_eq!(drafts.attachment_ids((ADA, HERE, None)), Some(vec![5]));
        // Words around the file: typing.
        assert_eq!(drafts.update(ADA, 1, update("Look \u{FFFC}"), vec![file(5)], &members(), 10).typing, Some(true));
        // Another file, the words the same: told, not typing.
        let outcome = drafts.update(ADA, 1, update("Look \u{FFFC}\u{FFFC}"), vec![file(5), file(6)], &members(), 20);
        assert_eq!(outcome.typing, None);
        assert_eq!(outcome.told.len(), 1);
        // Other parties' files never show through someone else's draft.
        assert!(drafts.showing(BO, 5).is_empty());
    }

    #[test]
    fn recording_shows_until_it_stops_or_its_connection_closes() {
        let mut drafts = Drafts::default();
        let recording = DraftUpdate { recording: true, ..update("") };
        let outcome = drafts.update(ADA, 1, recording.clone(), Vec::new(), &members(), 0);
        let Event::Draft(draft) = &outcome.told[0].1 else { panic!() };
        assert!(draft.recording);
        // Another device of hers, not recording, does not stop it.
        assert!(drafts.update(ADA, 2, update(""), Vec::new(), &members(), 5).told.is_empty());
        assert_eq!(drafts.seen_by(BO, &HashSet::from([HERE])).len(), 1);
        // The recording connection closing: it is gone (nothing else was written).
        assert!(drafts.disconnected(ADA, 2, 6).is_empty());
        let told = drafts.disconnected(ADA, 1, 7);
        assert!(matches!(told[0].1, Event::DraftEnded { .. }));
        // With words written, the draft stays, no longer recording.
        drafts.update(ADA, 1, DraftUpdate { recording: true, ..update("Listen") }, Vec::new(), &members(), 10);
        let told = drafts.disconnected(ADA, 1, 11);
        let Event::Draft(draft) = &told[0].1 else { panic!() };
        assert!(!draft.recording);
        // Recording is not kept in the database.
        assert!(drafts.unwritten().iter().all(|(_, stored)| stored.as_ref().is_none_or(|s| s.0 == "Listen")));
    }

    #[test]
    fn sending_ends_the_draft_as_the_message() {
        let mut drafts = Drafts::default();
        drafts.update(ADA, 1, DraftUpdate { thread_root: Some(40), ..update("In the thread") }, Vec::new(), &members(), 0);
        drafts.update(ADA, 1, update("In the conversation"), Vec::new(), &members(), 0);
        let told = drafts.end((ADA, HERE, Some(40)), Some(41));
        assert_eq!(
            told,
            vec![(
                Arc::from(vec![BO, CY]),
                Event::DraftEnded { user_id: ADA, channel_id: HERE, thread_root: Some(40), posted: Some(41) }
            )]
        );
        assert!(drafts.end((ADA, HERE, Some(40)), Some(41)).is_empty());
        // The conversation's own draft stays.
        let left = drafts.seen_by(BO, &HashSet::from([HERE]));
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].thread_root, None);
    }

    #[test]
    fn leaving_a_place_ends_ones_drafts_there() {
        let mut drafts = Drafts::default();
        drafts.update(ADA, 1, DraftUpdate { thread_root: Some(40), ..update("Thread") }, Vec::new(), &members(), 0);
        drafts.update(ADA, 1, update("Conversation"), Vec::new(), &members(), 0);
        drafts.update(ADA, 1, DraftUpdate { channel_id: 8, ..update("Elsewhere") }, Vec::new(), &members(), 0);
        let told = drafts.left(ADA, HERE);
        assert_eq!(told.len(), 2);
        assert!(told.iter().all(|(_, e)| matches!(e, Event::DraftEnded { channel_id: HERE, posted: None, .. })));
        assert_eq!(drafts.seen_by(ADA, &HashSet::new()).len(), 1);
    }

    #[test]
    fn what_is_written_and_restored() {
        let mut drafts = Drafts::default();
        drafts.update(ADA, 1, update("Kept"), vec![file(5)], &members(), 100);
        drafts.update(BO, 2, update("Gone soon"), Vec::new(), &members(), 200);
        let first = drafts.unwritten();
        assert_eq!(first.len(), 2);
        assert_eq!(first[0], ((ADA, HERE, None), Some(("Kept".to_owned(), vec![5], 100, 100))));
        assert!(drafts.unwritten().is_empty(), "written once");
        drafts.update(BO, 2, update(""), Vec::new(), &members(), 300);
        assert_eq!(drafts.unwritten(), vec![((BO, HERE, None), None)]);

        let mut restored = Drafts::default();
        restored.restore(vec![((ADA, HERE, None), "Kept".into(), vec![file(5)], 100, 100, members())], vec![CY]);
        let seen = restored.seen_by(BO, &HashSet::from([HERE]));
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].attachments, vec![file(5)]);
        // Who keeps their drafts private stays so.
        restored.update(CY, 3, update("Mine"), Vec::new(), &members(), 0);
        assert_eq!(restored.seen_by(BO, &HashSet::from([HERE])).len(), 1);
        // Its audience is known: ending it tells the others.
        assert_eq!(audience(&restored.end((ADA, HERE, None), None)), vec![vec![BO, CY]]);
    }

    #[test]
    fn a_restart_keeps_words_and_files_not_recording() {
        let mut drafts = Drafts::default();
        // Ada records a voice message under her words and a file; Bo only records.
        drafts.update(ADA, 1, DraftUpdate { recording: true, ..update("Listen \u{FFFC}") }, vec![file(5)], &members(), 100);
        drafts.update(BO, 2, DraftUpdate { recording: true, ..update("") }, Vec::new(), &members(), 100);
        // A restart: what was stored is read back, as `read` gives it.
        let stored: Vec<Restored> = drafts
            .unwritten()
            .into_iter()
            .filter_map(|(key, stored)| {
                let (body, ids, started_at, updated_at) = stored?;
                Some((key, body, ids.into_iter().map(file).collect(), started_at, updated_at, members()))
            })
            .collect();
        let mut again = Drafts::default();
        again.restore(stored, Vec::new());
        // The recording belonged to a connection gone with the server: no one records, and a draft that was only a
        // recording is gone.
        let seen = again.seen_by(CY, &HashSet::from([HERE]));
        assert_eq!(seen.len(), 1);
        assert_eq!((seen[0].user_id, seen[0].recording, seen[0].attachments.clone()), (ADA, false, vec![file(5)]));
        // A new connection given the old one's number stops nothing.
        assert!(again.disconnected(ADA, 1, 150).is_empty());
        // Her client comes back with what she wrote meanwhile: it wins over what was stored, its file kept.
        let outcome = again.update(ADA, 1, update("Listen to this \u{FFFC}"), vec![file(5)], &members(), 200);
        assert_eq!(outcome.typing, Some(true));
        let draft = again.draft((ADA, HERE, None)).unwrap();
        assert_eq!((draft.body.as_str(), draft.started_at, draft.attachments), ("Listen to this \u{FFFC}", 100, vec![file(5)]));
    }

    /// A workspace of its own: Ada and Bo in #general (1), Cy alone in #design (2).
    async fn workspace(name: &str) -> (AppState, std::path::PathBuf) {
        let data = std::env::temp_dir().join(format!("polybius-drafts-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let state = crate::open_workspace(crate::layout::Layout::legacy(&data)).await.unwrap();
        state
            .db
            .conn()
            .await
            .execute_batch(
                "INSERT INTO users (username, display_name, password_hash, role, created_at)
                 VALUES ('ada', 'Ada', '!', 'head', 0), ('bo', 'Bo', '!', 'member', 0), ('cy', 'Cy', '!', 'member', 0);
                 INSERT INTO grants (user_id, power, granted_at) SELECT id, 'admin', 0 FROM users WHERE role = 'head';
                 INSERT INTO channels (kind, name, created_by, created_at) VALUES ('channel', 'general', 1, 0), ('channel', 'design', 3, 0);
                 INSERT INTO members (channel_id, user_id, joined_at) VALUES (1, 1, 0), (1, 2, 0), (2, 3, 0);
                 INSERT INTO attachments (uploader_id, name, mime, size, kind, created_at)
                 VALUES (1, 'plan.png', 'image/png', 3, 'image', 0), (2, 'bo.png', 'image/png', 3, 'image', 0);",
            )
            .await
            .unwrap();
        (state, data)
    }

    async fn members_of(state: &AppState, channel: Id) -> Arc<[Id]> {
        crate::chat::channel_by_id(&state.db, channel).await.unwrap().unwrap().members.into()
    }

    #[tokio::test]
    async fn relayed_kept_and_ended_by_sending() {
        let (state, data) = workspace("relay").await;
        let mut heard = state.live.listen();
        let general = members_of(&state, 1).await;
        // Ada writes in #general with her file, and Bo's file she lists is not taken.
        let draft = DraftUpdate {
            channel_id: 1,
            thread_root: None,
            body: "Plan \u{FFFC}".into(),
            attachments: vec![1, 2],
            recording: false,
        };
        take(&state, 1, 1, draft, general.clone()).await;
        let events = heard.drain();
        let relayed: Vec<_> = events.iter().filter(|(_, e)| matches!(e, Event::Draft(_))).collect();
        assert_eq!(relayed.len(), 1);
        assert_eq!(relayed[0].0.as_deref(), Some(&[2][..]), "to Bo alone");
        let Event::Draft(shown) = &relayed[0].1 else { panic!() };
        assert_eq!(shown.attachments.iter().map(|a| a.id).collect::<Vec<_>>(), vec![1]);
        // Typing comes from the draft, for the place's members.
        assert!(events.iter().any(|(who, e)| matches!(e, Event::Activity { active: true, .. })
            && who.as_ref().is_some_and(|who| who.contains(&1) && who.contains(&2))));
        // Her file opens for Bo, as it will once sent; not for Cy, who is not in #general.
        assert!(crate::files::in_draft_for(&state, 1, 1, 2).await.unwrap());
        assert!(!crate::files::in_draft_for(&state, 1, 1, 3).await.unwrap());

        // Cy, not in #general, writes nothing there.
        take(&state, 2, 3, DraftUpdate { channel_id: 1, body: "Hi".into(), ..DraftUpdate::default() }, general.clone()).await;
        assert!(heard.drain().is_empty());

        // Kept in the database, and read back as it was.
        flush(&state).await;
        let (stored, private) = read(&state.db).await;
        assert_eq!(stored.len(), 1);
        assert_eq!((stored[0].0, stored[0].1.as_str(), stored[0].2.len()), ((1, 1, None), "Plan \u{FFFC}", 1));
        assert!(private.is_empty());

        // Sending ends it as the message, for everyone.
        let ada = crate::auth::user_by_id(&state.db, 1).await.unwrap().unwrap();
        let form = polybius_protocol::NewMessage { body: "Plan".into(), thread_root: None, attachments: vec![1], anchor: None };
        let (message, _) = crate::chat::post_as(&state, 1, &ada, form).await.unwrap();
        let events = heard.drain();
        assert!(events.iter().any(|(who, e)| who.as_deref() == Some(&[2][..])
            && *e == Event::DraftEnded { user_id: 1, channel_id: 1, thread_root: None, posted: Some(message.id) }));
        assert!(state.live.drafts(|d| d.seen_by(1, &HashSet::new())).is_empty());
        flush(&state).await;
        assert!(read(&state.db).await.0.is_empty());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn sharing_is_stored_and_survives_a_restart() {
        let (state, data) = workspace("share").await;
        assert!(shares(&state.db, 2).await);
        take(
            &state,
            1,
            2,
            DraftUpdate { channel_id: 1, body: "Hello".into(), ..DraftUpdate::default() },
            members_of(&state, 1).await,
        )
        .await;
        let mut heard = state.live.listen();
        share(&state, 2, false).await.unwrap();
        assert!(!shares(&state.db, 2).await);
        assert!(heard.drain().iter().any(|(who, e)| who.as_deref() == Some(&[1][..]) && matches!(e, Event::DraftEnded { .. })));
        flush(&state).await;
        // A restart: the draft comes back, and stays Bo's alone.
        let mut again = Drafts::default();
        let (stored, private) = read(&state.db).await;
        again.restore(stored, private);
        assert_eq!(again.seen_by(2, &HashSet::new()).len(), 1);
        assert!(again.seen_by(1, &HashSet::from([1])).is_empty());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
