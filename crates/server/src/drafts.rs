//! Drafts: what each party is writing in a place (a conversation, or a thread in it). Its writer's client sends it over
//! the live connection as it changes, a few times a second at most (`DraftUpdate`). The server keeps it in memory and
//! writes it to the database within a second, so it survives a reload and a restart.
//!
//! Who sees a draft live depends on who writes it. An agent's draft shows to everyone in its place, as a faded bubble
//! at the bottom with its files: that is how people watch an answer being written. A person's draft never shows to
//! other people: only the agents in its place read it (with their `drafts` tool, and in what Polybius tells them), to
//! get their answer ready, while the person lets them (the default, in Settings → Profile). Its text never reaches
//! another person's page, in a live event or through the API. Everyone still sees that someone is writing: typing
//! comes from here in any case (a change to a draft's words is typing, which stops four seconds after the last one),
//! and recording and attaching from the client's own signals (see `presence`), never from the draft's text. Sending a
//! message ends its draft for everyone. Its writer's other pages (another device, another tab) are told it live as
//! it changes, so their message box shows what this one does.
//!
//! A draft belongs to one party in one place. A person's comes from their client; an agent's from its workspace tools
//! (`agent_tools`), which write it, add files to it and send it.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

use polybius_protocol::{Activity, Attachment, Draft, DraftUpdate, Event, Id, PlaceActivity, RecordingShown, Timestamp};

use crate::{
    AppState,
    db::{Db, RowIds, key_of},
    presence::Audience,
};

/// Where a draft is written: its writer, the conversation, and the thread in it (or none).
pub type Key = (Id, Id, Option<Id>);

/// Two keys in a fixed order, to list drafts the same way every time: by writer, then by place (`listing_order`).
fn key_order(a: &Key, b: &Key) -> std::cmp::Ordering {
    crate::ids::fixed_order(&a.0, &b.0).then_with(|| polybius_protocol::listing_order(&(a.1, a.2), &(b.1, b.2)))
}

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
    /// That recording, as the writer's other devices show it.
    recording_shown: Option<RecordingShown>,
    started_at: Timestamp,
    updated_at: Timestamp,
    /// The place's other members when it was last told (its writer left out): those of them who see it heard of it.
    audience: Arc<[Id]>,
    /// Its revision, and the page whose change made it (see `DraftUpdate::base`).
    revision: u64,
    page: Option<String>,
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
    /// The change was refused, made on an older copy: the draft as it is (none: it ended), for the page that sent it.
    pub stale: Option<Option<Draft>>,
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
    /// The parties who keep their drafts to themselves: the agents see only that they type.
    private: HashSet<Id>,
    /// The drafts changed since they were last written.
    unwritten: HashSet<Key>,
    /// The workspace's agents: their drafts show to everyone, and they read the people's.
    agents: HashSet<Id>,
    /// Whether the agents were read from the database yet.
    agents_known: bool,
    /// The last revision given (they only grow, and start from the clock, so none is given twice across restarts).
    last_revision: u64,
    /// The revision each draft ended at (sent, or emptied): a page that missed the end cannot bring it back.
    ended_at: HashMap<Key, (u64, Option<String>)>,
}

fn shown(key: Key, kept: &Kept) -> Draft {
    Draft {
        user_id: key.0,
        channel_id: key.1,
        thread_root: key.2,
        body: kept.body.clone(),
        attachments: kept.attachments.clone(),
        recording: kept.recording.is_some(),
        recording_shown: kept.recording.and(kept.recording_shown.clone()),
        started_at: kept.started_at,
        updated_at: kept.updated_at,
        revision: kept.revision,
    }
}

/// What of a draft its writer's other pages show: its text, its files and the recording under way.
fn same_as(draft: &Draft) -> (String, Vec<Id>, bool, Option<RecordingShown>) {
    (draft.body.clone(), ids(&draft.attachments), draft.recording, draft.recording_shown.clone())
}

fn ended(key: Key, posted: Option<Id>) -> Event {
    Event::DraftEnded { user_id: key.0, channel_id: key.1, thread_root: key.2, posted }
}

impl Drafts {
    /// A new revision.
    fn next_revision(&mut self) -> u64 {
        #[allow(clippy::cast_sign_loss)]
        let clock = (crate::db::now().max(0) as u64).saturating_mul(1000);
        self.last_revision = (self.last_revision + 1).max(clock);
        self.last_revision
    }

    /// Whether a change from `page`, made on the revision `base` (none: the page knew of no draft there), is stale: the
    /// draft was changed since by another page, or ended by one. A change from no page (an agent's, an older client's)
    /// never is. On a draft read back after a restart (no page made it), a page that knew of none, or of it or later,
    /// goes on (what was typed while the server was away goes), and one that held an older draft is stale.
    fn stale(&self, key: Key, base: Option<u64>, page: Option<&str>) -> bool {
        let Some(page) = page else { return false };
        match (self.kept.get(&key), base) {
            (Some(kept), _) if kept.page.as_deref() == Some(page) => false,
            // (A draft read back after a restart, or last changed from no page: a page that knew it, or a later one,
            // goes on from it; one that held an older one is stale. Read back, its revision is when it was last saved.)
            (Some(kept), Some(base)) if kept.page.is_none() => base < kept.revision,
            (Some(kept), None) if kept.page.is_none() => false,
            (Some(kept), Some(base)) => kept.revision != base,
            // (It knew of none, and another page wrote one since.)
            (Some(_), None) => true,
            // (Ended since by another page; the page that emptied it goes on from nothing.)
            (None, Some(base)) => {
                self.ended_at.get(&key).is_some_and(|(ended, by)| *ended > base && by.as_deref() != Some(page))
            }
            (None, None) => false,
        }
    }

    fn shares(&self, user: Id) -> bool {
        !self.private.contains(&user)
    }

    fn is_agent(&self, user: Id) -> bool {
        self.agents.contains(&user)
    }

    /// Takes in the workspace's agents (all of them, as the database has them).
    pub fn know_agents(&mut self, agents: impl IntoIterator<Item = Id>) {
        self.agents.extend(agents);
        self.agents_known = true;
    }

    /// Takes in one agent: one writing its draft is known to be one.
    pub fn know_agent(&mut self, agent: Id) {
        self.agents.insert(agent);
    }

    /// The words of the draft `key`, if there is one.
    pub fn body(&self, key: Key) -> Option<String> {
        self.kept.get(&key).map(|kept| kept.body.clone())
    }

    /// The words of the newest drafts `writer` has, `at_most` of them, with where each is (those with words only),
    /// the latest changed first.
    pub fn written_by(&self, writer: Id, at_most: usize) -> Vec<(Key, String)> {
        let mut found: Vec<(&Key, &Kept)> =
            self.kept.iter().filter(|(key, kept)| key.0 == writer && !words(&kept.body).trim().is_empty()).collect();
        found.sort_by(|(a, kept_a), (b, kept_b)| kept_b.updated_at.cmp(&kept_a.updated_at).then_with(|| key_order(a, b)));
        found.into_iter().take(at_most).map(|(key, kept)| (*key, kept.body.clone())).collect()
    }

    /// Who sees a draft of `writer`'s among `others`, the place's other members: all of them for an agent's draft, only
    /// the agents for a person's.
    fn seers(&self, writer: Id, others: &[Id]) -> Arc<[Id]> {
        if self.is_agent(writer) { others.into() } else { others.iter().copied().filter(|m| self.is_agent(*m)).collect() }
    }

