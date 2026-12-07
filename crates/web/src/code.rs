//! A channel's repository, beside its conversation: its folders and files at a branch or a tag (with its README), its
//! history and each commit with what it changed, its pull requests, and bringing a project in. Also the card a change
//! makes in the conversation.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use polybius_protocol::{
    ChangeKind, CommitDetail, CommitPage, CommitSummary, FileChange, Id, ImportRepository, Push, RefUpdate, RepositoryView,
    Tree, TreeEntry, TreeEntryKind,
};
use sycamore::prelude::*;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::{JsFuture, spawn_local};

use crate::{
    api,
    highlight::{self, Lang},
    i18n::{decimal, plural, tr, trf},
    markdown,
    menu::{Choice, Look},
    store::{CodeView, Pane, Store},
    time,
    ui::{Segment, icon, segmented},
};

/// Something loaded from the server: on its way, here, or the sentence saying why not.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Load<T> {
    Loading,
    Ready(T),
    Failed(String),
}

/// The longest file shown as text, in lines (longer ones download).
const MAX_LINES: usize = 20_000;

pub(crate) fn short(id: &str) -> String {
    id.chars().take(7).collect()
}

pub(crate) fn join(folder: &str, name: &str) -> String {
    if folder.is_empty() { name.to_owned() } else { format!("{folder}/{name}") }
}

pub(crate) fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 8);
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
    out
}

/// A file's size, as the language shown writes it (`1.5 kB`; `1,5 ko` in French).
#[allow(clippy::cast_precision_loss)]
pub(crate) fn size_text(bytes: i64) -> String {
    match bytes {
        b if b < 1024 => trf("{n} B", &[("n", &b)]),
        b if b < 1024 * 1024 => trf("{n} kB", &[("n", &decimal(b as f64 / 1024.0, 1))]),
        b => trf("{n} MB", &[("n", &decimal(b as f64 / (1024.0 * 1024.0), 1))]),
    }
}

