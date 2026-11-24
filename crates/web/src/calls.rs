//! Calls: a button in a conversation's header calls its people (a direct conversation's other person, or every person
//! of a channel), with sound alone or the camera on, or joins the call under way there. Those called hear it ring on
//! every page they have open, with a card to answer (with sound, or the camera on) or decline; their devices are told
//! by a notification too (the server's `calls.rs`). In a call, a panel shows each page in it (its picture, or its
//! person's when their camera is off), with buttons for the microphone, the camera, a larger view and hanging up.
//!
//! The browser's side (sound, camera, the connections between the pages) is `public/call/call.js`
//! (`window.polybiusCall`); this side says what the person does over the live connection (`CallSignal`) and hands the
//! script what the others' pages say.

use std::collections::HashMap;

use polybius_protocol::{Call, CallAction, CallSignal, ChannelKind, Id};
use sycamore::prelude::*;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::{JsFuture, spawn_local};

use crate::{
    i18n::{plural, tr, trf},
    menu::Choice,
    store::Store,
    ui::{avatar, icon},
};

/// The call this page is in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InCall {
    pub channel_id: Id,
    /// Its leg, once the server let it in (none while it takes the microphone, or joins again after the live
    /// connection dropped).
    pub leg: Option<u64>,
    pub audio: bool,
    pub video: bool,
    /// Shown over the whole window, rather than as a card.
    pub large: bool,
    /// When it began here (milliseconds).
    pub since: f64,
}

/// The page's call script (`window.polybiusCall`), if loaded.
fn script() -> Option<JsValue> {
    let window = web_sys::window()?;
    js_sys::Reflect::get(&window, &JsValue::from_str("polybiusCall")).ok().filter(JsValue::is_object)
}

/// Calls one of the script's functions, with its arguments; what it gives back.
fn run(name: &str, args: &[JsValue]) -> Option<JsValue> {
    let api = script()?;
    let function = js_sys::Reflect::get(&api, &JsValue::from_str(name)).ok()?.dyn_into::<js_sys::Function>().ok()?;
    let args: js_sys::Array = args.iter().collect();
    function.apply(&api, &args).ok()
}

/// Says what the person does about a call.
fn say(call: CallAction) {
    if let Ok(text) = serde_json::to_string(&CallSignal { call }) {
        let _ = crate::live::say(text);
    }
}

fn legs_value(legs: &[u64]) -> JsValue {
    #[allow(clippy::cast_precision_loss)]
    let legs: js_sys::Array = legs.iter().map(|l| JsValue::from_f64(*l as f64)).collect();
    legs.into()
}

/// Calls the conversation's people (or joins its call), with the camera on or not: takes the microphone first. `answer`:
/// joins only (a call one is rung for, which may have ended meanwhile).
pub fn start(store: Store, channel_id: Id, video: bool, answer: bool) {
    if let Some(current) = store.in_call.get_untracked() {
        if current.channel_id == channel_id {
            return;
        }
        hang_up(store);
    }
    listen(store);
    store.in_call.set(Some(InCall { channel_id, leg: None, audio: true, video, large: false, since: js_sys::Date::now() }));
    spawn_local(async move {
        let setup = crate::api::get::<serde_json::Value>("/api/calls/ice").await.unwrap_or_default();
        let setup = js_sys::JSON::parse(&setup.to_string()).unwrap_or(JsValue::NULL);
        let prepared = match run("prepare", &[JsValue::from_bool(video), setup]) {
            Some(promise) => JsFuture::from(js_sys::Promise::from(promise)).await.map_err(|_| ()),
            None => Err(()),
        };
        // (The person may have hung up meanwhile.)
        let still = store.in_call.get_untracked().is_some_and(|c| c.channel_id == channel_id && c.leg.is_none());
        if !still {
            if prepared.is_ok() && store.in_call.get_untracked().is_none() {
                let _ = run("hangUp", &[]);
            }
            return;
        }
        match prepared {
            Ok(camera) => {
                let video = camera.as_bool().unwrap_or(false);
                store.in_call.update(|c| {
                    if let Some(c) = c {
                        c.video = video;
                    }
                });
                say(if answer { CallAction::Join { channel_id, video } } else { CallAction::Start { channel_id, video } });
            }
            Err(()) => {
                store.in_call.set(None);
                store.notice.set(Some(tr("Polybius could not use your microphone: allow it in your browser to call.").into()));
            }
        }
    });
}

