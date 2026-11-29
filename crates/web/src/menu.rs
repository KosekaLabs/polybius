//! Polybius's menu, in place of the browser's `<select>` (whose list opens in the system's own look): a pill showing
//! the choice and a chevron, which opens a list of glass under it (above it when there is no room below), inside the
//! window. The current choice has a check mark, the one under the pointer or the keyboard is lit, and a long list
//! scrolls. The keyboard does everything: the arrows, Home and End move, the first letters of a choice jump to it,
//! Enter or Space picks, Escape or Tab closes; a click outside closes it too. It opens and closes with a short motion.
//!
//! The same list serves as a menu of actions opened from a button of another's (`anchored`: a code block's Run), each
//! row with its icon and, if it has one, a quieter detail.

use std::{cell::Cell, rc::Rc};

use sycamore::prelude::*;
use wasm_bindgen::JsCast;

use crate::{i18n::trf, ui::icon};

/// One choice: its value, its words, the heading it comes under (shown above the first choice of its group; a heading
/// with no words, a line alone), the
/// icon the pill shows while it is the one chosen (else the menu's own; in a menu of actions, the row's own), and in a
/// menu of actions, a detail shown after its words, quieter.
#[derive(Clone)]
pub struct Choice<T> {
    pub value: T,
    pub label: String,
    pub group: Option<&'static str>,
    pub icon: Option<&'static str>,
    pub detail: Option<String>,
    /// In a menu of actions, a "new" marker after its words (a workspace with something unread).
    pub dot: bool,
    /// In a menu of actions, a round swatch of this colour (r g b) before its words (a folder's colour).
    pub swatch: Option<&'static str>,
}

impl<T> Choice<T> {
    pub fn new(value: T, label: impl Into<String>) -> Self {
        Self { value, label: label.into(), group: None, icon: None, detail: None, dot: false, swatch: None }
    }

    /// The same choice, with a "new" marker (in a menu of actions).
    pub fn with_dot(mut self) -> Self {
        self.dot = true;
        self
    }

    /// The same choice, with a detail after its words (in a menu of actions).
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// The same choice, under a heading.
    pub fn under(mut self, group: &'static str) -> Self {
        self.group = Some(group);
        self
    }

    /// The same choice, with a swatch of its colour (r g b) before its words (its icon, if any, after them).
    pub fn with_swatch(mut self, rgb: &'static str) -> Self {
        self.swatch = Some(rgb);
        self
    }

    /// The same choice, with its own icon in the pill.
    pub fn with_icon(mut self, icon: &'static str) -> Self {
        self.icon = Some(icon);
        self
    }
}

/// How a menu is named and looks.
#[derive(Clone, Copy)]
pub struct Look {
    /// What is chosen, for screen readers ("Branch or tag").
    pub name: &'static str,
    /// The icon at the pill's start, if any.
    pub icon: Option<&'static str>,
    /// What the pill says while nothing is chosen.
    pub placeholder: &'static str,
    /// More classes for the pill (`max-w-full`).
    pub class: &'static str,
}

/// The list's gap from its pill, and the room it keeps from the window's edges, in pixels.
const GAP: f64 = 6.0;
const MARGIN: f64 = 8.0;
/// A choice's height and a heading's, and the tallest the list grows before it scrolls.
const ROW: f64 = 36.0;
const HEADING: f64 = 28.0;
const TALLEST: f64 = 320.0;
/// How long the list takes to go (its animation, styles.css), and how long letters typed in a row count as one word.
const CLOSING_MS: u32 = 150;
const TYPING_MS: f64 = 800.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Closed,
    Open,
    Closing,
}

/// Where the list goes, from its pill's box and the window's size: its style (which edge it hangs from, how wide and
/// tall it may be) and whether it opens upward. It opens downward unless the room below is too short for it and the
/// room above is larger; it lines up with the pill's left edge, or its right edge when the pill is in the window's
/// right half.
pub(crate) fn placement(pill: (f64, f64, f64, f64), window: (f64, f64), rows: usize, headings: usize) -> (String, bool) {
    let (left, top, right, bottom) = pill;
    let (width, height) = window;
    let wanted = (rows as f64 * ROW + headings as f64 * HEADING + 2.0 * GAP).min(TALLEST);
    let below = height - bottom - GAP - MARGIN;
    let above = top - GAP - MARGIN;
    let up = below < wanted && above > below;
    let room = if up { above } else { below };
    let tallest = room.clamp(2.0 * ROW, TALLEST);
    let across = if left + right > width {
        let edge = (width - right).max(MARGIN);
        format!("right:{edge:.0}px;max-width:{:.0}px", (width - edge - MARGIN).max(right - left))
    } else {
        let edge = left.max(MARGIN);
        format!("left:{edge:.0}px;max-width:{:.0}px", (width - edge - MARGIN).max(right - left))
    };
    let along = if up { format!("bottom:{:.0}px", height - top + GAP) } else { format!("top:{:.0}px", bottom + GAP) };
    (format!("{across};{along};min-width:{:.0}px;max-height:{tallest:.0}px", right - left), up)
}

