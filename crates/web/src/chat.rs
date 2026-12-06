//! The conversations: the sidebar (the space, its channels and parties, and oneself: one's notes to self and the
//! settings), the conversation open (its header over a blur gradient, its messages, the others' live drafts, and one's
//! own as an editable bubble at the bottom) and the thread, in a pane of its own.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
};

use gloo_timers::callback::Timeout;
use polybius_protocol::{
    Activity, Channel, ChannelKind, EditMessage, Id, Message, MessageAt, ReadMark, Timestamp, Via, access::Act,
};
use sycamore::prelude::*;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    composer::composer,
    i18n::{plural, tr, trf},
    store::{Dialog, Pane, Screen, Store},
    time,
    ui::{avatar, channel_face, icon, ring_frame},
};

/// Messages from the same person within this many milliseconds share one header.
const GROUP_MS: i64 = 5 * 60 * 1000;

/// How long a finger rests on a message before its actions show, and how far it may move meanwhile (farther, it is a
/// scroll).
const HOLD_MS: u32 = 450;
const HOLD_SLOP_PX: i32 = 10;

thread_local! {
    /// Whether the last press held a message: the click its release may send is not a tap.
    static HELD_PRESS: Cell<bool> = const { Cell::new(false) };
}

/// Shows a message's actions after a long press, with a light buzz where the device has one.
fn hold(store: Store, key: (Id, bool)) {
    HELD_PRESS.set(true);
    store.held.set(Some(key));
    let Some(window) = web_sys::window() else { return };
    // Another message tapped before keeps its actions while it has the focus: one message shows them at a time.
    let focused = window.document().and_then(|d| d.active_element()).filter(|el| el.closest(".msg").ok().flatten().is_some());
    if let Some(Ok(focused)) = focused.map(|el| el.dyn_into::<web_sys::HtmlElement>()) {
        let _ = focused.blur();
    }
    let navigator = window.navigator();
    // Not every browser can vibrate (Safari cannot): asked only where it can.
    let vibrate = js_sys::Reflect::get(&navigator, &JsValue::from_str("vibrate"))
        .ok()
        .and_then(|f| f.dyn_into::<js_sys::Function>().ok());
    if let Some(vibrate) = vibrate {
        let _ = vibrate.call1(&navigator, &JsValue::from_f64(10.0));
    }
}

/// Closes the actions a long press showed when the next press lands outside their message, and drops the click a long
/// press's release may send: one listener each for the page, before anything else the press reaches.
pub fn listen_for_held(store: Store) {
    let Some(document) = web_sys::window().and_then(|w| w.document()) else { return };
    let on_press = Closure::<dyn FnMut(web_sys::PointerEvent)>::new(move |e: web_sys::PointerEvent| {
        HELD_PRESS.set(false);
        if store.held.get_untracked().is_none() {
            return;
        }
        let inside = e
            .target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
            .and_then(|el| el.closest(".msg-held").ok().flatten())
            .is_some();
        if !inside {
            store.held.set(None);
        }
    });
    let _ = document.add_event_listener_with_callback_and_bool("pointerdown", on_press.as_ref().unchecked_ref(), true);
    on_press.forget(); // lives as long as the page
    let on_click = Closure::<dyn FnMut(web_sys::MouseEvent)>::new(move |e: web_sys::MouseEvent| {
        if HELD_PRESS.replace(false) {
            e.stop_propagation();
            e.prevent_default();
        }
    });
    let _ = document.add_event_listener_with_callback_and_bool("click", on_click.as_ref().unchecked_ref(), true);
    on_click.forget(); // lives as long as the page
}

/// Whether the last press was held long enough to open something: the click its release may send is not a tap.
pub(crate) fn held_press() -> bool {
    HELD_PRESS.get()
}

/// The event the lists one drags to reorder send once an entry is dropped in a new place (`public/ui/reorder.js`).
const REORDER_EVENT: &str = "polybius-reorder";

/// Takes in the new order of a list an entry was dragged in (the channels, by a head; a list of tasks, by a head or the
/// channel's lead: see `tasks`): one listener for the page. The order shows at once and goes to the server, which tells everyone.
pub fn listen_for_reorder(store: Store) {
    let Some(window) = web_sys::window() else { return };
    // (The event comes from outside the app's reactive context: what it calls runs in the app's.)
    let scope = use_current_scope();
    let on_reorder = Closure::<dyn FnMut(web_sys::CustomEvent)>::new(move |e: web_sys::CustomEvent| {
        let detail = e.detail();
        let list = js_sys::Reflect::get(&detail, &JsValue::from_str("list")).ok().and_then(|l| l.as_string());
        let Some(ids) =
            js_sys::Reflect::get(&detail, &JsValue::from_str("ids")).ok().and_then(|ids| ids.dyn_into::<js_sys::Array>().ok())
        else {
            return;
        };
        let ids: Vec<String> = ids.iter().filter_map(|id| id.as_string()).collect();
        scope.run_in(|| {
            match list.as_deref() {
                Some("channels") if store.may_untracked(Act::OrderChannels) => {
                    store.reorder_channels(ids.iter().filter_map(|id| Id::parse(id)).collect())
                }
                Some(list) if list.starts_with("tasks:") => {
                    crate::tasks::reordered(store, list, ids.iter().filter_map(|id| Id::parse(id)).collect())
                }
                _ => {}
            }
        });
    });
    let _ = window.add_event_listener_with_callback(REORDER_EVENT, on_reorder.as_ref().unchecked_ref());
    on_reorder.forget(); // lives as long as the page
}

/// Opens a dialog (a channel's settings, a party's profile) when a finger rests on a sidebar entry (on a touch screen,
/// where no button shows on hover): the press starts the wait, moving or lifting the finger first ends it, and the
/// click its release sends is dropped.
/// What a finger resting on a sidebar entry opens in the stage.
#[derive(Clone, Copy)]
pub(crate) enum Held {
    /// A channel's details and settings (`channels::open_details`).
    Details(Id),
    /// A party's profile, in one's conversation with them (`parties::open_profile`).
    Profile(Id),
}

pub(crate) fn hold_to_open(store: Store, held: Held) -> impl Fn(web_sys::PointerEvent) + Copy {
    thread_local! {
        static WAIT: RefCell<Option<(Timeout, i32, i32)>> = const { RefCell::new(None) };
    }
    move |e: web_sys::PointerEvent| match e.type_().as_str() {
        // (A press on a voice message's playing mark is the mark's: it stops the message, and holds nothing.)
        "pointerdown" if e.pointer_type() == "touch" && !crate::player::on_playing_mark(&e) => {
            // (The timer stays where it is until the finger lifts: it is never dropped while it runs.)
            let timeout = Timeout::new(HOLD_MS, move || {
                HELD_PRESS.set(true);
                match held {
                    Held::Profile(user) => crate::parties::open_profile(store, user),
                    Held::Details(id) => crate::channels::open_details(store, id),
                }
            });
            WAIT.with_borrow_mut(|w| *w = Some((timeout, e.client_x(), e.client_y())));
        }
        "pointermove" => {
            let far = WAIT.with_borrow(|w| {
                w.as_ref()
                    .is_some_and(|(_, x, y)| (e.client_x() - x).abs() > HOLD_SLOP_PX || (e.client_y() - y).abs() > HOLD_SLOP_PX)
            });
            if far {
                WAIT.with_borrow_mut(|w| *w = None);
            }
        }
        _ => WAIT.with_borrow_mut(|w| *w = None),
    }
}

/// A channel in the sidebar: a pill with its picture or badge, its name, and under it what people are doing there now,
/// else its topic; a ring around the picture when something new was posted, and a playing mark beside its name while a
/// voice message from the channel plays (`player::playing_mark`). On hover, a button at the pill's end opens what is
/// about it (its people, its instructions, and its settings for whoever manages it), as a party's entry opens its
/// profile (a long press does on a touch screen). A head moves it to another place by holding it and dragging
/// (`public/ui/reorder.js`, which also opens its settings when a finger holds it and lifts without moving).
fn sidebar_row(store: Store, id: Id) -> View {
    let shown = create_selector(move || store.channel(id).map(|c| (store.title(&c), c.picture, c.icon.clone())));
    let held = hold_to_open(store, Held::Details(id));
    let line = create_selector(move || {
        let doing: Vec<(Id, Activity)> = store.activities.with(|all| {
            all.iter().filter(|a| a.channel_id == id && !store.is_me(a.user_id)).map(|a| (a.user_id, a.activity)).collect()
        });
        let named: Vec<(String, Activity)> =
            doing.into_iter().filter_map(|(user, activity)| store.user(user).map(|u| (u.display_name, activity))).collect();
        crate::parties::describe(&named)
            .or_else(|| store.channel(id).map(|c| c.topic.trim().to_owned()).filter(|t| !t.is_empty()))
    });
    let class = move || {
        let active = store.current.get() == Some(id) && store.screen.get() == Screen::Chat;
        let unread = store.unread.with(|u| u.contains(&id));
        match (active, unread) {
            (true, _) => "row-pill side-row active",
            (false, true) => "row-pill side-row unread",
            (false, false) => "row-pill side-row",
        }
    };
    // While a voice message from here plays, a mark beside its name stops it (and a button of its own, apart from the
    // row, for the keyboard).
    let (stop_voice, playing) = crate::player::playing_controls(store, move || Some(id));
    let mark_press = crate::player::mark_press();
    // (The long press of whoever sets the order is the dragging's: see `reorder.js`.)
    let admin = move || store.may_untracked(Act::OrderChannels);
    view! {
        div(class="side-entry with-action", data-reorder-id=id.to_string()) {
        (stop_voice)
        button(
            r#type="button",
            class=class,
            aria-current=move || if store.current.get() == Some(id) && store.screen.get() == Screen::Chat { "page" } else { "false" },
            data-reorder-handle="",
            on:click=move |e: web_sys::MouseEvent| if !mark_press(&e) { store.open(id) },
            on:pointerdown=move |e: web_sys::PointerEvent| if !admin() { held(e) },
            on:pointermove=held,
            on:pointerup=held,
            on:pointercancel=held,
            on:contextmenu=move |e: web_sys::MouseEvent| if HELD_PRESS.get() { e.prevent_default() },
        ) {
            (match shown.get_clone() {
                Some((title, picture, channel_icon)) => {
                    let face = channel_face(id, picture, channel_icon, "h-9 w-9", "h-[18px] w-[18px]");
                    let lead = ring_frame(view! {
                        (face) (crate::attachments::recording_mark(move || Some(id)))
                    });
                    view! {
                        (lead)
                        span(class="min-w-0 flex-1 leading-tight") {
                            span(class="flex min-w-0 items-center gap-1/2") {
                                span(class="truncate") { (title) }
                                (crate::player::playing_mark(playing))
                            }
                            (match line.get_clone() {
                                Some(text) => view! { span(class="side-line") { span(class="truncate") { (text) } } },
                                None => view! {},
                            })
                        }
                    }
                }
                None => view! {},
            })
        }
        // What is about the channel, for everyone in it, as a party's entry has its profile.
        button(
            r#type="button",
            class="btn btn-icon side-action side-gear",
            aria-label=tr("About the channel"),
            title=tr("About"),
            data-reorder-hold="",
            on:click=move |_| crate::channels::open_details(store, id),
        ) { (icon(ABOUT_ICON, "h-5 w-5")) }
        }
    }
}

/// The channels' section with no channel in it, as everyone starts (no one joins a channel by themselves: the heads
/// make them, and add people to them): a short line, and for a head a button that makes the first one.
fn no_channel(store: Store, may_create: bool) -> View {
    if may_create {
        view! {
            div(class="space-y-1 px-1 pt-1/2 pb-1") {
                p(class="text-xs text-faint") { (tr("No channel yet. A channel is a project: its people, its messages and its files.")) }
                button(r#type="button", class="btn btn-small btn-glass", on:click=move |_| store.dialog.set(Some(Dialog::NewChannel))) {
                    (icon("add-circle", "h-4 w-4")) (tr("New channel"))
                }
            }
        }
    } else {
        view! { p(class="px-1 pt-1/2 pb-1 text-xs text-faint") { (tr("No channel yet. A head adds you to the ones you work in.")) } }
    }
}

/// The channels the sidebar lists, as its CHANNELS title counts them: the channels among the places the person is
/// in (those they see; their direct conversations are under Parties), in the workspace's order.
fn listed_channels(places: &[Channel]) -> Vec<Id> {
    places.iter().filter(|c| c.kind == ChannelKind::Channel).map(|c| c.id).collect()
}

/// How many entries a section of the sidebar lists, beside its title (CHANNELS 7): the title's own type, at a regular
/// weight, so the number reads quieter than the word; none while the section is empty, where a line says so.
pub fn section_count(count: impl Fn() -> usize + 'static) -> View {
    view! {
        (move || match count() {
            0 => view! {},
            n => view! { span(class="section-count") { (n.to_string()) } },
        })
    }
}

