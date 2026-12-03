//! A pull request's conflicts resolved from Polybius (a phone has no git): each file that conflicts when the target is
//! merged into the pull request's branch, conflict by conflict when it is text (one branch's lines, the other's, both,
//! or lines written there), else kept as one of its versions or deleted. The resolution is committed to the branch as
//! a merge of the target into it, by the person, and the pull request then merges cleanly.
//!
//! What is chosen, and what is being written, outlives the view (`store.resolve_drafts`) and the pushes meanwhile: a
//! file that conflicts as it did keeps everything, one whose conflicts changed keeps the choices of those that did not.

use std::{collections::BTreeMap, fmt::Display, rc::Rc};

use polybius_protocol::{
    Committed, ConflictFile, FileVersion, OldId, MergePiece, PullConflicts, PullState, PullView, Resolution, ResolvePull, Resolved,
};
use sycamore::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    code::{Load, size_text},
    i18n::{plural, pluralf, tr, trf},
    store::{CodeView, FileChoice, FileDraft, PieceChoice, Store},
    ui::icon,
};

/// How many unchanged lines show on each side of a conflict (the rest folded).
const CONTEXT: usize = 3;

/// The line end a file uses (that of its versions' lines).
fn line_end(texts: &[&str]) -> &'static str {
    if texts.iter().any(|t| t.contains("\r\n")) { "\r\n" } else { "\n" }
}

/// Lines written for a conflict, as the file has them: its line ends, and one more after the last line if the
/// conflict's lines were ended (the editor shows them without it, as `shown_lines` does).
fn written(text: &str, ended: bool, end: &str) -> String {
    let text = text.replace("\r\n", "\n");
    if text.is_empty() {
        return text;
    }
    let mut lines = if end == "\n" { text } else { text.replace('\n', end) };
    if ended {
        lines.push_str(end);
    }
    lines
}

/// A conflict's lines once chosen.
fn chosen(choice: &PieceChoice, target: &str, source: &str) -> String {
    let end = line_end(&[target, source]);
    match choice {
        PieceChoice::Source => source.to_owned(),
        PieceChoice::Target => target.to_owned(),
        PieceChoice::Both => {
            let mut both = source.to_owned();
            if !both.is_empty() && !both.ends_with('\n') && !target.is_empty() {
                both.push_str(end);
            }
            both.push_str(target);
            both
        }
        PieceChoice::Written(text) => written(text, source.ends_with('\n') || target.ends_with('\n'), end),
    }
}

/// A file's text once each of its conflicts is chosen; none while one is not.
pub fn compose(pieces: &[MergePiece], choices: &[Option<PieceChoice>]) -> Option<String> {
    let mut text = String::new();
    let mut choices = choices.iter();
    for piece in pieces {
        match piece {
            MergePiece::Same { text: same } => text.push_str(same),
            MergePiece::Conflict { target, source, .. } => text.push_str(&chosen(choices.next()?.as_ref()?, target, source)),
        }
    }
    Some(text)
}

fn conflicts_in(pieces: &[MergePiece]) -> usize {
    pieces.iter().filter(|p| matches!(p, MergePiece::Conflict { .. })).count()
}

/// The conflicts of a file, in order: each one's lines on the target, on the pull request's branch, and before.
fn conflict_texts(file: &ConflictFile) -> Vec<(&str, &str, &str)> {
    file.pieces
        .iter()
        .flatten()
        .filter_map(|p| match p {
            MergePiece::Conflict { target, source, base } => Some((target.as_str(), source.as_str(), base.as_str())),
            MergePiece::Same { .. } => None,
        })
        .collect()
}

/// What a file is resolved with, once it is.
fn resolution(file: &ConflictFile, choice: &FileChoice) -> Option<Resolved> {
    match choice {
        FileChoice::Whole(resolved) => Some(resolved.clone()),
        FileChoice::Pieces(choices) => Some(Resolved::Text { text: compose(file.pieces.as_ref()?, choices)? }),
    }
}

/// Whether a file is resolved (each of its conflicts chosen, or the whole file).
fn is_resolved(choice: &Option<FileChoice>) -> bool {
    match choice {
        Some(FileChoice::Whole(_)) => true,
        Some(FileChoice::Pieces(choices)) => choices.iter().all(Option::is_some),
        None => false,
    }
}

/// What a file starts with: its conflicts all to choose, or (not text) nothing chosen.
fn first_choice(file: &ConflictFile) -> Option<FileChoice> {
    file.pieces.as_ref().map(|pieces| FileChoice::Pieces(vec![None; conflicts_in(pieces)]))
}

