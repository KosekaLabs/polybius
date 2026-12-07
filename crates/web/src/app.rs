//! The app's shell: the welcome screen before signing in; afterwards the sidebar (a floating pane: the space, its
//! channels and direct conversations, one's profile), the main area (a conversation or its files, the settings, or the
//! Server view), the thread in a pane of its own, and the dialogs over everything. The features are described in the
//! project's `Blueprint.md`.

use sycamore::prelude::*;

use crate::{
    appearance,
    channels::Dialogs,
    chat::{Conversation, Sidebar, ThreadPanel},
    i18n::tr,
    settings::Settings,
    store::{Pane, Phase, Screen, Store},
    ui::icon,
    welcome::Welcome,
};

/// How long the settings stay in the page once closed, so that opening them again is instant.
const SETTINGS_KEPT_MS: u32 = 60_000;

/// A problem (or a confirmation) to show, until it is dismissed.
fn notice(store: Store) -> View {
    // (Dismissed, it stays a moment, going as it came.)
    let (shown, leaving) = crate::ui::linger(move || store.notice.get_clone(), crate::ui::LEAVING_MS);
    let text = create_selector(move || shown.get_clone());
    view! { (move || notice_view(store, text.get_clone(), leaving)) }
}

/// A notice shows at the top, as Polybius's every notice does (under "Polybius was updated" when that shows), never
/// over the message box. It goes away by itself: a ring around its close button empties clockwise from 12 o'clock over 5 seconds
/// (`.toast-countdown`, styles.css), paused while a pointer rests on the notice or a finger holds it, and the notice
/// goes when it is empty. The button still closes it at once. A new notice starts its own ring.
fn notice_view(store: Store, text: Option<String>, leaving: ReadSignal<bool>) -> View {
    match text {
        Some(text) => {
            // (Only this notice's own ring: another may have taken its place meanwhile.)
            let shown = text.clone();
            let ended = move |_| {
                if store.notice.with_untracked(|now| now.as_deref() == Some(shown.as_str())) {
                    store.notice.set(None);
                }
            };
            view! {
                div(class=move || if leaving.get() { "toast glass leaving" } else { "toast glass" }, role="status") {
                    span(class="text-text") { (text) }
                    button(r#type="button", class="toast-close btn btn-icon btn-small", aria-label=tr("Dismiss"), on:click=move |_| store.notice.set(None)) {
                        svg("class"="toast-countdown", "viewBox"="0 0 36 36", "aria-hidden"="true") {
                            circle("cx"="18", "cy"="18", "r"="16.5", "pathLength"="100", on:animationend=ended)
                        }
                        (icon("close-circle", "h-[18px] w-[18px]"))
                    }
                }
            }
        }
        None => view! {},
    }
}

/// On a phone, a finger swiped from left to right across any view (a conversation, its thread or its Files, the Server
/// view, Settings) brings the sidebar in, as its button does, and one swiped from right to left across the sidebar puts
/// it away; the sidebar follows the finger, and once it lifts, goes the rest of the way (a third of the way, or a quick
/// flick) or back. Not where a swipe means something else: the message box, a field, a voice message's bar, a code
/// block, a table or anything else that scrolls sideways (whichever way the finger goes, even at its start), a chart
/// (whose point follows the finger), the terminal, a dialog (a whiteboard and a page are frames of their own, whose
/// touches the page never sees).
/// How the sidebar settles once a finger lets it go: in how long, and how fast it starts (the curve's first control
/// point's height, its first being at 0.22 of the time).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Settle {
    ms: f64,
    lift: f64,
}

/// The settle for `left` pixels still to go (of a `travel` in all), the finger leaving at `toward` px/ms toward where it
/// goes (negative: the other way). The time scales crisply with the remaining distance (140ms to 340ms over the whole
/// way), shorter when flicked; the curve always starts with an immediate ease-out slope (`lift >= 0.72`) so releasing
/// slowly past halfway never stalls or shivers before moving, and rises smoothly toward `1.0` with faster flicks.
fn settle(left: f64, toward: f64, travel: f64) -> Settle {
    const MIN_LIFT: f64 = 0.72;
    let share = (left / travel.max(1.0)).clamp(0.0, 1.0);
    let mut ms = 140.0 + 200.0 * share;
    if toward > 0.05 && left > 0.0 {
        ms = ms.min((2.4 * left / toward).max(110.0));
    }
    let start = if left > 0.5 { toward.max(0.0) * ms / left } else { 0.0 };
    let lift = if left <= 0.5 { MIN_LIFT } else { (MIN_LIFT + start * 0.14).clamp(MIN_LIFT, 1.0) };
    Settle { ms, lift }
}