/// Leaves the call this page is in.
pub fn hang_up(store: Store) {
    let Some(current) = store.in_call.get_untracked() else { return };
    say(CallAction::Leave { channel_id: current.channel_id });
    let _ = run("hangUp", &[]);
    store.in_call.set(None);
}

fn decline(channel_id: Id) {
    say(CallAction::Decline { channel_id });
}

fn set_audio(store: Store, on: bool) {
    let Some(current) = store.in_call.get_untracked() else { return };
    let _ = run("setAudio", &[JsValue::from_bool(on)]);
    store.in_call.set(Some(InCall { audio: on, ..current }));
    say(CallAction::Media { channel_id: current.channel_id, audio: on, video: current.video });
}

fn set_video(store: Store, on: bool) {
    let Some(current) = store.in_call.get_untracked() else { return };
    spawn_local(async move {
        let done = match run("setVideo", &[JsValue::from_bool(on)]) {
            Some(promise) => JsFuture::from(js_sys::Promise::from(promise)).await.ok().and_then(|v| v.as_bool()),
            None => None,
        };
        let video = done.unwrap_or(false);
        let Some(now) = store.in_call.get_untracked().filter(|c| c.channel_id == current.channel_id) else { return };
        store.in_call.set(Some(InCall { video, ..now }));
        say(CallAction::Media { channel_id: now.channel_id, audio: now.audio, video });
        if on && !video {
            store.notice.set(Some(tr("Polybius could not use your camera.").into()));
        }
    });
}

/// A call began or changed.
pub fn changed(store: Store, call: Call) {
    let channel_id = call.channel_id;
    let legs: Vec<u64> = call.legs.iter().map(|l| l.leg).collect();
    store.calls.update(|calls| {
        calls.insert(channel_id, call);
    });
    let Some(current) = store.in_call.get_untracked().filter(|c| c.channel_id == channel_id) else { return };
    match current.leg {
        Some(leg) if legs.contains(&leg) => {
            let _ = run("legs", &[legs_value(&legs)]);
        }
        // The server lost this page (it restarted, or the connection dropped): it joins again.
        Some(_) => {
            let _ = run("resetPeers", &[]);
            store.in_call.set(Some(InCall { leg: None, ..current }));
            say(CallAction::Join { channel_id, video: current.video });
        }
        None => {}
    }
}

/// A call ended.
pub fn ended(store: Store, channel_id: Id) {
    store.calls.update(|calls| {
        calls.remove(&channel_id);
    });
    if store.in_call.get_untracked().is_some_and(|c| c.channel_id == channel_id) {
        let _ = run("hangUp", &[]);
        store.in_call.set(None);
    }
}

/// The server let this page into a call.
pub fn joined(store: Store, channel_id: Id, leg: u64, others: &[u64]) {
    match store.in_call.get_untracked() {
        Some(current) if current.channel_id == channel_id => {
            store.in_call.set(Some(InCall { leg: Some(leg), ..current }));
            #[allow(clippy::cast_precision_loss)]
            let _ = run("joined", &[JsValue::from_f64(leg as f64), legs_value(others)]);
        }
        // (It hung up meanwhile.)
        _ => say(CallAction::Leave { channel_id }),
    }
}

/// What another page of the call said to this one.
pub fn relayed(store: Store, channel_id: Id, from: u64, data: &str) {
    if store.in_call.get_untracked().is_some_and(|c| c.channel_id == channel_id && c.leg.is_some()) {
        #[allow(clippy::cast_precision_loss)]
        let _ = run("signal", &[JsValue::from_f64(from as f64), JsValue::from_str(data)]);
    }
}

/// The live connection opened again: what the page knew of calls is told again by the server; a page that was in a
/// call joins it again, and lets it go if it ended meanwhile.
pub fn reconnected(store: Store) {
    store.calls.set(HashMap::new());
    let Some(current) = store.in_call.get_untracked() else { return };
    if current.leg.is_none() {
        return;
    }
    let _ = run("resetPeers", &[]);
    store.in_call.set(Some(InCall { leg: None, ..current }));
    say(CallAction::Join { channel_id: current.channel_id, video: current.video });
    spawn_local(async move {
        gloo_timers::future::TimeoutFuture::new(5_000).await;
        let lost = store.in_call.get_untracked().is_some_and(|c| c.channel_id == current.channel_id && c.leg.is_none());
        if lost && store.calls.with_untracked(|calls| !calls.contains_key(&current.channel_id)) {
            let _ = run("hangUp", &[]);
            store.in_call.set(None);
        }
    });
}

