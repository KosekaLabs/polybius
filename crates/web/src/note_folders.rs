//! One's notes to self sorted into folders ("barre-icones" preview): "Quick notes" holds the notes in no folder; each
//! folder (named by the person) holds the notes moved into it. A strip at the notes' foot shows them, Quick notes
//! first, the one open underlined; it scrolls sideways when they do not fit. A swipe up from it brings up the folders'
//! view (all of them, drawn as folders, found by name, made, renamed and deleted there); a swipe down takes it away.
//! A folder held (or right-clicked) is renamed or deleted (its notes go back to Quick notes).
//!
//! For this preview the folders are kept on this device (its local storage, for the person signed in), not on the
//! server: the server keeps the notes themselves, as before.

use std::collections::BTreeMap;

use polybius_protocol::Id;
use serde::{Deserialize, Serialize};
use sycamore::prelude::*;
use wasm_bindgen::JsCast;

use crate::{
    i18n::tr,
    menu::Choice,
    store::Store,
    ui::icon,
};

/// The folders and which note is in which (a note in none is a quick note).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folders {
    pub names: Vec<String>,
    /// Each note's folder, by the note's id.
    pub of: BTreeMap<Id, String>,
    /// The colour chosen for a folder (a key of `COLORS`), by its name; a folder with none has one from its name.
    #[serde(default)]
    pub colors: BTreeMap<String, String>,
}

/// The colours a folder may be given: a key (kept), the name shown in its menu, and the colour (r g b).
pub const COLORS: [(&str, &str, &str); 10] = [
    ("pink", "Pink", "236 186 214"),
    ("red", "Red", "238 170 166"),
    ("peach", "Peach", "240 196 168"),
    ("yellow", "Yellow", "238 220 150"),
    ("sand", "Sand", "226 210 170"),
    ("green", "Green", "178 208 180"),
    ("teal", "Teal", "164 212 208"),
    ("blue", "Blue", "170 200 236"),
    ("lavender", "Lavender", "200 186 236"),
    ("grey", "Grey", "196 198 206"),
];

impl Folders {
    /// The folder a note is in, if any.
    pub fn folder_of(&self, note: Id) -> Option<&str> {
        self.of.get(&note).map(String::as_str)
    }

    /// Makes a folder (its name trimmed); false if the name is empty or taken.
    pub fn make(&mut self, name: &str) -> bool {
        let name = name.trim();
        if name.is_empty() || self.names.iter().any(|n| n.eq_ignore_ascii_case(name)) {
            return false;
        }
        self.names.push(name.to_owned());
        true
    }

    /// Renames a folder, its notes with it; false if the new name is empty or another folder's.
    pub fn rename(&mut self, from: &str, to: &str) -> bool {
        let to = to.trim();
        if to.is_empty() || self.names.iter().any(|n| n != from && n.eq_ignore_ascii_case(to)) {
            return false;
        }
        let Some(at) = self.names.iter().position(|n| n == from) else { return false };
        self.names[at] = to.to_owned();
        if let Some(color) = self.colors.remove(from) {
            self.colors.insert(to.to_owned(), color);
        }
        for folder in self.of.values_mut() {
            if folder == from {
                *folder = to.to_owned();
            }
        }
        true
    }

    /// Deletes a folder: its notes go back to the quick notes.
    pub fn delete(&mut self, name: &str) {
        self.names.retain(|n| n != name);
        self.of.retain(|_, folder| folder != name);
        self.colors.remove(name);
    }

    /// Gives a folder one of the `COLORS` (by its key).
    pub fn paint(&mut self, name: &str, color: &str) {
        if self.names.iter().any(|n| n == name) && COLORS.iter().any(|(key, ..)| *key == color) {
            self.colors.insert(name.to_owned(), color.to_owned());
        }
    }

    /// A folder's colour (r g b): the one chosen for it, else one from its name; Quick notes' (`None`), a grey.
    pub fn tint(&self, name: Option<&str>) -> &'static str {
        let chosen = name.and_then(|n| self.colors.get(n)).and_then(|c| COLORS.iter().find(|(key, ..)| key == c));
        chosen.map_or_else(|| tint(name), |(.., rgb)| *rgb)
    }

    /// Puts a note in a folder, or in none (a quick note).
    pub fn put(&mut self, note: Id, folder: Option<&str>) {
        match folder {
            Some(folder) if self.names.iter().any(|n| n == folder) => {
                self.of.insert(note, folder.to_owned());
            }
            _ => {
                self.of.remove(&note);
            }
        }
    }
}

