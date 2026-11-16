//! The page's view transitions: a quick cross-fade from one view to another (`ui::cross_fade`) and the slower one into
//! a new theme (`appearance.rs`), where the browser has them (`document.startViewTransition`), else the change at once.
//!
//! While one runs, the browser lays a picture of the page over it (`::view-transition`). A transition left hanging
//! would leave that picture there, and the page would look frozen; so one runs at a time and none outlasts its time:
//! a switch asked for while another is under way first ends that one (its change done if the browser had not done it
//! yet, so changes keep their order), and a short safety timer ends any that has not finished by itself. None starts
//! while the page is hidden (a browser may hold it until the page shows again). The picture never takes a click
//! (themes.css): a click meanwhile reaches the page under it.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use wasm_bindgen::{JsCast, JsValue, closure::Closure};

/// Which transition: a quick switch between views, or the slower fade into a new theme.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Switch,
    Theme,
}

impl Kind {
    /// How long it may run before it is ended, in milliseconds: its fade (themes.css: `--mid`, `--theme-change`) and
    /// time to spare for the page to be pictured and changed.
    pub const fn safety_ms(self) -> u32 {
        match self {
            Self::Switch => 1_000,
            Self::Theme => 2_000,
        }
    }

    /// Whether it fades at all where the person asks for less motion (a new theme is only colours fading).
    const fn under_reduced_motion(self) -> bool {
        matches!(self, Self::Theme)
    }
}

/// Whether a change should go through a view transition: the browser has them, the page shows, and no less motion is
/// asked for (unless the kind is only colours).
pub fn wanted(kind: Kind, has_api: bool, hidden: bool, reduced_motion: bool) -> bool {
    has_api && !hidden && (!reduced_motion || kind.under_reduced_motion())
}

/// A change handed to a transition, made once: by the browser when it has pictured the page, or sooner by whoever
/// needs it made (the next switch, the safety timer), whichever comes first.
#[derive(Clone)]
pub struct Handoff(Rc<Cell<Option<Change>>>);

/// A change to the page, made once.
type Change = Box<dyn FnOnce()>;

impl Handoff {
    pub fn new(change: impl FnOnce() + 'static) -> Self {
        Self(Rc::new(Cell::new(Some(Box::new(change)))))
    }

    /// Makes the change unless it was made already; says whether it made it now.
    pub fn run(&self) -> bool {
        match self.0.take() {
            Some(change) => {
                change();
                true
            }
            None => false,
        }
    }
}

/// The transition under way: which one, the browser's object for it, and its change.
struct Running {
    id: u32,
    transition: JsValue,
    handoff: Handoff,
}

thread_local! {
    static RUNNING: RefCell<Option<Running>> = const { RefCell::new(None) };
    static NEXT_ID: Cell<u32> = const { Cell::new(0) };
}

/// The mark on the root while a quick switch runs, for its shorter timing (themes.css).
const SWITCHING: &str = "data-switching";

fn root() -> Option<web_sys::Element> {
    web_sys::window()?.document()?.document_element()
}

fn unmark() {
    if let Some(root) = root() {
        let _ = root.remove_attribute(SWITCHING);
    }
}

/// Asks the browser to end a transition at once (its picture goes; the page shows as it is).
fn skip(transition: &JsValue) {
    let skip = js_sys::Reflect::get(transition, &JsValue::from_str("skipTransition"))
        .ok()
        .and_then(|f| f.dyn_into::<js_sys::Function>().ok());
    if let Some(skip) = skip {
        let _ = skip.call0(transition);
    }
}

/// Ends the transition under way, if any: its change made now if the browser had not made it yet, its picture gone.
pub fn finish_running() {
    // (Taken out first: the change may well ask for another transition.)
    let Some(running) = RUNNING.with_borrow_mut(Option::take) else { return };
    unmark();
    running.handoff.run();
    skip(&running.transition);
}