/// Hands the script where what it says goes, once for the page's life (as soon as the script is there: the calls'
/// layer asks as it is made, and a call as it begins).
fn listen(store: Store) {
    thread_local!(static LISTENING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    if script().is_none() || LISTENING.with(|l| l.replace(true)) {
        return;
    }
    let on_send = Closure::<dyn FnMut(f64, String)>::new(move |to: f64, data: String| {
        let Some(current) = store.in_call.get_untracked() else { return };
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        say(CallAction::Relay { channel_id: current.channel_id, to: to as u64, data });
    });
    let on_fail = Closure::<dyn FnMut(String)>::new(|reason: String| {
        web_sys::console::warn_1(&JsValue::from_str(&format!("call: {reason}")));
    });
    let _ = run("listen", &[on_send.as_ref().clone(), on_fail.as_ref().clone()]);
    on_send.forget(); // lives as long as the page
    on_fail.forget();
}

/// What a call is said to be: its conversation's name, for a channel; the person, for a direct one.
fn call_title(store: Store, channel_id: Id) -> String {
    store.channel(channel_id).map(|c| store.title(&c)).unwrap_or_default()
}

/// The button in a conversation's header that calls its people, or joins the call under way there: a menu offers the
/// call with sound alone or with the camera on. While this page is in the call, it brings its panel back.
pub fn header_button(store: Store, channel_id: Id, kind: ChannelKind) -> View {
    let open = create_signal(None::<web_sys::Element>);
    let running = create_selector(move || store.calls.with(|calls| calls.get(&channel_id).map(|c| c.legs.len())));
    let mine = create_selector(move || store.in_call.with(|c| c.is_some_and(|c| c.channel_id == channel_id)));
    let list = move || {
        open.get_clone().map_or_else(
            || view! {},
            |button| {
                let joining = running.get_untracked().is_some();
                let choices = vec![
                    Choice::new(false, if joining { tr("Join with sound") } else { tr("Call") }).with_icon("phone"),
                    Choice::new(true, if joining { tr("Join with the camera on") } else { tr("Video call") })
                        .with_icon("videocamera"),
                ];
                crate::menu::anchored(
                    button,
                    tr("Call"),
                    choices,
                    0,
                    move |video| start(store, channel_id, video, false),
                    move || open.set(None),
                )
            },
        )
    };
    let label = move || match (mine.get(), running.get(), kind) {
        (true, _, _) => tr("Show the call").to_owned(),
        (false, Some(_), _) => tr("Join the call").to_owned(),
        (false, None, ChannelKind::Direct) => tr("Call").to_owned(),
        (false, None, _) => tr("Call the channel's people").to_owned(),
    };
    view! {
        button(
            r#type="button",
            class=move || {
                if mine.get() || running.get().is_some() { "btn btn-icon btn-primary h-10 w-10" } else { "btn btn-icon btn-glass h-10 w-10" }
            },
            aria-haspopup="menu",
            aria-label=label,
            title=label,
            on:click=move |e: web_sys::MouseEvent| {
                if mine.get_untracked() {
                    store.in_call.update(|c| {
                        if let Some(c) = c {
                            c.large = true;
                        }
                    });
                    return;
                }
                let Some(button) = e.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) else { return };
                open.set(Some(button));
            },
        ) {
            (move || if running.get().is_some() && !mine.get() { icon("phone-calling", "h-5 w-5") } else { icon("phone", "h-5 w-5") })
        }
        (list)
    }
}

/// One page in the call, as its tile shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Tile {
    /// Its leg; none for this page (shown from its own camera).
    leg: Option<u64>,
    user_id: Id,
}