/// A sentence of the interface with views in it (a branch's name, a menu): `sentence`, in the language shown, cut at
/// each `{name}` of `slots`, so that each language orders them its own way. The words between are text (a line that
/// lays its pieces out with a gap drops the spaces at their ends); a slot the sentence does not name is left out.
pub(crate) fn sentence_with(sentence: &str, slots: Vec<(&'static str, View)>) -> View {
    let mut slots: Vec<(String, Option<View>)> =
        slots.into_iter().map(|(name, view)| (format!("{{{name}}}"), Some(view))).collect();
    let mut pieces: Vec<View> = Vec::new();
    let mut rest = sentence;
    // The first slot named in what is left, each time.
    while let Some((at, index)) =
        slots.iter().enumerate().filter_map(|(index, (mark, _))| rest.find(mark.as_str()).map(|at| (at, index))).min()
    {
        if at > 0 {
            let words = rest[..at].to_owned();
            pieces.push(view! { (words) });
        }
        rest = &rest[at + slots[index].0.len()..];
        if let Some(view) = slots[index].1.take() {
            pieces.push(view);
        }
    }
    if !rest.is_empty() {
        let words = rest.to_owned();
        pieces.push(view! { (words) });
    }
    view! { (pieces) }
}

/// When something happened: the time today, else the day and the time.
pub(crate) fn when(at: i64) -> String {
    match time::day_of(at) {
        time::Day::Today => time::clock(at),
        _ => format!("{}, {}", time::day(at), time::clock(at)),
    }
}

pub(crate) fn blob_url(channel: Id, rev: &str, path: &str) -> String {
    crate::api::ws_path(&format!(
        "/api/channels/{channel}/repository/blob?rev={}&path={}",
        markdown::encode(rev),
        markdown::encode(path)
    ))
}

/// A file of the repository to download (one file: a repository is never copied whole).
fn download_url(channel: Id, rev: &str, path: &str) -> String {
    format!("{}&download=true", blob_url(channel, rev, path))
}

fn lower_ends(name: &str, endings: &[&str]) -> bool {
    let lower = name.to_lowercase();
    endings.iter().any(|e| lower.ends_with(e))
}

fn is_image(name: &str) -> bool {
    lower_ends(name, &[".png", ".jpg", ".jpeg", ".gif", ".webp", ".svg", ".avif"])
}

pub(crate) fn is_markdown(name: &str) -> bool {
    lower_ends(name, &[".md", ".markdown"])
}

fn is_readme(name: &str) -> bool {
    matches!(name.to_lowercase().as_str(), "readme.md" | "readme.markdown" | "readme" | "readme.txt")
}

/// Copies text the old way: selected in a hidden text area, then the browser's copy command (for browsers that refuse
/// the clipboard's interface).
fn copy_by_selection(text: &str) -> bool {
    let Some(document) = web_sys::window().and_then(|w| w.document()) else { return false };
    let (Ok(area), Some(body)) = (document.create_element("textarea"), document.body()) else { return false };
    let Ok(area) = area.dyn_into::<web_sys::HtmlTextAreaElement>() else { return false };
    area.set_value(text);
    let _ = area.set_attribute("readonly", "");
    let _ = area.set_attribute("style", "position:fixed;top:0;left:0;opacity:0;pointer-events:none");
    if body.append_child(&area).is_err() {
        return false;
    }
    area.select();
    let copied = js_sys::Reflect::get(&document, &JsValue::from_str("execCommand"))
        .ok()
        .and_then(|f| f.dyn_into::<js_sys::Function>().ok())
        .and_then(|exec| exec.call1(&document, &JsValue::from_str("copy")).ok())
        .and_then(|done| done.as_bool())
        .unwrap_or(false);
    area.remove();
    copied
}

/// Copies text, and says so (`copied`: the sentence that says it was, in the language shown).
pub fn copy(store: Store, text: String, copied: &'static str) {
    copy_then(text, move |done: bool| {
        store.notice.set(Some(if done {
            copied.to_owned()
        } else {
            tr("This browser would not copy it: select it and copy it instead.").to_owned()
        }));
    });
}

/// How long a check stands in place of a copy button's icon once it copied, in milliseconds (`copy_shown`).
const COPIED_MS: u32 = 1_500;

/// Copies text, and says so by a check in place of its button's icon for a moment (`shown`, true meanwhile), then does
/// `after`; or says that the browser would not copy it.
pub fn copy_shown(store: Store, text: String, shown: Signal<bool>, after: impl FnOnce() + 'static) {
    copy_then(text, move |done| {
        if !done {
            store.notice.set(Some(tr("This browser would not copy it: select it and copy it instead.").into()));
            return;
        }
        if !shown.is_alive() {
            return;
        }
        shown.set(true);
        spawn_local(async move {
            gloo_timers::future::TimeoutFuture::new(COPIED_MS).await;
            if shown.is_alive() {
                shown.set(false);
            }
            after();
        });
    });
}

/// A pill showing `label` and the icon `glyph` (its classes: `class`, `.sha` and those of its place), as a commit's id
/// and a ticket's are: pressed, it copies what `text` gives and says so as `copy_shown` does, a check in place of its icon
/// and its title (`title`) saying it is done (`done`) meanwhile.
pub fn copy_pill(
    store: Store,
    class: &'static str,
    label: String,
    glyph: &'static str,
    title: &'static str,
    done: &'static str,
    text: impl Fn() -> String + 'static,
) -> View {
    let shown = create_signal(false);
    let said = move || if shown.get() { done } else { title };
    view! {
        button(r#type="button", class=class, title=said, aria-label=said, on:click=move |_| copy_shown(store, text(), shown, || {})) {
            (label) (if shown.get() { icon("check-circle", "h-3 w-3") } else { icon(glyph, "h-3 w-3") })
        }
    }
}

/// Copies text, then tells `said` whether it was.
pub fn copy_then(text: String, said: impl FnOnce(bool) + 'static) {
    let Some(window) = web_sys::window() else { return said(false) };
    let clipboard = js_sys::Reflect::get(&window.navigator(), &JsValue::from_str("clipboard")).ok().filter(JsValue::is_object);
    let write = clipboard
        .as_ref()
        .and_then(|c| js_sys::Reflect::get(c, &JsValue::from_str("writeText")).ok())
        .and_then(|f| f.dyn_into::<js_sys::Function>().ok());
    let promise = match (clipboard, write) {
        (Some(clipboard), Some(write)) => write.call1(&clipboard, &JsValue::from_str(&text)).ok(),
        _ => None,
    };
    let Some(promise) = promise else {
        said(copy_by_selection(&text));
        return;
    };
    spawn_local(async move {
        let copied = JsFuture::from(js_sys::Promise::from(promise)).await.is_ok();
        said(copied || copy_by_selection(&text));
    });
}

/// Opens the conversation's repository on `view` (at the branch `rev`, if given), if it still has one hosted here: a
/// push's card outlives the repository it was made in.
pub(crate) fn open_code(store: Store, view: CodeView, rev: Option<String>) {
    if !hosts_code(store) {
        store.notice.set(Some(tr("This channel's repository was removed.").into()));
        return;
    }
    if rev.is_some() {
        store.code_rev.set(rev);
    }
    store.code_return.set(None);
    store.code.set(view);
    show_in_files(store);
}

/// Shows the repository (whatever `code` says) in the Files pane, in place of a note.
pub(crate) fn show_in_files(store: Store) {
    store.open_path.set(None);
    store.files_repo.set(true);
    store.pane.set(Pane::Folder);
}

/// Whether the open conversation still has a repository hosted here.
pub(crate) fn hosts_code(store: Store) -> bool {
    store
        .current
        .get_untracked()
        .and_then(|id| store.channel(id))
        .and_then(|c| c.repository)
        .is_some()
}

/// Follows a link clicked in a repository's document: one to a file or a folder of the repository opens it here,
/// any other as everywhere else.
fn follow(store: Store, e: web_sys::MouseEvent) {
    let href = e
        .target()
        .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
        .and_then(|el| el.closest("a").ok().flatten())
        .and_then(|a| a.get_attribute("href"))
        .unwrap_or_default();
    let Some(target) = href.strip_prefix("#code:") else {
        crate::notes::follow_link(e);
        return;
    };
    e.prevent_default();
    let target = js_sys::decode_uri_component(target).map(String::from).unwrap_or_else(|_| target.to_owned());
    store.code.set(match target.strip_suffix('/') {
        Some(folder) => CodeView::Files { path: folder.to_owned() },
        None if target.is_empty() => CodeView::Files { path: String::new() },
        None => CodeView::File { path: target },
    });
}

/// What the pane shows, as a whole.
#[derive(Clone, Debug, PartialEq)]
enum Shape {
    None,
    Loading,
    Failed(String),
    Empty,
    Browse,
}

/// The conversation's repository, inside the Files pane's content: a code file, a folder of any branch, the history,
/// a commit, the pull requests.
pub fn repository(store: Store) -> View {
    let Some(channel) = store.current.get_untracked() else { return view! {} };
    let repository = create_selector(move || store.channel(channel).and_then(|c| c.repository));
    let info = create_signal(Load::<RepositoryView>::Loading);
    // A note saves as one types: the repository is read again once this channel's files have been quiet a while, so
    // the history open is not rebuilt at each keystroke.
    let files_settled = create_signal(0u32);
    {
        let pending: Rc<RefCell<Option<gloo_timers::callback::Timeout>>> = Rc::default();
        let seen = Cell::new(store.folder_changed.get_clone_untracked());
        let seen_save = Cell::new(store.note_saved.get_clone_untracked());
        create_effect(move || {
            let (change, save) = (store.folder_changed.get_clone(), store.note_saved.get_clone());
            let new_change = change != seen.replace(change.clone()) && change.is_some_and(|(id, _)| id == channel);
            let new_save = save != seen_save.replace(save.clone()) && save.is_some_and(|(id, _)| id == channel);
            if !new_change && !new_save {
                return;
            }
            *pending.borrow_mut() = Some(gloo_timers::callback::Timeout::new(8_000, move || {
                if files_settled.is_alive() {
                    files_settled.update(|n| *n += 1);
                }
            }));
        });
    }
    // Read when it opens, and again after each push; of answers that cross, only the latest request's counts.
    let asked = create_signal(0u32);
    create_effect(move || {
        store.code_version.track();
        // The Files pane's commits too (notes saved, files uploaded), once their saves have paused.
        files_settled.track();
        let hosted = repository.with(Option::is_some);
        if !hosted {
            return;
        }
        let request = asked.get_untracked() + 1;
        asked.set(request);
        spawn_local(async move {
            let loaded = api::get::<RepositoryView>(&format!("/api/channels/{channel}/repository")).await;
            if info.is_alive() && asked.get_untracked() == request {
                info.set(match loaded {
                    Ok(view) => Load::Ready(view),
                    Err(e) => Load::Failed(e.message),
                });
            }
        });
    });
    let shape = create_selector(move || match repository.get_clone() {
        None => Shape::None,
        Some(_) => info.with(|i| match i {
            Load::Loading => Shape::Loading,
            Load::Failed(m) => Shape::Failed(m.clone()),
            Load::Ready(v) if v.branches.is_empty() && v.tags.is_empty() => Shape::Empty,
            Load::Ready(_) => Shape::Browse,
        }),
    });
    let body = move || match shape.get_clone() {
        Shape::None => notice(tr("No repository yet"), tr("It is being made: open the channel again in a moment.")),
        Shape::Loading => view! { p(class="m-auto p-3 text-sm text-faint") { (tr("Opening the repository…")) } },
        Shape::Failed(message) => notice(tr("The repository could not be opened"), &message),
        Shape::Empty => untrack(|| empty(store, channel, info)),
        Shape::Browse => untrack(|| browser(store, channel, info)),
    };
    view! {
        div(class="flex min-h-0 flex-1 flex-col") {
            // (Browsing, the way back is in the browser's own bar, which would cover this one.)
            button(r#type="button", class=move || if shape.with(|s| matches!(s, Shape::Browse)) { "hidden" } else { "btn btn-small m-1 mb-0 w-fit md:hidden" }, on:click=move |_| store.files_repo.set(false)) {
                (icon("alt-arrow-left", "h-4 w-4")) (tr("Files"))
            }
            (body())
        }
    }
}

fn notice(title: &'static str, text: &str) -> View {
    let text = text.to_owned();
    view! {
        div(class="m-auto max-w-sm space-y-1/3 p-3 text-center") {
            p(class="text-base font-semibold tracking-tight") { (title) }
            p(class="text-sm text-muted") { (text) }
        }
    }
}

fn empty(store: Store, channel: Id, info: Signal<Load<RepositoryView>>) -> View {
    // Its first file is written from here, or a project kept elsewhere is brought in, once. It goes on the branch HEAD
    // names, the repository's main branch.
    let writing = create_selector(move || store.code.with(|v| matches!(v, CodeView::Edit { .. })));
    let main = move || {
        info.with_untracked(|i| match i {
            Load::Ready(view) => view.head.clone().or_else(|| view.default_branch.clone()),
            _ => None,
        })
        .unwrap_or_else(|| "dev".into())
    };
    let body = move || {
        if writing.get() {
            return untrack(|| {
                let editor = crate::edit::editor(store, channel, info, main(), None, String::new());
                view! { div(class="mx-auto max-w-3xl pt-1") { (editor) } }
            });
        }
        let import = untrack(|| import_form(store, channel, Some(info)));
        view! {
            div(class="mx-auto max-w-xl space-y-2") {
                div(class="space-y-1/3") {
                    h2(class="text-xl font-semibold tracking-tight") { (tr("An empty repository")) }
                    p(class="text-sm text-muted") {
                        (tr("Write its first file here, or bring in a project kept elsewhere. It lives on this server only, and every change is said in the channel."))
                    }
                }
                button(r#type="button", class="btn btn-primary", on:click=move |_| store.code.set(CodeView::Edit { branch: main(), path: None, folder: String::new() })) {
                    (icon("file-add", "h-[18px] w-[18px]")) (tr("Write the first file"))
                }
                (import)
            }
        }
    };
    view! {
        div(class="min-h-0 flex-1 overflow-y-auto p-2 sm:p-4", data-scroll-edges="fade") {
            (body())
        }
    }
}

/// A project kept elsewhere (on GitHub, say), brought into the empty repository once: its branches and tags with their
/// history, from its HTTPS address, with a token if it is private (used for this import only, never kept).
pub(crate) fn import_form(store: Store, channel: Id, info: Option<Signal<Load<RepositoryView>>>) -> View {
    let url = create_signal(String::new());
    let token = create_signal(String::new());
    let busy = create_signal(false);
    let error = create_signal(None::<String>);
    let import = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        if busy.get_untracked() || url.with_untracked(|u| u.trim().is_empty()) {
            return;
        }
        let secret = token.get_clone_untracked();
        let form = ImportRepository { url: url.get_clone_untracked(), token: (!secret.trim().is_empty()).then_some(secret) };
        busy.set(true);
        error.set(None);
        spawn_local(async move {
            let done = api::post::<()>(&format!("/api/channels/{channel}/repository/import"), &form).await;
            if !busy.is_alive() {
                return;
            }
            busy.set(false);
            match done {
                Ok(()) => {
                    token.set(String::new());
                    store.notice.set(Some(tr("Imported: what it brought is said in the channel.").into()));
                    // The branches it brought: the repository is read again.
                    if let Some(info) = info
                        && let Ok(view) = api::get::<RepositoryView>(&format!("/api/channels/{channel}/repository")).await
                        && info.is_alive()
                    {
                        info.set(Load::Ready(view));
                    }
                }
                Err(e) => error.set(Some(e.message)),
            }
        });
    };
    let error_line = move || match error.get_clone() {
        Some(message) => view! { p(class="merge-note conflict") { (icon("danger-triangle", "h-4 w-4 shrink-0")) (message) } },
        None => view! {},
    };
    view! {
        form(class="space-y-1 rounded bg-[var(--hover)] p-2", on:submit=import) {
            div(class="space-y-1/3") {
                h3(class="text-sm font-semibold") { (tr("Import a project")) }
                p(class="text-xs text-muted") { (tr("Its branches and their history come in once, from its address, with a token if it is private (used for this import only, never kept), beside what the channel already holds. From then on it lives here, not there.")) }
            }
            input(class="field", r#type="url", inputmode="url", autocapitalize="off", autocomplete="off", "spellcheck"="false", placeholder="https://github.com/team/project", aria-label=tr("The repository's address"), bind:value=url)
            input(class="field", r#type="password", autocomplete="off", placeholder=tr("Token (a private one only)…"), aria-label=tr("A token for a private repository"), bind:value=token)
            (error_line)
            div(class="flex flex-wrap items-center gap-1") {
                button(r#type="submit", class="btn btn-primary", disabled=move || busy.get() || url.with(|u| u.trim().is_empty())) {
                    (icon("import", "h-[18px] w-[18px]")) (move || if busy.get() { tr("Importing…") } else { tr("Import") })
                }
                (move || if busy.get() { view! { span(class="text-xs text-muted") { (tr("A large repository takes a while.")) } } } else { view! {} })
            }
        }
    }
}

fn browser(store: Store, channel: Id, info: Signal<Load<RepositoryView>>) -> View {
    let refs = create_selector(move || {
        info.with(|i| match i {
            Load::Ready(v) => (
                v.default_branch.clone(),
                v.branches.iter().map(|b| (b.name.clone(), b.commit.clone())).collect::<Vec<_>>(),
                v.tags.iter().map(|t| (t.name.clone(), t.commit.clone())).collect::<Vec<_>>(),
            ),
            _ => (None, Vec::new(), Vec::new()),
        })
    });
    // The branch or tag shown: the one picked, else the default branch (else the latest tag).
    // A picked one that no longer exists (deleted by a push) is let go.
    let rev = create_selector(move || {
        let picked = store.code_rev.get_clone();
        refs.with(|(default, branches, tags)| {
            picked
                .filter(|p| branches.iter().chain(tags).any(|(n, _)| n == p))
                .or_else(|| default.clone())
                .or_else(|| tags.first().map(|t| t.0.clone()))
        })
        .unwrap_or_else(|| "HEAD".into())
    });
    // And the commit it points to: a push to it brings what shows up to date.
    let tip = create_selector(move || {
        let rev = rev.get_clone();
        refs.with(|(_, branches, tags)| branches.iter().chain(tags).find(|(n, _)| *n == rev).map(|(_, c)| c.clone()))
    });
    // Files are changed from here only on a branch (a tag stays where it is).
    let is_branch = create_selector(move || {
        let rev = rev.get_clone();
        refs.with(|(_, branches, _)| branches.iter().any(|(n, _)| *n == rev))
    });
    // The repository is the channel: shown by the channel's name, as people write it.
    let name = store.channel(channel).map(|c| c.shown_name().to_owned()).unwrap_or_else(|| {
        info.with_untracked(|i| match i {
            Load::Ready(v) => v.repository.name.clone(),
            _ => String::new(),
        })
    });

    let picker = move || {
        // Read out first: no view is made while a signal is being read.
        let (branches, tags) = refs.with(|(_, branches, tags)| (branches.clone(), tags.clone()));
        // Headings only when there are both.
        let both = !branches.is_empty() && !tags.is_empty();
        let mut choices: Vec<Choice<String>> = branches
            .into_iter()
            .map(|(name, _)| {
                let choice = Choice::new(name.clone(), name).with_icon("git-branch");
                if both { choice.under(tr("Branches")) } else { choice }
            })
            .collect();
        choices.extend(tags.into_iter().map(|(name, _)| {
            let choice = Choice::new(name.clone(), name).with_icon("tag");
            if both { choice.under(tr("Tags")) } else { choice }
        }));
        crate::menu::menu(
            choices,
            move || Some(rev.get_clone()),
            move |picked| {
                store.code_rev.set(Some(picked));
                match store.code.get_clone_untracked() {
                    CodeView::Commit { .. } => store.code.set(CodeView::History),
                    // A file being changed stays a draft on its branch; the other branch opens at the same folder.
                    CodeView::Edit { folder, path, .. } => {
                        let folder = path.as_deref().map_or(folder, crate::edit::parent);
                        store.code.set(CodeView::Files { path: folder });
                    }
                    _ => {}
                }
            },
            Look {
                name: tr("Branch or tag"),
                icon: Some("git-branch"),
                placeholder: tr("No branches yet"),
                class: "min-w-0 flex-1 sm:flex-none",
            },
        )
    };
    // A commit opened from a pull request belongs to the pull requests; any other, to the history.
    let from_pull = move || store.code_return.with(|r| matches!(r, Some(CodeView::Pull { .. })));
    let in_history = move || {
        store.code.with(|v| matches!(v, CodeView::History))
            || (store.code.with(|v| matches!(v, CodeView::Commit { .. })) && !from_pull())
    };
    let in_pulls = move || {
        store.code.with(|v| {
            matches!(v, CodeView::Pulls | CodeView::Pull { .. } | CodeView::NewPull { .. } | CodeView::Resolve { .. })
        }) || (store.code.with(|v| matches!(v, CodeView::Commit { .. })) && from_pull())
    };
    // The three sections of the code: its files, its history and its pull requests (0, 1, 2).
    let sections = move || {
        let segments = [
            ("folder", tr("Files"), "code-label"),
            ("history", tr("History"), "code-label"),
            ("git-pull-request", tr("Pull requests"), "code-label wide"),
        ]
        .into_iter()
        .enumerate()
        .map(|(i, (glyph, label, class))| {
            Segment::new(i, view! { (icon(glyph, "h-4 w-4")) span(class=class) { (label) } }).named(label)
        })
        .collect();
        let section = move || {
            Some(if in_pulls() {
                2
            } else if in_history() {
                1
            } else {
                0
            })
        };
        let open = move |i: usize| match i {
            1 => store.code.set(CodeView::History),
            2 => store.code.set(CodeView::Pulls),
            _ => store.code.set(CodeView::Files { path: String::new() }),
        };
        segmented(segments, section, open, "glass-chip shrink-0", tr("Sections"))
    };
    // A push to the branch shown brings the files and the history up to date; the other views read what they show on
    // their own.
    // (Folders and files read again in place, so what is being written there, an upload, a deletion asked, stays.)
    let content = create_selector(move || {
        let view = store.code.get_clone();
        match view {
            CodeView::History => (view, rev.get_clone(), tip.get_clone()),
            CodeView::Files { .. } | CodeView::File { .. } => (view, rev.get_clone(), None),
            _ => (view, String::new(), None),
        }
    });
    let scroller = create_node_ref();
    let last_view = create_signal(None::<CodeView>);
    let pane = move || {
        let (view, at, _) = content.get_clone();
        let branch = untrack(|| is_branch.get()).then(|| at.clone());
        let name = name.clone();
        // Another view starts at its top (only a push to the branch shown keeps where one is).
        if let Some(element) = scroller.try_get().and_then(|n| n.dyn_into::<web_sys::Element>().ok())
            && untrack(|| last_view.with(|last| last.as_ref() != Some(&view)))
        {
            element.set_scroll_top(0);
        }
        last_view.set(Some(view.clone()));
        untrack(move || match view {
            CodeView::Files { path } => folder(store, channel, info, name, Place { rev: at, tip, branch }, path),
            CodeView::File { path } => file(store, channel, info, name, Place { rev: at, tip, branch }, path),
            CodeView::History => history(store, channel, at),
            CodeView::Commit { id } => commit(store, channel, id),
            CodeView::Pulls => crate::pulls::list(store, channel),
            CodeView::Pull { id } => crate::pulls::pull(store, channel, id),
            CodeView::NewPull { source, target } => {
                crate::pulls::new_pull(store, channel, info, rev.get_clone_untracked(), source, target)
            }
            CodeView::Edit { branch, path, folder } => crate::edit::editor(store, channel, info, branch, path, folder),
            CodeView::Resolve { id } => crate::resolve::resolver(store, id),
        })
    };

    // What is shown scrolls under the toolbar, through its blur.
    view! {
        div(class="code-toolbar pane-bar top flex items-center gap-1 p-1 sm:px-2", data-size-var="--bar-top") {
            // On a phone, the way back to the files, in the bar (what is shown scrolls under it).
            button(r#type="button", class="btn btn-small btn-icon shrink-0 md:hidden", aria-label=tr("Files"), title=tr("Files"), on:click=move |_| store.files_repo.set(false)) {
                (icon("alt-arrow-left", "h-4 w-4"))
            }
            (picker())
            (sections())
            span(class="flex-1")
            (crate::notes::widen_button(store))
        }
        div(class="pane-blur upper", data-blur="to top", aria-hidden="true")
        div(r#ref=scroller, class="under-bars from-top absolute inset-0 overflow-y-auto overscroll-contain", data-scroll-edges="fade") {
            (pane())
        }
    }
}

/// Where a folder or a file is: the repository's name, then each folder, each a way back.
fn breadcrumb(store: Store, name: &str, path: &str) -> View {
    let mut crumbs = vec![{
        let name = name.to_owned();
        let top = path.is_empty();
        view! {
            button(r#type="button", class=if top { "crumb current" } else { "crumb" }, on:click=move |_| store.code.set(CodeView::Files { path: String::new() })) {
                (icon("code-square", "h-4 w-4")) (name)
            }
        }
    }];
    let parts: Vec<&str> = if path.is_empty() { Vec::new() } else { path.split('/').collect() };
    for (index, part) in parts.iter().enumerate() {
        let target = parts[..=index].join("/");
        let last = index + 1 == parts.len();
        let label = (*part).to_owned();
        crumbs.push(view! { span(class="text-faint") { "/" } });
        crumbs.push(view! {
            button(r#type="button", class=if last { "crumb current" } else { "crumb" }, on:click=move |_| store.code.set(CodeView::Files { path: target.clone() })) {
                (label)
            }
        });
    }
    view! { nav(class="flex min-w-0 flex-wrap items-center gap-1/5 px-1/3", aria-label=tr("Where")) { (crumbs) } }
}

/// The name a party goes by now, else the name git recorded.
fn party_name(store: Store, party: Option<Id>, recorded: &str) -> String {
    party.and_then(|id| store.user(id)).map_or_else(|| recorded.to_owned(), |u| u.display_name)
}

/// Who made a commit, in words: its author, and its committer when another (`Ada, with Claude`: the agent's work, for
/// whoever asked). A party goes by the name they have now.
pub(crate) fn made_by(
    store: Store,
    author: &str,
    author_id: Option<Id>,
    committer: Option<&str>,
    committer_id: Option<Id>,
) -> String {
    let author = party_name(store, author_id, author);
    match committer {
        Some(committer) => trf(
            "{author}, with {committer}",
            &[("author", &author), ("committer", &party_name(store, committer_id, committer))],
        ),
        None => author,
    }
}

/// Who made a commit and when, on a line: the author's picture when they are a party, then the words.
fn byline(store: Store, commit: &CommitSummary, picture: &'static str, class: &'static str) -> View {
    let words = format!(
        "{} · {}",
        made_by(store, &commit.author, commit.author_id, commit.committer.as_deref(), commit.committer_id),
        when(commit.time)
    );
    let picture = match commit.author_id.filter(|id| store.user(*id).is_some()) {
        Some(id) => crate::ui::avatar(store, id, picture),
        None => view! {},
    };
    view! {
        span(class=format!("flex min-w-0 items-center gap-1/3 {class}")) {
            (picture)
            span(class="min-w-0 truncate") { (words) }
        }
    }
}

/// A commit, as a row: its first line, who (with their picture, for a party) and when, and its short id.
pub(crate) fn commit_row(store: Store, commit: CommitSummary) -> View {
    let id = commit.id.clone();
    let sha = short(&commit.id);
    let meta = byline(store, &commit, "h-4 w-4 shrink-0 text-[7px]", "text-xs text-muted");
    let summary = commit.summary;
    view! {
        button(r#type="button", class="commit-row", on:click=move |_| {
            store.code_return.set(Some(store.code.get_clone_untracked()));
            store.code.set(CodeView::Commit { id: id.clone() });
        }) {
            span(class="min-w-0 flex-1") {
                span(class="block truncate text-sm font-medium text-text") { (summary) }
                (meta)
            }
            span(class="sha") { (sha) }
        }
    }
}

fn entry_row(store: Store, folder: &str, entry: &TreeEntry) -> View {
    let path = join(folder, &entry.name);
    let (glyph, target) = match entry.kind {
        TreeEntryKind::Folder => ("folder", Some(CodeView::Files { path })),
        TreeEntryKind::File => ("file-text", Some(CodeView::File { path })),
        TreeEntryKind::Link => ("link", Some(CodeView::File { path })),
        TreeEntryKind::Submodule => ("box", None),
    };
    let size = match (entry.kind, entry.size) {
        (TreeEntryKind::File, Some(size)) => size_text(size),
        (TreeEntryKind::Submodule, _) => tr("another repository").to_owned(),
        _ => String::new(),
    };
    let name_class = if entry.kind == TreeEntryKind::Folder {
        "min-w-0 flex-1 truncate font-medium text-text"
    } else {
        "min-w-0 flex-1 truncate text-text"
    };
    let name = entry.name.clone();
    let inert = target.is_none();
    view! {
        button(r#type="button", class="row-pill h-10", disabled=inert, on:click=move |_| if let Some(target) = target.clone() { store.code.set(target) }) {
            (icon(glyph, "h-[18px] w-[18px] shrink-0 opacity-70"))
            span(class=name_class) { (name) }
            span(class="shrink-0 text-xs tabular-nums text-faint") { (size) }
        }
    }
}

/// Where the files shown are: the branch or tag, the commit it points to (a push moves it, and what shows is read
/// again), and the branch they may be changed on (none on a tag).
struct Place {
    rev: String,
    tip: ReadSignal<Option<String>>,
    branch: Option<String>,
}

fn folder(store: Store, channel: Id, info: Signal<Load<RepositoryView>>, name: String, place: Place, path: String) -> View {
    let Place { rev, tip, branch } = place;
    let tree = create_signal(Load::<Tree>::Loading);
    let readme = create_signal(None::<String>);
    // Read when it opens, and again when a push moves the branch; of answers that cross, only the latest counts.
    let asked = create_signal(0u32);
    {
        let (rev, path) = (rev.clone(), path.clone());
        create_effect(move || {
            tip.track();
            let request = asked.get_untracked() + 1;
            asked.set(request);
            let (rev, path) = (rev.clone(), path.clone());
            spawn_local(async move {
                let url = format!(
                    "/api/channels/{channel}/repository/tree?rev={}&path={}",
                    markdown::encode(&rev),
                    markdown::encode(&path)
                );
                let loaded = api::get::<Tree>(&url).await;
                let current = move || tree.is_alive() && asked.get_untracked() == request;
                if !current() {
                    return;
                }
                let readme_path = loaded.as_ref().ok().and_then(|t| {
                    t.entries.iter().find(|e| e.kind == TreeEntryKind::File && is_readme(&e.name)).map(|e| join(&path, &e.name))
                });
                tree.set(match loaded {
                    Ok(tree) => Load::Ready(tree),
                    Err(e) => Load::Failed(e.message),
                });
                let Some(file) = readme_path else {
                    readme.set(None);
                    return;
                };
                if let Ok(bytes) = api::get_bytes(&blob_url(channel, &rev, &file)).await
                    && current()
                {
                    let text = String::from_utf8_lossy(&bytes);
                    readme.set(Some(if is_markdown(&file) {
                        markdown::render_repo(&text, &markdown::RepoContext { channel_id: channel, rev: &rev, folder: &path })
                    } else {
                        format!("<pre>{}</pre>", escape(&text))
                    }));
                }
            });
        });
    }
    let crumbs = breadcrumb(store, &name, &path);
    // On a branch: a file written new here, or files uploaded (each picked once, by name).
    let picked = create_signal(Vec::<crate::edit::Picked>::new());
    let has_picked = create_selector(move || picked.with(|p| !p.is_empty()));
    let actions = match branch.clone() {
        Some(branch) => {
            let folder_path = path.clone();
            view! {
                div(class="flex shrink-0 items-center gap-1/2") {
                    button(r#type="button", class="btn btn-small btn-glass", aria-label=tr("New file"), title=tr("New file"), on:click=move |_| {
                        store.code.set(CodeView::Edit { branch: branch.clone(), path: None, folder: folder_path.clone() });
                    }) {
                        (icon("file-add", "h-4 w-4")) span(class="hidden sm:inline") { (tr("New file")) }
                    }
                    label(class="btn btn-small btn-glass cursor-pointer focus-within:bg-[var(--hover)]", title=tr("Upload files")) {
                        (icon("upload-minimalistic", "h-4 w-4")) span(class="hidden sm:inline") { (tr("Upload")) }
                        input(r#type="file", multiple=true, class="sr-only", aria-label=tr("Upload files"), on:change=move |e: web_sys::Event| {
                            let Some(input) = e.target().and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok()) else { return };
                            let names = tree.with_untracked(|t| match t {
                                Load::Ready(t) => t.entries.iter().filter(|e| e.kind != TreeEntryKind::Folder).map(|e| e.name.clone()).collect(),
                                _ => Vec::new(),
                            });
                            let more = crate::edit::picked_from(&input, &names);
                            picked.update(|list| {
                                for item in more {
                                    list.retain(|old| old.name != item.name);
                                    list.push(item);
                                }
                            });
                        })
                    }
                }
            }
        }
        None => view! {},
    };
    let upload_panel = {
        let (branch, folder_path) = (branch.clone(), path.clone());
        move || {
            let Some(branch) = branch.clone().filter(|_| has_picked.get()) else { return view! {} };
            let folder_path = folder_path.clone();
            untrack(move || crate::edit::uploads(store, channel, info, branch, tip, folder_path, picked))
        }
    };
    let listing = move || match tree.get_clone() {
        Load::Loading => view! { p(class="px-1 py-2 text-sm text-faint") { (tr("Loading…")) } },
        Load::Failed(message) => view! { p(class="px-1 py-2 text-sm text-muted") { (message) } },
        Load::Ready(tree) => {
            let last = match tree.last {
                Some(commit) => {
                    let row = commit_row(store, commit);
                    view! { div(class="listing-head") { (row) } }
                }
                None => view! {},
            };
            let up = if tree.path.is_empty() {
                view! {}
            } else {
                let parent = tree.path.rsplit_once('/').map(|(p, _)| p.to_owned()).unwrap_or_default();
                view! {
                    button(r#type="button", class="row-pill h-10", on:click=move |_| store.code.set(CodeView::Files { path: parent.clone() })) {
                        (icon("alt-arrow-left", "h-[18px] w-[18px] shrink-0 opacity-70")) span(class="text-muted") { ".." }
                    }
                }
            };
            let rows = tree.entries.iter().map(|e| entry_row(store, &tree.path, e)).collect::<Vec<_>>();
            view! {
                div(class="listing") {
                    (last)
                    div(class="space-y-1/5 p-1/2") { (up) (rows) }
                }
            }
        }
    };
    let readme_view = move || match readme.get_clone() {
        Some(html) => view! {
            article(class="readme note-body", dangerously_set_inner_html=html, on:click=move |e| follow(store, e))
        },
        None => view! {},
    };
    view! {
        div(class="space-y-1 px-1 pb-2 sm:px-1") {
            div(class="flex items-center gap-1") {
                div(class="min-w-0 flex-1") { (crumbs) }
                (actions)
            }
            (upload_panel())
            (listing())
            (readme_view())
        }
    }
}

