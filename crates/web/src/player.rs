//! The voice messages' one player, above every view: a voice message playing goes on while the person opens another
//! conversation, Files or the settings, and starting another stops it. Meanwhile the sidebar entry of the conversation
//! it comes from shows a small playing mark beside its name (a party's, for a direct conversation; a channel's; one's
//! own, for notes to self), which stops it there, without opening the conversation; its picture is never covered.
//!
//! Each voice message remembers, for its listener alone, where they stopped (`voice_positions` on the server): saved
//! when it is paused or stopped, every few seconds while it plays, when the knob is dragged, and as the page is hidden
//! or goes, each time in a request that outlives the page (`place_request`); read again with its conversation's as it
//! shows. Played to its end, it starts over.
//!
//! A voice message shown is fetched at once, before anyone presses play (`preload`), and decoded ahead
//! (`public/audio/voice.js`'s `prepare`): play then starts at once, without waiting for the network.
//!
//! What plays it is `public/audio/voice.js`: an object that behaves as an audio element (`Voice`), but plays the
//! decoded sound itself through Web Audio, stretched as it goes (`public/audio/stretch.js`, WSOLA, its pitch kept).
//! A speed, a pause or a place takes effect within milliseconds, from exactly where the sound is, with no gap, no
//! click and no jump back: nothing is reloaded or swapped. Where the browser cannot (no AudioWorklet, a file it
//! cannot decode), an audio element plays it behind the same object, at the browser's own rate.

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet, VecDeque},
};

use gloo_timers::callback::Timeout;
use polybius_protocol::{Id, VOICE_SPEEDS, VoicePosition};
use sycamore::prelude::*;
use wasm_bindgen::{JsCast, JsValue, closure::Closure, prelude::wasm_bindgen};
use wasm_bindgen_futures::{JsFuture, spawn_local};

use crate::{
    api,
    i18n::{tr, trf},
    store::{Phase, Store},
    ui::icon,
};

/// How often the place of what plays is saved while it plays (milliseconds).
const SAVE_EVERY_MS: f64 = 10_000.0;
/// How long a place set with the knob waits before it is saved (a drag sets many), in milliseconds.
const SAVE_AFTER_MS: u32 = 800;
/// How long the places of a conversation stay fresh once read: shown again later, they are read again (milliseconds).
const FRESH_MS: f64 = 5_000.0;
/// Within this many seconds of its end, a voice message starts over instead.
const NEAR_END: f64 = 0.25;
/// How many voice messages are kept here, fetched ahead (the latest shown).
const KEPT_FILES: usize = 40;
/// How many are fetched at once.
const FETCHING_AT_ONCE: usize = 2;

/// The voice message the player holds: its attachment, its conversation, and who sent it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Loaded {
    pub attachment: Id,
    pub channel: Id,
    pub author: Id,
}

/// The player's state, shared through the context (`App`), alive as long as the page.
#[derive(Clone, Copy)]
pub struct Player {
    /// The voice message playing, or paused where it was; none once stopped, or played to its end.
    pub loaded: Signal<Option<Loaded>>,
    pub playing: Signal<bool>,
    /// Where it is, in seconds.
    pub position: Signal<f64>,
    /// Its length as the browser reads it, in seconds (0 until known: a recording often tells none until played).
    pub duration: Signal<f64>,
    /// Its speed, as an index into `VOICE_SPEEDS`.
    pub speed: Signal<usize>,
    /// Where the person stopped in each voice message known here, in seconds (none: at its start).
    places: Signal<HashMap<Id, f64>>,
}

#[wasm_bindgen]
extern "C" {
    /// The page's voice player (`public/audio/voice.js`): an audio element's own properties, methods and events, so
    /// that an audio element stands in for it where the script is missing.
    #[wasm_bindgen(extends = web_sys::EventTarget)]
    #[derive(Clone)]
    type Voice;
    #[wasm_bindgen(method, getter)]
    fn src(this: &Voice) -> String;
    #[wasm_bindgen(method, setter)]
    fn set_src(this: &Voice, src: &str);
    #[wasm_bindgen(method, getter, js_name = currentTime)]
    fn current_time(this: &Voice) -> f64;
    #[wasm_bindgen(method, setter, js_name = currentTime)]
    fn set_current_time(this: &Voice, seconds: f64);
    #[wasm_bindgen(method, getter)]
    fn duration(this: &Voice) -> f64;
    #[wasm_bindgen(method, getter)]
    fn paused(this: &Voice) -> bool;
    #[wasm_bindgen(method, getter)]
    fn ended(this: &Voice) -> bool;
    #[wasm_bindgen(method, setter, js_name = playbackRate)]
    fn set_playback_rate(this: &Voice, rate: f64);
    #[wasm_bindgen(method, setter, js_name = defaultPlaybackRate)]
    fn set_default_playback_rate(this: &Voice, rate: f64);
    #[wasm_bindgen(method, catch)]
    fn play(this: &Voice) -> Result<js_sys::Promise, JsValue>;
    #[wasm_bindgen(method)]
    fn pause(this: &Voice);
}

/// The page's voice player (`window.polybiusVoice.create()`), else an audio element.
fn make_voice() -> Option<Voice> {
    let window = web_sys::window()?;
    let made = js_sys::Reflect::get(&window, &JsValue::from_str("polybiusVoice"))
        .ok()
        .filter(JsValue::is_object)
        .and_then(|api| js_sys::Reflect::get(&api, &JsValue::from_str("create")).ok())
        .and_then(|create| create.dyn_into::<js_sys::Function>().ok())
        .and_then(|create| create.call0(&JsValue::NULL).ok())
        .filter(JsValue::is_object);
    if let Some(voice) = made {
        return Some(voice.unchecked_into());
    }
    let audio = web_sys::HtmlAudioElement::new().ok()?;
    audio.set_preload("auto");
    Some(JsValue::from(audio).unchecked_into())
}

/// Decodes a voice message's file ahead (`window.polybiusVoice.prepare`), so that it plays at once.
/// Skipped while the microphone is open so iOS Safari's AudioContext is never touched during recording.
fn prepare(url: &str) {
    if MICROPHONE.get() {
        return;
    }
    let Some(window) = web_sys::window() else { return };
    if let Some(prepare) = js_sys::Reflect::get(&window, &JsValue::from_str("polybiusVoice"))
        .ok()
        .filter(JsValue::is_object)
        .and_then(|api| js_sys::Reflect::get(&api, &JsValue::from_str("prepare")).ok())
        .and_then(|prepare| prepare.dyn_into::<js_sys::Function>().ok())
    {
        let _ = prepare.call1(&JsValue::NULL, &JsValue::from_str(url));
    }
}

