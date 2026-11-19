//! The sidebar's width, on a computer: the person drags its edge (the gap beside it) to widen or narrow it, or moves the
//! edge with the arrow keys once it has the keyboard; a double click puts back the usual width. The width is kept on
//! this device and set on the page's root as `--sidebar-chosen` (index.html sets it before the first paint, so nothing
//! moves as the page loads); themes.css keeps it within bounds as `--sidebar-width`, which the sidebar, its edge and the
//! main area beside it follow. On a phone, or in a window as narrow, the sidebar is a drawer and none of this applies.
//! On a computer it always stays: it is never put away, only made wider or narrower.

use std::{cell::Cell, rc::Rc};

use sycamore::prelude::*;
use wasm_bindgen::{JsCast, closure::Closure};

/// Where the width is kept on this device (index.html reads it too).
const KEY: &str = "polybius-sidebar-width";
/// The root's property the chosen width is set on (themes.css bounds it into `--sidebar-width`).
const PROPERTY: &str = "--sidebar-chosen";
/// The usual width; the least, where pictures, names and tags still fit; the most; and the most as a share of the
/// window. (themes.css says the same, in `--sidebar-width`.)
pub const USUAL_PX: f64 = 272.0;
pub const LEAST_PX: f64 = 220.0;
pub const MOST_PX: f64 = 420.0;
pub const MOST_SHARE: f64 = 0.4;
/// How far an arrow key moves the edge, and with Shift held.
const STEP_PX: f64 = 8.0;
const LONG_STEP_PX: f64 = 40.0;

/// The most the sidebar may take in a window this wide.
pub fn most(window: f64) -> f64 {
    let share = window * MOST_SHARE;
    if share.is_finite() { share.clamp(LEAST_PX, MOST_PX) } else { MOST_PX }
}

/// A width kept within bounds in a window this wide, in whole pixels.
pub fn bounded(width: f64, window: f64) -> f64 {
    let width = if width.is_nan() { USUAL_PX } else { width };
    width.clamp(LEAST_PX, most(window)).round()
}

/// A width as kept on the device: none if there is none, or it is not one.
pub fn parse(text: Option<&str>) -> Option<f64> {
    text?.trim().parse::<f64>().ok().filter(|width| width.is_finite() && *width > 0.0)
}

/// What to keep on the device for a width: nothing for the usual one, so the device follows it should it change.
pub fn kept(width: f64) -> Option<String> {
    ((width - USUAL_PX).abs() >= 0.5).then(|| format!("{width:.0}"))
}

/// Where the next width goes from the keyboard, from the width now: none for a key that moves nothing.
pub fn after_key(key: &str, long: bool, now: f64, window: f64) -> Option<f64> {
    let step = if long { LONG_STEP_PX } else { STEP_PX };
    let wanted = match key {
        "ArrowLeft" => now - step,
        "ArrowRight" => now + step,
        "Home" => LEAST_PX,
        "End" => most(window),
        _ => return None,
    };
    Some(bounded(wanted, window))
}

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok().flatten()
}

fn window_width() -> f64 {
    web_sys::window().and_then(|w| w.inner_width().ok()).and_then(|w| w.as_f64()).unwrap_or(f64::INFINITY)
}

fn root() -> Option<web_sys::HtmlElement> {
    web_sys::window()?.document()?.document_element()?.dyn_into().ok()
}

/// The width kept on this device, else the usual one, within bounds for the window now.
fn chosen() -> f64 {
    let stored = storage().and_then(|s| s.get_item(KEY).ok().flatten());
    bounded(parse(stored.as_deref()).unwrap_or(USUAL_PX), window_width())
}

/// The sidebar's width as it shows (mid-glide, say), if it is in the page.
fn shown() -> Option<f64> {
    let document = web_sys::window()?.document()?;
    let pane = document.query_selector(".sidebar-pane").ok()??;
    Some(pane.get_bounding_client_rect().width())
}

/// Sets the width on the root: the sidebar and the main area follow (without a glide while dragged).
fn apply(width: f64) {
    if let Some(root) = root() {
        let _ = root.style().set_property(PROPERTY, &format!("{width:.0}px"));
    }
}

