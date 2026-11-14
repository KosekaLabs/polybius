//! Live events: every change is broadcast inside the server, and each signed-in client's WebSocket (`GET /api/live`)
//! forwards the events meant for its person. A client that falls too far behind is disconnected; it reconnects and
//! reloads what it shows. A connection whose session ended (signed out, expired) closes within a minute. A client says
//! whether its page is in front of its person (`visible` or `hidden`), so notifications go only to those who would not
//! see the message otherwise, and when its person uses it (`active`) or starts or stops doing something in a
//! conversation (an `ActivitySignal`), for who is here and what they are doing (`presence.rs`).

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
        State, WebSocketUpgrade,
        ws::{Message as WsMessage, WebSocket},
    },
    response::Response,
};
use futures_util::{SinkExt, StreamExt};
use polybius_protocol::{ActivitySignal, Event, Id, PlaceActivity};
use tokio::sync::broadcast;

use crate::{
    AppState,
    auth::CurrentUser,
    presence::{Changes, Tracker},
};

/// An event and who may receive it (`None`: everyone signed in).
#[derive(Clone)]
struct Envelope {
    audience: Option<Arc<[Id]>>,
    event: Arc<Event>,
}

/// The server's broadcast of events, and who is here and what they are doing.
#[derive(Clone)]
pub struct Live {
    tx: broadcast::Sender<Envelope>,
    tracker: Arc<Mutex<Tracker>>,
    next_connection: Arc<AtomicU64>,
}

/// How long a connection trusts what it read of a conversation's members, before it reads them again.
const MEMBERS_KEPT: Duration = Duration::from_secs(30);

impl Live {
    pub fn new() -> Self {
        Self { tx: broadcast::channel(1024).0, tracker: Arc::default(), next_connection: Arc::default() }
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

/// `GET /api/live`: the WebSocket that carries the signed-in person's events.
pub async fn connect(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    headers: axum::http::HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let events = state.live.tx.subscribe();
    let session = crate::auth::session_hash(&headers).unwrap_or_default();
    ws.on_upgrade(move |socket| forward(socket, events, me.id, state, session))
}

async fn forward(socket: WebSocket, mut events: broadcast::Receiver<Envelope>, me: Id, state: AppState, session: String) {
    let (mut outgoing, mut incoming) = socket.split();
    // A page that just connected is in front of its person until it says otherwise.
    let connection = state.live.next_connection.fetch_add(1, Ordering::Relaxed);
    let joined = state.live.track(|tracker| tracker.connect(connection, me, crate::db::now()));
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
                        other => match serde_json::from_str::<ActivitySignal>(other) {
                            Ok(signal) => activity(&state, connection, me, signal, &mut members).await,
                            Err(_) => Changes::default(),
                        },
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
        _ => {
            let channel = crate::chat::channel_by_id(&state.db, signal.channel_id).await.ok().flatten();
            let audience: Arc<[Id]> = channel.map(|c| c.members).unwrap_or_default().into();
            members.insert(signal.channel_id, (Instant::now(), audience.clone()));
            audience
        }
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