/// Tells `voice.js` whether a voice recording holds the microphone, so it neither suspends its AudioContext nor
/// decodes files while iOS Safari is capturing audio.
fn voice_recording(open: bool) {
    let Some(window) = web_sys::window() else { return };
    if let Some(set) = js_sys::Reflect::get(&window, &JsValue::from_str("polybiusVoice"))
        .ok()
        .filter(JsValue::is_object)
        .and_then(|api| js_sys::Reflect::get(&api, &JsValue::from_str("setRecording")).ok())
        .and_then(|f| f.dyn_into::<js_sys::Function>().ok())
    {
        let _ = set.call1(&JsValue::NULL, &JsValue::from_bool(open));
    }
}

/// The page's one voice player, and what it needs to remember between its events.
struct Engine {
    audio: Voice,
    /// Where the voice message just loaded starts, once the browser can seek in it.
    start_at: Option<f64>,
    /// When the place of what plays was last saved, by the page's clock.
    saved_at: f64,
}

/// The voice messages fetched ahead: each one's file, here (an object URL), the latest shown last.
#[derive(Default)]
struct Preloaded {
    files: VecDeque<(Id, String)>,
    /// Those waiting to be fetched, and those on their way.
    waiting: VecDeque<Id>,
    fetching: Vec<Id>,
}

thread_local! {
    static ENGINE: RefCell<Option<Engine>> = const { RefCell::new(None) };
    /// When each place last changed on this page: a place read from the server before that is not taken.
    static CHANGED: RefCell<HashMap<Id, f64>> = RefCell::new(HashMap::new());
    /// The voice messages shown now: their conversation, and how many views show them.
    static SHOWN: RefCell<HashMap<Id, (Id, u32)>> = RefCell::new(HashMap::new());
    /// When each conversation's places were last read.
    static READ_AT: RefCell<HashMap<Id, f64>> = RefCell::new(HashMap::new());
    /// The places set with the knob, each waiting a moment before it is saved.
    static WAITING: RefCell<HashMap<Id, (i64, Timeout)>> = RefCell::new(HashMap::new());
    /// The places to save, one request at a time so they reach the server in order; and whether one is on its way.
    static QUEUE: RefCell<VecDeque<(Id, i64)>> = const { RefCell::new(VecDeque::new()) };
    static SAVING: Cell<bool> = const { Cell::new(false) };
    /// Whether the microphone is open (a recording asked for or under way): the audio session then stays one that
    /// records (`microphone`).
    static MICROPHONE: Cell<bool> = const { Cell::new(false) };
    static PRELOADED: RefCell<Preloaded> = RefCell::new(Preloaded::default());
    /// The page's player, for the voice messages' elements drawn as HTML (`attachments::voice_chip_html`), which show
    /// what it holds as they are drawn.
    static PLAYER: Cell<Option<Player>> = const { Cell::new(None) };
    /// The speed chosen for each voice message not playing, by its element's speed button (an index into
    /// `VOICE_SPEEDS`): it plays at that speed once started.
    static CHOSEN: RefCell<HashMap<Id, usize>> = RefCell::new(HashMap::new());
    /// A voice message's bars being dragged: its element, its bars, and the pointer dragging them.
    static DRAG: RefCell<Option<(web_sys::HtmlElement, web_sys::Element, i32)>> = const { RefCell::new(None) };
}

/// How a voice message's element shows as it is drawn: whether it plays, where it is (in seconds: where it plays, if
/// the player holds it; else where its person stopped), and its speed (an index into `VOICE_SPEEDS`).
pub fn state_for(attachment: Id) -> (bool, f64, usize) {
    let Some(player) = PLAYER.get() else { return (false, 0.0, 0) };
    let speed = player.speed_for(attachment);
    if player.holds_untracked(attachment) {
        (player.playing.get_untracked(), player.position.get_untracked(), speed)
    } else {
        (false, player.places.with_untracked(|p| p.get(&attachment).copied().unwrap_or(0.0)), speed)
    }
}

/// The file of a voice message fetched ahead, if it is here.
fn preloaded(attachment: Id) -> Option<String> {
    PRELOADED.with_borrow(|p| p.files.iter().find(|(id, _)| *id == attachment).map(|(_, url)| url.clone()))
}

/// Fetches a voice message's file ahead, unless it is here or on its way; the oldest kept goes past `KEPT_FILES`.
fn preload(attachment: Id) {
    let known = PRELOADED.with_borrow_mut(|p| {
        if let Some(index) = p.files.iter().position(|(id, _)| *id == attachment) {
            // (Shown again: it is kept the longest.)
            if let Some(entry) = p.files.remove(index) {
                p.files.push_back(entry);
            }
            return true;
        }
        if p.waiting.contains(&attachment) || p.fetching.contains(&attachment) {
            return true;
        }
        p.waiting.push_back(attachment);
        false
    });
    if !known {
        fetch_next();
    }
}

/// Starts the next fetches waiting, `FETCHING_AT_ONCE` at most.
fn fetch_next() {
    while let Some(attachment) = PRELOADED.with_borrow_mut(|p| {
        if p.fetching.len() >= FETCHING_AT_ONCE {
            return None;
        }
        let next = p.waiting.pop_front()?;
        p.fetching.push(next);
        Some(next)
    }) {
        spawn_local(async move {
            let url = fetch_file(attachment).await;
            PRELOADED.with_borrow_mut(|p| {
                p.fetching.retain(|id| *id != attachment);
                if let Some(url) = url {
                    // (Decoded ahead too, so that it plays at once.)
                    prepare(&url);
                    p.files.push_back((attachment, url));
                    while p.files.len() > KEPT_FILES {
                        // (One still the audio's source is let go of without being revoked: the audio may need it.)
                        if let Some((_, old)) = p.files.pop_front()
                            && audio().is_none_or(|a| a.src() != old)
                        {
                            let _ = web_sys::Url::revoke_object_url(&old);
                        }
                    }
                }
            });
            fetch_next();
        });
    }
}