/// The choice the letters typed lead to: the first, after the one lit, whose words start with them (ignoring case),
/// going round to the start; with the same letter typed again and again, the next one starting with it.
pub(crate) fn typed_to(labels: &[&str], typed: &str, from: Option<usize>) -> Option<usize> {
    let typed = typed.to_lowercase();
    if typed.is_empty() || labels.is_empty() {
        return None;
    }
    let mut letters = typed.chars();
    let first = letters.next()?;
    let repeated = letters.all(|c| c == first);
    let starts = |i: usize, with: &str| labels[i].to_lowercase().starts_with(with);
    let count = labels.len();
    // A new word starts at the one lit (it may still match); a repeated letter moves on from it.
    let start = from.map_or(0, |i| if repeated { i + 1 } else { i });
    let order = (0..count).map(|k| (start + k) % count);
    order
        .clone()
        .find(|&i| starts(i, &typed))
        .or_else(|| if repeated { order.clone().find(|&i| starts(i, &first.to_string())) } else { None })
}

thread_local! {
    static NEXT_ID: Cell<u32> = const { Cell::new(0) };
}

/// A new id for a list (its rows' ids start with it).
fn next_id() -> String {
    NEXT_ID.with(|n| {
        n.set(n.get() + 1);
        format!("menu-{}", n.get())
    })
}

/// How many headings a list shows.
fn headings<T>(choices: &[Choice<T>]) -> usize {
    choices.windows(2).filter(|w| w[1].group.is_some() && w[1].group != w[0].group).count()
        + usize::from(choices.first().is_some_and(|c| c.group.is_some()))
}

/// The window's size as a list is placed in it: its width without a scroll bar, and its height.
fn window_size() -> (f64, f64) {
    let window = web_sys::window();
    let width = window
        .as_ref()
        .and_then(|w| w.document())
        .and_then(|d| d.document_element())
        .map_or(0.0, |e| f64::from(e.client_width()));
    let height = window.as_ref().and_then(|w| w.inner_height().ok()).and_then(|v| v.as_f64()).unwrap_or(0.0);
    (width, height)
}

fn element(node: NodeRef) -> Option<web_sys::HtmlElement> {
    node.try_get().and_then(|n| n.dyn_into::<web_sys::HtmlElement>().ok())
}

/// Brings a list's row (its id) into view, scrolling the list as little as it can.
fn bring_into_view(row: &str) {
    let found = web_sys::window().and_then(|w| w.document()).and_then(|d| d.get_element_by_id(row));
    if let Some(row) = found {
        let options = web_sys::ScrollIntoViewOptions::new();
        options.set_block(web_sys::ScrollLogicalPosition::Nearest);
        row.scroll_into_view_with_scroll_into_view_options(&options);
    }
}

/// The window changing size moves what a list opened from: `close` is called rather than let it float apart.
fn close_on_resize(close: impl Fn() + 'static) {
    let on_resize = wasm_bindgen::closure::Closure::<dyn FnMut()>::new(close);
    if let Some(window) = web_sys::window() {
        let _ = window.add_event_listener_with_callback("resize", on_resize.as_ref().unchecked_ref());
        on_cleanup(move || {
            let _ = window.remove_event_listener_with_callback("resize", on_resize.as_ref().unchecked_ref());
        });
    }
}

/// What a list's rows are: choices of a value (a check mark beside the one chosen, `menu`), or actions, each with its
/// icon (`anchored`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Choices,
    Actions,
}

/// A list's state: whether it shows, the row lit, where it goes, and the letters typed in it.
#[derive(Clone, Copy)]
struct Open {
    state: Signal<State>,
    active: Signal<Option<usize>>,
    place: Signal<String>,
    up: Signal<bool>,
    typed: Signal<(String, f64)>,
    list: NodeRef,
}

