//! The live connection: a WebSocket to `/api/live` carrying the server's events into the store. When it drops it comes
//! back by itself, waiting longer each time (up to 15 seconds), and reloads what is shown in case events were missed
//! (after the first connection too: something may have happened between the first load and the socket opening). When
//! it cannot open because the session ended, the person is taken back to the sign-in screen. The connection also tells
//! the server whether the page is in front of its person, so notifications reach only those who would not see the
//! message otherwise, when its person uses the page (at most every half a minute), for whether they are online or away,
//! what they start or stop doing in a conversation (`activity.rs`), what they write (`drafts.rs`), and which
//! conversation the page shows, for the time connected a profile shows per project. As it opens, it says which device
//! the page is on, for the devices each person has (the server's `devices.rs`): the id this browser keeps (random, made
//! the first time), its kind (a phone, a tablet counting as one, or else a laptop: a browser cannot tell a laptop from a
//! desktop, which its person says in the settings), a name guessed from the browser ("iPhone", "Mac", "Windows PC") and
//! how it shows Polybius (theme, mode, dark), which it says again whenever that changes (`appearance.rs`).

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
/// a finger that cannot hover (so a tablet counts as a phone); a laptop otherwise (a desktop cannot be told apart).
fn device() -> Device {
    let Some(window) = web_sys::window() else { return Device::Laptop };
    let mobile = js_sys::Reflect::get(&window.navigator(), &"userAgentData".into())
        .ok()
        .filter(wasm_bindgen::JsValue::is_object)
        .and_then(|data| js_sys::Reflect::get(&data, &"mobile".into()).ok())
        .and_then(|mobile| mobile.as_bool())
        .unwrap_or(false);
    let touch =
        || window.match_media("(pointer: coarse) and (hover: none)").ok().flatten().is_some_and(|query| query.matches());
    if mobile || touch() { Device::Phone } else { Device::Laptop }
}

/// Where this browser keeps its device's id.
const DEVICE_KEY: &str = "polybius-device";

/// This browser's device id: made the first time (24 random letters and digits), then kept in its storage. None where
/// storage is refused: the page then names no device.
pub fn device_key() -> Option<String> {
    let storage = web_sys::window()?.local_storage().ok().flatten()?;
    let valid =
        |key: &str| (8..=64).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if let Some(key) = storage.get_item(DEVICE_KEY).ok().flatten().filter(|k| valid(k)) {
        return Some(key);
    }
    const LETTERS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let key: String = (0..24)
        .map(|_| char::from(LETTERS[(js_sys::Math::random() * LETTERS.len() as f64) as usize % LETTERS.len()]))
        .collect();
    storage.set_item(DEVICE_KEY, &key).ok()?;
    Some(key)
}

/// A name for a device, guessed from its browser's user agent and how many touch points it has: `iPhone`, `iPad`,
/// `Android phone`, `Android tablet`, `Chromebook`, `Mac`, `Windows PC`, `Linux PC`, else its kind's.
pub fn guess_name(agent: &str, touch_points: i32, kind: Device) -> String {
    let name = if agent.contains("iPhone") {
        "iPhone"
    } else if agent.contains("iPad") || (agent.contains("Macintosh") && touch_points > 1) {
        // (An iPad asks for the desktop site by default, as a Mac with a touch screen, which no Mac has.)
        "iPad"
    } else if agent.contains("Android") {
        if agent.contains("Mobile") { "Android phone" } else { "Android tablet" }
    } else if agent.contains("CrOS") {
        "Chromebook"
    } else if agent.contains("Macintosh") || agent.contains("Mac OS X") {
        "Mac"
    } else if agent.contains("Windows") {
        "Windows PC"
    } else if agent.contains("Linux") {
        "Linux PC"
    } else {
        kind.label()
    };
    name.to_owned()
}

/// This device's screen as the page measures it: its width and height in points and its pixel ratio (`1470x956@2`),
/// the same whatever the browser, which tells one computer from another of the same system.
fn screen_words(window: &web_sys::Window) -> Option<String> {
    let screen = js_sys::Reflect::get(window, &"screen".into()).ok().filter(wasm_bindgen::JsValue::is_object)?;
    let side = |name: &str| js_sys::Reflect::get(&screen, &name.into()).ok().and_then(|v| v.as_f64());
    let (width, height) = (side("width")?, side("height")?);
    Some(format!("{width:.0}x{height:.0}@{:.2}", window.device_pixel_ratio()))
}