/// A voice message's file, fetched whole and kept here as an object URL (none if it could not be).
async fn fetch_file(attachment: Id) -> Option<String> {
    let window = web_sys::window()?;
    let path = crate::api::ws_path(&format!("/api/files/{attachment}"));
    let response: web_sys::Response = JsFuture::from(window.fetch_with_str(&path)).await.ok()?.dyn_into().ok()?;
    if !response.ok() {
        return None;
    }
    let blob: web_sys::Blob = JsFuture::from(response.blob().ok()?).await.ok()?.dyn_into().ok()?;
    web_sys::Url::create_object_url_with_blob(&blob).ok()
}

/// Sets the page's audio session (`navigator.audioSession`, Safari's): `playback` while a voice message plays, so it
/// is heard with the ringer silenced too; `play-and-record` while the microphone is open, since a `playback` session
/// refuses it (on an iPhone, recording after a voice message played failed until the app was reopened); `auto` after.
fn audio_session(kind: &str) {
    if let Some(navigator) = web_sys::window().map(|w| w.navigator())
        && let Ok(session) = js_sys::Reflect::get(&navigator, &JsValue::from_str("audioSession"))
        && session.is_object()
    {
        let _ = js_sys::Reflect::set(&session, &JsValue::from_str("type"), &JsValue::from_str(kind));
    }
}

/// The microphone opens (before it is asked for) or closes (the recording ended, or never started). Opening it tells
/// `voice.js` first (cancelling its 15 s AudioContext sleep timer and deferring decodes), pauses what plays (it would
/// be recorded too), and makes the audio session one that records.
pub(crate) fn microphone(open: bool) {
    if MICROPHONE.replace(open) == open {
        return;
    }
    if open {
        voice_recording(true);
        if let Some(audio) = audio() {
            audio.pause();
        }
        audio_session("play-and-record");
    } else {
        audio_session("auto");
        voice_recording(false);
    }
}

/// The speed the voice player plays at: it takes effect at once, from where the sound is.
fn set_rate(rate: f64) {
    if let Some(audio) = audio() {
        // (A file loaded anew starts at the default rate: both are set.)
        audio.set_default_playback_rate(rate);
        audio.set_playback_rate(rate);
    }
}

/// A voice message's file: fetched ahead if it is here (it starts at once), else from the server.
fn file_source(attachment: Id) -> String {
    preloaded(attachment).unwrap_or_else(|| crate::api::ws_path(&format!("/api/files/{attachment}")))
}

fn audio() -> Option<Voice> {
    ENGINE.with_borrow(|engine| engine.as_ref().map(|e| e.audio.clone()))
}

fn now() -> f64 {
    js_sys::Date::now()
}

/// A place in seconds, as the server keeps it (whole milliseconds, never before the start).
#[allow(clippy::cast_possible_truncation)]
fn to_ms(seconds: f64) -> i64 {
    if seconds.is_finite() && seconds > 0.0 { (seconds * 1000.0).round() as i64 } else { 0 }
}

/// A request that keeps a place on the server and outlives the page (`keepalive`): a place asked to be kept just
/// before the page goes (reloaded, closed, ended by a phone in the background) is never cut off with it. A request
/// cut off all the same, as a browser may, is no error of the app's: WebKit took one a reload cancelled for a crash.
/// Its answer, or its failure, is awaited by who sends it.
fn place_request(attachment: Id, ms: i64) -> Option<js_sys::Promise> {
    let form = VoicePosition { attachment_id: Some(attachment), position_ms: ms };
    let (window, body, headers) = (web_sys::window()?, serde_json::to_string(&form).ok()?, web_sys::Headers::new().ok()?);
    let _ = headers.set("content-type", "application/json");
    let _ = headers.set(api::FROM_POLYBIUS.0, api::FROM_POLYBIUS.1);
    if let Some(key) = crate::live::device_key() {
        let _ = headers.set(polybius_protocol::DEVICE_HEADER, &key);
    }
    let init = web_sys::RequestInit::new();
    init.set_method("PUT");
    // (web-sys has no setter for it: RequestInit is a plain object.)
    let _ = js_sys::Reflect::set(&init, &JsValue::from_str("keepalive"), &JsValue::TRUE);
    init.set_headers(&headers);
    init.set_body(&JsValue::from_str(&body));
    Some(window.fetch_with_str_and_init(&api::ws_path(&format!("/api/attachments/{attachment}/position")), &init))
}

/// Saves a place, after those asked before it (one asked again before its turn goes once, as last asked).
fn save(attachment: Id, ms: i64) {
    WAITING.with_borrow_mut(|w| w.remove(&attachment));
    QUEUE.with_borrow_mut(|queue| {
        queue.retain(|(id, _)| *id != attachment);
        queue.push_back((attachment, ms));
    });
    if SAVING.replace(true) {
        return;
    }
    spawn_local(async {
        while let Some((attachment, ms)) = QUEUE.with_borrow_mut(VecDeque::pop_front) {
            // (A message deleted meanwhile, or the server out of reach: the place is simply not kept.)
            if let Some(request) = place_request(attachment, ms) {
                let _ = JsFuture::from(request).await;
            }
        }
        SAVING.set(false);
    });
}

/// Saves a place as the page goes, at once, beside any still on their way (the page will not wait for them).
fn save_as_page_goes(attachment: Id, ms: i64) {
    if let Some(request) = place_request(attachment, ms) {
        spawn_local(async move {
            let _ = JsFuture::from(request).await;
        });
    }
}

/// Listens to one of the voice player's events for the page's life.
fn listen(audio: &Voice, event: &str, handler: impl FnMut() + 'static) {
    let closure = Closure::<dyn FnMut()>::new(handler);
    let _ = audio.add_event_listener_with_callback(event, closure.as_ref().unchecked_ref());
    closure.forget(); // lives as long as the page
}

/// A message was deleted in a conversation (its attachments, as far as this page knew them): if the voice message the
/// player holds was in it, it stops at once (nothing left to hear, and no place to keep). Held from a conversation
/// whose messages this page does not hold, the server says whether it is still there.
pub fn message_gone(channel: Id, attachments: &[Id]) {
    let Some(player) = PLAYER.get() else { return };
    let Some(loaded) = player.loaded.get_untracked() else { return };
    if attachments.contains(&loaded.attachment) {
        player.let_go(loaded.attachment);
        return;
    }
    if loaded.channel != channel {
        return;
    }
    spawn_local(async move {
        let asked = api::get::<polybius_protocol::Attachment>(&format!("/api/attachments/{}", loaded.attachment)).await;
        if asked.is_err_and(|e| e.status == 404) {
            player.let_go(loaded.attachment);
        }
    });
}