fn item(store: Store) -> String {
    format!("polybius-note-folders-{}", store.me_id())
}

/// The folders as this device keeps them.
pub fn read(store: Store) -> Folders {
    web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .and_then(|s| s.get_item(&item(store)).ok().flatten())
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default()
}

/// Keeps the folders on this device.
pub fn write(store: Store, folders: &Folders) {
    if let (Some(storage), Ok(json)) =
        (web_sys::window().and_then(|w| w.local_storage().ok().flatten()), serde_json::to_string(folders))
    {
        let _ = storage.set_item(&item(store), &json);
    }
    store.note_folders_changed.update(|n| *n = n.wrapping_add(1));
}

/// Puts a note in a folder from outside the notes' view (a new note, once the server has given it its id).
pub fn put_kept(store: Store, note: Id, folder: Option<&str>, shown: Option<Signal<Folders>>) {
    let mut folders = read(store);
    folders.put(note, folder);
    write(store, &folders);
    if let Some(shown) = shown.filter(|s| s.is_alive()) {
        shown.set(folders);
    }
}

/// What a folder's menu does.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Rename,
    Color,
    Delete,
}

/// A folder held, whose colour is being chosen: its name, and the element its menu stands by.
type Coloring = Signal<Option<(String, web_sys::Element)>>;

/// The name being written: a new folder's, or a folder's new one.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Naming {
    New,
    Rename(String),
}

/// Makes or renames a folder with the name written, keeps it, and opens a folder just made (the one renamed stays
/// open under its new name).
fn named(store: Store, folders: Signal<Folders>, shown: Signal<Option<String>>, what: Naming, name: &str) {
    let mut next = folders.get_clone_untracked();
    let done = match &what {
        Naming::New => next.make(name),
        Naming::Rename(from) => next.rename(from, name),
    };
    if !done {
        return;
    }
    write(store, &next);
    folders.set(next);
    let name = name.trim().to_owned();
    match what {
        Naming::New => shown.set(Some(name)),
        Naming::Rename(from) => {
            if shown.get_clone_untracked().as_deref() == Some(from.as_str()) {
                shown.set(Some(name));
            }
        }
    }
}

/// Deletes a folder once the person says so (its notes go back to the quick notes).
fn delete_asked(store: Store, folders: Signal<Folders>, shown: Signal<Option<String>>, name: &str) {
    let asked = crate::i18n::trf("Delete the folder {name}? Its notes go back to Quick notes.", &[("name", &name)]);
    if !web_sys::window().and_then(|w| w.confirm_with_message(&asked).ok()).unwrap_or(false) {
        return;
    }
    let mut next = folders.get_clone_untracked();
    next.delete(name);
    write(store, &next);
    folders.set(next);
    if shown.get_clone_untracked().as_deref() == Some(name) {
        shown.set(None);
    }
}

/// A field where a folder's name is written: Enter keeps it, Escape (or leaving it empty) gives up.
fn name_field(value: String, done: impl Fn(Option<String>) + Clone + 'static) -> View {
    let input = create_node_ref();
    on_mount(move || {
        if let Some(input) = input.try_get().and_then(|n| n.dyn_into::<web_sys::HtmlInputElement>().ok()) {
            let _ = input.focus();
            input.select();
        }
    });
    let left = done.clone();
    let on_key = move |e: web_sys::KeyboardEvent| {
        if e.key() == "Enter" && !e.is_composing() {
            e.prevent_default();
            done(Some(crate::ui::input_value(&e)));
        } else if e.key() == "Escape" {
            e.prevent_default();
            done(None);
        }
    };
    view! {
        input(
            r#ref=input,
            class="note-folder-field",
            r#type="text",
            value=value,
            placeholder=tr("Folder name"),
            aria-label=tr("Folder name"),
            enterkeyhint="done",
            autocomplete="off",
            on:keydown=on_key,
            on:click=|e: web_sys::MouseEvent| e.stop_propagation(),
            on:blur=move |e: web_sys::FocusEvent| {
                let value = e
                    .target()
                    .and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok())
                    .map(|i| i.value())
                    .unwrap_or_default();
                left((!value.trim().is_empty()).then_some(value));
            },
        )
    }
}