impl Open {
    fn new() -> Self {
        Self {
            state: create_signal(State::Closed),
            active: create_signal(None),
            place: create_signal(String::new()),
            up: create_signal(false),
            typed: create_signal((String::new(), 0.0)),
            list: create_node_ref(),
        }
    }

    /// Shows the list from the box of what opens it, with `lit` lit.
    fn show(self, from: &web_sys::Element, rows: usize, headings: usize, lit: Option<usize>) {
        let rect = from.get_bounding_client_rect();
        let (style, upward) = placement((rect.left(), rect.top(), rect.right(), rect.bottom()), window_size(), rows, headings);
        self.place.set(style);
        self.up.set(upward);
        self.active.set(lit.filter(|i| *i < rows).or(if rows > 0 { Some(0) } else { None }));
        self.typed.set((String::new(), 0.0));
        self.state.set(State::Open);
    }

    /// Starts closing the list: `refocus` (giving the keyboard back to what opened it, if asked) at once, `gone` once
    /// its motion ended.
    fn close(self, refocus: impl FnOnce(), gone: impl FnOnce() + 'static) {
        if self.state.get_untracked() != State::Open {
            return;
        }
        self.state.set(State::Closing);
        refocus();
        let state = self.state;
        gloo_timers::callback::Timeout::new(CLOSING_MS, move || {
            if state.is_alive() && state.get_untracked() == State::Closing {
                gone();
            }
        })
        .forget();
    }
}

