//! The interface's small parts, shared by every screen: icons (Solar, drawn in the text's colour), people's pictures
//! (their profile picture, or a person on a gradient of the theme), channel badges, and the floating dialog.

use polybius_protocol::{Id};
use sycamore::{prelude::*, web::StringAttribute};
use wasm_bindgen::JsCast;

use crate::{i18n::tr, store::Store};

/// Whether the person says yes to `question`, asked in the browser's own dialog (no answer, no window: no).
pub fn confirm(question: &str) -> bool {
    web_sys::window().and_then(|w| w.confirm_with_message(question).ok()).unwrap_or(false)
}

/// The address of a Solar icon: `style/name` (`linear/chat-round`), or a bare name in the linear style.
pub fn icon_url(name: &str) -> String {
    if name.contains('/') { format!("/icons/solar/{name}.svg") } else { format!("/icons/solar/linear/{name}.svg") }
}

/// An icon, as a mask filled with the text's colour, so it follows every theme. `class` sizes it (`h-5 w-5` is the
/// default size).
pub fn icon(name: impl AsRef<str>, class: &str) -> View {
    let style = format!("--i:url({})", icon_url(name.as_ref()));
    let class = format!("icon {class}");
    view! { span(class=class, style=style, aria-hidden="true") }
}

/// Sound bars, rising and falling out of step: a recording under way (`self_notes.rs`), and, `small`, a voice message
/// playing beside a sidebar entry's name (`player::playing_mark`): one look for sound, wherever it shows.
pub fn sound_bars(small: bool) -> View {
    let class = if small { "rec-bars small" } else { "rec-bars" };
    view! { span(class=class, aria-hidden="true") { span {} span {} span {} span {} span {} } }
}

/// The person drawn for someone without a picture.
pub const PERSON: &str = "user-rounded";

/// Which of the theme's three gradients someone without a picture shows on (`g0` to `g2`): the same for them
/// everywhere and every time, drawn from their identifier's characters (a name, not a number: no order is read in it).
pub fn tone_of(user_id: Id) -> u32 {
    user_id.as_str().bytes().map(u32::from).sum::<u32>() % 3
}

/// Someone's picture: their profile picture, or a person (never initials, whatever their name holds) on one of the
/// theme's gradients (an agent's: a star on the accent). The person is not the profile's own icon (`user-circle`). It follows their profile as it changes. `size` gives its classes (`h-9 w-9 text-xs`).
pub fn avatar(store: Store, user_id: Id, size: &'static str) -> View {
    let who = create_selector(move || store.user(user_id).map(|u| (u.display_name, u.avatar, u.is_agent)));
    view! {
        (match who.get_clone() {
            Some((name, Some(version), _)) => {
                let src = crate::api::ws_path(&format!("/api/users/{user_id}/avatar?v={version}"));
                view! { img(class=format!("avatar {size}"), src=src, alt=name, loading="lazy", draggable="false") }
            }
            Some((name, None, true)) => view! {
                span(class=format!("avatar agent {size}"), title=name) { (icon("stars-minimalistic", "h-[55%] w-[55%]")) }
            },
            Some((name, None, false)) => {
                let class = format!("avatar g{} {size}", tone_of(user_id));
                view! { span(class=class, title=name) { (icon(PERSON, "h-[55%] w-[55%]")) } }
            }
            None => view! { span(class=format!("avatar g0 {size}")) { (icon(PERSON, "h-[55%] w-[55%]")) } },
        })
    }
}

/// The workspace's icon: the picture a head set, else a workspace's own glyph (buildings) in a soft circle of the
/// accent, as a channel's hash (never Polybius's mark: the workspace is its people's, not the app's). `size` gives its
/// classes (`h-9 w-9`), `mark` the size of the glyph inside it.
pub fn workspace_icon(store: Store, size: &'static str, mark: &'static str) -> View {
    let version = create_selector(move || store.space.with(|s| s.icon));
    view! {
        (match version.get() {
            Some(version) => {
                let src = crate::api::ws_path(&format!("/api/space/icon?v={version}"));
                view! { img(class=format!("face-picture rounded-full {size}"), src=src, alt="", draggable="false") }
            }
            None => channel_badge(Some("linear/buildings-2".into()), size, mark),
        })
    }
}

/// A channel's icon in a soft circle of the accent (a hash when it has none).
pub fn channel_badge(icon_name: Option<String>, size: &'static str, icon_size: &'static str) -> View {
    let glyph = icon(icon_name.unwrap_or_else(|| "linear/hashtag".into()), icon_size);
    let class = format!("channel-badge {size}");
    view! { span(class=class) { (glyph) } }
}

/// A channel's face: its picture, else its icon in a soft circle of the accent (a hash when it has neither).
pub fn channel_face(
    channel_id: Id,
    picture: Option<i64>,
    icon_name: Option<String>,
    size: &'static str,
    icon_size: &'static str,
) -> View {
    match picture {
        Some(version) => {
            let src = crate::api::ws_path(&format!("/api/channels/{channel_id}/picture?v={version}"));
            view! { img(class=format!("face-picture rounded-full {size}"), src=src, alt="", loading="lazy", draggable="false") }
        }
        None => channel_badge(icon_name, size, icon_size),
    }
}