/// A folder's menu (rename, colour, delete), from the folder held or right-clicked.
fn folder_actions(
    anchor: web_sys::Element,
    name: String,
    naming: Signal<Option<Naming>>,
    menu: Signal<Option<(String, web_sys::Element)>>,
    coloring: Coloring,
    delete: impl Fn(&str) + 'static,
) -> View {
    let choices = vec![
        Choice::new(Action::Rename, tr("Rename")).with_icon("pen"),
        Choice::new(Action::Color, tr("Colour")).with_icon("palette"),
        Choice::new(Action::Delete, tr("Delete the folder")).with_icon("trash-bin-minimalistic"),
    ];
    let held = anchor.clone();
    let pick = move |action| match action {
        Action::Rename => naming.set(Some(Naming::Rename(name.clone()))),
        Action::Color => coloring.set(Some((name.clone(), held.clone()))),
        Action::Delete => delete(&name),
    };
    crate::menu::anchored(anchor, tr("The folder's actions"), choices, 0, pick, move || menu.set(None))
}

/// The colours a folder may be given, each with its swatch, the folder's own checked; one picked is kept.
fn color_menu(store: Store, folders: Signal<Folders>, coloring: Coloring) -> View {
    let Some((name, anchor)) = coloring.get_clone() else { return view! {} };
    untrack(|| {
        let tint = folders.with_untracked(|f| f.tint(Some(&name)));
        let lit = COLORS.iter().position(|(.., rgb)| *rgb == tint).unwrap_or(0);
        let choices = COLORS
            .iter()
            .enumerate()
            .map(|(i, (key, label, rgb))| {
                let choice = Choice::new(*key, tr(label)).with_swatch(rgb);
                if i == lit { choice.with_icon("check") } else { choice }
            })
            .collect();
        let pick = move |key: &'static str| {
            let mut next = folders.get_clone_untracked();
            next.paint(&name, key);
            write(store, &next);
            folders.set(next);
        };
        crate::menu::anchored(anchor, tr("The folder's colour"), choices, lit, pick, move || coloring.set(None))
    })
}

// ====================================================================================================================
// The folders' view, pulled up from the strip.
// ====================================================================================================================

/// How far a finger goes before a pull is taken for one (rather than a tap, or the strip scrolled sideways).
const TAKE_PX: f64 = 10.0;
/// How much of the way a pull must go for the view to come (or, pulled down, to go) once the finger lifts.
const SETTLE: f64 = 0.2;

/// The folders' view: whether it is up, and how far it is pulled while a finger moves it (0 down, 1 up).
#[derive(Clone, Copy)]
pub struct Sheet {
    pub up: Signal<bool>,
    pub pull: Signal<Option<f64>>,
}

impl Sheet {
    pub fn new() -> Self {
        Self { up: create_signal(false), pull: create_signal(None) }
    }

    /// How far up it stands now.
    pub fn progress(&self) -> f64 {
        self.pull.get().unwrap_or(if self.up.get() { 1.0 } else { 0.0 })
    }
}

/// How far a finger goes for a whole pull: half the window's height.
fn span() -> f64 {
    web_sys::window().and_then(|w| w.inner_height().ok()).and_then(|h| h.as_f64()).map_or(400.0, |h| (h * 0.5).max(200.0))
}

/// A finger's pull on the strip (up) or on the folders' view (down): where it started, and whether it was taken.
#[derive(Clone, Copy)]
struct Pull {
    from: Signal<Option<(f64, f64)>>,
    taken: Signal<bool>,
}

impl Pull {
    fn new() -> Self {
        Self { from: create_signal(None), taken: create_signal(false) }
    }