/// What a file holds, once read.
#[derive(Clone, Debug, PartialEq)]
enum Content {
    Text(String),
    Binary,
}

fn file(store: Store, channel: Id, info: Signal<Load<RepositoryView>>, name: String, place: Place, path: String) -> View {
    crate::pinned_files::record_recent(store, channel, path.clone());
    let Place { rev, tip, branch } = place;
    let file_name = path.rsplit('/').next().unwrap_or(&path).to_owned();
    let crumbs = breadcrumb(store, &name, &path);
    // Whether it was read as text (only text is edited here), and whether its deletion is being asked.
    let textual = create_signal(false);
    let asking = create_signal(false);
    let actions = match branch.clone() {
        Some(branch) => {
            let key = (channel, branch.clone(), path.clone());
            let has_draft = create_selector(move || store.code_drafts.with(|d| d.contains_key(&key)));
            let edit_path = path.clone();
            let edit = move || {
                if !textual.get() {
                    return view! {};
                }
                let (branch, path) = (branch.clone(), edit_path.clone());
                view! {
                    button(r#type="button", class="btn btn-small btn-glass", on:click=move |_| {
                        let folder = crate::edit::parent(&path);
                        store.code.set(CodeView::Edit { branch: branch.clone(), path: Some(path.clone()), folder });
                    }) {
                        (icon("pen", "h-4 w-4")) (if has_draft.get() { tr("Continue editing") } else { tr("Edit") })
                    }
                }
            };
            view! {
                (edit())
                button(r#type="button", class="btn btn-small btn-icon btn-glass", aria-label=tr("Delete"), title=tr("Delete"), aria-pressed=move || asking.get().to_string(), on:click=move |_| asking.set(!asking.get())) {
                    (icon("trash-bin-minimalistic", "h-4 w-4"))
                }
            }
        }
        None => view! {},
    };
    let download = download_url(channel, &rev, &path);
    let pin_btn = crate::pinned_files::pin_button(store, channel, path.clone());
    let header = {
        let file_name = file_name.clone();
        view! {
            div(class="flex flex-wrap items-center gap-1 px-1/3") {
                (icon("file-text", "h-5 w-5 opacity-70"))
                h2(class="min-w-0 flex-1 truncate text-base font-semibold tracking-tight") { (file_name) }
                (actions)
                (pin_btn)
                a(class="btn btn-small btn-icon btn-glass", href=download, download="", aria-label=tr("Download"), title=tr("Download")) {
                    (icon("download-minimalistic", "h-4 w-4"))
                }
            }
        }
    };
    let deleting = {
        let (branch, path) = (branch.clone(), path.clone());
        move || {
            let Some(branch) = branch.clone().filter(|_| asking.get()) else { return view! {} };
            let path = path.clone();
            untrack(move || crate::edit::deletion(store, channel, info, branch, tip, path, asking))
        }
    };
    if is_image(&file_name) {
        // At the commit shown, so a push that changes it shows the new one.
        let src = move || blob_url(channel, &tip.get_clone().unwrap_or_else(|| rev.clone()), &path);
        let alt = file_name.clone();
        return view! {
            div(class="space-y-1 px-1 pb-2 sm:px-1") {
                (crumbs)
                (header)
                (deleting())
                div(class="code-image") { img(src=src, alt=alt) }
            }
        };
    }
    let content = create_signal(Load::<Content>::Loading);
    let rendered = create_signal(is_markdown(&file_name));
    // Read when it opens, and again when a push moves the branch; of answers that cross, only the latest counts.
    let asked = create_signal(0u32);
    {
        let (rev, path) = (rev.clone(), path.clone());
        create_effect(move || {
            tip.track();
            let request = asked.get_untracked() + 1;
            asked.set(request);
            let url = blob_url(channel, &rev, &path);
            let (folder_rev, folder_path) = (rev.clone(), path.clone());
            spawn_local(async move {
                let loaded = api::get_bytes(&url).await;
                if !content.is_alive() || asked.get_untracked() != request {
                    return;
                }
                if loaded.as_ref().is_err_and(|e| e.status == 404) {
                    // A link may name a folder: if it is one, it opens as one.
                    let tree = format!(
                        "/api/channels/{channel}/repository/tree?rev={}&path={}",
                        markdown::encode(&folder_rev),
                        markdown::encode(&folder_path)
                    );
                    if api::get::<Tree>(&tree).await.is_ok() && content.is_alive() {
                        store.code.set(CodeView::Files { path: folder_path });
                        return;
                    }
                }
                if content.is_alive() {
                    let text = loaded.as_ref().is_ok_and(|bytes| !bytes[..bytes.len().min(8000)].contains(&0));
                    textual.set(text);
                    content.set(match loaded {
                        Ok(_) if !text => Load::Ready(Content::Binary),
                        Ok(bytes) => Load::Ready(Content::Text(String::from_utf8_lossy(&bytes).into_owned())),
                        Err(e) => Load::Failed(e.message),
                    });
                }
            });
        });
    }
    let markdown_file = is_markdown(&file_name);
    let lang = Lang::from_path(&file_name);
    let toggle = if markdown_file {
        view! {
            (segmented(vec![Segment::new(true, tr("Rendered")), Segment::new(false, tr("Source"))], move || Some(rendered.get()), move |r| rendered.set(r), "glass-chip", tr("Show")))
        }
    } else {
        view! {}
    };
    let body = move || match content.get_clone() {
        Load::Loading => view! { p(class="px-1 py-2 text-sm text-faint") { (tr("Loading…")) } },
        Load::Failed(message) => view! { p(class="px-1 py-2 text-sm text-muted") { (message) } },
        Load::Ready(Content::Binary) => view! {
            p(class="px-1 py-2 text-sm text-muted") { (tr("A binary file: download it to open it.")) }
        },
        Load::Ready(Content::Text(text)) if markdown_file && rendered.get() => {
            let folder = path.rsplit_once('/').map(|(folder, _)| folder).unwrap_or_default();
            let html = markdown::render_repo(&text, &markdown::RepoContext { channel_id: channel, rev: &rev, folder });
            view! { article(class="readme note-body", dangerously_set_inner_html=html, on:click=move |e| follow(store, e)) }
        }
        Load::Ready(Content::Text(text)) => source(&text, lang),
    };
    view! {
        div(class="space-y-1 px-1 pb-2 sm:px-1") {
            (crumbs)
            (header)
            (deleting())
            (toggle)
            (body())
        }
    }
}

