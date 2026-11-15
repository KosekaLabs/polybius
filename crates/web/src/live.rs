//! The live connection: a WebSocket to `/api/live` carrying the server's events into the store. When it drops it comes
//! back by itself, waiting longer each time (up to 15 seconds), and reloads what is shown in case events were missed
//! (after the first connection too: something may have happened between the first load and the socket opening). When
//! it cannot open because the session ended, the person is taken back to the sign-in screen. The connection also tells
//! the server whether the page is in front of its person, so notifications reach only those who would not see the
//! message otherwise, when its person uses the page (at most every half a minute), for whether they are online or away,
//! what they start or stop doing in a conversation (`activity.rs`), what they write (`drafts.rs`), and which
//! conversation the page shows, for the time connected a profile shows per project. As it opens, it says whether the
//! page is on a phone or a computer, for the devices others see a person on.

use std::cell::RefCell;

use futures_channel::mpsc::{UnboundedSender, unbounded};
use futures_util::{SinkExt, StreamExt, stream};
use gloo_net::websocket::{Message, State, WebSocketError, futures::WebSocket};
use gloo_timers::future::TimeoutFuture;
use polybius_protocol::{Device, Event, ViewingSignal};
use sycamore::prelude::{create_effect, create_selector};
use wasm_bindgen::{JsCast, closure::Closure};
use wasm_bindgen_futures::spawn_local;

use crate::store::{Phase, Store};

thread_local! {
    /// Where what the page tells the server goes: the connection open now, if any.
    static OUTGOING: RefCell<Option<UnboundedSender<String>>> = const { RefCell::new(None) };
}

/// How often, at most, the page says its person uses it.
const USE_EVERY_MS: f64 = 30_000.0;

/// Tells the server something over the connection open now (nothing if none is: what goes on is told again when one
/// opens), and says whether one was.
pub fn say(text: String) -> bool {
    OUTGOING.with(|slot| slot.borrow().as_ref().is_some_and(|sender| sender.unbounded_send(text).is_ok()))
}

/// Says when the person uses the page (a key, a click, a touch, the pointer or the wheel moving), at most every half a
/// minute (listening once for the page's life).
fn report_use() {
    thread_local! {
        static LISTENING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        static LAST: std::cell::Cell<f64> = const { std::cell::Cell::new(0.0) };
    }
    if LISTENING.with(|l| l.replace(true)) {
        return;
    }
    let Some(window) = web_sys::window() else { return };
    let on_use = Closure::<dyn FnMut()>::new(|| {
        let now = js_sys::Date::now();
        if now - LAST.with(std::cell::Cell::get) >= USE_EVERY_MS {
            LAST.with(|last| last.set(now));
            let _ = say("active".to_owned());
        }
    });
    let options = web_sys::AddEventListenerOptions::new();
    options.set_passive(true);
    options.set_capture(true);
    for kind in ["keydown", "pointerdown", "pointermove", "wheel", "touchstart"] {
        let _ = window.add_event_listener_with_callback_and_add_event_listener_options(
            kind,
            on_use.as_ref().unchecked_ref(),
            &options,
        );
    }
    on_use.forget(); // lives as long as the page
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
        let _ = say(visibility().to_owned());
    });
    let _ = document.add_event_listener_with_callback("visibilitychange", on_change.as_ref().unchecked_ref());
    on_change.forget(); // lives as long as the page
}

/// Which conversation the page shows, as the server wants it: the one open, unless the settings cover it.
fn viewing(store: Store) -> String {
    let shown = store.current.get_untracked().filter(|_| store.screen.get_untracked() == crate::store::Screen::Chat);
    serde_json::to_string(&ViewingSignal { viewing: shown }).unwrap_or_default()
}

/// Tells the connection open which conversation the page shows, each time it changes (watching for the page's life).
pub fn report_viewing(store: Store) {
    let shown = create_selector(move || store.current.get().filter(|_| store.screen.get() == crate::store::Screen::Chat));
    create_effect(move || {
        shown.track();
        let _ = say(viewing(store));
    });
}

/// What the connection's loop waits for: an event from the server, something to tell it, or the end.
enum Input {
    Received(Result<Message, WebSocketError>),
    Say(String),
    Closed,
}

/// The kind of device the page is on: a phone when the browser says it is a mobile one, or else when its main pointer is
/// a finger that cannot hover (so a tablet counts as a phone); a computer otherwise.
fn device() -> Device {
    let Some(window) = web_sys::window() else { return Device::Computer };
    let mobile = js_sys::Reflect::get(&window.navigator(), &"userAgentData".into())
        .ok()
        .filter(wasm_bindgen::JsValue::is_object)
        .and_then(|data| js_sys::Reflect::get(&data, &"mobile".into()).ok())
        .and_then(|mobile| mobile.as_bool())
        .unwrap_or(false);
    let touch =
        || window.match_media("(pointer: coarse) and (hover: none)").ok().flatten().is_some_and(|query| query.matches());
    if mobile || touch() { Device::Phone } else { Device::Computer }
}

fn live_url() -> Option<String> {
    let location = web_sys::window()?.location();
    let scheme = if location.protocol().ok()? == "https:" { "wss" } else { "ws" };
    Some(format!("{scheme}://{}/api/live?device={}", location.host().ok()?, device().as_str()))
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
    report_use();
    crate::drafts::watch_leaving();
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
                let (sender, said) = unbounded();
                OUTGOING.with(|slot| *slot.borrow_mut() = Some(sender));
                let _ = outgoing.send(Message::Text(visibility().into())).await;
                let _ = outgoing.send(Message::Text(viewing(store))).await;
                // The drafts go again as they are now: the server may have missed changes, or restarted.
                crate::drafts::resend();
                let received = incoming.map(Input::Received).chain(stream::once(std::future::ready(Input::Closed)));
                let mut inputs = stream::select(received, said.map(Input::Say));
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
                        Input::Say(text) => {
                            if outgoing.send(Message::Text(text)).await.is_err() {
                                break;
                            }
                        }
                        Input::Received(Err(_)) | Input::Closed => break,
                    }
                }
                OUTGOING.with(|slot| *slot.borrow_mut() = None);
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
