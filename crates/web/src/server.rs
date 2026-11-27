//! The Server view: the server's resources, live, and the admin's terminals, in one view of the main area, opened from
//! the server button of the sidebar's header as a conversation is from its entry (the tab says `Workspace · Server`).
//! Its header is a conversation's, on the same line; under it, on a computer, the stats (`monitor.rs`: a row of key
//! numbers always in view, the cards scrolling under it, and on down behind the terminals, blurred) and the terminals
//! (`terminal.rs`) below them, taking the rest of the height, the line between the two dragged (or moved with the arrow
//! keys) and kept on this device. On a phone the view fills the screen as a conversation does, and its two parts take
//! turns, chosen in its header. Whoever may watch the server and has no terminals sees the stats alone; whoever has
//! neither has no view.
//!
//! The view stays in the page while another shows (as the conversation stays under the settings), so the terminals go
//! on, drawn and connected; the stats' live connection is open only while it shows.
//!
//! The server button sits in one's own element at the sidebar's foot, left of the gear, for whoever has the view. While
//! the page's live connection to the server is down the view says so, with the time of the last contact, and the stats
//! and the terminals come back by themselves with it. (Nothing says the connection is up: the main area's connecting
//! screen, with the mark, is the only sign that the page is still reaching the server.)

use sycamore::prelude::*;
use wasm_bindgen::JsCast;

use crate::{
    i18n::{tr, trf},
    monitor::Monitor,
    store::{Screen, Store},
    terminal::{TerminalPane, Terminals},
    ui::{Segment, icon, segmented},
};

/// The stats' height on a computer, as last dragged (kept on this device).
const STATS_KEY: &str = "polybius-server-stats";
/// The room the terminals always keep below the stats, in pixels, and how far an arrow key moves the line.
const TERMINAL_ROOM: f64 = 160.0;
const STEP: f64 = 40.0;

/// The part of the Server view in front on a phone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Stats,
    Terminal,
}

/// Where the page's live connection to the server stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Link {
    /// Not yet open since the page loaded.
    Connecting,
    Up,
    /// It was, and is down: coming back.
    Down,
    /// The device itself has no network.
    Offline,
}

fn link(store: Store) -> Link {
    if store.online.get() {
        Link::Up
    } else if !store.device_online.get() {
        Link::Offline
    } else if store.last_contact.with(Option::is_some) {
        Link::Down
    } else {
        Link::Connecting
    }
}

/// Keeps `device_online` as the browser says, listening once for the page's life.
fn watch_device(store: Store) {
    thread_local!(static WATCHING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    if WATCHING.with(|w| w.replace(true)) {
        return;
    }
    let Some(window) = web_sys::window() else { return };
    for (kind, up) in [("online", true), ("offline", false)] {
        let listener = wasm_bindgen::closure::Closure::<dyn Fn()>::new(move || store.device_online.set(up));
        let _ = window.add_event_listener_with_callback(kind, listener.as_ref().unchecked_ref());
        listener.forget();
    }
}

/// When the server was last heard from, as the view says it while it cannot be reached: `Last contact at 14:05, 3 min
/// ago.` (`just now` under a minute).
fn last_contact_words(at: f64, now: f64) -> String {
    #[allow(clippy::cast_possible_truncation)]
    let at_ms = at as i64;
    let clock = crate::time::clock(at_ms);
    match crate::parties::minutes_since(now, at_ms) {
        0 => trf("Last contact at {time}, just now.", &[("time", &clock)]),
        minutes => {
            let span = crate::parties::short_span(minutes);
            trf("Last contact at {time}, {span} ago.", &[("time", &clock), ("span", &span)])
        }
    }
}

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok().flatten()
}

/// Whether the person has the Server view: they may watch the server, have terminals on it, or change its settings.
pub fn has_view(store: Store) -> bool {
    store.may_monitor() || store.terminal.get() || crate::settings::has_server_settings(store)
}

/// What the view shows: the server's resources (the stats and the terminals), or its settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Resources,
    Settings,
}

/// A choice in the header: the resources (on a phone, their stats alone, or the terminals alone, when there are both),
/// or the admin's settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Resources,
    Stats,
    Terminal,
    Admin,
}