/// A sidebar entry's picture, in a frame that draws a ring around it while the entry has something new (its row is
/// `.unread`: styles.css). A party's presence dot stays above the ring.
pub fn ring_frame(picture: View) -> View {
    view! { span(class="ring-frame") { (picture) } }
}

/// A dialog floating over the app, over a blur: a pane of glass rising in. Clicking outside it, or Escape, calls
/// `close` (which takes it away: it is called from events, never from an effect, since closing disposes the dialog).
pub fn dialog(close: impl Fn() + Copy + 'static, title: &'static str, wide: bool, content: View) -> View {
    dialog_sized(close, title, if wide { "max-w-2xl" } else { "max-w-md" }, content)
}

/// A dialog (see `dialog`) as wide as `width` lets it be (a Tailwind `max-w-…` class).
pub fn dialog_sized(close: impl Fn() + Copy + 'static, title: &'static str, width: &'static str, content: View) -> View {
    let on_key = move |e: web_sys::KeyboardEvent| {
        if e.key() == "Escape" {
            close();
        }
    };
    // Focus moves into the dialog as it opens (its first field, else the dialog itself), and back to where it was when
    // it closes.
    let pane = create_node_ref();
    let before = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.active_element())
        .and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok());
    on_mount(move || {
        let Some(pane) = pane.try_get().and_then(|n| n.dyn_into::<web_sys::HtmlElement>().ok()) else { return };
        let field = pane
            .query_selector("input:not([type=hidden]):not([disabled]), textarea:not([disabled])")
            .ok()
            .flatten()
            .and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok());
        // (On a phone, a field focused unasked brings up the keyboard over half the dialog.)
        let _ = match field.filter(|_| !touch_only()) {
            Some(field) => field.focus(),
            None => pane.focus(),
        };
    });
    on_cleanup(move || {
        if let Some(element) = &before {
            let _ = element.focus();
        }
    });
    view! {
        div(class="dialog-frame fixed inset-x-0 z-[70] flex items-end justify-center sm:items-center", on:keydown=on_key) {
            div(class="backdrop", on:click=move |_| close())
            div(
                r#ref=pane,
                class=format!("glass pane layered spawn relative flex max-h-[min(44rem,100%)] w-full {width} flex-col overflow-hidden outline-none"),
                role="dialog",
                aria-modal="true",
                aria-label=title,
                tabindex="-1",
            ) {
                // What the dialog holds scrolls under its title, through the title's blur.
                div(class="pane-bar top flex items-center gap-1 px-2 pt-2 pb-1", data-size-var="--bar-top") {
                    h2(class="flex-1 text-lg font-semibold tracking-tight") { (title) }
                    button(r#type="button", class="btn btn-icon btn-small", aria-label=tr("Close"), on:click=move |_| close()) {
                        (icon("close-circle", "h-5 w-5"))
                    }
                }
                div(class="pane-blur upper", data-blur="to top", aria-hidden="true")
                div(class="under-bars from-top min-h-0 flex-1 overflow-y-auto px-2 pb-2", data-scroll-edges="fade") { (content) }
            }
        }
    }
}

/// One of the sidebar's own pills, below the workspace's (the Server, Search, Files, Tickets): its badge's
/// icon, its name (said in the language shown: `tr`), and the view it opens, lit while that view shows. `kind` names it
/// (`server`: `.server-entry`, `.server-pill`, `.server-badge`); `label`, what a screen reader says of it, when more
/// than its name; `mark`, a mark on its badge's corner; `end`, what follows its name (a count, a shortcut's keys);
/// `shortcut`, its keys as a screen reader is told them. Every such pill is this one, so that they look and behave
/// alike.
pub struct SidePill {
    pub kind: &'static str,
    pub icon: &'static str,
    pub name: &'static str,
    pub current: ReadSignal<bool>,
    pub label: Option<Box<dyn Fn() -> String>>,
    pub mark: View,
    pub end: View,
    pub shortcut: Option<&'static str>,
}

impl SidePill {
    /// The pill of one of the app's own screens: its key, icon and name (`Screen`), lit while it shows.
    pub fn new(store: Store, screen: crate::store::Screen) -> Self {
        let current = create_selector(move || store.screen.get() == screen);
        let (kind, icon, name) = (screen.key(), screen.icon(), screen.name().unwrap_or_default());
        Self { kind, icon, name, current, label: None, mark: View::default(), end: View::default(), shortcut: None }
    }

    /// The same pill, with a count after its name (shown when more than none) that its label says too (`label`, given
    /// the count).
    pub fn with_count(mut self, count: ReadSignal<usize>, label: impl Fn(usize) -> String + 'static) -> Self {
        self.label = Some(Box::new(move || label(count.get())));
        self.end = view! {
            (move || {
                let n = count.get();
                if n > 0 { view! { span(class="unread-count") { (n.to_string()) } } } else { view! {} }
            })
        };
        self
    }

