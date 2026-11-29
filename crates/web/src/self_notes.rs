//! One's notes to self (one's direct conversation with oneself) shown as notes rather than as a chat: a grid of note
//! cards, the latest changed first, each with its title, the start of its text fading under a blur, and the day it was
//! written or last changed, with a menu (copy, delete); a pill at the bottom writes a new one. A card opens its note
//! in the same pane: its title and its text, each written in place, and voice recordings added to it (and its voice
//! recordings and files deleted from it).
//!
//! A note is a message of that conversation, so its edits, its read marks and the rest work as for any message: its
//! title is its first line when that line is a level-one Markdown heading (`# Groceries`), the rest is its text (a note
//! without such a line has no title). It saves itself through the messages' own API, a short pause after the last key,
//! when the page is hidden and when the note is left, and never more often; what is typed is kept on this device until
//! the server has it (a reload sends it then). A note left with nothing in it is deleted. Replies (threads) are not
//! shown here. Other conversations do not change.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use gloo_timers::callback::Timeout;
use polybius_protocol::{
    Attachment, AttachmentKind, EditMessage, Id, Message, NewMessage, Timestamp,
    marks::{self, Part},
};
use serde::{Deserialize, Serialize};
use sycamore::prelude::*;
use wasm_bindgen::{JsCast, closure::Closure};
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    attachments::Recorder,
    i18n::{tr, trf},
    menu::Choice,
    store::{DraftKey, Store},
    time,
    ui::icon,
};

/// How long typing pauses before a note saves itself, in milliseconds.
const PAUSE_MS: u32 = 2_000;
/// How many characters of a note its card holds (more than a tile shows: the rest is cut by its blur).
const CARD_CHARS: usize = 600;
/// How near the grid's end (in pixels) older notes start loading.
const NEAR_END_PX: i32 = 600;

/// A note asked for from the sidebar's list of notes ("barre-icones" preview): one of them, or a new one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteWanted {
    Note(Id),
    New,
}

/// What the pane shows over the grid: a note open, or a new one (each new one its own, by number).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Opened {
    Note(Id),
    New(u32),
}

/// A note's title and text, read from its message's text: the title is its first line when that line is a level-one
/// heading (`# Title`, none if the heading is empty), the text what follows (its blank lines after the title left
/// out). Without such a line, the whole is its text.
pub fn parse_note(body: &str) -> (Option<String>, String) {
    let (first, rest) = body.split_once('\n').unwrap_or((body, ""));
    let first = first.trim_end_matches('\r');
    // (A heading may stand up to three spaces in.)
    let indent = first.len() - first.trim_start_matches(' ').len();
    let heading = &first[indent..];
    let is_title = indent <= 3 && (heading == "#" || heading.starts_with("# ") || heading.starts_with("#\t"));
    if !is_title {
        return (None, body.to_owned());
    }
    let title = heading[1..].trim();
    // A closing sequence of #s, after a space, is no part of the title.
    let title = match title.trim_end_matches('#') {
        cut if cut.len() < title.len() && (cut.is_empty() || cut.ends_with([' ', '\t'])) => cut.trim_end(),
        _ => title,
    };
    let text = rest.trim_start_matches(['\n', '\r']).to_owned();
    ((!title.is_empty()).then(|| title.to_owned()), text)
}

/// The message's text a note's title and text make: the title as a level-one heading on the first line, a blank line,
/// then the text; the text alone without a title, the heading alone without a text.
pub fn compose_note(title: &str, text: &str) -> String {
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let text = text.trim_end();
    let text = text.trim_start_matches(['\n', '\r']);
    match (title.is_empty(), text.trim().is_empty()) {
        (true, true) => String::new(),
        (true, false) => text.to_owned(),
        (false, true) => format!("# {title}"),
        (false, false) => format!("# {title}\n\n{text}"),
    }
}

/// A note's text as its editor and its card show it: without the marks of the files placed in it (they show after
/// it).
pub fn without_marks(text: &str) -> String {
    marks::parts(text)
        .into_iter()
        .filter_map(|part| match part {
            Part::Text(words) => Some(words),
            Part::File(_) => None,
        })
        .collect()
}

/// When a note last changed: its last edit, else when it was written.
fn changed_at(message: &Message) -> Timestamp {
    message.edited_at.unwrap_or(message.created_at)
}

/// Whether a message of one's notes to self is a note: one's own words (not a record or a notice, which do not belong
/// there and cannot be edited).
fn is_note(message: &Message, me: Id) -> bool {
    message.author_id == me
        && message.thread_root.is_none()
        && message.push.is_none()
        && message.pull.is_none()
        && message.permission.is_none()
        && message.notice.is_none()
        && !message.by_polybius
}

/// The notes among the messages loaded, the latest changed first.
pub fn note_order(messages: &[Message], me: Id) -> Vec<Id> {
    let mut notes: Vec<(Timestamp, Id)> = messages.iter().filter(|m| is_note(m, me)).map(|m| (changed_at(m), m.id)).collect();
    notes.sort_unstable_by(|a, b| b.cmp(a));
    notes.into_iter().map(|(_, id)| id).collect()
}

/// What a note's card shows: its title, the start of its text, when it last changed, and its voice recordings and
/// other files.
#[derive(Clone, Debug, PartialEq)]
struct Preview {
    title: Option<String>,
    text: String,
    at: Timestamp,
    /// Each voice recording's length.
    voices: Vec<Option<i64>>,
    files: Vec<String>,
}

impl Preview {
    fn of(message: &Message) -> Self {
        let (title, text) = parse_note(&message.body);
        let mut text: String = crate::rich::plain(&without_marks(&text)).trim().chars().take(CARD_CHARS).collect();
        // A note that is only its voice shows what it says, once it is written out.
        if text.is_empty()
            && let Some(said) =
                message.attachments.iter().find_map(|a| a.transcript.as_deref().filter(|t| !t.trim().is_empty()))
        {
            text = said.trim().chars().take(CARD_CHARS).collect();
        }
        let voices = message.attachments.iter().filter(|a| a.kind == AttachmentKind::Voice).map(|a| a.duration_ms).collect();
        let files = message.attachments.iter().filter(|a| a.kind != AttachmentKind::Voice).map(|a| a.name.clone()).collect();
        Self { title, text, at: changed_at(message), voices, files }
    }

    /// What names the card for a screen reader: its title, else the start of its text.
    fn name(&self) -> String {
        match &self.title {
            Some(title) => title.clone(),
            None if !self.text.is_empty() => self.text.chars().take(80).collect(),
            None if !self.voices.is_empty() => tr("Voice note").to_owned(),
            None => tr("Note").to_owned(),
        }
    }
}