/// What was chosen and written for a file before, carried to the file as it conflicts now: everything if it conflicts
/// the same way, else the choices (and lines being written) of each conflict that is still there, the same. Answers
/// too whether nothing chosen was lost.
fn carry(saved: &FileDraft, file: &ConflictFile) -> (Option<FileChoice>, BTreeMap<usize, String>, bool) {
    if *saved.file == *file {
        return (saved.choice.clone(), saved.writing.clone(), true);
    }
    let (before, now) = (conflict_texts(&saved.file), conflict_texts(file));
    // Each conflict now, matched to the first unused one before with the same lines.
    let mut used = vec![false; before.len()];
    let matched: Vec<Option<usize>> = now
        .iter()
        .map(|conflict| {
            let found = (0..before.len()).find(|&i| !used[i] && before[i] == *conflict)?;
            used[found] = true;
            Some(found)
        })
        .collect();
    let old_choices = match &saved.choice {
        Some(FileChoice::Pieces(choices)) if file.pieces.is_some() => choices.clone(),
        _ => Vec::new(),
    };
    let choices: Vec<Option<PieceChoice>> =
        matched.iter().map(|m| m.and_then(|i| old_choices.get(i).cloned().flatten())).collect();
    let writing: BTreeMap<usize, String> =
        matched.iter().enumerate().filter_map(|(j, m)| Some((j, saved.writing.get(&(*m)?)?.clone()))).collect();
    let kept_everything = !matches!(saved.choice, Some(FileChoice::Whole(_)))
        && old_choices.iter().enumerate().all(|(i, c)| c.is_none() || used.get(i) == Some(&true))
        && saved.writing.keys().all(|i| used.get(*i) == Some(&true));
    let choice = file.pieces.as_ref().map(|_| FileChoice::Pieces(choices));
    (choice, writing, kept_everything)
}

/// The pull request's branch and its target, by name.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Names {
    source: String,
    target: String,
}

/// Which conflict of a file a sentence names, for those who hear the page: in its file (`path`), the only one, or one
/// of several by its number. Each sentence is written for both cases, so that each language says them its own way.
#[derive(Clone)]
struct Place {
    path: String,
    /// Its number among the file's conflicts, from 1 (when it has several).
    number: Option<usize>,
}

impl Place {
    /// What its sentences are given: `{path}`, and `{n}` for its number.
    fn values(&self) -> [(&'static str, &dyn Display); 2] {
        [("path", &self.path), ("n", self.number.as_ref().map_or(&0 as &dyn Display, |n| n as &dyn Display))]
    }

    /// The sentence that names it: `only` (for a file's one conflict) or `numbered`.
    fn pick(&self, only: String, numbered: String) -> String {
        if self.number.is_none() { only } else { numbered }
    }
}

/// What the view shows of the pull request: its number, whether it is open, its branches.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Brief {
    number: i64,
    open: bool,
    names: Names,
}

/// A version of a file in words: a link, another repository, or its size.
fn version_text(version: &FileVersion) -> String {
    match version.mode.as_str() {
        "120000" => tr("a link").into(),
        "160000" => tr("another repository").into(),
        _ => size_text(version.size),
    }
}

/// What happened to a file on each branch, in words.
fn what_happened(file: &ConflictFile, names: &Names) -> String {
    let Names { source, target } = names;
    // Git's own words, when the versions alone do not tell (a rename, a file where a folder is).
    let mut said = match (&file.note, &file.base, &file.target, &file.source) {
        (Some(note), ..) => note.clone(),
        (None, Some(_), Some(_), Some(_)) => {
            trf("Changed on both {source} and {target}.", &[("source", source), ("target", target)])
        }
        (None, None, Some(_), Some(_)) => {
            trf("Added on both {source} and {target}.", &[("source", source), ("target", target)])
        }
        (None, Some(_), None, Some(_)) => {
            trf("Changed on {source}, deleted on {target}.", &[("source", source), ("target", target)])
        }
        (None, Some(_), Some(_), None) => {
            trf("Deleted on {source}, changed on {target}.", &[("source", source), ("target", target)])
        }
        _ => tr("Git could not merge it.").into(),
    };
    if file.pieces.is_none() && file.target.is_some() && file.source.is_some() {
        said.push(' ');
        said.push_str(tr("It is not text Polybius merges line by line here: keep one of its versions."));
    }
    said
}

/// The ways a file may be kept whole: as either branch's version, as it was (only if neither has it), or deleted (if
/// one branch deleted it).
fn whole_options(file: &ConflictFile, names: &Names) -> Vec<(Resolved, String)> {
    let mut options = Vec::new();
    if let Some(version) = &file.source {
        let words = trf("Keep the {branch} version ({size})", &[("branch", &names.source), ("size", &version_text(version))]);
        options.push((Resolved::Source, words));
    }
    if let Some(version) = &file.target {
        let words = trf("Keep the {branch} version ({size})", &[("branch", &names.target), ("size", &version_text(version))]);
        options.push((Resolved::Target, words));
    }
    if file.source.is_none()
        && file.target.is_none()
        && let Some(version) = &file.base
    {
        options.push((Resolved::Base, trf("Keep it as it was ({size})", &[("size", &version_text(version))])));
    }
    if file.source.is_none() || file.target.is_none() {
        options.push((Resolved::Deleted, tr("Delete it").into()));
    }
    options
}

/// Lines as an editor holds them: their line ends as `\n`, without the one after the last line.
fn shown_lines(text: &str) -> String {
    let text = text.replace("\r\n", "\n");
    text.strip_suffix('\n').map(str::to_owned).unwrap_or(text)
}