/// Whether `element` or what holds it scrolls sideways (a tab strip, a list of chips, a wide table): a finger swiped
/// across it is its own, whichever way, and never the sidebar's. (More than a few pixels wider than it shows: a list
/// that scrolls up and down scrolls sideways too as far as CSS goes, and a pixel past its edge is no reason to take
/// its swipe. The page itself is no such thing.)
fn scrolls_sideways(element: &web_sys::Element) -> bool {
    const SLACK_PX: i32 = 8;
    let Some(window) = web_sys::window() else { return false };
    let mut at = Some(element.clone());
    while let Some(element) = at {
        if matches!(element.tag_name().as_str(), "BODY" | "HTML") {
            return false;
        }
        if element.scroll_width() > element.client_width() + SLACK_PX
            && window
                .get_computed_style(&element)
                .ok()
                .flatten()
                .and_then(|style| style.get_property_value("overflow-x").ok())
                .is_some_and(|overflow| matches!(overflow.as_str(), "auto" | "scroll" | "overlay"))
        {
            return true;
        }
        at = element.parent_element();
    }
    false
}

fn swipe_for_sidebar(store: Store) {
    use std::{
        cell::{Cell, RefCell},
        rc::Rc,
    };
    use wasm_bindgen::{JsCast, JsValue, closure::Closure};
    /// How far a finger moves before the gesture is read (sideways: the sidebar's; else a scroll), and how much more
    /// sideways than up or down it must go.
    const READ_PX: f64 = 10.0;
    const SLANT: f64 = 1.5;
    /// The share of the way, or the speed (px per ms) of a flick, past which the sidebar goes the rest of the way.
    const DECIDE_SHARE: f64 = 0.35;
    const FLICK_SPEED: f64 = 0.4;
    /// A finger on its way: where and when it went down, whether the sidebar was open, how far it travels, whether the
    /// gesture is the sidebar's (once read), and its last place and time (for the flick's speed).
    struct Swipe {
        x0: f64,
        y0: f64,
        open: bool,
        travel: f64,
        sideways: Option<bool>,
        last: (f64, f64),
        before: (f64, f64),
    }
    /// The first finger's place in a touch event (`changedTouches`, read without web-sys's touch types).
    fn spot(e: &web_sys::Event) -> Option<(f64, f64)> {
        let touches = js_sys::Reflect::get(e, &JsValue::from_str("changedTouches")).ok()?;
        let first = js_sys::Reflect::get(&touches, &JsValue::from_str("0")).ok().filter(JsValue::is_object)?;
        let x = js_sys::Reflect::get(&first, &JsValue::from_str("clientX")).ok()?.as_f64()?;
        let y = js_sys::Reflect::get(&first, &JsValue::from_str("clientY")).ok()?.as_f64()?;
        Some((x, y))
    }
    fn pane() -> Option<web_sys::HtmlElement> {
        web_sys::window()?.document()?.query_selector(".sidebar-pane").ok()??.dyn_into().ok()
    }
    /// The veil behind the sidebar, which comes in with how far the sidebar is in (`--veil`, 0 to 1: its blur and its
    /// tint, styles.css).
    fn veil() -> Option<web_sys::HtmlElement> {
        web_sys::window()?.document()?.query_selector(".sidebar-veil").ok()??.dyn_into().ok()
    }
    /// Lets go of the sidebar immediately (cancel/recovery): its own place and transition take over again.
    fn release() {
        if let Some(pane) = pane() {
            let _ = pane.remove_attribute("data-dragging");
            let _ = pane.style().remove_property("transform");
        }
        if let Some(veil) = veil() {
            let _ = veil.remove_attribute("data-dragging");
            let _ = veil.style().remove_property("opacity");
        }
    }
    let settle_seq: Rc<Cell<u32>> = Rc::default();
    // How the sidebar and its veil settle once the finger lifts (`--settle-time`, `--settle-curve` on each of them,
    // read by their transitions), then forgets it, so a tap on the menu button glides as usual. (On them alone: set
    // on the page's root, they made the whole page style itself anew as the finger lifted, and the sidebar stalled.)
    let settle_with = {
        let settle_seq = settle_seq.clone();
        move |motion: Settle| {
            let (time, curve) = (format!("{:.0}ms", motion.ms), format!("cubic-bezier(0.22, {:.3}, 0.36, 1)", motion.lift));
            let both: Vec<web_sys::HtmlElement> = [pane(), veil()].into_iter().flatten().collect();
            for element in &both {
                let _ = element.style().set_property("--settle-time", &time);
                let _ = element.style().set_property("--settle-curve", &curve);
            }
            let seq = settle_seq.get().wrapping_add(1);
            settle_seq.set(seq);
            let settle_seq = settle_seq.clone();
            let ms = motion.ms.ceil() as u32 + 50;
            gloo_timers::callback::Timeout::new(ms, move || {
                if settle_seq.get() != seq {
                    return;
                }
                for element in &both {
                    let _ = element.style().remove_property("--settle-time");
                    let _ = element.style().remove_property("--settle-curve");
                }
            })
            .forget();
        }
    };
    let Some(document) = web_sys::window().and_then(|w| w.document()) else { return };
    let swipe: Rc<RefCell<Option<Swipe>>> = Rc::default();
    let on_start = {
        let swipe = swipe.clone();
        Closure::<dyn FnMut(web_sys::Event)>::new(move |e: web_sys::Event| {
            // A drag whose end never came (the element under its finger was taken off the page meanwhile, and the page
            // never heard the finger lift) lets go of the sidebar now, which would else stay where it was left and take
            // no touch.
            if pane().is_some_and(|p| p.has_attribute("data-dragging")) {
                release();
            }
            let several = js_sys::Reflect::get(&e, &JsValue::from_str("touches"))
                .ok()
                .and_then(|t| js_sys::Reflect::get(&t, &JsValue::from_str("length")).ok())
                .and_then(|n| n.as_f64())
                .is_some_and(|n| n > 1.0);
            let elsewhere = e
                .target()
                .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
                .and_then(|el| {
                    el.closest(
                        "input, textarea, select, [contenteditable], .pbx, .pkb, [role='slider'], pre, table, .spark, .terminal-body",
                    )
                    .ok()
                    .flatten()
                })
                .is_some();
            let open = store.sidebar_open.get_untracked();
            let in_a_view = store.dialog.with_untracked(Option::is_none);
            // (Read last, only for a touch that may move it: it lays the page out.)
            let usable = crate::store::narrow()
                && !several
                && !elsewhere
                && (open || in_a_view)
                && !e.target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()).is_some_and(|el| scrolls_sideways(&el));
            // The way it travels: the pane's width and the gap it hides into past the window's edge. (Read only for a
            // touch that may move it: reading it lays the page out, which a key of Polybius's keyboard paid for at
            // every press.)
            let travel = || {
                pane().and_then(|p| {
                    let left = web_sys::window()?.get_computed_style(&p).ok()??.get_property_value("left").ok()?;
                    let left = left.trim_end_matches("px").parse::<f64>().ok()?;
                    Some(p.get_bounding_client_rect().width() + 2.0 * left)
                })
            };
            *swipe.borrow_mut() = match (usable, spot(&e)) {
                (true, Some((x0, y0))) if let Some(travel) = travel() => {
                    let now = js_sys::Date::now();
                    Some(Swipe { x0, y0, open, travel, sideways: None, last: (x0, now), before: (x0, now) })
                }
                _ => None,
            };
        })
    };
    let on_move = {
        let swipe = swipe.clone();
        Closure::<dyn FnMut(web_sys::Event)>::new(move |e: web_sys::Event| {
            let mut slot = swipe.borrow_mut();
            let (Some(s), Some((x, y))) = (slot.as_mut(), spot(&e)) else { return };
            let (dx, dy) = (x - s.x0, y - s.y0);
            if s.sideways.is_none() {
                if dx.abs() < READ_PX && dy.abs() < READ_PX {
                    return;
                }
                // Sideways and the right way (in when closed, out when open); anything else is a scroll.
                let theirs = dx.abs() > SLANT * dy.abs() && (dx > 0.0) != s.open;
                if !theirs {
                    *slot = None;
                    return;
                }
                s.sideways = Some(true);
                if let Some(pane) = pane() {
                    let _ = pane.set_attribute("data-dragging", "");
                }
                if let Some(veil) = veil() {
                    let _ = veil.set_attribute("data-dragging", "");
                }
            }
            s.before = s.last;
            s.last = (x, js_sys::Date::now());
            let shift = if s.open { dx.clamp(-s.travel, 0.0) } else { dx.clamp(0.0, s.travel) - s.travel };
            if let Some(pane) = pane() {
                let _ = pane.style().set_property("transform", &format!("translateX({shift:.1}px)"));
            }
            // (How far in it is: the veil fades in with it on the compositor.)
            if let Some(veil) = veil() {
                let _ = veil.style().set_property("opacity", &format!("{:.3}", (1.0 + shift / s.travel).clamp(0.0, 1.0)));
            }
        })
    };
    let on_end = {
        let swipe = swipe.clone();
        let settle_with = settle_with.clone();
        Closure::<dyn FnMut(web_sys::Event)>::new(move |e: web_sys::Event| {
            let Some(s) = swipe.borrow_mut().take() else { return };
            if s.sideways.is_none() {
                return;
            }
            let x = spot(&e).map_or(s.last.0, |(x, _)| x);
            let way = if s.open { s.x0 - x } else { x - s.x0 };
            let elapsed = (js_sys::Date::now() - s.before.1).max(1.0);
            let speed = if s.open { s.before.0 - x } else { x - s.before.0 } / elapsed;
            let done = way / s.travel > DECIDE_SHARE || (speed > FLICK_SPEED && way > READ_PX * 2.0);
            // The rest of the way (to the other end, or back), gliding immediately from the finger's exact offset.
            let moved = way.clamp(0.0, s.travel);
            let (left, toward) = if done { (s.travel - moved, speed) } else { (moved, -speed) };
            let next_open = if done { !s.open } else { s.open };
            settle_with(settle(left, toward, s.travel));
            // Turn transitions back on while keeping the finger's current transform/opacity, commit that start state,
            // then switch to the target open/closed state and clear inline overrides so WebKit glides from frame 1
            // with zero pause or reversal.
            let pane_el = pane();
            let veil_el = veil();
            if let Some(p) = &pane_el {
                let _ = p.remove_attribute("data-dragging");
            }
            if let Some(v) = &veil_el {
                let _ = v.remove_attribute("data-dragging");
            }
            if let Some(p) = &pane_el {
                let _ = p.offset_width();
            }
            if done {
                store.sidebar_open.set(next_open);
            }
            if let Some(p) = &pane_el {
                let _ = p.class_list().toggle_with_force("closed", !next_open);
                let _ = p.style().remove_property("transform");
            }
            if let Some(v) = &veil_el {
                let _ = v.class_list().toggle_with_force("open", next_open);
                let _ = v.style().remove_property("opacity");
            }
        })
    };
    // A touch the browser takes over (a scroll it starts, a system gesture), or the page losing the focus or going to
    // the background, puts the sidebar back where it was.
    let on_cancel = Closure::<dyn FnMut(web_sys::Event)>::new(move |_: web_sys::Event| {
        if swipe.borrow_mut().take().is_some() {
            release();
        }
    });
    if let Some(window) = web_sys::window() {
        let _ = window.add_event_listener_with_callback("blur", on_cancel.as_ref().unchecked_ref());
    }
    let _ = document.add_event_listener_with_callback("visibilitychange", on_cancel.as_ref().unchecked_ref());
    let passive = web_sys::AddEventListenerOptions::new();
    passive.set_passive(true);
    for (name, listener) in
        [("touchstart", &on_start), ("touchmove", &on_move), ("touchend", &on_end), ("touchcancel", &on_cancel)]
    {
        let _ = document.add_event_listener_with_callback_and_add_event_listener_options(
            name,
            listener.as_ref().unchecked_ref(),
            &passive,
        );
    }
    // They live as long as the page.
    on_start.forget();
    on_move.forget();
    on_end.forget();
    on_cancel.forget();
}