/// A length of time as a voice player shows it: `0:42`, `12:05`.
fn length_text(ms: i64) -> String {
    let seconds = ms.max(0) / 1_000;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// One's notes to self, in the conversation's pane in place of its messages.
pub fn notes(store: Store, channel_id: Id) -> View {
    let open = create_signal(None::<Opened>);
    // The folders, and the one shown (none: the quick notes, in no folder).
    let folders = create_signal(crate::note_folders::read(store));
    let shelf = create_signal(None::<String>);
    let next_new = create_signal(0u32);
    // What was being written when the page last went (a note not yet saved), and what the message box held here
    // before notes were shown so (a voice recording left behind by a reload lands there too), become notes.
    send_backup(store, channel_id);
    adopt_draft(store, channel_id);
    let new_note = move || {
        let n = next_new.get_untracked().wrapping_add(1);
        next_new.set(n);
        crate::ui::cross_fade(move || open.set(Some(Opened::New(n))));
    };
    // A note asked for from the sidebar opens once its message is here (a new one at once).
    create_effect(move || {
        let Some(wanted) = store.note_wanted.get() else { return };
        let ready = match wanted {
            NoteWanted::New => true,
            NoteWanted::Note(id) => store.conversation.messages.with(|all| all.iter().any(|m| m.id == id)),
        };
        if !ready {
            return;
        }
        untrack(|| {
            store.note_wanted.set(None);
            // (The sidebar lists the quick notes: what it asks for is one of them, or a new one.)
            shelf.set(None);
            match wanted {
                NoteWanted::Note(id) => open.set(Some(Opened::Note(id))),
                NoteWanted::New => {
                    let n = next_new.get().wrapping_add(1);
                    next_new.set(n);
                    open.set(Some(Opened::New(n)));
                }
            }
        });
    });
    let grid_shown = move || open.with(Option::is_none);
    let grid_view = grid(store, open, new_note, folders, shelf);
    let opened_view = move || match open.get() {
        Some(opened) => untrack(|| editor(store, channel_id, opened, open, shelf.get_clone(), folders)),
        None => view! {},
    };
    view! {
        div(class=move || crate::ui::layer_class(grid_shown()), "inert"=move || crate::ui::inert(!grid_shown())) {
            (grid_view)
        }
        (opened_view)
    }
}

/// The sidebar's list of one's notes to self ("barre-icones" preview: the channels and the parties are in the rail at
/// the conversation's edge): a heading with a + for a new note, then each note, the latest changed first, its title
/// (else the start of its text) and the day it last changed. A tap opens it in the notes' pane.
pub fn sidebar_notes(store: Store) -> View {
    let me = store.me_id();
    let notes_id = create_selector(move || crate::parties::direct_with(store, me));
    // The notes as last fetched, while another conversation is open (the notes' own pane has them live).
    let fetched = create_signal(Vec::<Message>::new());
    create_effect(move || {
        let _ = store.sidebar_open.get();
        let current = store.current.get();
        let Some(id) = notes_id.get() else { return };
        if current == Some(id) {
            return;
        }
        spawn_local(async move {
            if let Ok(messages) = api::get::<Vec<Message>>(&format!("/api/channels/{id}/messages?limit=50")).await
                && fetched.is_alive()
            {
                fetched.set(messages);
            }
        });
    });
    let rows = create_selector(move || {
        let live = notes_id.get().is_some() && store.current.get() == notes_id.get();
        // Only the quick notes (in no folder) show here.
        store.note_folders_changed.track();
        let folders = crate::note_folders::read(store);
        let list = |all: &Vec<Message>| {
            note_order(all, me)
                .into_iter()
                .filter(|id| folders.folder_of(*id).is_none())
                .filter_map(|id| all.iter().find(|m| m.id == id))
                .map(|m| {
                    let shown = Preview::of(m);
                    let line = match &shown.title {
                        Some(_) => shown.text.lines().map(str::trim).find(|l| !l.is_empty()).map(str::to_owned),
                        None => None,
                    };
                    (m.id, shown.name(), line, shown.at)
                })
                .collect::<Vec<_>>()
        };
        if live { store.conversation.messages.with(list) } else { fetched.with(list) }
    });
    let want = move |wanted: NoteWanted| {
        store.note_wanted.set(Some(wanted));
        crate::parties::open_direct(store, me);
        store.screen.set(crate::store::Screen::Chat);
        store.sidebar_open.set(false);
    };
    view! {
        div(class="side-heading") {
            span(class="section-label") { (tr("Quick notes")) (crate::chat::section_count(move || rows.with(Vec::len))) }
            button(
                r#type="button",
                class="btn btn-icon side-add",
                aria-label=tr("New note"),
                title=tr("New note"),
                on:click=move |_| want(NoteWanted::New),
            ) { (icon("add-circle", "h-5 w-5")) }
        }
        div(class="space-y-1/5", role="list", aria-label=tr("Quick notes")) {
            Keyed(
                list=rows,
                view=move |(id, name, line, at)| {
                    let day = time::short_day(at);
                    let under = match line {
                        Some(line) => format!("{day} · {line}"),
                        None => day,
                    };
                    view! {
                        div(class="side-entry", role="listitem") {
                            button(r#type="button", class="row-pill side-row side-note", on:click=move |_| want(NoteWanted::Note(id))) {
                                span(class="side-note-badge") { (icon("notes-minimalistic", "h-[18px] w-[18px]")) }
                                span(class="min-w-0 flex-1 leading-tight") {
                                    span(class="block truncate") { (name) }
                                    span(class="side-line") {
                                        span(class="truncate") { (under) }
                                    }
                                }
                            }
                        }
                    }
                },
                key=|(id, _, _, at)| (*id, *at),
            )
            (if rows.with(Vec::is_empty) {
                view! { p(class="px-1 py-1 text-xs text-faint") { (tr("Notes to yourself: only you see them.")) } }
            } else {
                view! {}
            })
        }
    }
}

/// The notes of the folder shown (`shelf`; none: the quick notes, in no folder) as a grid of tiles, three across a
/// phone, under the folder's name; at the foot, the strip of folders and, above its end, the + that writes a new note
/// there. A tile held (or right-clicked) opens its menu.
fn grid(
    store: Store,
    open: Signal<Option<Opened>>,
    new_note: impl Fn() + Copy + 'static,
    folders: Signal<crate::note_folders::Folders>,
    shelf: Signal<Option<String>>,
) -> View {
    let order = create_selector(move || {
        let me = store.me_id();
        let all = store.conversation.messages.with(|all| note_order(all, me));
        let shown = shelf.get_clone();
        folders.with(|f| all.into_iter().filter(|id| f.folder_of(*id) == shown.as_deref()).collect::<Vec<_>>())
    });
    // The note whose menu is open, with what it is anchored to; and the one just copied (its tile shows a check).
    let menu = create_signal(None::<(Id, web_sys::Element)>);
    let moving = create_signal(None::<(Id, web_sys::Element)>);
    let copied = create_signal(None::<Id>);
    let scroller = create_node_ref();
    // Older notes load as the grid nears its end, and at once while it does not fill the pane.
    let more = move || {
        let Some(element) = scroller.try_get().and_then(|n| n.dyn_into::<web_sys::Element>().ok()) else { return };
        let left = element.scroll_height() - element.scroll_top() - element.client_height();
        if left < NEAR_END_PX && store.conversation.more_before.get_untracked() {
            store.load_older();
        }
    };
    create_effect(move || {
        order.track();
        store.conversation.more_before.track();
        // (Once the new cards are laid out.)
        Timeout::new(50, move || {
            if order.is_alive() {
                more();
            }
        })
        .forget();
    });
    // Another folder shows from its top.
    create_effect(move || {
        shelf.track();
        if let Some(element) = scroller.try_get().and_then(|n| n.dyn_into::<web_sys::Element>().ok()) {
            element.set_scroll_top(0);
        }
    });
    let list = view! {
        Keyed(list=order, view=move |id| card(store, id, open, menu, copied), key=|id| *id)
    };
    let actions = move || match menu.get_clone() {
        Some((id, anchor)) => untrack(|| note_menu(store, id, anchor, menu, moving, copied)),
        None => view! {},
    };
    let move_to = move || match moving.get_clone() {
        Some((id, anchor)) => untrack(|| folder_menu(store, id, anchor, moving, folders)),
        None => view! {},
    };
    let heading = move || shelf.get_clone().unwrap_or_else(|| tr("Quick notes").to_owned());
    // The folders' view, pulled up from the strip: each folder, how many notes it holds and the start of its latest.
    let sheet = crate::note_folders::Sheet::new();
    let cards = create_memo(move || {
        let me = store.me_id();
        let notes: Vec<(Id, String)> = store.conversation.messages.with(|all| {
            note_order(all, me)
                .into_iter()
                .filter_map(|id| all.iter().find(|m| m.id == id).map(|m| (id, Preview::of(m).name())))
                .collect()
        });
        folders.with(|f| {
            std::iter::once(None)
                .chain(f.names.iter().cloned().map(Some))
                .map(|name| {
                    let inside: Vec<&String> =
                        notes.iter().filter(|(id, _)| f.folder_of(*id) == name.as_deref()).map(|(_, peek)| peek).collect();
                    let peeks = inside.iter().take(2).map(|peek| peek.chars().take(60).collect()).collect();
                    crate::note_folders::Card { name, count: inside.len(), peeks }
                })
                .collect::<Vec<_>>()
        })
    });
    view! {
        div(
            class=move || if sheet.pull.with(Option::is_some) { "notes-shell pulled" } else { "notes-shell" },
            style=move || format!("--sheet: {:.4}", sheet.progress()),
        ) {
        div(
            r#ref=scroller,
            class="notes-under absolute inset-0 overflow-y-auto overflow-x-hidden overscroll-contain pl-[var(--edge-left,var(--space))] pr-[var(--edge-right,var(--space))]",
            style="padding-top: calc(var(--header-height, 64px) + var(--header-ramp)); padding-bottom: calc(var(--composer-height, 90px) + var(--composer-ramp) - var(--space));",
            on:scroll=move |_| more(),
        ) {
            div(class="mx-auto w-full max-w-[60rem]") {
                // A folder's name has the folders' icon before it (Quick notes, none): one sees one is in a folder.
                h2(class="notes-heading") {
                    (if shelf.with(Option::is_some) { icon("folders", "notes-heading-icon") } else { view! {} })
                    span(class="min-w-0") { (heading()) }
                }
                (if order.with(Vec::is_empty) {
                    let (said, under) = if shelf.with(Option::is_some) {
                        (tr("No notes in this folder"), tr("Write one with the +, or move a note here from its menu."))
                    } else {
                        (tr("No notes yet"), tr("Notes to yourself: only you see them."))
                    };
                    view! {
                        div(class="grid min-h-[40vh] place-items-center text-center") {
                            div(class="space-y-1/3") {
                                p(class="text-base font-semibold tracking-tight") { (said) }
                                p(class="text-sm text-muted") { (under) }
                            }
                        }
                    }
                } else {
                    view! {}
                })
                div(class="notes-grid", role="list", aria-label=move || heading()) { (list) }
                (if store.conversation.more_before.get() {
                    view! {
                        div(class="flex justify-center py-1") {
                            button(r#type="button", class="btn btn-glass btn-small", on:click=move |_| store.load_older()) {
                                (tr("Show older notes"))
                            }
                        }
                    }
                } else {
                    view! {}
                })
            }
        }
        div(class="menu-blur lower", data-blur="to bottom", aria-hidden="true")
        // (The strip of folders stands over a blur of its own, so the notes passing behind it fall back.)
        div(class="shelf-band", aria-hidden="true") { span {} span {} span {} }
        div(class="notes-foot notes-shelf", data-size-var="--composer-height", data-size-var-on=".main-area") {
            button(
                r#type="button",
                class="btn btn-icon btn-glass notes-new",
                aria-label=tr("New note"),
                title=tr("New note"),
                on:click=move |_| new_note(),
            ) { (icon("add", "h-5 w-5")) }
            (crate::note_folders::strip(store, folders, shelf, sheet))
        }
        (crate::note_folders::sheet_view(store, folders, shelf, cards, sheet))
        }
        (actions)
        (move_to)
    }
}

/// A note's tile: the start of its text fading under a blur that grows downwards (its voice recordings and files
/// first), then under the tile its title (else the start of its text) and the day it was written or last changed. A
/// tap opens it; held, or right-clicked, its menu.
fn card(
    store: Store,
    id: Id,
    open: Signal<Option<Opened>>,
    menu: Signal<Option<(Id, web_sys::Element)>>,
    copied: Signal<Option<Id>>,
) -> View {
    let shown = store.conversation.messages;
    let preview = create_selector(move || shown.with(|all| all.iter().find(|m| m.id == id).map(Preview::of)));
    let open_it = move |_| crate::ui::cross_fade(move || open.set(Some(Opened::Note(id))));
    let open_menu = move |e: web_sys::MouseEvent| {
        e.prevent_default();
        let card = e
            .current_target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
            .and_then(|t| t.closest(".note-card").ok().flatten());
        if let Some(card) = card {
            menu.set(Some((id, card)));
        }
    };
    let face = move || {
        let Some(shown) = preview.get_clone() else { return view! {} };
        let label = trf("{name}, {day}", &[("name", &shown.name()), ("day", &time::short_day(shown.at))]);
        let day = time::short_day(shown.at);
        let caption = match shown.title.clone() {
            Some(title) => title,
            None => shown.name(),
        };
        // (The text under a title; a note without one shows its text in the tile and its start under it.)
        let words = if shown.text.is_empty() {
            view! {}
        } else {
            let text = shown.text.clone();
            view! { p(class="note-words") { (text) } }
        };
        let voices = shown
            .voices
            .iter()
            .map(|ms| {
                let said = match ms {
                    Some(ms) => length_text(*ms),
                    None => tr("Voice note").to_owned(),
                };
                view! { p(class="note-extra") { (icon("microphone", "h-3 w-3 flex-none")) span(class="truncate") { (said) } } }
            })
            .collect::<Vec<_>>();
        let files = shown
            .files
            .iter()
            .map(|name| {
                let name = name.clone();
                view! { p(class="note-extra") { (icon("paperclip", "h-3 w-3 flex-none")) span(class="truncate") { (name) } } }
            })
            .collect::<Vec<_>>();
        view! {
            // The whole card (its tile and what is under it) opens the note.
            button(r#type="button", class="note-open", aria-label=label, on:click=open_it, on:contextmenu=open_menu)
            div(class="note-tile", aria-hidden="true") {
                div(class="note-body") {
                    div(class="note-fade") { (voices) (files) (words) }
                    div(class="note-fog", data-blur="to bottom", aria-hidden="true")
                }
                (if copied.get() == Some(id) {
                    view! { span(class="note-copied") { (icon("check-circle", "h-5 w-5")) } }
                } else {
                    view! {}
                })
            }
            div(class="note-caption", aria-hidden="true") {
                h3(class="note-title") { (caption) }
                span(class="note-date") { (day) }
            }
        }
    };
    view! { div(class="note-card", role="listitem") { (face) } }
}

/// What a note's menu does.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Copy,
    Move,
    Delete,
}

/// A note's menu, from its tile held: copy it (its text as written, each file by its name), move it to a folder, or
/// delete it (once the person says so).
fn note_menu(
    store: Store,
    id: Id,
    anchor: web_sys::Element,
    menu: Signal<Option<(Id, web_sys::Element)>>,
    moving: Signal<Option<(Id, web_sys::Element)>>,
    copied: Signal<Option<Id>>,
) -> View {
    let choices = vec![
        Choice::new(Action::Copy, tr("Copy")).with_icon("copy"),
        Choice::new(Action::Move, tr("Move to a folder")).with_icon("folder"),
        Choice::new(Action::Delete, tr("Delete")).with_icon("trash-bin-minimalistic"),
    ];
    let on = anchor.clone();
    let pick = move |action| match action {
        Action::Copy => {
            let text = store.conversation.messages.with_untracked(|all| {
                all.iter().find(|m| m.id == id).map(|m| {
                    marks::replace(&m.body, |file| m.attachments.iter().find(|a| a.id == file).map(|a| a.name.clone()))
                })
            });
            let Some(text) = text else { return };
            crate::code::copy_then(text, move |done| {
                if !done {
                    store.notice.set(Some(tr("This browser would not copy it: select it and copy it instead.").into()));
                    return;
                }
                if !copied.is_alive() {
                    return;
                }
                copied.set(Some(id));
                Timeout::new(1_500, move || {
                    if copied.is_alive() && copied.get_untracked() == Some(id) {
                        copied.set(None);
                    }
                })
                .forget();
            });
        }
        // (Once this menu has gone.)
        Action::Move => {
            let on = on.clone();
            Timeout::new(0, move || {
                if moving.is_alive() {
                    moving.set(Some((id, on)));
                }
            })
            .forget();
        }
        Action::Delete => {
            let confirmed =
                web_sys::window().and_then(|w| w.confirm_with_message(tr("Delete this note?")).ok()).unwrap_or(false);
            if confirmed {
                spawn_local(async move {
                    match api::delete::<()>(&format!("/api/messages/{id}")).await {
                        Ok(()) => store.conversation.messages.update(|all| all.retain(|m| m.id != id)),
                        Err(e) => store.fail(e),
                    }
                });
            }
        }
    };
    crate::menu::anchored(anchor, tr("The note's actions"), choices, 0, pick, move || menu.set(None))
}

/// Where a note can go: the quick notes, or a folder, the one it is in lit.
fn folder_menu(
    store: Store,
    id: Id,
    anchor: web_sys::Element,
    moving: Signal<Option<(Id, web_sys::Element)>>,
    folders: Signal<crate::note_folders::Folders>,
) -> View {
    let (names, now) = folders.with_untracked(|f| (f.names.clone(), f.folder_of(id).map(str::to_owned)));
    let mut choices = vec![Choice::new(None::<String>, tr("Quick notes")).with_icon("notes-minimalistic")];
    choices.extend(names.into_iter().map(|n| Choice::new(Some(n.clone()), n).with_icon("folder")));
    let lit = choices.iter().position(|c| c.value == now).unwrap_or(0);
    let pick = move |to: Option<String>| crate::note_folders::put_kept(store, id, to.as_deref(), Some(folders));
    crate::menu::anchored(anchor, tr("Move to a folder"), choices, lit, pick, move || moving.set(None))
}

// ====================================================================================================================
// A note open.
// ====================================================================================================================

/// A note being written: what it holds now and what the server has, and its saving, one save at a time. It lives
/// apart from its view (in plain cells, not signals), so a save under way or a voice recording ending after the note
/// was left still lands.
struct Doc {
    store: Store,
    channel_id: Id,
    /// Its message, once there is one.
    id: Cell<Option<Id>>,
    title: RefCell<String>,
    text: RefCell<String>,
    /// The title and the text the server has (as the note opened, at first: an untouched note is never saved, so it
    /// keeps its text as it was, its files' places included).
    saved: RefCell<(String, String)>,
    /// Files uploaded for the note and not yet in it.
    files: RefCell<Vec<Id>>,
    /// The files the note carries, as the server has them.
    carried: RefCell<Vec<Id>>,
    /// Files of the note to delete from it, not yet deleted on the server.
    removed: RefCell<Vec<Id>>,
    /// When the note last changed on the server, as known here.
    base: Cell<Option<Timestamp>>,
    saving: Cell<bool>,
    again: Cell<bool>,
    /// The note was left: once saved, it is deleted if nothing is left in it.
    left: Cell<bool>,
    /// What its view shows while it saves, and the note's message once there is one (while the view is there).
    shown_saving: Signal<bool>,
    shown_id: Signal<Option<Id>>,
    /// The folder a new note goes into once the server has it (none: a quick note), and the folders shown.
    folder: Option<String>,
    folders: Signal<crate::note_folders::Folders>,
}

/// What is kept on this device of the note being written, until the server has it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Backup {
    id: Option<Id>,
    title: String,
    text: String,
    files: Vec<Id>,
    /// Files of the note to delete from it.
    removed: Vec<Id>,
    /// When the note last changed on the server as it was being written (none for a new note).
    base: Option<Timestamp>,
}

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok().flatten()
}

