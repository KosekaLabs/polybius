//! Changing a hosted repository's files from Polybius, for whoever has no git at hand (on a phone, say): a file edited
//! or written new in an editor, files uploaded into a folder, a file deleted. Each change is one commit, with a
//! message, to the branch shown or to a new branch that is then proposed in a pull request.

use std::rc::Rc;

use polybius_protocol::{Committed, FileEdit, OldId, NewCommit, RepositoryView, Tree, UploadedBlob};
use sycamore::prelude::*;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    code::{Load, blob_url, is_markdown, join, size_text},
    i18n::{tr, trf},
    markdown,
    store::{CodeView, EditDraft, EditKey, Store},
    ui::icon,
};

/// The largest file edited here, in bytes (a larger one is changed with git).
const MAX_EDIT: usize = 1024 * 1024;
/// The largest file uploaded, in bytes (the server's limit).
const MAX_UPLOAD: f64 = 32.0 * 1024.0 * 1024.0;

/// The folder a path is in (the top: empty).
pub(crate) fn parent(path: &str) -> String {
    path.rsplit_once('/').map(|(folder, _)| folder.to_owned()).unwrap_or_default()
}

fn file_name(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_owned()
}

/// A file's name without its extension (`README` for `README.md`; `.gitignore` stays whole).
fn stem(name: &str) -> &str {
    match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem,
        _ => name,
    }
}

/// A name for a branch: lower case, words joined by `-`.
fn slug(text: &str) -> String {
    let mut slug = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
    }
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() { "change".to_owned() } else { slug.chars().take(40).collect() }
}

/// What the commit box holds: the message, where the commit goes, and what it is doing.
#[derive(Clone, Copy)]
pub(crate) struct Committing {
    pub message: Signal<String>,
    /// Whether the change goes to a new branch, to be proposed.
    pub fresh: Signal<bool>,
    pub new_branch: Signal<String>,
    /// Whether a new branch may be chosen (not for the first commit of an empty repository: there is nothing to
    /// propose it into).
    pub branching: Signal<bool>,
    /// What is under way ("Uploading 2 of 3…"), if anything.
    pub busy: Signal<Option<String>>,
    pub error: Signal<Option<String>>,
}

/// What the person chose in the commit box, read before anything is sent (the box may be gone by the time it is).
struct Choice {
    message: String,
    new_branch: Option<String>,
}

impl Committing {
    pub fn new(store: Store, about: &str) -> Self {
        let username = store.me.with_untracked(|m| m.as_ref().map(|u| u.username.clone()).unwrap_or_default());
        Self {
            message: create_signal(String::new()),
            fresh: create_signal(false),
            new_branch: create_signal(format!("{}/{}", slug(&username), slug(about))),
            branching: create_signal(true),
            busy: create_signal(None),
            error: create_signal(None),
        }
    }

    /// The message (the one suggested if none was written) and the new branch, if one was chosen and named.
    fn choice(self, suggested: String) -> Option<Choice> {
        let typed = self.message.get_clone_untracked();
        let message = if typed.trim().is_empty() { suggested } else { typed };
        let fresh = self.fresh.get_untracked() && self.branching.get_untracked();
        let new_branch = fresh.then(|| self.new_branch.get_clone_untracked().trim().to_owned());
        if new_branch.as_deref() == Some("") {
            self.error.set(Some(tr("Name the new branch.").into()));
            return None;
        }
        self.error.set(None);
        Some(Choice { message, new_branch })
    }

    /// Says what is under way, if the box is still there.
    fn show_busy(self, doing: Option<String>) {
        if self.busy.is_alive() {
            self.busy.set(doing);
        }
    }
}

