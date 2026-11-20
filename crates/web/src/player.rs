//! The voice messages' one player, above every view: a voice message playing goes on while the person opens another
//! conversation, Files or the settings, and starting another stops it. Meanwhile the sidebar entry of the conversation
//! it comes from shows a stop over its picture (a party's, for a direct conversation; a channel's; one's own, for notes
//! to self), which stops it there, without opening the conversation.
//!
//! Each voice message remembers, for its listener alone, where they stopped (`voice_positions` on the server): saved
//! when it is paused or stopped, every few seconds while it plays, when the knob is dragged, and as the page is hidden
//! or goes; read again with its conversation's as it shows. Played to its end, it starts over.
//!
//! A voice message shown is fetched at once, before anyone presses play (`preload`): play then starts from the file
//! already here, without waiting for the network. And it never starts with a click: its sound goes through a gain
//! that rises from silence over its first few milliseconds each time it starts (`fade_in`).
//!
//! Faster, it never asks the browser for a rate (Safari's smears speech into an echo, and glitches as the rate
//! changes): at 1.5× and above it plays the file stretched here (`stretch.rs`), its pitch kept, made once a speed is
//! chosen and kept while the voice message is held. The audio element's times are then the stretched file's: the
//! player reads and sets them in the recording's own seconds (`heard_at`, `set_heard_at`).

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
};

use gloo_timers::callback::Timeout;
use polybius_protocol::{Id, VOICE_SPEEDS, VoicePosition};
use sycamore::prelude::*;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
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
/// How long the sound takes to rise from silence as it starts, in seconds (a click is shorter).
const FADE_IN: f64 = 0.06;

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

/// The page's one audio element, and what it needs to remember between its events.
struct Engine {
    audio: web_sys::HtmlAudioElement,
    /// Where the voice message just loaded starts, once the browser can seek in it.
    start_at: Option<f64>,
    /// When the place of what plays was last saved, by the page's clock.
    saved_at: f64,
    /// The gain its sound goes through, made at the first play (browsers make sound only after a press); none where
    /// the browser has no Web Audio, which then plays it directly.
    gain: Option<(web_sys::AudioContext, web_sys::GainNode)>,
    /// Whether making it was tried (once).
    gain_tried: bool,
    /// How many of the recording's seconds a second of the audio's source holds: 1 for the file, the speed for a
    /// version stretched here.
    scale: f64,
    /// Which speed the audio's source was made for (an index into `VOICE_SPEEDS`; 0: the file itself).
    version: usize,
    /// Whether the source is being swapped for another version: its events meanwhile say nothing of the place.
    switching: bool,
}

/// The versions of the voice message the player holds, stretched here for its speeds: its sound decoded (mono, at
/// `VERSION_RATE`) and each speed's WAV, as an object URL. Let go of when another voice message is loaded.
struct Versions {
    attachment: Id,
    sound: Option<std::rc::Rc<Vec<f32>>>,
    files: HashMap<usize, String>,
}

/// The rate the stretched versions are made at (a voice needs no more).
const VERSION_RATE: u32 = 24_000;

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
    static VERSIONS: RefCell<Option<Versions>> = const { RefCell::new(None) };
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

/// How many of the recording's seconds a second of the audio's source holds (`Engine::scale`).
fn scale() -> f64 {
    ENGINE.with_borrow(|engine| engine.as_ref().map_or(1.0, |e| e.scale))
}

/// Where the audio is, in the recording's own seconds.
fn heard_at(audio: &web_sys::HtmlAudioElement) -> f64 {
    audio.current_time() * scale()
}

/// Moves the audio to a place, in the recording's own seconds.
fn set_heard_at(audio: &web_sys::HtmlAudioElement, seconds: f64) {
    audio.set_current_time(seconds / scale());
}

/// Whether the audio's source is being swapped (`Engine::switching`).
fn switching() -> bool {
    ENGINE.with_borrow(|engine| engine.as_ref().is_some_and(|e| e.switching))
}

/// Lets go of the versions made for a voice message (another one is loaded, and holds the place from then on).
fn forget_versions() {
    VERSIONS.with_borrow_mut(forget_versions_in);
}