#[component]
pub fn Sidebar() -> View {
    let store = use_context::<Store>();
    // (Shown once someone is signed in.)
    let Some(me) = store.me_id() else { return view! {} };
    let channels = create_selector(move || store.channels.with(|cs| listed_channels(cs)));
    // (A selector, so that what hangs on it is made again only when the right changes: one's profile and powers are
    // refreshed as the page settles, and a button made again under the mouse loses the click it was taking.)
    let may_create = create_selector(move || store.may(Act::CreateChannel));
    let no_channels = create_selector(move || channels.with(Vec::is_empty));
    let profile = create_selector(move || store.me.with(|m| m.as_ref().map(|u| (u.display_name.clone(), u.username.clone()))));
    // (Cross-faded, unless the sidebar slides away over it on a phone.)
    // (Pressed again while they show, it closes them, back to the conversation.)
    let open_settings = move |_| {
        if store.sidebar_open.get_untracked() {
            store.screen.set(Screen::Settings);
            store.sidebar_open.set(false);
        } else if store.screen.get_untracked() == Screen::Settings {
            crate::ui::cross_fade(move || store.screen.set(Screen::Chat));
        } else {
            crate::ui::cross_fade(move || store.screen.set(Screen::Settings));
        }
    };
    let notes = create_selector(move || crate::parties::direct_with(store, me));
    let notes_open =
        move || notes.get().is_some_and(|id| store.current.get() == Some(id) && store.screen.get() == Screen::Chat);
    let own_held = hold_to_open(store, Held::Profile(me));
    let own_mark_press = crate::player::mark_press();
    let (own_stop, own_playing) = crate::player::playing_controls(store, move || notes.get());

    // The list scrolls under the header and the footer, through their blur gradients.
    view! {
        // The workspace's icon lines up with the pictures and badges of the rows below: the same inset, the same size;
        // it sits in the top corner as one's own picture sits in the bottom one (`.pane-head`, `.side-foot`).
        // The header is the same element as one's own at the bottom, mirrored: a pill with the workspace's picture and
        // name, and for a head the workspace's gear where one's own gear is in one's own.
        div(class="pane-bar top pane-head px-1 pb-1", data-size-var="--bar-top") {
            div(class="side-entry") {
                // The workspace's picture and name, cut short when long: the switcher of one's workspaces when there are
                // others (see `workspaces`).
                (crate::workspaces::switcher(store))
                // For a head, the workspace's settings at the pill's end, always shown (the pill itself opens the
                // workspaces' menu), as one's own gear ends one's own pill at the bottom.
                (crate::settings::workspace_button(store))
            }
            // The server, in a pill of its own under the workspace's, for whoever has its view (an admin, or someone
            // granted a power over the server).
            (crate::server::side_pill(store))
            // Search, a pill of its own: the whole workspace, in a view of the main area (`search.rs`). (Nothing puts
            // the sidebar away: on a computer it always stays; on a phone a swipe, or a tap on the conversation beside
            // it, does.)
            (crate::search::side_pill(store))
            (crate::waiting::side_pill(store))
            (crate::tasks::side_pill(store))
        }
        nav(class="under-bars from-top to-bottom absolute inset-0 overflow-y-auto overflow-x-hidden overscroll-contain px-1", data-scroll-edges="fade") {
            div(class="side-heading") {
                span(class="section-label") { (tr("Channels")) (section_count(move || channels.with(Vec::len))) }
                // Making a channel is a head's.
                (if may_create.get() {
                    view! {
                        button(
                            r#type="button",
                            class="btn btn-icon side-add",
                            aria-label=tr("New channel"),
                            title=tr("New channel"),
                            on:click=move |_| store.dialog.set(Some(Dialog::NewChannel)),
                        ) { (icon("add-circle", "h-5 w-5")) }
                    }
                } else {
                    view! {}
                })
            }
            // A head drags a channel to another place, for everyone, and the entries slide to an order heard
            // (`public/ui/reorder.js`). While one is dragged, a finger moves it: the list neither scrolls nor lets the
            // sidebar's swipe see the touch.
            div(
                class="space-y-1/5",
                data-reorder="channels",
                data-reorder-drag=move || store.may(Act::OrderChannels).then_some(""),
                on:touchmove=move |e: web_sys::TouchEvent| {
                    let dragging = e
                        .current_target()
                        .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
                        .is_some_and(|list| list.has_attribute("data-reordering"));
                    if dragging {
                        e.prevent_default();
                        e.stop_propagation();
                    }
                },
            ) {
                Keyed(list=channels, view=move |id| sidebar_row(store, id), key=|id| *id)
            }
            (if no_channels.get() { no_channel(store, may_create.get()) } else { view! {} })
            (crate::parties::parties_section(store))
        }
        div(class="pane-blur upper", data-blur="to top", aria-hidden="true")
        div(class="pane-blur lower", data-blur="to bottom", aria-hidden="true")
        // Oneself: the element opens one's notes to self (held, one's profile), and its gear, a target of its own, the
        // settings.
        div(class="pane-bar bottom side-foot px-1", data-size-var="--bar-bottom") {
            div(class="side-entry") {
                (own_stop)
                button(
                    r#type="button",
                    class=move || if notes_open() { "row-pill side-row has-action active" } else { "row-pill side-row has-action" },
                    title=tr("Your notes to self"),
                    aria-current=move || if notes_open() { "page" } else { "false" },
                    on:click=move |e: web_sys::MouseEvent| if !own_mark_press(&e) { crate::parties::open_direct(store, me) },
                    // Held, one's own profile, as another's entry held opens theirs.
                    on:pointerdown=own_held,
                    on:pointermove=own_held,
                    on:pointerup=own_held,
                    on:pointercancel=own_held,
                    on:contextmenu=move |e: web_sys::MouseEvent| if crate::chat::held_press() { e.prevent_default() },
                ) {
                    span(class="relative inline-flex flex-none") {
                        (avatar(store, me, "h-9 w-9"))
                    }
                    span(class="min-w-0 flex-1 leading-tight") {
                        (match profile.get_clone() {
                            Some((name, username)) => view! {
                                span(class="flex min-w-0 items-center gap-1/2") {
                                    span(class="truncate text-sm font-medium text-text") { (name) }
                                    (crate::parties::role_tag_of(store, me))
                                    (crate::player::playing_mark(own_playing))
                                }
                                span(class="block truncate text-xs text-faint") { "@" (username) }
                            },
                            None => view! {},
                        })
                    }
                }
                button(
                    r#type="button",
                    class="btn btn-icon side-action settings-button",
                    aria-label=tr("Settings"),
                    title=tr("Settings"),
                    aria-pressed=move || (store.screen.get() == Screen::Settings).to_string(),
                    on:click=open_settings,
                ) {
                    (icon("settings-minimalistic", "h-5 w-5"))
                }
            }
        }
    }
}

/// The message being edited in a list (a conversation or a thread) and its text, which belongs to the list rather
/// than to the row, so a row rebuilt during the edit (a message above deleted) keeps what was typed.
#[derive(Clone, Copy)]
struct Editing(Signal<Option<Id>>, Signal<String>);

/// Who has read each of one's own messages in a list (a conversation or a thread), by message (`reads::receipts`).
type Receipts = ReadSignal<HashMap<Id, Vec<ReadMark>>>;

/// A message as it is now in the store (edits, reply counts, transcripts), in the pane that shows it: the thread
/// open, or the conversation.
fn find_message(store: Store, id: Id, in_thread: bool) -> Option<Message> {
    let pane = if in_thread { store.thread } else { store.conversation };
    pane.messages.with(|list| list.iter().find(|m| m.id == id).cloned())
}

/// One message, as a conversation or a thread shows it. `with_header` shows its author's picture, name and time (the
/// first of a group); on one's own, who has read it, on its corner (from `receipts`). It is built once; each part reads only what
/// it shows from the store, so a reply arriving does not reset an edit in progress, and a transcript arriving does not
/// stop a voice message playing.
/// The ids of messages immediately followed by a continuation message (`.msg-follow`) in the same list.
type Followed = ReadSignal<std::collections::HashSet<Id>>;

fn followed_ids(rows: &[Row]) -> std::collections::HashSet<Id> {
    rows.windows(2).filter(|w| !w[1].with_header).map(|w| w[0].message.id).collect()
}