    /// The pill, opening its view with `open`.
    pub fn view(self, open: impl Fn() + 'static) -> View {
        let Self { kind, icon: glyph, name, current, label, mark, end, shortcut } = self;
        let class = move || {
            if current.get() { format!("row-pill side-row {kind}-pill active") } else { format!("row-pill side-row {kind}-pill") }
        };
        let label = move || label.as_ref().map_or_else(|| name.to_owned(), |label| label());
        view! {
            div(class=format!("side-entry {kind}-entry")) {
                button(
                    r#type="button",
                    class=class,
                    aria-current=move || if current.get() { "page" } else { "false" },
                    aria-label=label,
                    aria-keyshortcuts=shortcut,
                    on:click=move |_| open(),
                ) {
                    span(class="relative inline-flex flex-none") {
                        span(class=format!("channel-badge {kind}-badge h-9 w-9")) { (icon(glyph, "h-[18px] w-[18px]")) }
                        (mark)
                    }
                    span(class="min-w-0 flex-1 truncate") { (name) }
                    (end)
                }
            }
        }
    }
}

/// One of a segmented control's choices: its value, what it shows, its name for screen readers (when its words may be
/// hidden, only an icon showing on a phone), and its tooltip.
pub struct Segment<T> {
    pub value: T,
    pub content: View,
    pub name: Option<String>,
    pub tip: Option<String>,
}

impl<T> Segment<T> {
    pub fn new(value: T, content: impl Into<View>) -> Self {
        Self { value, content: content.into(), name: None, tip: None }
    }

    /// The same segment, named for screen readers.
    pub fn named(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// The same segment, with a tooltip.
    pub fn with_tip(mut self, tip: impl Into<String>) -> Self {
        self.tip = Some(tip.into());
        self
    }
}

/// A choice among a few, as one control: its segments in a soft tray, all as wide as the widest whatever their words,
/// and a pill of glass that slides to the one chosen (styles.css, `.segmented`). `chosen` is read reactively; `pick` is
/// called with another segment's value when it is pressed. `class` goes on the tray (`glass-chip shrink-0`), `label`
/// names the group. Too wide for its place, the tray scrolls sideways rather than squeeze its words.
pub fn segmented<T: Clone + PartialEq + 'static>(
    segments: Vec<Segment<T>>,
    chosen: impl Fn() -> Option<T> + 'static,
    pick: impl Fn(T) + 'static,
    class: &'static str,
    label: impl Into<StringAttribute>,
) -> View {
    segmented_with(segments, chosen, pick, format!("segmented {class}"), label)
}

/// A choice among options that may be too many, or too long, for a phone's width: the segmented control from a small
/// tablet's width up (`sm`), and below it a menu, which never scrolls sideways. `label` names the control, `name` the
/// menu (for screen readers).
pub fn choice<T: Clone + PartialEq + 'static>(
    options: Vec<(T, String)>,
    chosen: impl Fn() -> Option<T> + Clone + 'static,
    pick: impl Fn(T) + Clone + 'static,
    class: &'static str,
    label: impl Into<StringAttribute>,
    name: &'static str,
) -> View {
    let segments = options.iter().map(|(value, words)| Segment::new(value.clone(), words.clone())).collect();
    let tray =
        segmented_with(segments, chosen.clone(), pick.clone(), format!("segmented hidden sm:inline-flex {class}"), label);
    let choices = options.into_iter().map(|(value, words)| crate::menu::Choice::new(value, words)).collect();
    let look = crate::menu::Look { name, icon: None, placeholder: tr("Choose"), class: "max-w-full sm:hidden" };
    let list = crate::menu::menu(choices, chosen, pick, look);
    view! { (tray) (list) }
}

/// An on and off switch: a track with a knob, the knob on the left while off and on the right, the track in the
/// accent, while on (styles.css, `.toggle`). No words: its label names it for screen readers (`role="switch"`, with
/// `aria-checked`), and it takes the keyboard as any button does (Space or Enter).
pub fn switch(on: impl Fn() -> bool + 'static, set: impl Fn(bool) + 'static, label: impl Into<StringAttribute>) -> View {
    let on = create_memo(on);
    view! {
        button(
            r#type="button",
            class=move || if on.get() { "toggle on" } else { "toggle" },
            role="switch",
            aria-checked=move || on.get().to_string(),
            aria-label=label,
            on:click=move |_| set(!on.get_untracked()),
        ) {
            span(class="toggle-knob", aria-hidden="true")
        }
    }
}