/// Lines as shown in a `pre`: an empty line keeps its height.
fn displayed(text: &str) -> String {
    let lines = shown_lines(text);
    if lines.is_empty() && !text.is_empty() { " ".into() } else { lines }
}

/// One file's state while it is resolved: its choice, and the lines being written for some of its conflicts.
#[derive(Clone, Copy)]
struct FileState {
    choice: Signal<Option<FileChoice>>,
    writing: Signal<BTreeMap<usize, String>>,
}

fn focus(node: NodeRef) {
    if let Some(element) = node.try_get().and_then(|n| n.dyn_into::<web_sys::HtmlElement>().ok()) {
        let _ = element.focus();
    }
}

/// `CodeView::Resolve`: a pull request's conflicts, file by file, and the commit that resolves them.
pub fn resolver(store: Store, id: OldId) -> View {
    let loaded = create_signal(Load::<(Brief, Vec<ConflictFile>, Vec<String>)>::Loading);
    // The commits the conflicts were read at: read again on each push, without rebuilding anything if the conflicts
    // are the same (a push to the target elsewhere).
    let commits = create_signal((String::new(), String::new()));
    let asked = create_signal(0u32);
    create_effect(move || {
        store.code_version.track();
        let request = asked.get_untracked() + 1;
        asked.set(request);
        spawn_local(async move {
            let read = async {
                let view = api::get::<PullView>(&format!("/api/pulls/{id}")).await?;
                let conflicts = if view.pull.state == PullState::Open {
                    api::get::<PullConflicts>(&format!("/api/pulls/{id}/conflicts")).await?
                } else {
                    PullConflicts { target: String::new(), source: String::new(), files: Vec::new(), notes: Vec::new() }
                };
                Ok::<_, api::ApiError>((view, conflicts))
            }
            .await;
            if !loaded.is_alive() || asked.get_untracked() != request {
                return;
            }
            match read {
                Ok((view, conflicts)) => {
                    let pull = view.pull;
                    let brief = Brief {
                        number: pull.number,
                        open: pull.state == PullState::Open,
                        names: Names { source: pull.source, target: pull.target },
                    };
                    commits.set((conflicts.target, conflicts.source));
                    loaded.set(Load::Ready((brief, conflicts.files, conflicts.notes)));
                }
                // Read before: what is shown (and chosen) stays.
                Err(e) if loaded.with_untracked(|l| matches!(l, Load::Ready(_))) => store.notice.set(Some(e.message)),
                Err(e) => loaded.set(Load::Failed(e.message)),
            }
        });
    });
    let shown = create_selector(move || match loaded.get_clone() {
        Load::Ready(ready) => Some(Ok(ready)),
        Load::Failed(message) => Some(Err(message)),
        Load::Loading => None,
    });
    let body = move || match shown.get_clone() {
        Some(Ok((brief, files, notes))) => untrack(|| resolving(store, id, brief, files, notes, commits)),
        Some(Err(message)) => view! { p(class="py-2 text-sm text-muted") { (message) } },
        None => view! { p(class="py-2 text-sm text-faint") { (tr("Loading…")) } },
    };
    view! {
        div(class="space-y-2 px-1 pb-3 sm:px-2") {
            button(r#type="button", class="btn btn-small", on:click=move |_| store.code.set(CodeView::Pull { id })) {
                (icon("alt-arrow-left", "h-4 w-4")) (tr("Pull request"))
            }
            (body)
        }
    }
}