/// Where this device keeps the note being written in a conversation, for the person signed in.
fn backup_item(store: Store, channel_id: Id) -> String {
    format!("polybius-note-{}-{channel_id}", store.me_id())
}

fn read_backup(store: Store, channel_id: Id) -> Option<Backup> {
    let json = storage()?.get_item(&backup_item(store, channel_id)).ok().flatten()?;
    serde_json::from_str(&json).ok()
}

fn write_backup(store: Store, channel_id: Id, backup: &Backup) {
    if let (Some(storage), Ok(json)) = (storage(), serde_json::to_string(backup)) {
        let _ = storage.set_item(&backup_item(store, channel_id), &json);
    }
}

fn forget_backup(store: Store, channel_id: Id) {
    if let Some(storage) = storage() {
        let _ = storage.remove_item(&backup_item(store, channel_id));
    }
}

/// Shows a note's message as the server has it now, among the conversation's messages (if that conversation is still
/// open): the live event brings it too, this covers a live connection that is down.
fn show(store: Store, message: &Message) {
    if store.current.get_untracked() != Some(message.channel_id) || message.thread_root.is_some() {
        return;
    }
    store.conversation.messages.update(|all| match all.iter_mut().find(|m| m.id == message.id) {
        Some(known) => *known = message.clone(),
        None => {
            all.push(message.clone());
            all.sort_by_key(|m| m.id);
        }
    });
}