/// The message, where the commit goes (the branch, or a new one proposed into it), and the button that commits.
#[allow(clippy::too_many_arguments)]
fn commit_box(
    branch: String,
    placeholder: ReadSignal<String>,
    action: &'static str,
    destroys: bool,
    state: Committing,
    ready: ReadSignal<bool>,
    on_commit: Rc<dyn Fn()>,
    on_cancel: Rc<dyn Fn()>,
) -> View {
    let target = branch.clone();
    let proposal = move || {
        if !state.fresh.get() || !state.branching.get() {
            return view! {};
        }
        let hint = trf("A pull request into {branch} opens next, for the channel to review.", &[("branch", &target)]);
        view! {
            div {
                input(class="field font-mono text-sm", aria-label=tr("The new branch's name"), "spellcheck"="false", autocapitalize="off", autocomplete="off", bind:value=state.new_branch)
                p(class="hint") { (hint) }
            }
        }
    };
    let to_branch = trf("To {branch}", &[("branch", &branch)]);
    let places = crate::ui::segmented(
        vec![
            crate::ui::Segment::new(false, view! { (icon("git-branch", "h-4 w-4 shrink-0")) (to_branch) }),
            crate::ui::Segment::new(true, view! { (icon("git-pull-request", "h-4 w-4 shrink-0")) (tr("To a new branch")) }),
        ],
        move || Some(state.fresh.get()),
        move |fresh| state.fresh.set(fresh),
        "glass-chip",
        tr("Where the change goes"),
    );
    let places = view! { div(class=move || if state.branching.get() { "" } else { "hidden" }) { (places) } };
    let error = move || match state.error.get_clone() {
        Some(message) => view! { p(class="merge-note conflict") { (icon("danger-triangle", "h-4 w-4 shrink-0")) (message) } },
        None => view! {},
    };
    let button_class = if destroys { "btn btn-small btn-primary destroy" } else { "btn btn-small btn-primary" };
    view! {
        form(class="commit-box", on:submit=move |e: web_sys::SubmitEvent| {
            e.prevent_default();
            on_commit();
        }) {
            input(class="field", aria-label=tr("What the change is"), placeholder=move || placeholder.get_clone(), maxlength="10000", bind:value=state.message)
            (places)
            (proposal())
            (error())
            div(class="flex items-center justify-end gap-1") {
                button(r#type="button", class="btn btn-small", on:click=move |_| on_cancel()) { (tr("Cancel")) }
                button(r#type="submit", class=button_class, disabled=move || state.busy.with(Option::is_some) || !ready.get()) {
                    (state.busy.get_clone().unwrap_or_else(|| action.to_owned()))
                }
            }
        }
    }
}

/// Commits `changes` as `choice` says. Then `done` runs (whatever the person looks at meanwhile), and if they still
/// look at what they committed from, the pane shows `next`, or, for a new branch, the pull request that proposes it.
#[allow(clippy::too_many_arguments)]
fn send(
    store: Store,
    channel: OldId,
    info: Signal<Load<RepositoryView>>,
    branch: String,
    base: Option<String>,
    changes: Vec<FileEdit>,
    state: Committing,
    choice: Choice,
    next: CodeView,
    done: impl FnOnce() + 'static,
) {
    let from = store.code.get_clone_untracked();
    let Choice { message, new_branch } = choice;
    state.show_busy(Some(tr("Committing…").into()));
    let form = NewCommit { branch: branch.clone(), base, new_branch: new_branch.clone(), message, changes };
    spawn_local(async move {
        let committed = api::post::<Committed>(&format!("/api/channels/{channel}/repository/commits"), &form).await;
        let still = {
            let from = from.clone();
            move || store.current.get_untracked() == Some(channel) && store.code.with_untracked(|v| *v == from)
        };
        match committed {
            Ok(committed) => {
                done();
                state.show_busy(None);
                if !still() {
                    store.notice.set(Some(trf("Committed to {branch}.", &[("branch", &committed.branch)])));
                    return;
                }
                if new_branch.is_some() {
                    // The branches read again first, so the pull request's form knows the new one.
                    if let Ok(view) = api::get::<RepositoryView>(&format!("/api/channels/{channel}/repository")).await
                        && info.is_alive()
                    {
                        info.set(Load::Ready(view));
                    }
                    if still() {
                        store.code_rev.set(Some(committed.branch.clone()));
                        store.code.set(CodeView::NewPull { source: Some(committed.branch), target: Some(branch) });
                    }
                } else {
                    store.code.set(next);
                }
            }
            Err(e) if state.error.is_alive() => {
                state.show_busy(None);
                state.error.set(Some(e.message));
            }
            Err(e) => store.fail(e),
        }
    });
}

/// The indentation a Tab inserts in a text: a tab if its lines begin with tabs, else as many spaces as its smallest
/// indentation (four if it has none).
fn indent_of(text: &str) -> String {
    let mut smallest = None::<usize>;
    for line in text.lines().take(2000) {
        if line.starts_with('\t') {
            return "\t".into();
        }
        let spaces = line.len() - line.trim_start_matches(' ').len();
        if spaces > 0 && spaces < line.len() {
            smallest = Some(smallest.map_or(spaces, |s| s.min(spaces)));
        }
    }
    " ".repeat(smallest.unwrap_or(4).clamp(2, 8))
}

/// Types `text` where the caret is, as typing it would (so undo takes it back).
fn insert_at_caret(area: &web_sys::HtmlTextAreaElement, text: &str) -> bool {
    let Some(document) = web_sys::window().and_then(|w| w.document()) else { return false };
    let inserted = js_sys::Reflect::get(&document, &JsValue::from_str("execCommand"))
        .ok()
        .and_then(|f| f.dyn_into::<js_sys::Function>().ok())
        .and_then(|exec| {
            exec.call3(&document, &JsValue::from_str("insertText"), &JsValue::FALSE, &JsValue::from_str(text)).ok()
        })
        .and_then(|done| done.as_bool())
        .unwrap_or(false);
    if inserted {
        return true;
    }
    let (Ok(Some(start)), Ok(Some(end))) = (area.selection_start(), area.selection_end()) else { return false };
    if area.set_range_text_with_start_and_end(text, start, end).is_err() {
        return false;
    }
    // The caret after what was typed (the text is spaces or a tab: one unit each).
    let caret = start + u32::try_from(text.len()).unwrap_or(0);
    let _ = area.set_selection_start(Some(caret));
    let _ = area.set_selection_end(Some(caret));
    true
}

/// How a file's lines end, if a text area can keep it so: it keeps line feeds only, so lines ended by a carriage
/// return and a line feed are put back so when committed, but a file mixing both (or with lone carriage returns)
/// would change everywhere.
fn line_endings(text: &str) -> Result<bool, &'static str> {
    let crlf = text.matches("\r\n").count();
    if crlf == 0 && !text.contains('\r') {
        return Ok(false);
    }
    if crlf == text.matches('\n').count() && crlf == text.matches('\r').count() {
        return Ok(true);
    }
    Err(tr("This file's lines end in different ways: change it with git, so they stay as they are."))
}

