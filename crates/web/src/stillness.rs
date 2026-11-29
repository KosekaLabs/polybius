//! Keeping still when no one looks. Polybius's endless animations (an agent's thinking dots, a red dot blinking, the
//! message box's breathing caret) sit under glass that blurs what is behind it, so each of their frames makes the
//! browser blur again, on the graphics card: sixty times a second, for as long as the page is open. While the page is
//! hidden or its window is not the one in use, the page is marked still (`data-still` on its root) and every animation
//! there waits where it is (`styles.css`), to go on the moment one comes back. And the message box's caret stops
//! breathing, shown whole, once no one has typed or touched anything for `CARET_REST_MS` (it breathes again at the next
//! key or touch).

use std::cell::Cell;

use wasm_bindgen::{JsCast, prelude::Closure};

/// How long after the last key or touch the caret stops breathing.
const CARET_REST_MS: u32 = 20_000;

thread_local! {
    /// The timer that rests the caret, renewed at each key or touch.
    static RESTING: Cell<Option<gloo_timers::callback::Timeout>> = const { Cell::new(None) };
}

/// Whether the page should keep still now: hidden, or its window not the one in use.
fn still_now() -> bool {
    let Some(document) = web_sys::window().and_then(|w| w.document()) else { return false };
    document.hidden() || !document.has_focus().unwrap_or(true)
}

/// Marks the root (`attribute`), or no longer.
fn mark(attribute: &str, on: bool) {
    let Some(root) = web_sys::window().and_then(|w| w.document()).and_then(|d| d.document_element()) else { return };
    let _ = if on { root.set_attribute(attribute, "") } else { root.remove_attribute(attribute) };
}

/// Someone typed or touched something: the caret breathes again, and rests a while after.
fn stirred() {
    mark("data-caret-rests", false);
    let timer = gloo_timers::callback::Timeout::new(CARET_REST_MS, || mark("data-caret-rests", true));
    RESTING.with(|resting| resting.set(Some(timer)));
}

/// Follows whether the page is looked at, for the page's life.
pub fn watch() {
    let Some(window) = web_sys::window() else { return };
    let Some(document) = window.document() else { return };
    let settle = Closure::<dyn FnMut()>::new(|| mark("data-still", still_now()));
    for event in ["focus", "blur"] {
        let _ = window.add_event_listener_with_callback(event, settle.as_ref().unchecked_ref());
    }
    let _ = document.add_event_listener_with_callback("visibilitychange", settle.as_ref().unchecked_ref());
    settle.forget(); // lives as long as the page
    let stir = Closure::<dyn FnMut()>::new(stirred);
    for event in ["keydown", "pointerdown"] {
        let _ = window.add_event_listener_with_callback(event, stir.as_ref().unchecked_ref());
    }
    stir.forget(); // lives as long as the page
    mark("data-still", still_now());
    stirred();
}