impl Player {
    /// The player, with its audio element (once, at the app's start).
    pub fn new(store: Store) -> Self {
        let player = Self {
            loaded: create_signal(None),
            playing: create_signal(false),
            position: create_signal(0.0),
            duration: create_signal(0.0),
            speed: create_signal(0),
            places: create_signal(HashMap::new()),
        };
        if let Some(audio) = make_voice() {
            player.wire(store, &audio);
            ENGINE.with_borrow_mut(|engine| {
                *engine = Some(Engine { audio, start_at: None, saved_at: 0.0 });
            });
        }
        // Signed out, or its conversation gone (left, archived, deleted): what played from it stops.
        create_effect(move || {
            let ready = store.phase.get() == Phase::Ready;
            let channel = player.loaded.with(|l| l.map(|l| l.channel));
            let gone = channel.is_some_and(|id| store.channels.with(|cs| !cs.iter().any(|c| c.id == id)));
            if channel.is_some() && (!ready || gone) {
                player.stop();
            }
        });
        player.watch_page();
        PLAYER.set(Some(player));
        player
    }

    /// What the audio element says, kept in the player's state.
    fn wire(self, store: Store, audio: &Voice) {
        let element = audio.clone();
        listen(audio, "play", move || {
            if self.loaded.with_untracked(Option::is_some) {
                self.playing.set(true);
            }
        });
        let element_paused = element.clone();
        listen(audio, "pause", move || {
            let element = &element_paused;
            // (A pause left over from a voice message already replaced, or the end, which says it itself.)
            let Some(loaded) = self.loaded.get_untracked() else { return };
            if !element.paused() || element.ended() {
                return;
            }
            self.playing.set(false);
            self.keep(loaded.attachment, element.current_time());
        });
        listen(audio, "ended", move || {
            let Some(loaded) = self.loaded.get_untracked() else { return };
            // Played to its end: it stops, and starts over next time.
            self.playing.set(false);
            self.position.set(0.0);
            self.loaded.set(None);
            self.keep(loaded.attachment, 0.0);
        });
        let element_time = element.clone();
        listen(audio, "timeupdate", move || {
            let Some(loaded) = self.loaded.get_untracked() else { return };
            let at = element_time.current_time();
            self.position.set(at);
            // While it plays, its place is saved every few seconds (not on every tick).
            let due = ENGINE.with_borrow_mut(|engine| {
                let engine = engine.as_mut()?;
                (now() - engine.saved_at >= SAVE_EVERY_MS).then(|| engine.saved_at = now())
            });
            if due.is_some() && !element_time.paused() {
                self.set_place(loaded.attachment, at);
                save(loaded.attachment, to_ms(at));
            }
        });
        let element_length = element.clone();
        let take_length = move || {
            let length = element_length.duration();
            if self.loaded.with_untracked(Option::is_some) && length.is_finite() && length > 0.0 {
                self.duration.set(length);
            }
        };
        listen(audio, "durationchange", take_length.clone());
        let element_ready = element.clone();
        listen(audio, "loadedmetadata", move || {
            take_length();
            // Where it starts, now that the browser can seek in it (an early seek may have been ignored).
            let start = ENGINE.with_borrow_mut(|engine| engine.as_mut().and_then(|e| e.start_at.take()));
            if let Some(at) = start.filter(|at| *at > 0.0)
                && (element_ready.current_time() - at).abs() > NEAR_END
            {
                element_ready.set_current_time(at);
            }
        });
        listen(audio, "error", move || {
            if self.loaded.with_untracked(Option::is_some) {
                self.loaded.set(None);
                self.playing.set(false);
                store.notice.set(Some(tr("The voice message could not be played. Try again.").into()));
            }
        });
    }

    /// When the page is hidden, the place of what plays is saved (a phone may end the page in the background); when it
    /// goes, it is saved again at once, with the places set with the knob not saved yet, beside any save still on its
    /// way (every one outlives the page: `place_request`). Back in
    /// front, the places of the voice messages shown are read again (they may have moved on another device).
    fn watch_page(self) {
        let Some(window) = web_sys::window() else { return };
        let on_change = Closure::<dyn FnMut()>::new(move || {
            let hidden = web_sys::window().and_then(|w| w.document()).is_none_or(|d| d.hidden());
            if hidden {
                if let (Some(loaded), Some(audio)) = (self.loaded.get_untracked(), audio()) {
                    self.keep(loaded.attachment, audio.current_time());
                }
                for (attachment, ms) in WAITING.with_borrow_mut(|w| w.drain().map(|(id, (ms, _))| (id, ms)).collect::<Vec<_>>())
                {
                    save(attachment, ms);
                }
            } else {
                let channels: HashSet<Id> = SHOWN.with_borrow(|s| s.values().map(|(channel, _)| *channel).collect());
                for channel in channels {
                    self.read_places(channel, true);
                }
            }
        });
        let on_leave = Closure::<dyn FnMut()>::new(move || {
            if let (Some(loaded), Some(audio)) = (self.loaded.get_untracked(), audio()) {
                save_as_page_goes(loaded.attachment, to_ms(audio.current_time()));
            }
            for (attachment, ms) in WAITING.with_borrow_mut(|w| w.drain().map(|(id, (ms, _))| (id, ms)).collect::<Vec<_>>()) {
                save_as_page_goes(attachment, ms);
            }
        });
        if let Some(document) = window.document() {
            let _ = document.add_event_listener_with_callback("visibilitychange", on_change.as_ref().unchecked_ref());
        }
        let _ = window.add_event_listener_with_callback("pagehide", on_leave.as_ref().unchecked_ref());
        // (They live as long as the page.)
        on_change.forget();
        on_leave.forget();
    }

    /// Whether the player holds this voice message (playing or paused).
    pub fn holds(self, attachment: Id) -> bool {
        self.loaded.with(|l| l.is_some_and(|l| l.attachment == attachment))
    }

