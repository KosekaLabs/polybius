//! The quick search ("barre-icones" preview): a finger swiping up from the message box while it is empty (above its
//! send bar: from the bar and under it, a swipe up sends) brings a search field down in the conversation's header's
//! place (the header gives way while it is open), the keyboard up, and the channels and the parties under it, narrowed
//! as one types; a tap (or Enter, for the first) opens one. A tap beside them, a swipe down while the list is at its
//! top, or Escape, puts it away.

use std::{cell::RefCell, rc::Rc};

use polybius_protocol::Id;
use sycamore::prelude::*;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};

use crate::{
    i18n::tr,
    store::{Screen, Store},
};

/// How far up a finger goes from the message box before the search comes, in px, and how much more up than sideways.
const SWIPE_PX: f64 = 64.0;
const UPRIGHT: f64 = 1.4;
/// How far the list is scrolled down from its top before the keyboard goes away, in px.
const KEYBOARD_AWAY_PX: i32 = 8;

/// A result: a channel, or a party.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Found {
    Channel(Id),
    Party(Id),
}

/// Whether `name` answers `query` (lower case): it holds it.
fn answers(name: &str, query: &str) -> bool {
    name.to_lowercase().contains(query)
}

// (Read through the event's own fields: where its first finger is, and how many there are.)
fn field(of: &JsValue, name: &str) -> Option<JsValue> {
    js_sys::Reflect::get(of, &JsValue::from_str(name)).ok()
}

fn spot(e: &web_sys::TouchEvent) -> Option<(f64, f64)> {
    let first = field(e, "touches").and_then(|t| field(&t, "0")).filter(JsValue::is_object)?;
    Some((field(&first, "clientX")?.as_f64()?, field(&first, "clientY")?.as_f64()?))
}

fn fingers(e: &web_sys::TouchEvent) -> Option<f64> {
    field(e, "touches").and_then(|t| field(&t, "length")).and_then(|n| n.as_f64())
}

/// Whether a swipe from `from` to `to` (each x, y) goes down far enough, and more down than sideways, to put the
/// search away.
fn pulled_down(from: (f64, f64), to: (f64, f64)) -> bool {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    dy > SWIPE_PX && dy > UPRIGHT * dx.abs()
}

/// Whether a finger put down at height `y` on `el` starts a swipe that opens the search: in the message box's zone
/// while the box is empty and no keyboard is up, above its send bar (or above the box's bottom while the bar is away),
/// never on the bar, under it (where a swipe up sends, prompt.css) nor on the keyboard. (A box with words in it is
/// being written in: a finger drawn up there moves through them, and never takes them away behind the search.)
fn opens_search(el: &web_sys::Element, y: f64) -> bool {
    let within = |selector: &str| el.closest(selector).ok().flatten();
    let Some(zone) = within(".composer-zone") else { return false };
    if within(".pkb").is_some() || within(".pbx-sendbar").is_some() {
        return false;
    }
    let written = zone
        .query_selector(".pbx-editor")
        .ok()
        .flatten()
        .and_then(|editor| editor.text_content())
        .is_some_and(|text| !text.trim().is_empty());
    // (Nor while a keyboard is up: the phone's, as the box has the focus, or Polybius's own.)
    let typing = zone.query_selector(".pbx[data-focus]").ok().flatten().is_some()
        || el.owner_document().and_then(|d| d.document_element()).is_some_and(|r| r.class_list().contains("own-keyboard-up"));
    if written || typing {
        return false;
    }
    let edge_of = |selector: &str, edge: fn(&web_sys::DomRect) -> f64| {
        zone.query_selector(selector)
            .ok()
            .flatten()
            .map(|e| e.get_bounding_client_rect())
            .filter(|r| r.height() > 0.0)
            .map(|r| edge(&r))
    };
    let limit = edge_of(".pbx-sendbar", |r| r.top()).or_else(|| edge_of(".pbx", |r| r.bottom()));
    limit.is_none_or(|limit| y < limit)
}

