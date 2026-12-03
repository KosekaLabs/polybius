//! Live events: every change is broadcast inside the server, and each signed-in client's WebSocket (`GET /api/live`)
//! forwards the events meant for its person. A client that falls too far behind is disconnected; it reconnects and
//! reloads what it shows. A connection whose session ended (signed out, expired) closes within a minute. A client says
//! as it connects which device it is on (`?device=phone&id=…&name=iPhone&theme=clay&mode=system&dark=true`: its kind,
//! the id its browser keeps, a name guessed for it and how it shows Polybius, for the devices each person has,
//! `devices.rs`; a laptop if it says nothing), and again when how it shows Polybius changes (an `AppearanceSignal`); it says
//! whether its page is in front of its person (`visible` or `hidden`), so notifications go only to those who would not
//! see the message otherwise, and when its person uses it (`active`) or starts or stops doing something in a
//! conversation (an `ActivitySignal`), for who is here and what they are doing (`presence.rs`). It also sends what its
//! person writes as it changes (a `DraftSignal`), for the drafts others see live (`drafts.rs`), and which conversation
//! its page shows (a `ViewingSignal`), for the time connected each conversation counts (`screentime.rs`). A party's
//! status goes to each person in their own terms (to whom the party writes, as they may know it), and only when it
//! changed for them.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use axum::{
    extract::{
        Query, State, WebSocketUpgrade,
        ws::{Message as WsMessage, WebSocket},
    },
    response::Response,
};
use futures_util::{SinkExt, StreamExt};
use polybius_protocol::{Id, 
    ActivitySignal, AppearanceSignal, CallSignal, Device, DraftSignal, Event, PartyStatus, PlaceActivity, ViewingSignal,
};
use tokio::sync::broadcast;

use crate::{
    AppState,
    auth::CurrentUser,
    calls::Calls,
    devices::Seen,
    drafts::Drafts,
    presence::{Audience, Changes, OpenOn, Status, Tracker},
    screentime::Screens,
    suggest::Words,
};

/// What goes out: an event, the same for all who receive it, or a party's status, which each sees in their own terms.
#[derive(Clone)]
enum Payload {
    Event(Arc<Event>),
    Status(Arc<Status>),
}

/// What goes out and who may receive it (`None`: everyone signed in), or the one page it is for.
#[derive(Clone)]
struct Envelope {
    audience: Option<Arc<[Id]>>,
    connection: Option<u64>,
    /// A connection it is not for (the page it came from).
    except: Option<u64>,
    payload: Payload,
}

/// What one person's connection takes of what goes out: what is meant for them, and a party's status in their terms,
/// only when it changed for them (so a change they may not see, such as where someone writes, tells them nothing).
struct Reader {
    me: Id,
    /// The connection it reads for (none: it takes nothing sent to one page).
    connection: Option<u64>,
    /// The status each party was last told with, here.
    told: HashMap<Id, PartyStatus>,
}

impl Reader {
    #[cfg(test)]
    fn new(me: Id) -> Self {
        Self { me, connection: None, told: HashMap::new() }
    }

    fn on(me: Id, connection: u64) -> Self {
        Self { me, connection: Some(connection), told: HashMap::new() }
    }

    /// The event to pass on, if any.
    fn read(&mut self, envelope: &Envelope) -> Option<Arc<Event>> {
        if envelope.audience.as_ref().is_some_and(|ids| !ids.contains(&self.me)) {
            return None;
        }
        if envelope.connection.is_some() && envelope.connection != self.connection {
            return None;
        }
        if envelope.except.is_some() && envelope.except == self.connection {
            return None;
        }
        match &envelope.payload {
            Payload::Event(event) => Some(event.clone()),
            Payload::Status(status) => {
                let seen = status.seen_by(self.me);
                if self.told.get(&seen.user_id) == Some(&seen) {
                    return None;
                }
                self.told.insert(seen.user_id, seen.clone());
                Some(Arc::new(Event::PartyStatus(seen)))
            }
        }
    }
}