    /// Notes a place here (the start forgets it), and that it changed now.
    fn set_place(self, attachment: Id, seconds: f64) {
        CHANGED.with_borrow_mut(|c| c.insert(attachment, now()));
        let ms = to_ms(seconds);
        self.places.update(|places| {
            if ms == 0 {
                places.remove(&attachment);
            } else {
                #[allow(clippy::cast_precision_loss)]
                places.insert(attachment, ms as f64 / 1000.0);
            }
        });
    }

    /// Keeps a place, here and on the server, now.
    fn keep(self, attachment: Id, seconds: f64) {
        self.set_place(attachment, seconds);
        save(attachment, to_ms(seconds));
    }

    /// Plays a voice message (its attachment, its conversation, its sender, its length as recorded, in seconds) at a
    /// speed (an index into `VOICE_SPEEDS`): from where the person stopped, or on from where it was paused. Whatever
    /// played before stops where it was, its place kept. (Called from a press: browsers play only then.)
    pub fn play(self, voice: Loaded, recorded: f64, speed: usize) {
        let Some(audio) = audio() else { return };
        if !self.holds_untracked(voice.attachment) {
            if let Some(before) = self.loaded.get_untracked() {
                self.keep(before.attachment, audio.current_time());
            }
            let place = self.places.with_untracked(|p| p.get(&voice.attachment).copied().unwrap_or(0.0));
            let from = if recorded > 0.0 && place >= recorded - NEAR_END { 0.0 } else { place };
            // (Loading another file stops the one before without a pause of its own.)
            self.loaded.set(Some(voice));
            self.playing.set(false);
            self.position.set(from);
            self.duration.set(0.0);
            ENGINE.with_borrow_mut(|engine| {
                if let Some(engine) = engine.as_mut() {
                    engine.start_at = Some(from);
                }
            });
            audio.set_src(&file_source(voice.attachment));
            if from > 0.0 {
                audio.set_current_time(from);
            }
        }
        ENGINE.with_borrow_mut(|engine| {
            if let Some(engine) = engine.as_mut() {
                engine.saved_at = now();
            }
        });
        self.set_speed(speed);
        if !MICROPHONE.get() {
            audio_session("playback");
        }
        if let Ok(promise) = audio.play() {
            spawn_local(async move {
                // Refused (no press to allow it), or cut short by another file: it is not playing.
                if JsFuture::from(promise).await.is_err() && audio.paused() {
                    self.playing.set(false);
                }
            });
        }
    }

    /// Plays a voice message, or pauses it if it plays (a pill's press: in a message's text, or in the message box).
    /// `recorded`: its length as recorded, in milliseconds.
    pub fn toggle(self, voice: Loaded, recorded: i64) {
        if self.holds_untracked(voice.attachment) && self.playing.get_untracked() {
            self.pause();
        } else {
            #[allow(clippy::cast_precision_loss)]
            self.play(voice, recorded as f64 / 1000.0, self.speed_for(voice.attachment));
        }
    }

    fn holds_untracked(self, attachment: Id) -> bool {
        self.loaded.with_untracked(|l| l.is_some_and(|l| l.attachment == attachment))
    }

    /// A voice message's speed: the player's if it holds that one, else the one chosen for it (1× until one is).
    pub fn speed_for(self, attachment: Id) -> usize {
        if self.holds_untracked(attachment) {
            self.speed.get_untracked()
        } else {
            CHOSEN.with_borrow(|c| c.get(&attachment).copied().unwrap_or(0))
        }
    }

    /// The next speed for a voice message (its element's speed button: 1× after the fastest), at once if it is the one
    /// the player holds; else it starts at that speed. Answers the speed chosen.
    pub fn next_speed(self, attachment: Id) -> usize {
        let next = (self.speed_for(attachment) + 1) % VOICE_SPEEDS.len();
        CHOSEN.with_borrow_mut(|c| c.insert(attachment, next));
        if self.holds_untracked(attachment) {
            self.set_speed(next);
        }
        next
    }

    /// Changes the speed of what the player holds, at once: the sound goes on from exactly where it is, faster or
    /// slower, its pitch kept (`public/audio/voice.js`).
    pub fn set_speed(self, speed: usize) {
        let speed = speed.min(VOICE_SPEEDS.len() - 1);
        self.speed.set(speed);
        set_rate(VOICE_SPEEDS[speed]);
        let Some(loaded) = self.loaded.get_untracked() else { return };
        // (Kept for it: stopped, its element still says its speed, and it starts at it again.)
        CHOSEN.with_borrow_mut(|c| c.insert(loaded.attachment, speed));
    }

    /// Stops the voice message `attachment` if the player holds it, keeping no place: it is gone.
    pub fn let_go(self, attachment: Id) {
        if !self.holds_untracked(attachment) {
            return;
        }
        self.loaded.set(None);
        self.playing.set(false);
        if let Some(audio) = audio() {
            audio.pause();
        }
    }

    /// Pauses what plays, its place kept (its `pause` event keeps it).
    pub fn pause(self) {
        if let Some(audio) = audio() {
            audio.pause();
        }
    }

    /// Stops what plays (or is paused), its place kept: the player holds nothing until another voice message plays.
    pub fn stop(self) {
        let Some(loaded) = self.loaded.get_untracked() else { return };
        let at = audio().map_or(0.0, |a| a.current_time());
        self.loaded.set(None);
        self.playing.set(false);
        if let Some(audio) = audio() {
            audio.pause();
        }
        self.keep(loaded.attachment, at);
    }

    /// Moves to a place in a voice message: where it plays, if the player holds it; else where it will start. Saved
    /// a moment later (the knob's drag moves it often), unless it plays (saved as it goes).
    pub fn seek(self, attachment: Id, seconds: f64) {
        let held = self.holds_untracked(attachment);
        if held && let Some(audio) = audio() {
            audio.set_current_time(seconds);
            self.position.set(seconds);
            if !audio.paused() {
                return;
            }
        }
        self.set_place(attachment, seconds);
        let ms = to_ms(seconds);
        let timeout = Timeout::new(SAVE_AFTER_MS, move || save(attachment, ms));
        WAITING.with_borrow_mut(|w| w.insert(attachment, (ms, timeout)));
    }

