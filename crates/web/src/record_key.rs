//! The record key: on a computer, a key or a combination of keys starts a voice message in the message box being written
//! in (else the open conversation's), and puts the recording under way in its message box, as its record button does.
//! By default two quick taps of the right Option key (a Mac) or the right Alt key (AltGr on Windows and Linux); each
//! device chooses its own in Settings → Keyboard, "Record with": a modifier key alone, a function key, or a key held with
//! modifiers, pressed twice (double tap) or once (single press). Lone letters, digits, symbols, the keys that move the
//! caret and the system's and the browser's shortcuts are refused. With a double tap, a first tap opens the microphone
//! ahead (once it is granted), so the second records from the first word. Only taps count: the key held down, or
//! pressed with another key (AltGr+E for €, an Option shortcut), does nothing, nor does a single tap while nothing
//! records. The page hears keys only while it has focus. On Windows, a lone Alt tap would open the browser's menu: the
//! record key's never does. The record button says the key on hover, as this device has it.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use serde::{Deserialize, Serialize};
use sycamore::prelude::*;
use wasm_bindgen::{JsCast, closure::Closure};

use crate::{
    attachments::Recorder,
    i18n::{tr, trf},
    store::Store,
};

/// The longest press that is a tap, in milliseconds: held longer, it is a hold.
const TAP_MS: f64 = 350.0;
/// The longest pause between the two taps of a double tap, in milliseconds (from the first's release).
const GAP_MS: f64 = 400.0;
/// The browser storage's item holding this device's record key (none: the default).
const ITEM: &str = "polybius-record-key";

/// The system this device runs, as far as its keys go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum System {
    Mac,
    Windows,
    Linux,
    /// A phone or a tablet: its message box has the record button only.
    Touch,
}

impl System {
    /// Guessed from the browser's user agent and how many touch points the screen has (an iPad asks for the desktop
    /// site as a Mac, with a touch screen no Mac has).
    pub fn of(agent: &str, touch_points: i32) -> Self {
        if agent.contains("iPhone") || agent.contains("iPad") || agent.contains("Android") {
            Self::Touch
        } else if agent.contains("Macintosh") || agent.contains("Mac OS X") {
            if touch_points > 1 { Self::Touch } else { Self::Mac }
        } else if agent.contains("Windows") {
            Self::Windows
        } else {
            // (Linux, and ChromeOS: its right Alt is AltGr where the layout has one.)
            Self::Linux
        }
    }

    /// This device's.
    pub fn here() -> Self {
        web_sys::window()
            .map(|w| w.navigator())
            .map_or(Self::Touch, |n| Self::of(&n.user_agent().unwrap_or_default(), n.max_touch_points()))
    }
}

/// How the record key is pressed to start a recording.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Press {
    /// Twice, quickly.
    #[default]
    Double,
    /// Once.
    Single,
}

/// Why a key cannot be the record key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// It types, or moves the caret.
    Types,
    /// The system or the browser keeps it.
    Shortcut,
}

impl Refusal {
    /// What the settings say of it, in the interface's language.
    fn words(self) -> &'static str {
        match self {
            Self::Types => tr(
                "A letter, a digit, a symbol or a key that moves the caret is refused alone, or with Shift or Alt (⌥) alone: hold another modifier with it, or choose a key that types nothing.",
            ),
            Self::Shortcut => tr("That is a shortcut of the system or the browser: choose another."),
        }
    }
}

/// The modifiers held with a key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mods {
    #[serde(default)]
    pub ctrl: bool,
    #[serde(default)]
    pub alt: bool,
    #[serde(default)]
    pub shift: bool,
    #[serde(default)]
    pub meta: bool,
}

impl Mods {
    fn of(e: &web_sys::KeyboardEvent) -> Self {
        Self { ctrl: e.ctrl_key(), alt: e.alt_key(), shift: e.shift_key(), meta: e.meta_key() }
    }

    fn none(self) -> bool {
        self == Self::default()
    }

    fn count(self) -> usize {
        [self.ctrl, self.alt, self.shift, self.meta].into_iter().filter(|m| *m).count()
    }
}

/// The record key, as this device has chosen it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordKey {
    /// The key, as the browser names its place on the keyboard (`KeyboardEvent.code`), whatever it types.
    pub code: String,
    /// The modifiers held with it (none for a modifier key alone).
    #[serde(default)]
    pub mods: Mods,
    /// What it showed as it was chosen (a letter in upper case, a digit, a symbol), its place's name when empty.
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub press: Press,
}

impl Default for RecordKey {
    fn default() -> Self {
        Self { code: "AltRight".into(), mods: Mods::default(), name: String::new(), press: Press::Double }
    }
}

/// Whether a key is a modifier (Shift, Control, Alt or Option, Meta or Command), on either side.
fn is_modifier(code: &str) -> bool {
    matches!(
        code,
        "ShiftLeft"
            | "ShiftRight"
            | "ControlLeft"
            | "ControlRight"
            | "AltLeft"
            | "AltRight"
            | "MetaLeft"
            | "MetaRight"
            | "OSLeft"
            | "OSRight"
    )
}