/// The list itself, while it shows: its rows and what catches a click outside it, put at the end of the page over
/// everything (no pane's edge or blur clips or holds it), and taking the keyboard once there. `choose` picks a row;
/// `close` closes the list, giving the keyboard back to what opened it if asked.
#[allow(clippy::too_many_arguments)]
fn floating<T: Clone + 'static>(
    id: String,
    kind: Kind,
    name: &'static str,
    choices: Rc<Vec<Choice<T>>>,
    selected: ReadSignal<Option<usize>>,
    open: Open,
    choose: impl Fn(usize) + Clone + 'static,
    close: impl Fn(bool) + Clone + 'static,
) -> View {
    let rows = choices.len();
    let option_id = {
        let id = id.clone();
        move |i: usize| format!("{id}-{i}")
    };
    let light = {
        let option_id = option_id.clone();
        move |i: usize| {
            open.active.set(Some(i));
            bring_into_view(&option_id(i));
        }
    };
    let on_key = {
        let (choices, choose, close) = (Rc::clone(&choices), choose.clone(), close.clone());
        move |e: web_sys::KeyboardEvent| {
            let key = e.key();
            let last = rows.saturating_sub(1);
            let now = open.active.get_untracked();
            let handled = match key.as_str() {
                "ArrowDown" => {
                    light(now.map_or(0, |i| (i + 1).min(last)));
                    true
                }
                "ArrowUp" => {
                    light(now.map_or(last, |i| i.saturating_sub(1)));
                    true
                }
                "Home" | "PageUp" => {
                    light(0);
                    true
                }
                "End" | "PageDown" => {
                    light(last);
                    true
                }
                // (A space in the middle of letters typed belongs to them.)
                "Enter" | " "
                    if now.is_some()
                        && (key == "Enter"
                            || open.typed.with_untracked(|(_, when)| js_sys::Date::now() - when >= TYPING_MS)) =>
                {
                    if let Some(i) = now {
                        choose(i);
                    }
                    true
                }
                "Escape" | "Tab" => {
                    close(true);
                    true
                }
                _ if key.chars().count() == 1 && !e.ctrl_key() && !e.meta_key() && !e.alt_key() => {
                    let at = js_sys::Date::now();
                    let (before, when) = open.typed.get_clone_untracked();
                    let word = if at - when < TYPING_MS { format!("{before}{key}") } else { key.clone() };
                    let labels: Vec<&str> = choices.iter().map(|c| c.label.as_str()).collect();
                    let found = typed_to(&labels, &word, now);
                    open.typed.set((word, at));
                    if let Some(i) = found {
                        light(i);
                    }
                    true
                }
                _ => false,
            };
            if handled {
                // (Escape here closes the menu alone, not the dialog it may be in.)
                e.prevent_default();
                e.stop_propagation();
            }
        }
    };

    let mut previous_group = None;
    let mut items = Vec::with_capacity(rows + 2);
    for (i, choice) in choices.iter().enumerate() {
        if choice.group.is_some() && choice.group != previous_group {
            let heading = choice.group.unwrap_or_default();
            // (A group with no words is set apart by a line alone.)
            if heading.trim().is_empty() {
                items.push(view! { div(class="menu-rule", role="separator") });
            } else {
                items.push(view! { div(class="menu-heading", role="presentation") { (heading) } });
            }
        }
        previous_group = choice.group;
        let label = choice.label.clone();
        let row_id = option_id(i);
        let choose = choose.clone();
        let class = move || if open.active.get() == Some(i) { "menu-option active" } else { "menu-option" };
        let point = move |_| {
            if open.active.get_untracked() != Some(i) {
                open.active.set(Some(i));
            }
        };
        // (In a list of choices, a detail is a tag after the words: "Not available yet".)
        let detail_tag =
            choice.detail.clone().map_or_else(|| view! {}, |detail| view! { span(class="role-tag cap-tag") { (detail) } });
        items.push(match kind {
            Kind::Choices => view! {
                div(
                    id=row_id,
                    class=class,
                    role="option",
                    aria-selected=move || (selected.get() == Some(i)).to_string(),
                    on:pointermove=point,
                    on:click=move |_| choose(i),
                ) {
                    span(class=move || if selected.get() == Some(i) { "menu-check" } else { "menu-check invisible" }) {
                        (icon("check", "h-4 w-4"))
                    }
                    span(class="min-w-0 flex-1 truncate") { (label) }
                    (detail_tag)
                }
            },
            Kind::Actions => {
                let glyph = match (choice.swatch, choice.icon) {
                    (Some(rgb), _) => {
                        let style = format!("--swatch: {rgb}");
                        view! { span(class="menu-swatch", style=style, aria-hidden="true") }
                    }
                    (None, Some(name)) => view! { span(class="menu-icon") { (icon(name, "h-4 w-4")) } },
                    (None, None) => view! {},
                };
                // (With a swatch, its icon, a check say, ends the line.)
                let after = match (choice.swatch, choice.icon) {
                    (Some(_), Some(name)) => view! { span(class="menu-icon") { (icon(name, "h-4 w-4")) } },
                    _ => view! {},
                };
                let detail =
                    choice.detail.clone().map_or_else(|| view! {}, |detail| view! { span(class="menu-detail") { (detail) } });
                let dot = if choice.dot {
                    view! { span(class="dot menu-dot", aria-hidden="true") }
                } else {
                    view! {}
                };
                view! {
                    div(id=row_id, class=class, role="menuitem", on:pointermove=point, on:click=move |_| choose(i)) {
                        (glyph)
                        span(class="min-w-0 flex-1 truncate") { (label) }
                        (dot)
                        (detail)
                        (after)
                    }
                }
            }
        });
    }
    let described = {
        let option_id = option_id.clone();
        move || open.active.get().map(&option_id).unwrap_or_default()
    };
    let close_outside = close.clone();
    let floating = view! {
        div(
            class=move || if open.state.get() == State::Closing { "menu-veil closing" } else { "menu-veil" },
            aria-hidden="true",
            on:click=move |_| close_outside(true),
        )
        div(
            r#ref=open.list,
            id=id,
            class=move || {
                let actions = if kind == Kind::Actions { " actions" } else { "" };
                let side = if open.up.get() { " up" } else { "" };
                let going = if open.state.get() == State::Closing { " closing" } else { "" };
                format!("menu-list glass{actions}{side}{going}")
            },
            style=move || open.place.get_clone(),
            role=if kind == Kind::Actions { "menu" } else { "listbox" },
            aria-label=name,
            aria-activedescendant=described,
            tabindex="-1",
            on:keydown=on_key,
        ) { (items) }
    };
    if let Some(body) = web_sys::window().and_then(|w| w.document()).and_then(|d| d.body()) {
        let nodes = floating.as_web_sys();
        for node in &nodes {
            let _ = body.append_child(node);
        }
        on_cleanup(move || {
            for node in &nodes {
                if let Some(parent) = node.parent_node() {
                    let _ = parent.remove_child(node);
                }
            }
        });
    }
    // Once in the page: the list takes the keyboard, its lit row in view.
    on_mount(move || {
        if let Some(list) = element(open.list) {
            let _ = list.focus();
        }
        if let Some(i) = open.active.get_untracked() {
            bring_into_view(&option_id(i));
        }
    });
    view! {}
}