/// Escape closes what lies on top: a dialog, the sidebar on a phone, the floating agent browser window (also from the
/// message box), else the thread. Not while writing elsewhere (a message being edited takes Escape to cancel).
fn close_on_escape(store: Store) {
    use wasm_bindgen::{JsCast, closure::Closure};
    let on_key = Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(move |e: web_sys::KeyboardEvent| {
        // (Not while a composition is under way: Escape there puts back what was being composed, the box's own.)
        if e.key() != "Escape" || e.default_prevented() || e.is_composing() || e.key_code() == 229 {
            return;
        }
        let target = e.target().and_then(|t| t.dyn_into::<web_sys::HtmlElement>().ok());
        let writing = target
            .as_ref()
            .is_some_and(|el| matches!(el.tag_name().as_str(), "INPUT" | "TEXTAREA" | "SELECT") || el.is_content_editable());
        // The message box, when Escape has nothing of its own to cancel there (its @ list, its suggested words: it
        // takes those itself, first).
        let in_box = target.as_ref().is_some_and(|el| el.closest(".composer-zone .pbx-editor").ok().flatten().is_some());
        if store.dialog.get_untracked().is_some() {
            store.dialog.set(None);
            return;
        }
        // The conversation's own layers only while the conversation shows: the other screens are drawn over it, and
        // leave it in the page. The agent's browser floats over its messages or the agent's profile; the thread goes
        // with the messages.
        let chat = store.screen.get_untracked() == Screen::Chat;
        let pane = store.pane.get_untracked();
        let browser = chat
            && matches!(pane, Pane::Chat | Pane::Profile)
            && store.browser_shown.get_untracked().is_some()
            && web_sys::window()
                .and_then(|w| w.document())
                .and_then(|d| d.query_selector(".browser-window").ok().flatten())
                .is_some();
        if writing {
            // (The agent's browser shows so that one writes to the agent while watching it: Escape hides it from the
            // message box too.)
            if in_box && browser && !store.sidebar_open.get_untracked() {
                store.browser_shown.set(None);
            }
            return;
        }
        if store.sidebar_open.get_untracked() {
            store.sidebar_open.set(false);
        } else if browser {
            // (The agent's browser floats over the stage: it goes first, while it shows.)
            store.browser_shown.set(None);
        } else if chat && pane == Pane::Chat && store.thread.root.get_untracked().is_some() {
            store.thread.close();
        }
    });
    if let Some(window) = web_sys::window() {
        let _ = window.add_event_listener_with_callback("keydown", on_key.as_ref().unchecked_ref());
    }
    on_key.forget(); // lives as long as the page
}