/// Whether the page runs added to the home screen (its own window, without the browser's bars).
pub(crate) fn on_home_screen(window: &web_sys::Window) -> bool {
    let standalone = window.match_media("(display-mode: standalone)").ok().flatten().is_some_and(|query| query.matches());
    // (Safari on an iPhone says so its own way.)
    standalone
        || js_sys::Reflect::get(&window.navigator(), &"standalone".into()).ok().and_then(|v| v.as_bool()).unwrap_or(false)
}

/// What the page says of its device as it connects: its kind, and with its id, a name for it, how it shows Polybius,
/// its screen and whether it runs added to the home screen (so a browser new to Polybius on a known device is known as
/// that device, see the server's `devices`).
fn device_query() -> String {
    let kind = device();
    let mut query = format!("device={}", kind.as_str());
    let Some(window) = web_sys::window() else { return query };
    if let Some(key) = device_key() {
        let navigator = window.navigator();
        let name = guess_name(&navigator.user_agent().unwrap_or_default(), navigator.max_touch_points(), kind);
        let shown = crate::appearance::current();
        let name: String = js_sys::encode_uri_component(&name).into();
        query.push_str(&format!(
            "&id={key}&name={name}&theme={}&mode={}&dark={}",
            shown.theme.id(),
            shown.mode.id(),
            shown.dark
        ));
        if let Some(screen) = screen_words(&window) {
            query.push_str(&format!("&screen={screen}"));
        }
        if on_home_screen(&window) {
            query.push_str("&app=true");
        }
    }
    query
}

fn live_url() -> Option<String> {
    let location = web_sys::window()?.location();
    let scheme = if location.protocol().ok()? == "https:" { "wss" } else { "ws" };
    Some(format!("{scheme}://{}{}", location.host().ok()?, crate::api::ws_path(&format!("/api/live?{}", device_query()))))
}

/// Tells the server how this device shows Polybius now (its theme, its mode, dark or light), over the connection open,
/// if one is (one opening says it anyway).
pub fn say_appearance(appearance: polybius_protocol::Appearance) {
    if let Ok(text) = serde_json::to_string(&polybius_protocol::AppearanceSignal { appearance }) {
        let _ = say(text);
    }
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
    crate::whereabouts::watch();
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
                store.last_contact.set(Some(js_sys::Date::now()));
                delay = 1_000;
                store.reload().await;
                let (mut outgoing, incoming) = socket.split();
                let (sender, said) = unbounded();
                OUTGOING.with(|slot| *slot.borrow_mut() = Some(sender));
                let _ = outgoing.send(Message::Text(visibility().into())).await;
                let _ = outgoing.send(Message::Text(viewing(store))).await;
                // The drafts go again as they are now: the server may have missed changes, or restarted.
                crate::drafts::resend();
                // What is open in the Files, as the person's other devices left it meanwhile (and this one's told).
                crate::open_folders::sync(store);
                // What it knew of calls is told again; a call it was in, it joins again.
                crate::calls::reconnected(store);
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
                    store.last_contact.set(Some(js_sys::Date::now()));
                    store.online.set(false);
                }
            } else if let Err(e) = crate::api::get::<polybius_protocol::User>("/api/session").await
                && e.ends_session()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_is_named_from_its_browser() {
        let name = |agent: &str, touch: i32, kind: Device| guess_name(agent, touch, kind);
        let iphone = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1";
        assert_eq!(name(iphone, 5, Device::Phone), "iPhone");
        // An iPad asking for the desktop site reads as a Mac with touch points.
        let ipad = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Safari/605.1.15";
        assert_eq!(name(ipad, 5, Device::Phone), "iPad");
        assert_eq!(name(ipad, 0, Device::Laptop), "Mac");
        let android =
            "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36";
        assert_eq!(name(android, 5, Device::Phone), "Android phone");
        assert_eq!(name(&android.replace(" Mobile", ""), 5, Device::Phone), "Android tablet");
        let windows =
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
        assert_eq!(name(windows, 0, Device::Laptop), "Windows PC");
        assert_eq!(name("Mozilla/5.0 (X11; CrOS x86_64 14541.0.0) Chrome/131.0.0.0", 0, Device::Laptop), "Chromebook");
        assert_eq!(
            name("Mozilla/5.0 (X11; Linux x86_64; rv:133.0) Gecko/20100101 Firefox/133.0", 0, Device::Laptop),
            "Linux PC"
        );
        // Anything else is named by its kind.
        assert_eq!(name("Something", 0, Device::Desktop), "Desktop");
        assert_eq!(name("", 1, Device::Phone), "Phone");
    }
}