fn resolving(
    store: Store,
    id: OldId,
    brief: Brief,
    files: Vec<ConflictFile>,
    notes: Vec<String>,
    commits: Signal<(String, String)>,
) -> View {
    let Brief { number, open, names } = brief;
    if !open || (files.is_empty() && notes.is_empty()) {
        store.resolve_drafts.update(|drafts| {
            drafts.remove(&id);
        });
        let said = if open {
            tr("Nothing is left to resolve: it merges cleanly now.")
        } else {
            tr("This pull request is not open any more: nothing is left to resolve.")
        };
        return view! {
            div(class="merge-box") {
                span(class="merge-note clean") { (icon("check-circle", "h-4 w-4")) (said) }
                div(class="flex") {
                    button(r#type="button", class="btn btn-small btn-primary", on:click=move |_| store.code.set(CodeView::Pull { id })) {
                        (tr("Back to the pull request"))
                    }
                }
            }
        };
    }

    // What was chosen before is carried to each file as it conflicts now; the drafts of files that no longer conflict
    // are forgotten.
    let saved = store.resolve_drafts.with_untracked(|drafts| drafts.get(&id).cloned()).unwrap_or_default();
    let mut changed = Vec::new();
    let files: Vec<(Rc<ConflictFile>, FileState)> = files
        .into_iter()
        .map(|file| {
            let (choice, writing) = match saved.get(&file.path) {
                Some(draft) => {
                    let (choice, writing, kept) = carry(draft, &file);
                    if !kept {
                        changed.push(file.path.clone());
                    }
                    (choice, writing)
                }
                None => (first_choice(&file), BTreeMap::new()),
            };
            (Rc::new(file), FileState { choice: create_signal(choice), writing: create_signal(writing) })
        })
        .collect();
    if !changed.is_empty() {
        store.notice.set(Some(pluralf(
            changed.len(),
            "{files} changed meanwhile: choose again where it did (the rest of what you chose is kept).",
            "{files} changed meanwhile: choose again where they did (the rest of what you chose is kept).",
            &[("files", &changed.join(", "))],
        )));
    }
    store.resolve_drafts.update(|drafts| {
        if let Some(draft) = drafts.get_mut(&id) {
            draft.retain(|path, _| files.iter().any(|(file, _)| file.path == *path));
        }
    });
    // Each file's draft follows its choice and what is written, as it changes.
    for (file, state) in &files {
        let (file, state) = (Rc::clone(file), *state);
        create_effect(move || {
            let choice = state.choice.get_clone();
            let writing = state.writing.get_clone();
            let untouched = writing.is_empty()
                && match &choice {
                    None => true,
                    Some(FileChoice::Pieces(choices)) => choices.iter().all(Option::is_none),
                    Some(FileChoice::Whole(_)) => false,
                };
            store.resolve_drafts.update(|drafts| {
                let draft = drafts.entry(id).or_default();
                if untouched {
                    draft.remove(&file.path);
                } else {
                    draft.insert(file.path.clone(), FileDraft { file: Rc::clone(&file), choice, writing });
                }
                if draft.is_empty() {
                    drafts.remove(&id);
                }
            });
        });
    }

    let states: Vec<FileState> = files.iter().map(|(_, state)| *state).collect();
    let total = files.len();
    let resolved = {
        let states = states.clone();
        create_selector(move || states.iter().filter(|s| s.choice.with(is_resolved)).count())
    };
    // Lines being written are used, or cancelled, before the commit: never committed as they were before.
    let editing = {
        let states = states.clone();
        create_selector(move || states.iter().map(|s| s.writing.with(BTreeMap::len)).sum::<usize>())
    };
    let busy = create_signal(false);
    let error = create_signal(None::<String>);
    // An error said about earlier choices goes once they change.
    {
        let states = states.clone();
        create_effect(move || {
            for state in &states {
                state.choice.track();
            }
            error.set(None);
        });
    }
    let commit = {
        let files = files.clone();
        move |_: web_sys::MouseEvent| {
            if editing.get_untracked() > 0 {
                return;
            }
            let mut resolutions = Vec::new();
            for (file, state) in &files {
                match state.choice.with_untracked(|c| c.as_ref().and_then(|c| resolution(file, c))) {
                    Some(resolved) => resolutions.push(Resolution { path: file.path.clone(), resolved }),
                    None => return,
                }
            }
            let (target, source) = commits.get_clone_untracked();
            let form = ResolvePull { target, source, files: resolutions };
            busy.set(true);
            error.set(None);
            spawn_local(async move {
                let done = api::post::<Committed>(&format!("/api/pulls/{id}/resolve"), &form).await;
                if busy.is_alive() {
                    busy.set(false);
                }
                match done {
                    Ok(committed) => {
                        store.resolve_drafts.update(|drafts| {
                            drafts.remove(&id);
                        });
                        store.notice.set(Some(trf(
                            "Resolved in a commit to {branch}: it merges cleanly now.",
                            &[("branch", &committed.branch)],
                        )));
                        if store.code.with_untracked(|v| *v == CodeView::Resolve { id }) {
                            store.code.set(CodeView::Pull { id });
                        }
                    }
                    // A branch moved: the conflicts are read again (what was chosen is kept where they are the same).
                    Err(e) if e.status == 409 => {
                        store.notice.set(Some(e.message));
                        store.code_version.update(|v| *v += 1);
                    }
                    Err(e) if error.is_alive() => error.set(Some(e.message)),
                    Err(e) => store.fail(e),
                }
            });
        }
    };

    let Names { source: source_name, target: target_name } = names.clone();
    let branches: [(&str, &dyn Display); 3] = [("source", &source_name), ("target", &target_name), ("number", &number)];
    let intro = if files.is_empty() {
        trf(
            "Git could not merge {target} into {source} on its own, though no file conflicts. It can be committed to \
             {source} as git leaves it, by you; look at the result afterwards.",
            &branches,
        )
    } else {
        trf(
            "Where {source} and {target} disagree, choose what each file keeps. It is committed to {source}, as a merge \
             of {target} into it, by you; #{number} then merges cleanly.",
            &branches,
        )
    };
    let heading = trf("Resolve the conflicts of #{number}", &[("number", &number)]);
    let notes_view = notes
        .into_iter()
        .map(|note| view! { p(class="merge-note conflict") { (icon("danger-triangle", "h-4 w-4 shrink-0")) (note) } })
        .collect::<Vec<_>>();
    let file_views = files.iter().map(|(file, state)| file_view(Rc::clone(file), *state, names.clone())).collect::<Vec<_>>();
    let progress = move || {
        let (done, writing) = (resolved.get(), editing.get());
        if writing > 0 {
            tr("Use the lines you are writing, or cancel them, to commit.").to_owned()
        } else if total == 0 {
            tr("Nothing to choose.").to_owned()
        } else if done == total {
            plural(total, "The file is resolved.", "All {n} files are resolved.")
        } else {
            trf("{done} of {total} files resolved.", &[("done", &done), ("total", &total)])
        }
    };
    let error_line = move || match error.get_clone() {
        Some(message) => view! { p(class="merge-note conflict") { (icon("danger-triangle", "h-4 w-4 shrink-0")) (message) } },
        None => view! {},
    };
    // While lines are written (a phone's keyboard up), the bar stays at the end rather than over them.
    let bar_class = move || if editing.get() > 0 { "resolve-commit glass editing" } else { "resolve-commit glass" };
    view! {
        div(class="space-y-2") {
            div(class="space-y-1/3") {
                h2(class="text-lg font-semibold leading-snug tracking-tight") { (heading) }
                p(class="text-sm text-muted") { (intro) }
            }
            (notes_view)
            (file_views)
            div(class=bar_class) {
                div(class="min-w-0 flex-1") {
                    p(class="text-sm", aria-live="polite") { (progress) }
                    (error_line)
                }
                button(r#type="button", class="btn btn-primary", disabled=move || busy.get() || editing.get() > 0 || resolved.get() < total, on:click=commit) {
                    (icon("git-commit", "h-[18px] w-[18px]")) (move || if busy.get() { tr("Committing…") } else { tr("Commit the merge") })
                }
            }
        }
    }
}