/// Where the editor reads a folder of a branch from (it answers the commit the branch is at).
fn tree_url(channel: OldId, branch: &str, folder: &str) -> String {
    format!("/api/channels/{channel}/repository/tree?rev={}&path={}", markdown::encode(branch), markdown::encode(folder))
}

/// The commit a branch is at, read through `folder` (or the top, if that folder is gone).
async fn tip_of(channel: OldId, branch: &str, folder: &str) -> api::ApiResult<String> {
    match api::get::<Tree>(&tree_url(channel, branch, folder)).await {
        Ok(tree) => Ok(tree.commit),
        Err(_) if !folder.is_empty() => api::get::<Tree>(&tree_url(channel, branch, "")).await.map(|t| t.commit),
        Err(e) => Err(e),
    }
}

/// A file being changed on a branch (`path`), or written new in `folder`. What is typed is kept as a draft while the
/// person looks elsewhere, until it is committed or cancelled.
pub(crate) fn editor(
    store: Store,
    channel: OldId,
    info: Signal<Load<RepositoryView>>,
    branch: String,
    path: Option<String>,
    folder: String,
) -> View {
    let key: EditKey = (channel, branch.clone(), path.clone().unwrap_or_else(|| format!("+{folder}")));
    let initial_path = path_or_folder(&key);
    let loaded = create_signal(Load::<()>::Loading);
    let base = create_signal(None::<String>);
    // The text as it was (empty for a new file), to tell what changed.
    let original = create_signal(String::new());
    let crlf = create_signal(false);
    let target = create_signal(initial_path.clone());
    let text = create_signal(String::new());
    let restored = create_signal(false);
    let preview = create_signal(false);
    let state = Committing::new(store, stem(&file_name(path.as_deref().unwrap_or("new-file"))));
    // No new branch for the first commit of an empty repository (nothing to propose it into).
    create_effect(move || state.branching.set(base.with(Option::is_some)));
    let empty_repository = move || info.with_untracked(|i| matches!(i, Load::Ready(v) if v.branches.is_empty()));

    let start = {
        let (branch, path, folder, key) = (branch.clone(), path.clone(), folder.clone(), key.clone());
        move || {
            let dir = path.as_deref().map_or_else(|| folder.clone(), parent);
            if let Some(draft) = store.code_drafts.with_untracked(|d| d.get(&key).cloned()) {
                let needs_base = draft.base.is_none() && !empty_repository();
                base.set(draft.base);
                target.set(draft.path);
                text.set(draft.text);
                crlf.set(draft.crlf);
                state.message.set(draft.message);
                restored.set(true);
                if !needs_base {
                    loaded.set(Load::Ready(()));
                    return;
                }
                // Begun in a repository that was empty and is no longer: a new file goes on what it has now (and
                // is refused if a file took its path meanwhile).
                loaded.set(Load::Loading);
                let branch = branch.clone();
                spawn_local(async move {
                    let tip = tip_of(channel, &branch, &dir).await;
                    if loaded.is_alive() {
                        match tip {
                            Ok(commit) => {
                                base.set(Some(commit));
                                loaded.set(Load::Ready(()));
                            }
                            Err(e) => loaded.set(Load::Failed(e.message)),
                        }
                    }
                });
                return;
            }
            loaded.set(Load::Loading);
            let (branch, path) = (branch.clone(), path.clone());
            spawn_local(async move {
                // An empty repository: its first commit starts from nothing.
                if empty_repository() {
                    if loaded.is_alive() {
                        base.set(None);
                        loaded.set(Load::Ready(()));
                    }
                    return;
                }
                let fail = move |message: String| {
                    if loaded.is_alive() {
                        loaded.set(Load::Failed(message));
                    }
                };
                let commit = match tip_of(channel, &branch, &dir).await {
                    Ok(commit) => commit,
                    Err(e) => return fail(e.message),
                };
                let mut read = String::new();
                if let Some(path) = &path {
                    let bytes = match api::get_bytes(&blob_url(channel, &commit, path)).await {
                        Ok(bytes) => bytes,
                        Err(e) => return fail(e.message),
                    };
                    if bytes.len() > MAX_EDIT {
                        return fail(tr("This file is too large to change here: change it with git.").into());
                    }
                    if bytes[..bytes.len().min(8000)].contains(&0) {
                        return fail(
                            tr("This file is not text: replace it by uploading another, or change it with git.").into(),
                        );
                    }
                    match String::from_utf8(bytes) {
                        Ok(decoded) => read = decoded,
                        Err(_) => return fail(tr("This file's text is not UTF-8: change it with git.").into()),
                    }
                }
                let ends_crlf = match line_endings(&read) {
                    Ok(ends) => ends,
                    Err(problem) => return fail(problem.into()),
                };
                if !loaded.is_alive() {
                    return;
                }
                let read = read.replace("\r\n", "\n");
                crlf.set(ends_crlf);
                base.set(Some(commit));
                original.set(read.clone());
                text.set(read);
                loaded.set(Load::Ready(()));
            });
        }
    };
    start();

    // The path as committed: as it was if untouched, else without the spaces a keyboard adds around it.
    let chosen = {
        let initial = initial_path.clone();
        move || target.with(|t| if *t == initial { t.clone() } else { t.trim().to_owned() })
    };
    let renamed = {
        let initial = initial_path.clone();
        create_selector(move || target.with(|t| *t != initial && t.trim() != initial))
    };
    let text_changed = create_selector(move || text.with(|t| original.with(|o| t != o)));
    let changed = create_selector(move || {
        restored.get() || renamed.get() || text_changed.get() || !state.message.with(|m| m.trim().is_empty())
    });
    // The draft kept meanwhile (dropped once nothing differs).
    {
        let key = key.clone();
        create_effect(move || {
            let changed = changed.get();
            target.track();
            text.track();
            state.message.track();
            if !matches!(loaded.get_clone_untracked(), Load::Ready(())) {
                return;
            }
            if changed {
                let draft = EditDraft {
                    base: base.get_clone_untracked(),
                    path: target.get_clone_untracked(),
                    text: text.get_clone_untracked(),
                    crlf: crlf.get_untracked(),
                    message: state.message.get_clone_untracked(),
                };
                store.code_drafts.update(|d| {
                    d.insert(key.clone(), draft);
                });
            } else if store.code_drafts.with_untracked(|d| d.contains_key(&key)) {
                store.code_drafts.update(|d| {
                    d.remove(&key);
                });
            }
        });
    }

    let new_file = path.is_none();
    let problem = create_selector(move || {
        target.with(|t| {
            let t = t.trim();
            if t.is_empty() || t.ends_with('/') {
                Some(tr("Name the file."))
            } else if t.starts_with('/') || t.split('/').any(|n| n.is_empty() || n == "." || n == "..") {
                Some(tr("A path is names apart by single slashes."))
            } else {
                None
            }
        })
    });
    let is_ready = create_selector(move || matches!(loaded.get_clone(), Load::Ready(())));
    let ready = create_selector(move || {
        is_ready.get() && problem.get().is_none() && (new_file || renamed.get() || text_changed.get() || restored.get())
    });
    let placeholder = {
        let (old, chosen) = (path.clone(), chosen.clone());
        create_memo(move || {
            let now = chosen();
            match &old {
                None => format!("Add {}", file_name(&now)),
                Some(old) if *old != now && parent(old) == parent(&now) => {
                    format!("Rename {} to {}", file_name(old), file_name(&now))
                }
                Some(old) if *old != now => format!("Move {} to {}", file_name(old), now),
                Some(old) => format!("Update {}", file_name(old)),
            }
        })
    };
    let back = match &path {
        Some(path) => CodeView::File { path: path.clone() },
        None => CodeView::Files { path: folder.clone() },
    };
    let forget = {
        let key = key.clone();
        move || {
            store.code_drafts.update(|d| {
                d.remove(&key);
            });
        }
    };
    let on_cancel: Rc<dyn Fn()> = {
        let (back, forget) = (back.clone(), forget.clone());
        Rc::new(move || {
            forget();
            store.code.set(back.clone());
        })
    };
    let on_commit: Rc<dyn Fn()> = Rc::new({
        let (branch, old, forget, chosen) = (branch.clone(), path.clone(), forget.clone(), chosen.clone());
        move || {
            if !ready.get_untracked() {
                return;
            }
            let Some(choice) = state.choice(placeholder.get_clone_untracked()) else { return };
            let now = chosen();
            let body = text.with_untracked(|t| if crlf.get_untracked() { t.replace('\n', "\r\n") } else { t.clone() });
            let changes = match &old {
                Some(old) if *old != now => vec![
                    FileEdit::Delete { path: old.clone() },
                    FileEdit::Write { path: now.clone(), text: Some(body), blob: None, new: true },
                ],
                Some(_) => vec![FileEdit::Write { path: now.clone(), text: Some(body), blob: None, new: false }],
                None => vec![FileEdit::Write { path: now.clone(), text: Some(body), blob: None, new: true }],
            };
            let forget = forget.clone();
            let base = base.get_clone_untracked();
            send(store, channel, info, branch.clone(), base, changes, state, choice, CodeView::File { path: now }, move || {
                if restored.is_alive() {
                    restored.set(false);
                }
                forget();
            });
        }
    });

    let markdown_file = create_selector(move || target.with(|t| is_markdown(t)));
    let wraps = create_selector(move || target.with(|t| is_markdown(t) || t.to_lowercase().ends_with(".txt")));
    // Tab indents; after Escape, the next key (Tab included) does what it does everywhere else.
    let escaped = create_signal(false);
    let on_key = move |e: web_sys::KeyboardEvent| {
        let key = e.key();
        if key == "Escape" {
            escaped.set(true);
            return;
        }
        if matches!(key.as_str(), "Shift" | "Control" | "Alt" | "Meta") {
            return;
        }
        let tab = key == "Tab" && !e.shift_key() && !e.ctrl_key() && !e.meta_key() && !e.alt_key();
        if escaped.replace(false) || !tab {
            return;
        }
        let Some(area) = e.target().and_then(|t| t.dyn_into::<web_sys::HtmlTextAreaElement>().ok()) else { return };
        e.prevent_default();
        let unit = text.with_untracked(|t| indent_of(t));
        if insert_at_caret(&area, &unit) {
            text.set(area.value());
        }
    };
    let title = {
        let shown = match &path {
            Some(path) => file_name(path),
            None if folder.is_empty() => tr("A new file").to_owned(),
            None => trf("A new file in {folder}", &[("folder", &folder)]),
        };
        let on = trf("on {branch}", &[("branch", &branch)]);
        view! {
            div(class="flex flex-wrap items-center gap-1 px-1/3") {
                (icon(if new_file { "file-add" } else { "pen" }, "h-5 w-5 opacity-70"))
                h2(class="min-w-0 truncate text-base font-semibold tracking-tight") { (shown) }
                span(class="ref-name") { (on) }
            }
        }
    };
    let notice = move || {
        if !restored.get() {
            return view! {};
        }
        let (discard, forget, fresh_path) = (start.clone(), forget.clone(), initial_path.clone());
        view! {
            div(class="flex flex-wrap items-center gap-1 rounded bg-[var(--hover)] py-1 pr-1 pl-2 text-sm text-text") {
                span(class="min-w-0 flex-1") { (tr("Your changes not yet committed are back.")) }
                button(r#type="button", class="btn btn-small btn-glass", on:click=move |_| {
                    // Loading first: the draft is not written back while it is put away.
                    loaded.set(Load::Loading);
                    forget();
                    restored.set(false);
                    state.message.set(String::new());
                    target.set(fresh_path.clone());
                    discard();
                }) { (tr("Discard them")) }
            }
        }
    };
    let toggle = move || {
        if !markdown_file.get() {
            return view! {};
        }
        view! {
            (crate::ui::segmented(
                vec![crate::ui::Segment::new(false, tr("Write")), crate::ui::Segment::new(true, tr("Preview"))],
                move || Some(preview.get()),
                move |shown| preview.set(shown),
                "glass-chip",
                tr("Write or preview"),
            ))
        }
    };
    let preview_rev = branch.clone();
    let body = move || match loaded.get_clone() {
        Load::Loading => view! { p(class="px-1 py-2 text-sm text-faint") { (tr("Loading…")) } },
        Load::Failed(message) => view! { p(class="px-1 py-2 text-sm text-muted") { (message) } },
        Load::Ready(()) if preview.get() && markdown_file.get() => {
            let (at, dir) = (base.get_clone().unwrap_or_else(|| preview_rev.clone()), target.with(|t| parent(t.trim())));
            let html =
                text.with(|t| markdown::render_repo(t, &markdown::RepoContext { channel_id: channel, rev: &at, folder: &dir }));
            view! { article(class="readme note-body", dangerously_set_inner_html=html) }
        }
        Load::Ready(()) => view! {
            textarea(
                class=move || if wraps.get() { "code-editor wrap" } else { "code-editor" },
                aria-label=tr("The file's text"),
                "spellcheck"="false",
                autocapitalize="off",
                autocomplete="off",
                "autocorrect"="off",
                wrap=move || if wraps.get() { "soft" } else { "off" },
                bind:value=text,
                on:keydown=on_key,
            )
        },
    };
    // The path's field is made once (remade, it would lose the caret at each keystroke); only its hint changes.
    let hint = move || match problem.get() {
        Some(problem) if renamed.get() || new_file => view! { p(class="hint") { (problem) } },
        _ if renamed.get() && !new_file => view! { p(class="hint") { (tr("Committing moves the file here.")) } },
        _ => view! {},
    };
    let box_view = commit_box(branch.clone(), placeholder, tr("Commit"), false, state, ready, on_commit, on_cancel);
    view! {
        div(class="space-y-1 px-1 pb-2 sm:px-1") {
            (title)
            (notice())
            div(class=move || if is_ready.get() { "" } else { "hidden" }) {
                input(class="field font-mono text-sm", aria-label=tr("The file's path"), placeholder=tr("folder/name.md"), "spellcheck"="false", autocapitalize="off", autocomplete="off", bind:value=target)
                (hint())
            }
            (toggle())
            (body())
            div(class=move || if is_ready.get() { "" } else { "hidden" }) { (box_view) }
        }
    }
}