    /// Whether `viewer` sees `writer`'s draft in a place they are both in: an agent's, anyone; a person's, the agents,
    /// while that person shares their drafts.
    fn sees(&self, viewer: Id, writer: Id) -> bool {
        self.shares(writer) && (self.is_agent(writer) || self.is_agent(viewer))
    }

    /// What to tell of a draft of `writer`'s, among `others` (the place's other members): `event`, to those who see it.
    /// Nothing while it is kept to its writer, or when no one there sees it.
    fn telling(&self, writer: Id, others: &[Id], event: Event) -> Option<(Arc<[Id]>, Event)> {
        let seers = self.seers(writer, others);
        (self.shares(writer) && !seers.is_empty()).then_some((seers, event))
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
        if self.stale(key, update.base, update.page.as_deref()) {
            let now = self.kept.get(&key).map(|kept| shown(key, kept));
            return Outcome { stale: Some(now), ..Outcome::default() };
        }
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
        // (As the recording connection last said it; another's change leaves it.)
        let recording_shown = match recording {
            Some(by) if by == connection => update.recording_shown.clone(),
            Some(_) => before.as_ref().and_then(|k| k.recording_shown.clone()),
            None => None,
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
            recording_shown,
            started_at: before.as_ref().map_or(now, |k| k.started_at),
            updated_at: now,
            audience: audience.clone(),
            revision: before.as_ref().map_or(0, |k| k.revision),
            page: update.page.clone(),
        };
        if next.is_empty() {
            let told = self.end(key, None);
            if let Some(ended) = self.ended_at.get_mut(&key) {
                ended.1.clone_from(&update.page);
            }
            return Outcome { told, typing, began: false, stale: None };
        }
        // (An emptied draft is gone: there is none before only when the box was empty.)
        let began = before.is_none();
        let changed_content =
            before.as_ref().is_none_or(|k| k.body != next.body || ids(&k.attachments) != ids(&next.attachments));
        let changed = changed_content || before.as_ref().is_some_and(|k| k.recording.is_some() != next.recording.is_some());
        if !changed {
            // (The audience is kept as it was told; the recording, paused or going on, as it is now: only the writer's
            // other pages show it.)
            if let Some(kept) = self.kept.get_mut(&key) {
                kept.recording_shown = next.recording_shown;
                kept.recording = next.recording;
            }
            return Outcome { told: Vec::new(), typing, began, stale: None };
        }
        let mut next = next;
        next.revision = self.next_revision();
        self.ended_at.remove(&key);
        if changed_content {
            self.unwritten.insert(key);
        }
        let mut told = Vec::new();
        // Those no longer in the place hear it is gone.
        if let Some(before) = &before {
            let gone: Vec<Id> = before.audience.iter().copied().filter(|m| !audience.contains(m)).collect();
            told.extend(self.telling(user, &gone, ended(key, None)));
        }
        told.extend(self.telling(user, &audience, Event::Draft(shown(key, &next))));
        self.kept.insert(key, next);
        Outcome { told, typing, began, stale: None }
    }

    /// Ends a draft: it was emptied, or sent (`posted`: the message it became). Its audience hears it is gone.
    pub fn end(&mut self, key: Key, posted: Option<Id>) -> Told {
        let Some(kept) = self.kept.remove(&key) else { return Vec::new() };
        let revision = self.next_revision();
        self.ended_at.insert(key, (revision, None));
        self.unwritten.insert(key);
        self.telling(key.0, &kept.audience, ended(key, posted)).into_iter().collect()
    }

    /// `user` left the conversation `channel_id` (or was removed): their drafts there, its threads' too, are gone.
    pub fn left(&mut self, user: Id, channel_id: Id) -> Told {
        let mut keys: Vec<Key> = self.kept.keys().filter(|k| k.0 == user && k.1 == channel_id).copied().collect();
        keys.sort_unstable_by(key_order);
        keys.into_iter().flat_map(|key| self.end(key, None)).collect()
    }

    /// Whether `user` shares their drafts live (with the agents, for a person). Those who see them hear their drafts go,
    /// or come.
    pub fn share(&mut self, user: Id, shared: bool) -> Told {
        if self.shares(user) == shared {
            return Vec::new();
        }
        if shared {
            self.private.remove(&user);
        } else {
            self.private.insert(user);
        }
        // (Told as it is shared, or before it stops being.)
        let mut told: Told = self
            .kept
            .iter()
            .filter(|(key, _)| key.0 == user)
            .filter_map(|(key, kept)| {
                let event = if shared { Event::Draft(shown(*key, kept)) } else { ended(*key, None) };
                let seers = self.seers(key.0, &kept.audience);
                (!seers.is_empty()).then_some((seers, event))
            })
            .collect();
        told.sort_by_key(|(_, event)| format!("{event:?}"));
        told
    }

    /// Where `user`'s live connection `connection` records.
    pub fn recorded_by(&self, user: Id, connection: u64) -> Vec<Key> {
        self.kept.iter().filter(|(key, kept)| key.0 == user && kept.recording == Some(connection)).map(|(k, _)| *k).collect()
    }

    /// A live connection of `user`'s closed: what it was recording stops.
    pub fn disconnected(&mut self, user: Id, connection: u64, now: Timestamp) -> Told {
        let recorded = self.recorded_by(user, connection);
        let mut told = Vec::new();
        for key in recorded {
            let Some(kept) = self.kept.get_mut(&key) else { continue };
            kept.recording = None;
            kept.recording_shown = None;
            kept.updated_at = now;
            if kept.is_empty() {
                told.extend(self.end(key, None));
            } else {
                let kept = &self.kept[&key];
                told.extend(self.telling(user, &kept.audience, Event::Draft(shown(key, kept))));
            }
        }
        told
    }

    /// What `user` sees: their own drafts, and in `channels` (the conversations they are in) the agents' drafts, and for
    /// an agent the drafts the people there share too, by when they began. A person never sees another person's.
    pub fn seen_by(&self, user: Id, channels: &HashSet<Id>) -> Vec<Draft> {
        let mut list: Vec<Draft> = self
            .kept
            .iter()
            .filter(|(key, _)| key.0 == user || (channels.contains(&key.1) && self.sees(user, key.0)))
            .map(|(key, kept)| shown(*key, kept))
            .collect();
        // (Several begun at once, by whose and where, the same each time.)
        list.sort_by(|a, b| a.started_at.cmp(&b.started_at).then_with(|| key_order(&(a.user_id, a.channel_id, a.thread_root), &(b.user_id, b.channel_id, b.thread_root))));
        list
    }