/// A file that conflicts: what happened to it, and its conflicts to choose (or its versions to keep).
fn file_view(file: Rc<ConflictFile>, state: FileState, names: Names) -> View {
    let choice = state.choice;
    let path = file.path.clone();
    let pieces = file.pieces.clone();
    let count = pieces.as_deref().map_or(0, conflicts_in);
    let status = move || match choice.get_clone() {
        Some(FileChoice::Whole(_)) => ("resolve-status done", tr("Resolved").to_owned()),
        Some(FileChoice::Pieces(choices)) => match choices.iter().filter(|c| c.is_none()).count() {
            0 => ("resolve-status done", tr("Resolved").to_owned()),
            left if left == count => ("resolve-status", plural(left, "{n} conflict", "{n} conflicts")),
            left => ("resolve-status", plural(left, "{n} conflict left", "{n} conflicts left")),
        },
        None => ("resolve-status", tr("To choose").to_owned()),
    };
    let status_view = move || {
        let (class, text) = status();
        view! { span(class=class) { (text) } }
    };
    let said = what_happened(&file, &names);
    let options = whole_options(&file, &names);
    // The conflicts' choices before the whole file was kept, brought back if the person goes back to them.
    let aside = create_signal(None::<Vec<Option<PieceChoice>>>);
    let whole = create_selector(move || choice.with(|c| matches!(c, Some(FileChoice::Whole(_)))));
    let body = {
        let path = path.clone();
        move || {
            let (pieces, options, names, path) = (pieces.clone(), options.clone(), names.clone(), path.clone());
            match pieces {
                // Kept whole, though git merged its lines: the choice can go back to the conflicts.
                Some(_) if whole.get() => {
                    let kept = choice.with_untracked(|c| match c {
                        Some(FileChoice::Whole(Resolved::Source)) => {
                            trf("Kept the {branch} version of the whole file.", &[("branch", &names.source)])
                        }
                        Some(FileChoice::Whole(Resolved::Target)) => {
                            trf("Kept the {branch} version of the whole file.", &[("branch", &names.target)])
                        }
                        _ => tr("Kept whole.").into(),
                    });
                    view! {
                        div(class="flex flex-wrap items-center gap-1 text-sm") {
                            span(class="text-muted") { (kept) }
                            button(r#type="button", class="btn btn-small", on:click=move |_| {
                                let before = aside.get_clone_untracked().filter(|c| c.len() == count).unwrap_or_else(|| vec![None; count]);
                                choice.set(Some(FileChoice::Pieces(before)));
                            }) {
                                (tr("Choose conflict by conflict"))
                            }
                        }
                    }
                }
                Some(pieces) => untrack(|| pieces_view(pieces, path, state, aside, options, names)),
                None => untrack(|| whole_view(choice, options, path)),
            }
        }
    };
    view! {
        section(class="resolve-file") {
            div(class="resolve-file-head") {
                (icon("file-code", "h-4 w-4 shrink-0 text-muted"))
                span(class="min-w-0 flex-1 break-all font-mono text-sm") { (path) }
                (status_view)
            }
            p(class="text-xs text-muted") { (said) }
            (body)
        }
    }
}

/// A file kept whole, as one of the ways it may be.
fn whole_view(choice: Signal<Option<FileChoice>>, options: Vec<(Resolved, String)>, path: String) -> View {
    let buttons = options
        .into_iter()
        .map(|(resolved, label)| {
            let pressed = {
                let resolved = resolved.clone();
                move || choice.with(|c| matches!(c, Some(FileChoice::Whole(r)) if *r == resolved)).to_string()
            };
            let described = trf("{choice}, for {path}", &[("choice", &label), ("path", &path)]);
            view! {
                button(r#type="button", class="btn btn-small btn-glass resolve-option", aria-pressed=pressed, aria-label=described, on:click=move |_| choice.set(Some(FileChoice::Whole(resolved.clone())))) {
                    (label)
                }
            }
        })
        .collect::<Vec<_>>();
    view! { div(class="flex flex-wrap gap-1") { (buttons) } }
}