/// The version of a voice message for a speed (an index into `VOICE_SPEEDS`, not 0), as an object URL: made here
/// from its file (`source`), its sound decoded once and kept for its other speeds. None if the browser cannot decode
/// it.
async fn version(attachment: Id, source: &str, speed: usize) -> Option<String> {
    let made =
        VERSIONS.with_borrow(|v| v.as_ref().filter(|v| v.attachment == attachment).and_then(|v| v.files.get(&speed).cloned()));
    if made.is_some() {
        return made;
    }
    let kept = VERSIONS.with_borrow(|v| v.as_ref().filter(|v| v.attachment == attachment).and_then(|v| v.sound.clone()));
    let sound = match kept {
        Some(sound) => sound,
        None => {
            let sound = std::rc::Rc::new(decode(source).await?);
            // (Kept only for the voice message the player holds: one decoded too late for another is not.)
            VERSIONS.with_borrow_mut(|v| {
                if let Some(v) = v.as_mut().filter(|v| v.attachment == attachment) {
                    v.sound = Some(sound.clone());
                }
            });
            sound
        }
    };
    let stretched = crate::stretch::stretch(&sound, VERSION_RATE, VOICE_SPEEDS[speed]);
    let file = crate::stretch::wav(&stretched, VERSION_RATE);
    let parts = js_sys::Array::of1(&js_sys::Uint8Array::from(file.as_slice()));
    let options = web_sys::BlobPropertyBag::new();
    options.set_type("audio/wav");
    let blob = web_sys::Blob::new_with_u8_array_sequence_and_options(&parts, &options).ok()?;
    let url = web_sys::Url::create_object_url_with_blob(&blob).ok()?;
    let kept = VERSIONS.with_borrow_mut(|v| match v.as_mut() {
        Some(v) if v.attachment == attachment => {
            v.files.insert(speed, url.clone());
            true
        }
        _ => false,
    });
    if !kept {
        // (Another voice message was loaded meanwhile.)
        let _ = web_sys::Url::revoke_object_url(&url);
        return None;
    }
    Some(url)
}

fn forget_versions_in(slot: &mut Option<Versions>) {
    if let Some(versions) = slot.take() {
        for url in versions.files.into_values() {
            let _ = web_sys::Url::revoke_object_url(&url);
        }
    }
}