/// Whether the first and last top-level blocks of rendered message HTML are plain text blocks
/// (`p`, `ul`, `ol`, `h1`..`h6`) containing no embedded media chip or image (`.file-chip`, `.doc-chip`, `<img>`),
/// matching the tightened inset between consecutive messages in a group (`.msg-join-top`, `.msg-join-bottom`).
fn plain_html_edges(html: &str) -> (bool, bool) {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut first: Option<(&str, &str)> = None;
    let mut last: Option<(&str, &str)> = None;
    while i < len {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len || bytes[i] != b'<' {
            break;
        }
        let start = i;
        if html[i..].starts_with("<!--") {
            if let Some(end) = html[i + 4..].find("-->") {
                i += 4 + end + 3;
                continue;
            }
            break;
        }
        let name_start = i + 1;
        let mut name_end = name_start;
        while name_end < len && bytes[name_end].is_ascii_alphanumeric() {
            name_end += 1;
        }
        let tag = &html[name_start..name_end];
        let Some(gt_rel) = html[name_end..].find('>') else { break };
        let open_end = name_end + gt_rel + 1;
        let self_closing = open_end >= 2 && bytes[open_end - 2] == b'/'
            || matches!(tag, "br" | "hr" | "img" | "input" | "meta" | "link" | "source" | "col" | "wbr");
        let block_end = if self_closing {
            open_end
        } else {
            let mut depth = 1usize;
            let mut pos = open_end;
            while pos < len && depth > 0 {
                let Some(lt_rel) = html[pos..].find('<') else {
                    pos = len;
                    break;
                };
                pos += lt_rel;
                if html[pos..].starts_with("<!--") {
                    if let Some(end) = html[pos + 4..].find("-->") {
                        pos += 4 + end + 3;
                        continue;
                    }
                    pos = len;
                    break;
                }
                let closing = pos + 1 < len && bytes[pos + 1] == b'/';
                let t_start = pos + if closing { 2 } else { 1 };
                let mut t_end = t_start;
                while t_end < len && bytes[t_end].is_ascii_alphanumeric() {
                    t_end += 1;
                }
                let t_name = &html[t_start..t_end];
                let Some(g_rel) = html[t_end..].find('>') else {
                    pos = len;
                    break;
                };
                let next_pos = t_end + g_rel + 1;
                let sc = next_pos >= 2 && bytes[next_pos - 2] == b'/'
                    || matches!(t_name, "br" | "hr" | "img" | "input" | "meta" | "link" | "source" | "col" | "wbr");
                if t_name.eq_ignore_ascii_case(tag) {
                    if closing {
                        depth -= 1;
                    } else if !sc {
                        depth += 1;
                    }
                }
                pos = next_pos;
            }
            pos
        };
        let slice = &html[start..block_end];
        if first.is_none() {
            first = Some((tag, slice));
        }
        last = Some((tag, slice));
        i = block_end;
    }
    let is_plain = |(tag, slice): (&str, &str)| -> bool {
        let plain_tag = matches!(tag, "p" | "ul" | "ol" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6");
        plain_tag && !has_media_child(slice)
    };
    (first.is_some_and(is_plain), last.is_some_and(is_plain))
}

fn has_media_child(slice: &str) -> bool {
    if slice.contains("<img") {
        return true;
    }
    let mut rest = slice;
    while let Some(idx) = rest.find("class=\"") {
        rest = &rest[idx + 7..];
        let Some(end) = rest.find('"') else { break };
        let classes = &rest[..end];
        if classes.split_whitespace().any(|c| matches!(c, "file-chip" | "doc-chip")) {
            return true;
        }
        rest = &rest[end + 1..];
    }
    false
}

fn message_view(
    store: Store,
    initial: Message,
    with_header: bool,
    in_thread: bool,
    editing: Editing,
    receipts: Receipts,
    followed: Option<Followed>,
) -> View {
    let Editing(editing, draft) = editing;
    let id = initial.id;
    let author = initial.author_id;
    let channel_id = initial.channel_id;
    let current = create_selector(move || find_message(store, id, in_thread));
    // (A notice of Polybius's says it in the language shown.)
    let text =
        create_selector(move || current.with(|m| m.as_ref().map(|m| (crate::i18n::body_of(m), m.last_edit().is_some()))));
    // When it was last edited and how many times, said by its "(edited)", which opens its versions.
    let edited_tip =
        create_selector(move || current.with(|m| m.as_ref().map(crate::message_history::edited_tip).unwrap_or_default()));
    let replies = create_selector(move || current.with(|m| m.as_ref().map_or(0, |m| m.reply_count)));
    // Whether its thread is one of the person's with replies new to them (`reads::Standing`): a dot on its count.
    let new_replies = create_selector(move || !in_thread && store.standing.with(|s| s.is_place_unread((channel_id, Some(id)))));
    // Who is writing in its thread (an agent answering it, mostly): the thread shows under it at once, with what is
    // being written, before its first reply as after.
    let thread_writers = create_selector(move || {
        if in_thread {
            return Vec::new();
        }
        store.shared_drafts.with(|all| crate::drafts::writers_in(all, channel_id, Some(id), store.me_id()))
    });
    let name = create_selector(move || store.user(author).map_or_else(|| tr("Someone").to_owned(), |u| u.display_name));
    let mine = store.me.with_untracked(|me| me.as_ref().is_some_and(|u| u.id == author));
    // Written by an agent in its author's name, at their request: theirs, and shown, on the message itself, as written
    // through that agent (its frame, the agent's picture on theirs, the agent named beside them).
    let via = initial.via;
    // A push is said by a card, and is not edited.
    let push = initial.push.as_ref().map(|push| crate::code::push_card(store, push, author));
    // A notice of Polybius's own (about the agent, its author: its work stopped, failed or was cut short, where its
    // changes went) is shown as Polybius's, never as the agent's: Polybius's mark and name, its words quieter.
    let by_polybius = initial.by_polybius;
    // An update's notice (or a rollback's) is Polybius's too, as distinct from what someone wrote as a push is: its
    // words in a card of their own, whoever started it named under them.
    let update = initial.is_update();
    let polybius_speaks = by_polybius || update;
    let editable = mine && push.is_none() && initial.pull.is_none() && !by_polybius && initial.notice.is_none();
    // What a message says is copied as it was written (its Markdown); a card's text is not what it shows.
    let copyable = push.is_none() && initial.pull.is_none() && initial.permission.is_none();
    let copied = create_signal(false);
    let linked = create_signal(false);
    // Held on a touch screen, a message shows its actions until a tap on it, the next press elsewhere or a button used.
    let key = (id, in_thread);
    let held = create_selector(move || store.held.get() == Some(key));
    let pressing = create_signal(false);
    let release = move || {
        if store.held.get_untracked() == Some(key) {
            store.held.set(None);
        }
    };
    let moderates = untrack(|| store.may_in(Act::Moderate, channel_id));
    // A push is the channel's record of its code: only its leads, or a head, remove it.
    // A pull request's card holds its discussion: it is closed, never deleted.
    let may_delete = if initial.pull.is_some() {
        false
    } else if initial.push.is_some() || polybius_speaks {
        moderates
    } else {
        mine || moderates
    };
    let at = initial.created_at;
    let usernames: Vec<String> = store.users.with_untracked(|users| users.iter().map(|u| u.username.clone()).collect());
    // Its text rendered, each file it placed there as a chip where it sits, and which files those are (the others show
    // after it). A transcript arriving, or corrected, shows in its pill's preview.
    let rendered = create_selector(move || {
        current.with(|m| match m {
            Some(m) if !m.body.trim().is_empty() => crate::markdown::render_message(
                &crate::i18n::body_of(m),
                &usernames,
                &m.attachments,
                Some((m.channel_id, m.author_id)),
            ),
            _ => (String::new(), Vec::new()),
        })
    });
    let placed = create_selector(move || rendered.with(|(_, placed)| placed.clone()));
    let read = if mine {
        let readers = create_selector(move || receipts.with(|r| r.get(&id).cloned().unwrap_or_default()));
        crate::reads::receipts_view(store, readers)
    } else {
        view! {}
    };

    let start_edit = move |_| {
        draft.set(text.with_untracked(|t| t.as_ref().map(|t| t.0.clone()).unwrap_or_default()));
        editing.set(Some(id));
    };
    let save = move |body: String| {
        let form = EditMessage { body, attachments: Vec::new(), remove: Vec::new() };
        editing.set(None);
        spawn_local(async move {
            if let Err(e) = api::patch::<Message>(&format!("/api/messages/{id}"), &form).await {
                store.fail(e);
            }
        });
    };
    let delete = move |_| {
        let confirmed = crate::ui::confirm(tr("Delete this message? Its thread's replies go with it."));
        if confirmed {
            spawn_local(async move {
                if let Err(e) = api::delete::<()>(&format!("/api/messages/{id}")).await {
                    store.fail(e);
                }
            });
        }
    };
    // Its link, to paste anywhere: followed, it shows this message, however far back (`doc_links::follow_message`).
    // Copied, it says so as its text does (below), as a task's link does (`code::copy_shown`).
    let copy_link = move |_| {
        let link = crate::doc_links::absolute(&crate::doc_links::message_address(id));
        // (Held open, the actions close once the check has been seen.)
        crate::code::copy_shown(store, link, linked, release);
    };
    // Copies the message's text in one click (each file placed in it by its name), and says so by a check in place of
    // its icon for a moment.
    let copy = move |_| {
        let body = current.with_untracked(|m| {
            m.as_ref().map_or_else(String::new, |m| {
                polybius_protocol::marks::replace(&crate::i18n::body_of(m), |file| {
                    m.attachments.iter().find(|a| a.id == file).map(|a| a.name.clone())
                })
            })
        });
        // (Held open, the actions close once the check has been seen.)
        crate::code::copy_shown(store, body, copied, release);
    };
    // A finger resting on the message: where it went down, and the wait before the actions show. Moving it (a scroll,
    // which also cancels the pointer) or lifting it early drops the press.
    let press: Rc<RefCell<Option<(Timeout, i32, i32)>>> = Rc::default();
    // Its actions shown, a tap on the message closes them (a press held again keeps them).
    let closing: Rc<Cell<bool>> = Rc::default();
    let on_press = {
        let press = press.clone();
        let closing = closing.clone();
        move |e: web_sys::PointerEvent| {
            closing.set(false);
            // Its tools, its edit box and who read it (a long press there names them) are not the message held.
            let on_tool = e
                .target()
                .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
                .and_then(|el| el.closest(".msg-actions, textarea, .receipts").ok().flatten())
                .is_some();
            if e.pointer_type() != "touch" || !e.is_primary() || on_tool || editing.get_untracked() == Some(id) {
                return;
            }
            *press.borrow_mut() = Some((Timeout::new(HOLD_MS, move || hold(store, key)), e.client_x(), e.client_y()));
            closing.set(held.get_untracked());
            pressing.set(true);
        }
    };
    let drop_press = {
        let press = press.clone();
        move || {
            press.borrow_mut().take();
            if pressing.get_untracked() {
                pressing.set(false);
            }
        }
    };
    let on_move = {
        let press = press.clone();
        let drop_press = drop_press.clone();
        move |e: web_sys::PointerEvent| {
            let moved = press
                .borrow()
                .as_ref()
                .is_some_and(|(_, x, y)| (e.client_x() - x).pow(2) + (e.client_y() - y).pow(2) > HOLD_SLOP_PX * HOLD_SLOP_PX);
            if moved {
                drop_press();
            }
        }
    };
    let on_lift = {
        let drop_press = drop_press.clone();
        let press = press.clone();
        move |_: web_sys::PointerEvent| {
            let tapped = closing.replace(false) && press.borrow().is_some() && !HELD_PRESS.get();
            drop_press();
            if tapped {
                // The click this tap sends goes nowhere (not even to a link): it only closed the actions.
                HELD_PRESS.set(true);
                release();
            }
        }
    };
    let on_cancel = move |_: web_sys::PointerEvent| drop_press();
    // The touch screen's own long-press menu (Android's) gives way to the message's actions.
    let on_menu = move |e: web_sys::MouseEvent| {
        if press.borrow().is_some() || held.get_untracked() {
            e.prevent_default();
            if !held.get_untracked() {
                hold(store, key);
            }
        }
    };
    // A button used closes the actions a long press showed (Copy once its check has been seen).
    let on_tool_used = move |e: web_sys::MouseEvent| {
        let copying = e
            .target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
            .and_then(|el| el.closest("[data-copy]").ok().flatten())
            .is_some();
        if !copying {
            release();
        }
    };
    let attachments = untrack(|| crate::attachments::attachments_view(&initial, current, placed));
    let channel_id = initial.channel_id;
    // A comment on a line of a pull request's changes shows the lines it quotes, and leads to them.
    let quote = match &initial.anchor {
        Some(anchor) => {
            let pull_id = anchor.pull_id;
            let open: std::rc::Rc<dyn Fn()> = std::rc::Rc::new(move || {
                if crate::code::hosts_code(store) {
                    store.code_focus.set(Some(id));
                    // Where the thread covers the conversation (a phone, a narrow window), it makes way.
                    let narrow = web_sys::window()
                        .and_then(|w| w.match_media("(max-width: 1099px)").ok().flatten())
                        .is_some_and(|q| q.matches());
                    if narrow {
                        store.thread.close();
                    }
                }
                crate::code::open_code(store, crate::store::CodeView::Pull { id: pull_id }, None);
            });
            crate::review::quote(anchor, Some(open))
        }
        None => view! {},
    };
    // A pull request's card follows its pull request as it changes (reviewed, merged, closed).
    let pull = create_selector(move || current.with(|m| m.as_ref().and_then(|m| m.pull.clone())));
    // The card of what the agent asks follows the answer (approved, denied, expired).
    let permission = create_selector(move || current.with(|m| m.as_ref().and_then(|m| m.permission.clone())));
    let body_area = match push {
        Some(card) => card,
        None if initial.pull.is_some() => view! {
            (match pull.get_clone() {
                Some(pull) => crate::pulls::card(store, pull),
                None => view! {},
            })
        },
        None if initial.permission.is_some() => view! {
            (match permission.get_clone() {
                Some(request) => crate::approvals::card(store, request, author, channel_id),
                None => view! {},
            })
        },
        None => view! {
            (if editing.get() == Some(id) {
                // Written as a new message is, its files where they sit; what is typed is kept by the list (`Editing`).
                let files = current.with_untracked(|m| m.as_ref().map(|m| m.attachments.clone()).unwrap_or_default());
                let edit = crate::composer::edit_box(
                    store,
                    channel_id,
                    &draft.get_clone_untracked(),
                    &files,
                    move |body| draft.set(body),
                    save,
                    move || editing.set(None),
                );
                view! {
                    div(class="space-y-1/2") {
                        (edit)
                        div(class="flex flex-wrap items-center gap-1/2") {
                            button(r#type="button", class="btn btn-small", on:click=move |_| editing.set(None)) { (tr("Cancel")) }
                            p(class="hint edit-keys") { (tr("Enter saves, Escape cancels.")) }
                        }
                    }
                }
            } else {
                // The text and whether it was edited, as one block (none, for a message that is only its files).
                let edited = text.with(|t| t.as_ref().is_some_and(|t| t.1));
                let html = rendered.with(|(html, _)| html.clone());
                if html.is_empty() && !edited {
                    return view! {};
                }
                let body_view = if html.is_empty() {
                    view! {}
                } else if update {
                    let starter = trf("Started by {name}", &[("name", &name.get_clone_untracked())]);
                    view! {
                        div(class="push-card update-card") {
                            div(class="flex items-start gap-1/2 text-sm text-text") {
                                (icon("refresh-circle", "mt-1/4 h-4 w-4 flex-none opacity-70"))
                                div(class="message-body min-w-0 break-words leading-relaxed", dangerously_set_inner_html=html, on:click=crate::notes::follow_link)
                            }
                            p(class="pl-5 text-xs text-faint") { (starter) }
                        }
                    }
                } else {
                    let look = if by_polybius {
                        "message-body break-words text-sm leading-relaxed text-muted"
                    } else {
                        "message-body break-words text-[15px] leading-relaxed text-text"
                    };
                    view! { div(class=look, dangerously_set_inner_html=html, on:click=crate::notes::follow_link) }
                };
                let edited_view = if edited {
                    view! {
                        button(
                            r#type="button",
                            class="msg-edited text-xs text-faint transition-colors hover:text-muted",
                            title=move || edited_tip.get_clone(),
                            on:click=move |_| store.dialog.set(Some(Dialog::History(id))),
                        ) { (tr("(edited)")) }
                    }
                } else {
                    view! {}
                };
                view! { div(class="msg-text") { (body_view) (edited_view) } }
            })
        },
    };
    let lead = if with_header && polybius_speaks {
        view! {
            span(class="grid h-9 w-9 flex-none place-items-center rounded-full glass-chip", title="Polybius") {
                img(src="/icons/mark.svg", alt="", class="polybius-mark h-4 w-4")
            }
        }
    } else if with_header && let Some(via) = via {
        view! {
            span(class="via-face relative inline-flex flex-none") {
                (avatar(store, author, "h-9 w-9"))
                span(class="via-badge", aria-hidden="true") { (avatar(store, via.agent_id, "h-[18px] w-[18px]")) }
            }
        }
    } else if with_header {
        avatar(store, author, "h-9 w-9")
    } else {
        view! { span(class="block w-9 pt-1/3 text-center text-[10px] tabular-nums text-faint") { (time::clock(at)) } }
    };
    let header = if with_header && polybius_speaks {
        view! {
            p(class="flex items-baseline gap-1") {
                span(class="text-sm font-semibold text-muted") { "Polybius" }
                span(class="text-xs text-faint") { (time::clock(at)) }
            }
        }
    } else if with_header {
        view! {
            p(class="flex items-baseline gap-1") {
                // (The name and its role sit together as in the sidebar; the time keeps to the name's baseline.)
                span(class="inline-flex min-w-0 items-center gap-1/2") {
                    span(class="text-sm font-semibold text-text") { (name.get_clone()) }
                    (crate::parties::role_tag_in(store, author, Some(channel_id)))
                }
                (match via {
                    Some(via) => via_chip(store, via, author, mine),
                    None => view! {},
                })
                span(class="text-xs text-faint") { (time::clock(at)) }
            }
        }
    } else {
        view! {}
    };

    // (Its inset and the space between its blocks are the message's own: `.msg`, `.msg-blocks`; a message following
    // another in its group sits close to it, `.msg-follow`.)
    let base = match (with_header, via.is_some()) {
        (true, false) => "msg group mt-1",
        (true, true) => "msg msg-via group mt-1",
        (false, false) => "msg msg-follow group",
        (false, true) => "msg msg-via msg-follow group",
    };
    // Whether this message's top/bottom edges are plain text (or `(edited)`), so consecutive messages in a group
    // sit closer without CSS `:has()` rules walking every message's DOM on every view switch.
    let plain_msg = initial.anchor.is_none() && initial.push.is_none() && initial.pull.is_none() && initial.permission.is_none() && !update;
    let has_attachments_init = !initial.attachments.is_empty();
    let has_apart_attachments = create_selector(move || {
        has_attachments_init
            && current.with(|m| {
                m.as_ref().is_some_and(|m| {
                    placed.with(|p| m.attachments.iter().any(|a| !p.contains(&a.id)))
                })
            })
    });
    let has_receipts = mine.then(|| create_selector(move || receipts.with(|r| r.get(&id).is_some_and(|v| !v.is_empty()))));
    let plain_edges = create_selector(move || {
        if !plain_msg {
            return (false, false);
        }
        let edited = text.with(|t| t.as_ref().is_some_and(|t| t.1));
        rendered.with(|(html, _)| {
            if html.is_empty() {
                (edited, edited)
            } else {
                let (top, bottom) = plain_html_edges(html);
                (top, edited || bottom)
            }
        })
    });
    let is_followed = followed.map(|f| create_selector(move || f.with(|set| set.contains(&id))));
    let is_editing = create_selector(move || editing.get() == Some(id));
    let row_node = create_node_ref();
    // (While it is edited in place, its tools are put away: they would float over the box and its save button.)
    let class = move || {
        let editing_here = is_editing.get();
        let mut out = String::from(base);
        if editing_here {
            out.push_str(" msg-editing");
        } else if held.get() {
            out.push_str(" msg-held");
        } else if pressing.get() {
            out.push_str(" msg-pressing");
        }
        if !editing_here {
            let (top, bottom) = plain_edges.get();
            if !with_header && top {
                out.push_str(" msg-join-top");
            }
            if bottom
                && is_followed.is_some_and(|f| f.get())
                && !has_receipts.is_some_and(|r| r.get())
                && !has_apart_attachments.get()
                && (in_thread || replies.get() == 0)
                && thread_writers.with(Vec::is_empty)
            {
                out.push_str(" msg-join-bottom");
            }
        }
        // Keep `.lit` if `ui::light` added it imperatively to this row while its reactive classes update.
        if row_node
            .try_get()
            .and_then(|n| n.dyn_into::<web_sys::Element>().ok())
            .is_some_and(|el| el.class_list().contains("lit"))
        {
            out.push_str(" lit");
        }
        out
    };

    view! {
        div(
            r#ref=row_node,
            class=class,
            tabindex="-1",
            data-message=id.to_string(),
            on:pointerdown=on_press,
            on:pointermove=on_move,
            on:pointerup=on_lift,
            on:pointercancel=on_cancel,
            on:contextmenu=on_menu,
        ) {
            div(class="flex-none") { (lead) }
            div(class="msg-main") {
                (header)
                div(class="msg-blocks") {
                    (quote)
                    (body_area)
                    (attachments)
                    (if !in_thread && replies.get() > 0 {
                        let count = replies.get();
                        view! {
                            button(
                                r#type="button",
                                class=move || if new_replies.get() {
                                    "btn btn-small thread-count new -ml-1 self-start text-[var(--accent-strong)]"
                                } else {
                                    "btn btn-small thread-count -ml-1 self-start text-[var(--accent-strong)]"
                                },
                                on:click=move |_| store.open_thread(id),
                            ) {
                                (icon("chat-round-line", "h-4 w-4"))
                                (plural(count, "{n} reply", "{n} replies"))
                                span(class="thread-new", aria-hidden="true")
                            }
                        }
                    } else {
                        view! {}
                    })
                    Keyed(
                        list=thread_writers,
                        view=move |writer| crate::drafts::thread_preview(store, channel_id, id, writer),
                        key=|writer| *writer,
                    )
                }
            }
            // (Who read it sits on its corner, out of its blocks' flow: `.receipts`.)
            (read)
            div(class="msg-actions glass", on:click=on_tool_used) {
                (if in_thread { view! {} } else {
                    view! {
                        button(r#type="button", class="btn btn-icon btn-small", aria-label=tr("Reply in a thread"), title=tr("Reply in a thread"), on:click=move |_| store.open_thread(id)) {
                            (icon("reply", "h-4 w-4"))
                        }
                    }
                })
                (if copyable && text.with(|t| t.as_ref().is_some_and(|t| !t.0.trim().is_empty())) {
                    let said = move || if copied.get() { tr("Copied") } else { tr("Copy") };
                    view! {
                        button(r#type="button", class="btn btn-icon btn-small", aria-label=said, title=said, data-copy="", on:click=copy) {
                            (if copied.get() { icon("check-circle", "h-4 w-4") } else { icon("copy", "h-4 w-4") })
                        }
                    }
                } else {
                    view! {}
                })
                ({
                    let said = move || if linked.get() { tr("Link copied") } else { tr("Copy the link") };
                    view! {
                        button(r#type="button", class="btn btn-icon btn-small", aria-label=said, title=said, data-copy-link="", on:click=copy_link) {
                            (if linked.get() { icon("check-circle", "h-4 w-4") } else { icon("link-minimalistic-2", "h-4 w-4") })
                        }
                    }
                })
                (if editable {
                    view! {
                        button(r#type="button", class="btn btn-icon btn-small", aria-label=tr("Edit"), title=tr("Edit"), on:click=start_edit) {
                            (icon("pen", "h-4 w-4"))
                        }
                    }
                } else {
                    view! {}
                })
                (if may_delete {
                    view! {
                        button(r#type="button", class="btn btn-icon btn-small btn-danger", aria-label=tr("Delete"), title=tr("Delete"), on:click=delete) {
                            (icon("trash-bin-minimalistic", "h-4 w-4"))
                        }
                    }
                } else {
                    view! {}
                })
            }
        }
    }
}

/// Who wrote a message in its author's name, beside their name: the agent's name, "via" it, telling on hover who wrote
/// it for whom; for its author, it opens the conversation where they asked for it.
fn via_chip(store: Store, via: Via, author: Id, mine: bool) -> View {
    let agent = store.user(via.agent_id).map_or_else(|| tr("an agent").to_owned(), |u| u.display_name);
    let person = store.user(author).map_or_else(|| tr("Someone").to_owned(), |u| u.display_name);
    let said = trf("via {agent}", &[("agent", &agent)]);
    let tip = trf("Written by {agent} in {person}'s name, as {person} asked", &[("agent", &agent), ("person", &person)]);
    match via.asked_in.filter(|_| mine) {
        Some(place) => {
            let open = move |_| {
                store.open(place);
                if let Some(root) = via.asked_thread {
                    store.open_thread(root);
                }
            };
            let tip = trf("Written by {agent} in your name, as you asked. Open where you asked for it", &[("agent", &agent)]);
            let label = tip.clone();
            view! {
                button(r#type="button", class="via-chip", title=tip, aria-label=label, on:click=open) {
                    (icon("stars-minimalistic", "h-3 w-3"))
                    (said)
                }
            }
        }
        None => view! {
            span(class="via-chip", title=tip) {
                (icon("stars-minimalistic", "h-3 w-3"))
                (said)
            }
        },
    }
}

/// Messages laid out: a day pill at each new day, one header per group of messages from the same person.
#[derive(Clone, PartialEq)]
struct Row {
    message: Message,
    with_header: bool,
    day: Option<String>,
}

fn rows(messages: &[Message]) -> Vec<Row> {
    let mut rows = Vec::with_capacity(messages.len());
    let mut previous: Option<&Message> = None;
    for message in messages {
        let new_day = previous.is_none_or(|p| !time::same_day(p.created_at, message.created_at));
        // A commit notice heads a group of its own, apart from what its author says (it is posted as theirs), as does a
        // notice of Polybius's own, apart from what its agent says, and an update's, apart from what its starter says.
        let with_header = new_day
            || previous.is_none_or(|p| {
                p.author_id != message.author_id
                    || message.created_at - p.created_at > GROUP_MS
                    || p.push.is_some() != message.push.is_some()
                    || p.by_polybius != message.by_polybius
                    || p.is_update() != message.is_update()
                    || p.via.map(|v| v.agent_id) != message.via.map(|v| v.agent_id)
            });
        rows.push(Row { message: message.clone(), with_header, day: new_day.then(|| time::day(message.created_at)) });
        previous = Some(message);
    }
    rows
}

fn row_view(store: Store, row: Row, in_thread: bool, editing: Editing, receipts: Receipts, followed: Followed) -> View {
    // Built here, outside `view!`, so that nothing re-runs them: each part of the message updates itself.
    let divider = match row.day {
        Some(day) => view! { div(class="day-pill glass-chip") { (day) } },
        None => view! {},
    };
    let message = message_view(store, row.message, row.with_header, in_thread, editing, receipts, Some(followed));
    view! { (divider) (message) }
}

/// Scrolls the element to its end once the browser has laid out what was just added. The element is taken now, while
/// its view is alive: by the next frame the view may be gone, and its `NodeRef` with it.
fn scroll_to_end(node: NodeRef) {
    use wasm_bindgen::JsCast;
    let Some(element) = node.try_get().and_then(|n| n.dyn_into::<web_sys::Element>().ok()) else {
        return;
    };
    let callback = wasm_bindgen::closure::Closure::once_into_js(move || {
        element.set_scroll_top(element.scroll_height());
    });
    if let Some(window) = web_sys::window() {
        let _ = window.request_animation_frame(callback.unchecked_ref());
    }
}

/// A glide to a list's end: how quickly it closes in (the time, in milliseconds, for about two thirds of what is left),
/// and how long it goes on holding the end, at least and at most, as what is below still changes (the message box
/// shrinking back to one line, the message on its way becoming the message, a picture coming in).
const GLIDE_PACE_MS: f64 = 90.0;
const GLIDE_HOLD_MS: f64 = 900.0;
const GLIDE_MAX_MS: f64 = 2_000.0;

/// Where a glide stands `elapsed` milliseconds on, from `top`, towards `end`.
fn glide_step(top: f64, end: f64, elapsed: f64) -> f64 {
    let next = top + (end - top) * (1.0 - (-elapsed / GLIDE_PACE_MS).exp());
    if (end - next).abs() < 0.75 { end } else { next }
}

/// Whether the person took the list during a glide: it stands above where the glide left it, and not because its end
/// came up.
fn taken_by_hand(left_at: f64, now: f64, end: f64) -> bool {
    now < left_at - 2.0 && now < end - 1.0
}

/// A glide's next frame. It follows the list's end as that moves, until it has held it long enough, or the person takes
/// the list.
fn glide_frame(
    element: web_sys::HtmlElement,
    glide: String,
    reduce: bool,
    started: Option<f64>,
    last: f64,
    left_at: Option<f64>,
) {
    let callback = Closure::once_into_js(move |now: f64| {
        if element.get_attribute("data-gliding").as_deref() != Some(glide.as_str()) {
            return;
        }
        let started = started.unwrap_or(now);
        let end = f64::from(element.scroll_height() - element.client_height()).max(0.0);
        let top = js_sys::Reflect::get(&element, &JsValue::from_str("scrollTop")).ok().and_then(|t| t.as_f64()).unwrap_or(0.0);
        let by_hand = left_at.is_some_and(|at| taken_by_hand(at, top, end));
        let held = now - started >= GLIDE_HOLD_MS && (end - top).abs() < 1.0;
        if by_hand || held || now - started >= GLIDE_MAX_MS || !element.is_connected() {
            if !by_hand && (end - top).abs() >= 1.0 {
                element.set_scroll_top(element.scroll_height());
            }
            let _ = element.remove_attribute("data-gliding");
            return;
        }
        let next = if reduce { end } else { glide_step(top, end, (now - last).clamp(1.0, 64.0)) };
        if (next - top).abs() > 0.01 {
            let options = web_sys::ScrollToOptions::new();
            options.set_top(next);
            options.set_behavior(web_sys::ScrollBehavior::Instant);
            element.scroll_to_with_scroll_to_options(&options);
        }
        glide_frame(element, glide, reduce, Some(started), now, Some(next));
    });
    if let Some(window) = web_sys::window() {
        let _ = window.request_animation_frame(callback.unchecked_ref());
    }
}

/// Scrolls the element to its end smoothly, once the browser has laid out what was just added: one's own message just
/// sent glides into view right above the emptied message box, wherever the conversation stood, and stands there whole
/// however what is below it changes meanwhile. A finger or a wheel taking the list ends it.
fn glide_to_end(node: NodeRef) {
    thread_local!(static GLIDES: Cell<u32> = const { Cell::new(0) });
    let Some(element) = node.try_get().and_then(|n| n.dyn_into::<web_sys::HtmlElement>().ok()) else {
        return;
    };
    let reduce = crate::ui::reduced_motion();
    let glide = GLIDES.with(|g| {
        g.set(g.get().wrapping_add(1));
        g.get().to_string()
    });
    let _ = element.set_attribute("data-gliding", &glide);
    glide_frame(element, glide, reduce, None, 0.0, None);
}

/// How near its top, in heights of its own, a conversation loads the messages before the first shown: far enough
/// ahead that they are there before the person reaches them.
const OLDER_AHEAD_SCREENS: i32 = 2;

/// Loads older messages in the background as the person scrolls up towards them, and at once while those shown leave
/// little to scroll up through, with no button to press. What was in view stays in place as they come in above it (as
/// far from the list's end as it was), whether or not the browser keeps it there itself. Returns what the list calls as
/// it scrolls.
fn load_older_ahead(store: Store, list: NodeRef) -> impl Fn() + Copy + 'static {
    let element = move || list.try_get().and_then(|n| n.dyn_into::<web_sys::Element>().ok());
    // How far from its end the list stood when the page was asked for, and the first message shown then.
    let held = create_signal(None::<(i32, Timestamp)>);
    let ahead = move || {
        if !store.conversation.more_before.get_untracked() || store.conversation.loading_older.get_untracked() {
            return;
        }
        let first = store.conversation.messages.with_untracked(|m| m.first().map(|m| m.created_at));
        let (Some(element), Some(first)) = (element(), first) else {
            return;
        };
        if element.scroll_top() < element.client_height() * OLDER_AHEAD_SCREENS {
            held.set(Some((element.scroll_height() - element.scroll_top(), first)));
            store.load_older();
        }
    };
    create_effect(move || {
        let first = store.conversation.messages.with(|m| m.first().map(|m| m.created_at));
        let Some((from_end, first_before)) = held.get_untracked() else { return };
        if first.is_some_and(|f| f < first_before) {
            held.set(None);
            // Once the rows above are in the page (their effects ran with this change), before it is painted.
            if let Some(element) = element() {
                spawn_local(async move {
                    element.set_scroll_top(element.scroll_height() - from_end);
                });
            }
        }
    });
    create_effect(move || {
        store.current.track();
        held.set(None);
    });
    // Once a page is shown, at the opening as after one loaded: another, if the list still stands near its top.
    create_effect(move || {
        store.conversation.messages.with(Vec::len);
        store.conversation.more_before.track();
        store.conversation.loading_older.track();
        let alive = create_signal(());
        Timeout::new(200, move || {
            if alive.is_alive() {
                ahead();
            }
        })
        .forget();
    });
    ahead
}

/// Keeps the others' live drafts in a place in view as they grow, unless the person scrolled up to read.
fn follow_drafts(store: Store, channel_id: Id, thread_root: Option<Id>, list: NodeRef) {
    let size = create_selector(move || {
        store.shared_drafts.with(|all| {
            all.iter()
                .filter(|d| d.channel_id == channel_id && d.thread_root == thread_root)
                .map(|d| d.body.len() + d.attachments.len() * 1_000 + 1)
                .sum::<usize>()
        })
    });
    create_effect(move || {
        size.track();
        if at_end(list) {
            scroll_to_end(list);
        }
    });
}

/// One's message just sent glides into view on its way, as it does once it has come.
fn follow_sending(store: Store, place: crate::store::DraftKey, list: NodeRef) {
    let count = create_selector(move || crate::sending::count(store, place));
    let before = create_signal(0usize);
    create_effect(move || {
        let now = count.get();
        if now > before.get_untracked() {
            glide_to_end(list);
        }
        before.set(now);
    });
}

/// Whether the element is scrolled to (near) its end, so new messages should keep it there.
fn at_end(node: NodeRef) -> bool {
    use wasm_bindgen::JsCast;
    node.try_get()
        .and_then(|n| n.dyn_into::<web_sys::Element>().ok())
        .is_none_or(|e| e.scroll_height() - e.scroll_top() - e.client_height() < 160)
}

/// How near its end a list stands to count as read to its end, and kept there, as its room changes.
const HELD_END_PX: f64 = 2.0;

/// Where a list stands once its room for messages has changed, its bottom kept where it was: at its end if it was read
/// to its end; else moved by as much as the room's bottom moved (`before` and `after`: how far below the list's top the
/// room ends, its height less its bottom padding), so the message at its bottom edge stays in place. It moves from
/// where it last stood (`last`) if the browser has since pulled it back to its new end (a taller room leaves less to
/// scroll), else from where it stands (`now`); never past its ends (`end`: as far as it scrolls now).
fn held_scroll_top(at_end: bool, last: f64, now: f64, end: f64, before: f64, after: f64) -> f64 {
    if at_end {
        return end;
    }
    let pulled_back = (now - last).abs() > 1.0 && now >= end - 1.0;
    let from = if pulled_back { last } else { now };
    (from + before - after).clamp(0.0, end.max(0.0))
}

/// While Polybius's own keyboard slides in or out (`own-keyboard-moving` on the page's root, `public/prompt/keyboard.js`),
/// a list whose room changed glides to its new place with the keyboard and the message box rising onto it, rather than
/// jumping there: its rows start where they stood (`moved`: how far the list scrolled down, the rows up) and move on the
/// compositor alone, with the keyboard's time and curve (`--keyboard-slide`, `--keyboard-curve`), added to a glide
/// still under way (the keyboard turned back halfway). Only the rows in sight during the glide are moved (those within
/// the list's frame, widened by how far it moves): a long conversation's other rows cost nothing as the keyboard comes.
fn glide(list: &web_sys::HtmlElement, moved: f64) {
    let Some(window) = web_sys::window() else { return };
    let Some(root) = window.document().and_then(|d| d.document_element()) else { return };
    if moved.abs() < 1.0 || !root.class_list().contains("own-keyboard-moving") {
        return;
    }
    if crate::ui::reduced_motion() {
        return;
    }
    let style = window.get_computed_style(&root).ok().flatten();
    let token = |name: &str| style.as_ref().and_then(|s| s.get_property_value(name).ok()).unwrap_or_default();
    let Some(ms) = css_ms(&token("--keyboard-slide")).filter(|ms| *ms >= 1.0) else { return };
    let curve = token("--keyboard-curve");
    let curve = if curve.trim().is_empty() { "ease-out" } else { curve.trim() };
    let frames = serde_json::json!([{ "transform": format!("translateY({moved:.1}px)") }, { "transform": "none" }]);
    let options = serde_json::json!({ "duration": ms, "easing": curve, "composite": "add" });
    let (Ok(frames), Ok(options)) = (js_sys::JSON::parse(&frames.to_string()), js_sys::JSON::parse(&options.to_string()))
    else {
        return;
    };
    // From the bottom up (where one types), the rows in sight, until one ends above the frame.
    let frame = list.get_bounding_client_rect();
    let margin = moved.abs() + 64.0;
    let (top, bottom) = (frame.top() - margin, frame.bottom() + margin);
    let mut row = list.last_element_child();
    while let Some(element) = row {
        let rect = element.get_bounding_client_rect();
        if rect.bottom() < top {
            break;
        }
        if rect.top() <= bottom
            && let Ok(animate) = js_sys::Reflect::get(&element, &JsValue::from_str("animate"))
            && let Some(animate) = animate.dyn_ref::<js_sys::Function>()
        {
            let _ = animate.call2(&element, &frames, &options);
        }
        row = element.previous_element_sibling();
    }
}

/// A CSS time (`0.28s`, `280ms`) in milliseconds.
fn css_ms(value: &str) -> Option<f64> {
    let value = value.trim();
    match value.strip_suffix("ms") {
        Some(ms) => ms.trim().parse().ok(),
        None => value.strip_suffix('s')?.trim().parse::<f64>().ok().map(|s| s * 1000.0),
    }
}

/// Holds a message list's bottom where it was as its room changes (a phone's keyboard coming up or going down, the
/// window resized, the message box growing or shrinking by a line): a list read to its end stays at its end, its last
/// message in view above the message box, and one scrolled up keeps the message at its bottom edge in place, as native
/// apps do. A ResizeObserver runs once the page is laid out and before it is painted: the list shows at its new size
/// and at its new place in the same frame, with no jump between; as Polybius's own keyboard slides, it glides there with
/// it (`glide`).
fn hold_bottom(list: NodeRef) {
    struct Held {
        element: web_sys::HtmlElement,
        observer: web_sys::ResizeObserver,
        _resized: Closure<dyn FnMut(JsValue)>,
        scrolled: Closure<dyn FnMut(web_sys::Event)>,
    }
    /// How far below the list's top its room for messages ends (0 while it is not laid out).
    fn room(element: &web_sys::HtmlElement) -> f64 {
        let padding = web_sys::window()
            .and_then(|w| w.get_computed_style(element).ok().flatten())
            .and_then(|s| s.get_property_value("padding-bottom").ok())
            .and_then(|p| p.trim_end_matches("px").parse::<f64>().ok())
            .unwrap_or(0.0);
        (f64::from(element.client_height()) - padding).max(0.0)
    }
    fn end(element: &web_sys::HtmlElement) -> f64 {
        f64::from(element.scroll_height() - element.client_height()).max(0.0)
    }
    let held: Rc<RefCell<Option<Held>>> = Rc::default();
    on_mount({
        let held = held.clone();
        move || {
            let Some(element) = list.try_get().and_then(|n| n.dyn_into::<web_sys::HtmlElement>().ok()) else { return };
            // As last seen: the room's bottom, where the list stood, and whether it was read to its end.
            let last_room = Rc::new(Cell::new(room(&element)));
            let last_top = Rc::new(Cell::new(f64::from(element.scroll_top())));
            let was_at_end = Rc::new(Cell::new(end(&element) - f64::from(element.scroll_top()) <= HELD_END_PX));
            let scrolled = {
                let (element, last_top, was_at_end) = (element.clone(), last_top.clone(), was_at_end.clone());
                Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
                    let top = f64::from(element.scroll_top());
                    last_top.set(top);
                    was_at_end.set(end(&element) - top <= HELD_END_PX);
                })
            };
            let resized = {
                let element = element.clone();
                Closure::<dyn FnMut(JsValue)>::new(move |_| {
                    let (before, after) = (last_room.get(), room(&element));
                    last_room.set(after);
                    // (A glide to the end follows the end itself.)
                    if element.has_attribute("data-gliding") {
                        return;
                    }
                    // (Hidden, or shown again: nothing to hold.)
                    if before <= 0.0 || after <= 0.0 || (before - after).abs() < 0.5 {
                        return;
                    }
                    let now = f64::from(element.scroll_top());
                    // (Where it was last seen: the browser may have pulled it back already.)
                    let seen = last_top.get();
                    #[allow(clippy::cast_possible_truncation)]
                    let top = held_scroll_top(was_at_end.get(), seen, now, end(&element), before, after).round() as i32;
                    element.set_scroll_top(top);
                    last_top.set(f64::from(element.scroll_top()));
                    glide(&element, f64::from(element.scroll_top()) - seen);
                })
            };
            let _ = element.add_event_listener_with_callback("scroll", scrolled.as_ref().unchecked_ref());
            let Ok(observer) = web_sys::ResizeObserver::new(resized.as_ref().unchecked_ref()) else { return };
            observer.observe(&element);
            *held.borrow_mut() = Some(Held { element, observer, _resized: resized, scrolled });
        }
    });
    on_cleanup(move || {
        if let Some(held) = held.borrow_mut().take() {
            held.observer.disconnect();
            let _ = held.element.remove_event_listener_with_callback("scroll", held.scrolled.as_ref().unchecked_ref());
        }
    });
}