fn segmented_with<T: Clone + PartialEq + 'static>(
    segments: Vec<Segment<T>>,
    chosen: impl Fn() -> Option<T> + 'static,
    pick: impl Fn(T) + 'static,
    class: impl Into<StringAttribute>,
    label: impl Into<StringAttribute>,
) -> View {
    let count = segments.len();
    let values: Vec<T> = segments.iter().map(|s| s.value.clone()).collect();
    let at = create_memo(move || {
        let now = chosen();
        now.and_then(|v| values.iter().position(|x| *x == v))
    });
    let pick = std::rc::Rc::new(pick);
    let buttons = segments
        .into_iter()
        .enumerate()
        .map(|(i, segment)| {
            let pick = pick.clone();
            let Segment { value, content, name, tip } = segment;
            view! {
                button(
                    r#type="button",
                    class="segment",
                    aria-pressed=move || (at.get() == Some(i)).to_string(),
                    aria-label=name,
                    title=tip,
                    on:click=move |_| if at.get_untracked() != Some(i) { pick(value.clone()) },
                ) { (content) }
            }
        })
        .collect::<Vec<_>>();
    // Where the pill stands: the number of segments and the one chosen (none: the pill fades away).
    let style = move || match at.get() {
        Some(i) => format!("--n:{count};--at:{i}"),
        None => format!("--n:{count};--at:0;--pill:0"),
    };
    view! {
        div(class=class, role="group", aria-label=label) {
            div(class="segment-track", style=style) {
                span(class="segment-pill", aria-hidden="true")
                (buttons)
            }
        }
    }
}

/// How long what leaves (a dialog, the thread, a notice) stays for its leaving animation (styles.css, `.leaving`).
pub const LEAVING_MS: u32 = 160;
/// The same for a veil, which fades as slowly as the pane it was behind slides away (`--slow`).
pub const VEIL_LEAVING_MS: u32 = 320;

/// Keeps what `source` says shown a little after it goes, for its leaving animation: the value to show (the last one,
/// while it leaves), and whether it is leaving. A value that comes meanwhile shows at once.
pub fn linger<T: Clone + PartialEq + 'static>(
    source: impl Fn() -> Option<T> + 'static,
    ms: u32,
) -> (ReadSignal<Option<T>>, ReadSignal<bool>) {
    let shown = create_signal(None::<T>);
    let leaving = create_signal(false);
    let turn = create_signal(0u32);
    create_effect(move || {
        let now = source();
        let next = turn.get_untracked().wrapping_add(1);
        turn.set(next);
        match now {
            Some(value) => {
                if leaving.get_untracked() {
                    leaving.set(false);
                }
                if shown.with_untracked(|s| s.as_ref() != Some(&value)) {
                    shown.set(Some(value));
                }
            }
            None if shown.with_untracked(Option::is_some) => {
                leaving.set(true);
                gloo_timers::callback::Timeout::new(ms, move || {
                    if turn.is_alive() && turn.get_untracked() == next {
                        shown.set(None);
                        leaving.set(false);
                    }
                })
                .forget();
            }
            None => {}
        }
    });
    (*shown, *leaving)
}

/// What a screen's page leaves free at its foot (`screen_page`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PageFoot {
    /// The stage's foot, as high as the conversation's message box (`--stage-foot`): a page with nothing at its foot.
    Stage,
    /// A message box of its own over its foot (Search's, a conversation's), lifted with the keyboard.
    Composer,
}

/// A screen's header (the Server, Search, the Files pill's, Tickets): over its page, its height told to the stage
/// (`--header-height`), with its row (`row`: its title, `screen_title`, then its own controls).
pub fn screen_head(row: View) -> View {
    head("flex h-[var(--entry-height)] w-full items-center gap-1 pl-1/3", row)
}

/// The settings' header (one's own, the workspace's): as a screen's, its row as wide as their cards.
pub fn settings_head(row: View) -> View {
    head("mx-auto flex h-[var(--entry-height)] w-full max-w-2xl items-center gap-1", row)
}

fn head(row_class: &'static str, row: View) -> View {
    view! {
        header(class="main-head absolute inset-x-0 top-0 z-30 pl-[var(--edge-left,var(--space))] pr-[var(--edge-right,var(--space))] pb-1/3", data-size-var="--header-height", data-size-var-on=".main-area") {
            div(class=row_class) { (row) }
        }
    }
}

/// A screen's title in its header: its badge (its icon, as its pill's), its name, and what goes under it
/// (`under`: a line of its own, or nothing).
pub fn screen_title(screen: crate::store::Screen, under: View) -> View {
    let title = head_title(screen.name().unwrap_or_default().to_owned(), under);
    view! {
        (channel_badge(Some(screen.icon().to_owned()), "h-9 w-9 flex-none", "h-[18px] w-[18px]"))
        (title)
    }
}

/// A header's title: its name, and what goes under it (`under`: a line of its own, or nothing). It takes the room the
/// header's other things leave.
pub fn head_title(name: String, under: View) -> View {
    view! {
        div(class="min-w-0 flex-1 px-1/3 leading-tight") {
            h1(class="truncate text-[15px] font-semibold leading-tight tracking-tight") { (name) }
            (under)
        }
    }
}