/// A function key's number (F1 to F24).
fn function_key(code: &str) -> Option<u8> {
    code.strip_prefix('F').and_then(|n| n.parse().ok()).filter(|n| (1..=24).contains(n))
}

/// Whether a key types something: a letter, a digit, a symbol or a space.
fn printable(code: &str) -> bool {
    code.starts_with("Key")
        || code.starts_with("Digit")
        || (code.starts_with("Numpad") && code != "NumpadEnter")
        || matches!(
            code,
            "Minus"
                | "Equal"
                | "BracketLeft"
                | "BracketRight"
                | "Backslash"
                | "Semicolon"
                | "Quote"
                | "Backquote"
                | "Comma"
                | "Period"
                | "Slash"
                | "IntlBackslash"
                | "IntlRo"
                | "IntlYen"
                | "Space"
        )
}

/// Whether a key writes or moves in a text in another way (Enter, Tab, the arrows…), or toggles one (Caps Lock).
fn editing(code: &str) -> bool {
    code.starts_with("Arrow")
        || matches!(
            code,
            "Enter"
                | "NumpadEnter"
                | "Tab"
                | "Backspace"
                | "Delete"
                | "Escape"
                | "Home"
                | "End"
                | "PageUp"
                | "PageDown"
                | "Insert"
                | "CapsLock"
                | "ContextMenu"
        )
}

/// Whether the browser or the system keeps a combination of modifiers and a key that types (the well-known ones).
fn taken(system: System, m: Mods, code: &str) -> bool {
    let letter = |set: &str| code.strip_prefix("Key").is_some_and(|l| set.contains(l));
    // (Command on a Mac, Control elsewhere.)
    let primary = if system == System::Mac { m.meta && !m.ctrl } else { m.ctrl };
    if primary && m.shift && !m.alt {
        return letter("ABCDEGHIJKMNOPQRSTUVWZ")
            || matches!(code, "Digit3" | "Digit4" | "Digit5" | "Digit6" | "Slash" | "Minus" | "Equal");
    }
    match system {
        System::Mac if m.meta && m.alt && !m.ctrl => letter("BCDFHIJMNUVW") || code == "Space",
        System::Mac if m.meta && m.ctrl => letter("DFQ") || code == "Space",
        System::Linux if m.ctrl && m.alt && !m.shift => letter("DLT"),
        _ => false,
    }
}

impl RecordKey {
    /// A modifier key tapped alone.
    fn lone_modifier(&self) -> bool {
        is_modifier(&self.code) && self.mods.none()
    }

    /// Why it cannot be the record key on this system, if it cannot: it types, or the system or the browser keeps it.
    pub fn refusal(&self, system: System) -> Option<Refusal> {
        let (code, m) = (self.code.as_str(), self.mods);
        // (The Windows key and Super belong to the system, alone and in combinations.)
        let system_meta = system != System::Mac;
        if is_modifier(code) {
            let meta = code.starts_with("Meta") || code.starts_with("OS");
            return (!m.none() || (system_meta && meta)).then_some(Refusal::Shortcut);
        }
        if system_meta && m.meta {
            return Some(Refusal::Shortcut);
        }
        if let Some(n) = function_key(code) {
            // Help, find, reload, the address bar, caret browsing, the menu, full screen, the developer tools; with a
            // modifier, closing too (Alt+F4, Ctrl+F4).
            let kept = matches!(n, 1 | 3 | 5 | 6 | 7 | 10 | 11 | 12) || (n == 4 && !m.none());
            return kept.then_some(Refusal::Shortcut);
        }
        if editing(code) {
            return Some(if m.none() || (m.shift && m.count() == 1) { Refusal::Types } else { Refusal::Shortcut });
        }
        if printable(code) {
            let alone = m.count() == 1;
            if m.none() || (alone && m.shift) {
                return Some(Refusal::Types);
            }
            // Option types a character on a Mac (Shift too), and so does AltGr on Windows, which says Ctrl+Alt.
            if (system == System::Mac && m.alt && !m.ctrl && !m.meta) || (system == System::Windows && m.ctrl && m.alt) {
                return Some(Refusal::Types);
            }
            // With one modifier, a menu's key (Alt) or nearly always a shortcut (Ctrl, ⌘).
            if alone || taken(system, m, code) {
                return Some(Refusal::Shortcut);
            }
            return None;
        }
        // Pause and Scroll Lock do nothing by themselves; the rest (Print Screen, the media keys…) is the system's.
        (!(m.none() && matches!(code, "Pause" | "ScrollLock"))).then_some(Refusal::Shortcut)
    }

    /// The key alone, as people read it.
    fn key_name(&self) -> String {
        if !self.name.is_empty() {
            return self.name.clone();
        }
        let code = self.code.as_str();
        if let Some(rest) = code.strip_prefix("Key").or_else(|| code.strip_prefix("Digit")) {
            return rest.into();
        }
        match code {
            "Space" => tr("Space").into(),
            "ScrollLock" => "Scroll Lock".into(),
            _ => code.into(),
        }
    }