    /// A voice message shows, in a conversation: its file is fetched ahead (`preload`), and its place is read with the
    /// conversation's (unless they were read a moment ago), and again whenever the page comes back in front while it
    /// shows.
    pub fn shown(self, attachment: Id, channel: Id) {
        SHOWN.with_borrow_mut(|shown| shown.entry(attachment).or_insert((channel, 0)).1 += 1);
        preload(attachment);
        self.read_places(channel, false);
        on_cleanup(move || {
            SHOWN.with_borrow_mut(|shown| {
                if let Some(entry) = shown.get_mut(&attachment) {
                    entry.1 = entry.1.saturating_sub(1);
                    if entry.1 == 0 {
                        shown.remove(&attachment);
                    }
                }
            });
        });
    }

    /// Reads where the person stopped in a conversation's voice messages (`again`: even if read a moment ago). A place
    /// changed here since the reading began, and the one the player holds, stay as they are.
    fn read_places(self, channel: Id, again: bool) {
        let asked = now();
        let fresh = READ_AT.with_borrow(|r| r.get(&channel).is_some_and(|at| asked - at < FRESH_MS));
        if fresh && !again {
            return;
        }
        READ_AT.with_borrow_mut(|r| r.insert(channel, asked));
        spawn_local(async move {
            let Ok(list) = api::get::<Vec<VoicePosition>>(&format!("/api/channels/{channel}/voice-positions")).await else {
                // (Read again next time.)
                READ_AT.with_borrow_mut(|r| r.remove(&channel));
                return;
            };
            #[allow(clippy::cast_precision_loss)]
            let mut found: HashMap<Id, Option<f64>> = list
                .iter()
                .filter_map(|p| Some((p.attachment_id?, Some(p.position_ms as f64 / 1000.0))))
                .collect();
            // Those shown here that the server does not list are at their start.
            SHOWN.with_borrow(|shown| {
                for (attachment, (at, _)) in shown {
                    if *at == channel {
                        found.entry(*attachment).or_insert(None);
                    }
                }
            });
            let held = self.loaded.with_untracked(|l| l.map(|l| l.attachment));
            CHANGED.with_borrow(|changed| {
                found.retain(|id, _| Some(*id) != held && changed.get(id).is_none_or(|at| *at < asked));
            });
            if found.is_empty() {
                return;
            }
            self.places.update(|places| {
                for (id, place) in found {
                    match place {
                        Some(at) => places.insert(id, at),
                        None => places.remove(&id),
                    };
                }
            });
        });
    }
}

/// What a sidebar entry shows while a voice message from its conversation (its id read by `channel`) plays, on one look
/// at the player: the keyboard's stop, a sibling before the entry's row (`stop_button`), and whose message plays from
/// there, for the mark beside its name (`playing_mark`, drawn wherever its row draws the name).
pub fn playing_controls(store: Store, channel: impl Fn() -> Option<Id> + 'static) -> (View, ReadSignal<Option<Id>>) {
    let player = use_context::<Player>();
    let from = playing_from(player, channel);
    (stop_button(store, player, from), from)
}

/// Which voice message plays from a conversation now: its sender, while one does (the conversation's id read by
/// `channel`, none for an entry with no conversation yet).
fn playing_from(player: Player, channel: impl Fn() -> Option<Id> + 'static) -> ReadSignal<Option<Id>> {
    create_selector(move || {
        let here = channel()?;
        if !player.playing.get() {
            return None;
        }
        player.loaded.with(|l| l.filter(|l| l.channel == here).map(|l| l.author))
    })
}

/// The mark beside a sidebar entry's name while a voice message from its conversation plays, as light as a recording's
/// red dot (`attachments::recording_mark`): the recording's sound bars, small, in the accent (`ui::sound_bars`), which
/// turn into a stop square under the pointer (on a touch screen, a stop square beating softly, as the red dot does). A
/// press on it stops the message without opening the conversation (`mark_press`, in the entry's own press); the
/// picture is never covered. For the keyboard and screen readers, `stop_button` beside the entry says and does the
/// same; for the pointer, its tip says what a press does.
///
/// Every entry has one, so a hidden mark holds next to nothing: its bars and its square are drawn only while it shows,
/// and while it fades out (`ui::linger`, for its own fade), so that none of them costs the page a frame or a style while
/// nothing plays. The mark itself keeps a layer of its own (`will-change` in `styles.css`), empty and of no size while
/// hidden: without it, WebKit painted the whole sidebar again whenever the stage changed (the record button's chip, 30%
/// slower, 2026-12-05).
pub fn playing_mark(from: ReadSignal<Option<Id>>) -> View {
    let (drawn, _) = crate::ui::linger(move || from.get(), PLAY_MARK_FADE_MS);
    view! {
        span(
            class=move || if from.with(Option::is_some) { "play-mark on" } else { "play-mark" },
            aria-hidden="true",
            title=move || if from.with(Option::is_some) { tr("Stop the voice message").to_owned() } else { String::new() },
            data-press-own="",
        ) {
            (if drawn.with(Option::is_some) {
                view! { (crate::ui::sound_bars(true)) (icon("bold/stop", "h-3 w-3")) }
            } else {
                view! {}
            })
        }
    }
}

/// How long a playing mark takes to fade out (styles.css, `.play-mark`'s 0.2 s), its bars drawn until it has.
const PLAY_MARK_FADE_MS: u32 = 200;

/// What a press on a sidebar entry does first: one on its playing mark (`playing_mark`) stops the voice message playing,
/// and says so (true), so that the entry's own press (opening the conversation) does nothing more.
pub fn mark_press() -> impl Fn(&web_sys::MouseEvent) -> bool + Copy {
    let player = use_context::<Player>();
    move |e: &web_sys::MouseEvent| {
        let on_mark = on_playing_mark(e);
        if on_mark {
            player.stop();
        }
        on_mark
    }
}

/// Whether a press lands on a voice message's playing mark (`playing_mark`) while it shows.
pub fn on_playing_mark(e: &web_sys::Event) -> bool {
    e.target()
        .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
        .and_then(|el| el.closest(".play-mark.on").ok().flatten())
        .is_some()
}