/// The menu: `choices` to pick from, `chosen` the value picked now (read reactively), and `pick`, called with a new
/// value when one is picked (not when the same one is picked again).
pub fn menu<T: Clone + PartialEq + 'static>(
    choices: Vec<Choice<T>>,
    chosen: impl Fn() -> Option<T> + 'static,
    pick: impl Fn(T) + 'static,
    look: Look,
) -> View {
    let id = next_id();
    let headings = headings(&choices);
    let rows = choices.len();
    let choices = create_signal(Rc::new(choices));
    let chosen = create_signal(Rc::new(chosen) as Rc<dyn Fn() -> Option<T>>);
    let pick = create_signal(Rc::new(pick) as Rc<dyn Fn(T)>);
    let selected = create_memo(move || {
        let now = chosen.get_clone()();
        choices.with(|all| all.iter().position(|c| Some(&c.value) == now.as_ref()))
    });
    let open = Open::new();
    let pill = create_node_ref();
    let shown = create_selector(move || open.state.get() != State::Closed);

    let show = move || {
        if let Some(button) = element(pill) {
            open.show(&button, rows, headings, selected.get_untracked());
        }
    };
    let close = move |refocus: bool| {
        let back = move || {
            if refocus && let Some(button) = element(pill) {
                let _ = button.focus();
            }
        };
        open.close(back, move || open.state.set(State::Closed));
    };
    let choose = move |i: usize| {
        let Some(value) = choices.with_untracked(|all| all.get(i).map(|c| c.value.clone())) else { return };
        close(true);
        if selected.get_untracked() != Some(i) {
            let pick = pick.get_clone_untracked();
            pick(value);
        }
    };
    let on_pill_key = move |e: web_sys::KeyboardEvent| {
        if matches!(e.key().as_str(), "ArrowDown" | "ArrowUp") && open.state.get_untracked() != State::Open {
            e.prevent_default();
            show();
        }
    };

    let current = move || {
        let index = selected.get();
        choices.with(|all| index.and_then(|i| all.get(i)).map(|c| c.label.clone()))
    };
    let words: Vec<String> = choices.with_untracked(|all| all.iter().map(|c| c.label.clone()).collect());
    let pill_label = move || match current() {
        Some(label) => trf("{name}: {choice}", &[("name", &look.name), ("choice", &label)]),
        None => look.name.to_owned(),
    };
    let lead_icon = create_selector(move || {
        let index = selected.get();
        choices.with(|all| index.and_then(|i| all.get(i)).and_then(|c| c.icon)).or(look.icon)
    });
    let lead = move || lead_icon.get().map_or_else(|| view! {}, |name| icon(name, "h-4 w-4 shrink-0"));
    let list_view = {
        let id = id.clone();
        move || {
            if !shown.get() {
                return view! {};
            }
            floating(id.clone(), Kind::Choices, look.name, choices.get_clone_untracked(), selected, open, choose, close)
        }
    };
    close_on_resize(move || {
        if open.state.is_alive() {
            close(false);
        }
    });

    view! {
        button(
            r#ref=pill,
            r#type="button",
            class=format!("menu-pill glass-chip {}", look.class),
            aria-haspopup="listbox",
            aria-expanded=move || (open.state.get() == State::Open).to_string(),
            aria-controls=id.clone(),
            aria-label=pill_label,
            on:click=move |_| if open.state.get_untracked() == State::Open { close(true) } else { show() },
            on:keydown=on_pill_key,
        ) {
            (lead())
            // Every choice's words lie in one place, only the chosen one seen: the pill is as wide as its longest
            // choice, and never changes size as the choice does (styles.css, `.menu-pill-words`).
            span(class="menu-pill-words min-w-0 flex-1 text-left") {
                (words.iter().enumerate().map(|(i, label)| {
                    let label = label.clone();
                    view! {
                        span(
                            class=move || if selected.get() == Some(i) { "truncate" } else { "truncate invisible" },
                            aria-hidden=move || (selected.get() != Some(i)).to_string(),
                        ) { (label) }
                    }
                }).collect::<Vec<_>>())
                span(
                    class=move || if selected.get().is_none() { "truncate text-faint" } else { "truncate invisible" },
                    aria-hidden=move || selected.get().is_some().to_string(),
                ) { (look.placeholder) }
            }
            span(class=move || if open.state.get() == State::Open { "menu-chevron open" } else { "menu-chevron" }) {
                (icon("alt-arrow-down", "h-3.5 w-3.5"))
            }
        }
        (list_view())
    }
}