/// Posts a note as a new message.
async fn post_note(store: Store, channel_id: Id, body: String, attachments: Vec<Id>) -> api::ApiResult<Message> {
    let form = NewMessage { body, thread_root: None, attachments, anchor: None };
    let message = api::post::<Message>(&format!("/api/channels/{channel_id}/messages"), &form).await?;
    show(store, &message);
    Ok(message)
}

/// Changes a note's message (and adds files to it, and deletes files from it).
async fn patch_note(store: Store, id: Id, body: String, attachments: Vec<Id>, remove: Vec<Id>) -> api::ApiResult<Message> {
    let message = api::patch::<Message>(&format!("/api/messages/{id}"), &EditMessage { body, attachments, remove }).await?;
    show(store, &message);
    Ok(message)
}

impl Doc {
    fn now(&self) -> (String, String) {
        (self.title.borrow().clone(), self.text.borrow().clone())
    }

    /// Whether the note keeps files: some of those it carries are not being deleted, or some are being added.
    fn keeps_files(&self) -> bool {
        let removed = self.removed.borrow();
        self.carried.borrow().iter().any(|f| !removed.contains(f)) || !self.files.borrow().is_empty()
    }

    /// Whether nothing is left in the note: no title, no text, no file.
    fn is_blank(&self) -> bool {
        self.title.borrow().trim().is_empty() && self.text.borrow().trim().is_empty() && !self.keeps_files()
    }

    /// Whether the server has all the note holds (and none of what was deleted from it).
    fn is_saved(&self) -> bool {
        *self.saved.borrow() == self.now() && self.files.borrow().is_empty() && self.removed.borrow().is_empty()
    }

