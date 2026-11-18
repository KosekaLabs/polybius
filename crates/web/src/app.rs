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

fn notice_view(store: Store, text: Option<String>, leaving: ReadSignal<bool>) -> View {
    match text {
        Some(text) => view! {
            div(class=move || if leaving.get() { "toast glass leaving" } else { "toast glass" }, role="status") {
                span(class="text-text") { (text) }
                button(r#type="button", class="btn btn-icon btn-small", aria-label=tr("Dismiss"), on:click=move |_| store.notice.set(None)) {
                    (icon("close-circle", "h-[18px] w-[18px]"))
                }
            }
        },
        None => view! {},
    }
}

/// On a phone, a finger swiped from left to right across a conversation (or the Server view) brings the sidebar in, and
/// one swiped from right to left across the sidebar puts it away; the sidebar follows the finger, and once it lifts, goes
/// the rest of the way (a third of the way, or a quick flick) or back. Not where a swipe means something else: the
/// message box, a field, a voice message's bar, a code block or a table (which scroll sideways), a chart (whose point
/// follows the finger), the terminal; nor in Files, nor under a thread.
fn swipe_for_sidebar(store: Store) {
    use std::{cell::RefCell, rc::Rc};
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
    /// Lets go of the sidebar: its own place (open or closed) and its transition take over again.
    fn release() {
        if let Some(pane) = pane() {
            let _ = pane.style().remove_property("transform");
            let _ = pane.remove_attribute("data-dragging");
        }
    }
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
                        "input, textarea, select, [contenteditable], .pbx, [role='slider'], pre, table, .spark, .terminal-body",
                    )
                    .ok()
                    .flatten()
                })
                .is_some();
            let open = store.sidebar_open.get_untracked();
            let in_conversation = store.dialog.with_untracked(Option::is_none)
                && match store.screen.get_untracked() {
                    Screen::Chat => store.pane.get_untracked() == Pane::Chat && store.thread.with_untracked(Option::is_none),
                    Screen::Server => true,
                    Screen::Settings => false,
                };
            let usable = crate::store::narrow() && !several && !elsewhere && (open || in_conversation);
            // The way it travels: the pane's width and the gap it hides into past the window's edge.
            let travel = pane().and_then(|p| {
                let left = web_sys::window()?.get_computed_style(&p).ok()??.get_property_value("left").ok()?;
                let left = left.trim_end_matches("px").parse::<f64>().ok()?;
                Some(p.get_bounding_client_rect().width() + 2.0 * left)
            });
            *swipe.borrow_mut() = match (usable, spot(&e), travel) {
                (true, Some((x0, y0)), Some(travel)) => {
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
            }
            s.before = s.last;
            s.last = (x, js_sys::Date::now());
            let shift = if s.open { dx.clamp(-s.travel, 0.0) } else { dx.clamp(0.0, s.travel) - s.travel };
            if let Some(pane) = pane() {
                let _ = pane.style().set_property("transform", &format!("translateX({shift:.1}px)"));
            }
        })
    };
    let on_end = {
        let swipe = swipe.clone();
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
            release();
            if done {
                store.sidebar_open.set(!s.open);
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

/// Escape closes what lies on top: a dialog, the sidebar on a phone, else the thread. Not while writing (a message
/// being edited takes Escape to cancel).
fn close_on_escape(store: Store) {
    use wasm_bindgen::{JsCast, closure::Closure};
    let on_key = Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(move |e: web_sys::KeyboardEvent| {
        if e.key() != "Escape" || e.default_prevented() {
            return;
        }
        let writing = e
            .target()
            .and_then(|t| t.dyn_into::<web_sys::HtmlElement>().ok())
            .is_some_and(|el| matches!(el.tag_name().as_str(), "INPUT" | "TEXTAREA" | "SELECT") || el.is_content_editable());
        if store.dialog.get_untracked().is_some() {
            store.dialog.set(None);
            return;
        }
        if writing {
            return;
        }
        if store.sidebar_open.get_untracked() {
            store.sidebar_open.set(false);
        } else if store.thread.with_untracked(Option::is_some) {
            store.thread.set(None);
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

/// The button that brings the sidebar back, at the start of a main pane's header: always on a phone, on a computer
/// while the sidebar is retracted. A drop on it when another conversation than the one open has something new (the one
/// open shows no ring in the sidebar).
pub fn menu_button(store: Store) -> View {
    let elsewhere = move || {
        let open = store.current.get();
        store.unread.with(|u| u.iter().any(|id| Some(*id) != open))
    };
    view! {
        button(
            r#type="button",
            class=move || if store.sidebar_retracted.get() { "btn btn-icon btn-glass relative" } else { "btn btn-icon btn-glass relative md:hidden" },
            aria-label=tr("Open the menu"),
            title=tr("Open the menu"),
            on:click=move |_| store.show_sidebar(),
        ) {
            (icon("hamburger-menu", "h-5 w-5"))
            (if elsewhere() { view! { span(class="dot absolute top-1/3 right-1/3") } } else { view! {} })
        }
    }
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
    crate::terminal::listen_for_code_buttons(store, terminals);
    crate::chat::listen_for_held(store);
    crate::chat::listen_for_reorder(store);
    crate::attachments::listen_for_chips();
    crate::notes::listen_for_note_links(store);
    crate::doc_links::listen(store);
    crate::notify::listen_for_taps(store);
    store.start();
    // Selectors, not the signals themselves: a signal notifies whenever it is set, even to the value it has, and these
    // rebuild whole screens.
    let phase = create_selector(move || store.phase.get());
    let screen = create_selector(move || store.screen.get());
    let sidebar_open = create_selector(move || store.sidebar_open.get());
    let retracted = create_selector(move || store.sidebar_retracted.get());
    let title = create_selector(move || {
        let space = store.space.with(|s| s.name.clone());
        let place = match store.screen.get() {
            Screen::Settings => Some(tr("Settings").to_owned()),
            Screen::Server => Some(tr("Server").to_owned()),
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
    swipe_for_sidebar(store);
    crate::version::watch(store);
    crate::live::report_viewing(store);
    crate::reads::catch_up(store);
    let thread_open = create_selector(move || {
        store.thread.with(Option::is_some) && store.screen.get() == Screen::Chat && store.pane.get() == Pane::Chat
    });
    // The veils behind the sidebar on a phone and behind the thread on a narrow window fade out as these go.
    let (sidebar_veil, sidebar_veil_going) =
        crate::ui::linger(move || sidebar_open.get().then_some(()), crate::ui::VEIL_LEAVING_MS);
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
    // The Server view (the server's resources, the admin's terminals), for whoever may watch the server or has terminals
    // on it: in the page from the start and kept there, as the conversation is, so its terminals go on while another
    // view shows. Whoever no longer has it is taken back to the conversation.
    let server_view = create_selector(move || store.phase.get() == Phase::Ready && crate::server::has_view(store));
    create_effect(move || {
        if !server_view.get() && store.phase.get() == Phase::Ready && untrack(|| store.screen.get() == Screen::Server) {
            store.screen.set(Screen::Chat);
        }
    });
    // The conversation stays in the page under the settings, as it was left. The settings are made when they first
    // open and kept while they are away for a minute (back at once if they open again), then let go, to be made afresh.
    let settings_made = create_signal(false);
    let settings_left = create_signal(0u32);
    create_effect(move || {
        if screen.get() == Screen::Settings {
            // (Only if let go: a signal set tells its views even when its value stays, and they would make the settings
            // afresh each time they open.)
            if !settings_made.get_untracked() {
                settings_made.set(true);
            }
            return;
        }
        if !settings_made.get_untracked() {
            return;
        }
        let left = settings_left.get_untracked().wrapping_add(1);
        settings_left.set(left);
        gloo_timers::callback::Timeout::new(SETTINGS_KEPT_MS, move || {
            if settings_made.is_alive()
                && settings_left.get_untracked() == left
                && store.screen.get_untracked() != Screen::Settings
            {
                settings_made.set(false);
            }
        })
        .forget();
    });

    view! {
        (match phase.get() {
            Phase::Loading => view! {
                div(class="app-root grid place-items-center") {
                    div(class="flex flex-col items-center gap-1 text-sm text-faint") {
                        span(class="glass grid h-14 w-14 place-items-center rounded-full") { img(src="/icons/icon.svg", alt="", class="h-7 w-7") }
                        (tr("Connecting…"))
                    }
                }
            },
            Phase::SignedOut => view! { Welcome() },
            Phase::Ready => view! {
                div(class=move || if retracted.get() { "app-root sidebar-retracted" } else { "app-root" }) {
                    // On a phone the sidebar slides in over the conversation, over a blur; from md up it stays.
                    (if sidebar_veil.get().is_some() {
                        view! {
                            div(
                                class=move || if sidebar_veil_going.get() { "backdrop leaving z-[39] md:hidden" } else { "backdrop z-[39] md:hidden" },
                                on:click=move |_| store.sidebar_open.set(false),
                            )
                        }
                    } else {
                        view! {}
                    })
                    aside(class=move || {
                        let open = if sidebar_open.get() { "" } else { " closed" };
                        let retracted = if retracted.get() { " retracted" } else { "" };
                        format!("sidebar-pane glass pane layered{open}{retracted}")
                    }) {
                        Sidebar()
                    }
                    // On a computer, the gap beside the sidebar: dragged, it widens or narrows it.
                    crate::sidebar_width::SidebarEdge()
                    main(class=move || if thread_open.get() { "main-area with-thread" } else { "main-area" }) {
                        div(class=move || crate::ui::layer_class(screen.get() == Screen::Chat), "inert"=move || crate::ui::inert(screen.get() != Screen::Chat)) {
                            Conversation()
                        }
                        div(class=move || crate::ui::layer_class(screen.get() == Screen::Settings), "inert"=move || crate::ui::inert(screen.get() != Screen::Settings)) {
                            (move || if settings_made.get() { untrack(|| view! { Settings() }) } else { view! {} })
                        }
                        div(class=move || crate::ui::layer_class(screen.get() == Screen::Server), "inert"=move || crate::ui::inert(screen.get() != Screen::Server)) {
                            (move || if server_view.get() { untrack(|| view! { crate::server::ServerView() }) } else { view! {} })
                        }
                    }
                    // On a phone or a narrow window the thread covers the conversation, over a blur too.
                    (if thread_veil.get().is_some() {
                        view! {
                            div(
                                class=move || if thread_veil_going.get() { "backdrop thread-backdrop leaving z-[44]" } else { "backdrop thread-backdrop z-[44]" },
                                on:click=move |_| store.thread.set(None),
                            )
                        }
                    } else {
                        view! {}
                    })
                    ThreadPanel()
                    (if terminal.get() { view! { crate::terminal::RunMenu() } } else { view! {} })
                    Dialogs()
                }
            },
        })
        (notice(store))
        (crate::version::pill(store))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tab_reads_workspace_first() {
        assert_eq!(tab_title("Team", Some("design"), 0), "Team · design");
        assert_eq!(tab_title("Team", Some("Settings"), 2), "(2) Team · Settings");
        assert_eq!(tab_title("Team", None, 0), "Team");
        assert_eq!(tab_title("", Some("design"), 0), "design");
        assert_eq!(tab_title("", None, 1), "(1) Polybius");
    }
}