/// A menu of actions, open at once, from a button that is not its own (a code block's Run): the same list of glass,
/// placed from that button's box, with the same keyboard and motion; each row shows its icon and, if it has one, its
/// detail. `lit` is the row lit first. Picking one closes the list and calls `pick` with its value. Once the list has
/// gone (a row picked, Escape or Tab, a click outside, the window resized), the keyboard is back on the button and
/// `closed` is called, for the menu's owner to drop it.
pub fn anchored<T: Clone + 'static>(
    anchor: web_sys::Element,
    name: &'static str,
    choices: Vec<Choice<T>>,
    lit: usize,
    pick: impl Fn(T) + 'static,
    closed: impl Fn() + 'static,
) -> View {
    let id = next_id();
    let open = Open::new();
    open.show(&anchor, choices.len(), headings(&choices), Some(lit));
    let choices = Rc::new(choices);
    let pick: Rc<dyn Fn(T)> = Rc::new(pick);
    let closed: Rc<dyn Fn()> = Rc::new(closed);
    let close = move |refocus: bool| {
        let (anchor, closed) = (anchor.clone(), Rc::clone(&closed));
        let back = move || {
            if refocus && let Some(button) = anchor.dyn_ref::<web_sys::HtmlElement>() {
                let _ = button.focus();
            }
        };
        open.close(back, move || closed());
    };
    let choose = {
        let (choices, close) = (Rc::clone(&choices), close.clone());
        move |i: usize| {
            let Some(value) = choices.get(i).map(|c| c.value.clone()) else { return };
            close(true);
            pick(value);
        }
    };
    let on_resize = close.clone();
    close_on_resize(move || {
        if open.state.is_alive() {
            on_resize(false);
        }
    });
    let selected = *create_signal(None);
    floating(id, Kind::Actions, name, choices, selected, open, choose, close)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_opens_where_there_is_room() {
        // A pill near the top-left of a large window: below it, from its left edge.
        let (style, up) = placement((100.0, 100.0, 260.0, 136.0), (1200.0, 800.0), 4, 0);
        assert!(!up);
        assert!(style.starts_with("left:100px;"), "{style}");
        assert!(style.contains("top:142px"), "{style}");
        assert!(style.contains("min-width:160px"), "{style}");
        // Near the bottom: above it, hanging from its top.
        let (style, up) = placement((100.0, 700.0, 260.0, 736.0), (1200.0, 800.0), 6, 0);
        assert!(up);
        assert!(style.contains("bottom:106px"), "{style}");
        // In the window's right half: from its right edge, never past the window's.
        let (style, _) = placement((1000.0, 100.0, 1190.0, 136.0), (1200.0, 800.0), 2, 0);
        assert!(style.starts_with("right:10px;"), "{style}");
        let (style, _) = placement((1000.0, 100.0, 1199.0, 136.0), (1200.0, 800.0), 2, 0);
        assert!(style.starts_with("right:8px;"), "{style}");
    }

    #[test]
    fn a_long_list_scrolls_within_the_room() {
        let (style, up) = placement((100.0, 100.0, 260.0, 136.0), (1200.0, 800.0), 40, 2);
        assert!(!up);
        assert!(style.ends_with("max-height:320px"), "{style}");
        let (style, _) = placement((100.0, 300.0, 260.0, 336.0), (1200.0, 460.0), 40, 0);
        assert!(style.ends_with("max-height:286px"), "{style}");
    }

    #[test]
    fn letters_typed_jump_to_a_choice() {
        let labels = ["dev", "docs", "main", "v1", "v2"];
        assert_eq!(typed_to(&labels, "m", None), Some(2));
        assert_eq!(typed_to(&labels, "do", Some(0)), Some(1));
        assert_eq!(typed_to(&labels, "D", None), Some(0));
        // The same letter again moves on, and comes round.
        assert_eq!(typed_to(&labels, "v", Some(3)), Some(4));
        assert_eq!(typed_to(&labels, "vv", Some(4)), Some(3));
        assert_eq!(typed_to(&labels, "x", Some(1)), None);
        assert_eq!(typed_to(&[], "a", None), None);
    }
}