/// The tab's title: the workspace, then the place open (`Team · design`), after the number of conversations with
/// something new.
pub fn tab_title(space: &str, place: Option<&str>, unread: usize) -> String {
    let base = match place {
        Some(place) if !space.is_empty() => format!("{space} · {place}"),
        Some(place) => place.to_owned(),
        None if !space.is_empty() => space.to_owned(),
        None => "Polybius".to_owned(),
    };
    if unread > 0 { format!("({unread}) {base}") } else { base }
}

#[component]
pub fn App() -> View {
    appearance::follow_system();
    // Applied again now that the stylesheets are in: this also gives the browser's bar the theme's colour.
    let (theme, mode) = appearance::remembered();
    appearance::apply(theme, mode);
    let store = Store::new();
    provide_context(store);
    let terminals = crate::terminal::Terminals::new(store);
    provide_context(terminals);
    provide_context(crate::monitor::Monitor::new(store));
    // The voice messages' one player, above every view.
    provide_context(crate::player::Player::new(store));
    // The voice recorder, above every view too: a recording goes on while the person looks elsewhere.
    let recorder = crate::attachments::Recorder::new();
    provide_context(recorder);
    // Two taps of the right Option (Alt, AltGr) key record too, on a computer.
    crate::record_key::install(store, recorder);
    // The microphone is never left open with nothing recording and no call: every few seconds, what was is closed.
    let sweep = gloo_timers::callback::Interval::new(3_000, move || {
        crate::attachments::sweep_microphone();
        crate::calls::sweep(store);
    });
    on_cleanup(move || drop(sweep));
    // The members of the place where it records hear of it, and see it in its live draft, wherever the person is.
    // The person's other devices show it in the same box, its time and what is heard so far, told again as it pauses
    // or goes on.
    let told = std::rc::Rc::new(std::cell::Cell::new(None::<crate::store::DraftKey>));
    create_effect(move || {
        let now = recorder.recording_in();
        // (Tracks whether it is paused, and which recording it is: told again as either changes.)
        let shown = now.map(|_| recorder.shown().unwrap_or_default());
        let before = told.replace(now);
        if let Some(place) = before
            && before != now
        {
            crate::activity::recording(place, false);
            crate::drafts::recording(place, None);
        }
        if let Some(place) = now {
            if before != now {
                crate::activity::recording(place, true);
            }
            crate::drafts::recording(place, shown);
        }
    });
    crate::terminal::listen_for_code_buttons(store, terminals);
    crate::chat::listen_for_held(store);
    crate::chat::listen_for_reorder(store);
    crate::attachments::listen_for_chips();
    crate::player::listen_for_voice_chips(use_context::<crate::player::Player>());
    crate::notes::listen_for_note_links(store);
    crate::doc_links::listen(store);
    crate::notify::listen_for_taps(store);
    store.start();
    // Selectors, not the signals themselves: a signal notifies whenever it is set, even to the value it has, and these
    // rebuild whole screens.
    let phase = create_selector(move || store.phase.get());
    let screen = create_selector(move || store.screen.get());
    let sidebar_open = create_selector(move || store.sidebar_open.get());
    let title = create_selector(move || {
        let space = store.space.with(|s| s.name.clone());
        let place = match store.screen.get() {
            Screen::Settings => Some(tr("Settings").to_owned()),
            Screen::WorkspaceSettings => Some(tr("Workspace settings").to_owned()),
            Screen::Server => Some(tr("Server").to_owned()),
            Screen::Search => Some(tr("Search").to_owned()),
            Screen::Files => Some(tr("Files").to_owned()),
            Screen::Tickets => Some(tr("Tickets").to_owned()),
            Screen::Chat => store.current.get().and_then(|id| store.channel(id)).map(|c| store.title(&c)),
        };
        tab_title(&space, place.as_deref(), store.unread.with(std::collections::HashSet::len))
    });
    create_effect(move || {
        let text = title.get_clone();
        if store.phase.get() == Phase::Ready
            && let Some(document) = web_sys::window().and_then(|w| w.document())
        {
            document.set_title(&text);
        }
    });
    close_on_escape(store);
    // (An agent's browser shows in its conversation alone: another opened, it is hidden, and does not come back by
    // itself. The same one opened again, from a notification or its entry, changes nothing.)
    let conversation = create_selector(move || store.current.get());
    create_effect(move || {
        conversation.track();
        if store.browser_shown.get_untracked().is_some() {
            store.browser_shown.set(None);
        }
    });
    crate::search::shortcut(store);
    swipe_for_sidebar(store);
    crate::version::watch(store);
    crate::stillness::watch();
    crate::live::report_viewing(store);
    crate::reads::catch_up(store);
    let thread_open = create_selector(move || {
        store.thread.root.get().is_some() && store.screen.get() == Screen::Chat && store.pane.get() == Pane::Chat
    });
    // The veil behind the thread on a narrow window fades out as it goes.
    let (thread_veil, thread_veil_going) =
        crate::ui::linger(move || thread_open.get().then_some(()), crate::ui::VEIL_LEAVING_MS);
    // The admin's terminals: the Run buttons of code blocks (shown through the root's class), and their menu.
    let terminal = create_selector(move || store.terminal.get() && store.phase.get() == Phase::Ready);
    create_effect(move || {
        let on = terminal.get();
        if let Some(root) = web_sys::window().and_then(|w| w.document()).and_then(|d| d.document_element()) {
            let _ = root.class_list().toggle_with_force("terminal-on", on);
        }
    });
    // The Server view (the server's resources, the admin's terminals, the server's settings), for whoever has it
    // (`server::has_view`): in the page from the start and kept there, as the conversation is, so its terminals go on
    // while another view shows. Whoever no longer has it is taken back to the conversation.
    let server_view = create_selector(move || store.phase.get() == Phase::Ready && crate::server::has_view(store));
    let search_made = create_signal(false);
    let files_made = create_signal(false);
    let tickets_made = create_signal(false);
    create_effect(move || {
        if screen.get() == Screen::Search && !search_made.get_untracked() {
            search_made.set(true);
        }
        if screen.get() == Screen::Files && !files_made.get_untracked() {
            files_made.set(true);
        }
        if screen.get() == Screen::Tickets && !tickets_made.get_untracked() {
            tickets_made.set(true);
        }
    });
    create_effect(move || {
        if !server_view.get() && store.phase.get() == Phase::Ready && untrack(|| store.screen.get() == Screen::Server) {
            store.screen.set(Screen::Chat);
        }
    });
    // The conversation stays in the page under the settings (one's own, and the workspace's), as it was left. Each is
    // made when it first opens and kept while it is away for a minute (back at once if it opens again), then let go, to
    // be made afresh.
    let settings_made = kept_while_away(store, Screen::Settings);
    let space_settings_made = kept_while_away(store, Screen::WorkspaceSettings);
    // The stage's two blurs, one under the headers and one over its foot, the same height and look whatever shows in it
    // (a conversation, the settings, the search, the cards waiting): the conversation's header's and message box's
    // (styles.css, `.stage-blur`). None over a channel's files, whose panes have their own bars. The views in the stage
    // carry none of their own.
    let stage_head = move || match (screen.get(), store.pane.get()) {
        (Screen::Chat, Pane::Folder) => "none",
        _ => "header",
    };
    let stage_foot = move || match (screen.get(), store.pane.get()) {
        (Screen::Chat, Pane::Folder) | (Screen::Files, _) => "none",
        _ => "composer",
    };
    let stage_screen = move || match screen.get() {
        Screen::Chat => "chat",
        Screen::Settings => "settings",
        Screen::WorkspaceSettings => "workspace-settings",
        Screen::Server => "server",
        Screen::Search => "search",
        Screen::Files => "files",
        Screen::Tickets => "tickets",
    };

    view! {
        (match phase.get() {
            Phase::Loading => view! {
                // (The same mark, in the same place, as index.html's while the app loaded: the words show under it.)
                div(class="boot") {
                    div(class="boot-mark") {
                        img(src="/icons/mark.svg", alt="", class="polybius-mark")
                        span(class="boot-note text-faint") { (tr("Connecting…")) }
                    }
                }
            },
            Phase::SignedOut => view! { Welcome() },
            Phase::Ready => view! {
                div(class="app-root") {
                    // On a phone the sidebar slides in over the conversation, over a blur that follows it in and out
                    // (a finger dragging it included); from md up it stays.
                    div(
                        class=move || if sidebar_open.get() { "sidebar-veil open" } else { "sidebar-veil" },
                        aria-hidden="true",
                        // (The message box keeps the focus, and Polybius's own keyboard is there again.)
                        on:mousedown=|e: web_sys::MouseEvent| e.prevent_default(),
                        on:click=move |_| store.sidebar_open.set(false),
                    )
                    aside(class=move || {
                        let open = if sidebar_open.get() { "" } else { " closed" };
                        format!("sidebar-pane glass pane layered{open}")
                    }) {
                        Sidebar()
                    }
                    // On a computer, the gap beside the sidebar: dragged, it widens or narrows it.
                    crate::sidebar_width::SidebarEdge()
                    main(
                        class=move || if thread_open.get() { "main-area with-thread" } else { "main-area" },
                        data-screen=stage_screen,
                        data-head=stage_head,
                        data-foot=stage_foot,
                    ) {
                        div(class=move || crate::ui::layer_class(screen.get() == Screen::Chat), "inert"=move || crate::ui::inert(screen.get() != Screen::Chat)) {
                            Conversation()
                        }
                        div(class=move || crate::ui::layer_class(screen.get() == Screen::Settings), "inert"=move || crate::ui::inert(screen.get() != Screen::Settings)) {
                            (move || if settings_made.get() { untrack(|| view! { Settings() }) } else { view! {} })
                        }
                        div(class=move || crate::ui::layer_class(screen.get() == Screen::WorkspaceSettings), "inert"=move || crate::ui::inert(screen.get() != Screen::WorkspaceSettings)) {
                            (move || if space_settings_made.get() { untrack(|| view! { crate::settings::WorkspaceSettings() }) } else { view! {} })
                        }
                        div(class=move || crate::ui::layer_class(screen.get() == Screen::Server), "inert"=move || crate::ui::inert(screen.get() != Screen::Server)) {
                            (move || if server_view.get() { untrack(|| view! { crate::server::ServerView() }) } else { view! {} })
                        }
                        // Search, made the first time it opens, and kept (what was typed stays) as the others are.
                        div(class=move || crate::ui::layer_class(screen.get() == Screen::Search), "inert"=move || crate::ui::inert(screen.get() != Screen::Search)) {
                            (move || if search_made.get() { untrack(|| view! { crate::search::SearchView() }) } else { view! {} })
                        }
                        // Pinned and recent repository files across all channels, made the first time it opens.
                        div(class=move || crate::ui::layer_class(screen.get() == Screen::Files), "inert"=move || crate::ui::inert(screen.get() != Screen::Files)) {
                            (move || if files_made.get() { untrack(|| view! { crate::pinned_files::FilesView() }) } else { view! {} })
                        }
                        // Every list of tickets the person sees, made the first time it opens.
                        div(class=move || crate::ui::layer_class(screen.get() == Screen::Tickets), "inert"=move || crate::ui::inert(screen.get() != Screen::Tickets)) {
                            (move || if tickets_made.get() { untrack(|| view! { crate::tickets::TicketsView() }) } else { view! {} })
                        }
                        // (Over the views, under their headers and message boxes: they never go as one view gives
                        // way to another, only their heights follow what shows.)
                        div(class="menu-blur upper stage-blur", data-blur="to top", aria-hidden="true")
                        div(class="menu-blur lower stage-blur", data-blur="to bottom", aria-hidden="true")
                    }
                    // On a phone or a narrow window the thread covers the conversation, over a blur too.
                    (if thread_veil.get().is_some() {
                        view! {
                            div(
                                class=move || if thread_veil_going.get() { "backdrop thread-backdrop leaving z-[44]" } else { "backdrop thread-backdrop z-[44]" },
                                on:click=move |_| store.thread.close(),
                            )
                        }
                    } else {
                        view! {}
                    })
                    ThreadPanel()
                    (if terminal.get() { view! { crate::terminal::RunMenu() } } else { view! {} })
                    Dialogs()
                    crate::calls::CallLayer()
                }
            },
        })
        (notice(store))
        (crate::version::pill(store))
    }
}