/// Ends the transition under way without making anything (for when the app's own code can no longer run: a panic).
/// Never panics itself.
pub fn drop_running() {
    let transition =
        RUNNING.try_with(|r| r.try_borrow().ok().and_then(|r| r.as_ref().map(|r| r.transition.clone()))).ok().flatten();
    if let Some(transition) = transition {
        skip(&transition);
    }
    unmark();
}

/// Takes the transition `id` off the books if it is still the one under way; says whether it was.
fn settle(id: u32) -> bool {
    RUNNING.with_borrow_mut(|r| {
        if r.as_ref().is_some_and(|r| r.id == id) {
            *r = None;
            true
        } else {
            false
        }
    })
}

/// Makes `change` through a view transition of `kind` where it can, else at once.
pub fn run(kind: Kind, change: impl FnOnce() + 'static) {
    // One at a time, in order.
    finish_running();
    let Some(window) = web_sys::window() else {
        change();
        return;
    };
    let Some(document) = window.document() else {
        change();
        return;
    };
    let start = js_sys::Reflect::get(&document, &JsValue::from_str("startViewTransition"))
        .ok()
        .and_then(|f| f.dyn_into::<js_sys::Function>().ok());
    let reduced = window.match_media("(prefers-reduced-motion: reduce)").ok().flatten().is_some_and(|q| q.matches());
    let Some(start) = start.filter(|_| wanted(kind, true, document.hidden(), reduced)) else {
        change();
        return;
    };
    let root = document.document_element();
    if let Some(root) = &root {
        let _ = if kind == Kind::Switch { root.set_attribute(SWITCHING, "") } else { root.remove_attribute(SWITCHING) };
    }
    let handoff = Handoff::new(change);
    let callback = {
        let handoff = handoff.clone();
        Closure::once_into_js(move || {
            handoff.run();
        })
    };
    let transition = match start.call1(&document, &callback) {
        Ok(transition) if transition.is_object() => transition,
        // (Refused, or a browser that answers oddly: the change goes at once.)
        _ => {
            unmark();
            handoff.run();
            return;
        }
    };
    let id = NEXT_ID.with(|n| {
        let id = n.get().wrapping_add(1);
        n.set(id);
        id
    });
    let finished = js_sys::Reflect::get(&transition, &JsValue::from_str("finished"))
        .ok()
        .and_then(|p| p.dyn_into::<js_sys::Promise>().ok());
    RUNNING.with_borrow_mut(|r| *r = Some(Running { id, transition, handoff }));
    // Never longer than its time.
    gloo_timers::callback::Timeout::new(kind.safety_ms(), move || {
        if RUNNING.with_borrow(|r| r.as_ref().is_some_and(|r| r.id == id)) {
            finish_running();
        }
    })
    .forget();
    wasm_bindgen_futures::spawn_local(async move {
        if let Some(finished) = finished {
            let _ = wasm_bindgen_futures::JsFuture::from(finished).await;
        }
        if settle(id) {
            unmark();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_is_made_once() {
        let made = Rc::new(Cell::new(0));
        let handoff = {
            let made = made.clone();
            Handoff::new(move || made.set(made.get() + 1))
        };
        let again = handoff.clone();
        assert!(handoff.run());
        assert!(!again.run());
        assert!(!handoff.run());
        assert_eq!(made.get(), 1);
    }

    #[test]
    fn transitions_only_where_they_belong() {
        assert!(wanted(Kind::Switch, true, false, false));
        assert!(!wanted(Kind::Switch, false, false, false));
        // A hidden page gets none: a browser may hold it until the page shows again.
        assert!(!wanted(Kind::Switch, true, true, false));
        assert!(!wanted(Kind::Theme, true, true, false));
        // Less motion asked for: views switch at once, a theme still fades (colours only).
        assert!(!wanted(Kind::Switch, true, false, true));
        assert!(wanted(Kind::Theme, true, false, true));
    }

    #[test]
    fn none_outlasts_its_fade() {
        // The safety timer comes after the fade it allows for (themes.css: --mid is 0.22s, --theme-change 0.8s).
        assert!(Kind::Switch.safety_ms() >= 3 * 220);
        assert!(Kind::Theme.safety_ms() >= 2 * 800);
    }
}