/// Keeps the width on this device.
fn keep(width: f64) {
    if let Some(storage) = storage() {
        let _ = match kept(width) {
            Some(text) => storage.set_item(KEY, &text),
            None => storage.remove_item(KEY),
        };
    }
}

/// Marks the root while the edge is dragged: the panes keep up at once, and nothing else reacts (styles.css).
fn mark_dragging(on: bool) {
    if let Some(root) = root() {
        let _ = if on { root.set_attribute("data-resizing", "") } else { root.remove_attribute("data-resizing") };
    }
}

/// A drag under way, and the frame it waits for.
#[derive(Default)]
struct Edge {
    /// Where the pointer went down, and the width then.
    grabbed: Cell<Option<(f64, f64)>>,
    /// The width to set at the next frame, if one is asked for.
    next: Cell<Option<f64>>,
    /// The last width set by the drag, to keep once it ends.
    last: Cell<Option<f64>>,
}

/// The sidebar's edge on a computer: the gap beside it, which a drag or the arrow keys move.
#[component]
pub fn SidebarEdge() -> View {
    let now = create_signal(chosen());
    let most_now = create_signal(most(window_width()));
    let edge = Rc::new(Edge::default());
    // Measured when the edge is grabbed or gets the keyboard: the window may have changed size since.
    let measure = move || {
        let window = window_width();
        most_now.set(most(window));
        now.set(shown().map_or_else(|| bounded(now.get_untracked(), window), |w| bounded(w, window)));
    };
    // Sets a width at the next frame, at most once a frame, however many moves come in between.
    let at_next_frame = {
        let edge = edge.clone();
        move |width: f64| {
            if edge.next.replace(Some(width)).is_some() {
                return;
            }
            let edge = edge.clone();
            let frame = Closure::once_into_js(move || {
                if let Some(width) = edge.next.take() {
                    apply(width);
                    edge.last.set(Some(width));
                    if now.is_alive() {
                        now.set(width);
                    }
                }
            });
            if let Some(window) = web_sys::window() {
                let _ = window.request_animation_frame(frame.unchecked_ref());
            }
        }
    };
    let on_grab = {
        let edge = edge.clone();
        move |e: web_sys::PointerEvent| {
            if e.button() != 0 || crate::store::narrow() {
                return;
            }
            measure();
            let width = now.get_untracked();
            if let Some(handle) = e.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) {
                let _ = handle.set_pointer_capture(e.pointer_id());
            }
            // (No text is selected as the pointer goes down, and the sidebar stays where it shows, mid-glide or not.)
            e.prevent_default();
            mark_dragging(true);
            apply(width);
            edge.grabbed.set(Some((f64::from(e.client_x()), width)));
            edge.last.set(None);
        }
    };
    let on_drag = {
        let edge = edge.clone();
        move |e: web_sys::PointerEvent| {
            let Some((from_x, from_width)) = edge.grabbed.get() else { return };
            at_next_frame(bounded(from_width + f64::from(e.client_x()) - from_x, window_width()));
        }
    };
    // Lets go (the pointer lifted, or the browser took it away): the last width is set at once and kept.
    let on_drop = {
        let edge = edge.clone();
        move |_: web_sys::PointerEvent| {
            if edge.grabbed.take().is_none() {
                return;
            }
            if let Some(width) = edge.next.take() {
                apply(width);
                edge.last.set(Some(width));
                now.set(width);
            }
            mark_dragging(false);
            if let Some(width) = edge.last.take() {
                keep(width);
            }
        }
    };
    let on_lost = on_drop.clone();
    let on_cancel = on_drop.clone();
    // Back to the usual width, gliding there (and kept so: the device follows the usual width again).
    let reset = move |_: web_sys::MouseEvent| {
        if let Some(root) = root() {
            let _ = root.style().remove_property(PROPERTY);
        }
        keep(USUAL_PX);
        now.set(bounded(USUAL_PX, window_width()));
    };
    let on_key = move |e: web_sys::KeyboardEvent| {
        if crate::store::narrow() || e.alt_key() || e.ctrl_key() || e.meta_key() {
            return;
        }
        let window = window_width();
        let Some(width) = after_key(&e.key(), e.shift_key(), bounded(now.get_untracked(), window), window) else {
            return;
        };
        e.prevent_default();
        most_now.set(most(window));
        apply(width);
        keep(width);
        now.set(width);
    };

    view! {
        div(
            class="sidebar-edge",
            role="separator",
            tabindex="0",
            aria-orientation="vertical",
            aria-label=crate::i18n::tr("The menu's width"),
            aria-valuemin=format!("{LEAST_PX:.0}"),
            aria-valuemax=move || format!("{:.0}", most_now.get()),
            aria-valuenow=move || format!("{:.0}", now.get()),
            on:pointerdown=on_grab,
            on:pointermove=on_drag,
            on:pointerup=on_drop,
            on:pointercancel=on_cancel,
            on:lostpointercapture=on_lost,
            on:dblclick=reset,
            on:keydown=on_key,
            on:focus=move |_| measure(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths_stay_within_bounds() {
        assert_eq!(bounded(300.0, 1600.0), 300.0);
        assert_eq!(bounded(100.0, 1600.0), LEAST_PX);
        assert_eq!(bounded(900.0, 1600.0), MOST_PX);
        assert_eq!(bounded(301.4, 1600.0), 301.0);
        assert_eq!(bounded(f64::NAN, 1600.0), USUAL_PX);
        assert_eq!(bounded(f64::INFINITY, 1600.0), MOST_PX);
    }

    #[test]
    fn a_narrow_window_lowers_the_most() {
        // Two fifths of the window, between the least and the most.
        assert_eq!(most(800.0), 320.0);
        assert_eq!(bounded(400.0, 800.0), 320.0);
        assert_eq!(most(2000.0), MOST_PX);
        // Never under the least, nor undone by a window of no known width.
        assert_eq!(most(400.0), LEAST_PX);
        assert_eq!(most(f64::INFINITY), MOST_PX);
        assert_eq!(most(f64::NAN), MOST_PX);
    }

    #[test]
    fn only_widths_are_read_back() {
        assert_eq!(parse(Some("300")), Some(300.0));
        assert_eq!(parse(Some(" 310.5 ")), Some(310.5));
        assert_eq!(parse(None), None);
        assert_eq!(parse(Some("")), None);
        assert_eq!(parse(Some("wide")), None);
        assert_eq!(parse(Some("-40")), None);
        assert_eq!(parse(Some("NaN")), None);
        assert_eq!(parse(Some("inf")), None);
    }

    #[test]
    fn the_usual_width_is_not_kept() {
        assert_eq!(kept(USUAL_PX), None);
        assert_eq!(kept(272.2), None);
        assert_eq!(kept(300.0).as_deref(), Some("300"));
        assert_eq!(kept(LEAST_PX).as_deref(), Some("220"));
    }

    #[test]
    fn keys_move_the_edge() {
        assert_eq!(after_key("ArrowRight", false, 272.0, 1600.0), Some(280.0));
        assert_eq!(after_key("ArrowLeft", false, 272.0, 1600.0), Some(264.0));
        assert_eq!(after_key("ArrowRight", true, 272.0, 1600.0), Some(312.0));
        assert_eq!(after_key("ArrowLeft", false, LEAST_PX, 1600.0), Some(LEAST_PX));
        assert_eq!(after_key("ArrowRight", true, 400.0, 1600.0), Some(MOST_PX));
        assert_eq!(after_key("Home", false, 300.0, 1600.0), Some(LEAST_PX));
        assert_eq!(after_key("End", false, 300.0, 900.0), Some(360.0));
        assert_eq!(after_key("ArrowUp", false, 300.0, 1600.0), None);
        assert_eq!(after_key("Enter", false, 300.0, 1600.0), None);
    }

    #[test]
    fn the_styles_and_the_page_agree() {
        // themes.css bounds the chosen width as this module does, from the same numbers.
        let bounds = format!(
            "--sidebar-width: clamp({LEAST_PX}px, var({PROPERTY}, {USUAL_PX}px), max({LEAST_PX}px, min({MOST_PX}px, {}vw)));",
            (MOST_SHARE * 100.0).round()
        );
        assert!(include_str!("../themes.css").contains(&bounds), "themes.css should hold {bounds}");
        // index.html sets the width kept before the first paint.
        let page = include_str!("../index.html");
        assert!(page.contains(&format!("localStorage.getItem(\"{KEY}\")")));
        assert!(page.contains(&format!("setProperty(\"{PROPERTY}\"")));
    }
}