/// The server's broadcast of events, who is here and what they are doing, and what they are writing.
#[derive(Clone)]
pub struct Live {
    tx: broadcast::Sender<Envelope>,
    tracker: Arc<Mutex<Tracker>>,
    drafts: Arc<Mutex<Drafts>>,
    /// This workspace's number among those the server runs: its people's words, counted for their suggestions, are
    /// held under it, with every workspace's (see `suggest`), and kept current from what is sent here.
    space: u64,
    screens: Arc<Mutex<Screens>>,
    calls: Arc<Mutex<Calls>>,
    next_connection: Arc<AtomicU64>,
}

/// The number the next workspace's `Live` takes (see `Live::space`).
static SPACES: AtomicU64 = AtomicU64::new(1);

/// How long a connection trusts what it read of a conversation's members, before it reads them again.
const MEMBERS_KEPT: Duration = Duration::from_secs(30);

impl Live {
    pub fn new() -> Self {
        Self {
            tx: broadcast::channel(1024).0,
            tracker: Arc::default(),
            drafts: Arc::default(),
            space: SPACES.fetch_add(1, Ordering::Relaxed),
            screens: Arc::default(),
            calls: Arc::default(),
            next_connection: Arc::default(),
        }
    }

    /// The people with Polybius open and visible on some device.
    pub fn present(&self) -> HashSet<Id> {
        self.track(|tracker| tracker.present())
    }

    /// Reads or changes who is here and what they are doing.
    pub fn track<T>(&self, change: impl FnOnce(&mut Tracker) -> T) -> T {
        let mut tracker = self.tracker.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        change(&mut tracker)
    }

    /// Reads or changes the drafts.
    pub fn drafts<T>(&self, change: impl FnOnce(&mut Drafts) -> T) -> T {
        let mut drafts = self.drafts.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        change(&mut drafts)
    }