/// What the path field starts with for the file a draft key names.
fn path_or_folder(key: &EditKey) -> String {
    match key.2.strip_prefix('+') {
        Some("") => String::new(),
        Some(folder) => format!("{folder}/"),
        None => key.2.clone(),
    }
}

/// Files picked to upload into a folder, each with its size and whether it replaces one there.
#[derive(Clone)]
pub(crate) struct Picked {
    pub file: web_sys::File,
    pub name: String,
    pub size: f64,
    pub replaces: bool,
}

/// The files picked to upload into `folder` on `branch`, and the commit box that sends them; the commit goes on the
/// branch as it is when they are sent (`tip`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn uploads(
    store: Store,
    channel: OldId,
    info: Signal<Load<RepositoryView>>,
    branch: String,
    tip: ReadSignal<Option<String>>,
    folder: String,
    picked: Signal<Vec<Picked>>,
) -> View {
    let about = picked.with_untracked(|p| match p.as_slice() {
        [one] => stem(&one.name).to_owned(),
        _ => "files".to_owned(),
    });
    let state = Committing::new(store, &format!("add {about}"));
    let placeholder = create_memo(move || {
        picked.with(|p| match p.as_slice() {
            [one] if one.replaces => format!("Replace {}", one.name),
            [one] => format!("Add {}", one.name),
            more => format!("Add {} files", more.len()),
        })
    });
    let ready = create_selector(move || picked.with(|p| !p.is_empty()));
    let rows = move || {
        picked
            .get_clone()
            .into_iter()
            .enumerate()
            .map(|(index, item)| {
                #[allow(clippy::cast_possible_truncation)]
                let size = size_text(item.size as i64);
                let note = if item.replaces { tr("replaces the one here") } else { "" };
                let name = item.name.clone();
                view! {
                    li(class="flex items-center gap-1 py-1/3 pl-1/3") {
                        (icon("file-text", "h-[18px] w-[18px] shrink-0 opacity-70"))
                        span(class="min-w-0 flex-1 truncate text-sm text-text") { (name) }
                        span(class="shrink-0 text-xs text-faint") { (note) }
                        span(class="shrink-0 text-xs tabular-nums text-faint") { (size) }
                        button(r#type="button", class="btn btn-icon btn-small", aria-label=tr("Leave it out"), title=tr("Leave it out"), disabled=move || state.busy.with(Option::is_some), on:click=move |_| picked.update(|p| { if index < p.len() { p.remove(index); } })) {
                            (icon("close-circle", "h-4 w-4"))
                        }
                    }
                }
            })
            .collect::<Vec<_>>()
    };
    let commit = {
        let (branch, folder) = (branch.clone(), folder.clone());
        move || {
            let files = picked.get_clone_untracked();
            if let Some(big) = files.iter().find(|f| f.size > MAX_UPLOAD) {
                state.error.set(Some(trf("{name} is larger than 32 MB: add it with git.", &[("name", &big.name)])));
                return;
            }
            // Everything read now: the uploads finish (and are committed) even if the person looks elsewhere meanwhile.
            let Some(choice) = state.choice(placeholder.get_clone_untracked()) else { return };
            let (branch, folder) = (branch.clone(), folder.clone());
            spawn_local(async move {
                let total = files.len();
                let mut changes = Vec::with_capacity(total);
                for (index, item) in files.iter().enumerate() {
                    state.show_busy(Some(trf("Uploading {n} of {total}…", &[("n", &(index + 1)), ("total", &total)])));
                    let url = format!("/api/channels/{channel}/repository/blobs");
                    match api::send_blob::<UploadedBlob>("POST", &url, &item.file).await {
                        Ok(blob) => changes.push(FileEdit::Write {
                            path: join(&folder, &item.name),
                            text: None,
                            blob: Some(blob.id),
                            new: false,
                        }),
                        Err(e) => {
                            let problem = trf(
                                "{name} could not be uploaded: {problem}",
                                &[("name", &item.name), ("problem", &e.message)],
                            );
                            if state.error.is_alive() {
                                state.show_busy(None);
                                state.error.set(Some(problem));
                            } else {
                                store.notice.set(Some(problem));
                            }
                            return;
                        }
                    }
                }
                let base = if tip.is_alive() { tip.get_clone_untracked() } else { None };
                let next = CodeView::Files { path: folder.clone() };
                send(store, channel, info, branch, base, changes, state, choice, next, move || {
                    if picked.is_alive() {
                        picked.set(Vec::new());
                    }
                });
            });
        }
    };
    let title = if folder.is_empty() {
        tr("Upload to the top folder").to_owned()
    } else {
        trf("Upload to {folder}", &[("folder", &folder)])
    };
    let box_view = commit_box(
        branch,
        placeholder,
        tr("Commit"),
        false,
        state,
        ready,
        Rc::new(commit),
        Rc::new(move || picked.set(Vec::new())),
    );
    view! {
        section(class="merge-box") {
            p(class="flex items-center gap-1 text-sm font-medium text-text") { (icon("upload-minimalistic", "h-4 w-4")) (title) }
            ul(class="divide-y divide-[var(--hover)]") { (rows()) }
            (box_view)
        }
    }
}