/// Swipes up from the message box open the search.
fn watch_swipes(open: Signal<bool>) {
    let Some(document) = web_sys::window().and_then(|w| w.document()) else { return };
    let from: Rc<RefCell<Option<(f64, f64)>>> = Rc::default();
    let on_start = {
        let from = from.clone();
        Closure::<dyn FnMut(web_sys::TouchEvent)>::new(move |e: web_sys::TouchEvent| {
            let at = if fingers(&e) == Some(1.0) { spot(&e) } else { None };
            let target = e.target().and_then(|t| t.dyn_into::<web_sys::Element>().ok());
            *from.borrow_mut() = at.filter(|&(_, y)| target.is_some_and(|el| opens_search(&el, y)));
        })
    };
    let on_move = {
        let from = from.clone();
        Closure::<dyn FnMut(web_sys::TouchEvent)>::new(move |e: web_sys::TouchEvent| {
            let Some((x0, y0)) = *from.borrow() else { return };
            let Some((x, y)) = spot(&e) else { return };
            let (dx, dy) = (x - x0, y0 - y);
            if dy > SWIPE_PX && dy > UPRIGHT * dx.abs() {
                *from.borrow_mut() = None;
                open.set(true);
            }
        })
    };
    let on_end = Closure::<dyn FnMut(web_sys::TouchEvent)>::new(move |_: web_sys::TouchEvent| {
        *from.borrow_mut() = None;
    });
    let passive = web_sys::AddEventListenerOptions::new();
    passive.set_passive(true);
    for (name, listener) in
        [("touchstart", &on_start), ("touchmove", &on_move), ("touchend", &on_end), ("touchcancel", &on_end)]
    {
        let _ = document.add_event_listener_with_callback_and_add_event_listener_options(
            name,
            listener.as_ref().unchecked_ref(),
            &passive,
        );
    }
    on_start.forget();
    on_move.forget();
    on_end.forget();
}

/// The quick search, while it is open.
#[component]
pub fn QuickSearch() -> View {
    let store = use_context::<Store>();
    let open = create_signal(false);
    watch_swipes(open);
    // While it is open, the conversation's header gives its place to the search field.
    create_effect(move || {
        let on = open.get();
        if let Some(root) = web_sys::window().and_then(|w| w.document()).and_then(|d| d.document_element()) {
            let _ = root.class_list().toggle_with_force("quick-searching", on);
        }
    });
    view! {
        (if open.get() { untrack(|| search(store, open)) } else { view! {} })
    }
}

