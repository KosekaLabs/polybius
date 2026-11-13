//! The live connection: a WebSocket to `/api/live` carrying the server's events into the store. When it drops it comes
//! back by itself, waiting longer each time (up to 15 seconds), and reloads what is shown in case events were missed
//! (after the first connection too: something may have happened between the first load and the socket opening). When
//! it cannot open because the session ended, the person is taken back to the sign-in screen. The connection also tells
//! the server whether the page is in front of its person, so notifications reach only those who would not see the
//! message otherwise.

use std::cell::RefCell;

use futures_channel::mpsc::{UnboundedSender, unbounded};
use futures_util::{SinkExt, StreamExt, stream};
use gloo_net::websocket::{Message, State, WebSocketError, futures::WebSocket};
use gloo_timers::future::TimeoutFuture;
use polybius_protocol::Event;
use wasm_bindgen::{JsCast, closure::Closure};
use wasm_bindgen_futures::spawn_local;

use crate::store::{Phase, Store};

thread_local! {
    /// Where the page's visibility goes: the connection open now, if any.
    static VISIBILITY: RefCell<Option<UnboundedSender<&'static str>>> = const { RefCell::new(None) };
}

/// The page's visibility, as the server wants it.
fn visibility() -> &'static str {
    let hidden = web_sys::window().and_then(|w| w.document()).is_some_and(|d| d.hidden());
    if hidden { "hidden" } else { "visible" }
}

/// Sends the page's visibility to the connection open, each time it changes (listening once for the page's life).
fn report_visibility() {
    thread_local!(static LISTENING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    if LISTENING.with(|l| l.replace(true)) {
        return;
    }
    let Some(document) = web_sys::window().and_then(|w| w.document()) else { return };
    let on_change = Closure::<dyn FnMut()>::new(|| {
        VISIBILITY.with(|slot| {
            if let Some(sender) = slot.borrow().as_ref() {
                let _ = sender.unbounded_send(visibility());
            }
        });
    });
    let _ = document.add_event_listener_with_callback("visibilitychange", on_change.as_ref().unchecked_ref());
    on_change.forget(); // lives as long as the page
}

/// What the connection's loop waits for: an event from the server, the page's visibility changing, or the end.
enum Input {
    Received(Result<Message, WebSocketError>),
    Visibility(&'static str),
    Closed,
}

fn live_url() -> Option<String> {
    let location = web_sys::window()?.location();
    let scheme = if location.protocol().ok()? == "https:" { "wss" } else { "ws" };
    Some(format!("{scheme}://{}/api/live", location.host().ok()?))
}

/// Whether the socket opened within five seconds.
async fn opened(socket: &WebSocket) -> bool {
    for _ in 0..100 {
        match socket.state() {
            State::Open => return true,
            State::Connecting => TimeoutFuture::new(50).await,
            State::Closing | State::Closed => return false,
        }
    }
    false
}

pub fn connect(store: Store) {
    report_visibility();
    // A new sign-in starts a new connection; the previous one (if its loop still runs) stops at its next event.
    let generation = store.live_generation.get_untracked().wrapping_add(1);
    store.live_generation.set(generation);
    let current = move || store.phase.get_untracked() == Phase::Ready && store.live_generation.get_untracked() == generation;
    spawn_local(async move {
        let mut delay = 1_000;
        while current() {
            if let Some(socket) = live_url().and_then(|url| WebSocket::open(&url).ok())
                && opened(&socket).await
                && current()
            {
                store.online.set(true);
                delay = 1_000;
                store.reload().await;
                let (mut outgoing, incoming) = socket.split();
                let (sender, changes) = unbounded();
                VISIBILITY.with(|slot| *slot.borrow_mut() = Some(sender));
                let _ = outgoing.send(Message::Text(visibility().into())).await;
                let received = incoming.map(Input::Received).chain(stream::once(std::future::ready(Input::Closed)));
                let mut inputs = stream::select(received, changes.map(Input::Visibility));
                while let Some(input) = inputs.next().await {
                    match input {
                        Input::Received(Ok(Message::Text(text))) => {
                            if !current() {
                                break;
                            }
                            if let Ok(event) = serde_json::from_str::<Event>(&text) {
                                store.apply(event);
                            }
                        }
                        Input::Received(Ok(Message::Bytes(_))) => {}
                        Input::Visibility(state) => {
                            if outgoing.send(Message::Text(state.into())).await.is_err() {
                                break;
                            }
                        }
                        Input::Received(Err(_)) | Input::Closed => break,
                    }
                }
                VISIBILITY.with(|slot| *slot.borrow_mut() = None);
                // Only the current connection speaks for the live state; an older one leaving says nothing.
                if current() {
                    store.online.set(false);
                }
            } else if let Err(e) = crate::api::get::<polybius_protocol::User>("/api/session").await
                && e.status == 401
            {
                // The socket would not open because the session ended (expired, or signed out elsewhere).
                store.fail(e);
                break;
            }
            TimeoutFuture::new(delay).await;
            delay = (delay * 2).min(15_000);
        }
    });
}