/// What the stage shows, chosen at the header's end in one toggle of icons (the settings' segmented control, of glass
/// over the conversation): a channel's chat, its repository (if it has one) and what is about it (its people, its
/// instructions, its settings for those who change them); a direct conversation's chat and its other party's profile
/// (one's own, in one's notes to self). Each icon is named for screen readers and in its tooltip.
fn stage_toggle(store: Store, panes: Vec<(Pane, &'static str, String)>, label: &'static str) -> View {
    if panes.len() < 2 {
        return view! {};
    }
    let segments = panes
        .into_iter()
        .map(|(pane, glyph, name)| {
            crate::ui::Segment::new(pane, icon(glyph, "h-5 w-5")).named(name.clone()).with_tip(name)
        })
        .collect();
    crate::ui::segmented(
        segments,
        move || Some(store.pane.get()),
        move |to: Pane| crate::ui::cross_fade(move || store.pane.set(to)),
        "segmented-glass segmented-icons shrink-0",
        label,
    )
}

/// The icon of what is about a channel (its people, its instructions, its settings): in its header's toggle, and on its
/// entry in the sidebar, where a party's has its profile's.
pub const ABOUT_ICON: &str = "info-circle";

/// How many of a channel's people its header shows pictures of; their number says how many it has.
const HEADER_FACES: usize = 3;

/// The people whose pictures a channel's header shows, from the left: its leads first (who run it), then the others,
/// each in the order they joined it (the server's order for `members`), three at most.
fn header_faces(members: &[Id], leads: &[Id]) -> Vec<Id> {
    let mut faces: Vec<Id> = members.iter().copied().filter(|m| leads.contains(m)).collect();
    faces.extend(members.iter().copied().filter(|m| !leads.contains(m)));
    faces.truncate(HEADER_FACES);
    faces
}

/// The conversation's header: not a floating pane, only its row over the top blur, through which the messages pass.
fn conversation_header(store: Store) -> View {
    let shown = create_selector(move || {
        store.current.get().and_then(|id| store.channel(id)).map(|c| {
            let other = (c.kind == ChannelKind::Direct).then(|| store.other_member(&c).or_else(|| store.me_id())).flatten();
            let code = c.kind == ChannelKind::Channel && c.repository.is_some();
            (
                c.id,
                c.kind,
                store.title(&c),
                c.topic.clone(),
                (c.picture, c.icon.clone()),
                code,
                c.members.clone(),
                other,
                c.leads.clone(),
            )
        })
    });
    view! {
        // (Its height is the stage's upper blur's too, whatever view shows: `--stage-head`, styles.css.)
        header(class="main-head absolute inset-x-0 top-0 z-30 pl-[var(--edge-left,var(--space))] pr-[var(--edge-right,var(--space))] pb-1/3", data-size-var="--header-height --stage-head", data-size-var-on=".main-area") {
            // (Its picture and name stand where the messages' do, below: the same inset from the column's edge, the same
            // gap; its last button as far in from the other edge.)
            div(class="mx-auto flex h-[var(--entry-height)] w-full max-w-[60rem] items-center gap-1 px-[var(--msg-inset)]") {
                (match shown.get_clone() {
                    Some((id, kind, title, topic, channel_icon, has_code, members, other, leads)) => {
                        let lead = match other {
                            Some(user) => crate::parties::face(store, user, "h-9 w-9 text-xs"),
                            None => channel_face(id, channel_icon.0, channel_icon.1, "h-9 w-9", "h-[18px] w-[18px]"),
                        };
                        // A direct conversation's other party, person or agent alike, shows as their entry in the sidebar does
                        // (`parties::party_lines`): their name, their role and tags, then what they are doing, else their handle
                        // and whether they are here.
                        let profile_of = other.filter(|u| !store.is_me(*u)).filter(|u| store.user(*u).is_some());
                        // Whose profile the header opens: the other party's, or one's own in one's notes to self.
                        let profile_target = other.filter(|u| store.user(*u).is_some());
                        let lines = match profile_of {
                            Some(user) => {
                                crate::parties::party_lines(
                                    store,
                                    user,
                                    crate::parties::clock(),
                                    crate::parties::Lines::Header,
                                    view! {},
                                )
                            }
                            None => {
                                let subtitle = match kind {
                                    ChannelKind::Direct => view! { p(class="truncate text-xs text-muted") { (tr("Notes to yourself")) } },
                                    _ if topic.is_empty() => view! {},
                                    _ => view! { p(class="truncate text-xs text-muted") { (topic) } },
                                };
                                let heading = title.clone();
                                view! {
                                    span(class="flex min-w-0 items-center gap-1/2") {
                                        h1(class="truncate text-[15px] font-semibold leading-tight tracking-tight") { (heading) }
                                    }
                                    (subtitle)
                                }
                            }
                        };
                        // The stage's toggle: a direct conversation's chat and its other party's profile (one's own,
                        // in one's notes to self); a channel's chat, its repository and what is about it.
                        let toggle = match (kind, profile_target) {
                            (ChannelKind::Direct, Some(user)) => {
                                let profile = if Some(user) == profile_of {
                                    trf("{name}'s profile", &[("name", &title)])
                                } else {
                                    tr("Your profile").to_owned()
                                };
                                stage_toggle(
                                    store,
                                    vec![(Pane::Chat, "chat-round-line", tr("Chat").to_owned()), (Pane::Profile, "user-circle", profile)],
                                    tr("What shows"),
                                )
                            }
                            (ChannelKind::Channel, _) => {
                                let mut panes = vec![(Pane::Chat, "chat-round-line", tr("Chat").to_owned())];
                                if has_code {
                                    panes.push((Pane::Folder, "folder-with-files", tr("Repo").to_owned()));
                                }
                                panes.push((Pane::Tasks, "checklist-minimalistic", tr("Tasks").to_owned()));
                                panes.push((Pane::Details, ABOUT_ICON, tr("About").to_owned()));
                                stage_toggle(store, panes, tr("What shows"))
                            }
                            _ => view! {},
                        };
                        let people = header_faces(&members, &leads);
                        // (Its number counts all of its people, those pictured included.)
                        let count = members.len();
                        view! {
                            (lead)
                            // A channel's name opens its settings; a direct conversation's, its other party's profile.
                            button(
                                r#type="button",
                                class="min-w-0 flex-1 rounded-full px-1/3 text-left",
                                disabled=kind == ChannelKind::Direct && profile_target.is_none(),
                                title=match (profile_of, profile_target) {
                                    (Some(_), _) => tr("Their profile"),
                                    (None, Some(_)) => tr("Your profile"),
                                    _ => "",
                                },
                                on:click=move |_| match profile_target {
                                    Some(_) => crate::ui::cross_fade(move || store.pane.set(Pane::Profile)),
                                    None => crate::channels::toggle_details(store, id),
                                },
                            ) { (lines) }
                            // From the header's end inwards: the stage's toggle, the call, then a channel's people,
                            // their pictures and their number, which open what is about it.
                            (if kind == ChannelKind::Channel {
                                let faces: Vec<View> = people
                                    .iter()
                                    .enumerate()
                                    .map(|(index, user)| {
                                        let user = *user;
                                        let style = if index == 0 { "" } else { "margin-right: -0.875rem" };
                                        view! { span(class="rounded-full ring-2 ring-[var(--glass-rim)]", style=style) { (avatar(store, user, "h-7 w-7")) } }
                                    })
                                    .collect();
                                view! {
                                    button(
                                        r#type="button",
                                        class="btn btn-glass h-10 shrink-0 gap-1/3 rounded-full pl-1 pr-1/2",
                                        aria-label=tr("The channel's people"),
                                        on:click=move |_| crate::channels::open_details(store, id),
                                    ) {
                                        // Read from the right: its first face at the pill's end, each next one to its left,
                                        // over half of the one before.
                                        span(class="pr-1/2 text-xs tabular-nums") { (count.to_string()) }
                                        span(class="flex flex-row-reverse") { (faces) }
                                    }
                                }
                            } else {
                                view! {}
                            })
                            // A call to its people: the other person, or the channel's (never in one's notes to self).
                            (if kind == ChannelKind::Channel || profile_of.is_some_and(|u| store.user(u).is_some_and(|u| !u.is_agent)) {
                                crate::calls::header_button(store, id, kind)
                            } else {
                                view! {}
                            })
                            // An agent's browser, left of the toggle, while it has tabs one may watch.
                            (match profile_of.filter(|u| store.user(*u).is_some_and(|u| u.is_agent)) {
                                Some(agent) => crate::browser_tabs::header_button(store, agent),
                                None => view! {},
                            })
                            (toggle)
                        }
                    }
                    None => view! { div(class="flex-1") },
                })
            }
        }
    }
}

#[component]
pub fn Conversation() -> View {
    let store = use_context::<Store>();
    let list = create_node_ref();
    let editing = Editing(create_signal(None::<Id>), create_signal(String::new()));
    let laid_out = create_memo(move || store.conversation.messages.with(|m| rows(m)));
    // Who has read one's messages here, outside threads; and the server hears how far the person reads.
    let receipts = create_memo(move || {
        let Some(me) = store.me_id() else { return HashMap::new() };
        let members = store.current.get().and_then(|id| store.channel(id)).map(|c| c.members).unwrap_or_default();
        let shown: Vec<(MessageAt, Id)> =
            store.conversation.messages.with(|m| m.iter().map(|m| (m.at(), m.author_id)).collect());
        store.reads.with(|marks| crate::reads::receipts(&shown, me, &members, marks, None))
    });
    crate::reads::follow(store);

    // Keep the newest message in view as messages arrive, unless the person scrolled up to read; one's own message
    // just sent always glides into view, right above the emptied message box.
    // Older messages loaded above leave it where it stands: only a new last message counts.
    let last_seen = create_signal((0usize, None::<Id>));
    create_effect(move || {
        let (count, last) = store.conversation.messages.with(|m| (m.len(), m.last().map(|m| m.id)));
        let (count_before, last_before) = last_seen.get_untracked();
        let grew_at_end = count > count_before && last != last_before;
        let opened = count_before == 0;
        last_seen.set((count, last));
        let mine = store.conversation.messages.with(|m| m.last().is_some_and(|m| store.is_me(m.author_id)));
        // (Shown from further back, around a message a link led to, it stays there; read on to newer ones as the
        // person scrolls down, it stays where they read.)
        let further_back = store.conversation.target.get_untracked().is_some() || store.conversation.more_after.get_untracked();
        let held = further_back || store.conversation.loading_newer.get_untracked();
        if store.conversation.to_end.get_untracked() && !store.conversation.more_after.get_untracked() {
            // (Back to the latest, asked for: they came in place of what showed further back.)
            store.conversation.to_end.set(false);
            scroll_to_end(list);
        } else if held {
            // Nothing moves.
        } else if opened {
            scroll_to_end(list);
        } else if grew_at_end && mine {
            glide_to_end(list);
        } else if grew_at_end && at_end(list) {
            scroll_to_end(list);
        }
    });
    create_effect(move || {
        store.current.track();
        last_seen.set((0, None));
    });

    // Rebuilt only when another conversation opens, never when the space changes (someone joins, a channel is
    // renamed), so the composer keeps what is being written. Its views (the messages, the files) are each made the
    // first time they show and then kept while the conversation stays open: switching hides one and shows the other at
    // once, each as it was left (scrolled, half written, a note open).
    let current = create_selector(move || store.current.get());
    let pane = create_selector(move || store.pane.get());
    // A conversation shown again (opened, or come back to from the settings, the server, the search, its files or a
    // profile, a recording going on meanwhile or not): its message box takes the focus, the caret after all it holds,
    // so Enter sends it. On a computer: on a touch screen it would bring the keyboard up each time.
    let shown = create_selector(move || {
        if store.screen.get() == Screen::Chat && pane.get() == Pane::Chat { current.get() } else { None }
    });
    create_effect(move || {
        if let Some(id) = shown.get()
            && !crate::ui::touch_only()
        {
            // (Once the views have swapped: the box was inert until then.)
            Timeout::new(0, move || crate::composer::focus_shown(store, id)).forget();
        }
    });
    let body = move || {
        let current = current.get();
        untrack(move || {
            let chat_made = create_signal(false);
            let folder_made = create_signal(false);
            let details_made = create_signal(false);
            create_effect(move || match pane.get() {
                Pane::Chat if !chat_made.get_untracked() => chat_made.set(true),
                Pane::Folder if !folder_made.get_untracked() => folder_made.set(true),
                Pane::Details if !details_made.get_untracked() => details_made.set(true),
                _ => {}
            });
            // The other party's profile (one's own in one's notes to self), made each time it shows: as the settings
            // show in the stage, scrolling under the header and its blur.
            let profile = move || {
                if pane.get() != Pane::Profile {
                    return view! {};
                }
                let Some(user) = current.and_then(|id| store.channel(id)).filter(|c| c.kind == ChannelKind::Direct).and_then(
                    |c| store.other_member(&c).or_else(|| store.me_id()),
                ) else {
                    return view! {};
                };
                untrack(|| {
                    view! {
                        div(
                            class="profile-stage glass-page absolute inset-0 overflow-y-auto overflow-x-hidden overscroll-contain pl-[var(--edge-left,var(--space))] pr-[var(--edge-right,var(--space))]",
                            style="padding-top: calc(var(--header-height, 64px) + var(--header-ramp)); padding-bottom: calc(var(--composer-height, 90px) + var(--composer-ramp));",
                        ) {
                            div(class="mx-auto w-full max-w-2xl") { (crate::profile::party_profile(store, user)) }
                        }
                    }
                })
            };
            // A channel's details and settings, made the first time they show and kept while the channel stays open,
            // as its chat and files are.
            let details = move || {
                if !details_made.get() {
                    return view! {};
                }
                let Some(id) = current.filter(|id| store.channel(*id).is_some_and(|c| c.kind == ChannelKind::Channel)) else {
                    return view! {};
                };
                untrack(|| {
                    view! {
                        div(
                            class="profile-stage details-stage glass-page absolute inset-0 overflow-y-auto overflow-x-hidden overscroll-contain pl-[var(--edge-left,var(--space))] pr-[var(--edge-right,var(--space))]",
                            style="padding-top: calc(var(--header-height, 64px) + var(--header-ramp)); padding-bottom: calc(var(--composer-height, 90px) + var(--composer-ramp));",
                        ) {
                            div(class="mx-auto w-full max-w-2xl") {
                                section(class="glass pane p-2") { (crate::channels::channel_settings(store, id)) }
                            }
                        }
                    }
                })
            };
            // A channel's tasks, made each time they show, in the stage as its details are.
            let tasks = move || {
                if pane.get() != Pane::Tasks {
                    return view! {};
                }
                let Some(id) = current.filter(|id| store.channel(*id).is_some_and(|c| c.kind == ChannelKind::Channel)) else {
                    return view! {};
                };
                untrack(|| {
                    view! {
                        div(
                            class="profile-stage tasks-stage glass-page absolute inset-0 overflow-y-auto overflow-x-hidden overscroll-contain pl-[var(--edge-left,var(--space))] pr-[var(--edge-right,var(--space))]",
                            style="padding-top: calc(var(--header-height, 64px) + var(--header-ramp)); padding-bottom: calc(var(--composer-height, 90px) + var(--composer-ramp));",
                        ) {
                            (crate::tasks::channel_pane(store, id))
                        }
                    }
                })
            };
            let chat = move || {
                if !chat_made.get() {
                    return view! {};
                }
                untrack(|| conversation_body(store, current, list, editing, laid_out, receipts))
            };
            let folder = move || {
                if !folder_made.get() || current.is_none() {
                    return view! {};
                }
                untrack(|| {
                    view! { div(class="absolute inset-x-0 bottom-0 top-[var(--header-height,64px)] flex") { crate::notes::Folder() } }
                })
            };
            view! {
                div(class=move || crate::ui::layer_class(pane.get() == Pane::Chat), "inert"=move || crate::ui::inert(pane.get() != Pane::Chat)) { (chat) }
                div(class=move || crate::ui::layer_class(pane.get() == Pane::Folder), "inert"=move || crate::ui::inert(pane.get() != Pane::Folder)) { (folder) }
                div(class=move || crate::ui::layer_class(pane.get() == Pane::Profile), "inert"=move || crate::ui::inert(pane.get() != Pane::Profile)) { (profile) }
                div(class=move || crate::ui::layer_class(pane.get() == Pane::Tasks), "inert"=move || crate::ui::inert(pane.get() != Pane::Tasks)) { (tasks) }
                div(class=move || crate::ui::layer_class(pane.get() == Pane::Details), "inert"=move || crate::ui::inert(pane.get() != Pane::Details)) { (details) }
            }
        })
    };

    // The agent of a direct conversation with one: its browser may float in the stage (`browser_tabs::stage_window`).
    let agent = create_selector(move || {
        store
            .current
            .get()
            .and_then(|id| store.channel(id))
            .filter(|c| c.kind == ChannelKind::Direct)
            .and_then(|c| store.other_member(&c))
            .filter(|u| store.user(*u).is_some_and(|u| u.is_agent))
    });
    let browser = move || match agent.get() {
        Some(agent) => untrack(|| crate::browser_tabs::stage_window(store, agent)),
        None => view! {},
    };

    view! {
        section(class="conversation-stage relative h-full min-w-0") {
            // (Messages, a profile and a channel's details scroll under the header and over the message box through
            // the stage's blurs, app.rs: the message box's height stays, from the chat, `data-size-var-on`. The
            // folder's panes have bars of their own, and the stage shows no blur over them.)
            // On a phone, where no button brings the sidebar in, a soft glow of the theme's accent at the screen's top,
            // above the header, says something is unread in another conversation: it fades in as the first such thing
            // comes, and is there already when one opens a conversation with something unread elsewhere (styles.css).
            div(class=move || if unread_elsewhere(store) { "unread-glow on" } else { "unread-glow" }, aria-hidden="true")
            (conversation_header(store))
            (body())
            (browser)
        }
    }
}

/// Whether something is unread in another conversation than the one open (the one open shows nothing in the sidebar).
fn unread_elsewhere(store: Store) -> bool {
    let open = store.current.get();
    store.unread.with(|u| u.iter().any(|id| Some(*id) != open))
}

fn conversation_body(
    store: Store,
    current: Option<Id>,
    list: NodeRef,
    editing: Editing,
    laid_out: ReadSignal<Vec<Row>>,
    receipts: Receipts,
) -> View {
    let Some(channel) = current.and_then(|id| store.channel(id)) else {
        return view! {
            div(class="grid h-full place-items-center p-3 text-center") {
                div(class="max-w-xs space-y-1") {
                    p(class="text-lg font-semibold tracking-tight") { (tr("Nothing open")) }
                    p(class="text-sm text-muted") { (tr("Pick a conversation in the menu, or start one.")) }
                }
            }
        };
    };
    // One's notes to self show as notes, not as a chat.
    if channel.kind == ChannelKind::Direct && store.other_member(&channel).is_none() {
        return crate::self_notes::notes(store, channel.id);
    }
    let placeholder = box_words(store, &channel);
    let hint = match channel.kind {
        ChannelKind::Channel => match store.agent_in(&channel) {
            Some(agent) => trf(
                "Say hello, or mention @{username} to ask {name}.",
                &[("username", &agent.username), ("name", &agent.display_name)],
            ),
            None => tr("Say hello.").to_owned(),
        },
        ChannelKind::Direct => match store.other_member(&channel).and_then(|id| store.user(id)) {
            Some(u) if u.is_agent => trf("Ask {name} anything: it answers every message here.", &[("name", &u.display_name)]),
            Some(u) => trf("This is the start of your conversation with {name}.", &[("name", &u.display_name)]),
            None => tr("Notes to yourself: only you see them.").to_owned(),
        },
    };
    let composer_view = composer(store, channel.id, None, placeholder);
    let channel_id = channel.id;
    let sending_view = crate::sending::bubbles(store, (channel_id, None));
    let drafts_view = crate::drafts::live_bubbles(store, channel_id, None);
    follow_drafts(store, channel_id, None, list);
    follow_sending(store, (channel_id, None), list);
    hold_bottom(list);
    let older_ahead = load_older_ahead(store, list);
    let newer_ahead = load_newer_ahead(store, list);
    // (At once: a conversation loads more as it moves, which a glide through it would set off.)
    let scroll = web_sys::ScrollBehavior::Auto;
    crate::ui::light_up(store.conversation.target, list, "data-message", Id::to_string, |_| true, None, scroll);
    let away = create_signal(false);
    // (Set only when it changes: a scroll otherwise changes nothing of the page.)
    let note_away = move || {
        let now = far_from_end(list) || store.conversation.more_after.get_untracked();
        if away.get_untracked() != now {
            away.set(now);
        }
    };
    create_effect(move || {
        store.conversation.more_after.track();
        note_away();
    });
    // Back from the files or the code, the conversation opens at its latest message, as it does at first (unless a
    // link to a message led here: it shows that message).
    let mounted = create_signal(());
    let at_latest = move || store.conversation.target.get_untracked().is_none() && !store.conversation.more_after.get_untracked();
    on_mount(move || {
        if at_latest() {
            scroll_to_end(list);
        }
        // Again once cards, pictures and the composer's height have settled (if the view is still there).
        gloo_timers::callback::Timeout::new(160, move || {
            if mounted.is_alive() && at_latest() {
                scroll_to_end(list);
            }
        })
        .forget();
    });
    let to_latest = move |_| {
        if store.conversation.more_after.get_untracked() {
            store.back_to_latest();
        } else {
            glide_to_end(list);
        }
    };
    let followed = create_memo(move || laid_out.with(|rows| followed_ids(rows)));
    view! {
        div(
            r#ref=list,
            class="absolute inset-0 overflow-y-auto overflow-x-hidden overscroll-contain pl-[var(--edge-left,var(--space))] pr-[var(--edge-right,var(--space))]",
            style="padding-top: calc(var(--header-height, 64px) + var(--header-ramp)); padding-bottom: calc(var(--composer-height, 90px) + var(--composer-ramp) + var(--keyboard-lift, 0px));",
            on:scroll=move |_| {
                older_ahead();
                newer_ahead();
                note_away();
            },
        ) {
            div(class="mx-auto w-full max-w-[60rem]") {
                (if laid_out.with(Vec::is_empty) {
                    let hint = hint.clone();
                    view! {
                        div(class="grid min-h-[40vh] place-items-center text-center") {
                            div(class="space-y-1/3") {
                                p(class="text-base font-semibold tracking-tight") { (tr("No messages yet")) }
                                p(class="text-sm text-muted") { (hint) }
                            }
                        }
                    }
                } else {
                    view! {}
                })
                Keyed(
                    list=laid_out,
                    view=move |row| row_view(store, row, false, editing, receipts, followed),
                    key=|row| (row.message.id, row.with_header, row.day.clone()),
                )
                (sending_view)
                (drafts_view)
            }
        }
        (back_to_latest(store, (channel_id, None), away, to_latest))
        (composer_view)
    }
}

/// How many screens from the end of a list it must be scrolled up for the way back to its latest to show.
const AWAY_SCREENS: i32 = 1;

/// Whether a list is scrolled up from its end by more than a screen.
fn far_from_end(node: NodeRef) -> bool {
    node.try_get().and_then(|n| n.dyn_into::<web_sys::Element>().ok()).is_some_and(|e| {
        e.scroll_height() - e.scroll_top() - e.client_height() > e.client_height() * AWAY_SCREENS
    })
}

/// The way back to a conversation's latest messages: a button of glass at the stage's left, in the column of the
/// messages' pictures, just above the message box, while the person reads more than a screen up (or a link led to a
/// message further back); a press brings the latest back, gliding there.
/// (Above the box's suggested words while they show, never under them: `key`, the box's.)
fn back_to_latest(store: Store, key: crate::store::DraftKey, away: Signal<bool>, to_latest: impl Fn(web_sys::MouseEvent) + 'static) -> View {
    let class = move || {
        let shown = if away.get() { " shown" } else { "" };
        let pills = if store.pills_in.get() == Some(key) { " over-pills" } else { "" };
        format!("to-latest{shown}{pills}")
    };
    view! {
        div(class=class, aria-hidden=move || (!away.get()).to_string()) {
            div(class="mx-auto w-full max-w-[60rem]") {
                button(
                    r#type="button",
                    class="btn btn-icon btn-glass h-9 w-9",
                    title=tr("Back to the latest"),
                    aria-label=tr("Back to the latest"),
                    tabindex=move || if away.get() { "0" } else { "-1" },
                    on:click=to_latest,
                ) {
                    (icon("double-alt-arrow-down", "h-5 w-5"))
                }
            }
        }
    }
}

/// How many screens from its end a list shown from further back loads its next messages.
const NEWER_AHEAD_SCREENS: i32 = 2;

/// Loads the next messages, when a conversation is shown from further back (a link to a message followed), as the
/// person scrolls down towards them. What is in view stays in place: they come in below it.
fn load_newer_ahead(store: Store, list: NodeRef) -> impl Fn() + Copy + 'static {
    move || {
        if !store.conversation.more_after.get_untracked() || store.conversation.loading_newer.get_untracked() {
            return;
        }
        let Some(e) = list.try_get().and_then(|n| n.dyn_into::<web_sys::Element>().ok()) else { return };
        if e.scroll_height() - e.scroll_top() - e.client_height() < e.client_height() * NEWER_AHEAD_SCREENS {
            store.load_newer();
        }
    }
}