/// The admin's settings' icon: a shield with a keyhole, never the gear of one's own settings.
const ADMIN_ICON: &str = "shield-keyhole-minimalistic";

/// Opens the Server view (cross-faded, unless the sidebar slides away over it on a phone).
pub fn open(store: Store) {
    if store.screen.get_untracked() == Screen::Server {
        store.sidebar_open.set(false);
    } else if store.sidebar_open.get_untracked() {
        store.screen.set(Screen::Server);
        store.sidebar_open.set(false);
    } else {
        crate::ui::cross_fade(move || store.screen.set(Screen::Server));
    }
}

/// The server's own pill, under the workspace's at the top of the sidebar, for whoever has its view (an admin): its
/// icon and name, a quiet mark while an update of Polybius is out (for those who may update), and the view it opens.
pub fn side_pill(store: Store) -> View {
    let has = create_selector(move || has_view(store));
    let current = create_selector(move || store.screen.get() == Screen::Server);
    view! {
        (if has.get() {
            view! {
                div(class="side-entry server-entry") {
                    button(
                        r#type="button",
                        class=move || if current.get() { "row-pill side-row server-pill active" } else { "row-pill side-row server-pill" },
                        aria-current=move || if current.get() { "page" } else { "false" },
                        aria-label=move || if store.update_available.get() { tr("Server: update available") } else { tr("Server") },
                        on:click=move |_| open(store),
                    ) {
                        span(class="relative inline-flex flex-none") {
                            span(class="channel-badge server-badge h-9 w-9") { (icon("server-minimalistic", "h-[18px] w-[18px]")) }
                            (if store.update_available.get() {
                                view! { span(class="dot update-mark", aria-hidden="true") }
                            } else {
                                view! {}
                            })
                        }
                        span(class="min-w-0 flex-1 truncate") { (tr("Server")) }
                    }
                }
            }
        } else {
            view! {}
        })
    }
}

/// The view, while it cannot reach the server: what it says, and since when.
fn unreachable(store: Store) -> View {
    let now = crate::parties::clock();
    let since = move || store.last_contact.get().map(|at| last_contact_words(at, now.get())).unwrap_or_default();
    view! {
        div(class="server-unreachable", role="status") {
            div(class="glass pane flex max-w-sm flex-col items-center gap-1 p-2 text-center") {
                span(class="channel-badge unreachable h-12 w-12") { (icon("server-minimalistic", "h-6 w-6")) }
                h2(class="text-lg font-semibold tracking-tight") { (tr("The server can't be reached right now")) }
                p(class="text-sm text-muted") { (since) }
                p(class="flex items-center justify-center gap-1/2 text-xs text-muted") {
                    span(class="link-dot down static", aria-hidden="true")
                    (tr("Reconnecting…"))
                }
                p(class="text-xs text-faint") { (tr("The stats and the terminals come back by themselves.")) }
            }
        }
    }
}