    fn start(&self, e: &web_sys::TouchEvent, may: bool) {
        let one = crate::quick_search::fingers(e) == Some(1.0);
        self.from.set(if one && may { crate::quick_search::spot(e) } else { None });
        self.taken.set(false);
    }

    /// The way pulled (up when `up`) so far, as a part of the whole; none while the finger has not gone far enough, or
    /// goes sideways (the strip scrolls then) or the other way.
    fn moved(&self, e: &web_sys::TouchEvent, up: bool) -> Option<f64> {
        let (from, now) = (self.from.get_untracked()?, crate::quick_search::spot(e)?);
        let (dx, dy) = (now.0 - from.0, if up { from.1 - now.1 } else { now.1 - from.1 });
        if !self.taken.get_untracked() {
            if dx.abs() < TAKE_PX && dy.abs() < TAKE_PX {
                return None;
            }
            if dy <= dx.abs() {
                self.from.set(None);
                return None;
            }
            self.taken.set(true);
        }
        e.prevent_default();
        Some((dy / span()).clamp(0.0, 1.0))
    }

    fn end(&self) -> bool {
        self.from.set(None);
        self.taken.replace(false)
    }
}

/// A folder as the folders' view shows it: its name (none: the quick notes), how many notes it holds, and the start
/// of its latest two (on the papers that stand out of it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Card {
    pub name: Option<String>,
    pub count: usize,
    pub peeks: Vec<String>,
}

/// A folder's tint, the same for the same name: one of a few soft colours (the quick notes, a grey).
fn tint(name: Option<&str>) -> &'static str {
    const TINTS: [&str; 6] = ["236 186 214", "240 196 168", "178 208 180", "170 200 236", "200 186 236", "226 210 170"];
    match name {
        None => "196 198 206",
        Some(name) => {
            let sum = name.chars().fold(0u32, |sum, c| sum.wrapping_mul(31).wrapping_add(c as u32));
            TINTS[sum as usize % TINTS.len()]
        }
    }
}

/// How many notes, said.
fn count_text(count: usize) -> String {
    if count == 1 { tr("1 note").to_owned() } else { crate::i18n::trf("{count} notes", &[("count", &count)]) }
}