/// The files of a file input, as picked for `folder` (those named like a file of `names` replace it).
pub(crate) fn picked_from(input: &web_sys::HtmlInputElement, names: &[String]) -> Vec<Picked> {
    let mut picked = Vec::new();
    if let Some(list) = input.files() {
        for index in 0..list.length() {
            if let Some(file) = list.get(index) {
                let name = file.name();
                let replaces = names.contains(&name);
                picked.push(Picked { size: file.size(), name, replaces, file });
            }
        }
    }
    input.set_value("");
    picked
}

/// Asks before deleting the file at `path` on `branch`, with the commit box that deletes it (on the branch as it is
/// then, `tip`).
pub(crate) fn deletion(
    store: Store,
    channel: OldId,
    info: Signal<Load<RepositoryView>>,
    branch: String,
    tip: ReadSignal<Option<String>>,
    path: String,
    asking: Signal<bool>,
) -> View {
    let name = file_name(&path);
    let state = Committing::new(store, &format!("delete {}", stem(&name)));
    let placeholder = create_signal(format!("Delete {name}"));
    let ready = create_signal(true);
    let commit = {
        let (branch, path) = (branch.clone(), path.clone());
        move || {
            let Some(choice) = state.choice(placeholder.get_clone_untracked()) else { return };
            let changes = vec![FileEdit::Delete { path: path.clone() }];
            let next = CodeView::Files { path: parent(&path) };
            send(store, channel, info, branch.clone(), tip.get_clone_untracked(), changes, state, choice, next, || {});
        }
    };
    let question = trf("Delete {name} from {branch}? Its history keeps it.", &[("name", &name), ("branch", &branch)]);
    let box_view = commit_box(
        branch,
        *placeholder,
        tr("Delete"),
        true,
        state,
        *ready,
        Rc::new(commit),
        Rc::new(move || asking.set(false)),
    );
    view! {
        section(class="merge-box") {
            p(class="flex items-center gap-1 text-sm font-medium text-text") { (icon("trash-bin-minimalistic", "h-4 w-4")) (question) }
            (box_view)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indentation_follows_the_file() {
        assert_eq!(indent_of("fn a() {\n\tb();\n}"), "\t");
        assert_eq!(indent_of("a:\n  b:\n    c: 1\n"), "  ");
        assert_eq!(indent_of("plain\ntext\n"), "    ");
    }

    #[test]
    fn branch_names_from_words() {
        assert_eq!(slug("README.md"), "readme-md");
        assert_eq!(slug("Add 3 files!"), "add-3-files");
        assert_eq!(slug("…"), "change");
        assert_eq!(stem("README.md"), "README");
        assert_eq!(stem(".gitignore"), ".gitignore");
    }

    #[test]
    fn line_endings_kept_or_refused() {
        assert_eq!(line_endings("a\nb\n"), Ok(false));
        assert_eq!(line_endings("a\r\nb\r\n"), Ok(true));
        assert!(line_endings("a\r\nb\n").is_err());
        assert!(line_endings("a\rb").is_err());
    }
}
