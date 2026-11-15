//! Live events: every change is broadcast inside the server, and each signed-in client's WebSocket (`GET /api/live`)
//! forwards the events meant for its person. A client that falls too far behind is disconnected; it reconnects and
//! reloads what it shows. A connection whose session ended (signed out, expired) closes within a minute. A client says
//! as it connects whether it is on a phone or a computer (`?device=phone`; a computer if it says nothing), and it says
//! whether its page is in front of its person (`visible` or `hidden`), so notifications go only to those who would not
//! see the message otherwise, and when its person uses it (`active`) or starts or stops doing something in a
//! conversation (an `ActivitySignal`), for who is here and what they are doing (`presence.rs`). It also sends what its
//! person writes as it changes (a `DraftSignal`), for the drafts others see live (`drafts.rs`).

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
use polybius_protocol::{ActivitySignal, Device, DraftSignal, Event, Id, PlaceActivity};
use tokio::sync::broadcast;

use crate::{
    AppState,
    auth::CurrentUser,
    drafts::Drafts,
    presence::{Changes, Tracker},
};

/// An event and who may receive it (`None`: everyone signed in).
#[derive(Clone)]
struct Envelope {
    audience: Option<Arc<[Id]>>,
    event: Arc<Event>,
}

/// The server's broadcast of events, who is here and what they are doing, and what they are writing.
#[derive(Clone)]
pub struct Live {
    tx: broadcast::Sender<Envelope>,
    tracker: Arc<Mutex<Tracker>>,
    drafts: Arc<Mutex<Drafts>>,
    next_connection: Arc<AtomicU64>,
}

/// How long a connection trusts what it read of a conversation's members, before it reads them again.
const MEMBERS_KEPT: Duration = Duration::from_secs(30);