fn search(store: Store, open: Signal<bool>) -> View {
    let query = create_signal(String::new());
    let field = create_node_ref();
    let found = create_selector(move || {
        let me = store.me_id();
        let q = query.with(|q| q.trim().to_lowercase());
        let mut list: Vec<Found> = store
            .channels
            .with(|cs| crate::chat::listed_channels(cs))
            .into_iter()
            .filter(|id| q.is_empty() || store.channel(*id).is_some_and(|c| answers(&store.title(&c), &q)))
            .map(Found::Channel)
            .collect();
        list.extend(
            store
                .users
                .with(|us| crate::parties::listed_parties(us, me))
                .into_iter()
                .filter(|id| {
                    q.is_empty() || store.user(*id).is_some_and(|u| answers(&u.display_name, &q) || u.username.starts_with(&q))
                })
                .map(Found::Party),
        );
        list
    });
    let go = move |found: Found| {
        open.set(false);
        store.screen.set(Screen::Chat);
        store.sidebar_open.set(false);
        match found {
            Found::Channel(id) => store.open(id),
            Found::Party(user) => crate::parties::open_direct(store, user),
        }
    };
    // A swipe down begun while the list is at its top (nothing more above its first row), on the list or the field (never
    // on the keyboard), puts the search away; one that scrolls the list back up to its top only scrolls it.
    let list = create_node_ref();
    let pull: Rc<RefCell<Option<(f64, f64)>>> = Rc::default();
    let at_top = move || {
        list.try_get().and_then(|n| n.dyn_into::<web_sys::Element>().ok()).is_none_or(|l| l.scroll_top() <= 0)
    };
    let on_touchstart = {
        let pull = pull.clone();
        move |e: web_sys::TouchEvent| {
            let on_keyboard = e
                .target()
                .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
                .is_some_and(|el| el.closest(".pkb").ok().flatten().is_some());
            *pull.borrow_mut() = if !on_keyboard && fingers(&e) == Some(1.0) && at_top() { spot(&e) } else { None };
        }
    };
    let on_touchmove = {
        let pull = pull.clone();
        move |e: web_sys::TouchEvent| {
            let Some(now) = spot(&e) else { return };
            if !at_top() {
                *pull.borrow_mut() = None;
                return;
            }
            let from = *pull.borrow();
            if from.is_some_and(|from| pulled_down(from, now)) {
                *pull.borrow_mut() = None;
                open.set(false);
            }
        }
    };
    let on_touchend = {
        let pull = pull.clone();
        move |_: web_sys::TouchEvent| *pull.borrow_mut() = None
    };
    // The keyboard follows the list: scrolled down from its top, the field lets go of the focus and the keyboard goes
    // away, leaving the list the whole height; back at its top (its first row in view), the field takes it again and the
    // keyboard comes back. (Only while the list still has more than it shows: a list the keyboard's going lets show whole
    // falls back to its top by itself, and would call the keyboard back at once.)
    let last_top = Rc::new(std::cell::Cell::new(0));
    let on_scroll = move |_: web_sys::Event| {
        let Some(scroller) = list.try_get().and_then(|n| n.dyn_into::<web_sys::Element>().ok()) else { return };
        let Some(input) = field.try_get().and_then(|n| n.dyn_into::<web_sys::HtmlElement>().ok()) else { return };
        let top = scroller.scroll_top();
        let before = last_top.replace(top);
        let focused =
            web_sys::window().and_then(|w| w.document()).and_then(|d| d.active_element()).is_some_and(|a| a == *input.as_ref());
        if top > before && top > KEYBOARD_AWAY_PX && focused {
            let _ = input.blur();
        } else if top <= 0 && before > 0 && !focused && scroller.scroll_height() > scroller.client_height() {
            let _ = input.focus();
        }
    };
    // The field takes the focus once it is in the page (and the keyboard comes with it).
    on_mount(move || {
        gloo_timers::callback::Timeout::new(20, move || {
            if let Some(input) = field.try_get().and_then(|n| n.dyn_into::<web_sys::HtmlElement>().ok()) {
                let _ = input.focus();
            }
        })
        .forget();
    });
    view! {
        div(
            class="quick-search",
            role="dialog",
            aria-label=tr("Search channels and people"),
            on:touchstart=on_touchstart,
            on:touchmove=on_touchmove,
            on:touchend=on_touchend.clone(),
            on:touchcancel=on_touchend,
        ) {
            div(class="backdrop quick-search-veil", on:click=move |_| open.set(false))
            // (The list reaches the window's top and bottom, so its rows pass under the field's blur and the one over the
            // keyboard; a tap on it beside its rows puts the search away, as on the veil.)
            div(
                r#ref=list,
                class="quick-search-results",
                role="list",
                on:scroll=on_scroll,
                on:click=move |e: web_sys::MouseEvent| {
                    if e.target() == e.current_target() {
                        open.set(false);
                    }
                },
            ) {
                Keyed(
                    list=found,
                    view=move |item| {
                        let (face, name) = match item {
                            Found::Channel(id) => {
                                let shown = store.channel(id);
                                let face = match shown.as_ref() {
                                    Some(c) => crate::ui::channel_face(id, c.picture, c.icon.clone(), "h-9 w-9", "h-[18px] w-[18px]"),
                                    None => view! {},
                                };
                                (face, shown.map(|c| store.title(&c)).unwrap_or_default())
                            }
                            Found::Party(user) => (
                                crate::parties::face(store, user, "h-9 w-9 text-xs"),
                                store.user(user).map(|u| u.display_name).unwrap_or_default(),
                            ),
                        };
                        view! {
                            button(r#type="button", class="row-pill side-row quick-search-row", role="listitem", on:click=move |_| go(item)) {
                                (face)
                                span(class="min-w-0 flex-1 truncate") { (name) }
                            }
                        }
                    },
                    key=|item| *item,
                )
                (if found.with(Vec::is_empty) {
                    view! { p(class="px-1 py-1 text-sm text-faint") { (tr("Nothing by that name.")) } }
                } else {
                    view! {}
                })
            }
            // The blurs the rows pass under, as a conversation's pass under its header and its message box: at the top,
            // under the field, and over the keyboard, reaching down behind it.
            div(class="quick-search-blur upper", data-blur="to top", aria-hidden="true")
            div(class="quick-search-blur lower", data-blur="to bottom", aria-hidden="true")
            // The field, drawn as the message box is: its words straight on the blur, no pill around them.
            label(class="quick-search-field") {
                (crate::ui::icon("magnifier", "h-5 w-5 flex-none text-muted"))
                input(
                    r#ref=field,
                    class="quick-search-input",
                    r#type="search",
                    enterkeyhint="go",
                    autocomplete="off",
                    placeholder=tr("Search channels and people…"),
                    on:input=move |e: web_sys::Event| {
                        let value = e.target().and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok()).map(|i| i.value()).unwrap_or_default();
                        query.set(value);
                    },
                    on:keydown=move |e: web_sys::KeyboardEvent| match e.key().as_str() {
                        "Escape" => open.set(false),
                        "Enter" => {
                            if let Some(first) = found.with(|f| f.first().copied()) {
                                go(first);
                            }
                        }
                        _ => {}
                    },
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_swipe_down_puts_the_search_away() {
        assert!(pulled_down((100.0, 200.0), (110.0, 290.0)));
        // Too short, sideways, or up: not.
        assert!(!pulled_down((100.0, 200.0), (100.0, 240.0)));
        assert!(!pulled_down((100.0, 200.0), (200.0, 270.0)));
        assert!(!pulled_down((100.0, 200.0), (100.0, 100.0)));
    }

    #[test]
    fn a_name_answers_what_it_holds() {
        assert!(answers("Koseka Brand", "bra"));
        assert!(answers("Koseka Brand", "kos"));
        assert!(answers("Ada Lovelace", "love"));
        assert!(!answers("Ada Lovelace", "bo"));
    }
}