    /// Reads or changes the people's words counted for their suggestions.
    pub fn words<T>(&self, change: impl FnOnce(&mut Words<'_>) -> T) -> T {
        crate::suggest::reach(self.space, change)
    }

    /// Reads or changes the pages open, for time connected.
    pub fn screens<T>(&self, change: impl FnOnce(&mut Screens) -> T) -> T {
        let mut screens = self.screens.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        change(&mut screens)
    }

    /// Reads or changes the calls under way.
    pub fn calls<T>(&self, change: impl FnOnce(&mut Calls) -> T) -> T {
        let mut calls = self.calls.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        change(&mut calls)
    }

    /// Hears every event sent from now on, with its audience (for tests).
    #[cfg(test)]
    pub fn listen(&self) -> Listener {
        Listener(self.tx.subscribe())
    }

    /// Opens a connection of `me`'s from now on, which takes what goes out as a page's would (for tests).
    #[cfg(test)]
    pub fn connect_as(&self, me: Id) -> Connection {
        Connection { reader: Reader::new(me), events: self.tx.subscribe() }
    }

    /// Tells what changed: a party's status to everyone (each in their own terms), what someone does in a conversation
    /// to its members.
    pub fn tell(&self, changes: &Changes) {
        for status in &changes.statuses {
            let _ =
                self.tx.send(Envelope { audience: None, connection: None, except: None, payload: Payload::Status(Arc::new(status.clone())) });
        }
        for (activity, active, audience) in &changes.activities {
            self.send(Some(audience.to_vec()), Event::Activity { activity: *activity, active: *active });
        }
    }

    /// Sends `event` to the people in `audience` (`None`: everyone). A message posted, edited or deleted is learned
    /// for its author's suggestions first, and a party's handle followed there.
    pub fn send(&self, audience: Option<Vec<Id>>, event: Event) {
        if matches!(
            event,
            Event::MessagePosted { .. }
                | Event::MessageEdited(_)
                | Event::MessageDeleted { .. }
                | Event::UserJoined(_)
                | Event::UserUpdated(_)
        ) {
            self.words(|words| words.heard(&event));
        }
        // No client listening is not an error.
        let _ = self.tx.send(Envelope {
            audience: audience.map(Into::into),
            connection: None,
            except: None,
            payload: Payload::Event(Arc::new(event)),
        });
    }

    /// Sends `event` to one page alone: the one whose live connection is `connection`.
    pub fn send_to(&self, connection: u64, event: Event) {
        let _ =
            self.tx.send(Envelope { audience: None, connection: Some(connection), except: None, payload: Payload::Event(Arc::new(event)) });
    }

    /// Sends `event` to the people in `audience`, on every page of theirs but the one whose live connection is `except`
    /// (the page it came from).
    pub fn send_except(&self, audience: Vec<Id>, except: u64, event: Event) {
        let _ = self.tx.send(Envelope {
            audience: Some(audience.into()),
            connection: None,
            except: Some(except),
            payload: Payload::Event(Arc::new(event)),
        });
    }

    /// Sends `event` to everyone signed in.
    pub fn send_all(&self, event: Event) {
        self.send(None, event);
    }
}

/// What a client says as it opens its live connection: the kind of device it is on (`phone`, `laptop` or `desktop`),
/// and from a page that keeps one, its device's id, a name for it, how it shows
/// Polybius (theme, mode, dark), its screen (`1470x956@2`: its size in points and its pixel ratio) and whether it runs
/// added to the home screen.
#[derive(serde::Deserialize)]
pub struct Opening {
    #[serde(default)]
    screen: Option<String>,
    #[serde(default)]
    app: bool,
    #[serde(default)]
    device: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    theme: Option<String>,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    dark: bool,
}

/// `GET /api/live`: the WebSocket that carries the signed-in person's events.
pub async fn connect(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Query(opening): Query<Opening>,
    headers: axum::http::HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let events = state.live.tx.subscribe();
    let session = crate::auth::session_hash(&state.install(), &headers).unwrap_or_default();
    let kind = Device::named(opening.device.as_deref());
    // A person's page names its device, which is kept among theirs; an agent has none.
    let seen = Seen::from_opening(
        opening.id.as_deref(),
        kind,
        opening.name.as_deref(),
        opening.theme.as_deref(),
        opening.mode.as_deref(),
        opening.dark,
    )
    .filter(|_| !me.is_agent)
    .map(|seen| {
        // (What the browser says of the device behind it, to know it again from another browser.)
        let agent = headers.get(axum::http::header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or_default();
        seen.looked_at(agent, &crate::devices::Hints::of(&headers), opening.screen.as_deref(), opening.app)
    });
    let on = match seen {
        Some(seen) => match crate::devices::seen(&state.accounts, me.id, &seen, crate::db::now()).await {
            Ok(on) => on,
            Err(e) => {
                tracing::warn!("Could not keep a device of user {}: {e:?}", me.id);
                OpenOn::from(kind)
            }
        },
        None => OpenOn::from(kind),
    };
    ws.on_upgrade(move |socket| forward(socket, events, me.id, on, state, session))
}

/// How often a page is asked to answer, and how long it may stay silent before it is taken as gone.
const PING_EVERY: Duration = Duration::from_secs(30);
const SILENT_FOR: Duration = Duration::from_secs(95);

async fn forward(
    socket: WebSocket,
    mut events: broadcast::Receiver<Envelope>,
    me: Id,
    on: OpenOn,
    state: AppState,
    session: String,
) {
    let (mut outgoing, mut incoming) = socket.split();
    // A page that just connected is in front of its person until it says otherwise.
    let connection = state.live.next_connection.fetch_add(1, Ordering::Relaxed);
    let device = on.id;
    state.live.screens(|screens| screens.open(connection, me, on.kind));
    let joined = state.live.track(|tracker| tracker.connect(connection, me, on, crate::db::now()));
    crate::presence::tell(&state, joined).await;
    if device.is_some() {
        crate::devices::tell_changed(&state, me);
    }
    let mut members: HashMap<Id, (Instant, Audience)> = HashMap::new();
    let mut reader = Reader::on(me, connection);
    // The calls under way in its person's conversations, for it to show (and ring for).
    for call in state.live.calls(|calls| calls.of(me)) {
        if let Ok(text) = serde_json::to_string(&Event::CallChanged(call)) {
            let _ = outgoing.send(WsMessage::Text(text.into())).await;
        }
    }
    let mut check = tokio::time::interval(std::time::Duration::from_secs(60));
    check.tick().await; // the first tick is immediate; the session was just checked
    // The page is asked to answer now and then (its browser does, by itself): one silent too long is gone, though its
    // connection never said so (a device that slept, or lost its network), and it leaves its call.
    let mut ping = tokio::time::interval(PING_EVERY);
    ping.tick().await;
    let mut heard = Instant::now();
    loop {
        tokio::select! {
            _ = check.tick() => {
                if !crate::auth::session_open(&state.accounts, &session).await {
                    break;
                }
            },
            _ = ping.tick() => {
                if heard.elapsed() > SILENT_FOR || outgoing.send(WsMessage::Ping(Default::default())).await.is_err() {
                    break;
                }
            },
            received = events.recv() => match received {
                Ok(envelope) => {
                    let Some(event) = reader.read(&envelope) else { continue };
                    let Ok(text) = serde_json::to_string(&*event) else { continue };
                    if outgoing.send(WsMessage::Text(text.into())).await.is_err() {
                        break;
                    }
                }
                // Too far behind, or the server is stopping: the client reconnects and reloads.
                Err(_) => break,
            },
            message = incoming.next() => {
                if matches!(message, Some(Ok(_))) {
                    heard = Instant::now();
                }
                match message {
                    // The client says whether its page is visible, when its person uses it, and what they start or stop
                    // doing; axum answers pings. It closes, or the connection drops.
                    Some(Ok(WsMessage::Text(text))) => {
                        let now = crate::db::now();
                        let changes = match text.as_str() {
                            "visible" | "hidden" => {
                                let shown = text.as_str() == "visible";
                                state.live.screens(|screens| screens.visible(connection, shown));
                                state.live.track(|tracker| tracker.visible(connection, shown, now))
                            }
                            "active" => state.live.track(|tracker| tracker.used(connection, now)),
                            other => {
                                if let Ok(CallSignal { call }) = serde_json::from_str::<CallSignal>(other) {
                                    crate::calls::act(&state, me, connection, call).await;
                                    Changes::default()
                                } else if let Ok(signal) = serde_json::from_str::<ActivitySignal>(other) {
                                    activity(&state, connection, me, signal, &mut members).await
                                } else if let Ok(DraftSignal { draft }) = serde_json::from_str::<DraftSignal>(other) {
                                    let audience = audience_of(&state, draft.channel_id, me, &mut members).await;
                                    crate::drafts::take(&state, connection, me, draft, audience).await;
                                    state.live.track(|tracker| tracker.used(connection, now))
                                } else if let Ok(AppearanceSignal { appearance }) = serde_json::from_str::<AppearanceSignal>(other) {
                                    // How its device shows Polybius now, kept with it.
                                    if let Some(id) = device
                                        && crate::devices::appearance(&state.accounts, me, id, appearance).await.unwrap_or(false)
                                    {
                                        crate::devices::tell_changed(&state, me);
                                    }
                                    Changes::default()
                                } else if let Ok(ViewingSignal { viewing }) = serde_json::from_str::<ViewingSignal>(other) {
                                    // Only a conversation its person is in counts as shown.
                                    let viewing = match viewing {
                                        Some(id) if audience_of(&state, id, me, &mut members).await.members.contains(&me) => Some(id),
                                        _ => None,
                                    };
                                    state.live.screens(|screens| screens.view(connection, viewing));
                                    Changes::default()
                                } else {
                                    Changes::default()
                                }
                            }
                        };
                        crate::presence::tell(&state, changes).await;
                    }
                    Some(Ok(WsMessage::Close(_))) | Some(Err(_)) | None => break,
                    Some(Ok(_)) => {}
                }
            },
        }
    }
    state.live.screens(|screens| screens.close(connection));
    crate::calls::gone(&state, connection).await;
    // When its device was last used is kept as the page goes.
    let last_use = state.live.track(|tracker| tracker.connection_use(connection));
    let left = state.live.track(|tracker| tracker.disconnect(connection, crate::db::now()));
    crate::presence::tell(&state, left).await;
    if let Some(used) = last_use {
        crate::devices::used(&state.accounts, &[used]).await;
        crate::devices::tell_changed(&state, me);
    }
    crate::drafts::disconnected(&state, me, connection);
    let _ = outgoing.close().await;
}

/// What a person starts or stops doing in a conversation, which counts as using Polybius. It is told to the
/// conversation's members, if the person is one of them (read again every half a minute, kept in `members` meanwhile).
async fn activity(
    state: &AppState,
    connection: u64,
    me: Id,
    signal: ActivitySignal,
    members: &mut HashMap<Id, (Instant, Audience)>,
) -> Changes {
    let activity = PlaceActivity {
        channel_id: signal.channel_id,
        thread_root: signal.thread_root,
        user_id: me,
        activity: signal.activity,
    };
    let audience = match members.get(&signal.channel_id) {
        Some((read, audience)) if read.elapsed() < MEMBERS_KEPT => audience.clone(),
        // (Ending something needs no audience: it goes to those who heard it begin.)
        _ if !signal.active => Audience::default(),
        _ => audience_of(state, signal.channel_id, me, members).await,
    };
    if signal.active && !audience.members.contains(&me) {
        return Changes::default();
    }
    let now = crate::db::now();
    state.live.track(|tracker| {
        let mut changes = tracker.used(connection, now);
        changes.extend(tracker.activity(activity, signal.active, audience, now));
        changes
    })
}

/// A conversation's members, and if it is a direct one between `me` and another party, that party: as read in the last
/// half a minute (kept in `members`), else read again.
async fn audience_of(state: &AppState, channel_id: Id, me: Id, members: &mut HashMap<Id, (Instant, Audience)>) -> Audience {
    if let Some((read, audience)) = members.get(&channel_id)
        && read.elapsed() < MEMBERS_KEPT
    {
        return audience.clone();
    }
    let audience = match crate::chat::channel_by_id(&state.db, channel_id).await.ok().flatten() {
        Some(channel) => {
            let with = crate::presence::other_party(&state.db, &channel, me).await;
            Audience { members: channel.members.into(), with }
        }
        None => Audience::default(),
    };
    members.insert(channel_id, (Instant::now(), audience.clone()));
    audience
}

/// Every event sent since it began listening, with its audience (for tests).
#[cfg(test)]
pub struct Listener(broadcast::Receiver<Envelope>);

#[cfg(test)]
impl Listener {
    /// The events heard since last asked: each with who may receive it (`None`: everyone). A party's status shows as
    /// everyone is told it, without to whom they write.
    pub fn drain(&mut self) -> Vec<(Option<Vec<Id>>, Event)> {
        let mut heard = Vec::new();
        while let Ok(envelope) = self.0.try_recv() {
            let event = match envelope.payload {
                Payload::Event(event) => (*event).clone(),
                Payload::Status(status) => Event::PartyStatus(status.shown.clone()),
            };
            heard.push((envelope.audience.map(|a| a.to_vec()), event));
        }
        heard
    }
}

/// One of a person's connections (for tests): what goes out reaches it as it reaches their pages.
#[cfg(test)]
pub struct Connection {
    reader: Reader,
    events: broadcast::Receiver<Envelope>,
}

#[cfg(test)]
impl Connection {
    /// The events its page would have been sent since last asked.
    pub fn drain(&mut self) -> Vec<Event> {
        let mut sent = Vec::new();
        while let Ok(envelope) = self.events.try_recv() {
            if let Some(event) = self.reader.read(&envelope) {
                sent.push((*event).clone());
            }
        }
        sent
    }
}

#[cfg(test)]
mod tests {
    use polybius_protocol::{Activity, WritingTo};

    use super::*;

    use crate::ids::c;
    use crate::presence::Party;

    const CY: Id = Id::constant("1whtsi9ed62m"); // u(1)
    const ADA: Id = Id::constant("8bha1d9o3190"); // u(2)
    const BO: Id = Id::constant("i0yofyljcuf5"); // u(3)

    /// Cy types in place `channel_id`, with its other party if it is a direct conversation, and it is told.
    fn cy_writes(live: &Live, channel_id: Id, with: Option<Party>, active: bool) {
        let typing = PlaceActivity { channel_id, thread_root: None, user_id: CY, activity: Activity::Typing };
        let audience = Audience { members: Arc::from(vec![CY]), with };
        let changes = live.track(|tracker| tracker.activity(typing, active, audience, 1_000));
        live.tell(&changes);
    }

    /// To whom Cy writes, in each status a connection passed on.
    fn words(events: &[Event]) -> Vec<Option<WritingTo>> {
        let statuses = events.iter().filter_map(|event| match event {
            Event::PartyStatus(status) if status.user_id == CY => Some(status.writing_to),
            _ => None,
        });
        statuses.collect()
    }

    /// What went out since last asked.
    fn sent(heard: &mut Listener) -> Vec<Envelope> {
        std::iter::from_fn(|| heard.0.try_recv().ok()).collect()
    }

    /// What `reader`'s connection passes on to its person, of what went out.
    fn read(reader: &mut Reader, sent: &[Envelope]) -> Vec<Event> {
        sent.iter().filter_map(|envelope| reader.read(envelope)).map(|event| (*event).clone()).collect()
    }

    #[test]
    fn what_is_sent_to_one_page_reaches_that_page_alone() {
        let live = Live::new();
        let mut heard = live.listen();
        let (mut page, mut other_page, mut someone) = (Reader::on(ADA, 7), Reader::on(ADA, 8), Reader::on(BO, 9));
        live.send_to(7, Event::CallEnded { channel_id: c(1) });
        live.send(Some(vec![ADA, BO]), Event::CallEnded { channel_id: c(2) });
        let sent = sent(&mut heard);
        assert_eq!(read(&mut page, &sent), [Event::CallEnded { channel_id: c(1) }, Event::CallEnded { channel_id: c(2) }]);
        assert_eq!(read(&mut other_page, &sent), [Event::CallEnded { channel_id: c(2) }], "another page of the same person");
        assert_eq!(read(&mut someone, &sent), [Event::CallEnded { channel_id: c(2) }]);
    }

    #[test]
    fn each_viewer_is_told_in_their_own_words() {
        let live = Live::new();
        let mut heard = live.listen();
        let (mut ada, mut bo) = (Reader::new(ADA), Reader::new(BO));

        // Cy writes to Ada: she reads he writes to her, Bo that he writes to others.
        cy_writes(&live, c(10), Some(Party { id: ADA, agent: false, agents: false }), true);
        let began = sent(&mut heard);
        let (to_ada, to_bo) = (read(&mut ada, &began), read(&mut bo, &began));
        assert_eq!(words(&to_ada), [Some(WritingTo::You)]);
        assert_eq!(words(&to_bo), [Some(WritingTo::Others)]);
        // Neither hears where.
        for event in to_ada.iter().chain(&to_bo) {
            let text = serde_json::to_string(event).unwrap();
            assert!(!text.contains("channel") && !text.contains(&format!(":{ADA},")), "{text}");
        }

        // He moves to a channel: both hear it changed, to a channel.
        cy_writes(&live, c(11), None, true);
        cy_writes(&live, c(10), None, false);
        let moved = sent(&mut heard);
        assert_eq!(words(&read(&mut ada, &moved)), [Some(WritingTo::Channel)]);
        assert_eq!(words(&read(&mut bo, &moved)), [Some(WritingTo::Channel)]);

        // He stops: both hear it.
        cy_writes(&live, c(11), None, false);
        let stopped = sent(&mut heard);
        assert_eq!(words(&read(&mut ada, &stopped)), [None]);
        assert_eq!(words(&read(&mut bo, &stopped)), [None]);

        // He writes to Bo: Ada hears he writes to another person, Bo that he writes to him.
        cy_writes(&live, c(12), Some(Party { id: BO, agent: false, agents: false }), true);
        let to_bo = sent(&mut heard);
        assert_eq!(words(&read(&mut ada, &to_bo)), [Some(WritingTo::Others)]);
        assert_eq!(words(&read(&mut bo, &to_bo)), [Some(WritingTo::You)]);
    }
}