    /// The conversations where a draft of `uploader`'s that `reader` sees holds the file `attachment`: `reader` may open
    /// it there, if they are a member.
    pub fn showing(&self, uploader: Id, attachment: Id, reader: Id) -> Vec<Id> {
        if !self.sees(reader, uploader) {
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
        list.sort_by(|(a, _), (b, _)| key_order(a, b));
        list
    }

    /// Takes in what the database keeps: the drafts (with their files and the members of their places), and who keeps
    /// their drafts to themselves.
    pub fn restore(&mut self, drafts: Vec<Restored>, private: Vec<Id>) {
        self.private.extend(private);
        for (key, body, attachments, started_at, updated_at, members) in drafts {
            let audience: Arc<[Id]> = members.into_iter().filter(|m| *m != key.0).collect();
            // (Its revision is when it was last saved, as its pages' were made then: an older page's is stale.)
            #[allow(clippy::cast_sign_loss)]
            let revision = (updated_at.max(0) as u64).saturating_mul(1000);
            self.last_revision = self.last_revision.max(revision);
            let kept = Kept {
                body,
                attachments,
                recording: None,
                recording_shown: None,
                started_at,
                updated_at,
                audience,
                revision,
                page: None,
            };
            if !kept.is_empty() {
                self.kept.insert(key, kept);
            }
        }
    }

    /// The files' ids a draft holds now (to tell whether they changed).
    pub fn attachment_ids(&self, key: Key) -> Option<Vec<Id>> {
        self.kept.get(&key).map(|k| ids(&k.attachments))
    }

    /// A file of drafts changed (a voice message's transcript came, or its writer corrected it): every draft holding it
    /// holds it as it is now, and those who see those drafts are told.
    pub fn renewed(&mut self, attachment: &Attachment) -> Told {
        let mut told = Vec::new();
        let keys: Vec<Key> =
            self.kept.iter().filter(|(_, k)| k.attachments.iter().any(|a| a.id == attachment.id)).map(|(key, _)| *key).collect();
        for key in keys {
            let Some(kept) = self.kept.get_mut(&key) else { continue };
            for held in kept.attachments.iter_mut().filter(|a| a.id == attachment.id) {
                *held = attachment.clone();
            }
            let (audience, draft) = (kept.audience.clone(), shown(key, kept));
            // (Its writer's pages too: their message box shows the transcript.)
            told.push((Arc::from([key.0]), Event::Draft(draft.clone())));
            told.extend(self.telling(key.0, &audience, Event::Draft(draft)));
        }
        told
    }

    /// Polybius rewrote drafts' texts (see `rewritten`): each of `keys` kept here, last changed before `before`, takes
    /// `rewrite` (none: it changes nothing), with a revision of its own that no page made; its writer's pages, and those
    /// who see it, are told it as another page's change.
    fn rewrite(&mut self, keys: &[Key], before: Timestamp, rewrite: impl Fn(&str) -> Option<String>) -> Told {
        let mut told = Vec::new();
        for key in keys {
            let kept = self.kept.get(key).filter(|kept| kept.updated_at < before);
            let Some(body) = kept.and_then(|kept| rewrite(&kept.body).filter(|body| *body != kept.body)) else { continue };
            let revision = self.next_revision();
            let Some(kept) = self.kept.get_mut(key) else { continue };
            kept.body = body;
            kept.revision = revision;
            kept.page = None;
            let (audience, draft) = (kept.audience.clone(), shown(*key, kept));
            self.unwritten.insert(*key);
            told.push((Arc::from([key.0]), Event::Draft(draft.clone())));
            told.extend(self.telling(key.0, &audience, Event::Draft(draft)));
        }
        told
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

/// Polybius rewrote drafts in the database, in a transaction now ended (their links followed a renamed channel or
/// workspace, see `slugs`, `workspace_moves`): each of `keys` the server keeps, last changed before `before` (the
/// move), takes the same rewrite (`rewrite`; none: it changes nothing), and is written so in its turn. Its writer's
/// pages are told it live, as another page's change (and those who see it), so their message box shows it and none
/// puts the text of before back: a page that sends a change made on what it had before is told the draft as it is
/// (see `Drafts::stale`). A page being written in at that very moment keeps its own text, as with another device's
/// change (see the web client's `drafts::take_own`).
pub fn rewritten(state: &AppState, keys: &[Key], before: Timestamp, rewrite: impl Fn(&str) -> Option<String>) {
    if keys.is_empty() {
        return;
    }
    let told = state.live.drafts(|d| d.rewrite(keys, before, rewrite));
    tell(state, told);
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
    if !state.live.drafts(|d| d.agents_known) {
        know_agents(state).await;
    }
    let key = (me, update.channel_id, update.thread_root);
    let wanted: Vec<Id> = update.attachments.iter().copied().take(MAX_FILES).collect();
    let attachments = match state.live.drafts(|d| d.attachment_ids(key)) {
        Some(known) if known == wanted => state.live.drafts(|d| d.attachments(key)),
        _ if wanted.is_empty() => Vec::new(),
        _ => crate::files::unsent_of(&state.db, me, &wanted).await.unwrap_or_default(),
    };
    let now = crate::db::now();
    let before = state.live.drafts(|d| d.body(key)).unwrap_or_default();
    let after = update.body.clone();
    // (What it was, the change and what it is, under one hold: two changes at once never tell an older state last.)
    let (was, outcome, is) = state.live.drafts(|d| {
        let was = d.draft(key).map(|d| same_as(&d));
        let outcome = d.update(me, connection, update, attachments, &audience.members, now);
        (was, outcome, d.draft(key))
    });
    // (A page that was away sent what it held then: it is told the draft as it is, and nothing changes.)
    if let Some(draft) = outcome.stale {
        state.live.send_to(connection, Event::DraftStale { channel_id: key.1, thread_root: key.2, draft });
        return;
    }
    // The page is told the revision its change made, which its next one is made on.
    if let Some(draft) = &is
        && was.as_ref() != Some(&same_as(draft))
    {
        state.live.send_to(connection, Event::DraftTaken { channel_id: key.1, thread_root: key.2, revision: draft.revision });
    }
    tell(state, outcome.told);
    // The writer's other pages follow it: their message box there shows what this one does.
    if is.as_ref().map(same_as) != was {
        let event = match is {
            Some(draft) => Event::Draft(draft),
            None => ended(key, None),
        };
        state.live.send_except(vec![me], connection, event);
    }
    // (An agent is told that someone writes to it: in their direct conversation, or a channel's draft that comes to
    // mention it, see `writing`.)
    if outcome.began {
        crate::writing::began(state, me, key.1, key.2);
    }
    if after != before && after.contains('@') && !state.live.drafts(|d| d.is_agent(me)) {
        let agents: Vec<(Id, String)> = crate::agents::all(state).await.into_iter().map(|a| (a.id, a.username)).collect();
        let mentioned = crate::writing::newly_mentioned(&agents, &before, &after);
        let in_channel = matches!(crate::chat::channel_by_id(&state.db, key.1).await, Ok(Some(c)) if c.kind == polybius_protocol::ChannelKind::Channel);
        if in_channel {
            crate::writing::mentioned(state, me, key.1, key.2, mentioned);
        }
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
        // (Its writer's other pages empty their box there: it is a message now.)
        state.live.send(Some(vec![user]), ended((user, channel_id, thread_root), Some(message)));
        typing(state, user, channel_id, thread_root, false, Audience::default()).await;
    }
}

/// A live connection of `user`'s closed: what it was recording stops.
pub fn disconnected(state: &AppState, user: Id, connection: u64) {
    let now = crate::db::now();
    let stopped = state.live.drafts(|d| d.recorded_by(user, connection));
    let told = state.live.drafts(|d| d.disconnected(user, connection, now));
    tell(state, told);
    // (Its writer's other pages no longer show it recording.)
    for key in stopped {
        let event = match state.live.drafts(|d| d.draft(key)) {
            Some(draft) => Event::Draft(draft),
            None => ended(key, None),
        };
        state.live.send(Some(vec![user]), event);
    }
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
        let thread = key_of(thread);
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
                    let key = (row.id(0)?, row.id(1)?, row.id_if_any(2)?);
                    Ok((key, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?))
                })();
                if let Ok(read) = read {
                    rows_read.push(read);
                }
            }
        }
        if let Ok(mut rows) = conn.query("SELECT id FROM users WHERE live_drafts = 0", ()).await {
            while let Ok(Some(row)) = rows.next().await {
                if let Ok(id) = row.id(0) {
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

/// Reads the workspace's agents from the database, for the drafts to know whose show to everyone, and who reads the
/// people's (at start, as an agent joins, and once before the first draft if neither came first).
pub async fn know_agents(state: &AppState) {
    let mut agents = Vec::new();
    {
        let conn = state.db.conn().await;
        if let Ok(mut rows) = conn.query("SELECT id FROM users WHERE is_agent = 1", ()).await {
            while let Ok(Some(row)) = rows.next().await {
                if let Ok(id) = row.id(0) {
                    agents.push(id);
                }
            }
        }
    }
    state.live.drafts(|d| d.know_agents(agents));
}

/// Starts keeping the drafts: the agents and those stored are read first, then every second those changed are written.
pub async fn start(state: &AppState) {
    know_agents(state).await;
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
    use crate::ids::{c, f, m, u};

    const ADA: Id = Id::constant("1whtsi9ed62m"); // u(1)
    const BO: Id = Id::constant("8bha1d9o3190"); // u(2)
    const CY: Id = Id::constant("i0yofyljcuf5"); // u(3)
    /// An agent.
    const AI: Id = Id::constant("5ombsnk6zjkk"); // u(4)

    /// The place the tests' drafts are written in, unless one says another.
    fn here() -> Id {
        c(7)
    }

    fn members() -> Vec<Id> {
        vec![ADA, BO, CY, AI]
    }

    /// The drafts, knowing the agent.
    fn drafts() -> Drafts {
        let mut drafts = Drafts::default();
        drafts.know_agents([AI]);
        drafts
    }

    fn update(body: &str) -> DraftUpdate {
        DraftUpdate { body: body.to_owned(), ..DraftUpdate::empty_in((here(), None)) }
    }

    fn file(id: Id) -> Attachment {
        Attachment {
            id,
            name: format!("{id}.png"),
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
    fn a_file_renewed_is_renewed_in_every_draft_holding_it() {
        let mut drafts = drafts();
        let mut voice = file(f(5));
        voice.kind = AttachmentKind::Voice;
        let mut body = update("Hi \u{FFFC}");
        body.attachments = vec![f(5)];
        drafts.update(ADA, 1, body, vec![voice.clone()], &members(), 1_000);
        // Its transcript came: the draft holds it, and the agents there are told.
        voice.transcript = Some("Hello there".into());
        let told = drafts.renewed(&voice);
        assert_eq!(audience(&told), vec![vec![ADA], vec![AI]], "its writer's pages, and the agents");
        let draft = drafts.draft((ADA, here(), None)).unwrap();
        assert_eq!(draft.attachments[0].transcript.as_deref(), Some("Hello there"));
        // A file no draft holds changes nothing.
        assert!(drafts.renewed(&file(f(9))).is_empty());
    }

    #[test]
    fn a_page_that_was_away_cannot_overwrite_what_another_wrote_since() {
        let mut drafts = drafts();
        let key = (ADA, here(), None);
        let from = |page: &str, base: Option<u64>, body: &str| DraftUpdate {
            base,
            page: Some(page.to_owned()),
            ..update(body)
        };
        // The phone begins it; the computer hears it, then writes on, change after change.
        assert!(drafts.update(ADA, 1, from("phone", None, "Old"), Vec::new(), &members(), 1_000).stale.is_none());
        let heard = drafts.draft(key).unwrap().revision;
        assert!(drafts.update(ADA, 2, from("desk", Some(heard), "New"), Vec::new(), &members(), 2_000).stale.is_none());
        assert!(drafts.update(ADA, 2, from("desk", Some(heard), "Newer"), Vec::new(), &members(), 3_000).stale.is_none());
        let now = drafts.draft(key).unwrap();
        assert!(now.revision > heard, "each change a new revision");
        // The phone, back from sleep, sends what it held: refused, and told the draft as it is.
        let outcome = drafts.update(ADA, 3, from("phone", Some(heard), "Old"), Vec::new(), &members(), 4_000);
        assert_eq!(outcome.stale.flatten().map(|d| d.body), Some("Newer".to_owned()));
        assert_eq!(drafts.draft(key).unwrap().body, "Newer");
        // Once it heard it, its own change goes.
        let outcome = drafts.update(ADA, 3, from("phone", Some(now.revision), "Newer, from the phone"), Vec::new(), &members(), 5_000);
        assert!(outcome.stale.is_none());
        assert_eq!(drafts.draft(key).unwrap().body, "Newer, from the phone");
        // Sent from the computer: a page that missed it cannot bring the draft back; one begun anew (no base) can.
        let before_end = drafts.draft(key).unwrap().revision;
        drafts.end(key, Some(m(9)));
        let outcome = drafts.update(ADA, 2, from("desk", Some(before_end), "Newer, from the phone"), Vec::new(), &members(), 6_000);
        assert_eq!(outcome.stale, Some(None));
        assert!(drafts.draft(key).is_none());
        assert!(drafts.update(ADA, 2, from("desk", None, "Another"), Vec::new(), &members(), 7_000).stale.is_none());
        assert_eq!(drafts.draft(key).unwrap().body, "Another");
        // The phone, which knew of no draft there (it had sent its own), wakes and says its box is empty: refused, for
        // the computer has begun one since.
        let outcome = drafts.update(ADA, 3, from("phone", None, ""), Vec::new(), &members(), 7_500);
        assert_eq!(outcome.stale.flatten().map(|d| d.body), Some("Another".to_owned()));
        assert_eq!(drafts.draft(key).unwrap().body, "Another");
        // A page that names no page (an agent, an older client) is never refused.
        assert!(drafts.update(ADA, 4, update("Plain"), Vec::new(), &members(), 8_000).stale.is_none());
        // Read back after a restart (last saved at 1 ms, so its revisions then were from 1 000 on), a draft takes the
        // change of a page that knew it: what was typed meanwhile goes. A page that held an older one is refused.
        let mut restarted = self::drafts();
        restarted.restore(vec![(key, "Kept".into(), Vec::new(), 1, 1, members())], Vec::new());
        let outcome = restarted.update(ADA, 6, from("tab", Some(999), "Ke"), Vec::new(), &members(), 9_000);
        assert_eq!(outcome.stale.flatten().map(|d| d.body), Some("Kept".to_owned()));
        let outcome = restarted.update(ADA, 5, from("phone", Some(1_000), "Kept, and typed while it was away"), Vec::new(), &members(), 9_000);
        assert!(outcome.stale.is_none());
        assert_eq!(restarted.draft(key).unwrap().body, "Kept, and typed while it was away");
    }

    #[test]
    fn a_page_that_emptied_its_draft_goes_on_from_its_old_revision() {
        // (Its own end is not echoed back to it: a late word of the revision it had may still come.)
        let mut drafts = drafts();
        let key = (ADA, here(), None);
        let from = |page: &str, base: Option<u64>, body: &str| DraftUpdate {
            base,
            page: Some(page.to_owned()),
            ..update(body)
        };
        drafts.update(ADA, 1, from("phone", None, "hello"), Vec::new(), &members(), 1_000);
        let had = drafts.draft(key).unwrap().revision;
        drafts.update(ADA, 1, from("phone", None, ""), Vec::new(), &members(), 2_000);
        assert!(drafts.draft(key).is_none());
        let outcome = drafts.update(ADA, 1, from("phone", Some(had), "b"), Vec::new(), &members(), 3_000);
        assert!(outcome.stale.is_none());
        assert_eq!(drafts.draft(key).unwrap().body, "b");
        // Another page that held it then is refused.
        drafts.update(ADA, 1, from("phone", Some(drafts.draft(key).unwrap().revision), ""), Vec::new(), &members(), 4_000);
        let outcome = drafts.update(ADA, 2, from("desk", Some(had), "hello!"), Vec::new(), &members(), 5_000);
        assert_eq!(outcome.stale, Some(None));
    }

    #[test]
    fn a_persons_draft_goes_to_the_agents_alone() {
        let mut drafts = drafts();
        let outcome = drafts.update(ADA, 1, update("Hel"), Vec::new(), &members(), 1_000);
        assert_eq!((outcome.typing, outcome.began), (Some(true), true));
        assert_eq!(audience(&outcome.told), vec![vec![AI]], "no other person, and not its writer");
        let Event::Draft(draft) = &outcome.told[0].1 else { panic!("{:?}", outcome.told) };
        assert_eq!((draft.body.as_str(), draft.started_at, draft.recording), ("Hel", 1_000, false));

        // A change: told again, to the agent alone, it began when it began.
        let outcome = drafts.update(ADA, 1, update("Hello"), Vec::new(), &members(), 1_250);
        assert_eq!(audience(&outcome.told), vec![vec![AI]]);
        let Event::Draft(draft) = &outcome.told[0].1 else { panic!() };
        assert_eq!((draft.body.as_str(), draft.started_at, draft.updated_at), ("Hello", 1_000, 1_250));
        assert!(!outcome.began);

        // The same again: nothing to tell, and no typing.
        assert_eq!(drafts.update(ADA, 1, update("Hello"), Vec::new(), &members(), 1_500), Outcome::default());

        // However long it lay untouched, a box that is not empty begins nothing when written in again.
        assert!(!drafts.update(ADA, 1, update("Hello?"), Vec::new(), &members(), 1_500 + 3_600_000).began);

        // The other people never see it, the agent does, and its writer finds it.
        assert!(drafts.seen_by(BO, &HashSet::from([here()])).is_empty());
        assert!(drafts.seen_by(CY, &HashSet::from([here()])).is_empty());
        assert_eq!(drafts.seen_by(AI, &HashSet::from([here()])).len(), 1);
        assert_eq!(drafts.seen_by(ADA, &HashSet::new()).len(), 1);

        // Emptied, it is gone for the agent, and typing stops.
        let outcome = drafts.update(ADA, 1, update("  "), Vec::new(), &members(), 2_000);
        assert_eq!(outcome.typing, Some(false));
        assert_eq!(
            outcome.told,
            vec![(Arc::from(vec![AI]), Event::DraftEnded { user_id: ADA, channel_id: here(), thread_root: None, posted: None })]
        );
        assert!(drafts.seen_by(AI, &HashSet::from([here()])).is_empty());

        // Emptied, the next start begins it again: a word, a file, a recording alike.
        assert!(drafts.update(ADA, 1, update("Again"), Vec::new(), &members(), 3_000).began);
        drafts.update(ADA, 1, update(""), Vec::new(), &members(), 3_100);
        assert!(drafts.update(ADA, 1, update("\u{FFFC}"), vec![file(f(7))], &members(), 3_200).began);
        drafts.update(ADA, 1, update(""), Vec::new(), &members(), 3_300);
        assert!(drafts.update(ADA, 1, DraftUpdate { recording: true, ..update("") }, Vec::new(), &members(), 3_400).began);
    }

    #[test]
    fn an_agents_draft_goes_to_everyone() {
        let mut drafts = drafts();
        let outcome = drafts.update(AI, u64::MAX, update("Looking into it"), vec![file(f(5))], &members(), 0);
        assert_eq!(audience(&outcome.told), vec![vec![ADA, BO, CY]]);
        assert_eq!(outcome.typing, Some(true));
        for person in [ADA, BO, CY] {
            assert_eq!(drafts.seen_by(person, &HashSet::from([here()])).len(), 1, "{person}");
        }
        // Its files open for the people there, as they will once it is sent.
        assert_eq!(drafts.showing(AI, f(5), BO), vec![here()]);
        // Sent, it ends for everyone.
        assert_eq!(audience(&drafts.end((AI, here(), None), Some(m(9)))), vec![vec![ADA, BO, CY]]);
    }

    #[test]
    fn without_an_agent_a_persons_draft_goes_to_no_one() {
        let mut drafts = drafts();
        // Two people alone in a place: nothing is told, but typing is.
        let outcome = drafts.update(ADA, 1, update("Just us"), Vec::new(), &[ADA, BO], 0);
        assert!(outcome.told.is_empty(), "{:?}", outcome.told);
        assert_eq!(outcome.typing, Some(true));
        assert!(drafts.seen_by(BO, &HashSet::from([here()])).is_empty());
        assert!(drafts.end((ADA, here(), None), None).is_empty());
        // Drafts that do not know the agents yet show a person's to no one either.
        let mut unknown = Drafts::default();
        assert!(unknown.update(ADA, 1, update("Hi"), Vec::new(), &members(), 0).told.is_empty());
        assert!(unknown.seen_by(BO, &HashSet::from([here()])).is_empty());
    }

    #[test]
    fn only_members_write_and_see_drafts() {
        let mut drafts = drafts();
        // Someone not in the place writes nothing there.
        assert_eq!(drafts.update(u(9), 1, update("Hi"), Vec::new(), &members(), 0), Outcome::default());
        assert!(drafts.seen_by(u(9), &HashSet::from([here()])).is_empty());
        drafts.update(ADA, 1, update("Hi"), Vec::new(), &members(), 0);
        // The agent sees it where it is a member; not from elsewhere.
        assert_eq!(drafts.seen_by(AI, &HashSet::from([here()])).len(), 1);
        assert!(drafts.seen_by(AI, &HashSet::from([c(8)])).is_empty());
        // Its writer finds it, wherever they look from.
        assert_eq!(drafts.seen_by(ADA, &HashSet::new()).len(), 1);
        // An agent that left the place hears it is gone at its next change.
        let outcome = drafts.update(ADA, 1, update("Hi Bo"), Vec::new(), &[ADA, BO], 10);
        assert_eq!(audience(&outcome.told), vec![vec![AI]]);
        assert!(matches!(outcome.told[0].1, Event::DraftEnded { .. }));
        // An agent's draft: someone who left hears it is gone, those still there see it.
        drafts.update(AI, u64::MAX, update("For all"), Vec::new(), &members(), 20);
        let outcome = drafts.update(AI, u64::MAX, update("For all of you"), Vec::new(), &[ADA, BO, AI], 30);
        assert_eq!(audience(&outcome.told), vec![vec![CY], vec![ADA, BO]]);
    }

    #[test]
    fn drafts_show_in_the_order_they_began() {
        let mut drafts = drafts();
        drafts.update(BO, 2, update("Second"), Vec::new(), &members(), 2_000);
        drafts.update(ADA, 1, update("First"), Vec::new(), &members(), 1_000);
        drafts.update(CY, 3, update("Third"), Vec::new(), &members(), 3_000);
        // A later change keeps each where it began.
        drafts.update(ADA, 1, update("First, changed"), Vec::new(), &members(), 4_000);
        let order: Vec<Id> = drafts.seen_by(AI, &HashSet::from([here()])).iter().map(|d| d.user_id).collect();
        assert_eq!(order, vec![ADA, BO, CY]);
    }

    #[test]
    fn private_drafts_stay_with_their_writer() {
        let mut drafts = drafts();
        drafts.update(ADA, 1, update("Visible"), vec![file(f(5))], &members(), 0);
        assert_eq!(drafts.showing(ADA, f(5), AI), vec![here()]);
        // Another person never opens a file of someone else's draft.
        assert!(drafts.showing(ADA, f(5), BO).is_empty());
        // Turning sharing off: the agent hears the draft go; it is kept for its writer.
        let told = drafts.share(ADA, false);
        assert_eq!(audience(&told), vec![vec![AI]]);
        assert!(matches!(told[0].1, Event::DraftEnded { posted: None, .. }));
        assert!(drafts.seen_by(AI, &HashSet::from([here()])).is_empty());
        assert_eq!(drafts.seen_by(ADA, &HashSet::new()).len(), 1);
        assert!(drafts.showing(ADA, f(5), AI).is_empty(), "its files are its writer's alone again");
        // Changes are not told, but typing still is.
        let outcome = drafts.update(ADA, 1, update("Hidden"), Vec::new(), &members(), 10);
        assert!(outcome.told.is_empty());
        assert_eq!(outcome.typing, Some(true));
        assert!(drafts.share(ADA, false).is_empty());
        // Back on: the agent sees it again, as it is now.
        let told = drafts.share(ADA, true);
        assert_eq!(audience(&told), vec![vec![AI]]);
        let Event::Draft(draft) = &told[0].1 else { panic!() };
        assert_eq!(draft.body, "Hidden");
    }

    #[test]
    fn files_and_typing() {
        let mut drafts = drafts();
        // Only a file: a draft, but not typing.
        let outcome = drafts.update(ADA, 1, update("\u{FFFC}"), vec![file(f(5))], &members(), 0);
        assert_eq!(outcome.typing, Some(false));
        let Event::Draft(draft) = &outcome.told[0].1 else { panic!() };
        assert_eq!(draft.attachments, vec![file(f(5))]);
        assert_eq!(drafts.attachment_ids((ADA, here(), None)), Some(vec![f(5)]));
        // Words around the file: typing.
        assert_eq!(drafts.update(ADA, 1, update("Look \u{FFFC}"), vec![file(f(5))], &members(), 10).typing, Some(true));
        // Another file, the words the same: told, not typing.
        let outcome = drafts.update(ADA, 1, update("Look \u{FFFC}\u{FFFC}"), vec![file(f(5)), file(f(6))], &members(), 20);
        assert_eq!(outcome.typing, None);
        assert_eq!(outcome.told.len(), 1);
        // Other parties' files never show through someone else's draft.
        assert!(drafts.showing(BO, f(5), AI).is_empty());
    }

    #[test]
    fn recording_shows_until_it_stops_or_its_connection_closes() {
        let mut drafts = drafts();
        let recording = DraftUpdate { recording: true, ..update("") };
        let outcome = drafts.update(ADA, 1, recording.clone(), Vec::new(), &members(), 0);
        let Event::Draft(draft) = &outcome.told[0].1 else { panic!() };
        assert!(draft.recording);
        // Another device of hers, not recording, does not stop it.
        assert!(drafts.update(ADA, 2, update(""), Vec::new(), &members(), 5).told.is_empty());
        assert_eq!(drafts.seen_by(AI, &HashSet::from([here()])).len(), 1);
        // The recording connection closing: it is gone (nothing else was written).
        assert!(drafts.disconnected(ADA, 2, 6).is_empty());
        let told = drafts.disconnected(ADA, 1, 7);
        assert!(matches!(told[0].1, Event::DraftEnded { .. }));
        // With words written, the draft stays, no longer recording.
        drafts.update(ADA, 1, DraftUpdate { recording: true, ..update("Listen") }, Vec::new(), &members(), 10);
        let told = drafts.disconnected(ADA, 1, 11);
        assert_eq!(audience(&told), vec![vec![AI]]);
        let Event::Draft(draft) = &told[0].1 else { panic!() };
        assert!(!draft.recording);
        // Recording is not kept in the database.
        assert!(drafts.unwritten().iter().all(|(_, stored)| stored.as_ref().is_none_or(|s| s.0 == "Listen")));
    }

    #[test]
    fn a_recording_shows_its_time_and_live_key_as_its_device_says_them() {
        let mut drafts = drafts();
        let shown = |from, held_ms| RecordingShown { from, held_ms, live: "k1".into(), page: None };
        let recording = |held| DraftUpdate { recording: true, recording_shown: Some(shown(100, held)), ..update("") };
        drafts.update(ADA, 1, recording(None), Vec::new(), &members(), 0);
        assert_eq!(drafts.draft((ADA, here(), None)).unwrap().recording_shown, Some(shown(100, None)));
        // Paused: kept, though nobody else is told (only her other pages show it).
        assert!(drafts.update(ADA, 1, recording(Some(4_000)), Vec::new(), &members(), 5).told.is_empty());
        assert_eq!(drafts.draft((ADA, here(), None)).unwrap().recording_shown, Some(shown(100, Some(4_000))));
        // Another device's change leaves it as the recording one said it.
        drafts.update(ADA, 2, update("Hi"), Vec::new(), &members(), 6);
        assert_eq!(drafts.draft((ADA, here(), None)).unwrap().recording_shown, Some(shown(100, Some(4_000))));
        // Its connection closing ends it.
        assert_eq!(drafts.recorded_by(ADA, 1), vec![(ADA, here(), None)]);
        drafts.disconnected(ADA, 1, 7);
        assert_eq!(drafts.draft((ADA, here(), None)).unwrap().recording_shown, None);
    }

    #[test]
    fn sending_ends_the_draft_as_the_message() {
        let mut drafts = drafts();
        drafts.update(ADA, 1, DraftUpdate { thread_root: Some(m(40)), ..update("In the thread") }, Vec::new(), &members(), 0);
        drafts.update(ADA, 1, update("In the conversation"), Vec::new(), &members(), 0);
        let told = drafts.end((ADA, here(), Some(m(40))), Some(m(41)));
        assert_eq!(
            told,
            vec![(
                Arc::from(vec![AI]),
                Event::DraftEnded { user_id: ADA, channel_id: here(), thread_root: Some(m(40)), posted: Some(m(41)) }
            )]
        );
        assert!(drafts.end((ADA, here(), Some(m(40))), Some(m(41))).is_empty());
        // The conversation's own draft stays.
        let left = drafts.seen_by(AI, &HashSet::from([here()]));
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].thread_root, None);
    }

    #[test]
    fn leaving_a_place_ends_ones_drafts_there() {
        let mut drafts = drafts();
        drafts.update(ADA, 1, DraftUpdate { thread_root: Some(m(40)), ..update("Thread") }, Vec::new(), &members(), 0);
        drafts.update(ADA, 1, update("Conversation"), Vec::new(), &members(), 0);
        drafts.update(ADA, 1, DraftUpdate { channel_id: c(8), ..update("Elsewhere") }, Vec::new(), &members(), 0);
        let told = drafts.left(ADA, here());
        assert_eq!(told.len(), 2);
        assert!(told.iter().all(|(_, e)| {
            matches!(e, Event::DraftEnded { channel_id, posted: None, .. } if *channel_id == here())
        }));
        assert_eq!(drafts.seen_by(ADA, &HashSet::new()).len(), 1);
    }

    #[test]
    fn what_is_written_and_restored() {
        let mut drafts = drafts();
        drafts.update(ADA, 1, update("Kept"), vec![file(f(5))], &members(), 100);
        drafts.update(BO, 2, update("Gone soon"), Vec::new(), &members(), 200);
        let first = drafts.unwritten();
        assert_eq!(first.len(), 2);
        assert_eq!(first[0], ((ADA, here(), None), Some(("Kept".to_owned(), vec![f(5)], 100, 100))));
        assert!(drafts.unwritten().is_empty(), "written once");
        drafts.update(BO, 2, update(""), Vec::new(), &members(), 300);
        assert_eq!(drafts.unwritten(), vec![((BO, here(), None), None)]);

        let mut restored = self::drafts();
        restored.restore(
            vec![
                ((ADA, here(), None), "Kept".into(), vec![file(f(5))], 100, 100, members()),
                ((AI, here(), None), "Answer".into(), Vec::new(), 100, 100, members()),
            ],
            vec![CY],
        );
        // The agent sees Ada's back, with its file (and its own).
        let seen = restored.seen_by(AI, &HashSet::from([here()]));
        assert_eq!(seen.iter().map(|d| d.user_id).collect::<Vec<_>>(), vec![ADA, AI]);
        assert_eq!(seen[0].attachments, vec![file(f(5))]);
        // A person sees the agent's draft back, never the other person's.
        let seen = restored.seen_by(BO, &HashSet::from([here()]));
        assert_eq!(seen.iter().map(|d| d.user_id).collect::<Vec<_>>(), vec![AI]);
        // Who keeps their drafts private stays so.
        restored.update(CY, 3, update("Mine"), Vec::new(), &members(), 0);
        assert_eq!(restored.seen_by(AI, &HashSet::from([here()])).len(), 2);
        // Its audience is known: ending it tells the agent.
        assert_eq!(audience(&restored.end((ADA, here(), None), None)), vec![vec![AI]]);
    }

    #[test]
    fn a_restart_keeps_words_and_files_not_recording() {
        let mut drafts = drafts();
        // Ada records a voice message under her words and a file; Bo only records.
        drafts.update(ADA, 1, DraftUpdate { recording: true, ..update("Listen \u{FFFC}") }, vec![file(f(5))], &members(), 100);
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
        let mut again = self::drafts();
        again.restore(stored, Vec::new());
        // The recording belonged to a connection gone with the server: no one records, and a draft that was only a
        // recording is gone.
        let seen = again.seen_by(AI, &HashSet::from([here()]));
        assert_eq!(seen.len(), 1);
        assert_eq!((seen[0].user_id, seen[0].recording, seen[0].attachments.clone()), (ADA, false, vec![file(f(5))]));
        // A new connection given the old one's number stops nothing.
        assert!(again.disconnected(ADA, 1, 150).is_empty());
        // Her client comes back with what she wrote meanwhile: it wins over what was stored, its file kept.
        let outcome = again.update(ADA, 1, update("Listen to this \u{FFFC}"), vec![file(f(5))], &members(), 200);
        assert_eq!(outcome.typing, Some(true));
        let draft = again.draft((ADA, here(), None)).unwrap();
        assert_eq!((draft.body.as_str(), draft.started_at, draft.attachments), ("Listen to this \u{FFFC}", 100, vec![file(f(5))]));
    }

    /// A workspace of its own: Ada, Bo and the agent (4) in #general (1), Cy alone in #design (2).
    async fn workspace(name: &str) -> (AppState, std::path::PathBuf) {
        let data = std::env::temp_dir().join(format!("polybius-drafts-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let state = crate::open_workspace(crate::layout::Layout::within(&data)).await.unwrap();
        state
            .db
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO users (id, username, display_name, role, is_agent, created_at)
                 VALUES ('{u1}', 'ada', 'Ada', 'head', 0, 1), ('{u2}', 'bo', 'Bo', 'member', 0, 2),
                        ('{u3}', 'cy', 'Cy', 'member', 0, 3),
                        ('{u4}', 'claude', 'Claude', 'agent', 1, 4);
                 INSERT INTO grants (user_id, power, granted_at) SELECT id, 'admin', 0 FROM users WHERE role = 'head';
                 INSERT INTO channels (id, kind, name, created_by, created_at)
                 VALUES ('{general}', 'channel', 'general', '{u1}', 0), ('{design}', 'channel', 'design', '{u3}', 0);
                 INSERT INTO members (channel_id, user_id, joined_at)
                 VALUES ('{general}', '{u1}', 0), ('{general}', '{u2}', 0), ('{general}', '{u4}', 0), ('{design}', '{u3}', 0);
                 INSERT INTO attachments (id, uploader_id, name, mime, size, kind, created_at)
                 VALUES ('{}', '{u1}', 'plan.png', 'image/png', 3, 'image', 0),
                        ('{}', '{u2}', 'bo.png', 'image/png', 3, 'image', 0);",
                f(1),
                f(2),
                general = c(1),
                design = c(2),
                u1 = u(1),
                u2 = u(2),
                u3 = u(3),
                u4 = u(4),
            ))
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
        let general = members_of(&state, c(1)).await;
        // Ada writes in #general with her file, and Bo's file she lists is not taken.
        let draft = DraftUpdate {
            body: "Plan \u{FFFC}".into(),
            attachments: vec![f(1), f(2)],
            ..DraftUpdate::empty_in((c(1), None))
        };
        take(&state, 1, u(1), draft, general.clone()).await;
        let events = heard.drain();
        // (Her own other pages get it too, for their box to follow.)
        let own = |who: &Option<Vec<Id>>| who.as_deref() == Some(&[u(1)][..]);
        assert!(events.iter().any(|(who, e)| own(who) && matches!(e, Event::Draft(_))), "to her other pages");
        let relayed: Vec<_> = events.iter().filter(|(who, e)| !own(who) && matches!(e, Event::Draft(_))).collect();
        assert_eq!(relayed.len(), 1);
        assert_eq!(relayed[0].0.as_deref(), Some(&[u(4)][..]), "to the agent alone, never to Bo");
        let Event::Draft(shown) = &relayed[0].1 else { panic!() };
        assert_eq!(shown.attachments.iter().map(|a| a.id).collect::<Vec<_>>(), vec![f(1)]);
        // Typing comes from the draft, for the place's members, Bo included.
        assert!(events.iter().any(|(who, e)| matches!(e, Event::Activity { active: true, .. })
            && who.as_ref().is_some_and(|who| who.contains(&u(1)) && who.contains(&u(2)))));
        // Her file opens for the agent, as it will once sent; not for Bo, nor for Cy, who is not in #general.
        assert!(crate::files::in_draft_for(&state, u(1), f(1), u(4)).await.unwrap());
        assert!(!crate::files::in_draft_for(&state, u(1), f(1), u(2)).await.unwrap());
        assert!(!crate::files::in_draft_for(&state, u(1), f(1), u(3)).await.unwrap());

        // Cy, not in #general, writes nothing there.
        take(&state, 2, u(3), DraftUpdate { body: "Hi".into(), ..DraftUpdate::empty_in((c(1), None)) }, general.clone()).await;
        assert!(heard.drain().is_empty());

        // Kept in the database, and read back as it was.
        flush(&state).await;
        let (stored, private) = read(&state.db).await;
        assert_eq!(stored.len(), 1);
        assert_eq!((stored[0].0, stored[0].1.as_str(), stored[0].2.len()), ((u(1), c(1), None), "Plan \u{FFFC}", 1));
        assert!(private.is_empty());

        // Sending ends it as the message.
        let ada = crate::auth::user_by_id(&state.db, u(1)).await.unwrap().unwrap();
        let form = polybius_protocol::NewMessage { body: "Plan".into(), thread_root: None, attachments: vec![f(1)], anchor: None };
        let (message, _) = crate::chat::post_as(&state, c(1), &ada, form).await.unwrap();
        let events = heard.drain();
        assert!(events.iter().any(|(who, e)| who.as_deref() == Some(&[u(4)][..])
            && *e == Event::DraftEnded { user_id: u(1), channel_id: c(1), thread_root: None, posted: Some(message.id) }));
        assert!(state.live.drafts(|d| d.seen_by(u(1), &HashSet::new())).is_empty());
        flush(&state).await;
        assert!(read(&state.db).await.0.is_empty());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_persons_typing_lapses_though_the_draft_stays() {
        let (state, data) = workspace("lapse").await;
        let general = members_of(&state, c(1)).await;
        let typing = || state.live.track(|t| t.status(u(1), u(2), crate::db::now()).activity) == Some(Activity::Typing);
        let draft = |body: &str| DraftUpdate { body: body.into(), ..DraftUpdate::empty_in((c(1), None)) };
        take(&state, 1, u(1), draft("Almost done"), general.clone()).await;
        assert!(typing());
        // A few seconds after her last change she no longer writes, though her draft is still there.
        state.live.track(|t| t.sweep(crate::db::now() + TYPING_LASTS));
        assert!(!typing());
        assert_eq!(state.live.drafts(|d| d.seen_by(u(1), &HashSet::new())).len(), 1);
        // The same draft told again (her page connecting again) is no change: no writing.
        take(&state, 2, u(1), draft("Almost done"), general.clone()).await;
        assert!(!typing());
        // A change is.
        take(&state, 2, u(1), draft("Almost done."), general).await;
        assert!(typing());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_persons_draft_never_reaches_another_person() {
        let (state, data) = workspace("people").await;
        let users = crate::auth::all_users(&state.db).await.unwrap();
        let (bo, agent) = (users[1].clone(), users[3].clone());
        let mut heard = state.live.listen();
        let general = members_of(&state, c(1)).await;
        let secret = "Between you and the agent";
        take(&state, 1, u(1), DraftUpdate { body: secret.into(), ..DraftUpdate::empty_in((c(1), None)) }, general).await;
        // Not in any live event another person gets: only the agent's and its writer's own other pages, and only that
        // someone is writing.
        let events = heard.drain();
        for (who, event) in &events {
            let said = format!("{event:?}");
            if said.contains(secret) {
                assert!([Some(&[u(4)][..]), Some(&[u(1)][..])].contains(&who.as_deref()), "{who:?} {event:?}");
            }
        }
        assert!(
            events
                .iter()
                .any(|(who, e)| who.as_deref() == Some(&[u(1)][..]) && matches!(e, Event::Draft(d) if d.body == secret)),
            "its writer's other pages follow it"
        );
        assert!(events.iter().any(|(_, e)| matches!(e, Event::Activity { active: true, .. })));
        // Nor through the API: Bo's workspace holds no draft of Ada's.
        let axum::Json(shown) =
            crate::chat::workspace(axum::extract::State(state.clone()), crate::auth::CurrentUser(bo.clone())).await.unwrap();
        assert!(shown.drafts.is_empty(), "{:?}", shown.drafts);
        // Nor does the agent read it: it has no tool for others' drafts (it is told only that someone writes to it).
        let caller = crate::agent_tools::Caller {
            asker: users[0].clone(),
            agent: agent.clone(),
            folders: Default::default(),
            place: None,
            request: None,
        };
        let calls = crate::agent_tools::Calls::default();
        let asked = serde_json::json!({ "from": "#general" });
        let read = crate::agent_tools::call(&state, &caller, &calls, "drafts", &asked).await;
        assert!(read.unwrap_err().contains("no tool called drafts"));
        // An agent's draft reaches the people there: live, and in their workspace.
        let answer = "Here is the plan";
        let general = members_of(&state, c(1)).await;
        let told = state.live.drafts(|d| {
            d.update(
                agent.id,
                u64::MAX,
                DraftUpdate { body: answer.into(), ..DraftUpdate::empty_in((c(1), None)) },
                Vec::new(),
                &general,
                0,
            )
        });
        assert_eq!(told.told.len(), 1);
        assert_eq!(told.told[0].0.to_vec(), vec![u(1), u(2)]);
        let axum::Json(shown) =
            crate::chat::workspace(axum::extract::State(state.clone()), crate::auth::CurrentUser(bo)).await.unwrap();
        assert_eq!(shown.drafts.iter().map(|d| (d.user_id, d.body.as_str())).collect::<Vec<_>>(), vec![(agent.id, answer)]);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn sharing_is_stored_and_survives_a_restart() {
        let (state, data) = workspace("share").await;
        assert!(shares(&state.db, u(2)).await);
        take(
            &state,
            1,
            u(2),
            DraftUpdate { body: "Hello".into(), ..DraftUpdate::empty_in((c(1), None)) },
            members_of(&state, c(1)).await,
        )
        .await;
        let mut heard = state.live.listen();
        share(&state, u(2), false).await.unwrap();
        assert!(!shares(&state.db, u(2)).await);
        let to_the_agent =
            |(who, e): &(Option<Vec<Id>>, Event)| who.as_deref() == Some(&[u(4)][..]) && matches!(e, Event::DraftEnded { .. });
        assert!(heard.drain().iter().any(to_the_agent));
        flush(&state).await;
        // A restart: the draft comes back, and stays Bo's alone.
        let mut again = Drafts::default();
        again.know_agents([u(4)]);
        let (stored, private) = read(&state.db).await;
        again.restore(stored, private);
        assert_eq!(again.seen_by(u(2), &HashSet::new()).len(), 1);
        assert!(again.seen_by(u(4), &HashSet::from([c(1)])).is_empty());
        assert!(again.seen_by(u(1), &HashSet::from([c(1)])).is_empty());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