/// A voice message's sound, decoded by the browser: mono, at `VERSION_RATE`.
async fn decode(source: &str) -> Option<Vec<f32>> {
    let window = web_sys::window()?;
    let response: web_sys::Response = JsFuture::from(window.fetch_with_str(source)).await.ok()?.dyn_into().ok()?;
    if !response.ok() {
        return None;
    }
    let bytes: js_sys::ArrayBuffer = JsFuture::from(response.array_buffer().ok()?).await.ok()?.dyn_into().ok()?;
    // (An offline context decodes at its own rate: the sound comes resampled.)
    #[allow(clippy::cast_precision_loss)]
    let context =
        web_sys::OfflineAudioContext::new_with_number_of_channels_and_length_and_sample_rate(1, 1, VERSION_RATE as f32).ok()?;
    let buffer: web_sys::AudioBuffer = JsFuture::from(context.decode_audio_data(&bytes).ok()?).await.ok()?.dyn_into().ok()?;
    let channels = buffer.number_of_channels();
    let mut sound = buffer.get_channel_data(0).ok()?;
    for channel in 1..channels {
        let other = buffer.get_channel_data(channel).ok()?;
        for (sample, more) in sound.iter_mut().zip(other) {
            *sample += more;
        }
    }
    if channels > 1 {
        #[allow(clippy::cast_precision_loss)]
        let share = 1.0 / channels as f32;
        sound.iter_mut().for_each(|s| *s *= share);
    }
    Some(sound)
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

/// The microphone opens (before it is asked for) or closes (the recording ended, or never started). Opening it pauses
/// what plays (it would be recorded too) and makes the audio session one that records.
pub(crate) fn microphone(open: bool) {
    if MICROPHONE.replace(open) == open {
        return;
    }
    if open && let Some(audio) = audio() {
        let _ = audio.pause();
    }
    audio_session(if open { "play-and-record" } else { "auto" });
}

/// The gain the audio element's sound goes through, made once, at the first play (from a press). Where it cannot be
/// made, the audio plays directly.
fn gain() -> Option<(web_sys::AudioContext, web_sys::GainNode)> {
    ENGINE.with_borrow_mut(|engine| {
        let engine = engine.as_mut()?;
        if !engine.gain_tried {
            engine.gain_tried = true;
            engine.gain = (|| {
                let context = web_sys::AudioContext::new().ok()?;
                let source = context.create_media_element_source(&engine.audio).ok()?;
                let gain = context.create_gain().ok()?;
                source.connect_with_audio_node(&gain).ok()?;
                gain.connect_with_audio_node(&context.destination()).ok()?;
                Some((context, gain))
            })();
        }
        engine.gain.clone()
    })
}

/// Silences the sound until it starts (`fade_in`), and wakes the audio's context (asleep after the page was hidden).
fn hush() {
    if let Some((context, gain)) = gain() {
        let _ = context.resume();
        let at = context.current_time();
        let _ = gain.gain().cancel_scheduled_values(at);
        let _ = gain.gain().set_value_at_time(0.0, at);
    }
}

/// Raises the sound from silence over `FADE_IN`, as playback really starts: a recording's first instant, or the
/// speaker waking, never clicks.
fn fade_in() {
    let made = ENGINE.with_borrow(|engine| engine.as_ref().and_then(|e| e.gain.clone()));
    if let Some((context, gain)) = made {
        let at = context.current_time();
        let _ = gain.gain().cancel_scheduled_values(at);
        let _ = gain.gain().set_value_at_time(0.0, at);
        let _ = gain.gain().linear_ramp_to_value_at_time(1.0, at + FADE_IN);
    }
}

/// The browser's own rate for the audio (only where no version could be made: else always 1).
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

fn audio() -> Option<web_sys::HtmlAudioElement> {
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

fn place_path(attachment: Id) -> String {
    format!("/api/attachments/{attachment}/position")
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
            let _ =
                api::put::<()>(&place_path(attachment), &VoicePosition { attachment_id: attachment, position_ms: ms }).await;
        }
        SAVING.set(false);
    });
}

/// Saves a place as the page goes, in a request that outlives it.
fn save_as_page_goes(attachment: Id, ms: i64) {
    let form = VoicePosition { attachment_id: attachment, position_ms: ms };
    let (Some(window), Ok(body), Ok(headers)) = (web_sys::window(), serde_json::to_string(&form), web_sys::Headers::new())
    else {
        return;
    };
    let _ = headers.set("content-type", "application/json");
    let _ = headers.set(api::FROM_POLYBIUS.0, api::FROM_POLYBIUS.1);
    let init = web_sys::RequestInit::new();
    init.set_method("PUT");
    // (web-sys has no setter for it: RequestInit is a plain object.)
    let _ = js_sys::Reflect::set(&init, &JsValue::from_str("keepalive"), &JsValue::TRUE);
    init.set_headers(&headers);
    init.set_body(&JsValue::from_str(&body));
    let _ = window.fetch_with_str_and_init(&place_path(attachment), &init);
}