/// A screen's page: glass panes that scroll beneath its header, from its header's foot to what `foot` leaves free,
/// within the stage's edges. `class` is its own; `page` takes its element.
pub fn screen_page(class: &'static str, page: NodeRef, foot: PageFoot, content: View) -> View {
    let class = format!("{class} glass-page absolute inset-0 overflow-y-auto overflow-x-hidden overscroll-contain pl-[var(--edge-left,var(--space))] pr-[var(--edge-right,var(--space))]");
    let style = match foot {
        PageFoot::Stage => "padding-top: calc(var(--header-height, 64px) + var(--blur-distance)); padding-bottom: calc(var(--stage-foot, var(--composer-height, 90px)) + var(--blur-distance));",
        PageFoot::Composer => "padding-top: calc(var(--header-height, 64px) + var(--blur-distance)); padding-bottom: calc(var(--composer-height, 90px) + var(--blur-distance) + var(--keyboard-lift, 0px));",
    };
    view! {
        div(r#ref=page, class=class.trim_start().to_owned(), style=style) { (content) }
    }
}

/// Shows one of the app's own screens (the Server, Search, Files, Tickets) as its pill does: from another screen, cross-
/// faded in its place; from the sidebar on a phone, at once with the sidebar closed; already shown, the sidebar closed.
pub fn show_screen(store: crate::store::Store, screen: crate::store::Screen) {
    if store.screen.get_untracked() == screen {
        store.sidebar_open.set(false);
    } else if store.sidebar_open.get_untracked() {
        store.screen.set(screen);
        store.sidebar_open.set(false);
    } else {
        cross_fade(move || store.screen.set(screen));
    }
}

/// The classes of one of several views kept in the page while another may show in its place (a conversation's
/// messages and its files, the conversation and the settings): laid over one another, the one not shown hidden.
pub fn layer_class(shown: bool) -> &'static str {
    if shown { "view-layer" } else { "view-layer away" }
}

/// A full-stage window floating beneath the stage header and extending down over the composer space: shared by the
/// agent browser (`browser_tabs::stage_window`), the Files pill's open file (`user_files::FilesView`) and the widened
/// repo file viewer (`notes::viewer`, which takes its classes, `stage_window_class`, on the pane it already is, so
/// widening never rebuilds the file), so every full-stage element looks and behaves identically.
pub fn stage_window(extra_class: &str, label: &'static str, content: View) -> View {
    let class = stage_window_class(extra_class);
    view! {
        div(class=class, role="region", aria-label=label) { (content) }
    }
}

/// What opens or folds a part of a list, the same everywhere (a memory's kind, a review's earlier comments, a list's
/// closed tickets): its icon if any, its label, how many if told, and a chevron that turns as it opens.
pub fn fold_toggle(
    extra_class: &'static str,
    glyph: Option<&'static str>,
    label: View,
    count: Option<String>,
    open: impl Fn() -> bool + Copy + 'static,
    mut toggle: impl FnMut() + 'static,
) -> View {
    let class = format!("fold-toggle {extra_class}");
    view! {
        button(r#type="button", class=class, aria-expanded=move || open().to_string(), on:click=move |_| toggle()) {
            (glyph.map(|g| icon(g, "h-4 w-4")).unwrap_or_default())
            span(class="min-w-0 truncate") { (label) }
            (count.clone().map(|n| view! { span(class="role-tag") { (n) } }).unwrap_or_default())
            span(class=move || if open() { "chevron open" } else { "chevron" }, aria-hidden="true") {
                (icon("alt-arrow-down", "h-4 w-4"))
            }
        }
    }
}

/// The way back to where one came from: an arrow and the name of that place (`to`), one look everywhere. `class` adds
/// the button's own (where it shows, how it sits, `btn-glass` over a blur).
pub fn back_button(to: &'static str, class: &'static str, go: impl Fn() + 'static) -> View {
    let class = format!("btn btn-small {class}");
    view! {
        button(r#type="button", class=class.trim_end().to_owned(), on:click=move |_| go()) {
            (icon("alt-arrow-left", "h-4 w-4"))
            (to)
        }
    }
}

/// The way to where a thing is, at the end of its row or bar: a file's or a list's channel, the message a ticket was
/// asked in, a newer proposal. One look and one icon everywhere; `label` says where it leads.
pub fn go_there(label: &'static str, go: impl Fn() + 'static) -> View {
    view! {
        button(
            r#type="button",
            class="btn btn-small btn-glass go-there",
            title=label,
            aria-label=label,
            on:click=move |_| go(),
        ) {
            (icon("arrow-right-up", "h-4 w-4"))
            span { (label) }
        }
    }
}

/// The classes of a full-stage window (`stage_window`), with its own (`extra_class`, or none).
pub fn stage_window_class(extra_class: &str) -> String {
    if extra_class.is_empty() {
        "stage-window glass layered pane".to_owned()
    } else {
        format!("stage-window {extra_class} glass layered pane")
    }
}