    /// The key or the combination, as this device's keyboard says it ("right ⌥ Option", "AltGr", "⇧⌘L", "Ctrl+Shift+L").
    pub fn label(&self, system: System) -> String {
        if self.lone_modifier() {
            return modifier_name(&self.code, system).into();
        }
        let m = self.mods;
        if system == System::Mac {
            let symbols = [(m.ctrl, "⌃"), (m.alt, "⌥"), (m.shift, "⇧"), (m.meta, "⌘")];
            let held: String = symbols.into_iter().filter(|(on, _)| *on).map(|(_, s)| s).collect();
            return format!("{held}{}", self.key_name());
        }
        let names = [(m.ctrl, "Ctrl"), (m.alt, "Alt"), (m.shift, "Shift"), (m.meta, "Super")];
        let mut parts: Vec<String> = names.into_iter().filter(|(on, _)| *on).map(|(_, s)| s.to_owned()).collect();
        parts.push(self.key_name());
        parts.join("+")
    }

    /// The record button's hint while nothing records, in the interface's language; none on a phone.
    pub fn start_hint(&self, system: System) -> Option<String> {
        if system == System::Touch {
            return None;
        }
        let key = self.label(system);
        Some(match (self.lone_modifier(), self.press) {
            (true, Press::Double) => trf("Double-tap {key}", &[("key", &key)]),
            (true, Press::Single) => trf("Tap {key}", &[("key", &key)]),
            (false, Press::Double) => trf("Press {key} twice", &[("key", &key)]),
            (false, Press::Single) => trf("Press {key}", &[("key", &key)]),
        })
    }

    /// The record button's hint while it records.
    pub fn stop_hint(&self, system: System) -> Option<String> {
        if system == System::Touch {
            return None;
        }
        let key = self.label(system);
        Some(if self.lone_modifier() { trf("Tap {key}", &[("key", &key)]) } else { trf("Press {key}", &[("key", &key)]) })
    }

    /// The key as kept (JSON): unreadable, or refused on this system, the default.
    fn parse(text: Option<&str>, system: System) -> Self {
        text.and_then(|t| serde_json::from_str::<Self>(t).ok()).filter(|key| key.refusal(system).is_none()).unwrap_or_default()
    }
}

/// A modifier key alone, as this device's keyboard names it.
fn modifier_name(code: &str, system: System) -> &'static str {
    let mac = system == System::Mac;
    match code {
        "AltRight" if mac => tr("right ⌥ Option"),
        "AltRight" if system == System::Windows => tr("right Alt"),
        // (Linux and ChromeOS: AltGr where the layout has one.)
        "AltRight" => "AltGr",
        "AltLeft" if mac => tr("left ⌥ Option"),
        "AltLeft" => tr("left Alt"),
        "ControlRight" if mac => tr("right ⌃ Control"),
        "ControlRight" => tr("right Ctrl"),
        "ControlLeft" if mac => tr("left ⌃ Control"),
        "ControlLeft" => tr("left Ctrl"),
        "ShiftRight" if mac => tr("right ⇧ Shift"),
        "ShiftRight" => tr("right Shift"),
        "ShiftLeft" if mac => tr("left ⇧ Shift"),
        "ShiftLeft" => tr("left Shift"),
        "MetaRight" | "OSRight" => tr("right ⌘ Command"),
        _ => tr("left ⌘ Command"),
    }
}

thread_local! {
    /// This device's record key, once read.
    static CHOSEN: RefCell<Option<RecordKey>> = const { RefCell::new(None) };
    /// Whether the settings are capturing a new one (the record key does nothing meanwhile).
    static CAPTURING: Cell<bool> = const { Cell::new(false) };
}

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok().flatten()
}

/// This device's record key.
pub fn current() -> RecordKey {
    CHOSEN.with(|chosen| {
        chosen
            .borrow_mut()
            .get_or_insert_with(|| {
                let kept = storage().and_then(|s| s.get_item(ITEM).ok().flatten());
                RecordKey::parse(kept.as_deref(), System::here())
            })
            .clone()
    })
}

/// Keeps this device's record key (the default: nothing kept).
fn keep(key: &RecordKey) {
    if let Some(s) = storage() {
        let _ = if *key == RecordKey::default() {
            s.remove_item(ITEM)
        } else {
            s.set_item(ITEM, &serde_json::to_string(key).unwrap_or_default())
        };
    }
    CHOSEN.with(|chosen| *chosen.borrow_mut() = Some(key.clone()));
}

/// A tap of the key, as `Taps` hears it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tap {
    /// A tap with none just before it (or the first one already used).
    Single,
    /// The second of two quick taps.
    Double,
}

/// Tells taps from holds and chords, and double taps from single ones, out of the keys' events. A combination's tap is
/// its key's, pressed with exactly its modifiers.
#[derive(Debug, Default)]
pub struct Taps {
    /// When the key went down, while it is held.
    down: Option<f64>,
    /// Whether another key (or the pointer) was pressed while the key was held: then it is not a tap.
    chord: bool,
    /// When the last tap ended, while a second one may make it a double.
    last: Option<f64>,
    /// Whether the press under way began soon enough after the last tap to make a double.
    follows: bool,
}