#[component]
pub fn ThreadPanel() -> View {
    let store = use_context::<Store>();
    let editing = Editing(create_signal(None::<Id>), create_signal(String::new()));
    let list = create_node_ref();
    let scroll = web_sys::ScrollBehavior::Smooth;
    crate::ui::light_up(store.thread.target, list, "data-message", Id::to_string, |_| true, None, scroll);
    // The replies, and who has read one's messages in the thread (its first message and its replies), by the thread's
    // marks. Kept as they were once the thread closes, while its pane goes.
    let replies = create_signal(Vec::<Row>::new());
    create_effect(move || {
        // (The thread's messages, its first one aside: that one shows above them.)
        if let Some(laid) = store.thread.messages.with(|m| m.split_first().map(|(_, replies)| rows(replies))) {
            replies.set(laid);
        }
    });
    let read_marks = create_signal(HashMap::new());
    let receipts: Receipts = *read_marks;
    create_effect(move || {
        let Some(me) = store.me_id() else { return };
        let shown: Vec<(MessageAt, Id)> = store.thread.messages.with(|m| m.iter().map(|m| (m.at(), m.author_id)).collect());
        // (Its first message names the thread, and says its conversation.)
        if let Some(place) = store.thread.messages.with(|m| m.first().map(Message::place)) {
            let members = store.channel(place.0).map(|c| c.members).unwrap_or_default();
            let read = store.reads.with(|marks| crate::reads::receipts(&shown, me, &members, marks, Some(shown[0].0.id)));
            read_marks.set(read);
        }
    });
    let last_replies = create_signal(0usize);
    create_effect(move || {
        let (count, mine) = replies.with(|r| (r.len(), r.last().is_some_and(|row| store.is_me(row.message.author_id))));
        let grew = count > last_replies.get_untracked();
        last_replies.set(count);
        if grew && mine {
            glide_to_end(list);
        } else if at_end(list) {
            scroll_to_end(list);
        }
    });

    // A selector, not a memo: it notifies only when another thread opens, not on every reply.
    let root_id = create_selector(move || {
        if store.pane.get() == Pane::Chat && store.screen.get() == Screen::Chat {
            store.thread.root.get()
        } else {
            None
        }
    });
    let reply_count = create_selector(move || replies.with(Vec::len));
    // A thread closed stays a moment, its pane going as it came.
    let (open_root, leaving) = crate::ui::linger(move || root_id.get(), crate::ui::LEAVING_MS);
    let shown_root = create_selector(move || open_root.get());

    // Rebuilt only when another thread opens, so the composer keeps what is being written as replies arrive.
    let panel = move || {
        let Some(root_id) = shown_root.get() else {
            return view! {};
        };
        let Some(root) = store.thread.messages.with_untracked(|m| m.first().cloned()) else {
            return view! {};
        };
        let channel_id = root.channel_id;
        untrack(move || {
            let place = store.channel(channel_id).map(|c| store.title(&c)).unwrap_or_default();
            let followed = create_memo(move || replies.with(|rows| followed_ids(rows)));
            let root_view = message_view(store, root.clone(), true, true, editing, receipts, None);
            let composer_view = composer(store, channel_id, Some(root_id), thread_box_words());
            let sending_view = crate::sending::bubbles(store, (channel_id, Some(root_id)));
            let drafts_view = crate::drafts::live_bubbles(store, channel_id, Some(root_id));
            follow_drafts(store, channel_id, Some(root_id), list);
            follow_sending(store, (channel_id, Some(root_id)), list);
            hold_bottom(list);
            view! {
                aside(class=move || if leaving.get() { "thread-pane glass pane layered leaving" } else { "thread-pane glass pane layered" }) {
                    // The replies scroll under the header, through its blur, and under the composer, through its own.
                    div(class="pane-bar top pane-head flex items-center gap-1 px-2 pb-1", data-size-var="--bar-top") {
                        div(class="min-w-0 flex-1 pl-1/3") {
                            h2(class="text-[15px] font-semibold tracking-tight") { (tr("Thread")) }
                            p(class="truncate text-xs text-muted") { (place) }
                        }
                        button(
                            r#type="button",
                            class="btn btn-icon btn-small",
                            aria-label=tr("Close the thread"),
                            on:click=move |_| store.thread.close(),
                        ) { (icon("close-circle", "h-5 w-5")) }
                    }
                    div(class="pane-blur upper", data-blur="to top", aria-hidden="true")
                    div(class="absolute inset-0") {
                        div(
                            r#ref=list,
                            class="under-bars from-top absolute inset-0 overflow-y-auto overflow-x-hidden overscroll-contain px-1/2",
                            data-scroll-edges="fade",
                            style="padding-bottom: calc(var(--composer-height, 90px) + var(--composer-ramp) + var(--keyboard-lift, 0px));",
                        ) {
                            (root_view)
                            div(class="day-pill glass-chip") {
                                (match reply_count.get() {
                                    0 => tr("No replies yet").to_string(),
                                    n => plural(n, "{n} reply", "{n} replies"),
                                })
                            }
                            Keyed(
                                list=replies,
                                view=move |row| row_view(store, Row { day: None, ..row }, true, editing, receipts, followed),
                                key=|row| (row.message.id, row.with_header),
                            )
                            (sending_view)
                            (drafts_view)
                        }
                        div(class="menu-blur lower", data-blur="to bottom", aria-hidden="true")
                        (composer_view)
                    }
                }
            }
        })
    };
    view! { (panel()) }
}

