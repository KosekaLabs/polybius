//! Polybius's menu, in place of the browser's `<select>` (whose list opens in the system's own look): a pill showing
//! the choice and a chevron, which opens a list of glass under it (above it when there is no room below), inside the
//! window. The current choice has a check mark, the one under the pointer or the keyboard is lit, and a long list
//! scrolls. The keyboard does everything: the arrows, Home and End move, the first letters of a choice jump to it,
//! Enter or Space picks, Escape or Tab closes; a click outside closes it too. It opens and closes with a short motion.

use std::{cell::Cell, rc::Rc};

use sycamore::prelude::*;
use wasm_bindgen::JsCast;

use crate::ui::icon;

/// One choice: its value, its words, the heading it comes under (shown above the first choice of its group), and the
/// icon the pill shows while it is the one chosen (else the menu's own).
#[derive(Clone)]
pub struct Choice<T> {
    pub value: T,
    pub label: String,
    pub group: Option<&'static str>,
    pub icon: Option<&'static str>,
}

impl<T> Choice<T> {
    pub fn new(value: T, label: impl Into<String>) -> Self {
        Self { value, label: label.into(), group: None, icon: None }
    }

    /// The same choice, under a heading.
    pub fn under(mut self, group: &'static str) -> Self {
        self.group = Some(group);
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

/// The menu: `choices` to pick from, `chosen` the value picked now (read reactively), and `pick`, called with a new
/// value when one is picked (not when the same one is picked again).
pub fn menu<T: Clone + PartialEq + 'static>(
    choices: Vec<Choice<T>>,
    chosen: impl Fn() -> Option<T> + 'static,
    pick: impl Fn(T) + 'static,
    look: Look,
) -> View {
    let id = NEXT_ID.with(|n| {
        n.set(n.get() + 1);
        format!("menu-{}", n.get())
    });
    let headings = choices.windows(2).filter(|w| w[1].group.is_some() && w[1].group != w[0].group).count()
        + usize::from(choices.first().is_some_and(|c| c.group.is_some()));
    let rows = choices.len();
    let choices = create_signal(Rc::new(choices));
    let chosen = create_signal(Rc::new(chosen) as Rc<dyn Fn() -> Option<T>>);
    let pick = create_signal(Rc::new(pick) as Rc<dyn Fn(T)>);
    let selected = create_memo(move || {
        let now = chosen.get_clone()();
        choices.with(|all| all.iter().position(|c| Some(&c.value) == now.as_ref()))
    });
    let state = create_signal(State::Closed);
    let active = create_signal(None::<usize>);
    let place = create_signal(String::new());
    let up = create_signal(false);
    let typed = create_signal((String::new(), 0.0_f64));
    let pill = create_node_ref();
    let list = create_node_ref();
    let shown = create_selector(move || state.get() != State::Closed);
    let option_id = {
        let id = id.clone();
        move |i: usize| format!("{id}-{i}")
    };

    let element = |node: NodeRef| node.try_get().and_then(|n| n.dyn_into::<web_sys::HtmlElement>().ok());
    let bring_into_view = {
        let option_id = option_id.clone();
        move |i: usize| {
            let found = web_sys::window().and_then(|w| w.document()).and_then(|d| d.get_element_by_id(&option_id(i)));
            if let Some(row) = found {
                let options = web_sys::ScrollIntoViewOptions::new();
                options.set_block(web_sys::ScrollLogicalPosition::Nearest);
                row.scroll_into_view_with_scroll_into_view_options(&options);
            }
        }
    };
    let open = move || {
        let Some(button) = element(pill) else { return };
        let rect = button.get_bounding_client_rect();
        let window = web_sys::window();
        let size = |v: Option<Result<wasm_bindgen::JsValue, wasm_bindgen::JsValue>>| {
            v.and_then(Result::ok).and_then(|v| v.as_f64()).unwrap_or(0.0)
        };
        let width = window
            .as_ref()
            .and_then(|w| w.document())
            .and_then(|d| d.document_element())
            .map_or(0.0, |e| f64::from(e.client_width()));
        let height = size(window.as_ref().map(web_sys::Window::inner_height));
        let (style, upward) =
            placement((rect.left(), rect.top(), rect.right(), rect.bottom()), (width, height), rows, headings);
        place.set(style);
        up.set(upward);
        active.set(selected.get_untracked().or(if rows > 0 { Some(0) } else { None }));
        typed.set((String::new(), 0.0));
        state.set(State::Open);
    };
    let close = move |refocus: bool| {
        if state.get_untracked() != State::Open {
            return;
        }
        state.set(State::Closing);
        if refocus && let Some(button) = element(pill) {
            let _ = button.focus();
        }
        gloo_timers::callback::Timeout::new(CLOSING_MS, move || {
            if state.is_alive() && state.get_untracked() == State::Closing {
                state.set(State::Closed);
            }
        })
        .forget();
    };
    let choose = move |i: usize| {
        let Some(value) = choices.with_untracked(|all| all.get(i).map(|c| c.value.clone())) else { return };
        close(true);
        if selected.get_untracked() != Some(i) {
            let pick = pick.get_clone_untracked();
            pick(value);
        }
    };
    let light = {
        let bring_into_view = bring_into_view.clone();
        move |i: usize| {
            active.set(Some(i));
            bring_into_view(i);
        }
    };

    let on_pill_key = move |e: web_sys::KeyboardEvent| {
        if matches!(e.key().as_str(), "ArrowDown" | "ArrowUp") && state.get_untracked() != State::Open {
            e.prevent_default();
            open();
        }
    };
    let on_list_key = {
        let light = light.clone();
        move |e: web_sys::KeyboardEvent| {
            let key = e.key();
            let last = rows.saturating_sub(1);
            let now = active.get_untracked();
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
                        && (key == "Enter" || typed.with_untracked(|(_, when)| js_sys::Date::now() - when >= TYPING_MS)) =>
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
                    let (before, when) = typed.get_clone_untracked();
                    let word = if at - when < TYPING_MS { format!("{before}{key}") } else { key.clone() };
                    let found = choices.with_untracked(|all| {
                        let labels: Vec<&str> = all.iter().map(|c| c.label.as_str()).collect();
                        typed_to(&labels, &word, now)
                    });
                    typed.set((word, at));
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

    let current = move || {
        let index = selected.get();
        choices.with(|all| index.and_then(|i| all.get(i)).map(|c| c.label.clone()))
    };
    let pill_label = move || match current() {
        Some(label) => format!("{}: {label}", look.name),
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
            let id = id.clone();
            let option_id = option_id.clone();
            let bring_into_view = bring_into_view.clone();
            let on_list_key = on_list_key.clone();
            let all = choices.get_clone_untracked();
            let mut previous_group = None;
            let mut items = Vec::with_capacity(all.len() + 2);
            for (i, choice) in all.iter().enumerate() {
                if choice.group.is_some() && choice.group != previous_group {
                    let heading = choice.group.unwrap_or_default();
                    items.push(view! { div(class="menu-heading", role="presentation") { (heading) } });
                }
                previous_group = choice.group;
                let label = choice.label.clone();
                let row_id = option_id(i);
                items.push(view! {
                    div(
                        id=row_id,
                        class=move || if active.get() == Some(i) { "menu-option active" } else { "menu-option" },
                        role="option",
                        aria-selected=move || (selected.get() == Some(i)).to_string(),
                        on:pointermove=move |_| if active.get_untracked() != Some(i) { active.set(Some(i)) },
                        on:click=move |_| choose(i),
                    ) {
                        span(class=move || if selected.get() == Some(i) { "menu-check" } else { "menu-check invisible" }) {
                            (icon("check", "h-4 w-4"))
                        }
                        span(class="min-w-0 flex-1 truncate") { (label) }
                    }
                });
            }
            let described = move || active.get().map(&option_id).unwrap_or_default();
            // The list lives at the end of the page, over everything: no pane's edge or blur clips or holds it.
            let floating = view! {
                div(
                    class=move || if state.get() == State::Closing { "menu-veil closing" } else { "menu-veil" },
                    aria-hidden="true",
                    on:click=move |_| close(true),
                )
                div(
                    r#ref=list,
                    id=id,
                    class=move || {
                        let side = if up.get() { " up" } else { "" };
                        let going = if state.get() == State::Closing { " closing" } else { "" };
                        format!("menu-list glass{side}{going}")
                    },
                    style=move || place.get_clone(),
                    role="listbox",
                    aria-label=look.name,
                    aria-activedescendant=described,
                    tabindex="-1",
                    on:keydown=on_list_key,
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
            // Once in the page: the list takes the keyboard, its lit choice in view.
            on_mount(move || {
                if let Some(list) = element(list) {
                    let _ = list.focus();
                }
                if let Some(i) = active.get_untracked() {
                    bring_into_view(i);
                }
            });
            view! {}
        }
    };
    // The window changing size moves the pill: the list closes rather than float apart from it.
    let on_resize = wasm_bindgen::closure::Closure::<dyn FnMut()>::new(move || {
        if state.is_alive() {
            close(false);
        }
    });
    if let Some(window) = web_sys::window() {
        let _ = window.add_event_listener_with_callback("resize", on_resize.as_ref().unchecked_ref());
        on_cleanup(move || {
            let _ = window.remove_event_listener_with_callback("resize", on_resize.as_ref().unchecked_ref());
        });
    }

    view! {
        button(
            r#ref=pill,
            r#type="button",
            class=format!("menu-pill glass-chip {}", look.class),
            aria-haspopup="listbox",
            aria-expanded=move || (state.get() == State::Open).to_string(),
            aria-controls=id.clone(),
            aria-label=pill_label,
            on:click=move |_| if state.get_untracked() == State::Open { close(true) } else { open() },
            on:keydown=on_pill_key,
        ) {
            (lead())
            span(class=move || if selected.get().is_some() { "min-w-0 flex-1 truncate text-left" } else { "min-w-0 flex-1 truncate text-left text-faint" }) {
                (current().unwrap_or_else(|| look.placeholder.to_owned()))
            }
            span(class=move || if state.get() == State::Open { "menu-chevron open" } else { "menu-chevron" }) {
                (icon("alt-arrow-down", "h-3.5 w-3.5"))
            }
        }
        (list_view())
    }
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