impl Taps {
    /// A key went down (`repeat`: the system repeating a held key) at `at` milliseconds, with `mods` held. Whether it is
    /// the record key's own, to be kept from the page (a key that is not a modifier alone, which would type or act).
    pub fn down(&mut self, key: &RecordKey, code: &str, mods: Mods, repeat: bool, at: f64) -> bool {
        let lone = key.lone_modifier();
        if code == key.code && (lone || mods == key.mods) {
            if !(repeat || self.down.is_some()) {
                self.follows = self.last.is_some_and(|last| at - last <= GAP_MS);
                self.down = Some(at);
                self.chord = false;
            }
            return !lone;
        }
        // (A combination's modifiers come and go around its key. Windows sends a left Control before AltGr's own.)
        let passes = is_modifier(code) && (!lone || code == "ControlLeft");
        if self.down.is_some() {
            if !(is_modifier(code) && !lone) {
                self.chord = true;
            }
        } else if !passes {
            // (Another key between two taps: they are not a double.)
            self.last = None;
        }
        false
    }

    /// A key came up at `at` milliseconds: the key's tap, if it was one.
    pub fn up(&mut self, key: &RecordKey, code: &str, at: f64) -> Option<Tap> {
        if code != key.code {
            return None;
        }
        let down = self.down.take()?;
        if self.chord || at - down > TAP_MS {
            self.last = None;
            return None;
        }
        if self.follows {
            self.last = None;
            self.follows = false;
            Some(Tap::Double)
        } else {
            self.last = Some(at);
            Some(Tap::Single)
        }
    }

    /// The pointer pressed: a press under way is no tap, and a tap before it starts no double.
    pub fn pointer(&mut self) {
        if self.down.is_some() {
            self.chord = true;
        }
        self.last = None;
    }

    /// Forgets everything: the page lost focus (a key's release may never come), or a tap was used.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Listens for the record key over the whole page, for as long as it lives (`App`).
pub fn install(store: Store, recorder: Recorder) {
    let system = System::here();
    if system == System::Touch {
        return;
    }
    let Some(window) = web_sys::window() else { return };
    let taps = Rc::new(RefCell::new(Taps::default()));
    let scope = use_current_scope();
    crate::attachments::learn_microphone_granted();

    let on_down = {
        let taps = taps.clone();
        Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(move |e: web_sys::KeyboardEvent| {
            if CAPTURING.get() {
                return;
            }
            if taps.borrow_mut().down(&current(), &e.code(), Mods::of(&e), e.repeat(), e.time_stamp()) {
                // (A key that would type or act: it records, and nothing else.)
                e.prevent_default();
                e.stop_propagation();
            }
        })
    };
    let on_up = {
        let taps = taps.clone();
        Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(move |e: web_sys::KeyboardEvent| {
            if CAPTURING.get() {
                return;
            }
            let key = current();
            let code = e.code();
            if code == key.code && (!key.lone_modifier() || (system == System::Windows && code.starts_with("Alt"))) {
                // (A lone Alt's release opens the browser's menu on Windows.)
                e.prevent_default();
            }
            let Some(tap) = taps.borrow_mut().up(&key, &code, e.time_stamp()) else { return };
            scope.run_in(|| {
                // A recording under way: one tap puts it in its message box.
                if untrack(|| recorder.recording_in()).is_some() {
                    taps.borrow_mut().reset();
                    recorder.keep();
                } else if tap == Tap::Double || key.press == Press::Single {
                    crate::composer::record_with_key(store);
                } else {
                    // (A first tap: the microphone opens now, so the second records from the first word.)
                    crate::attachments::warm_microphone();
                }
            });
        })
    };
    let on_pointer = {
        let taps = taps.clone();
        Closure::<dyn FnMut()>::new(move || taps.borrow_mut().pointer())
    };
    let on_blur = Closure::<dyn FnMut()>::new(move || taps.borrow_mut().reset());

    // (Captured, so a field that stops a key's event on its way still lets the record key hear it.)
    let _ = window.add_event_listener_with_callback_and_bool("keydown", on_down.as_ref().unchecked_ref(), true);
    let _ = window.add_event_listener_with_callback_and_bool("keyup", on_up.as_ref().unchecked_ref(), true);
    let _ = window.add_event_listener_with_callback_and_bool("pointerdown", on_pointer.as_ref().unchecked_ref(), true);
    let _ = window.add_event_listener_with_callback("blur", on_blur.as_ref().unchecked_ref());
    // They live as long as the page.
    on_down.forget();
    on_up.forget();
    on_pointer.forget();
    on_blur.forget();
}

/// A new record key, as the keys pressed in the settings make it: a key that is not a modifier, with the modifiers
/// held then; or a modifier pressed and let go alone.
#[derive(Debug, Default)]
pub struct Capture {
    /// The modifiers held now.
    held: Vec<String>,
    /// The modifiers pressed since none was held.
    pressed: Vec<String>,
    /// Whether a key that is not a modifier was pressed since.
    keyed: bool,
}

impl Capture {
    /// A key went down (`key`: what the browser says it types): the combination, once a key that is not a modifier is.
    pub fn down(&mut self, code: &str, key: &str, mods: Mods) -> Option<RecordKey> {
        if is_modifier(code) {
            for list in [&mut self.held, &mut self.pressed] {
                if !list.iter().any(|c| c == code) {
                    list.push(code.to_owned());
                }
            }
            if code == "AltRight" {
                // (AltGr on Windows: the left Control just before it is the system's.)
                self.pressed.retain(|c| c != "ControlLeft");
            }
            return None;
        }
        self.keyed = true;
        // (What it types, for its name: a letter in upper case, a digit, a symbol; else its place's name.)
        let mut chars = key.chars();
        let name = match (chars.next(), chars.next()) {
            (Some(c), None) if !c.is_whitespace() => c.to_uppercase().collect(),
            _ => String::new(),
        };
        Some(RecordKey { code: code.to_owned(), mods, name, press: Press::default() })
    }