/// A picture that may be changed (one's own, an agent's, a channel's, the workspace's icon), the app's only way to
/// change one: the picture itself is the button (under the pointer, a camera comes over it as the picture blurs behind
/// it), and the way to remove it lies just below it, kept in its place, unseen, while there is none (nothing moves
/// when one comes or goes). `picture` is the picture as shown; `label` says what a press does ("Change the picture");
/// `on_file` takes the file picked.
pub fn picture_editor(
    picture: View,
    label: impl Fn() -> String + Copy + 'static,
    has_picture: impl Fn() -> bool + Copy + 'static,
    uploading: impl Fn() -> bool + Copy + 'static,
    on_file: impl Fn(web_sys::Event) + 'static,
    remove: impl Fn() + Copy + 'static,
) -> View {
    let picker = create_node_ref();
    let pick = move |_| {
        if let Some(input) = picker.try_get().and_then(|n| n.dyn_into::<web_sys::HtmlElement>().ok()) {
            input.click();
        }
    };
    view! {
        div(class="picture-edit") {
            input(r#ref=picker, r#type="file", accept="image/png,image/jpeg,image/gif,image/webp,image/*", class="hidden", on:change=on_file)
            button(
                r#type="button",
                class=move || if uploading() { "picture-change busy" } else { "picture-change" },
                aria-label=move || if uploading() { tr("Uploading…").to_string() } else { label() },
                title=move || if uploading() { tr("Uploading…").to_string() } else { label() },
                disabled=uploading,
                on:click=pick,
            ) {
                (picture)
                span(class="picture-veil", aria-hidden="true") { (icon("camera-add", "h-[38%] w-[38%]")) }
            }
            button(
                r#type="button",
                class=move || if has_picture() { "btn btn-small btn-danger" } else { "btn btn-small btn-danger invisible" },
                on:click=move |_| remove(),
            ) { (tr("Remove")) }
        }
    }
}

/// A number field, the app's only one that steps: the value, its unit after it (a "K" of thousands, say: dimmer, part
/// of the field, never typed or erased), and a step up and a step down stacked on its right, inside it; ↑ and ↓ in the
/// field step it as they do. What is typed is kept (`commit`) when the field is left or Enter is pressed. `label` names
/// it for screen readers; `more` and `less` name its steps (their tips); `can` says whether a step up (`true`) or down
/// may be taken, `step` takes it.
#[allow(clippy::too_many_arguments)]
pub fn stepper(
    label: String,
    title: Option<String>,
    unit: Option<String>,
    (more, less): (String, String),
    typed: Signal<String>,
    disabled: impl Fn() -> bool + Copy + 'static,
    can: impl Fn(bool) -> bool + Copy + 'static,
    step: impl Fn(bool) + Copy + 'static,
    commit: impl Fn() + Copy + 'static,
) -> View {
    let input = create_node_ref();
    // (As wide as what it holds, so the unit follows the value.)
    let width = move || format!("width: {}ch", typed.with(|t| t.chars().count()).max(1));
    let on_key = move |e: web_sys::KeyboardEvent| {
        let up = match e.key().as_str() {
            "ArrowUp" => true,
            "ArrowDown" => false,
            _ => return,
        };
        e.prevent_default();
        commit();
        if can(up) {
            step(up);
        }
    };
    // (A press anywhere in the field but its steps puts the caret in the value.)
    let focus_value = move |e: web_sys::MouseEvent| {
        let on_step = e.target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()).is_some_and(|t| t.closest(".stepper-step").ok().flatten().is_some());
        if on_step {
            return;
        }
        if let Some(field) = input.try_get().and_then(|n| n.dyn_into::<web_sys::HtmlElement>().ok()) {
            e.prevent_default();
            let _ = field.focus();
        }
    };
    let arrow = move |up: bool, name: String| {
        let (glyph, name_label) = (if up { "alt-arrow-up" } else { "alt-arrow-down" }, name.clone());
        view! {
            button(
                r#type="button",
                class="stepper-step",
                tabindex="-1",
                aria-label=name_label,
                title=name,
                disabled=move || disabled() || !can(up),
                on:click=move |_| {
                    commit();
                    step(up);
                },
            ) { (icon(glyph, "h-3 w-3")) }
        }
    };
    let title = title.unwrap_or_default();
    let group_label = label.clone();
    let (up_view, down_view) = (arrow(true, more), arrow(false, less));
    let unit_view = match unit {
        Some(unit) => view! { span(class="stepper-unit", aria-hidden="true") { (unit) } },
        None => view! {},
    };
    view! {
        div(
            class=move || if disabled() { "field stepper disabled" } else { "field stepper" },
            role="group",
            aria-label=group_label,
            on:mousedown=focus_value,
        ) {
            input(
                r#ref=input,
                class="stepper-value",
                r#type="text",
                inputmode="numeric",
                aria-label=label,
                title=title,
                style=width,
                disabled=disabled,
                bind:value=typed,
                on:change=move |_| commit(),
                on:keydown=on_key,
            )
            (unit_view)
            span(class="stepper-steps") {
                (up_view)
                (down_view)
            }
        }
    }
}