/// The button that stops the voice message playing from a sidebar entry's conversation, there while one does, for the
/// keyboard and screen readers (a pointer presses the mark itself, `playing_mark`): unseen, a sibling just before the
/// entry's row (whose press would open the conversation), its focus shown as a ring around the mark.
fn stop_button(store: Store, player: Player, from: ReadSignal<Option<Id>>) -> View {
    let label = move || match from.get() {
        Some(author) if store.is_me(author) => tr("Stop your voice message").to_owned(),
        Some(author) => match store.user(author) {
            Some(user) => trf("Stop the voice message from {name}", &[("name", &user.display_name)]),
            None => tr("Stop the voice message").to_owned(),
        },
        None => String::new(),
    };
    view! {
        button(
            r#type="button",
            class=move || if from.with(Option::is_some) { "voice-stop on" } else { "voice-stop" },
            aria-label=label,
            on:click=move |e: web_sys::MouseEvent| {
                e.stop_propagation();
                // (The button goes once nothing plays: the focus goes to the entry's row just after it, never to the
                // page's start.)
                if let Some(row) = e
                    .current_target()
                    .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
                    .and_then(|b| b.next_element_sibling())
                    .and_then(|r| r.dyn_into::<web_sys::HtmlElement>().ok())
                {
                    let _ = row.focus();
                }
                player.stop();
            },
        )
    }
}

/// A voice message's element, as `attachments::voice_chip_html` draws it in a message (or the message box draws it,
/// `.pbx-voice`), shown as it is now: playing or not, how much has played (`--played`, and what is left, beside play),
/// and its speed. `at`: where it is, in seconds; `total`: its length, if its element does not say it.
fn show_on(chip: &web_sys::HtmlElement, playing: bool, at: f64, speed: usize, total: f64) {
    #[allow(clippy::cast_precision_loss)]
    let recorded = chip.get_attribute("data-ms").and_then(|v| v.parse::<i64>().ok()).unwrap_or(0) as f64 / 1000.0;
    let total = if recorded > 0.0 { recorded } else { total };
    let at = if total > 0.0 { at.clamp(0.0, total) } else { 0.0 };
    let fraction = if total > 0.0 { at / total } else { 0.0 };
    let _ = chip.style().set_property("--played", &format!("{fraction:.3}"));
    if playing {
        let _ = chip.set_attribute("data-playing", "");
    } else {
        let _ = chip.remove_attribute("data-playing");
    }
    let part = |name: &str| chip.query_selector(&format!("[data-part=\"{name}\"]")).ok().flatten();
    let set_text = |element: Option<web_sys::Element>, text: &str| {
        if let Some(element) = element
            && element.text_content().as_deref() != Some(text)
        {
            element.set_text_content(Some(text));
        }
    };
    set_text(part("left"), &crate::attachments::clock_text((total - at).max(0.0)));
    set_text(part("speed"), &crate::attachments::speed_text(VOICE_SPEEDS[speed.min(VOICE_SPEEDS.len() - 1)]));
    if let Some(play) = part("play") {
        let label = if playing { tr("Pause") } else { tr("Play") };
        let _ = play.set_attribute("aria-label", label);
        let _ = play.set_attribute("title", label);
    }
    if let Some(bars) = part("bars") {
        let _ = bars.set_attribute("aria-valuenow", &format!("{at:.0}"));
        let _ = bars.set_attribute("aria-valuetext", &crate::attachments::clock_text(at));
    }
}

/// The elements of the voice message `id` on the page, in messages and in message boxes (all of them, with none).
fn elements_of(id: Option<Id>) -> Vec<web_sys::HtmlElement> {
    let Some(document) = web_sys::window().and_then(|w| w.document()) else { return Vec::new() };
    let selector = match id {
        Some(id) => format!(".voice-chip[data-voice=\"{id}\"], .pbx-voice[data-voice=\"{id}\"]"),
        None => ".voice-chip[data-voice], .pbx-voice[data-voice]".to_owned(),
    };
    let Ok(list) = document.query_selector_all(&selector) else { return Vec::new() };
    (0..list.length()).filter_map(|i| list.item(i)?.dyn_into::<web_sys::HtmlElement>().ok()).collect()
}

/// Where a voice message was sent from: its conversation and its sender.
type Origin = (Id, Id);

/// The voice message an element shows, its length as recorded (seconds), and where it was sent from (none in a live
/// draft, where it does not play).
fn voice_of(chip: &web_sys::Element) -> Option<(Id, f64, Option<Origin>)> {
    let number = |name: &str| chip.get_attribute(name).and_then(|v| v.parse::<i64>().ok());
    let id = chip.get_attribute("data-voice").and_then(|v| Id::parse(&v))?;
    #[allow(clippy::cast_precision_loss)]
    let recorded = number("data-ms").unwrap_or(0) as f64 / 1000.0;
    let channel = chip.get_attribute("data-channel").and_then(|v| Id::parse(&v));
    let author = chip.get_attribute("data-author").and_then(|v| Id::parse(&v));
    Some((id, recorded, channel.zip(author)))
}

/// The part of a voice message's element an event happened on (`play`, `bars`, `speed`, `text`…), and the element.
fn part_at(target: Option<web_sys::EventTarget>) -> Option<(web_sys::HtmlElement, Option<String>)> {
    let target = target?.dyn_into::<web_sys::Element>().ok()?;
    let chip = target.closest(".voice-chip[data-voice]").ok().flatten()?.dyn_into::<web_sys::HtmlElement>().ok()?;
    let part = target
        .closest("[data-part]")
        .ok()
        .flatten()
        .filter(|p| chip.contains(Some(p)))
        .and_then(|p| p.get_attribute("data-part"));
    Some((chip, part))
}

