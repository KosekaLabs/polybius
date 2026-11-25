//! The rail ("barre-icones" preview): every channel and every party, small, in a column at the conversation's right
//! edge, as an alphabet runs down a phone's list of apps. A finger (or the mouse) laid on it and drawn up or down sweeps
//! through them: a wave goes through the column, the pictures near the finger growing and leaving the edge, the nearest
//! the largest, its name beside it; and the conversation follows, the one picked opening as the finger reaches it. The
//! sweep starts from the conversation open, wherever the finger lands on the rail. The sidebar keeps the rest (the
//! workspace, one's notes to self, oneself and the settings).
//!
//! A ⋮ above the column opens what an admin will do with it: make a channel, or move, rename and delete them. For now
//! these only show, to see how they would look: nothing in them acts.
//!
//! A party's picture says, quietly, what goes on in one's direct conversation with them: small dots in an arc at its
//! left, one, two or three for as many messages new from them (three: three or more), or the three blinking while they
//! write to one (their draft, a file or a voice message under way, or an agent working on its answer).
//!
//! The wave is laid out here, on each move, straight on the pictures' styles (no signal changes while the finger
//! moves): each picture is moved away from the focus as a lens would (the column stretches around the focus), out from
//! the edge and grown by how near it is (a cosine bell, wide of `REACH`).

use std::{cell::RefCell, collections::HashMap, f64::consts::PI, rc::Rc};

use gloo_timers::callback::Timeout;
use polybius_protocol::{Id, Message};
use sycamore::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;

use crate::{
    i18n::tr,
    menu::Choice,
    store::{Dialog, Screen, Store},
    ui::icon,
};

/// How far around the focus the wave reaches, in rows.
const REACH_ROWS: f64 = 5.0;
/// How far the picture at the focus leaves the edge, in px.
const OUT_PX: f64 = 62.0;
/// How much the column stretches around the focus (its rows there that much taller, the nearest the most).
const STRETCH: f64 = 1.1;
/// A picture's size at rest, as a share of its size at the focus (40px).
const REST: f64 = 0.4;
/// How long a picture rests under the finger before its conversation opens, in ms (a sweep through opens none).
const SETTLE_MS: u32 = 90;

/// How many dots say what is new from a party, at most (the last: that many or more).
const MOST_DOTS: u8 = 3;

/// One entry of the rail.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Entry {
    Channel(Id),
    Party(Id),
}

/// Where an entry leads: the channel, or one's direct conversation with the party (none yet: made once let go there).
fn target(store: Store, entry: Entry) -> Option<Id> {
    match entry {
        Entry::Channel(id) => Some(id),
        Entry::Party(user) => crate::parties::direct_with(store, user),
    }
}

/// The wave's shape at a distance from the focus (in px): 1 at the focus, 0 from `reach` on.
fn bell(distance: f64, reach: f64) -> f64 {
    let a = distance.abs();
    if a >= reach {
        return 0.0;
    }
    let c = (PI * a / (2.0 * reach)).cos();
    c * c
}

/// How far a picture at a distance from the focus is moved along the column: the bell's integral, so the column
/// stretches smoothly around the focus and the pictures past the wave are all moved by the same.
fn stretched(distance: f64, reach: f64) -> f64 {
    let m = distance.abs().min(reach);
    let moved = m / 2.0 + reach / (2.0 * PI) * (PI * m / reach).sin();
    STRETCH * moved * distance.signum()
}

/// A sweep under way.
struct Sweep {
    /// The pictures, in the column's order, with their entries.
    items: Vec<(web_sys::HtmlElement, Entry)>,
    /// The height of a row, in px.
    pitch: f64,
    /// Where the finger went down (client y) and where the focus was then (in the column, from its top).
    from_y: f64,
    from_focus: f64,
    /// The entry under the focus.
    picked: Option<usize>,
    /// The pending opening of the entry picked.
    settle: Option<Timeout>,
    pointer: i32,
}

/// How many of a conversation's latest messages (outside threads) are new to the person `me`, at most `MOST_DOTS`:
/// those past what they read there (`read`) that are not their own doing.
fn new_count(messages: &[Message], me: Id, read: impl Fn(Id) -> bool) -> u8 {
    let new = messages.iter().filter(|m| !m.is_own(me) && !read(m.id)).count();
    new.min(usize::from(MOST_DOTS)) as u8
}

/// What a party's dots say: nothing, as many messages new from them (1 to `MOST_DOTS`), or that they write to one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dots {
    None,
    New(u8),
    Writing,
}