/// A tile: the page's picture while its camera is on, else its person's, with their name and whether their microphone
/// is off.
fn tile(store: Store, tile: Tile) -> View {
    let node = create_node_ref();
    let shown = create_selector(move || match tile.leg {
        None => store.in_call.with(|c| c.map_or((true, false), |c| (c.audio, c.video))),
        Some(leg) => store.calls.with(|calls| {
            calls.values().flat_map(|c| c.legs.iter()).find(|l| l.leg == leg).map_or((true, false), |l| (l.audio, l.video))
        }),
    });
    #[allow(clippy::cast_precision_loss)]
    let key = move || tile.leg.map_or_else(|| JsValue::from_str("me"), |l| JsValue::from_f64(l as f64));
    on_mount(move || {
        if let Some(element) = node.try_get() {
            let _ = run("attach", &[key(), element.into()]);
        }
    });
    on_cleanup(move || {
        let _ = run("attach", &[key(), JsValue::NULL]);
    });
    let name = store.user(tile.user_id).map(|u| u.display_name).unwrap_or_default();
    let name = if tile.leg.is_none() { tr("You").to_owned() } else { name };
    let mirrored = if tile.leg.is_none() { "call-video mirrored" } else { "call-video" };
    view! {
        div(class="call-tile") {
            video(r#ref=node, class=move || if shown.get().1 { mirrored.to_owned() } else { format!("{mirrored} off") })
            (move || if shown.get().1 { view! {} } else {
                view! { div(class="call-face") { (avatar(store, tile.user_id, "h-16 w-16 text-lg")) } }
            })
            span(class="call-name") {
                (move || if shown.get().0 { view! {} } else { icon("microphone-off", "h-3.5 w-3.5") })
                span(class="truncate") { (name.clone()) }
            }
        }
    }
}

/// How long a call has lasted (`4:05`, `1:02:09`).
pub fn lasted(ms: f64) -> String {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let seconds = (ms.max(0.0) / 1000.0) as u64;
    let (h, m, s) = (seconds / 3600, (seconds / 60) % 60, seconds % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// The call this page is in: its tiles and its buttons, as a card at the window's top right, or over the whole window.
fn panel(store: Store) -> View {
    let now = crate::parties::clock();
    let tiles = create_memo(move || {
        let Some(current) = store.in_call.get() else { return Vec::new() };
        let me = store.me_id();
        let mut tiles = vec![Tile { leg: None, user_id: me }];
        let mine = current.leg;
        store.calls.with(|calls| {
            if let Some(call) = calls.get(&current.channel_id) {
                tiles.extend(
                    call.legs.iter().filter(|l| Some(l.leg) != mine).map(|l| Tile { leg: Some(l.leg), user_id: l.user_id }),
                );
            }
        });
        tiles
    });
    let current = create_selector(move || store.in_call.get());
    let header = move || {
        let Some(call) = current.get() else { return view! {} };
        let title = call_title(store, call.channel_id);
        let others = tiles.with(|t| t.len().saturating_sub(1));
        let waiting = store.calls.with(|calls| calls.get(&call.channel_id).is_some_and(|c| !c.ringing.is_empty()));
        let line = move || match (call.leg, others, waiting) {
            (None, _, _) => tr("Connecting…").to_owned(),
            (Some(_), 0, true) => tr("Ringing…").to_owned(),
            (Some(_), 0, false) => tr("Waiting for others…").to_owned(),
            _ => format!("{} · {}", plural(others + 1, "{n} person", "{n} people"), lasted(now.get() - call.since)),
        };
        view! {
            div(class="call-head") {
                p(class="truncate text-sm font-semibold") { (title) }
                p(class="truncate text-xs text-muted tabular-nums") { (line) }
            }
        }
    };
    let buttons = move || {
        let Some(call) = current.get() else { return view! {} };
        let (audio, video, large) = (call.audio, call.video, call.large);
        view! {
            div(class="call-buttons") {
                button(
                    r#type="button",
                    class=if audio { "btn btn-icon btn-glass h-11 w-11" } else { "btn btn-icon btn-primary h-11 w-11" },
                    aria-label=if audio { tr("Turn the microphone off") } else { tr("Turn the microphone on") },
                    title=if audio { tr("Turn the microphone off") } else { tr("Turn the microphone on") },
                    on:click=move |_| set_audio(store, !audio),
                ) { (icon(if audio { "microphone" } else { "microphone-off" }, "h-5 w-5")) }
                button(
                    r#type="button",
                    class=if video { "btn btn-icon btn-glass h-11 w-11" } else { "btn btn-icon btn-glass h-11 w-11 text-muted" },
                    aria-label=if video { tr("Turn the camera off") } else { tr("Turn the camera on") },
                    title=if video { tr("Turn the camera off") } else { tr("Turn the camera on") },
                    on:click=move |_| set_video(store, !video),
                ) { (icon(if video { "videocamera" } else { "videocamera-off" }, "h-5 w-5")) }
                button(
                    r#type="button",
                    class="btn btn-icon btn-glass h-11 w-11",
                    aria-label=if large { tr("Smaller") } else { tr("Larger") },
                    title=if large { tr("Smaller") } else { tr("Larger") },
                    on:click=move |_| store.in_call.update(|c| {
                        if let Some(c) = c {
                            c.large = !large;
                        }
                    }),
                ) { (icon(if large { "minimize-square" } else { "maximize-square" }, "h-5 w-5")) }
                button(
                    r#type="button",
                    class="btn btn-icon btn-primary destroy h-11 w-11",
                    aria-label=tr("Hang up"),
                    title=tr("Hang up"),
                    on:click=move |_| hang_up(store),
                ) { (icon("end-call", "h-5 w-5")) }
            }
        }
    };
    let class = move || {
        let large = current.get().is_some_and(|c| c.large);
        let count = tiles.with(Vec::len);
        let many = if count > 2 { " many" } else { "" };
        if large { format!("call-panel glass large{many}") } else { format!("call-panel glass{many}") }
    };
    view! {
        (move || if current.get().is_some() {
            view! {
                section(class=class, aria-label=tr("Call")) {
                    (header)
                    div(class="call-tiles") {
                        Keyed(list=tiles, view=move |t| tile(store, t), key=|t| *t)
                    }
                    (buttons)
                }
            }
        } else {
            view! {}
        })
    }
}

/// The calls ringing for this person, not the one this page is in: a card for each, to answer or decline.
fn rings(store: Store) -> View {
    let ringing = create_memo(move || {
        let me = store.me_id();
        let here = store.in_call.with(|c| c.map(|c| c.channel_id));
        let mut calls: Vec<(Id, Id, bool)> = store.calls.with(|calls| {
            calls
                .values()
                .filter(|c| c.ringing.contains(&me) && Some(c.channel_id) != here)
                .map(|c| (c.channel_id, c.started_by, c.legs.first().is_some_and(|l| l.video)))
                .collect()
        });
        calls.sort_unstable();
        calls
    });
    // The page rings while a call rings for it, unless it is in a call already.
    create_effect(move || {
        let ring = ringing.with(|r| !r.is_empty()) && store.in_call.with(Option::is_none);
        let _ = run("ring", &[JsValue::from_bool(ring)]);
    });
    on_cleanup(|| {
        let _ = run("ring", &[JsValue::from_bool(false)]);
    });
    let card = move |(channel_id, caller, video): (Id, Id, bool)| {
        let name = store.user(caller).map(|u| u.display_name).unwrap_or_default();
        let direct = store.channel(channel_id).is_some_and(|c| c.kind == ChannelKind::Direct);
        let line = match (direct, video) {
            (true, true) => tr("Video call").to_owned(),
            (true, false) => tr("Call").to_owned(),
            (false, _) => trf("Call in {channel}", &[("channel", &call_title(store, channel_id))]),
        };
        let label = trf("{name} is calling", &[("name", &name)]);
        view! {
            div(class="call-ring glass", role="alertdialog", aria-label=label) {
                (avatar(store, caller, "h-11 w-11 text-sm"))
                div(class="min-w-0 flex-1") {
                    p(class="truncate text-sm font-semibold") { (name) }
                    p(class="truncate text-xs text-muted") { (line) }
                }
                button(
                    r#type="button",
                    class="btn btn-icon btn-primary destroy h-10 w-10",
                    aria-label=tr("Decline"),
                    title=tr("Decline"),
                    on:click=move |_| decline(channel_id),
                ) { (icon("end-call", "h-5 w-5")) }
                button(
                    r#type="button",
                    class="btn btn-icon btn-primary h-10 w-10",
                    aria-label=tr("Answer with the camera on"),
                    title=tr("Answer with the camera on"),
                    on:click=move |_| start(store, channel_id, true, true),
                ) { (icon("videocamera", "h-5 w-5")) }
                button(
                    r#type="button",
                    class="btn btn-icon btn-primary h-10 w-10",
                    aria-label=tr("Answer"),
                    title=tr("Answer"),
                    on:click=move |_| start(store, channel_id, false, true),
                ) { (icon("phone", "h-5 w-5")) }
            }
        }
    };
    view! {
        div(class="call-rings") {
            Keyed(list=ringing, view=card, key=|r| r.0)
        }
    }
}

/// Everything of calls that floats over the app: the cards of calls ringing, and the panel of the call one is in.
#[component]
pub fn CallLayer() -> View {
    let store = use_context::<Store>();
    listen(store);
    view! {
        (rings(store))
        (panel(store))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_says_how_long_it_lasted() {
        assert_eq!(lasted(0.0), "0:00");
        assert_eq!(lasted(65_400.0), "1:05");
        assert_eq!(lasted(3_729_000.0), "1:02:09");
        assert_eq!(lasted(-5.0), "0:00");
    }
}