/// The voice messages in messages, as their elements (`attachments::voice_chip_html`), play in the one player: play
/// (or a press elsewhere on the element) plays or pauses one, from where the person stopped; its bars, pressed and
/// dragged (or moved with the arrow keys), go to that point; its speed button goes to the next speed. The transcript's
/// button opens its menu (`attachments::listen_for_chips`). Each element shows what the player holds as it goes, and
/// the others where their person stopped. Set once, for the page.
pub fn listen_for_voice_chips(player: Player) {
    let Some(document) = web_sys::window().and_then(|w| w.document()) else { return };
    let on_click = Closure::<dyn FnMut(web_sys::MouseEvent)>::new(move |e: web_sys::MouseEvent| {
        if e.default_prevented() {
            return;
        }
        let Some((chip, part)) = part_at(e.target()) else { return };
        let Some((id, recorded, from)) = voice_of(&chip) else { return };
        match part.as_deref() {
            // (Its transcript's menu: `attachments::listen_for_chips`.)
            Some("text") => return,
            // (Moved as it was pressed.)
            Some("bars") => {}
            Some("speed") => {
                let speed = player.next_speed(id);
                if !player.holds_untracked(id) {
                    let (_, at, _) = state_for(id);
                    show_on(&chip, false, at, speed, 0.0);
                }
            }
            _ => {
                // (In a live draft: it does not play.)
                if let Some((channel, author)) = from {
                    #[allow(clippy::cast_possible_truncation)]
                    player.toggle(Loaded { attachment: id, channel, author }, (recorded * 1000.0).round() as i64);
                }
            }
        }
        e.prevent_default();
        e.stop_propagation();
    });
    let _ = document.add_event_listener_with_callback("click", on_click.as_ref().unchecked_ref());
    on_click.forget(); // lives as long as the page
    // The bars, pressed and dragged: the place follows the pointer.
    let seek_at = move |chip: &web_sys::HtmlElement, bars: &web_sys::Element, x: f64| {
        let Some((id, recorded, _)) = voice_of(chip) else { return };
        let total = if recorded > 0.0 {
            recorded
        } else if player.holds_untracked(id) {
            player.duration.get_untracked()
        } else {
            0.0
        };
        if total <= 0.0 {
            return;
        }
        let rect = bars.get_bounding_client_rect();
        let fraction = ((x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0);
        player.seek(id, fraction * total);
    };
    let on_down = Closure::<dyn FnMut(web_sys::PointerEvent)>::new(move |e: web_sys::PointerEvent| {
        if e.button() != 0 {
            return;
        }
        let Some((chip, Some(part))) = part_at(e.target()) else { return };
        if part != "bars" {
            return;
        }
        let Some(bars) = chip.query_selector("[data-part=\"bars\"]").ok().flatten() else { return };
        let _ = bars.set_pointer_capture(e.pointer_id());
        let _ = chip.set_attribute("data-dragging", "");
        seek_at(&chip, &bars, f64::from(e.client_x()));
        DRAG.with_borrow_mut(|d| *d = Some((chip, bars, e.pointer_id())));
    });
    let _ = document.add_event_listener_with_callback("pointerdown", on_down.as_ref().unchecked_ref());
    on_down.forget(); // lives as long as the page
    let on_move = Closure::<dyn FnMut(web_sys::PointerEvent)>::new(move |e: web_sys::PointerEvent| {
        let held = DRAG.with_borrow(|d| {
            d.as_ref().filter(|(_, _, pointer)| *pointer == e.pointer_id()).map(|(c, b, _)| (c.clone(), b.clone()))
        });
        if let Some((chip, bars)) = held {
            e.prevent_default();
            seek_at(&chip, &bars, f64::from(e.client_x()));
        }
    });
    let _ = document.add_event_listener_with_callback("pointermove", on_move.as_ref().unchecked_ref());
    on_move.forget(); // lives as long as the page
    let on_up = Closure::<dyn FnMut(web_sys::PointerEvent)>::new(move |e: web_sys::PointerEvent| {
        let ended = DRAG.with_borrow_mut(|d| {
            if d.as_ref().is_some_and(|(_, _, pointer)| *pointer == e.pointer_id()) { d.take() } else { None }
        });
        if let Some((chip, _, _)) = ended {
            let _ = chip.remove_attribute("data-dragging");
        }
    });
    let _ = document.add_event_listener_with_callback("pointerup", on_up.as_ref().unchecked_ref());
    let _ = document.add_event_listener_with_callback("pointercancel", on_up.as_ref().unchecked_ref());
    on_up.forget(); // lives as long as the page
    // The bars, from the keyboard: five seconds back or on, its start, its end.
    let on_key = Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(move |e: web_sys::KeyboardEvent| {
        let Some((chip, Some(part))) = part_at(e.target()) else { return };
        if part != "bars" {
            return;
        }
        let Some((id, recorded, _)) = voice_of(&chip) else { return };
        let total = if recorded > 0.0 {
            recorded
        } else if player.holds_untracked(id) {
            player.duration.get_untracked()
        } else {
            0.0
        };
        let (_, now, _) = state_for(id);
        let to = match e.key().as_str() {
            "ArrowLeft" | "ArrowDown" => now - 5.0,
            "ArrowRight" | "ArrowUp" => now + 5.0,
            "Home" => 0.0,
            "End" => total,
            _ => return,
        };
        e.prevent_default();
        if total > 0.0 {
            player.seek(id, to.clamp(0.0, total));
        }
    });
    let _ = document.add_event_listener_with_callback("keydown", on_key.as_ref().unchecked_ref());
    on_key.forget(); // lives as long as the page
    // The elements of what the player holds show it as it goes; the one it held before goes back to its place.
    let shown = std::rc::Rc::new(Cell::new(None::<Id>));
    create_effect(move || {
        let loaded = player.loaded.get().map(|l| l.attachment);
        let playing = player.playing.get();
        let position = player.position.get();
        let duration = player.duration.get();
        let speed = player.speed.get();
        if let Some(before) = shown.get().filter(|before| Some(*before) != loaded) {
            let (_, at, speed) = state_for(before);
            for chip in elements_of(Some(before)) {
                show_on(&chip, false, at, speed, 0.0);
            }
        }
        shown.set(loaded);
        let Some(id) = loaded else { return };
        let total = if duration.is_finite() { duration } else { 0.0 };
        for chip in elements_of(Some(id)) {
            show_on(&chip, playing, position, speed, total);
        }
    });
    // The others show where their person stopped, as the places are read or kept.
    create_effect(move || {
        player.places.track();
        let held = player.loaded.with_untracked(|l| l.map(|l| l.attachment));
        for chip in elements_of(None) {
            let Some((id, _, _)) = voice_of(&chip) else { continue };
            if Some(id) != held {
                let (_, at, speed) = state_for(id);
                show_on(&chip, false, at, speed, 0.0);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_are_kept_in_whole_milliseconds_from_the_start() {
        assert_eq!(to_ms(62.0004), 62_000);
        assert_eq!(to_ms(1.2345), 1_235);
        assert_eq!(to_ms(0.0), 0);
        assert_eq!(to_ms(-3.0), 0);
        assert_eq!(to_ms(f64::NAN), 0);
        assert_eq!(to_ms(f64::INFINITY), 0);
    }
}