/// A text file in pieces: the lines both branches agree on (folded far from a conflict), and each conflict.
fn pieces_view(
    pieces: Vec<MergePiece>,
    path: String,
    state: FileState,
    aside: Signal<Option<Vec<Option<PieceChoice>>>>,
    options: Vec<(Resolved, String)>,
    names: Names,
) -> View {
    let count = conflicts_in(&pieces);
    // The whole file, kept as one branch's version (a lock file, say), without going through its conflicts.
    let shortcuts = options
        .into_iter()
        .filter(|(resolved, _)| matches!(resolved, Resolved::Source | Resolved::Target))
        .map(|(resolved, label)| {
            let described = trf("{choice}, the whole of {path}", &[("choice", &label), ("path", &path)]);
            view! {
                button(r#type="button", class="btn btn-small resolve-shortcut", aria-label=described, on:click=move |_| {
                    if let Some(FileChoice::Pieces(choices)) = state.choice.get_clone_untracked() {
                        aside.set(Some(choices));
                    }
                    state.writing.set(BTreeMap::new());
                    state.choice.set(Some(FileChoice::Whole(resolved.clone())));
                }) { (label) }
            }
        })
        .collect::<Vec<_>>();
    let last = pieces.len().saturating_sub(1);
    let mut index = 0;
    let shown = pieces
        .into_iter()
        .enumerate()
        .map(|(at, piece)| match piece {
            MergePiece::Same { text } => same_view(text, at == 0, at == last),
            MergePiece::Conflict { target, source, base } => {
                let k = index;
                index += 1;
                let place = Place { path: path.clone(), number: (count > 1).then_some(k + 1) };
                conflict_view(k, count, place, target, source, base, state, names.clone())
            }
        })
        .collect::<Vec<_>>();
    let merged_note = if count == 0 {
        view! { p(class="text-sm text-muted") { (tr("Their lines merge without conflict: nothing to choose here.")) } }
    } else {
        view! {}
    };
    view! {
        div(class="space-y-1") {
            div(class="flex flex-wrap items-center gap-1 text-xs text-muted") { span { (tr("Whole file:")) } (shortcuts) }
            (merged_note)
            div(class="resolve-pieces") { (shown) }
        }
    }
}

/// Lines both branches agree on: those near a conflict shown, the others folded.
fn same_view(text: String, first: bool, last: bool) -> View {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let (head, tail) = (if first { 0 } else { CONTEXT }, if last { 0 } else { CONTEXT });
    if lines.len() <= head + tail + 1 {
        let shown = displayed(&text);
        return view! { pre(class="resolve-lines") { (shown) } };
    }
    let folded = lines.len() - head - tail;
    let (top, bottom) = (displayed(&lines[..head].concat()), displayed(&lines[lines.len() - tail..].concat()));
    let all = displayed(&text);
    let label = plural(folded, "{n} unchanged line", "{n} unchanged lines");
    let described = plural(folded, "Show {n} unchanged line", "Show {n} unchanged lines");
    let open = create_signal(false);
    let shown = move || {
        if open.get() {
            let all = all.clone();
            return view! { pre(class="resolve-lines") { (all) } };
        }
        let top_view = if head > 0 {
            let top = top.clone();
            view! { pre(class="resolve-lines") { (top) } }
        } else {
            view! {}
        };
        let bottom_view = if tail > 0 {
            let bottom = bottom.clone();
            view! { pre(class="resolve-lines") { (bottom) } }
        } else {
            view! {}
        };
        let (label, described) = (label.clone(), described.clone());
        view! {
            (top_view)
            button(r#type="button", class="resolve-fold", aria-label=described, on:click=move |_| open.set(true)) {
                (icon("menu-dots", "h-4 w-4")) (label)
            }
            (bottom_view)
        }
    };
    view! { (shown) }
}