/// Whether the page is used with a finger (a phone, a tablet): there, a field focused unasked brings the keyboard up,
/// so nothing takes the focus by itself.
pub fn touch_only() -> bool {
    web_sys::window().and_then(|w| w.match_media("(pointer: coarse)").ok().flatten()).is_some_and(|q| q.matches())
}

/// The `inert` attribute of a view kept hidden: it takes no focus, no click and no key, and screen readers skip it.
pub fn inert(hidden: bool) -> Option<&'static str> {
    hidden.then_some("")
}

/// Runs `change` (a switch from one view to another) at once: the views it swaps (each a `view-layer`) cross-fade
/// (styles.css) under the stage's blurs, which stay as they are, never pictured, hidden or drawn again. (A view
/// transition pictured the page, and a browser may picture it without its blurs: they went for a moment, then came
/// back at once.)
pub fn cross_fade(change: impl FnOnce() + 'static) {
    change();
}

/// Says that the lists one drags to reorder (`public/ui/reorder.js`) are about to change their order: their entries are
/// pictured where they are, and slide from there to their new places once the page has moved them.
pub fn before_reorder() {
    use wasm_bindgen::JsValue;
    let Some(window) = web_sys::window() else { return };
    let snapshot = js_sys::Reflect::get(&window, &JsValue::from_str("polybiusReorder"))
        .ok()
        .filter(JsValue::is_object)
        .and_then(|island| Some((js_sys::Reflect::get(&island, &JsValue::from_str("snapshot")).ok()?, island)))
        .and_then(|(f, island)| Some((f.dyn_into::<js_sys::Function>().ok()?, island)));
    if let Some((snapshot, island)) = snapshot {
        let _ = snapshot.call0(&island);
    }
}

/// How often `light_up` looks for what a link led to, in milliseconds.
const LOOK_EVERY_MS: u32 = 50;

/// How long `light_up` looks for what a link led to once what it is in has loaded: 3 s, as it is laid out (a view
/// fading in, a page of messages put in place).
const LOOK_MS: f64 = 3_000.0;

/// How long `light_up` waits for what a link led to to be read (a slow answer, a page opening): 15 s, then it is given
/// up.
const WAIT_MS: f64 = 15_000.0;

/// Brings what a link led to (`target`: a message, a ticket, a comment on a line) into view in `list` (`scroll`: smoothly,
/// or at once where a list loads more as it moves), and lights it up a moment (the shared `.lit`), once it shows there:
/// the element whose `attribute` is its `key`. It is looked for every 50 ms while it is being read (until `loaded`
/// says it is in what the list shows), for 15 s at most (`WAIT_MS`), then for 3 s at most (`LOOK_MS`). `target` is
/// cleared once it is found, or given up on: then `missing`, if given, is said (the store's notice), never nothing
/// where a person asked. Set again, it is looked for again from the start; the looking ends with what called it.
pub fn light_up<T, L>(
    target: Signal<Option<T>>,
    list: NodeRef,
    attribute: &'static str,
    key: fn(&T) -> String,
    loaded: L,
    missing: Option<&'static str>,
    scroll: web_sys::ScrollBehavior,
) where
    T: Clone + PartialEq + 'static,
    L: Fn(&T) -> bool + Copy + 'static,
{
    let store = try_use_context::<Store>();
    // (Counts each time it is set: one looking at a time, the latest. Gone with what called it, as its node is.)
    let round = create_signal(0u64);
    create_effect(move || {
        let Some(sought) = target.get_clone() else { return };
        let this = round.get_untracked() + 1;
        round.set_silent(this);
        let looking = Looking {
            target,
            list,
            round: (round, this),
            selector: format!("[{attribute}=\"{}\"]", key(&sought)),
            loaded,
            missing: missing.zip(store),
            scroll,
            since: js_sys::Date::now(),
            loaded_since: None,
        };
        look_for(looking, sought, 0);
    });
}

/// What `light_up` looks for, where, and since when.
struct Looking<T: 'static, L> {
    target: Signal<Option<T>>,
    list: NodeRef,
    /// The looking's counter, and its own count: a later one, or its owner gone, ends it.
    round: (Signal<u64>, u64),
    selector: String,
    loaded: L,
    missing: Option<(&'static str, Store)>,
    scroll: web_sys::ScrollBehavior,
    /// When it started, and when what it is in was first seen loaded.
    since: f64,
    loaded_since: Option<f64>,
}

impl<T: PartialEq, L> Looking<T, L> {
    /// Whether this looking is still the one wanted: its owner is there, and its target is what it looks for.
    fn wanted(&self, sought: &T) -> bool {
        let (round, this) = self.round;
        round.is_alive()
            && round.get_untracked() == this
            && self.target.is_alive()
            && self.target.with_untracked(|t| t.as_ref() == Some(sought))
    }

    /// Lets the target go, unfound, and says so.
    fn give_up(&self) {
        self.target.set(None);
        if let Some((words, store)) = self.missing {
            store.notice.set(Some(words.to_owned()));
        }
    }
}

