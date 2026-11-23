//! The record key: on a computer, two quick taps of the right Option key (a Mac) or the right Alt key (AltGr on
//! Windows and Linux) start a voice message in the message box being written in (else the open conversation's), and
//! one tap puts the recording under way in its message box, as its record button does. A first tap opens the microphone
//! ahead (once it is granted), so the second records from the first word. Only taps count: the key
//! held down, or pressed with another key (AltGr+E for €, an Option shortcut), does nothing, nor does a single tap
//! while nothing records. The page hears keys only while it has focus. On Windows, a lone Alt tap would open the
//! browser's menu: the record key's never does. The record button says the key on hover, as this device has it.

use std::{cell::RefCell, rc::Rc};

use sycamore::prelude::*;
use wasm_bindgen::{JsCast, closure::Closure};

use crate::{attachments::Recorder, i18n::tr, store::Store};

/// The key, as the browser names its place on the keyboard (`KeyboardEvent.code`), whatever it types.
const KEY: &str = "AltRight";
/// The longest press that is a tap, in milliseconds: held longer, it is a hold.
const TAP_MS: f64 = 350.0;
/// The longest pause between the two taps of a double tap, in milliseconds (from the first's release).
const GAP_MS: f64 = 400.0;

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

    /// The record button's hint while nothing records, in the interface's language; none on a phone.
    pub fn start_hint(self) -> Option<&'static str> {
        Some(match self {
            Self::Mac => tr("Double-tap right ⌥ Option"),
            Self::Windows => tr("Double-tap right Alt"),
            Self::Linux => tr("Double-tap AltGr"),
            Self::Touch => return None,
        })
    }

    /// The record button's hint while it records.
    pub fn stop_hint(self) -> Option<&'static str> {
        Some(match self {
            Self::Mac => tr("Tap right ⌥ Option"),
            Self::Windows => tr("Tap right Alt"),
            Self::Linux => tr("Tap AltGr"),
            Self::Touch => return None,
        })
    }
}

/// A tap of the key, as `Taps` hears it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tap {
    /// A tap with none just before it (or the first one already used).
    Single,
    /// The second of two quick taps.
    Double,
}

/// Tells taps from holds and chords, and double taps from single ones, out of the keys' events.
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
    /// A key went down (`repeat`: the system repeating a held key) at `at` milliseconds.
    pub fn down(&mut self, code: &str, repeat: bool, at: f64) {
        if code == KEY {
            if repeat || self.down.is_some() {
                return;
            }
            self.follows = self.last.is_some_and(|last| at - last <= GAP_MS);
            self.down = Some(at);
            self.chord = false;
            return;
        }
        if self.down.is_some() {
            self.chord = true;
        } else if code != "ControlLeft" {
            // (Another key between two taps: they are not a double. Windows sends a left Control before AltGr's own.)
            self.last = None;
        }
    }

    /// A key came up at `at` milliseconds: the key's tap, if it was one.
    pub fn up(&mut self, code: &str, at: f64) -> Option<Tap> {
        if code != KEY {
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
            taps.borrow_mut().down(&e.code(), e.repeat(), e.time_stamp());
        })
    };
    let on_up = {
        let taps = taps.clone();
        Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(move |e: web_sys::KeyboardEvent| {
            let code = e.code();
            if code == KEY && system == System::Windows {
                // (A lone Alt's release opens the browser's menu on Windows.)
                e.prevent_default();
            }
            let Some(tap) = taps.borrow_mut().up(&code, e.time_stamp()) else { return };
            scope.run_in(|| {
                // A recording under way: one tap puts it in its message box.
                if untrack(|| recorder.recording_in()).is_some() {
                    taps.borrow_mut().reset();
                    recorder.keep();
                } else if tap == Tap::Double {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn tap(taps: &mut Taps, at: f64, held: f64) -> Option<Tap> {
        taps.down(KEY, false, at);
        taps.up(KEY, at + held)
    }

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
        taps.down(KEY, false, 0.0);
        taps.down(KEY, true, 200.0);
        taps.down(KEY, true, 300.0);
        assert_eq!(taps.up(KEY, 900.0), None);
        // Nor does a hold make the next tap a double.
        assert_eq!(tap(&mut taps, 1000.0, 80.0), Some(Tap::Single));
    }

    #[test]
    fn a_chord_is_no_tap() {
        let mut taps = Taps::default();
        assert_eq!(tap(&mut taps, 0.0, 80.0), Some(Tap::Single));
        // AltGr+E (€) right after: not a tap, and no double.
        taps.down(KEY, false, 200.0);
        taps.down("KeyE", false, 230.0);
        taps.up("KeyE", 260.0);
        assert_eq!(taps.up(KEY, 280.0), None);
        assert_eq!(tap(&mut taps, 400.0, 80.0), Some(Tap::Single));
    }

    #[test]
    fn typing_between_taps_breaks_the_double() {
        let mut taps = Taps::default();
        assert_eq!(tap(&mut taps, 0.0, 80.0), Some(Tap::Single));
        taps.down("KeyA", false, 150.0);
        assert_eq!(tap(&mut taps, 250.0, 80.0), Some(Tap::Single));
    }

    #[test]
    fn windows_altgr_sends_a_left_control_first() {
        let mut taps = Taps::default();
        taps.down("ControlLeft", false, 0.0);
        assert_eq!(tap(&mut taps, 0.0, 80.0), Some(Tap::Single));
        taps.down("ControlLeft", false, 250.0);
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