/// What the message box says while it is empty, in each kind of place: a channel ("Write in Engine…"), a direct
/// conversation ("Message Ada…"), a thread (`thread_box_words`). Its words are here alone, so a change is one line.
pub fn box_words(store: Store, channel: &Channel) -> String {
    match channel.kind {
        ChannelKind::Channel => trf("Write in {channel}…", &[("channel", &channel.shown_name())]),
        ChannelKind::Direct => trf("Message {name}…", &[("name", &store.title(channel))]),
    }
}

/// What a thread's message box says while it is empty (see `box_words`).
pub fn thread_box_words() -> String {
    tr("Reply in the thread…").to_owned()
}

#[cfg(test)]
mod tests {
    use super::{glide_step, taken_by_hand};

    /// One's message stood partly under the blur when what is below it changed during its glide: the glide reaches the
    /// end wherever that has moved to.
    #[test]
    fn a_glide_reaches_the_end_as_it_moves() {
        let (mut top, mut end) = (0.0, 600.0);
        for frame in 0..200 {
            // (The message box shrinks back to one line: the end comes up, then a picture pushes it down.)
            if frame == 10 {
                end = 520.0;
            }
            if frame == 30 {
                end = 700.0;
            }
            top = glide_step(top, end, 16.0);
        }
        assert_eq!(top, 700.0);
        assert!(glide_step(0.0, 600.0, 16.0) < 120.0, "it starts gently");
    }