impl Live {
    pub fn new() -> Self {
        Self {
            tx: broadcast::channel(1024).0,
            tracker: Arc::default(),
            drafts: Arc::default(),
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

    /// Hears every event sent from now on, with its audience (for tests).
    #[cfg(test)]
    pub fn listen(&self) -> Listener {
        Listener(self.tx.subscribe())
    }

    /// Tells what changed: a party's status to everyone, what someone does in a conversation to its members.
    pub fn tell(&self, changes: &Changes) {
        for status in &changes.statuses {
            self.send_all(Event::PartyStatus(status.clone()));
        }
        for (activity, active, audience) in &changes.activities {
            self.send(Some(audience.to_vec()), Event::Activity { activity: *activity, active: *active });
        }
    }

    /// Sends `event` to the people in `audience` (`None`: everyone).
    pub fn send(&self, audience: Option<Vec<Id>>, event: Event) {
        // No client listening is not an error.
        let _ = self.tx.send(Envelope { audience: audience.map(Into::into), event: Arc::new(event) });
    }

    /// Sends `event` to everyone signed in.
    pub fn send_all(&self, event: Event) {
        self.send(None, event);
    }
}

/// What a client says as it opens its live connection: the kind of device it is on (`phone` or `computer`).
#[derive(serde::Deserialize)]
pub struct Opening {
    #[serde(default)]
    device: Option<String>,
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
    let session = crate::auth::session_hash(&headers).unwrap_or_default();
    let device = Device::named(opening.device.as_deref());
    ws.on_upgrade(move |socket| forward(socket, events, me.id, device, state, session))
}

async fn forward(
    socket: WebSocket,
    mut events: broadcast::Receiver<Envelope>,
    me: Id,
    device: Device,
    state: AppState,
    session: String,
) {
    let (mut outgoing, mut incoming) = socket.split();
    // A page that just connected is in front of its person until it says otherwise.
    let connection = state.live.next_connection.fetch_add(1, Ordering::Relaxed);
    let joined = state.live.track(|tracker| tracker.connect(connection, me, device, crate::db::now()));
    crate::presence::tell(&state, joined).await;
    let mut members: HashMap<Id, (Instant, Arc<[Id]>)> = HashMap::new();
    let mut check = tokio::time::interval(std::time::Duration::from_secs(60));
    check.tick().await; // the first tick is immediate; the session was just checked
    loop {
        tokio::select! {
            _ = check.tick() => {
                if !crate::auth::session_open(&state.db, &session).await {
                    break;
                }
            },
            received = events.recv() => match received {
                Ok(envelope) => {
                    if envelope.audience.as_ref().is_some_and(|ids| !ids.contains(&me)) {
                        continue;
                    }
                    let Ok(text) = serde_json::to_string(&*envelope.event) else { continue };
                    if outgoing.send(WsMessage::Text(text.into())).await.is_err() {
                        break;
                    }
                }
                // Too far behind, or the server is stopping: the client reconnects and reloads.
                Err(_) => break,
            },
            message = incoming.next() => match message {
                // The client says whether its page is visible, when its person uses it, and what they start or stop
                // doing; axum answers pings. It closes, or the connection drops.
                Some(Ok(WsMessage::Text(text))) => {
                    let now = crate::db::now();
                    let changes = match text.as_str() {
                        "visible" => state.live.track(|tracker| tracker.visible(connection, true, now)),
                        "hidden" => state.live.track(|tracker| tracker.visible(connection, false, now)),
                        "active" => state.live.track(|tracker| tracker.used(connection, now)),
                        other => {
                            if let Ok(signal) = serde_json::from_str::<ActivitySignal>(other) {
                                activity(&state, connection, me, signal, &mut members).await
                            } else if let Ok(DraftSignal { draft }) = serde_json::from_str::<DraftSignal>(other) {
                                let audience = members_of(&state, draft.channel_id, &mut members).await;
                                crate::drafts::take(&state, connection, me, draft, audience).await;
                                state.live.track(|tracker| tracker.used(connection, now))
                            } else {
                                Changes::default()
                            }
                        }
                    };
                    crate::presence::tell(&state, changes).await;
                }
                Some(Ok(WsMessage::Close(_))) | Some(Err(_)) | None => break,
                Some(Ok(_)) => {}
            },
        }
    }
    let left = state.live.track(|tracker| tracker.disconnect(connection, crate::db::now()));
    crate::presence::tell(&state, left).await;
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
    members: &mut HashMap<Id, (Instant, Arc<[Id]>)>,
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
        _ if !signal.active => Arc::from(Vec::new()),
        _ => members_of(state, signal.channel_id, members).await,
    };
    if signal.active && !audience.contains(&me) {
        return Changes::default();
    }
    let now = crate::db::now();
    state.live.track(|tracker| {
        let mut changes = tracker.used(connection, now);
        changes.extend(tracker.activity(activity, signal.active, audience, now));
        changes
    })
}

/// A conversation's members, as read in the last half a minute (kept in `members`), else read again.
async fn members_of(state: &AppState, channel_id: Id, members: &mut HashMap<Id, (Instant, Arc<[Id]>)>) -> Arc<[Id]> {
    if let Some((read, audience)) = members.get(&channel_id)
        && read.elapsed() < MEMBERS_KEPT
    {
        return audience.clone();
    }
    let channel = crate::chat::channel_by_id(&state.db, channel_id).await.ok().flatten();
    let audience: Arc<[Id]> = channel.map(|c| c.members).unwrap_or_default().into();
    members.insert(channel_id, (Instant::now(), audience.clone()));
    audience
}

/// Every event sent since it began listening, with its audience (for tests).
#[cfg(test)]
pub struct Listener(broadcast::Receiver<Envelope>);

#[cfg(test)]
impl Listener {
    /// The events heard since last asked: each with who may receive it (`None`: everyone).
    pub fn drain(&mut self) -> Vec<(Option<Vec<Id>>, Event)> {
        let mut heard = Vec::new();
        while let Ok(envelope) = self.0.try_recv() {
            heard.push((envelope.audience.map(|a| a.to_vec()), (*envelope.event).clone()));
        }
        heard
    }
}