/// Renders a repository code/text file standalone on its main branch (`HEAD`), for the Files pill's full-stage window.
pub(crate) fn standalone_file(store: Store, channel: Id, path: String) -> View {
    let rev = "HEAD".to_owned();
    let file_name = path.rsplit('/').next().unwrap_or(&path).to_owned();
    let download = download_url(channel, &rev, &path);
    let content = create_signal(Load::<Content>::Loading);
    {
        let url = blob_url(channel, &rev, &path);
        spawn_local(async move {
            let loaded = api::get_bytes(&url).await;
            if !content.is_alive() {
                return;
            }
            let text = loaded.as_ref().is_ok_and(|bytes| !bytes[..bytes.len().min(8000)].contains(&0));
            content.set(match loaded {
                Ok(_) if !text => Load::Ready(Content::Binary),
                Ok(bytes) => Load::Ready(Content::Text(String::from_utf8_lossy(&bytes).into_owned())),
                Err(e) => Load::Failed(e.message),
            });
        });
    }
    let lang = Lang::from_path(&file_name);
    let body = move || match content.get_clone() {
        Load::Loading => view! { p(class="px-2 py-2 text-sm text-faint") { (tr("Loading…")) } },
        Load::Failed(message) => view! { p(class="px-2 py-2 text-sm text-muted") { (message) } },
        Load::Ready(Content::Binary) => {
            let href = download.clone();
            view! {
                div(class="space-y-2 px-2 py-2") {
                    p(class="text-sm text-muted") { (tr("A binary file: download it to open it.")) }
                    a(class="btn btn-glass w-fit", href=href, download="") {
                        (icon("download-minimalistic", "h-[18px] w-[18px]")) (tr("Download"))
                    }
                }
            }
        }
        Load::Ready(Content::Text(text)) => source(&text, lang),
    };
    let _ = store;
    view! {
        div(class="absolute inset-0 overflow-y-auto overflow-x-hidden overscroll-contain p-2") {
            (body)
        }
    }
}