    /// Keeps what the note holds on this device, until the server has it.
    fn keep(&self) {
        if self.is_saved() {
            forget_backup(self.store, self.channel_id);
            return;
        }
        let (title, text) = self.now();
        let backup = Backup {
            id: self.id.get(),
            title,
            text,
            files: self.files.borrow().clone(),
            removed: self.removed.borrow().clone(),
            base: self.base.get(),
        };
        write_backup(self.store, self.channel_id, &backup);
    }

    /// Saves the note (after the save under way, if one is).
    fn save(self: &Rc<Self>) {
        if self.saving.replace(true) {
            self.again.set(true);
            return;
        }
        if self.shown_saving.is_alive() {
            self.shown_saving.set(true);
        }
        let doc = Rc::clone(self);
        spawn_local(async move {
            loop {
                doc.again.set(false);
                let done = doc.save_once().await;
                if !done || !doc.again.get() {
                    break;
                }
            }
            doc.saving.set(false);
            if doc.shown_saving.is_alive() {
                doc.shown_saving.set(false);
            }
            // Left with nothing in it, it goes (if it was ever saved).
            if doc.left.get() && doc.is_blank() {
                if let Some(id) = doc.id.take() {
                    match api::delete::<()>(&format!("/api/messages/{id}")).await {
                        Ok(()) => doc.store.conversation.messages.update(|all| all.retain(|m| m.id != id)),
                        Err(e) if e.status == 404 => {}
                        Err(e) => doc.store.fail(e),
                    }
                }
                forget_backup(doc.store, doc.channel_id);
            }
        });
    }

    /// Sends the server what it does not have yet; says whether that went well.
    async fn save_once(&self) -> bool {
        // (A file already gone from the note, deleted from another device, is not asked for again.)
        if let Some(id) = self.id.get() {
            let still = self.store.conversation.messages.with_untracked(|all| {
                all.iter().find(|m| m.id == id).map(|m| m.attachments.iter().map(|a| a.id).collect::<Vec<_>>())
            });
            let still = still.unwrap_or_else(|| self.carried.borrow().clone());
            self.removed.borrow_mut().retain(|f| still.contains(f));
        }
        let now = self.now();
        let files: Vec<Id> = self.files.borrow().clone();
        let removed: Vec<Id> = self.removed.borrow().clone();
        if *self.saved.borrow() == now && files.is_empty() && removed.is_empty() {
            return true;
        }
        let body = compose_note(&now.0, &now.1);
        let nothing = body.trim().is_empty() && !self.keeps_files();
        let result = match self.id.get() {
            // (A new note is made once something is written in it.)
            None if nothing => return true,
            None => post_note(self.store, self.channel_id, body, files.clone()).await,
            // (An emptied note is deleted once left; meanwhile it keeps what it had.)
            Some(_) if nothing => return true,
            Some(id) => patch_note(self.store, id, body, files.clone(), removed.clone()).await,
        };
        match result {
            Ok(message) => {
                // A new note goes into the folder it was written in.
                if self.id.get().is_none() && self.folder.is_some() {
                    crate::note_folders::put_kept(self.store, message.id, self.folder.as_deref(), Some(self.folders));
                }
                self.id.set(Some(message.id));
                *self.saved.borrow_mut() = now;
                self.files.borrow_mut().retain(|f| !files.contains(f));
                *self.carried.borrow_mut() = message.attachments.iter().map(|a| a.id).collect();
                self.removed.borrow_mut().retain(|f| !removed.contains(f));
                self.base.set(Some(changed_at(&message)));
                if self.shown_id.is_alive() && self.shown_id.get_untracked() != Some(message.id) {
                    self.shown_id.set(Some(message.id));
                }
                self.keep();
                true
            }
            Err(e) => {
                self.store.fail(e);
                false
            }
        }
    }
}

/// What the note's + adds.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Add {
    Voice,
    Media,
    Files,
}

/// What a voice recording is called, by the type it was recorded in.
fn voice_name(mime: &str) -> &'static str {
    if mime.contains("mp4") { "voice.m4a" } else { "voice.webm" }
}

/// A note's files then its voice recordings, under its text, those deleted from it (`gone`) left out: one to a line,
/// each with a button at its end that deletes it from the note (`delete`).
fn note_files(
    message: &Message,
    current: ReadSignal<Option<Message>>,
    gone: &[Id],
    delete: impl Fn(&Attachment) + Clone + 'static,
) -> View {
    let place = (message.channel_id, message.author_id);
    let (voices, files): (Vec<Attachment>, Vec<Attachment>) =
        message.attachments.iter().filter(|a| !gone.contains(&a.id)).cloned().partition(|a| a.kind == AttachmentKind::Voice);
    let lines = files
        .into_iter()
        .chain(voices)
        .map(|file| {
            let voice = file.kind == AttachmentKind::Voice;
            let shown = if voice {
                crate::attachments::voice_player(file.clone(), place, current)
            } else {
                crate::attachments::chips_view(std::slice::from_ref(&file))
            };
            let label = if voice { tr("Delete this voice note") } else { tr("Delete this file") };
            let class = if voice { "note-file voice" } else { "note-file" };
            let delete = delete.clone();
            view! {
                div(class=class) {
                    (shown)
                    button(
                        r#type="button",
                        class="btn btn-small btn-icon btn-glass note-delete",
                        aria-label=label,
                        title=label,
                        on:click=move |_| delete(&file),
                    ) { (icon("trash-bin-minimalistic", "h-4 w-4")) }
                }
            }
        })
        .collect::<Vec<_>>();
    view! { (lines) }
}