/// The line between the stats and the terminals, on a computer: dragged, or moved with the arrow keys (Home and End to
/// its ends, Enter to fold the cards away and back), kept on this device. `height` is the stats' height (none: the
/// stylesheet's share of the view).
fn split(view_ref: NodeRef, height: Signal<Option<f64>>) -> View {
    // The stats' box, and what they may take: at least their row of key numbers, at most all but the terminals' room.
    let stats_box = move || -> Option<web_sys::DomRect> {
        let view: web_sys::Element = view_ref.try_get()?.unchecked_into();
        Some(view.query_selector(".server-stats").ok()??.get_bounding_client_rect())
    };
    let bounds = move || -> Option<(f64, f64, f64)> {
        let view: web_sys::Element = view_ref.try_get()?.unchecked_into();
        let stats = stats_box()?;
        let terminal = view.query_selector(".server-terminal").ok()??.get_bounding_client_rect();
        let height = |selector: &str| {
            view.query_selector(selector).ok().flatten().map_or(0.0, |e| e.get_bounding_client_rect().height())
        };
        let (least, line) = (height(".server-summary"), height(".server-split"));
        let most = (terminal.bottom() - stats.top() - line - TERMINAL_ROOM).max(least);
        Some((stats.top(), least, most))
    };
    // The share of the way, for screen readers (measured when the line gets the keyboard, and as it moves).
    let share = create_signal(50.0_f64);
    let share_of = move |value: f64, least: f64, most: f64| {
        if most > least { ((value - least) / (most - least) * 100.0).round().clamp(0.0, 100.0) } else { 0.0 }
    };
    let set = move |wanted: f64, save: bool| {
        let Some((_, least, most)) = bounds() else { return };
        let value = wanted.clamp(least, most);
        height.set(Some(value));
        share.set(share_of(value, least, most));
        if save && let Some(s) = storage() {
            let _ = s.set_item(STATS_KEY, &format!("{value:.0}"));
        }
    };
    let now = move || stats_box().map(|b| b.height());
    let measure = move || {
        if let (Some(current), Some((_, least, most))) = (now(), bounds()) {
            share.set(share_of(current, least, most));
        }
    };
    // Where the line was grabbed, from the stats' bottom, so it does not jump to the pointer.
    let grabbed = create_signal(None::<f64>);
    // The height before the cards were folded away, to unfold them.
    let unfolded = create_signal(None::<f64>);
    let fold = move || {
        let Some((_, least, _)) = bounds() else { return };
        match now() {
            Some(current) if current > least + 1.0 => {
                unfolded.set(Some(current));
                set(least, true);
            }
            _ => set(unfolded.get_untracked().unwrap_or(f64::INFINITY), true),
        }
    };
    let on_grab = move |e: web_sys::PointerEvent| {
        if e.button() != 0 {
            return;
        }
        let Some(bottom) = stats_box().map(|b| b.bottom()) else { return };
        if let Some(line) = e.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) {
            let _ = line.set_pointer_capture(e.pointer_id());
            let _ = line.set_attribute("data-dragging", "");
        }
        e.prevent_default();
        grabbed.set(Some(f64::from(e.client_y()) - bottom));
    };
    let on_drag = move |e: web_sys::PointerEvent| {
        let (Some(offset), Some((top, _, _))) = (grabbed.get_untracked(), bounds()) else { return };
        set(f64::from(e.client_y()) - offset - top, false);
    };
    let on_drop = move |e: web_sys::PointerEvent| {
        if grabbed.get_untracked().is_none() {
            return;
        }
        grabbed.set(None);
        if let Some(line) = e.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) {
            let _ = line.remove_attribute("data-dragging");
        }
        if let Some(value) = height.get_untracked()
            && let Some(s) = storage()
        {
            let _ = s.set_item(STATS_KEY, &format!("{value:.0}"));
        }
    };
    let on_key = move |e: web_sys::KeyboardEvent| {
        let Some(current) = now() else { return };
        match e.key().as_str() {
            "ArrowUp" => set(current - STEP, true),
            "ArrowDown" => set(current + STEP, true),
            "Home" => set(0.0, true),
            "End" => set(f64::INFINITY, true),
            "Enter" | " " => fold(),
            _ => return,
        }
        e.prevent_default();
    };
    view! {
        div(
            class="server-split",
            role="separator",
            tabindex="0",
            aria-orientation="horizontal",
            aria-label=tr("The line between the stats and the terminals"),
            title=tr("Drag to resize, double-click to fold the cards away"),
            aria-valuemin="0",
            aria-valuemax="100",
            aria-valuenow=move || format!("{:.0}", share.get()),
            on:pointerdown=on_grab,
            on:pointermove=on_drag,
            on:pointerup=on_drop,
            on:pointercancel=on_drop,
            on:dblclick=move |_| fold(),
            on:keydown=on_key,
            on:focus=move |_| measure(),
        ) {
            span(class="server-split-grip", aria-hidden="true")
        }
    }
}