    #[test]
    fn a_finger_ends_a_glide_but_the_end_coming_up_does_not() {
        assert!(taken_by_hand(500.0, 440.0, 700.0), "the person pulled it up");
        assert!(!taken_by_hand(500.0, 498.5, 700.0), "a rounding");
        assert!(!taken_by_hand(500.0, 420.0, 420.0), "the list got shorter: it stands at its new end");
    }

    use super::*;
    use polybius_protocol::testing::{c, u};

    #[test]
    fn a_channels_header_shows_its_leads_then_who_joined_first() {
        // Joined in this order: Bo, Claude, Ada (5), Cy, Di.
        let members = [2, 4, 5, 3, 6].map(u);
        assert_eq!(header_faces(&members, &[u(5)]), [5, 2, 4].map(u));
        assert_eq!(header_faces(&members[..2], &[u(5)]), [2, 4].map(u), "a lead no longer in it is not shown");
        assert_eq!(header_faces(&members, &[]), [2, 4, 5].map(u));
        assert_eq!(header_faces(&members, &[4, 5].map(u)), [4, 5, 2].map(u), "its leads first, as they joined");
        assert_eq!(header_faces(&[u(5)], &[u(5)]), [u(5)]);
        assert!(header_faces(&[], &[u(5)]).is_empty());
    }