/// A text file with its line numbers, highlighted in `lang` if it is known.
fn source(text: &str, lang: Option<Lang>) -> View {
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() > MAX_LINES {
        return view! { p(class="px-1 py-2 text-sm text-muted") { (tr("This file is too long to show here: download it to read it.")) } };
    }
    let numbers = (1..=lines.len().max(1)).map(|n| n.to_string()).collect::<Vec<_>>().join("\n");
    let code = highlight::to_html(&lines.join("\n"), lang);
    view! {
        div(class="code-view") {
            pre(class="numbers", aria-hidden="true") { (numbers) }
            pre(class="lines", dangerously_set_inner_html=code)
        }
    }
}

fn history(store: Store, channel: Id, rev: String) -> View {
    let commits = create_signal(Vec::<CommitSummary>::new());
    let more = create_signal(false);
    let state = create_signal(Load::<()>::Loading);
    let load = move |skip: usize, rev: String| {
        state.set(Load::Loading);
        spawn_local(async move {
            let url = format!("/api/channels/{channel}/repository/commits?rev={}&skip={skip}", markdown::encode(&rev));
            let loaded = api::get::<CommitPage>(&url).await;
            if !commits.is_alive() {
                return;
            }
            match loaded {
                Ok(page) => {
                    more.set(page.more);
                    commits.update(|list| list.extend(page.commits));
                    state.set(Load::Ready(()));
                }
                Err(e) => state.set(Load::Failed(e.message)),
            }
        });
    };
    load(0, rev.clone());
    let rows = move || {
        let mut rows = Vec::new();
        let mut last_day: Option<i64> = None;
        for commit in commits.get_clone() {
            if last_day.is_none_or(|day| !time::same_day(day, commit.time)) {
                let label = time::day(commit.time);
                rows.push(view! { p(class="day-pill glass-chip") { (label) } });
                last_day = Some(commit.time);
            }
            rows.push(commit_row(store, commit));
        }
        rows
    };
    let footer = move || match state.get_clone() {
        Load::Loading => view! { p(class="py-2 text-center text-sm text-faint") { (tr("Loading…")) } },
        Load::Failed(message) => view! { p(class="py-2 text-center text-sm text-muted") { (message) } },
        Load::Ready(()) if more.get() => {
            let rev = rev.clone();
            view! {
                div(class="flex justify-center py-1") {
                    button(r#type="button", class="btn btn-glass btn-small", on:click=move |_| load(commits.with_untracked(Vec::len), rev.clone())) {
                        (tr("Older commits"))
                    }
                }
            }
        }
        Load::Ready(()) => view! {},
    };
    view! {
        div(class="space-y-1/5 px-1 pb-2 sm:px-1") {
            (rows())
            (footer())
        }
    }
}