fn look_for<T, L>(mut looking: Looking<T, L>, sought: T, delay: u32)
where
    T: Clone + PartialEq + 'static,
    L: Fn(&T) -> bool + Copy + 'static,
{
    gloo_timers::callback::Timeout::new(delay, move || {
        if !looking.wanted(&sought) {
            return;
        }
        let found = looking
            .list
            .try_get()
            .and_then(|n| n.dyn_into::<web_sys::Element>().ok())
            .and_then(|l| l.query_selector(&looking.selector).ok().flatten());
        if let Some(element) = found {
            light(&element, looking.scroll);
            looking.target.set(None);
            return;
        }
        // (The 3 s count once what it is in has loaded; until then, it is waited for, 15 s at most.)
        let now = js_sys::Date::now();
        let over = if (looking.loaded)(&sought) {
            now - *looking.loaded_since.get_or_insert(now) > LOOK_MS
        } else {
            now - looking.since > WAIT_MS
        };
        if over {
            looking.give_up();
        } else {
            look_for(looking, sought, LOOK_EVERY_MS);
        }
    })
    .forget();
}

/// Brings `element` into view (`scroll`, at once where the person asks for less motion) and lights it up a moment
/// (`.lit`), again if it was lit already.
fn light(element: &web_sys::Element, scroll: web_sys::ScrollBehavior) {
    let options = web_sys::ScrollIntoViewOptions::new();
    options.set_block(web_sys::ScrollLogicalPosition::Center);
    options.set_behavior(if reduced_motion() { web_sys::ScrollBehavior::Auto } else { scroll });
    element.scroll_into_view_with_scroll_into_view_options(&options);
    let classes = element.class_list();
    let _ = classes.remove_1("lit");
    // (Read again, so the light starts over for a link followed twice.)
    let _ = element.client_width();
    let _ = classes.add_1("lit");
    let element = element.clone();
    gloo_timers::callback::Timeout::new(2_400, move || {
        let _ = element.class_list().remove_1("lit");
    })
    .forget();
}

/// Whether the person asks for less motion (`prefers-reduced-motion`): what would glide or play moves at once, or not.
pub fn reduced_motion() -> bool {
    web_sys::window()
        .and_then(|w| w.match_media("(prefers-reduced-motion: reduce)").ok().flatten())
        .is_some_and(|q| q.matches())
}

/// Whether an element shows: in sight (`in_sight`), and not in a view kept hidden under another (`layer_class`).
pub fn shown(node: NodeRef) -> bool {
    in_sight(node)
        && node
            .try_get()
            .and_then(|n| n.dyn_into::<web_sys::Element>().ok())
            .is_some_and(|e| e.closest(".view-layer.away").ok().flatten().is_none())
}

/// Whether an element is in sight: the page shows, and part of the element is inside the window. What asks the server
/// every few seconds only to keep something on screen current asks this first, and skips its question otherwise.
pub fn in_sight(node: NodeRef) -> bool {
    let Some(window) = web_sys::window() else { return false };
    if window.document().is_none_or(|d| d.hidden()) {
        return false;
    }
    let Some(element) = node.try_get().and_then(|n| n.dyn_into::<web_sys::Element>().ok()) else { return false };
    let rect = element.get_bounding_client_rect();
    let height = window.inner_height().ok().and_then(|h| h.as_f64()).unwrap_or(0.0);
    rect.height() > 0.0 && rect.bottom() > 0.0 && rect.top() < height
}

/// A sentence of the interface holding pieces of code (a command, a fixed name), each `{name}` in it shown in the mono
/// font: `words` is the sentence in the language shown (`tr`), `codes` each name's code. The sentence stays whole, so a
/// translation may put the code where its language wants it.
pub fn with_code(words: &str, codes: &[(&str, String)]) -> View {
    let mut parts: Vec<View> = Vec::new();
    let mut rest = words;
    while let Some(start) = rest.find('{') {
        let after = &rest[start + 1..];
        let Some((name, code)) = after.find('}').and_then(|end| {
            let name = &after[..end];
            codes.iter().find(|(n, _)| *n == name).map(|(_, code)| (name, code.clone()))
        }) else {
            parts.push(rest[..=start].to_owned().into());
            rest = after;
            continue;
        };
        parts.push(rest[..start].to_owned().into());
        parts.push(view! { span(class="font-mono") { (code) } });
        rest = &after[name.len() + 1..];
    }
    parts.push(rest.to_owned().into());
    parts.into()
}

/// Reads the value of an input or text area from its event.
pub fn input_value(e: &web_sys::Event) -> String {
    e.target()
        .and_then(|t| {
            t.dyn_ref::<web_sys::HtmlInputElement>()
                .map(web_sys::HtmlInputElement::value)
                .or_else(|| t.dyn_ref::<web_sys::HtmlTextAreaElement>().map(web_sys::HtmlTextAreaElement::value))
        })
        .unwrap_or_default()
}