    /// A conversation once numbered `n`, with the parties once numbered `members`.
    fn place(n: i64, kind: &str, members: &[i64]) -> Channel {
        let members: Vec<Id> = members.iter().copied().map(u).collect();
        serde_json::from_value(serde_json::json!({
            "id": c(n), "kind": kind, "name": format!("place-{n}"), "topic": "", "members": members, "created_by": u(1),
        }))
        .unwrap()
    }

    #[test]
    fn the_channels_title_counts_the_channels_the_person_sees() {
        // What the server sends a person: the channels they are in, and their direct conversations.
        let places =
            [place(7, "channel", &[1, 2]), place(8, "direct", &[1, 2]), place(9, "channel", &[1]), place(10, "direct", &[1])];
        assert_eq!(listed_channels(&places), [c(7), c(9)]);
        // Someone in only the first of the two channels is sent only it, and sees one.
        assert_eq!(listed_channels(&places[..2]).len(), 1);
        assert!(listed_channels(&[place(8, "direct", &[1, 2])]).is_empty());
    }

    #[test]
    fn a_list_read_to_its_end_stays_there_as_the_keyboard_comes_and_goes() {
        // 2,000 px of messages in a room of 700 (end 1,300); the keyboard takes 300: the room ends at 400, the end at 1,600.
        assert_eq!(held_scroll_top(true, 1_300.0, 1_300.0, 1_600.0, 700.0, 400.0), 1_600.0);
        // It goes: the browser has already pulled the list back to the new end.
        assert_eq!(held_scroll_top(true, 1_600.0, 1_300.0, 1_300.0, 400.0, 700.0), 1_300.0);
    }

    #[test]
    fn the_keyboard_s_time_is_read_as_css_writes_it() {
        assert_eq!(css_ms("0.28s"), Some(280.0));
        assert_eq!(css_ms(" 280ms "), Some(280.0));
        assert_eq!(css_ms("0.01ms"), Some(0.01));
        assert_eq!(css_ms(""), None);
        assert_eq!(css_ms("fast"), None);
    }

    #[test]
    fn a_list_scrolled_up_keeps_the_message_at_its_bottom_in_place() {
        // Read up at 500: the room shrinks by 300, the list moves down as much.
        assert_eq!(held_scroll_top(false, 500.0, 500.0, 1_600.0, 700.0, 400.0), 800.0);
        // And back as the room grows again.
        assert_eq!(held_scroll_top(false, 800.0, 800.0, 1_300.0, 400.0, 700.0), 500.0);
        // Near the end, the browser pulled it back to its new end (1,500 → 1,300) before this: it moves from where it
        // stood, not twice.
        assert_eq!(held_scroll_top(false, 1_500.0, 1_300.0, 1_300.0, 400.0, 700.0), 1_200.0);
        // Never past its ends.
        assert_eq!(held_scroll_top(false, 100.0, 100.0, 1_300.0, 400.0, 700.0), 0.0);
        assert_eq!(held_scroll_top(false, 1_200.0, 1_200.0, 1_250.0, 700.0, 500.0), 1_250.0);
    }

    #[test]
    fn plain_html_edges_match_tight_message_joining() {
        assert_eq!(plain_html_edges("<p>Hello</p>"), (true, true));
        assert_eq!(plain_html_edges("<ul><li>a</li><li>b</li></ul>"), (true, true));
        assert_eq!(plain_html_edges("<h2>Title</h2><p>Body</p>"), (true, true));
        assert_eq!(plain_html_edges("<pre><code>fn main() {}</code></pre>"), (false, false));
        assert_eq!(plain_html_edges("<p>Lead</p><blockquote><p>Quote</p></blockquote>"), (true, false));
        assert_eq!(plain_html_edges("<blockquote><p>Quote</p></blockquote><p>Tail</p>"), (false, true));
        assert_eq!(plain_html_edges("<p><img src=\"/x.png\" alt=\"\"></p>"), (false, false));
        assert_eq!(plain_html_edges("<p><span class=\"file-chip\">a</span></p><p>after</p>"), (false, true));
        assert_eq!(plain_html_edges("<p>before</p><p><span class=\"doc-chip\">doc</span></p>"), (true, false));
        assert_eq!(plain_html_edges("<p>mentions file-chip in prose</p>"), (true, true));
        assert_eq!(plain_html_edges(""), (false, false));
    }
}