    /// A key came up: a modifier pressed and let go alone, once none is held any more.
    pub fn up(&mut self, code: &str) -> Option<RecordKey> {
        self.held.retain(|c| c != code);
        if !self.held.is_empty() {
            return None;
        }
        let alone = (!self.keyed && self.pressed.len() == 1).then(|| self.pressed[0].clone());
        self.pressed.clear();
        self.keyed = false;
        alone.map(|code| RecordKey { code, ..RecordKey::default() })
    }
}

/// The record key's choices for this device, in the Keyboard card: the key or combination, captured, and how it is
/// pressed. Nothing on a phone or a tablet.
pub fn record_key_controls() -> View {
    let system = System::here();
    if system == System::Touch {
        return view! {};
    }
    let chosen = create_signal(current());
    let capturing = create_signal(false);
    let problem = create_signal(None::<Refusal>);
    let capture = Rc::new(RefCell::new(Capture::default()));
    let save = move |key: RecordKey| {
        keep(&key);
        chosen.set(key);
    };
    let capture_now = move |on: bool| {
        CAPTURING.set(on);
        capturing.set(on);
        problem.set(None);
    };
    // A key or combination captured: kept, unless it is refused (then another is waited for).
    let offer = move |mut key: RecordKey| {
        key.press = chosen.with_untracked(|k| k.press);
        match key.refusal(system) {
            Some(why) => problem.set(Some(why)),
            None => {
                save(key);
                capture_now(false);
            }
        }
    };
    let alive = move || capturing.is_alive() && capturing.get_untracked();
    let on_down = {
        let capture = capture.clone();
        Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(move |e: web_sys::KeyboardEvent| {
            if !alive() {
                return;
            }
            // (While it captures, no key does anything else.)
            e.prevent_default();
            e.stop_propagation();
            if e.repeat() {
                return;
            }
            let mods = Mods::of(&e);
            if e.code() == "Escape" && mods.none() {
                capture.borrow_mut().reset();
                capture_now(false);
                return;
            }
            let found = capture.borrow_mut().down(&e.code(), &e.key(), mods);
            if let Some(key) = found {
                offer(key);
            }
        })
    };
    let on_up = {
        let capture = capture.clone();
        Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(move |e: web_sys::KeyboardEvent| {
            if !alive() {
                return;
            }
            e.prevent_default();
            e.stop_propagation();
            let found = capture.borrow_mut().up(&e.code());
            if let Some(key) = found {
                offer(key);
            }
        })
    };
    let on_blur = {
        let capture = capture.clone();
        Closure::<dyn FnMut()>::new(move || capture.borrow_mut().reset())
    };
    if let Some(window) = web_sys::window() {
        let _ = window.add_event_listener_with_callback_and_bool("keydown", on_down.as_ref().unchecked_ref(), true);
        let _ = window.add_event_listener_with_callback_and_bool("keyup", on_up.as_ref().unchecked_ref(), true);
        let _ = window.add_event_listener_with_callback("blur", on_blur.as_ref().unchecked_ref());
    }
    on_cleanup(move || {
        CAPTURING.set(false);
        if let Some(window) = web_sys::window() {
            let _ = window.remove_event_listener_with_callback_and_bool("keydown", on_down.as_ref().unchecked_ref(), true);
            let _ = window.remove_event_listener_with_callback_and_bool("keyup", on_up.as_ref().unchecked_ref(), true);
            let _ = window.remove_event_listener_with_callback("blur", on_blur.as_ref().unchecked_ref());
        }
    });
    let toggle = {
        let capture = capture.clone();
        move |_| {
            capture.borrow_mut().reset();
            capture_now(!capturing.get_untracked());
        }
    };
    let reset = move |_| {
        let press = chosen.with_untracked(|k| k.press);
        save(RecordKey { press, ..RecordKey::default() });
    };
    let presses = vec![(Press::Double, tr("Double tap").to_owned()), (Press::Single, tr("Single press").to_owned())];
    let press_choice = crate::ui::choice(
        presses,
        move || Some(chosen.with(|k| k.press)),
        move |press| save(RecordKey { press, ..chosen.get_clone_untracked() }),
        "",
        tr("How it is pressed"),
        tr("How it is pressed"),
    );
    view! {
        div(class="space-y-1/2") {
            span(class="label") { (tr("Record with")) }
            div(class="flex flex-wrap items-center gap-1") {
                span(class="field w-auto font-mono text-sm", aria-live="polite") {
                    (move || if capturing.get() {
                        tr("Press the key or combination…").to_owned()
                    } else {
                        chosen.with(|k| k.label(system))
                    })
                }
                button(r#type="button", class="btn btn-glass", on:click=toggle) {
                    (move || if capturing.get() { tr("Cancel") } else { tr("Change") })
                }
                (move || if !capturing.get() && chosen.with(|k| k.code != RecordKey::default().code || !k.mods.none()) {
                    view! { button(r#type="button", class="btn btn-glass", on:click=reset) { (tr("Default")) } }
                } else {
                    view! {}
                })
            }
            (press_choice)
            (move || match problem.get() {
                Some(why) => view! { p(class="hint text-record") { (why.words()) } },
                None => view! {},
            })
            p(class="hint") {
                (tr("Starts a voice message in the message box last written in; while it records, it puts the recording in its message box. A letter, a digit or a symbol alone is refused, and so are the system's and the browser's shortcuts."))
            }
        }
    }
}

impl Capture {
    /// Forgets what was pressed (capturing starts again, or the page lost focus).
    fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tap(taps: &mut Taps, at: f64, held: f64) -> Option<Tap> {
        let key = RecordKey::default();
        taps.down(&key, &key.code, Mods { alt: true, ..Mods::default() }, false, at);
        taps.up(&key, &key.code, at + held)
    }

    fn down(taps: &mut Taps, code: &str, at: f64) {
        taps.down(&RecordKey::default(), code, Mods::default(), false, at);
    }

    fn up(taps: &mut Taps, code: &str, at: f64) -> Option<Tap> {
        taps.up(&RecordKey::default(), code, at)
    }

    fn combination(code: &str, mods: Mods) -> RecordKey {
        RecordKey { code: code.into(), mods, ..RecordKey::default() }
    }

    const CTRL_SHIFT: Mods = Mods { ctrl: true, alt: false, shift: true, meta: false };

    #[test]
    fn two_quick_taps_are_a_double() {
        let mut taps = Taps::default();
        assert_eq!(tap(&mut taps, 0.0, 80.0), Some(Tap::Single));
        assert_eq!(tap(&mut taps, 300.0, 80.0), Some(Tap::Double));
        // The double used both: a third starts over.
        assert_eq!(tap(&mut taps, 500.0, 80.0), Some(Tap::Single));
    }

    #[test]
    fn taps_too_far_apart_are_two_singles() {
        let mut taps = Taps::default();
        assert_eq!(tap(&mut taps, 0.0, 80.0), Some(Tap::Single));
        assert_eq!(tap(&mut taps, 600.0, 80.0), Some(Tap::Single));
        assert_eq!(tap(&mut taps, 800.0, 80.0), Some(Tap::Double));
    }

    #[test]
    fn a_held_key_is_no_tap() {
        let mut taps = Taps::default();
        let key = RecordKey::default();
        down(&mut taps, "AltRight", 0.0);
        taps.down(&key, "AltRight", Mods::default(), true, 200.0);
        taps.down(&key, "AltRight", Mods::default(), true, 300.0);
        assert_eq!(up(&mut taps, "AltRight", 900.0), None);
        // Nor does a hold make the next tap a double.
        assert_eq!(tap(&mut taps, 1000.0, 80.0), Some(Tap::Single));
    }

    #[test]
    fn a_chord_is_no_tap() {
        let mut taps = Taps::default();
        assert_eq!(tap(&mut taps, 0.0, 80.0), Some(Tap::Single));
        // AltGr+E (€) right after: not a tap, and no double.
        down(&mut taps, "AltRight", 200.0);
        down(&mut taps, "KeyE", 230.0);
        up(&mut taps, "KeyE", 260.0);
        assert_eq!(up(&mut taps, "AltRight", 280.0), None);
        assert_eq!(tap(&mut taps, 400.0, 80.0), Some(Tap::Single));
    }

    #[test]
    fn typing_between_taps_breaks_the_double() {
        let mut taps = Taps::default();
        assert_eq!(tap(&mut taps, 0.0, 80.0), Some(Tap::Single));
        down(&mut taps, "KeyA", 150.0);
        assert_eq!(tap(&mut taps, 250.0, 80.0), Some(Tap::Single));
    }

    #[test]
    fn windows_altgr_sends_a_left_control_first() {
        let mut taps = Taps::default();
        down(&mut taps, "ControlLeft", 0.0);
        assert_eq!(tap(&mut taps, 0.0, 80.0), Some(Tap::Single));
        down(&mut taps, "ControlLeft", 250.0);
        assert_eq!(tap(&mut taps, 250.0, 80.0), Some(Tap::Double));
    }

    #[test]
    fn a_click_breaks_the_double() {
        let mut taps = Taps::default();
        assert_eq!(tap(&mut taps, 0.0, 80.0), Some(Tap::Single));
        taps.pointer();
        assert_eq!(tap(&mut taps, 200.0, 80.0), Some(Tap::Single));
    }

    #[test]
    fn a_combination_taps_with_exactly_its_modifiers() {
        let key = combination("KeyL", CTRL_SHIFT);
        let mut taps = Taps::default();
        // Its modifiers first, then its key, which is kept from the page.
        assert!(!taps.down(&key, "ControlLeft", Mods { ctrl: true, ..Mods::default() }, false, 0.0));
        assert!(!taps.down(&key, "ShiftLeft", CTRL_SHIFT, false, 10.0));
        assert!(taps.down(&key, "KeyL", CTRL_SHIFT, false, 20.0));
        assert_eq!(taps.up(&key, "KeyL", 90.0), Some(Tap::Single));
        // Its modifiers let go and pressed again between the two: still a double.
        taps.down(&key, "ShiftLeft", CTRL_SHIFT, false, 150.0);
        assert!(taps.down(&key, "KeyL", CTRL_SHIFT, false, 200.0));
        assert_eq!(taps.up(&key, "KeyL", 260.0), Some(Tap::Double));
        // Its key with other modifiers, or none, is not it: it types or acts as usual.
        assert!(!taps.down(&key, "KeyL", Mods { ctrl: true, ..Mods::default() }, false, 1000.0));
        assert_eq!(taps.up(&key, "KeyL", 1050.0), None);
        assert!(!taps.down(&key, "KeyL", Mods::default(), false, 1100.0));
        // Another key while it is held: no tap.
        assert!(taps.down(&key, "KeyL", CTRL_SHIFT, false, 2000.0));
        taps.down(&key, "KeyK", CTRL_SHIFT, false, 2010.0);
        assert_eq!(taps.up(&key, "KeyL", 2050.0), None);
    }

    #[test]
    fn letters_digits_symbols_and_shortcuts_are_refused() {
        let (mac, windows, linux) = (System::Mac, System::Windows, System::Linux);
        let lone = |code: &str| combination(code, Mods::default());
        let ctrl = Mods { ctrl: true, ..Mods::default() };
        let shift = Mods { shift: true, ..Mods::default() };
        let alt = Mods { alt: true, ..Mods::default() };
        let cmd_shift = Mods { meta: true, shift: true, ..Mods::default() };
        let ctrl_alt = Mods { ctrl: true, alt: true, ..Mods::default() };
        // Lone letters, digits, symbols, the keys that move or write, and with Shift alone: they type.
        for code in ["KeyA", "Digit1", "Slash", "Space", "Enter", "ArrowLeft", "Tab", "Escape", "Numpad5"] {
            for system in [mac, windows, linux] {
                assert_eq!(lone(code).refusal(system), Some(Refusal::Types), "{code}");
                assert_eq!(combination(code, shift).refusal(system), Some(Refusal::Types), "{code}");
            }
        }
        // Option types on a Mac, AltGr (Ctrl+Alt) on Windows; Alt alone opens menus elsewhere.
        assert_eq!(combination("KeyE", alt).refusal(mac), Some(Refusal::Types));
        assert_eq!(combination("KeyE", Mods { alt: true, shift: true, ..Mods::default() }).refusal(mac), Some(Refusal::Types));
        assert_eq!(combination("KeyE", ctrl_alt).refusal(windows), Some(Refusal::Types));
        assert_eq!(combination("KeyE", alt).refusal(linux), Some(Refusal::Shortcut));
        // One modifier with a key, and the well-known shortcuts.
        assert_eq!(combination("KeyM", ctrl).refusal(linux), Some(Refusal::Shortcut));
        assert_eq!(combination("KeyM", Mods { meta: true, ..Mods::default() }).refusal(mac), Some(Refusal::Shortcut));
        assert_eq!(combination("KeyT", CTRL_SHIFT).refusal(windows), Some(Refusal::Shortcut));
        assert_eq!(combination("Digit4", cmd_shift).refusal(mac), Some(Refusal::Shortcut));
        assert_eq!(combination("KeyT", ctrl_alt).refusal(linux), Some(Refusal::Shortcut));
        assert_eq!(combination("Tab", ctrl).refusal(windows), Some(Refusal::Shortcut));
        assert_eq!(combination("Space", Mods { meta: true, ..Mods::default() }).refusal(mac), Some(Refusal::Shortcut));
        assert_eq!(combination("F4", alt).refusal(windows), Some(Refusal::Shortcut));
        for code in ["F5", "F11", "F12", "PrintScreen", "AudioVolumeUp"] {
            assert_eq!(lone(code).refusal(linux), Some(Refusal::Shortcut), "{code}");
        }
        // The Windows key and Super, alone or with others, are the system's; Command is not.
        assert_eq!(lone("MetaLeft").refusal(windows), Some(Refusal::Shortcut));
        assert_eq!(
            combination("KeyL", Mods { meta: true, ctrl: true, ..Mods::default() }).refusal(linux),
            Some(Refusal::Shortcut)
        );
        assert_eq!(lone("MetaRight").refusal(mac), None);
        // Modifiers pressed together, without a key: refused.
        assert_eq!(combination("ShiftLeft", ctrl).refusal(windows), Some(Refusal::Shortcut));
        // What is free: a modifier alone, a free function key, Pause, two modifiers with a key nobody keeps.
        for (key, system) in [
            (RecordKey::default(), windows),
            (lone("ControlRight"), linux),
            (lone("F8"), mac),
            (combination("F9", ctrl), linux),
            (lone("Pause"), windows),
            (combination("KeyL", CTRL_SHIFT), windows),
            (combination("KeyL", cmd_shift), mac),
            (combination("KeyK", ctrl_alt), linux),
            (combination("KeyK", Mods { ctrl: true, alt: true, shift: true, meta: false }), linux),
        ] {
            assert_eq!(key.refusal(system), None, "{key:?} on {system:?}");
        }
    }

    #[test]
    fn a_new_key_is_captured() {
        let mut capture = Capture::default();
        // A modifier pressed and let go alone.
        assert_eq!(capture.down("ControlRight", "Control", Mods { ctrl: true, ..Mods::default() }), None);
        assert_eq!(capture.up("ControlRight"), Some(combination("ControlRight", Mods::default())));
        // AltGr on Windows: the system's left Control first.
        capture.down("ControlLeft", "Control", Mods { ctrl: true, ..Mods::default() });
        capture.down("AltRight", "AltGraph", Mods { ctrl: true, alt: true, ..Mods::default() });
        assert_eq!(capture.up("ControlLeft"), None);
        assert_eq!(capture.up("AltRight"), Some(RecordKey::default()));
        // A combination, named by what it types.
        capture.down("ControlLeft", "Control", Mods { ctrl: true, ..Mods::default() });
        capture.down("ShiftLeft", "Shift", CTRL_SHIFT);
        let key = capture.down("KeyL", "l", CTRL_SHIFT).unwrap();
        assert_eq!(key, RecordKey { name: "L".into(), ..combination("KeyL", CTRL_SHIFT) });
        // Letting go of its keys gives nothing more.
        assert_eq!(capture.up("KeyL"), None);
        assert_eq!(capture.up("ShiftLeft"), None);
        assert_eq!(capture.up("ControlLeft"), None);
        // Two modifiers together and no key: nothing.
        capture.down("ControlLeft", "Control", Mods { ctrl: true, ..Mods::default() });
        capture.down("ShiftLeft", "Shift", CTRL_SHIFT);
        assert_eq!(capture.up("ShiftLeft"), None);
        assert_eq!(capture.up("ControlLeft"), None);
        // A key alone, named by its place when it types nothing to show.
        let space = capture.down("Space", " ", Mods::default()).unwrap();
        assert_eq!((space.name.as_str(), space.key_name()), ("", "Space".to_owned()));
    }

    #[test]
    fn the_key_says_itself_as_the_device_has_it() {
        let key = RecordKey::default();
        assert_eq!(key.label(System::Mac), "right ⌥ Option");
        assert_eq!(key.label(System::Windows), "right Alt");
        assert_eq!(key.label(System::Linux), "AltGr");
        assert_eq!(key.start_hint(System::Mac).unwrap(), "Double-tap right ⌥ Option");
        assert_eq!(key.stop_hint(System::Linux).unwrap(), "Tap AltGr");
        assert_eq!(key.start_hint(System::Touch), None);
        let combo = RecordKey { name: "L".into(), press: Press::Single, ..combination("KeyL", CTRL_SHIFT) };
        assert_eq!(combo.label(System::Windows), "Ctrl+Shift+L");
        assert_eq!(combo.start_hint(System::Windows).unwrap(), "Press Ctrl+Shift+L");
        let mac = RecordKey { mods: Mods { meta: true, shift: true, ..Mods::default() }, ..combo.clone() };
        assert_eq!(mac.label(System::Mac), "⇧⌘L");
        assert_eq!(RecordKey { press: Press::Double, ..mac }.start_hint(System::Mac).unwrap(), "Press ⇧⌘L twice");
        assert_eq!(combination("F8", Mods::default()).label(System::Linux), "F8");
    }

    #[test]
    fn the_key_reads_back() {
        let combo = RecordKey { name: "L".into(), press: Press::Single, ..combination("KeyL", CTRL_SHIFT) };
        let kept = serde_json::to_string(&combo).unwrap();
        assert_eq!(RecordKey::parse(Some(&kept), System::Windows), combo);
        // Nothing kept, what cannot be read, or a key refused here: the default.
        assert_eq!(RecordKey::parse(None, System::Mac), RecordKey::default());
        assert_eq!(RecordKey::parse(Some("not json"), System::Mac), RecordKey::default());
        let letter = serde_json::to_string(&combination("KeyA", Mods::default())).unwrap();
        assert_eq!(RecordKey::parse(Some(&letter), System::Linux), RecordKey::default());
        assert_eq!(RecordKey::parse(Some(r#"{"code": "ControlRight"}"#), System::Linux).code, "ControlRight");
    }

    #[test]
    fn the_system_from_the_browser() {
        let mac = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Safari/605.1.15";
        assert_eq!(System::of(mac, 0), System::Mac);
        assert_eq!(System::of(mac, 5), System::Touch);
        assert_eq!(System::of("Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/131", 0), System::Windows);
        assert_eq!(System::of("Mozilla/5.0 (X11; Linux x86_64) Firefox/133", 0), System::Linux);
        assert_eq!(System::of("Mozilla/5.0 (Linux; Android 14; Pixel 8) Mobile", 5), System::Touch);
        assert_eq!(System::of("Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X)", 5), System::Touch);
    }
}