fn commit(store: Store, channel: Id, id: String) -> View {
    let detail = create_signal(Load::<CommitDetail>::Loading);
    {
        let id = id.clone();
        spawn_local(async move {
            let loaded = api::get::<CommitDetail>(&format!("/api/channels/{channel}/repository/commits/{id}")).await;
            if detail.is_alive() {
                detail.set(match loaded {
                    Ok(commit) => Load::Ready(commit),
                    Err(e) => Load::Failed(e.message),
                });
            }
        });
    }
    let back = view! {
        button(r#type="button", class="btn btn-small", on:click=move |_| {
            let back = store.code_return.get_clone_untracked().filter(|v| !matches!(v, CodeView::Commit { .. }));
            store.code.set(back.unwrap_or(CodeView::History));
        }) {
            (icon("alt-arrow-left", "h-4 w-4"))
            (match store.code_return.get_clone_untracked() {
                Some(CodeView::Pull { .. }) => tr("Pull request"),
                Some(CodeView::Files { .. } | CodeView::File { .. }) => tr("Files"),
                _ => tr("History"),
            })
        }
    };
    let body = move || match detail.get_clone() {
        Load::Loading => view! { p(class="px-1 py-2 text-sm text-faint") { (tr("Loading…")) } },
        Load::Failed(message) => view! { p(class="px-1 py-2 text-sm text-muted") { (message) } },
        Load::Ready(commit) => untrack(|| commit_body(store, commit)),
    };
    view! {
        div(class="space-y-2 px-1 pb-3 sm:px-2") {
            (back)
            (body())
        }
    }
}

