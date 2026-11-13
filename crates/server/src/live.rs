//! Live events: every change is broadcast inside the server, and each signed-in client's WebSocket (`GET /api/live`)
//! forwards the events meant for its person. A client that falls too far behind is disconnected; it reconnects and
//! reloads what it shows. A connection whose session ended (signed out, expired) closes within a minute. A client says
//! whether its page is in front of its person (`visible` or `hidden`), so notifications go only to those who would not
//! see the message otherwise.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use axum::{
    extract::{
        State, WebSocketUpgrade,
        ws::{Message as WsMessage, WebSocket},
    },
    response::Response,
};
use futures_util::{SinkExt, StreamExt};
use polybius_protocol::{Event, Id};
use tokio::sync::broadcast;

use crate::{AppState, auth::CurrentUser};

/// An event and who may receive it (`None`: everyone signed in).
#[derive(Clone)]
struct Envelope {
    audience: Option<Arc<[Id]>>,
    event: Arc<Event>,
}

/// The server's broadcast of events, and who has Polybius open in front of them.
#[derive(Clone)]
pub struct Live {
    tx: broadcast::Sender<Envelope>,
    /// Each open connection: its person, and whether its page is visible.
    presence: Arc<Mutex<HashMap<u64, (Id, bool)>>>,
    next_connection: Arc<AtomicU64>,
}

impl Live {
    pub fn new() -> Self {
        Self { tx: broadcast::channel(1024).0, presence: Arc::default(), next_connection: Arc::default() }
    }

    /// The people with Polybius open and visible on some device.
    pub fn present(&self) -> HashSet<Id> {
        self.presence
            .lock()
            .map(|p| p.values().filter(|(_, visible)| *visible).map(|(id, _)| *id).collect())
            .unwrap_or_default()
    }

    fn set_presence(&self, connection: u64, entry: Option<(Id, bool)>) {
        if let Ok(mut presence) = self.presence.lock() {
            match entry {
                Some(entry) => presence.insert(connection, entry),
                None => presence.remove(&connection),
            };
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
    state.live.set_presence(connection, Some((me, true)));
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
                // The client says whether its page is visible; axum answers pings. It closes, or the connection drops.
                Some(Ok(WsMessage::Text(text))) => match text.as_str() {
                    "visible" => state.live.set_presence(connection, Some((me, true))),
                    "hidden" => state.live.set_presence(connection, Some((me, false))),
                    _ => {}
                },
                Some(Ok(WsMessage::Close(_))) | Some(Err(_)) | None => break,
                Some(Ok(_)) => {}
            },
        }
    }
    state.live.set_presence(connection, None);
    let _ = outgoing.close().await;
}