/// A conflict (`place` names it for those who hear the page): each branch's lines, to keep one, both, or write
/// others; once chosen, the lines it keeps.
#[allow(clippy::too_many_arguments)]
fn conflict_view(
    k: usize,
    count: usize,
    place: Place,
    target: String,
    source: String,
    base: String,
    state: FileState,
    names: Names,
) -> View {
    let choice = state.choice;
    let mine = create_selector(move || match choice.with(|c| c.clone()) {
        Some(FileChoice::Pieces(choices)) => choices.get(k).cloned().flatten(),
        _ => None,
    });
    let set = move |picked: Option<PieceChoice>| {
        choice.update(|c| {
            if let Some(FileChoice::Pieces(choices)) = c
                && let Some(slot) = choices.get_mut(k)
            {
                *slot = picked;
            }
        });
    };
    // The lines being written, kept as they are typed (in the drafts too, so a reload or a visit elsewhere keeps them).
    let writing = create_selector(move || state.writing.with(|w| w.contains_key(&k)));
    let draft = create_signal(state.writing.with_untracked(|w| w.get(&k).cloned()).unwrap_or_default());
    create_effect(move || {
        let text = draft.get_clone();
        if state.writing.with_untracked(|w| w.get(&k).is_some_and(|t| *t != text)) {
            state.writing.update(|w| {
                w.insert(k, text);
            });
        }
    });
    let stop_writing = move || {
        state.writing.update(|w| {
            w.remove(&k);
        });
    };
    // After a choice, the conflict keeps the focus (the buttons that made it are gone).
    let boxed = create_node_ref();
    let title = if count == 1 {
        tr("Conflict").to_owned()
    } else {
        trf("Conflict {n} of {count}", &[("n", &(k + 1)), ("count", &count)])
    };
    let body = move || {
        let (target, source, base, names, title, place) =
            (target.clone(), source.clone(), base.clone(), names.clone(), title.clone(), place.clone());
        if writing.get() {
            let field = create_node_ref();
            on_mount(move || focus(field));
            let v = place.values();
            let described = place
                .pick(trf("The lines the conflict in {path} keeps", &v), trf("The lines conflict {n} in {path} keeps", &v));
            return view! {
                div(class="space-y-1") {
                    p(class="conflict-title") { (title) " · " (tr("your lines")) }
                    textarea(
                        r#ref=field,
                        class="code-editor conflict-editor",
                        aria-label=described,
                        "spellcheck"="false",
                        autocapitalize="off",
                        autocomplete="off",
                        "autocorrect"="off",
                        wrap="off",
                        bind:value=draft,
                    )
                    div(class="flex flex-wrap justify-end gap-1") {
                        button(r#type="button", class="btn btn-small", on:click=move |_| {
                            stop_writing();
                            focus(boxed);
                        }) { (tr("Cancel")) }
                        button(r#type="button", class="btn btn-small btn-primary", on:click=move |_| {
                            set(Some(PieceChoice::Written(draft.get_clone())));
                            stop_writing();
                            focus(boxed);
                        }) { (tr("Use these lines")) }
                    }
                }
            };
        }
        // What the person writes begins from what is chosen, else from both branches' lines.
        let start_writing = {
            let (target, source) = (target.clone(), source.clone());
            move |_: web_sys::MouseEvent| {
                let lines = chosen(&mine.get_clone_untracked().unwrap_or(PieceChoice::Both), &target, &source);
                let lines = shown_lines(&lines);
                draft.set(lines.clone());
                state.writing.update(|w| {
                    w.insert(k, lines);
                });
            }
        };
        match mine.get_clone() {
            Some(picked) => {
                let label = match &picked {
                    PieceChoice::Source => trf("Kept the {branch} lines", &[("branch", &names.source)]),
                    PieceChoice::Target => trf("Kept the {branch} lines", &[("branch", &names.target)]),
                    PieceChoice::Both => trf("Kept both, the {branch} lines first", &[("branch", &names.source)]),
                    PieceChoice::Written(_) => tr("Your lines").to_owned(),
                };
                let lines = chosen(&picked, &target, &source);
                let v = place.values();
                let edit_label = place.pick(
                    trf("Edit the lines of the conflict in {path}", &v),
                    trf("Edit the lines of conflict {n} in {path}", &v),
                );
                let change_label = place.pick(
                    trf("Choose again for the conflict in {path}", &v),
                    trf("Choose again for conflict {n} in {path}", &v),
                );
                let lines_view = if lines.is_empty() {
                    view! { p(class="conflict-empty") { (tr("No lines: they are removed.")) } }
                } else {
                    let shown = displayed(&lines);
                    view! { pre(class="resolve-lines") { (shown) } }
                };
                view! {
                    div(class="conflict-chosen") {
                        div(class="conflict-head") {
                            (icon("check-circle", "h-4 w-4 shrink-0"))
                            span(class="conflict-label") { (title) " · " (label) }
                            div(class="ml-auto flex shrink-0 gap-1/3") {
                                button(r#type="button", class="btn btn-small", aria-label=edit_label, on:click=start_writing) { (tr("Edit")) }
                                button(r#type="button", class="btn btn-small", aria-label=change_label, on:click=move |_| {
                                    set(None);
                                    focus(boxed);
                                }) { (crate::i18n::in_context(tr("conflict|Change"))) }
                            }
                        }
                        (lines_view)
                    }
                }
            }
            None => {
                let side_place = place.clone();
                let side = move |name: String, whose: &'static str, lines: String, picked: PieceChoice| {
                    let lines_view = if lines.is_empty() {
                        view! { p(class="conflict-empty") { (tr("No lines here.")) } }
                    } else {
                        let shown = displayed(&lines);
                        view! { pre(class="resolve-lines") { (shown) } }
                    };
                    let class = format!("conflict-side {whose}");
                    let v = side_place.values();
                    let named = [v[0], v[1], ("name", &name as &dyn Display)];
                    let described = side_place.pick(
                        trf("Keep the {name} lines of the conflict in {path}", &named),
                        trf("Keep the {name} lines of conflict {n} in {path}", &named),
                    );
                    view! {
                        div(class=class) {
                            div(class="conflict-head") {
                                span(class="conflict-label font-medium") { (name) }
                                button(r#type="button", class="btn btn-small", aria-label=described, on:click=move |_| {
                                    set(Some(picked.clone()));
                                    focus(boxed);
                                }) { (tr("Keep")) }
                            }
                            (lines_view)
                        }
                    }
                };
                let source_side = side(names.source.clone(), "source", source.clone(), PieceChoice::Source);
                let target_side = side(names.target.clone(), "target", target.clone(), PieceChoice::Target);
                let base_view = if base.is_empty() {
                    view! {}
                } else {
                    let lines = displayed(&base);
                    view! {
                        details(class="conflict-base") {
                            summary { (tr("How it was before either changed it")) }
                            pre(class="resolve-lines") { (lines) }
                        }
                    }
                };
                let v = place.values();
                let both_label = place.pick(
                    trf("Keep both sides of the conflict in {path}", &v),
                    trf("Keep both sides of conflict {n} in {path}", &v),
                );
                let own_label = place.pick(
                    trf("Write your own lines for the conflict in {path}", &v),
                    trf("Write your own lines for conflict {n} in {path}", &v),
                );
                view! {
                    div(class="conflict-choices") {
                        p(class="conflict-title") { (title) }
                        (source_side)
                        (target_side)
                        (base_view)
                        div(class="flex flex-wrap gap-1") {
                            button(r#type="button", class="btn btn-small", aria-label=both_label, on:click=move |_| {
                                set(Some(PieceChoice::Both));
                                focus(boxed);
                            }) { (tr("Keep both")) }
                            button(r#type="button", class="btn btn-small", aria-label=own_label, on:click=start_writing) {
                                (icon("pen", "h-4 w-4")) (tr("Write your own"))
                            }
                        }
                    }
                }
            }
        }
    };
    view! { div(r#ref=boxed, class="conflict-box", tabindex="-1") { (body) } }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choices_make_the_file() {
        let pieces = vec![
            MergePiece::Same { text: "one\n".into() },
            MergePiece::Conflict { target: "dev\n".into(), source: "feat\n".into(), base: "two\n".into() },
            MergePiece::Same { text: "three\n".into() },
            MergePiece::Conflict { target: "end dev".into(), source: "end feat".into(), base: String::new() },
        ];
        assert_eq!(compose(&pieces, &[Some(PieceChoice::Source), None]), None);
        assert_eq!(
            compose(&pieces, &[Some(PieceChoice::Both), Some(PieceChoice::Target)]).unwrap(),
            "one\nfeat\ndev\nthree\nend dev"
        );
        assert_eq!(
            compose(&pieces, &[Some(PieceChoice::Written("mine\r\nboth".into())), Some(PieceChoice::Both)]).unwrap(),
            "one\nmine\nboth\nthree\nend feat\nend dev"
        );
        assert_eq!(
            compose(&pieces, &[Some(PieceChoice::Written(String::new())), Some(PieceChoice::Source)]).unwrap(),
            "one\nthree\nend feat"
        );
    }

    #[test]
    fn written_lines_keep_the_file_s_line_ends() {
        assert_eq!(written("a\nb", true, "\r\n"), "a\r\nb\r\n");
        assert_eq!(written("a", false, "\n"), "a");
        assert_eq!(chosen(&PieceChoice::Both, "x\r\n", "y\r\n"), "y\r\nx\r\n");
        // Edited unchanged, the lines are as they were, a blank line at their end included.
        let both = chosen(&PieceChoice::Both, "fn b() {}\n\n", "fn a() {}\n\n");
        assert_eq!(written(&shown_lines(&both), true, "\n"), both);
        assert_eq!(displayed("\n"), " ");
    }

    #[test]
    fn choices_follow_the_conflicts_that_stay() {
        let conflict = |t: &str| MergePiece::Conflict { target: t.into(), source: format!("{t} feat"), base: String::new() };
        let file = |pieces: Vec<MergePiece>| ConflictFile {
            path: "x".into(),
            base: None,
            target: None,
            source: None,
            pieces: Some(pieces),
            note: None,
        };
        let before = file(vec![conflict("a"), MergePiece::Same { text: "s\n".into() }, conflict("b")]);
        let saved = FileDraft {
            file: Rc::new(before.clone()),
            choice: Some(FileChoice::Pieces(vec![Some(PieceChoice::Source), Some(PieceChoice::Target)])),
            writing: BTreeMap::from([(1, "mine".to_owned())]),
        };
        let (choice, writing, kept) = carry(&saved, &before);
        assert!(kept && writing.len() == 1 && choice == saved.choice);
        // The first conflict changed, a new one came before the second: the second keeps its choice and its lines.
        let now = file(vec![conflict("new"), conflict("a2"), conflict("b")]);
        let (choice, writing, kept) = carry(&saved, &now);
        assert_eq!(choice, Some(FileChoice::Pieces(vec![None, None, Some(PieceChoice::Target)])));
        assert_eq!(writing, BTreeMap::from([(2, "mine".to_owned())]));
        assert!(!kept);
    }
}