/// Listens to one of the audio element's events for the page's life.
fn listen(audio: &web_sys::HtmlAudioElement, event: &str, handler: impl FnMut() + 'static) {
    let closure = Closure::<dyn FnMut()>::new(handler);
    let _ = audio.add_event_listener_with_callback(event, closure.as_ref().unchecked_ref());
    closure.forget(); // lives as long as the page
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
        if let Ok(audio) = web_sys::HtmlAudioElement::new() {
            audio.set_preload("auto");
            player.wire(store, &audio);
            ENGINE.with_borrow_mut(|engine| {
                *engine = Some(Engine {
                    audio,
                    start_at: None,
                    saved_at: 0.0,
                    gain: None,
                    gain_tried: false,
                    scale: 1.0,
                    version: 0,
                    switching: false,
                });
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
    fn wire(self, store: Store, audio: &web_sys::HtmlAudioElement) {
        let element = audio.clone();
        listen(audio, "play", move || {
            if self.loaded.with_untracked(Option::is_some) {
                self.playing.set(true);
            }
        });
        // (Its sound really starts now, after loading or seeking: it rises from silence from here.)
        listen(audio, "playing", fade_in);
        let element_paused = element.clone();
        listen(audio, "pause", move || {
            let element = &element_paused;
            // (A pause left over from a voice message already replaced, or the end, which says it itself.)
            let Some(loaded) = self.loaded.get_untracked() else { return };
            if !element.paused() || element.ended() || switching() {
                return;
            }
            self.playing.set(false);
            self.keep(loaded.attachment, heard_at(element));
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
            if switching() {
                return;
            }
            let at = heard_at(&element_time);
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
            let length = element_length.duration() * scale();
            if self.loaded.with_untracked(Option::is_some) && !switching() && length.is_finite() && length > 0.0 {
                self.duration.set(length);
            }
        };
        listen(audio, "durationchange", take_length.clone());
        let element_ready = element.clone();
        listen(audio, "loadedmetadata", move || {
            // (A source swapped for another version is in place: its events say where it is again.)
            ENGINE.with_borrow_mut(|engine| {
                if let Some(engine) = engine.as_mut() {
                    engine.switching = false;
                }
            });
            take_length();
            // Where it starts, now that the browser can seek in it (an early seek may have been ignored).
            let start = ENGINE.with_borrow_mut(|engine| engine.as_mut().and_then(|e| e.start_at.take()));
            if let Some(at) = start.filter(|at| *at > 0.0)
                && (heard_at(&element_ready) - at).abs() > NEAR_END
            {
                set_heard_at(&element_ready, at);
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
    /// goes, it is saved in a request that outlives it, with the places set with the knob not saved yet. Back in
    /// front, the places of the voice messages shown are read again (they may have moved on another device).
    fn watch_page(self) {
        let Some(window) = web_sys::window() else { return };
        let on_change = Closure::<dyn FnMut()>::new(move || {
            let hidden = web_sys::window().and_then(|w| w.document()).is_none_or(|d| d.hidden());
            if hidden {
                if let (Some(loaded), Some(audio)) = (self.loaded.get_untracked(), audio()) {
                    self.keep(loaded.attachment, heard_at(&audio));
                }
                for (attachment, ms) in WAITING.with_borrow_mut(|w| w.drain().map(|(id, (ms, _))| (id, ms)).collect::<Vec<_>>())
                {
                    save(attachment, ms);
                }
            } else {
                let channels: Vec<Id> = SHOWN.with_borrow(|s| {
                    let mut channels: Vec<Id> = s.values().map(|(channel, _)| *channel).collect();
                    channels.sort_unstable();
                    channels.dedup();
                    channels
                });
                for channel in channels {
                    self.read_places(channel, true);
                }
            }
        });
        let on_leave = Closure::<dyn FnMut()>::new(move || {
            if let (Some(loaded), Some(audio)) = (self.loaded.get_untracked(), audio()) {
                save_as_page_goes(loaded.attachment, to_ms(heard_at(&audio)));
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
                self.keep(before.attachment, heard_at(&audio));
            }
            // (Its versions for other speeds go with it; this one starts as its file, at 1×.)
            forget_versions();
            VERSIONS.set(Some(Versions { attachment: voice.attachment, sound: None, files: HashMap::new() }));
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
                    engine.scale = 1.0;
                    engine.version = 0;
                    engine.switching = false;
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
        hush();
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

    /// Changes the speed of what the player holds: at 1×, it plays its file; faster, its version stretched for that
    /// speed (made now if it was not, while it goes on as it was). Where a version cannot be made (a file the browser
    /// cannot decode), the browser's own rate takes over.
    pub fn set_speed(self, speed: usize) {
        let speed = speed.min(VOICE_SPEEDS.len() - 1);
        self.speed.set(speed);
        let Some(loaded) = self.loaded.get_untracked() else { return };
        let attachment = loaded.attachment;
        // (Kept for it: stopped, its element still says its speed, and it starts at it again.)
        CHOSEN.with_borrow_mut(|c| c.insert(attachment, speed));
        let on = ENGINE.with_borrow(|engine| engine.as_ref().map_or(0, |e| e.version));
        if speed == 0 {
            if on != 0 {
                self.switch_to(&file_source(attachment), 0);
            }
            set_rate(1.0);
            return;
        }
        if on == speed {
            return;
        }
        spawn_local(async move {
            let made = version(attachment, &file_source(attachment), speed).await;
            // (Meanwhile, another voice message, or another speed, may have been chosen.)
            if !self.holds_untracked(attachment) || self.speed.get_untracked() != speed {
                return;
            }
            match made {
                Some(url) => {
                    self.switch_to(&url, speed);
                    set_rate(1.0);
                }
                None => {
                    if ENGINE.with_borrow(|engine| engine.as_ref().map_or(0, |e| e.version)) != 0 {
                        self.switch_to(&file_source(attachment), 0);
                    }
                    set_rate(VOICE_SPEEDS[speed]);
                }
            }
        });
    }

    /// Swaps the audio's source for a version of what it holds (`version`: the speed it was made for, 0 for the file),
    /// at the same place in the recording, playing on if it played, its sound rising from silence again.
    fn switch_to(self, source: &str, version: usize) {
        let Some(audio) = audio() else { return };
        let at = heard_at(&audio);
        let playing = !audio.paused();
        hush();
        ENGINE.with_borrow_mut(|engine| {
            if let Some(engine) = engine.as_mut() {
                engine.scale = VOICE_SPEEDS[version];
                engine.version = version;
                engine.switching = true;
                engine.start_at = Some(at);
            }
        });
        audio.set_src(source);
        set_heard_at(&audio, at);
        if playing && let Ok(promise) = audio.play() {
            spawn_local(async move {
                if JsFuture::from(promise).await.is_err() && audio.paused() {
                    self.playing.set(false);
                }
            });
        }
    }

    /// Pauses what plays, its place kept (its `pause` event keeps it).
    pub fn pause(self) {
        if let Some(audio) = audio() {
            let _ = audio.pause();
        }
    }

    /// Stops what plays (or is paused), its place kept: the player holds nothing until another voice message plays.
    pub fn stop(self) {
        let Some(loaded) = self.loaded.get_untracked() else { return };
        let at = audio().map_or(0.0, |a| heard_at(&a));
        self.loaded.set(None);
        self.playing.set(false);
        if let Some(audio) = audio() {
            let _ = audio.pause();
        }
        self.keep(loaded.attachment, at);
    }

    /// Moves to a place in a voice message: where it plays, if the player holds it; else where it will start. Saved
    /// a moment later (the knob's drag moves it often), unless it plays (saved as it goes).
    pub fn seek(self, attachment: Id, seconds: f64) {
        let held = self.holds_untracked(attachment);
        if held && let Some(audio) = audio() {
            set_heard_at(&audio, seconds);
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
            let mut found: HashMap<Id, Option<f64>> =
                list.iter().map(|p| (p.attachment_id, Some(p.position_ms as f64 / 1000.0))).collect();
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

/// The veil a sidebar entry's picture wears while a voice message from its conversation plays: the picture dimmed, a
/// stop square in the accent over it, fading in and out. It goes inside the picture's frame (under a person's presence
/// dot), with `stop_over_picture` as the button that stops it.
pub fn stop_veil(channel: impl Fn() -> Option<Id> + 'static) -> View {
    let player = use_context::<Player>();
    let from = playing_from(player, channel);
    view! {
        span(class=move || if from.with(Option::is_some) { "voice-veil on" } else { "voice-veil" }, aria-hidden="true") {
            (icon("bold/stop", "h-3.5 w-3.5"))
        }
    }
}

/// The button over a sidebar entry's picture that stops the voice message playing from its conversation, there while
/// one does: a sibling just before the entry's row (whose press would open the conversation). See `stop_veil`.
pub fn stop_over_picture(store: Store, channel: impl Fn() -> Option<Id> + 'static) -> View {
    let player = use_context::<Player>();
    let from = playing_from(player, channel);
    let label = move || match from.get() {
        Some(author) if author == store.me_id() => tr("Stop your voice message").to_owned(),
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
            title=label,
            on:click=move |e: web_sys::MouseEvent| {
                e.stop_propagation();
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
    let id = number("data-voice")?;
    #[allow(clippy::cast_precision_loss)]
    let recorded = number("data-ms").unwrap_or(0) as f64 / 1000.0;
    Some((id, recorded, number("data-channel").zip(number("data-author"))))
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