/// The view's header, a conversation's: the server's badge, its name and what the stats say of it; on a phone with both
/// parts, the choice between them.
fn header(
    monitor: Monitor,
    terminals: Terminals,
    both: ReadSignal<bool>,
    watching: ReadSignal<bool>,
    side: Signal<Side>,
    sides: ReadSignal<bool>,
) -> View {
    let subtitle = move || {
        if watching.get() {
            untrack(|| crate::monitor::header_line(monitor))
        } else {
            view! { p(class="truncate text-xs text-muted") { (tr("Your terminals on the server")) } }
        }
    };
    // What the view shows. On a computer: the resources (the stats and the terminals, side by side) or the admin's
    // settings, for whoever has both. On a phone, where the stats and the terminals take turns, one choice among all
    // that shows: the resources, the terminals, the admin's settings.
    let choose = move || {
        let configures = sides.get();
        let parts = both.get();
        untrack(|| {
            let mut phone = Vec::new();
            if parts {
                phone.push((Tab::Stats, "chart-2", tr("Resources")));
                phone.push((Tab::Terminal, "programming", tr("Terminal")));
            } else if configures {
                phone.push((Tab::Resources, "chart-2", tr("Resources")));
            }
            if configures {
                phone.push((Tab::Admin, ADMIN_ICON, tr("Admin")));
            }
            let computer = if configures {
                vec![(Tab::Resources, "chart-2", tr("Resources")), (Tab::Admin, ADMIN_ICON, tr("Admin"))]
            } else {
                Vec::new()
            };
            let segments = |tabs: Vec<(Tab, &'static str, &'static str)>| {
                tabs.into_iter()
                    .map(|(value, glyph, label)| {
                        let content = view! { (icon(glyph, "h-4 w-4")) span(class="hidden sm:inline") { (label) } };
                        Segment::new(value, content).named(label).with_tip(label)
                    })
                    .collect::<Vec<_>>()
            };
            let show = move |tab: Tab| {
                crate::ui::cross_fade(move || match tab {
                    Tab::Admin => side.set(Side::Settings),
                    Tab::Resources => side.set(Side::Resources),
                    Tab::Stats | Tab::Terminal => {
                        side.set(Side::Resources);
                        terminals.part.set(if tab == Tab::Stats { Part::Stats } else { Part::Terminal });
                    }
                })
            };
            let chosen = move |phone: bool| {
                if side.get() == Side::Settings {
                    Tab::Admin
                } else if phone && both.get() {
                    if terminals.part.get() == Part::Terminal { Tab::Terminal } else { Tab::Stats }
                } else {
                    Tab::Resources
                }
            };
            let phone = (phone.len() > 1).then(|| {
                segmented(segments(phone), move || Some(chosen(true)), show, "glass-chip shrink-0 md:hidden", tr("Show"))
            });
            let computer = (computer.len() > 1).then(|| {
                segmented(segments(computer), move || Some(chosen(false)), show, "glass-chip shrink-0 hidden md:inline-flex", tr("Show"))
            });
            let (phone, computer) = (phone.unwrap_or_default(), computer.unwrap_or_default());
            view! { (phone) (computer) }
        })
    };
    view! {
        header(class="main-head absolute inset-x-0 top-0 z-30 pl-[var(--edge-left,var(--space))] pr-[var(--edge-right,var(--space))] pb-1/3", data-size-var="--header-height") {
            div(class="flex h-[var(--entry-height)] w-full items-center gap-1 pl-1/3") {
                (crate::ui::channel_badge(Some("server-minimalistic".to_owned()), "h-9 w-9 flex-none", "h-[18px] w-[18px]"))
                div(class="min-w-0 flex-1 px-1/3") {
                    h1(class="truncate text-[15px] font-semibold leading-tight tracking-tight") { (tr("Server")) }
                    (subtitle)
                }
                (choose)
            }
        }
    }
}