fn commit_body(store: Store, commit: CommitDetail) -> View {
    let added: i64 = commit.files.iter().filter_map(|f| f.additions).sum();
    let removed: i64 = commit.files.iter().filter_map(|f| f.deletions).sum();
    let count = commit.files.len();
    let stats = plural(count, "{n} file changed", "{n} files changed");
    let meta = byline(
        store,
        &CommitSummary {
            id: commit.id.clone(),
            summary: String::new(),
            author: commit.author.clone(),
            time: commit.time,
            committer: commit.committer.clone(),
            author_id: commit.author_id,
            committer_id: commit.committer_id,
        },
        "h-5 w-5 shrink-0 text-[8px]",
        "text-xs text-muted",
    );
    let message = if commit.body.is_empty() {
        view! {}
    } else {
        let body = commit.body.clone();
        view! { p(class="whitespace-pre-wrap text-sm leading-relaxed text-muted") { (body) } }
    };
    let id = commit.id.clone();
    let sha = short(&commit.id);
    let parents = commit
        .parents
        .iter()
        .map(|parent| {
            let (target, label) = (parent.clone(), short(parent));
            view! { button(r#type="button", class="sha", title=tr("Its parent"), on:click=move |_| store.code.set(CodeView::Commit { id: target.clone() })) { (label) } }
        })
        .collect::<Vec<_>>();
    let parents_view = if parents.is_empty() {
        view! { span(class="text-xs text-faint") { (tr("The first commit")) } }
    } else {
        let after = sentence_with(tr("after {commits}"), vec![("commits", view! { (parents) })]);
        view! { span(class="flex items-center gap-1/3 text-xs text-faint") { (after) } }
    };
    let truncated = if commit.truncated {
        view! { p(class="hint mt-0") { (tr("Some changes are too long to show here: clone the repository to see them all.")) } }
    } else {
        view! {}
    };
    let files = commit.files.into_iter().map(file_change).collect::<Vec<_>>();
    let summary = commit.summary;
    let id_pill = copy_pill(store, "sha", sha, "copy", tr("Copy the commit's id"), tr("Copied"), move || id.clone());
    view! {
        div(class="space-y-1") {
            h2(class="text-lg font-semibold leading-snug tracking-tight") { (summary) }
            (message)
            div(class="flex flex-wrap items-center gap-x-1 gap-y-1/2") {
                (meta)
                (id_pill)
                (parents_view)
            }
        }
        div(class="flex flex-wrap items-center gap-1 text-xs") {
            span(class="text-muted") { (stats) }
            span(class="diff-count add") { "+" (added.to_string()) }
            span(class="diff-count del") { "−" (removed.to_string()) }
        }
        (truncated)
        div(class="space-y-1") { (files) }
    }
}

/// How a file changed, in a word (said of a file: the words mean other things elsewhere).
fn change_label(kind: ChangeKind) -> &'static str {
    crate::i18n::in_context(match kind {
        ChangeKind::Added => tr("file|Added"),
        ChangeKind::Modified => tr("file|Changed"),
        ChangeKind::Deleted => tr("file|Deleted"),
        ChangeKind::Renamed => tr("file|Moved"),
        ChangeKind::Copied => tr("file|Copied"),
        ChangeKind::Retyped => tr("file|Retyped"),
    })
}

/// A file a commit changed: its name, how, its counts, and its patch (long ones folded).
pub(crate) fn file_change(change: FileChange) -> View {
    let lines = change.patch.as_deref().map_or(0, |p| p.lines().count());
    let open = create_signal(lines > 0 && lines <= 400);
    let has_patch = change.patch.is_some();
    let head = file_head(&change, open, has_patch, view! {});
    let (patch, path) = (change.patch, change.path);
    let body = move || {
        if !open.get() {
            return view! {};
        }
        // Highlighted when it opens.
        let html = patch.as_deref().map(|patch| crate::review::patch_html(patch, &path)).unwrap_or_default();
        view! { div(class="diff", dangerously_set_inner_html=html) }
    };
    view! {
        section(class="diff-file") {
            (head)
            (body())
        }
    }
}

/// The head of a file changed: how it changed, its name, `badge` (its comments, say), its counts, and the button that
/// folds its patch.
pub(crate) fn file_head(change: &FileChange, open: Signal<bool>, has_patch: bool, badge: View) -> View {
    let path = match &change.old_path {
        Some(old) => format!("{old} → {}", change.path),
        None => change.path.clone(),
    };
    let label = change_label(change.kind);
    let counts = match (change.additions, change.deletions) {
        (Some(a), Some(d)) => view! {
            span(class="diff-count add") { "+" (a.to_string()) }
            span(class="diff-count del") { "−" (d.to_string()) }
        },
        _ => view! { span(class="text-xs text-faint") { (tr("binary")) } },
    };
    let toggle = move |_| {
        if has_patch {
            open.set(!open.get());
        }
    };
    view! {
        button(r#type="button", class="diff-head", aria-expanded=move || open.get().to_string(), disabled=!has_patch, on:click=toggle) {
            span(class="change-kind") { (label) }
            span(class="min-w-0 flex-1 truncate text-left font-mono text-[13px]") { (path) }
            (badge)
            (counts)
            (if has_patch {
                view! { span(class=if open.get() { "chevron open" } else { "chevron" }) { (icon("alt-arrow-down", "h-4 w-4")) } }
            } else {
                view! {}
            })
        }
    }
}

/// What one branch or tag of a push did, in a sentence in the language shown: `{name}` stands for the branch or the
/// tag, and `{commit}` for the commit it now points to, when that is said.
fn update_words(update: &RefUpdate) -> String {
    let n = update.total;
    match (&update.before, &update.after, update.tag) {
        (_, None, true) => tr("Deleted the tag {name}").to_owned(),
        (_, None, false) => tr("Deleted the branch {name}").to_owned(),
        (_, Some(_), true) => tr("Tagged {name} at {commit}").to_owned(),
        (None, Some(_), false) if n == 0 => tr("Created the branch {name}").to_owned(),
        (None, Some(_), false) => plural(n, "Created {name} with {n} commit", "Created {name} with {n} commits"),
        (Some(_), Some(_), false) if update.forced && n == 0 => tr("Force-pushed {name} back to {commit}").to_owned(),
        (Some(_), Some(_), false) if n == 0 => tr("Moved {name} to {commit}").to_owned(),
        (Some(_), Some(_), false) if update.forced => {
            plural(n, "Force-pushed {n} commit to {name}", "Force-pushed {n} commits to {name}")
        }
        (Some(_), Some(_), false) => plural(n, "Pushed {n} commit to {name}", "Pushed {n} commits to {name}"),
    }
}

/// How many of a push's commits its card lists (the rest are a tap away, in the history).
const CARD_COMMITS: usize = 5;

/// The card a push makes in its channel's conversation: per branch or tag, what happened and the commits it brought,
/// each opening in the repository. Posted as from its commits' author (`poster`), it says quietly who committed them
/// when another (the agent, for whoever asked).
pub fn push_card(store: Store, push: &Push, poster: Id) -> View {
    let updates = push
        .refs
        .iter()
        .map(|update| {
            let words = match &push.merged {
                Some(_) => tr("Merged into {name}").to_owned(),
                None => update_words(update),
            };
            // A merge made in Polybius names its pull request, a way to it.
            let merged = match &push.merged {
                Some(pull) => {
                    let (id, label) = (pull.id, format!("#{} {}", pull.number, pull.title));
                    view! {
                        button(r#type="button", class="push-pull", on:click=move |_| open_code(store, CodeView::Pull { id }, None)) {
                            (icon("git-pull-request", "h-4 w-4 shrink-0")) span(class="truncate") { (label) }
                        }
                    }
                }
                None => view! {},
            };
            let name = update.name.clone();
            let glyph = if update.tag { "tag" } else { "git-branch" };
            // The branch the commits are on, for their history (none for a tag, or a branch deleted).
            let rev = (update.after.is_some() && !update.tag).then(|| update.name.clone());
            // Who committed the poster's commits, when another: once for the branch when the same for all it lists,
            // else on each commit.
            let shown = &update.commits[..update.commits.len().min(CARD_COMMITS)];
            let with = |commit: &CommitSummary| {
                commit
                    .committer
                    .as_deref()
                    .filter(|_| commit.author_id == Some(poster))
                    .map(|committer| trf("with {name}", &[("name", &party_name(store, commit.committer_id, committer))]))
            };
            let withs: Vec<Option<String>> = shown.iter().map(with).collect();
            let common = match withs.first() {
                Some(Some(first)) if withs.iter().all(|w| w.as_ref() == Some(first)) => Some(first.clone()),
                _ => None,
            };
            let with_all = match &common {
                Some(words) => {
                    let words = words.clone();
                    view! { span(class="text-faint") { (words) } }
                }
                None => view! {},
            };
            let at = match (&update.after, update.tag, update.total) {
                (Some(after), true, _) | (Some(after), false, 0) if update.before.is_some() || update.tag => {
                    let (target, label, rev) = (after.clone(), short(after), rev.clone());
                    view! {
                        button(r#type="button", class="sha", on:click=move |_| open_code(store, CodeView::Commit { id: target.clone() }, rev.clone())) {
                            (label)
                        }
                    }
                }
                _ => view! {},
            };
            let commits = shown
                .iter()
                .zip(withs)
                .map(|(commit, with)| {
                    let (target, sha, summary, rev) = (commit.id.clone(), short(&commit.id), commit.summary.clone(), rev.clone());
                    let with = match with.filter(|_| common.is_none()) {
                        Some(words) => view! { span(class="shrink-0 text-faint") { (words) } },
                        None => view! {},
                    };
                    view! {
                        li {
                            button(r#type="button", class="push-commit", on:click=move |_| open_code(store, CodeView::Commit { id: target.clone() }, rev.clone())) {
                                span(class="sha") { (sha) }
                                span(class="min-w-0 flex-1 truncate") { (summary) }
                                (with)
                            }
                        }
                    }
                })
                .collect::<Vec<_>>();
            let hidden = update.total - update.commits.len().min(CARD_COMMITS) as i64;
            let more = if hidden > 0 && rev.is_some() {
                let label = plural(hidden, "and {n} more commit", "and {n} more commits");
                view! {
                    li {
                        button(r#type="button", class="push-commit text-muted", on:click=move |_| open_code(store, CodeView::History, rev.clone())) {
                            (label)
                        }
                    }
                }
            } else {
                view! {}
            };
            let list = if commits.is_empty() {
                view! {}
            } else {
                view! { ul(class="space-y-1/5") { (commits) (more) } }
            };
            // The sentence, with the branch's name in it, and the commit it points to where it says so (else after it).
            let name = view! { span(class="ref-name") { (name) } };
            let sentence = if words.contains("{commit}") {
                sentence_with(&words, vec![("name", name), ("commit", at)])
            } else {
                let said = sentence_with(&words, vec![("name", name)]);
                view! { (said) (at) }
            };
            view! {
                div(class="space-y-1/2") {
                    (merged)
                    p(class="flex flex-wrap items-center gap-1/2 text-sm text-text") {
                        (icon(glyph, "h-4 w-4 opacity-70"))
                        (sentence)
                        (with_all)
                    }
                    (list)
                }
            }
        })
        .collect::<Vec<_>>();
    let more = if push.more > 0 {
        let label = plural(push.more, "and {n} more branch or tag", "and {n} more branches and tags");
        view! { p(class="text-sm text-muted") { (label) } }
    } else {
        view! {}
    };
    view! { div(class="push-card") { (updates) (more) } }
}