impl Dots {
    fn class(self) -> String {
        match self {
            Dots::None => "rail-dots".into(),
            Dots::New(n) => format!("rail-dots n{n}"),
            Dots::Writing => "rail-dots writing".into(),
        }
    }
}

fn style(element: &web_sys::HtmlElement, name: &str, value: &str) {
    let _ = element.style().set_property(name, value);
}

/// The rail, at the conversation's right edge.
#[component]
pub fn Rail() -> View {
    let store = use_context::<Store>();
    let entries = create_selector(move || {
        let me = store.me_id();
        let mut list: Vec<Entry> =
            store.channels.with(|cs| crate::chat::listed_channels(cs)).into_iter().map(Entry::Channel).collect();
        list.extend(store.users.with(|us| crate::parties::listed_parties(us, me)).into_iter().map(Entry::Party));
        list
    });
    let rail = create_node_ref();
    let label = create_node_ref();
    let thumb = create_node_ref();
    let sweep: Rc<RefCell<Option<Sweep>>> = Rc::new(RefCell::new(None));
    let on = create_signal(false);
    // The ⋮ whose menu is open.
    let more = create_signal(None::<web_sys::Element>);

    let element = move |node: NodeRef| node.try_get().and_then(|n| n.dyn_into::<web_sys::HtmlElement>().ok());

    // The wave, for the focus at `focus` (in the column, from its top).
    let lay_out = move |sweep: &mut Sweep, focus: f64| {
        let reach = REACH_ROWS * sweep.pitch;
        let mut nearest = None::<(usize, f64)>;
        for (index, (picture, _)) in sweep.items.iter().enumerate() {
            let rest = (index as f64 + 0.5) * sweep.pitch;
            let distance = rest - focus;
            let near = bell(distance, reach);
            let dy = stretched(distance, reach);
            let scale = REST + (1.0 - REST) * near;
            style(picture, "transform", &format!("translate({:.1}px, {dy:.1}px) scale({scale:.3})", -OUT_PX * near));
            // (Something new stays whole, its ring with it, as the wave goes by.)
            let new = picture.parent_element().is_some_and(|item| {
                let list = item.class_list();
                list.contains("unread") || list.contains("writing")
            });
            let opacity = if new { 1.0 } else { 0.55 + 0.45 * near.max(0.0) };
            style(picture, "opacity", &format!("{opacity:.2}"));
            if nearest.is_none_or(|(_, d)| distance.abs() < d) {
                nearest = Some((index, distance.abs()));
            }
        }
        if let Some(thumb) = element(thumb) {
            style(&thumb, "transform", &format!("translateY({focus:.1}px)"));
        }
        // The name beside the picture picked, where the wave puts it.
        if let (Some((index, _)), Some(label)) = (nearest, element(label)) {
            let rest = (index as f64 + 0.5) * sweep.pitch;
            let y = rest + stretched(rest - focus, reach);
            style(&label, "transform", &format!("translate(calc(-100% - {:.0}px), {y:.1}px) translateY(-50%)", OUT_PX + 44.0));
        }
        nearest.map(|(index, _)| index)
    };

    // The name of the entry picked, beside its picture.
    let show_label = move |sweep: &Sweep, index: usize| {
        let Some(label) = element(label) else { return };
        let entry = sweep.items[index].1;
        let name = match entry {
            Entry::Channel(id) => store.channel(id).map(|c| store.title(&c)).unwrap_or_default(),
            Entry::Party(user) => store.user(user).map(|u| u.display_name).unwrap_or_default(),
        };
        label.set_text_content(Some(&name));
    };

    let open_entry = move |entry: Entry, finally: bool| match target(store, entry) {
        Some(id) => {
            if store.current.get_untracked() != Some(id) || store.screen.get_untracked() != Screen::Chat {
                store.screen.set(Screen::Chat);
                store.open(id);
            }
        }
        None if finally => {
            if let Entry::Party(user) = entry {
                store.screen.set(Screen::Chat);
                crate::parties::open_direct(store, user);
            }
        }
        None => {}
    };

    let start = {
        let sweep = sweep.clone();
        move |e: web_sys::PointerEvent| {
            let Some(rail) = element(rail) else { return };
            if e.button() > 0 {
                return;
            }
            e.prevent_default();
            let _ = rail.set_pointer_capture(e.pointer_id());
            let mut items = Vec::new();
            let all = entries.get_clone_untracked();
            if let Ok(nodes) = rail.query_selector_all(".rail-face") {
                for index in 0..nodes.length() {
                    if let (Some(node), Some(entry)) = (nodes.item(index), all.get(index as usize))
                        && let Ok(picture) = node.dyn_into::<web_sys::HtmlElement>()
                    {
                        items.push((picture, *entry));
                    }
                }
            }
            if items.is_empty() {
                return;
            }
            let top = rail.get_bounding_client_rect().top();
            let pitch = f64::from(rail.client_height()) / items.len() as f64;
            let y = f64::from(e.client_y());
            // (From the conversation open, wherever the finger lands; from the finger where none of the rail's is.)
            let current = store.current.get_untracked();
            let start = all.iter().position(|entry| target(store, *entry) == current && current.is_some());
            let focus = match start {
                Some(index) => (index as f64 + 0.5) * pitch,
                None => y - top,
            };
            let mut state =
                Sweep { items, pitch, from_y: y, from_focus: focus, picked: None, settle: None, pointer: e.pointer_id() };
            let _ = rail.class_list().add_1("sweeping");
            on.set(true);
            store.sweeping.set(true);
            let picked = lay_out(&mut state, focus);
            if let Some(index) = picked {
                show_label(&state, index);
            }
            state.picked = picked;
            *sweep.borrow_mut() = Some(state);
        }
    };

    let moved = {
        let sweep = sweep.clone();
        move |e: web_sys::PointerEvent| {
            let mut held = sweep.borrow_mut();
            let Some(state) = held.as_mut() else { return };
            if state.pointer != e.pointer_id() {
                return;
            }
            e.prevent_default();
            let rows = state.items.len() as f64;
            let focus = (state.from_focus + f64::from(e.client_y()) - state.from_y).clamp(0.0, rows * state.pitch);
            let picked = lay_out(state, focus);
            if picked != state.picked
                && let Some(index) = picked
            {
                state.picked = picked;
                show_label(state, index);
                if let Some(navigator) = web_sys::window().map(|w| w.navigator()) {
                    let _ = navigator.vibrate_with_duration(6);
                }
                let entry = state.items[index].1;
                state.settle = Some(Timeout::new(SETTLE_MS, move || open_entry(entry, false)));
            }
        }
    };

    let end = {
        let sweep = sweep.clone();
        move |e: web_sys::PointerEvent| {
            let Some(state) = sweep.borrow_mut().take() else { return };
            if state.pointer != e.pointer_id() {
                *sweep.borrow_mut() = Some(state);
                return;
            }
            drop(state.settle);
            for (picture, _) in &state.items {
                let _ = picture.style().remove_property("transform");
                let _ = picture.style().remove_property("opacity");
            }
            if let Some(rail) = element(rail) {
                let _ = rail.class_list().remove_1("sweeping");
            }
            on.set(false);
            if let Some(index) = state.picked {
                open_entry(state.items[index].1, true);
            }
            // Only now is the conversation let go on read (reads.rs): those the wave opened on its way stay new.
            store.sweeping.set(false);
        }
    };
    let (end_up, end_cancel) = (end.clone(), end);

    let current_of = move |entry: Entry| {
        let current = store.current.get();
        current.is_some() && target(store, entry) == current && store.screen.get() == Screen::Chat
    };
    // (The conversation the wave opens keeps its ring until the finger lets go on it.)
    let unread_of = move |entry: Entry| {
        target(store, entry).is_some_and(|id| {
            store.unread.with(|u| u.contains(&id)) && (store.current.get() != Some(id) || store.sweeping.get())
        })
    };

    // How many messages are new in each direct conversation unread, by its newest message then: asked of the server
    // (its latest few) each time something new comes there.
    let counts = create_signal(HashMap::<Id, (Id, u8)>::new());
    create_effect(move || {
        let me = store.me_id();
        let directs: Vec<Id> = entries.with(|all| {
            all.iter()
                .filter(|entry| matches!(entry, Entry::Party(_)))
                .filter_map(|entry| target(store, *entry))
                .collect()
        });
        for id in directs {
            if !store.unread.with(|u| u.contains(&id)) {
                continue;
            }
            let Some(newest) = store.standing.with(|s| s.newest((id, None))) else { continue };
            let known = counts.with_untracked(|c| c.get(&id).copied());
            if known.is_some_and(|(at, _)| at == newest) {
                continue;
            }
            // (Asked once for it: what it showed stays meanwhile.)
            counts.update(|c| {
                c.insert(id, (newest, known.map_or(1, |(_, n)| n)));
            });
            spawn_local(async move {
                let path = format!("/api/channels/{id}/messages?limit={}", MOST_DOTS + 1);
                if let Ok(messages) = crate::api::get::<Vec<Message>>(&path).await {
                    let n = store.standing.with_untracked(|s| new_count(&messages, me, |m| s.has_read((id, None), m)));
                    counts.update(|c| {
                        if c.get(&id).is_some_and(|(at, _)| *at == newest) {
                            c.insert(id, (newest, n));
                        }
                    });
                }
            });
        }
    });
    let dots_of = move |entry: Entry| {
        let Entry::Party(user) = entry else { return Dots::None };
        let Some(id) = target(store, entry) else { return Dots::None };
        let writing = store.shared_drafts.with(|all| all.iter().any(|d| d.channel_id == id && d.user_id == user))
            || store.activities.with(|all| all.iter().any(|a| a.channel_id == id && a.user_id == user))
            || store.jobs.with(|all| all.iter().any(|j| j.channel_id == id && j.user_id == user && !j.waiting));
        if writing {
            Dots::Writing
        } else if unread_of(entry) {
            Dots::New(counts.with(|c| c.get(&id).map_or(1, |(_, n)| *n)).clamp(1, MOST_DOTS))
        } else {
            Dots::None
        }
    };

    view! {
        div(class=move || if on.get() { "rail-veil on" } else { "rail-veil" }, data-blur="to right", aria-hidden="true")
        nav(
            r#ref=rail,
            class="rail",
            aria-label=tr("Channels and parties"),
            style=move || format!("--rows: {}", entries.with(Vec::len).max(1)),
            on:pointerdown=start,
            on:pointermove=moved,
            on:pointerup=end_up,
            on:pointercancel=end_cancel,
            on:contextmenu=|e: web_sys::MouseEvent| e.prevent_default(),
        ) {
            // (Above the column, out of its rows; a finger on it starts no sweep.)
            button(
                r#type="button",
                class="rail-more",
                aria-label=tr("Manage the sidebar"),
                title=tr("Manage the sidebar"),
                on:pointerdown=|e: web_sys::PointerEvent| e.stop_propagation(),
                on:click=move |e: web_sys::MouseEvent| {
                    more.set(e.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()));
                },
            ) { (icon("menu-dots-vertical", "h-4 w-4")) }
            Keyed(
                list=entries,
                view=move |entry| {
                    let (face, name) = match entry {
                        Entry::Channel(id) => {
                            let shown = store.channel(id);
                            let face = match shown.as_ref() {
                                Some(c) => crate::ui::channel_face(id, c.picture, c.icon.clone(), "h-10 w-10", "h-5 w-5"),
                                None => view! {},
                            };
                            (face, shown.map(|c| store.title(&c)).unwrap_or_default())
                        }
                        Entry::Party(user) => (
                            crate::parties::face(store, user, "h-10 w-10 text-sm"),
                            store.user(user).map(|u| u.display_name).unwrap_or_default(),
                        ),
                    };
                    let class = move || {
                        let mut class = String::from("rail-item");
                        if current_of(entry) {
                            class.push_str(" current");
                        }
                        if unread_of(entry) {
                            class.push_str(" unread");
                        }
                        if dots_of(entry) == Dots::Writing {
                            class.push_str(" writing");
                        }
                        class
                    };
                    let dots = move || dots_of(entry).class();
                    let title = name.clone();
                    view! {
                        div(class=class, title=title, aria-label=name) {
                            span(class="rail-face") {
                                (face)
                                span(class=dots, aria-hidden="true") { i() i() i() }
                            }
                        }
                    }
                },
                key=|entry| *entry,
            )
            span(r#ref=thumb, class="rail-thumb", aria-hidden="true")
            span(r#ref=label, class="rail-label", aria-hidden="true")
        }
        (match more.get_clone() {
            None => view! {},
            Some(button) => untrack(|| {
                let choices = vec![
                    Choice::new(Dialog::RailNewChannel, tr("New channel")).with_icon("add-circle"),
                    Choice::new(Dialog::RailEdit, tr("Edit the sidebar")).with_icon("pen"),
                ];
                let pick = move |dialog| store.dialog.set(Some(dialog));
                crate::menu::anchored(button, tr("Manage the sidebar"), choices, 0, pick, move || more.set(None))
            }),
        })
    }
}

/// What says that a panel of the rail's menu only shows.
fn preview_note() -> View {
    view! { p(class="text-sm text-muted") { (tr("A preview: only an admin will have this, and nothing here is saved.")) } }
}

/// How making a channel from the rail's menu would look: nothing in it acts.
pub fn new_channel_preview() -> View {
    view! {
        (preview_note())
        label(class="mt-2 block") {
            span(class="label") { (tr("Name")) }
            input(class="field", placeholder=tr("Website redesign"), disabled=true)
        }
        label(class="mt-1 block") {
            span(class="label") { (tr("Topic")) }
            input(class="field", placeholder=tr("What this channel is for…"), disabled=true)
        }
        div(class="flex justify-end pt-2") {
            button(r#type="button", class="btn btn-primary", aria-disabled="true") { (tr("Create the channel")) }
        }
    }
}

/// How moving, renaming and deleting the channels from the rail's menu would look: nothing in it acts.
pub fn edit_preview(store: Store, close: impl Fn() + Copy + 'static) -> View {
    let rows: Vec<View> = store
        .channels
        .with_untracked(|cs| crate::chat::listed_channels(cs))
        .into_iter()
        .filter_map(|id| store.channel(id).map(|c| (id, c)))
        .map(|(id, c)| {
            let face = crate::ui::channel_face(id, c.picture, c.icon.clone(), "h-9 w-9", "h-[18px] w-[18px]");
            let name = store.title(&c);
            view! {
                div(class="rail-edit-row") {
                    span(class="rail-edit-grip", title=tr("Move")) { (icon("sort-vertical", "h-4 w-4")) }
                    (face)
                    span(class="min-w-0 flex-1 truncate") { (name) }
                    button(r#type="button", class="btn btn-icon btn-small", aria-label=tr("Rename"), aria-disabled="true") {
                        (icon("pen", "h-4 w-4"))
                    }
                    button(r#type="button", class="btn btn-icon btn-small", aria-label=tr("Delete"), aria-disabled="true") {
                        (icon("trash-bin-minimalistic", "h-4 w-4"))
                    }
                }
            }
        })
        .collect();
    view! {
        (preview_note())
        div(class="mt-2 space-y-1/2") { (rows) }
        div(class="flex justify-end pt-2") {
            button(r#type="button", class="btn btn-primary", on:click=move |_| close()) { (tr("Done")) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(id: Id, author: Id) -> Message {
        serde_json::from_value(serde_json::json!({
            "id": id, "channel_id": 9, "author_id": author, "thread_root": null, "body": "", "created_at": 0,
            "edited_at": null, "reply_count": 0,
        }))
        .unwrap()
    }

    #[test]
    fn the_dots_count_what_is_new_from_others_up_to_three() {
        let me = 1;
        let messages = [message(10, 2), message(11, me), message(12, 2), message(13, 2), message(14, 2)];
        // Read up to 12: 13 and 14 are new.
        assert_eq!(new_count(&messages, me, |m| m <= 12), 2);
        // One's own messages never count.
        assert_eq!(new_count(&messages[..2], me, |m| m <= 9), 1);
        // Past three, three: "three or more".
        assert_eq!(new_count(&messages, me, |_| false), MOST_DOTS);
        assert_eq!(new_count(&messages, me, |_| true), 0);
    }

    #[test]
    fn the_wave_is_whole_at_the_focus_and_gone_past_its_reach() {
        assert!((bell(0.0, 100.0) - 1.0).abs() < 1e-9);
        assert!(bell(50.0, 100.0) > 0.4 && bell(50.0, 100.0) < 0.6);
        assert_eq!(bell(100.0, 100.0), 0.0);
        assert_eq!(bell(-250.0, 100.0), 0.0);
    }

    #[test]
    fn the_column_stretches_around_the_focus_and_keeps_its_order() {
        assert_eq!(stretched(0.0, 100.0), 0.0);
        // Past the wave, every picture is moved by the same.
        assert!((stretched(150.0, 100.0) - stretched(300.0, 100.0)).abs() < 1e-9);
        assert!((stretched(-150.0, 100.0) + stretched(150.0, 100.0)).abs() < 1e-9);
        // In order: a picture further from the focus never lands nearer to it than one closer.
        let mut last = f64::MIN;
        for step in -40..=40 {
            let distance = f64::from(step) * 5.0;
            let place = distance + stretched(distance, 100.0);
            assert!(place > last);
            last = place;
        }
    }
}