/// The folders' view, over the notes: a field that finds a folder by its name, a ⋮ that makes a folder or edits them
/// (renamed, deleted), then the folders, three across a phone, each drawn as a folder of frosted glass with its latest
/// notes standing out of it, its name and how many notes it holds under it. A folder tapped opens it and the view goes
/// down; pulled down from its top (or its handle tapped, or Escape), it goes down too.
pub fn sheet_view(
    store: Store,
    folders: Signal<Folders>,
    shown: Signal<Option<String>>,
    cards: ReadSignal<Vec<Card>>,
    sheet: Sheet,
) -> View {
    let query = create_signal(String::new());
    let editing = create_signal(false);
    let naming = create_signal(None::<Naming>);
    let menu = create_signal(None::<(String, web_sys::Element)>);
    let more = create_signal(None::<web_sys::Element>);
    let scroller = create_node_ref();
    let pull = Pull::new();
    let down = move || {
        sheet.up.set(false);
        editing.set(false);
        naming.set(None);
    };
    // The search starts empty each time the view comes up.
    create_effect(move || {
        if sheet.up.get() {
            untrack(|| query.set(String::new()));
        }
    });
    let found = create_memo(move || {
        let words = query.with(|q| q.trim().to_lowercase());
        cards.with(|all| {
            all.iter()
                .filter(|c| words.is_empty() || c.name.as_deref().unwrap_or(tr("Quick notes")).to_lowercase().contains(&words))
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    let at_top = move || {
        scroller.try_get().and_then(|n| n.dyn_into::<web_sys::Element>().ok()).is_none_or(|e| e.scroll_top() <= 0)
    };
    let on_start = move |e: web_sys::TouchEvent| {
        let on_field = e
            .target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
            .is_some_and(|t| t.closest("input").ok().flatten().is_some());
        pull.start(&e, sheet.up.get_untracked() && !on_field && at_top());
    };
    let on_move = move |e: web_sys::TouchEvent| {
        if let Some(part) = pull.moved(&e, false) {
            sheet.pull.set(Some(1.0 - part));
        }
    };
    let on_end = move |_: web_sys::TouchEvent| {
        if pull.end() {
            let at = sheet.pull.get_untracked().unwrap_or(1.0);
            sheet.pull.set(None);
            if at < 1.0 - SETTLE {
                down();
            }
        }
    };
    let delete = move |name: &str| delete_asked(store, folders, shown, name);
    let card = move |card: Card| {
        let name = card.name.clone();
        let label = name.clone().unwrap_or_else(|| tr("Quick notes").to_owned());
        let style = {
            let name = name.clone();
            move || format!("--tint: {}", folders.with(|f| f.tint(name.as_deref())))
        };
        let papers: Vec<View> = card
            .peeks
            .iter()
            .take(2)
            .enumerate()
            .map(|(i, words)| {
                let (class, words) = (if i == 0 { "folder-paper one" } else { "folder-paper two" }, words.clone());
                view! { span(class=class) { (words) } }
            })
            .collect();
        let count = count_text(card.count);
        let open_it = {
            let name = name.clone();
            move |_: web_sys::MouseEvent| {
                if editing.get_untracked() {
                    return;
                }
                shown.set(name.clone());
                down();
            }
        };
        let held = {
            let name = name.clone();
            move |e: web_sys::MouseEvent| {
                e.prevent_default();
                let Some(name) = name.clone() else { return };
                if let Some(at) = e.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) {
                    menu.set(Some((name, at)));
                }
            }
        };
        let renaming = {
            let name = name.clone();
            move || name.is_some() && naming.with(|n| matches!(n, Some(Naming::Rename(from)) if Some(from) == name.as_ref()))
        };
        let title = {
            let label = label.clone();
            move || {
                if renaming() {
                    let what = naming.get_clone_untracked();
                    untrack(|| {
                        name_field(label.clone(), move |written| {
                            naming.set(None);
                            if let (Some(what), Some(written)) = (what.clone(), written) {
                                named(store, folders, shown, what, &written);
                            }
                        })
                    })
                } else {
                    let label = label.clone();
                    view! { span(class="folder-name") { (label) } }
                }
            }
        };
        let tools = match name.clone() {
            Some(name) => {
                let (again, gone) = (name.clone(), name);
                view! {
                    (if editing.get() {
                        let (again, gone) = (again.clone(), gone.clone());
                        view! {
                            span(class="folder-tools") {
                                button(
                                    r#type="button",
                                    class="btn btn-icon btn-small btn-glass",
                                    aria-label=tr("Rename"),
                                    on:click=move |_| naming.set(Some(Naming::Rename(again.clone()))),
                                ) { (icon("pen", "h-4 w-4")) }
                                button(
                                    r#type="button",
                                    class="btn btn-icon btn-small btn-glass",
                                    aria-label=tr("Delete the folder"),
                                    on:click=move |_| delete(&gone),
                                ) { (icon("trash-bin-minimalistic", "h-4 w-4")) }
                            }
                        }
                    } else {
                        view! {}
                    })
                }
            }
            None => view! {},
        };
        let aria = format!("{label}, {count}");
        view! {
            div(class="folder-card", role="listitem") {
                button(
                    r#type="button",
                    class="folder-open",
                    aria-label=aria,
                    on:click=open_it,
                    on:contextmenu=held,
                )
                div(class="folder-art", style=style, aria-hidden="true") {
                    span(class="folder-back") {}
                    (papers)
                    span(class="folder-front") {}
                }
                (tools)
                div(class="folder-caption") {
                    (title)
                    span(class="folder-count") { (count) }
                }
            }
        }
    };
    let list = move || {
        let views: Vec<View> = found.get_clone().into_iter().map(card).collect();
        View::from(views)
    };
    let adding = move || {
        if naming.with(|n| *n == Some(Naming::New)) {
            untrack(|| {
                view! {
                    div(class="folder-card", role="listitem") {
                        div(class="folder-art", style=format!("--tint: {}", tint(Some(""))), aria-hidden="true") {
                            span(class="folder-back") {}
                            span(class="folder-front") {}
                        }
                        div(class="folder-caption") {
                            (name_field(String::new(), move |written| {
                                naming.set(None);
                                if let Some(written) = written {
                                    named(store, folders, shown, Naming::New, &written);
                                    shown.set(None);
                                }
                            }))
                        }
                    }
                }
            })
        } else {
            view! {}
        }
    };
    let more_menu = move || match more.get_clone() {
        Some(anchor) => untrack(|| {
            #[derive(Clone, Copy, PartialEq, Eq)]
            enum More {
                New,
                Edit,
            }
            let mut choices = vec![Choice::new(More::New, tr("New folder")).with_icon("add-circle")];
            if folders.with_untracked(|f| !f.names.is_empty()) {
                choices.push(Choice::new(More::Edit, tr("Edit the folders")).with_icon("pen"));
            }
            let pick = move |choice| match choice {
                More::New => naming.set(Some(Naming::New)),
                More::Edit => editing.set(true),
            };
            crate::menu::anchored(anchor, tr("Folders"), choices, 0, pick, move || more.set(None))
        }),
        None => view! {},
    };
    let coloring: Coloring = create_signal(None);
    let actions = move || match menu.get_clone() {
        Some((name, anchor)) => untrack(|| folder_actions(anchor, name, naming, menu, coloring, delete)),
        None => view! {},
    };
    let colors = move || color_menu(store, folders, coloring);
    let on_key = move |e: web_sys::KeyboardEvent| {
        if e.key() == "Escape" && naming.with_untracked(Option::is_none) {
            e.prevent_default();
            down();
        }
    };
    view! {
        div(
            class=move || {
                let shown = sheet.up.get() || sheet.pull.with(Option::is_some);
                let mut class = String::from("folders-sheet");
                if shown { class.push_str(" shown") }
                if sheet.pull.with(Option::is_some) { class.push_str(" pulled") }
                class
            },
            role="dialog",
            aria-label=tr("Folders"),
            "inert"=move || crate::ui::inert(!sheet.up.get()),
            on:touchstart=on_start,
            on:touchmove=on_move,
            on:touchend=on_end,
            on:touchcancel=on_end,
            on:keydown=on_key,
        ) {
            div(
                r#ref=scroller,
                class="folders-scroll pl-[var(--edge-left,var(--space))] pr-[var(--edge-right,var(--space))]",
                // (It keeps room for Polybius's own keyboard itself, under the search that rises with it: styles.css.)
                data-keyboard-room="own",
            ) {
                div(class="mx-auto w-full max-w-[60rem]") {
                    div(class=move || if editing.get() { "folders-grid editing" } else { "folders-grid" }, role="list", aria-label=tr("Folders")) {
                        (list)
                        (adding)
                    }
                    (if found.with(Vec::is_empty) && naming.with(Option::is_none) {
                        view! { p(class="py-2 text-center text-sm text-muted") { (tr("No folder by that name")) } }
                    } else {
                        view! {}
                    })
                }
            }
            // The handle floats at the top, and the search at the foot, each over a blur that the folders pass under
            // (styles.css).
            div(class="folders-blur upper", data-blur="to top", aria-hidden="true")
            div(class="folders-top", data-size-var="--folders-top") {
                button(r#type="button", class="folders-handle", aria-label=tr("Back to the notes"), on:click=move |_| down()) {
                    span {}
                }
            }
            div(class="folders-blur lower", data-blur="to bottom", aria-hidden="true")
            div(
                class="folders-foot pl-[var(--edge-left,var(--space))] pr-[var(--edge-right,var(--space))]",
                data-size-var="--folders-foot",
            ) {
                div(class="mx-auto w-full max-w-[60rem]") {
                    div(class="folders-bar") {
                        label(class="folders-search") {
                            (icon("magnifier", "h-5 w-5 flex-none text-muted"))
                            input(
                                r#type="search",
                                placeholder=tr("Search"),
                                aria-label=tr("Search the folders"),
                                enterkeyhint="search",
                                autocomplete="off",
                                bind:value=query,
                            )
                        }
                        (if editing.get() {
                            view! {
                                button(r#type="button", class="btn btn-glass btn-small folders-done", on:click=move |_| editing.set(false)) {
                                    (tr("Done"))
                                }
                            }
                        } else {
                            view! {
                                button(
                                    r#type="button",
                                    class="btn btn-icon folders-more",
                                    aria-label=tr("Make or edit folders"),
                                    title=tr("Make or edit folders"),
                                    on:click=move |e: web_sys::MouseEvent| {
                                        more.set(e.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()));
                                    },
                                ) { (icon("menu-dots-vertical", "h-5 w-5")) }
                            }
                        })
                    }
                }
            }
        }
        (more_menu)
        (actions)
        (colors)
    }
}

/// The strip of folders at the notes' foot, over a blur that sets it apart from the notes passing behind: Quick
/// notes, then each folder, the one shown (`shown`, none for Quick notes) underlined, then a button that brings the
/// folders' view up, as a swipe up from the strip does (it follows the finger). A tap opens a folder; held, its menu
/// (rename, delete).
pub fn strip(store: Store, folders: Signal<Folders>, shown: Signal<Option<String>>, sheet: Sheet) -> View {
    let naming = create_signal(None::<Naming>);
    let menu = create_signal(None::<(String, web_sys::Element)>);
    let scroller = create_node_ref();
    // Whether more of the strip is hidden to the left or to the right (each end fades out then).
    let ends = create_signal((false, false));
    let measure = move || {
        let Some(element) = scroller.try_get().and_then(|n| n.dyn_into::<web_sys::Element>().ok()) else { return };
        let left = element.scroll_left();
        let more = element.scroll_width() - element.client_width() - left;
        ends.set((left > 1, more > 1));
    };
    on_mount(move || {
        gloo_timers::callback::Timeout::new(60, measure).forget();
    });
    create_effect(move || {
        folders.track();
        naming.track();
        gloo_timers::callback::Timeout::new(30, move || {
            if ends.is_alive() {
                measure();
            }
        })
        .forget();
    });
    // The folder just opened comes into view.
    create_effect(move || {
        shown.track();
        gloo_timers::callback::Timeout::new(30, move || {
            let Some(element) = scroller.try_get().and_then(|n| n.dyn_into::<web_sys::Element>().ok()) else { return };
            if let Ok(Some(tab)) = element.query_selector("[aria-selected=\"true\"]") {
                let options = web_sys::ScrollIntoViewOptions::new();
                options.set_block(web_sys::ScrollLogicalPosition::Nearest);
                options.set_inline(web_sys::ScrollLogicalPosition::Nearest);
                options.set_behavior(web_sys::ScrollBehavior::Smooth);
                tab.scroll_into_view_with_scroll_into_view_options(&options);
            }
        })
        .forget();
    });

    let pull = Pull::new();
    let on_start = move |e: web_sys::TouchEvent| pull.start(&e, !sheet.up.get_untracked() && naming.with_untracked(Option::is_none));
    let on_move = move |e: web_sys::TouchEvent| {
        if let Some(part) = pull.moved(&e, true) {
            sheet.pull.set(Some(part));
        }
    };
    let on_end = move |_: web_sys::TouchEvent| {
        if pull.end() {
            let at = sheet.pull.get_untracked().unwrap_or(0.0);
            sheet.pull.set(None);
            if at > SETTLE {
                sheet.up.set(true);
            }
        }
    };

    let tab = move |name: Option<String>| {
        let selected = {
            let name = name.clone();
            move || shown.with(|o| *o == name)
        };
        let label = name.clone().unwrap_or_else(|| tr("Quick notes").to_owned());
        let pick = {
            let name = name.clone();
            move |_: web_sys::MouseEvent| shown.set(name.clone())
        };
        let held = {
            let name = name.clone();
            move |e: web_sys::MouseEvent| {
                let Some(name) = name.clone() else { return };
                e.prevent_default();
                if let Some(button) = e.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) {
                    menu.set(Some((name, button)));
                }
            }
        };
        let renaming = {
            let name = name.clone();
            move || name.is_some() && naming.with(|n| matches!(n, Some(Naming::Rename(from)) if Some(from) == name.as_ref()))
        };
        view! {
            (if renaming() {
                let what = naming.get_clone_untracked();
                untrack(|| {
                    name_field(label.clone(), move |written| {
                        naming.set(None);
                        if let (Some(what), Some(written)) = (what.clone(), written) {
                            named(store, folders, shown, what, &written);
                        }
                    })
                })
            } else {
                let (label, pick, held, selected) = (label.clone(), pick.clone(), held.clone(), selected.clone());
                view! {
                    button(
                        r#type="button",
                        role="tab",
                        class="note-folder",
                        aria-selected=move || selected().to_string(),
                        on:click=pick,
                        on:contextmenu=held,
                    ) { (label) }
                }
            })
        }
    };
    let tabs = move || {
        let names = folders.with(|f| f.names.clone());
        let mut views = vec![tab(None)];
        views.extend(names.into_iter().map(|n| tab(Some(n))));
        View::from(views)
    };
    let coloring: Coloring = create_signal(None);
    let actions = move || match menu.get_clone() {
        Some((name, anchor)) => untrack(|| {
            folder_actions(anchor, name, naming, menu, coloring, move |name| delete_asked(store, folders, shown, name))
        }),
        None => view! {},
    };
    let colors = move || color_menu(store, folders, coloring);
    view! {
        div(
            class=move || {
                let (left, right) = ends.get();
                format!("note-folders{}{}", if left { " more-left" } else { "" }, if right { " more-right" } else { "" })
            },
            on:touchstart=on_start,
            on:touchmove=on_move,
            on:touchend=on_end,
            on:touchcancel=on_end,
        ) {
            div(r#ref=scroller, class="note-folders-scroll", role="tablist", aria-label=tr("Folders"), on:scroll=move |_| measure()) {
                (tabs)
                button(
                    r#type="button",
                    class="note-folder-add",
                    aria-label=tr("All the folders"),
                    title=tr("All the folders"),
                    on:click=move |_| sheet.up.set(true),
                ) { (icon("folders", "h-4 w-4")) }
            }
            span(class="note-folders-fog left", aria-hidden="true") { span {} span {} }
            span(class="note-folders-fog right", aria-hidden="true") { span {} span {} }
        }
        (actions)
        (colors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_are_made_renamed_and_deleted_with_their_notes() {
        let mut f = Folders::default();
        assert!(f.make(" Polybius "));
        assert!(!f.make("polybius"), "a name is taken whatever its case");
        assert!(!f.make("  "));
        assert!(f.make("Idées"));
        f.put(7, Some("Polybius"));
        f.put(8, Some("Nowhere"));
        assert_eq!(f.folder_of(7), Some("Polybius"));
        assert_eq!(f.folder_of(8), None, "no note goes into a folder that is not there");
        assert!(f.rename("Polybius", "Qualia"));
        assert_eq!(f.folder_of(7), Some("Qualia"));
        assert!(!f.rename("Qualia", "idées"));
        f.delete("Qualia");
        assert_eq!(f.names, vec!["Idées".to_owned()]);
        assert_eq!(f.folder_of(7), None, "its notes are quick notes again");
        f.put(9, Some("Idées"));
        f.put(9, None);
        assert_eq!(f.folder_of(9), None);
    }

    #[test]
    fn a_folder_keeps_the_colour_given_it_through_a_rename_and_loses_it_deleted() {
        let mut f = Folders::default();
        assert!(f.make("Polybius"));
        let own = f.tint(Some("Polybius"));
        f.paint("Polybius", "teal");
        assert_eq!(f.tint(Some("Polybius")), "164 212 208");
        f.paint("Polybius", "no such colour");
        f.paint("Nowhere", "red");
        assert_eq!(f.tint(Some("Polybius")), "164 212 208");
        assert!(!f.colors.contains_key("Nowhere"));
        assert!(f.rename("Polybius", "Qualia"));
        assert_eq!(f.tint(Some("Qualia")), "164 212 208");
        f.delete("Qualia");
        assert!(f.colors.is_empty());
        assert!(f.make("Polybius"));
        assert_eq!(f.tint(Some("Polybius")), own, "made again, it has its own colour back");
        assert!(COLORS.len() >= 8);
        // (What a device kept before colours were chosen still reads.)
        let old: Folders = serde_json::from_str(r#"{"names":["A"],"of":{}}"#).unwrap();
        assert!(old.colors.is_empty());
    }
}