/// The Server view, for whoever may watch the server or has terminals on it.
#[component]
pub fn ServerView() -> View {
    let store = use_context::<Store>();
    let terminals = use_context::<Terminals>();
    let monitor = use_context::<Monitor>();
    let view_ref = create_node_ref();
    let watching = create_selector(move || store.may_monitor());
    let terminal = create_selector(move || store.terminal.get());
    let both = create_selector(move || watching.get() && terminal.get());
    let resources = create_selector(move || watching.get() || terminal.get());
    let configures = create_selector(move || crate::settings::has_server_settings(store));
    let sides = create_selector(move || resources.get() && configures.get());
    let side = create_signal(Side::Resources);
    // Whoever has only one side sees it.
    create_effect(move || {
        if !resources.get() && configures.get() {
            side.set(Side::Settings);
        } else if !configures.get() {
            side.set(Side::Resources);
        }
    });
    // (Rebuilt only when what one may do on the server changes.)
    let powers = create_memo(move || crate::settings::SERVER_ACTS.iter().map(|act| store.may(*act)).collect::<Vec<bool>>());
    let settings = move || {
        if !configures.get() {
            return view! {};
        }
        let powers = powers.get_clone();
        untrack(|| {
            let cards = crate::settings::server_section(store, &powers);
            view! {
                div(
                    class="server-settings glass-page absolute inset-0 overflow-y-auto overflow-x-hidden pl-[var(--edge-left,var(--space))] pr-[var(--edge-right,var(--space))]",
                    style="padding-top: calc(var(--header-height, 64px) + var(--header-ramp)); padding-bottom: calc(var(--space-3) + var(--safe-bottom));",
                ) {
                    div(class="mx-auto w-full max-w-2xl space-y-[var(--space)]") { (cards) }
                }
            }
        })
    };
    watch_device(store);
    let state = create_selector(move || link(store));
    let height = create_signal(
        storage()
            .and_then(|s| s.get_item(STATS_KEY).ok().flatten()?.parse::<f64>().ok().filter(|h| h.is_finite() && *h >= 0.0)),
    );
    let class = move || {
        let layout = match (watching.get(), terminal.get()) {
            (true, true) => "both",
            (true, false) => "stats-only",
            _ => "terminals-only",
        };
        let offline = if state.get() == Link::Down { " offline" } else { "" };
        let side = if side.get() == Side::Settings { " settings" } else { "" };
        format!("server-view {layout}{offline}{side}")
    };
    let style = move || height.get().map(|h| format!("--stats-height:{h:.0}px")).unwrap_or_default();
    let part = move || match terminals.part.get() {
        Part::Stats => "stats",
        Part::Terminal => "terminal",
    };
    let stats = move || {
        if watching.get() {
            untrack(|| {
                let content = crate::monitor::stats(monitor);
                // The cards pass under the header (and the key numbers) and down to the window's bottom, over blur
                // gradients like a conversation's and the settings'.
                view! {
                    section(class="server-stats", aria-label=tr("The server's resources")) {
                        div(class="menu-blur upper server-blur", data-blur="to top", aria-hidden="true")
                        (content)
                        div(class="menu-blur edge-blur", data-blur="to bottom", aria-hidden="true")
                    }
                }
            })
        } else {
            view! {}
        }
    };
    // On a computer, the line between the stats and the terminals, and the blur the cards pass under as they go on down
    // behind the terminals' pane (see-through glass), as a conversation's messages pass under the message box.
    let line = move || {
        if both.get() {
            untrack(|| {
                let line = split(view_ref, height);
                view! {
                    (line)
                    div(class="menu-blur terminal-blur", data-blur="to bottom", aria-hidden="true")
                }
            })
        } else {
            view! {}
        }
    };
    let terminals_pane = move || {
        if terminal.get() {
            untrack(|| view! { TerminalPane() })
        } else {
            view! {}
        }
    };
    let down = move || {
        if state.get() == Link::Down {
            untrack(|| unreachable(store))
        } else {
            view! {}
        }
    };

    view! {
        section(r#ref=view_ref, class=class, style=style, data-part=part, aria-label=tr("Server")) {
            (header(monitor, terminals, both, watching, side, sides))
            div(class="server-body", "inert"=move || crate::ui::inert(state.get() == Link::Down || side.get() == Side::Settings)) {
                (stats)
                (line)
                (terminals_pane)
            }
            div(class="server-settings-layer", "inert"=move || crate::ui::inert(side.get() != Side::Settings)) {
                // (The cards pass under the header through its blur gradient, as the settings' do, on a computer as on
                // a phone.)
                div(class="menu-blur upper", data-blur="to top", aria-hidden="true")
                (settings)
                div(class="menu-blur edge-blur", data-blur="to bottom", aria-hidden="true")
            }
            (down)
        }
    }
}