/// A note open, over the grid: a way back, its title and its text written in place, its files and voice recordings
/// after them (each of which can be deleted from it), and at the bottom the recorder, whose recordings go into the
/// note.
fn editor(
    store: Store,
    channel_id: Id,
    opened: Opened,
    open: Signal<Option<Opened>>,
    folder: Option<String>,
    folders: Signal<crate::note_folders::Folders>,
) -> View {
    let message = match opened {
        Opened::Note(id) => store.conversation.messages.with_untracked(|all| all.iter().find(|m| m.id == id).cloned()),
        Opened::New(_) => None,
    };
    let (title, text) = message.as_ref().map(|m| parse_note(&m.body)).unwrap_or_default();
    let (title, text) = (title.unwrap_or_default(), without_marks(&text));
    let shown_saving = create_signal(false);
    let shown_id = create_signal(message.as_ref().map(|m| m.id));
    let doc = Rc::new(Doc {
        store,
        channel_id,
        id: Cell::new(message.as_ref().map(|m| m.id)),
        title: RefCell::new(title.clone()),
        text: RefCell::new(text.clone()),
        saved: RefCell::new((title.clone(), text.clone())),
        files: RefCell::new(Vec::new()),
        carried: RefCell::new(message.as_ref().map(|m| m.attachments.iter().map(|a| a.id).collect()).unwrap_or_default()),
        removed: RefCell::new(Vec::new()),
        base: Cell::new(message.as_ref().map(changed_at)),
        saving: Cell::new(false),
        again: Cell::new(false),
        left: Cell::new(false),
        shown_saving,
        shown_id,
        folder: folder.clone(),
        folders,
    });
    let title_field = create_signal(title);
    let host = create_node_ref();
    let note_editor = crate::note_tools::Editor::new();
    let title_input = create_node_ref();

    // Each change is kept on this device at once, and saved once typing pauses.
    let waiting: Rc<RefCell<Option<Timeout>>> = Rc::default();
    // (Each field's value is read from its own event: the order of its listeners does not matter.)
    let changed = {
        let (doc, waiting) = (Rc::clone(&doc), Rc::clone(&waiting));
        move || {
            doc.keep();
            let doc = Rc::clone(&doc);
            *waiting.borrow_mut() = Some(Timeout::new(PAUSE_MS, move || doc.save()));
        }
    };
    let typed = {
        let (doc, changed) = (Rc::clone(&doc), changed.clone());
        move |e: web_sys::Event| {
            *doc.title.borrow_mut() = crate::ui::input_value(&e);
            changed();
        }
    };
    // The text, as the editor writes it (Markdown) after each change.
    {
        let (doc, changed) = (Rc::clone(&doc), changed.clone());
        note_editor.mount(host, text, tr("Note"), move |text| {
            *doc.text.borrow_mut() = text;
            changed();
        });
    }

    // Saved when the page is hidden (a phone switching apps), and when the note is left.
    let on_hidden = {
        let (doc, waiting) = (Rc::clone(&doc), Rc::clone(&waiting));
        Closure::<dyn FnMut()>::new(move || {
            if web_sys::window().and_then(|w| w.document()).is_some_and(|d| d.hidden()) {
                waiting.borrow_mut().take();
                doc.save();
            }
        })
    };
    if let Some(document) = web_sys::window().and_then(|w| w.document()) {
        let _ = document.add_event_listener_with_callback("visibilitychange", on_hidden.as_ref().unchecked_ref());
    }
    let finish = {
        let (doc, waiting) = (Rc::clone(&doc), Rc::clone(&waiting));
        move || {
            waiting.borrow_mut().take();
            doc.left.set(true);
            doc.save();
        }
    };
    on_cleanup({
        let finish = finish.clone();
        move || {
            if let Some(document) = web_sys::window().and_then(|w| w.document()) {
                let _ = document.remove_event_listener_with_callback("visibilitychange", on_hidden.as_ref().unchecked_ref());
            }
            drop(on_hidden);
            finish();
        }
    });
    let back = move || crate::ui::cross_fade(move || open.set(None));
    // The phone's back goes back to the notes too.
    crate::note_tools::back_closes(back);
    // The way back names where it goes: the folder the note is in, else the quick notes.
    let back_to = match opened {
        Opened::Note(id) => folders.with_untracked(|f| f.folder_of(id).map(str::to_owned)),
        Opened::New(_) => folder.clone(),
    }
    .unwrap_or_else(|| tr("Quick notes").to_owned());
    let on_key = move |e: web_sys::KeyboardEvent| {
        if e.key() == "Escape" {
            e.prevent_default();
            back();
        }
    };
    // The title's Enter goes on to the text.
    let on_title_key = move |e: web_sys::KeyboardEvent| {
        if e.key() == "Enter" && !e.is_composing() {
            e.prevent_default();
            note_editor.focus();
        } else {
            on_key(e);
        }
    };
    on_mount(move || {
        // A new note starts at its title.
        if matches!(opened, Opened::New(_))
            && let Some(input) = title_input.try_get().and_then(|n| n.dyn_into::<web_sys::HtmlElement>().ok())
        {
            let _ = input.focus();
        }
    });

    // Its files and voice recordings, as the note's message carries them now.
    let current = create_selector(move || {
        let id = shown_id.get()?;
        store.conversation.messages.with(|all| all.iter().find(|m| m.id == id).cloned())
    });
    let file_ids =
        create_selector(move || current.with(|m| m.as_ref().map(|m| m.attachments.iter().map(|a| a.id).collect::<Vec<_>>())));
    // Each with a button that deletes it from the note (a voice recording once the person says so): it goes from the
    // view at once, and from the server with a save started right away (a note emptied so keeps it until it is left,
    // and then goes whole).
    let deleted = create_signal(Vec::<Id>::new());
    let player = use_context::<crate::player::Player>();
    let delete = {
        let doc = Rc::clone(&doc);
        move |file: &Attachment| {
            if file.kind == AttachmentKind::Voice {
                let sure =
                    web_sys::window().and_then(|w| w.confirm_with_message(tr("Delete this voice note?")).ok()).unwrap_or(false);
                if !sure {
                    return;
                }
                if player.holds(file.id) {
                    player.stop();
                }
            }
            deleted.update(|gone| gone.push(file.id));
            doc.removed.borrow_mut().push(file.id);
            doc.keep();
            doc.save();
        }
    };
    let files = move || {
        file_ids.track();
        let gone = deleted.get_clone();
        let Some(message) = current.get_clone_untracked() else { return view! {} };
        let delete = delete.clone();
        untrack(|| note_files(&message, current, &gone, delete))
    };
    let when = create_selector(move || current.with(|m| m.as_ref().map(changed_at)));
    // What the bar says: that it saves, else when it last changed (nothing for a new note not yet saved).
    let said = create_selector(move || match (shown_saving.get(), when.get()) {
        (true, _) => tr("Saving…").to_owned(),
        (false, Some(at)) => format!("{} {}", time::abbreviated_day(at), time::clock(at)),
        (false, None) => String::new(),
    });

    // The recorder: a recording ends in the note (sent, or when the note is left while it records).
    let recorder = Recorder::new();
    // (The page's, which records in conversations.)
    let page_recorder = try_use_context::<Recorder>();
    let key: DraftKey = (channel_id, None);
    let record = {
        let doc = Rc::clone(&doc);
        move || {
            if recorder.busy() {
                recorder.toggle_pause();
                return;
            }
            // (One microphone: a voice message recording in a conversation is stopped there first.)
            if page_recorder.is_some_and(|page| untrack(|| page.busy())) {
                store.notice.set(Some(tr("A voice message is being recorded in a conversation. Stop it there first.").into()));
                return;
            }
            let doc = Rc::clone(&doc);
            recorder.start(store, key, move |blob, ms, _send, pieces| {
                let doc = Rc::clone(&doc);
                spawn_local(async move {
                    match api::upload(&blob, voice_name(&blob.type_()), Some(ms), Some(&pieces.live_key())).await {
                        Ok(voice) => {
                            doc.files.borrow_mut().push(voice.id);
                            doc.keep();
                            doc.save();
                        }
                        // Kept, to become a note of its own once it is in.
                        Err(_) => {
                            crate::composer::keep_clip(store, key, blob, ms, Some(pieces.live_key()));
                            store
                                .notice
                                .set(Some(tr("The voice note could not be added. It was kept as a note of its own.").into()));
                        }
                    }
                    pieces.forget();
                });
            });
        }
    };
    // Pictures and documents: chosen with the + beside the microphone, each sent up and added to the note as it comes.
    let picker = create_node_ref();
    let on_picked = {
        let doc = Rc::clone(&doc);
        move |e: web_sys::Event| {
            let Some(input) = e.target().and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok()) else { return };
            if let Some(files) = input.files() {
                for index in 0..files.length() {
                    let Some(file) = files.get(index) else { continue };
                    let doc = Rc::clone(&doc);
                    spawn_local(async move {
                        match api::upload(&file, &file.name(), None, None).await {
                            Ok(added) => {
                                doc.files.borrow_mut().push(added.id);
                                doc.keep();
                                doc.save();
                            }
                            Err(_) => store.notice.set(Some(trf("{name} could not be added.", &[("name", &file.name())]))),
                        }
                    });
                }
            }
            input.set_value("");
        }
    };
    // What can be added to the note, from the + at the bar's start: a voice note, pictures and videos, or files.
    let media_picker = create_node_ref();
    let adding = create_signal(None::<web_sys::Element>);
    let add_menu = {
        let record = record.clone();
        move || {
            let Some(anchor) = adding.get_clone() else { return view! {} };
            let record = record.clone();
            let choices = vec![
                Choice::new(Add::Voice, tr("Voice note")).with_icon("microphone"),
                Choice::new(Add::Media, tr("Photos and videos")).with_icon("gallery"),
                Choice::new(Add::Files, tr("Files")).with_icon("paperclip"),
            ];
            let pick = move |what: Add| {
                let chooser = match what {
                    Add::Voice => return record(),
                    Add::Media => media_picker,
                    Add::Files => picker,
                };
                if let Some(input) = chooser.try_get().and_then(|n| n.dyn_into::<web_sys::HtmlElement>().ok()) {
                    input.click();
                }
            };
            crate::menu::anchored(anchor, tr("Add to the note"), choices, 0, pick, move || adding.set(None))
        }
    };
    // The bar: the + then the formatting, or the recording under way in their place.
    let bar = {
        let record = record.clone();
        let on_picked = on_picked.clone();
        move || {
            let on_picked = on_picked.clone();
            let pickers = view! {
                input(r#ref=picker, r#type="file", multiple=true, class="hidden", on:change=on_picked.clone())
                input(r#ref=media_picker, r#type="file", multiple=true, accept="image/*,video/*", class="hidden", on:change=on_picked)
            };
            if recorder.busy() {
                let record = record.clone();
                view! {
                    (pickers)
                    div(class="note-rec", role="group", aria-label=move || trf("Recording {time}", &[("time", &recorder.elapsed_text())])) {
                        button(
                            r#type="button",
                            class="rec-round rec-cancel",
                            aria-label=tr("Throw the recording away"),
                            title=tr("Throw the recording away"),
                            on:click=move |_| recorder.stop(true),
                        ) { (icon("close", "h-5 w-5")) }
                        button(
                            r#type="button",
                            class=move || if recorder.paused.get() { "rec-pill paused" } else { "rec-pill" },
                            aria-pressed=move || if recorder.paused.get() { "true" } else { "false" },
                            aria-label=move || if recorder.paused.get() { tr("Resume") } else { tr("Pause") },
                            title=move || if recorder.paused.get() { tr("Resume") } else { tr("Pause") },
                            on:click=move |_| record(),
                        ) {
                            span(class="rec-bars", aria-hidden="true") { span {} span {} span {} span {} span {} }
                            span(class="rec-time") { (recorder.elapsed_text()) }
                        }
                        button(
                            r#type="button",
                            class="rec-round rec-send",
                            aria-label=tr("Add it to the note"),
                            title=tr("Add it to the note"),
                            on:click=move |_| recorder.stop(false),
                        ) { (icon("check", "h-5 w-5")) }
                    }
                }
            } else {
                view! {
                    (pickers)
                    button(
                        r#type="button",
                        class="note-tool note-add",
                        aria-label=tr("Add to the note"),
                        title=tr("Add to the note"),
                        aria-haspopup="menu",
                        on:mousedown=|e: web_sys::MouseEvent| e.prevent_default(),
                        on:click=move |e: web_sys::MouseEvent| {
                            adding.set(e.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()));
                        },
                    ) { (icon("add", "h-5 w-5")) }
                    (crate::note_tools::strip(note_editor))
                }
            }
        }
    };

    view! {
        div(class="view-layer note-open-layer") {
            // (It keeps room for Polybius's own keyboard itself, under the note's end: `own`, styles.css.)
            div(
                class="note-scroll absolute inset-0 overflow-y-auto overflow-x-hidden overscroll-contain pl-[var(--edge-left,var(--space))] pr-[var(--edge-right,var(--space))]",
                data-keyboard-room="own",
            ) {
                div(class="mx-auto w-full max-w-[44rem]") {
                    div(class="note-sheet") {
                        input(
                            r#ref=title_input,
                            r#type="text",
                            class="note-title-field",
                            placeholder=tr("Title"),
                            aria-label=tr("Title"),
                            enterkeyhint="next",
                            autocapitalize="sentences",
                            data-suggest="",
                            bind:value=title_field,
                            on:input=typed,
                            on:keydown=on_title_key,
                        )
                        div(r#ref=host, class="note-editor-host")
                        div(class="note-files") { (files) }
                    }
                }
            }
            // The way back and when it was saved take the conversation's header's place (it hides while a note is
            // open), on its line and over its blur, so they never cover the note however it scrolls.
            header(class="note-head absolute inset-x-0 top-0 z-30 pl-[var(--edge-left,var(--space))] pr-[var(--edge-right,var(--space))] pb-1/3") {
                div(class="note-bar mx-auto h-[var(--entry-height)] w-full max-w-[60rem] pl-1/3") {
                    button(
                        r#type="button",
                        class="btn note-back pl-1/2",
                        aria-label=tr("Back to your notes"),
                        on:click=move |_| back(),
                    ) {
                        (icon("alt-arrow-left", "h-5 w-5"))
                        (back_to.clone())
                    }
                    span(
                        class=move || if said.with(String::is_empty) { "note-when invisible" } else { "note-when" },
                        aria-live="polite",
                    ) { (said.get_clone()) }
                }
            }
            div(class="menu-blur lower note-lower", data-blur="to bottom", aria-hidden="true")
            // (It keeps the focus in the note: the keyboard stays, and the words chosen.)
            div(class="note-tools", data-size-var="--note-tools-height") { (bar) }
            (add_menu)
        }
    }
}

// ====================================================================================================================
// What was left to send.
// ====================================================================================================================

/// Sends the note this device kept from before (the page went before the server had it): into its note if that note
/// has not changed since, else as a note of its own, so nothing written is lost and nothing newer overwritten.
fn send_backup(store: Store, channel_id: Id) {
    let Some(backup) = read_backup(store, channel_id) else { return };
    spawn_local(async move {
        let body = compose_note(&backup.title, &backup.text);
        let nothing = body.trim().is_empty() && backup.files.is_empty();
        if nothing && backup.removed.is_empty() {
            forget_backup(store, channel_id);
            return;
        }
        let into = match backup.id {
            // (The note itself: the first message of the thread it would begin, and nothing after it.)
            Some(id) => {
                let itself = format!("/api/channels/{channel_id}/messages?thread={id}&before={}&limit=1", id + 1);
                match api::get::<Vec<Message>>(&itself).await {
                    Ok(found) => found.into_iter().find(|m| m.id == id),
                    Err(e) if e.status == 404 => None,
                    Err(e) => return store.fail(e),
                }
            }
            None => None,
        };
        // (Of the files deleted from it, those it still carries.)
        let removed = |note: &Message| -> Vec<Id> {
            backup.removed.iter().copied().filter(|f| note.attachments.iter().any(|a| a.id == *f)).collect()
        };
        let sent = match into {
            // Already there.
            Some(note) if note.body == body && backup.files.is_empty() && removed(&note).is_empty() => Ok(note),
            Some(note) if Some(changed_at(&note)) == backup.base => {
                let remove = removed(&note);
                // (Emptied, it keeps what it had, as a note left empty and not yet deleted does.)
                if nothing && note.attachments.len() == remove.len() {
                    return forget_backup(store, channel_id);
                }
                patch_note(store, note.id, body, backup.files.clone(), remove).await
            }
            _ if nothing => return forget_backup(store, channel_id),
            _ => post_note(store, channel_id, body, backup.files.clone()).await,
        };
        match sent {
            // (Unless a note written since keeps it anew.)
            Ok(_) if read_backup(store, channel_id).as_ref() == Some(&backup) => forget_backup(store, channel_id),
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
}

/// What the message box of one's notes to self held (written before notes were shown so, or a voice recording a
/// reload left behind, which lands there) becomes a note, once its files are in.
fn adopt_draft(store: Store, channel_id: Id) {
    let key: DraftKey = (channel_id, None);
    // (Taken once at a time; a draft that could not be sent waits for the notes to be shown again.)
    let busy = Rc::new(Cell::new(false));
    create_effect(move || {
        let Some(draft) = store.drafts.with(|d| d.get(&key).cloned()) else { return };
        if busy.get() || draft.is_empty() || draft.uploads().next().is_some() {
            return;
        }
        busy.set(true);
        let busy = Rc::clone(&busy);
        spawn_local(async move {
            let (text, files) = draft.uploaded();
            let places: Vec<Option<Id>> = files.iter().map(|a| (a.kind != AttachmentKind::Voice).then_some(a.id)).collect();
            let body = marks::marks_from_places(&text, &places).trim().to_owned();
            let attachments: Vec<Id> = files.iter().map(|a| a.id).collect();
            store.update_draft(key, |d| *d = crate::store::Draft::default());
            crate::drafts::flush(key);
            if body.is_empty() && attachments.is_empty() {
                busy.set(false);
                return;
            }
            match post_note(store, channel_id, body, attachments).await {
                Ok(_) => busy.set(false),
                Err(e) => {
                    store.update_draft(key, |d| *d = draft);
                    store.fail(e);
                }
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use polybius_protocol::{Attachment, marks::mark};

    use super::*;

    #[test]
    fn a_notes_title_is_its_first_heading() {
        assert_eq!(parse_note("# Groceries\n\nMilk\nEggs"), (Some("Groceries".into()), "Milk\nEggs".into()));
        assert_eq!(parse_note("# Groceries"), (Some("Groceries".into()), String::new()));
        assert_eq!(parse_note("  # Indented #\nText"), (Some("Indented".into()), "Text".into()));
        assert_eq!(parse_note("# C# notes"), (Some("C# notes".into()), String::new()));
        // A note without a title: its text is all of it.
        assert_eq!(parse_note("Milk\nEggs"), (None, "Milk\nEggs".into()));
        assert_eq!(parse_note("## Smaller\nText"), (None, "## Smaller\nText".into()));
        assert_eq!(parse_note("#hashtag"), (None, "#hashtag".into()));
        assert_eq!(parse_note("#\nText"), (None, "Text".into()), "an empty heading is no title");
        assert_eq!(parse_note(""), (None, String::new()));
    }

    #[test]
    fn a_note_is_written_back_as_it_was_read() {
        for body in ["# Groceries\n\nMilk\nEggs", "# Groceries", "Milk\n\nEggs", "# A\n\n- one\n- two"] {
            let (title, text) = parse_note(body);
            assert_eq!(compose_note(&title.unwrap_or_default(), &text), body);
        }
        assert_eq!(compose_note("  Spaced   title ", "\n\nText\n\n"), "# Spaced title\n\nText");
        assert_eq!(compose_note("", "  indented"), "  indented");
        assert_eq!(compose_note(" ", " \n "), "");
    }

    #[test]
    fn a_notes_files_show_after_its_text() {
        assert_eq!(without_marks(&format!("See {} here", mark(4))), "See  here");
        assert_eq!(without_marks("Plain"), "Plain");
    }

    fn message(id: Id, author: Id, created: Timestamp, edited: Option<Timestamp>) -> Message {
        serde_json::from_value(serde_json::json!({
            "id": id, "channel_id": 1, "author_id": author, "thread_root": null, "body": "x", "created_at": created,
            "edited_at": edited, "reply_count": 0,
        }))
        .unwrap()
    }

    #[test]
    fn the_latest_changed_note_comes_first() {
        let messages = [message(1, 2, 10, Some(50)), message(2, 2, 20, None), message(3, 2, 30, None), message(4, 9, 60, None)];
        // (Someone else's message is no note of one's own.)
        assert_eq!(note_order(&messages, 2), [1, 3, 2]);
        assert!(note_order(&[], 2).is_empty());
    }

    #[test]
    fn a_card_shows_the_start_of_a_note() {
        let mut note = message(1, 2, 10, None);
        note.body = format!("# Plan\n\nFirst {} then", mark(7));
        let shown = Preview::of(&note);
        assert_eq!(shown.title.as_deref(), Some("Plan"));
        assert_eq!(shown.text, "First  then");
        assert_eq!(shown.at, 10);
        assert_eq!(length_text(62_400), "1:02");
        assert_eq!(length_text(5_000), "0:05");
    }

    fn attachment(id: Id, kind: &str, name: &str, duration: Option<i64>, transcript: Option<&str>) -> Attachment {
        serde_json::from_value(serde_json::json!({
            "id": id, "name": name, "mime": "audio/webm", "size": 10, "kind": kind, "duration_ms": duration,
            "transcript": transcript,
        }))
        .unwrap()
    }

    #[test]
    fn a_card_lists_a_notes_voice_and_files() {
        let mut note = message(1, 2, 10, Some(40));
        note.body = "# Call".into();
        note.attachments = vec![
            attachment(5, "voice", "voice.webm", Some(42_000), Some("Ring the plumber")),
            attachment(6, "file", "plan.pdf", None, None),
        ];
        let shown = Preview::of(&note);
        assert_eq!(shown.voices, [Some(42_000)]);
        assert_eq!(shown.files, ["plan.pdf"]);
        // A note that is only its voice shows what it says.
        assert_eq!(shown.text, "Ring the plumber");
        assert_eq!(shown.at, 40, "a changed note shows when it changed");
        assert_eq!(shown.name(), "Call");
        note.body = "Written".into();
        assert_eq!(Preview::of(&note).text, "Written", "words written come before what is said");
        assert_eq!(Preview::of(&note).name(), "Written");
    }

    #[test]
    fn a_card_holds_only_the_start_of_a_long_note() {
        let mut note = message(1, 2, 10, None);
        note.body = "word ".repeat(1_000);
        assert_eq!(Preview::of(&note).text.chars().count(), CARD_CHARS);
    }

    #[test]
    fn only_ones_own_words_are_notes() {
        let mine = message(1, 2, 10, None);
        assert!(is_note(&mine, 2));
        let mut reply = message(2, 2, 20, None);
        reply.thread_root = Some(1);
        assert!(!is_note(&reply, 2), "replies are not shown in notes");
        let mut said = message(3, 2, 30, None);
        said.by_polybius = true;
        assert!(!is_note(&said, 2), "a notice is no note");
        assert!(!is_note(&mine, 9));
        assert_eq!(note_order(&[mine, reply, said], 2), [1]);
    }

    #[test]
    fn a_title_survives_windows_line_ends() {
        assert_eq!(parse_note("# Plan\r\n\r\nText"), (Some("Plan".into()), "Text".into()));
    }

    #[test]
    fn a_backup_reads_back_as_it_was_kept() {
        let empty =
            Backup { id: None, title: "T".into(), text: "x".into(), files: Vec::new(), removed: Vec::new(), base: None };
        assert_eq!(serde_json::from_str::<Backup>(&serde_json::to_string(&empty).unwrap()).unwrap(), empty);
        let kept =
            Backup { id: Some(4), title: String::new(), text: "y".into(), files: vec![7], removed: vec![3], base: Some(99) };
        assert_eq!(serde_json::from_str::<Backup>(&serde_json::to_string(&kept).unwrap()).unwrap(), kept);
    }

    #[test]
    fn a_voice_recording_is_named_by_its_type() {
        assert_eq!(voice_name("audio/mp4"), "voice.m4a");
        assert_eq!(voice_name("audio/webm;codecs=opus"), "voice.webm");
    }
}