/// Whether the view `which` is made: from when it first opens, and while it is away for a minute after (back at once if
/// it opens again), then let go, to be made afresh.
fn kept_while_away(store: Store, which: Screen) -> Signal<bool> {
    let made = create_signal(false);
    let left = create_signal(0u32);
    create_effect(move || {
        if store.screen.get() == which {
            // (Only if let go: a signal set tells its views even when its value stays, and they would make the view
            // afresh each time it opens.)
            if !made.get_untracked() {
                made.set(true);
            }
            return;
        }
        if !made.get_untracked() {
            return;
        }
        let gone = left.get_untracked().wrapping_add(1);
        left.set(gone);
        gloo_timers::callback::Timeout::new(SETTINGS_KEPT_MS, move || {
            if made.is_alive() && left.get_untracked() == gone && store.screen.get_untracked() != which {
                made.set(false);
            }
        })
        .forget();
    });
    made
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_never_goes_into_the_history() {
        // Nothing pushes an entry; a link the app did not follow is followed in place; no form is sent by the browser;
        // a step back or forward to an entry left all the same changes nothing.
        let html = include_str!("../index.html");
        assert!(html.contains("history.pushState = (state, unused, url) => history.replaceState(state, unused, url)"));
        assert!(html.contains("if (event.defaultPrevented) return") && html.contains("location.replace(href)"));
        assert!(html.contains(r#"document.addEventListener("submit", (event) => event.preventDefault(), true)"#));
        assert!(html.contains(r#"addEventListener("popstate","#));
    }

    #[test]
    fn the_tab_reads_workspace_first() {
        assert_eq!(tab_title("Team", Some("design"), 0), "Team · design");
        assert_eq!(tab_title("Team", Some("Settings"), 2), "(2) Team · Settings");
        assert_eq!(tab_title("Team", None, 0), "Team");
        assert_eq!(tab_title("", Some("design"), 0), "design");
        assert_eq!(tab_title("", None, 1), "(1) Polybius");
    }

    #[test]
    fn the_sidebar_settles_by_the_way_left_and_the_finger_s_speed() {
        // Let go still, halfway: crisp proportional duration with immediate non-zero ease-out slope (never flat 0).
        let still = settle(150.0, 0.0, 300.0);
        assert_eq!(still.ms, 240.0);
        assert!((still.lift - 0.72).abs() < 1e-9);
        // The whole way, still: the longest.
        assert_eq!(settle(300.0, 0.0, 300.0).ms, 340.0);
        // A flick (2 px/ms) with 150px left: sooner (180ms), and steeper initial slope.
        let flick = settle(150.0, 2.0, 300.0);
        assert_eq!(flick.ms, 180.0);
        assert!(flick.lift > still.lift && flick.lift <= 1.0);
        // A gentle push (1 px/ms) uses the proportional duration and rises smoothly above the still floor.
        let gentle = settle(150.0, 1.0, 300.0);
        assert_eq!(gentle.ms, 240.0);
        assert!(gentle.lift > still.lift);
        // Going back the other way: still starts with immediate ease-out (never stalls flat).
        assert!((settle(100.0, -0.8, 300.0).lift - 0.72).abs() < 1e-9);
        assert!(settle(10.0, 5.0, 300.0).lift <= 1.0);
        // Nothing left: immediate ease-out floor, minimum duration.
        assert_eq!(settle(0.0, 2.0, 300.0).ms, 140.0);
        assert!((settle(0.0, 2.0, 300.0).lift - 0.72).abs() < 1e-9);
    }
}
