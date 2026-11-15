//! Pull requests, in the Code pane and in the conversation: the list of a repository's pull requests, one pull request
//! (what it is for, who reviewed it, what it brings, and merging, closing or reopening it), opening one, and the card it
//! makes in the conversation, whose thread is its discussion.

use polybius_protocol::{
    Compare, EditPull, Id, LineComment, MergeMethod, MergePull, Mergeable, NewPull, NewReview, PullRequest, PullState,
    PullView, RepositoryView, Side, Verdict,
};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    code::{Load, commit_row, open_code, short, when},
    markdown,
    review::{Review, on_some_file, reviewed_change},
    store::{CodeView, Pane, ReviewDraft, Store},
    ui::{avatar, icon},
};

fn state_label(state: PullState) -> &'static str {
    match state {
        PullState::Open => "Open",
        PullState::Merged => "Merged",
        PullState::Closed => "Closed",
    }
}

/// A pull request's state as a small pill, in the theme's colours (open: the accent; merged: the theme's green).
fn state_pill(state: PullState) -> View {
    let class = match state {
        PullState::Open => "pull-state open",
        PullState::Merged => "pull-state merged",
        PullState::Closed => "pull-state closed",
    };
    view! { span(class=class) { (icon("git-pull-request", "h-3.5 w-3.5")) (state_label(state)) } }
}

/// Who reviewed it, in a few words: approvals and requests for changes.
fn reviews_summary(pull: &PullRequest) -> String {
    let approved = pull.reviews.iter().filter(|r| r.verdict == Verdict::Approved).count();
    let changes = pull.reviews.len() - approved;
    match (approved, changes) {
        (0, 0) => String::new(),
        (a, 0) => format!("{a} {}", if a == 1 { "approval" } else { "approvals" }),
        (0, c) => format!("changes asked by {c}"),
        (a, c) => format!("{a} {}, changes asked by {c}", if a == 1 { "approval" } else { "approvals" }),
    }
}

fn name_of(store: Store, user: Id) -> String {
    store.user(user).map_or_else(|| "Someone".to_owned(), |u| u.display_name)
}

/// The repository's pull requests: the open ones, or the merged and closed ones.
pub fn list(store: Store, channel: Id) -> View {
    let pulls = create_signal(Load::<Vec<PullRequest>>::Loading);
    let showing_open = create_signal(true);
    // Of answers that cross, only the latest request's counts.
    let asked = create_signal(0u32);
    create_effect(move || {
        store.code_version.track();
        let request = asked.get_untracked() + 1;
        asked.set(request);
        spawn_local(async move {
            let loaded = api::get::<Vec<PullRequest>>(&format!("/api/channels/{channel}/pulls")).await;
            if pulls.is_alive() && asked.get_untracked() == request {
                pulls.set(match loaded {
                    Ok(list) => Load::Ready(list),
                    Err(e) => Load::Failed(e.message),
                });
            }
        });
    });
    let counts = create_selector(move || match pulls.get_clone() {
        Load::Ready(list) => {
            let open = list.iter().filter(|p| p.state == PullState::Open).count();
            (open, list.len() - open)
        }
        _ => (0, 0),
    });
    let rows = move || {
        let open_wanted = showing_open.get();
        match pulls.get_clone() {
            Load::Loading => view! { p(class="px-1 py-2 text-sm text-faint") { "Loading…" } },
            Load::Failed(message) => view! { p(class="px-1 py-2 text-sm text-muted") { (message) } },
            Load::Ready(list) => {
                let shown: Vec<PullRequest> =
                    list.into_iter().filter(|p| (p.state == PullState::Open) == open_wanted).collect();
                if shown.is_empty() {
                    let (title, hint) = if open_wanted {
                        ("No open pull requests", "Push a branch, then propose it here for another one.")
                    } else {
                        ("Nothing merged or closed yet", "Merged and closed pull requests stay here.")
                    };
                    return view! {
                        div(class="space-y-1/3 px-1 py-4 text-center") {
                            p(class="text-sm font-semibold") { (title) }
                            p(class="text-sm text-muted") { (hint) }
                        }
                    };
                }
                let rows = shown.into_iter().map(|pull| row(store, pull)).collect::<Vec<_>>();
                view! { (rows) }
            }
        }
    };
    view! {
        div(class="space-y-1 px-1 pb-2 sm:px-1") {
            div(class="flex flex-wrap items-center gap-1 px-1/3") {
                div(class="segmented") {
                    button(r#type="button", class="segment", aria-pressed=move || showing_open.get().to_string(), on:click=move |_| showing_open.set(true)) {
                        "Open " span(class="tabular-nums text-faint") { (move || counts.get().0.to_string()) }
                    }
                    button(r#type="button", class="segment", aria-pressed=move || (!showing_open.get()).to_string(), on:click=move |_| showing_open.set(false)) {
                        "Done " span(class="tabular-nums text-faint") { (move || counts.get().1.to_string()) }
                    }
                }
                div(class="flex-1")
                button(r#type="button", class="btn btn-small btn-primary", on:click=move |_| store.code.set(CodeView::NewPull { source: None, target: None })) {
                    (icon("git-pull-request", "h-4 w-4")) "New pull request"
                }
            }
            div(class="space-y-1/3") { (rows) }
        }
    }
}

fn row(store: Store, pull: PullRequest) -> View {
    let id = pull.id;
    let title = pull.title.clone();
    let meta = format!(
        "#{} · {} · {} into {} · {}",
        pull.number,
        name_of(store, pull.author_id),
        pull.source,
        pull.target,
        when(pull.updated_at)
    );
    let reviews = reviews_summary(&pull);
    let pill = state_pill(pull.state);
    view! {
        button(r#type="button", class="commit-row", on:click=move |_| store.code.set(CodeView::Pull { id })) {
            span(class="min-w-0 flex-1") {
                span(class="block truncate text-sm font-medium text-text") { (title) }
                span(class="block truncate text-xs text-muted") { (meta) }
            }
            (if reviews.is_empty() { view! {} } else {
                let reviews = reviews.clone();
                view! { span(class="hidden shrink-0 text-xs text-muted sm:inline") { (reviews) } }
            })
            (pill)
        }
    }
}

/// Opening a pull request: a branch proposed for another, with a title and a description, and a look at what it would
/// bring before it is opened.
pub fn new_pull(
    store: Store,
    channel: Id,
    info: Signal<Load<RepositoryView>>,
    shown: String,
    source: Option<String>,
    target: Option<String>,
) -> View {
    let (branches, default) = info.with_untracked(|i| match i {
        Load::Ready(view) => (view.branches.iter().map(|b| b.name.clone()).collect::<Vec<_>>(), view.default_branch.clone()),
        _ => (Vec::new(), None),
    });
    let target_start = target
        .filter(|t| branches.contains(t))
        .or_else(|| default.clone())
        .or_else(|| branches.first().cloned())
        .unwrap_or_default();
    let shown = source.filter(|s| branches.contains(s)).unwrap_or(shown);
    let source_start = if branches.contains(&shown) && shown != target_start {
        shown
    } else {
        branches.iter().find(|b| **b != target_start).cloned().unwrap_or_default()
    };
    let source = create_signal(source_start);
    let target = create_signal(target_start);
    let title = create_signal(String::new());
    let title_touched = create_signal(false);
    let body = create_signal(String::new());
    let busy = create_signal(false);
    let preview = create_signal(None::<Result<Compare, String>>);
    // What it would bring, read again whenever the branches change; the title follows its commits until written.
    create_effect(move || {
        let (from, into) = (source.get_clone(), target.get_clone());
        preview.set(None);
        if from.is_empty() || into.is_empty() || from == into {
            return;
        }
        spawn_local(async move {
            let url = format!(
                "/api/channels/{channel}/repository/compare?target={}&source={}",
                markdown::encode(&into),
                markdown::encode(&from)
            );
            let loaded = api::get::<Compare>(&url).await;
            if !preview.is_alive() || source.get_clone_untracked() != from || target.get_clone_untracked() != into {
                return;
            }
            if let Ok(compared) = &loaded
                && !title_touched.get_untracked()
            {
                let suggested = match compared.commits.as_slice() {
                    [only] => only.summary.clone(),
                    _ => from.replace(['-', '_', '/'], " "),
                };
                title.set(suggested);
            }
            preview.set(Some(loaded.map_err(|e| e.message)));
        });
    });
    let open = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        busy.set(true);
        let form = NewPull {
            title: title.get_clone(),
            body: body.get_clone(),
            source: source.get_clone(),
            target: target.get_clone(),
        };
        spawn_local(async move {
            let opened = api::post::<PullRequest>(&format!("/api/channels/{channel}/pulls"), &form).await;
            if busy.is_alive() {
                busy.set(false);
            }
            match opened {
                // Only if this form is still open in this channel (the person may have gone elsewhere meanwhile).
                Ok(pull) if busy.is_alive() && store.current.get_untracked() == Some(channel) => {
                    store.code.set(CodeView::Pull { id: pull.id });
                }
                Ok(_) => {}
                Err(e) => store.fail(e),
            }
        });
    };
    let picker = move |chosen: Signal<String>, label: &'static str| {
        let options = branches
            .iter()
            .map(|name| {
                let (value, text, selected) = (name.clone(), name.clone(), chosen.with_untracked(|c| c == name));
                view! { option(value=value, selected=selected) { (text) } }
            })
            .collect::<Vec<_>>();
        view! {
            label(class="ref-picker glass-chip") {
                (icon("git-branch", "h-4 w-4 shrink-0"))
                select(aria-label=label, on:change=move |e| chosen.set(crate::code::select_value(&e))) { (options) }
                (icon("alt-arrow-down", "h-3.5 w-3.5 shrink-0 opacity-60"))
            }
        }
    };
    let from_picker = picker(source, "The branch proposed");
    let into_picker = picker(target, "The branch it goes into");
    let summary = move || match preview.get_clone() {
        None if source.with(String::is_empty) || target.with(String::is_empty) => {
            view! { p(class="text-sm text-muted") { "Push another branch first: a pull request proposes one branch for another." } }
        }
        None if source.with(|s| target.with(|t| s == t)) => {
            view! { p(class="text-sm text-muted") { "Choose two different branches." } }
        }
        None => view! { p(class="text-sm text-faint") { "Comparing…" } },
        Some(Err(message)) => view! { p(class="text-sm text-muted") { (message) } },
        Some(Ok(compared)) => {
            let commits = compared.commits.len();
            let files = compared.files.len();
            let counts = format!(
                "{commits}{} {} · {files} {} changed",
                if compared.more_commits { "+" } else { "" },
                if commits == 1 { "commit" } else { "commits" },
                if files == 1 { "file" } else { "files" }
            );
            let rows = compared.commits.into_iter().take(8).map(|c| commit_line(store, c)).collect::<Vec<_>>();
            view! {
                div(class="space-y-1") {
                    p(class="flex flex-wrap items-center gap-1 text-sm text-muted") { span { (counts) } (mergeable_line(&compared.mergeable, None)) }
                    div(class="listing p-1/2") { (rows) }
                }
            }
        }
    };
    let ready = move || {
        !busy.get()
            && title.with(|t| !t.trim().is_empty())
            && preview.with(|p| matches!(p, Some(Ok(c)) if c.mergeable != Mergeable::Nothing))
    };
    view! {
        form(class="space-y-2 px-1 pb-3 sm:px-2", on:submit=open) {
            button(r#type="button", class="btn btn-small", on:click=move |_| store.code.set(CodeView::Pulls)) {
                (icon("alt-arrow-left", "h-4 w-4")) "Pull requests"
            }
            h2(class="text-lg font-semibold tracking-tight") { "A new pull request" }
            div(class="flex flex-wrap items-center gap-1 text-sm text-muted") {
                span { "Propose" } (from_picker) span { "for" } (into_picker)
            }
            label(class="block") {
                span(class="label") { "Title" }
                input(class="field", maxlength="200", bind:value=title, on:input=move |_| title_touched.set(true))
            }
            label(class="block") {
                span(class="label") { "What it is for" }
                textarea(class="field min-h-28 rounded py-1", rows="5", placeholder="What it changes, and why. Markdown works; mention someone to bring them in.", bind:value=body)
            }
            (summary)
            div(class="flex justify-end") {
                button(r#type="submit", class="btn btn-primary", disabled=move || !ready()) {
                    (icon("git-pull-request", "h-[18px] w-[18px]")) "Open the pull request"
                }
            }
        }
    }
}

/// Whether it merges, in words.
fn mergeable_line(mergeable: &Mergeable, pull: Option<&PullRequest>) -> View {
    match mergeable {
        Mergeable::Clean => view! { span(class="merge-note clean") { (icon("check-circle", "h-4 w-4")) "Merges cleanly" } },
        Mergeable::Conflicts { files } => {
            let into = pull.map_or_else(|| "the target".to_owned(), |p| p.target.clone());
            let from = pull.map_or_else(|| "this branch".to_owned(), |p| p.source.clone());
            let listed = files.iter().take(4).cloned().collect::<Vec<_>>().join(", ");
            let more = files.len().saturating_sub(4);
            let listed = match more {
                0 => listed,
                1 => format!("{listed} and 1 other"),
                n => format!("{listed} and {n} others"),
            };
            let what = if listed.is_empty() { "Conflicts".to_owned() } else { format!("Conflicts in {listed}") };
            // Resolved from the pull request once it is open, or with git.
            let text = if pull.is_some() {
                format!("{what}: resolve them here, or merge {into} into {from} on your machine, then push.")
            } else {
                format!("{what}: resolve them from the pull request once it is open, or merge {into} into {from} with git.")
            };
            view! { span(class="merge-note conflict") { (icon("danger-triangle", "h-4 w-4")) (text) } }
        }
        Mergeable::Nothing => view! { span(class="merge-note") { "Nothing to merge: the target has it all." } },
        Mergeable::Missing => view! { span(class="merge-note") { "One of its branches no longer exists." } },
    }
}

/// One pull request: its title and state, what it is for, its reviews, merging it, and what it brings (its commits and
/// its changes).
pub fn pull(store: Store, channel: Id, id: Id) -> View {
    let view_data = create_signal(Load::<PullView>::Loading);
    let asked = create_signal(0u32);
    create_effect(move || {
        store.code_version.track();
        let request = asked.get_untracked() + 1;
        asked.set(request);
        spawn_local(async move {
            let loaded = api::get::<PullView>(&format!("/api/pulls/{id}")).await;
            if view_data.is_alive() && asked.get_untracked() == request {
                view_data.set(match loaded {
                    Ok(view) => Load::Ready(view),
                    Err(e) => Load::Failed(e.message),
                });
            }
        });
    });
    let back = view! {
        button(r#type="button", class="btn btn-small", on:click=move |_| store.code.set(CodeView::Pulls)) {
            (icon("alt-arrow-left", "h-4 w-4")) "Pull requests"
        }
    };
    // Rebuilt only when the pull request or what it brings changes, not on every reload.
    let shown = create_selector(move || match view_data.get_clone() {
        Load::Ready(view) => Some(view),
        _ => None,
    });
    let failed = create_selector(move || match view_data.get_clone() {
        Load::Failed(message) => Some(message),
        _ => None,
    });
    // What the person chose or is writing outlives the reloads (someone reviews, someone pushes).
    let choices = Choices {
        busy: create_signal(false),
        method: create_signal(MergeMethod::Merge),
        tab: create_signal(0u8),
        editing: create_signal(false),
        title_draft: create_signal(String::new()),
        body_draft: create_signal(String::new()),
        changes: create_signal((String::new(), String::new())),
        comments: create_signal(Vec::new()),
        writing: create_signal(None),
        comment_draft: create_signal(String::new()),
        sending: create_signal(false),
    };
    // A comment being written outlives leaving the pull request (for a commit, the conversation): kept in the store.
    let saved = store.review_drafts.with_untracked(|drafts| drafts.get(&id).cloned());
    if let Some(saved) = &saved {
        choices.comment_draft.set(saved.text.clone());
    }
    create_effect(move || {
        let text = choices.comment_draft.get_clone();
        let writing = choices.writing.get_clone();
        let changes = choices.changes.get_clone();
        store.review_drafts.update(|drafts| {
            if text.is_empty() && writing.is_none() {
                drafts.remove(&id);
            } else {
                drafts.insert(id, ReviewDraft { changes, writing, text });
            }
        });
    });
    // The comments on its lines, placed in the changes shown, read again as they change.
    let fetched = create_signal(0u32);
    create_effect(move || {
        store.comments_version.track();
        let compared = shown.with(|v| v.as_ref().and_then(|v| v.compare.as_ref().map(|c| (c.base.clone(), c.head.clone()))));
        let Some((base, head)) = compared else {
            // Nothing to show a comment in.
            if shown.with(Option::is_some) && store.code_focus.with_untracked(Option::is_some) {
                store.code_focus.set(None);
            }
            return;
        };
        // Placed in other changes, they would stand on the wrong lines.
        let other = choices.changes.with_untracked(|c| c.0 != base || c.1 != head);
        if other {
            let first = choices.changes.with_untracked(|c| c.0.is_empty());
            choices.comments.set(Vec::new());
            choices.changes.set((base.clone(), head.clone()));
            if first {
                // Back on the changes it was written on: the comment's box opens where it was.
                if let Some(saved) = saved.clone().filter(|s| s.changes == (base.clone(), head.clone())) {
                    choices.writing.set(saved.writing);
                }
            } else if choices.writing.with_untracked(Option::is_some) {
                // A line being commented on may be another one now: it is chosen again, and what was written is kept.
                choices.writing.set(None);
                store.notice.set(Some(
                    "The changes moved on while you were writing: choose the line again (what you wrote is kept).".into(),
                ));
            }
        }
        let request = fetched.get_untracked() + 1;
        fetched.set(request);
        spawn_local(async move {
            let loaded = api::get::<Vec<LineComment>>(&format!("/api/pulls/{id}/comments?base={base}&head={head}")).await;
            if !fetched.is_alive() || fetched.get_untracked() != request {
                return;
            }
            match loaded {
                Ok(list) => choices.comments.set(list),
                Err(e) => store.fail(e),
            }
            // A comment asked for but not among them (deleted since, say) is not looked for any longer.
            gloo_timers::callback::Timeout::new(800, move || {
                if fetched.is_alive() {
                    store.code_focus.set(None);
                }
            })
            .forget();
        });
    });
    // A comment asked for from its thread is among the changes.
    create_effect(move || {
        if store.code_focus.with(Option::is_some) {
            choices.tab.set(1);
        }
    });
    let body = move || match (shown.get_clone(), failed.get_clone()) {
        (Some(view), _) => untrack(|| pull_body(store, view, choices)),
        (None, Some(message)) => view! { p(class="px-1 py-2 text-sm text-muted") { (message) } },
        (None, None) => view! { p(class="px-1 py-2 text-sm text-faint") { "Loading…" } },
    };
    // What it brings is rebuilt only when that changes, not when it is reviewed, retitled or merged: a comment being
    // written there keeps its box (and a phone its keyboard), and each file stays as it was folded.
    let brought = create_selector(move || {
        shown.with(|v| {
            v.as_ref().map(|v| {
                let compare = v.compare.clone().map(|mut c| {
                    c.mergeable = Mergeable::Nothing;
                    c
                });
                (v.pull.message_id, v.pull.state == PullState::Open, compare)
            })
        })
    });
    let what = move || match brought.get_clone() {
        Some((thread, open, compare)) => untrack(|| what_it_brings(store, channel, thread, open, compare, choices)),
        None => view! {},
    };
    view! {
        div(class="space-y-2 px-1 pb-3 sm:px-2") {
            (back)
            (body)
            (what)
        }
    }
}

/// A pull request view's own state: kept across the reloads that rebuild what it shows.
#[derive(Clone, Copy)]
struct Choices {
    busy: Signal<bool>,
    method: Signal<MergeMethod>,
    /// 0: its commits, 1: its changes.
    tab: Signal<u8>,
    editing: Signal<bool>,
    title_draft: Signal<String>,
    body_draft: Signal<String>,
    /// The comments on its lines, and the changes they are placed in (where the branches part, the branch's tip).
    changes: Signal<(String, String)>,
    comments: Signal<Vec<LineComment>>,
    /// The line a comment is being written on, and what is written.
    writing: Signal<Option<(String, Side, i64)>>,
    comment_draft: Signal<String>,
    sending: Signal<bool>,
}

fn pull_body(store: Store, view: PullView, choices: Choices) -> View {
    let PullView { pull, compare } = view;
    let me = store.me_id();
    let is_admin = store.is_admin();
    let id = pull.id;
    let Choices { busy, method, editing, title_draft, body_draft, .. } = choices;

    let act = move |path: String, what: Action| {
        busy.set(true);
        spawn_local(async move {
            let done = match what {
                Action::Review(verdict) => api::post::<PullRequest>(&path, &NewReview { verdict }).await,
                Action::Merge(method) => api::post::<PullRequest>(&path, &MergePull { method }).await,
                Action::Edit(form) => api::patch::<PullRequest>(&path, &form).await,
            };
            match done {
                // The card's change comes back live, and reads this view again; its buttons stay off until then.
                Ok(_) => {
                    store.code_version.update(|v| *v += 1);
                    if busy.is_alive() {
                        gloo_timers::callback::Timeout::new(1500, move || {
                            if busy.is_alive() {
                                busy.set(false);
                            }
                        })
                        .forget();
                    }
                }
                Err(e) => {
                    if busy.is_alive() {
                        busy.set(false);
                    }
                    store.fail(e);
                }
            }
        });
    };

    let head = compare.as_ref().map(|c| c.head.clone());
    let author = name_of(store, pull.author_id);
    let meta = match pull.state {
        PullState::Open => format!("{author} proposes {} for {}", pull.source, pull.target),
        PullState::Merged => format!(
            "{} merged {} into {}",
            pull.merged_by.map_or_else(|| "Someone".to_owned(), |u| name_of(store, u)),
            pull.source,
            pull.target
        ),
        PullState::Closed => format!("{author} proposed {} for {}; closed", pull.source, pull.target),
    };
    let meta = format!("{meta} · #{} · {}", pull.number, when(pull.created_at));
    let usernames: Vec<String> = store.users.with_untracked(|users| users.iter().map(|u| u.username.clone()).collect());
    let description = if pull.body.is_empty() {
        view! { p(class="text-sm text-faint") { "No description." } }
    } else {
        let html = markdown::render(&pull.body, &usernames, None);
        view! { div(class="message-body readme break-words text-[15px] leading-relaxed", dangerously_set_inner_html=html, on:click=crate::notes::follow_link) }
    };
    let may_rewrite = pull.author_id == me || is_admin;
    let open = pull.state == PullState::Open;

    let reviews = pull
        .reviews
        .iter()
        .map(|review| {
            let verdict = match review.verdict {
                Verdict::Approved => "approved",
                Verdict::ChangesRequested => "asked for changes",
            };
            let earlier = head.as_ref().is_some_and(|h| *h != review.commit) && open;
            let text =
                format!("{} {verdict}{}", name_of(store, review.user_id), if earlier { " (an earlier version)" } else { "" });
            let class = if review.verdict == Verdict::Approved { "review approved" } else { "review changes" };
            let picture = avatar(store, review.user_id, "h-6 w-6 text-[9px]");
            view! { span(class=class) { (picture) (text) } }
        })
        .collect::<Vec<_>>();
    let reviews_view = if reviews.is_empty() {
        view! {}
    } else {
        view! { div(class="flex flex-wrap gap-1") { (reviews) } }
    };

    let review_buttons = if open && pull.author_id != me {
        let (approve, changes) = (format!("/api/pulls/{id}/reviews"), format!("/api/pulls/{id}/reviews"));
        view! {
            button(r#type="button", class="btn btn-small btn-glass", disabled=move || busy.get(), on:click=move |_| act(approve.clone(), Action::Review(Verdict::Approved))) {
                (icon("like", "h-4 w-4")) "Approve"
            }
            button(r#type="button", class="btn btn-small btn-glass", disabled=move || busy.get(), on:click=move |_| act(changes.clone(), Action::Review(Verdict::ChangesRequested))) {
                (icon("chat-square-arrow", "h-4 w-4")) "Ask for changes"
            }
        }
    } else {
        view! {}
    };
    let message_id = pull.message_id;
    let discuss = view! {
        button(r#type="button", class="btn btn-small btn-glass", on:click=move |_| { store.pane.set(Pane::Chat); store.open_thread(message_id); }) {
            (icon("chat-round-line", "h-4 w-4")) "Discussion"
        }
    };
    let state_button = match pull.state {
        PullState::Open => {
            let path = format!("/api/pulls/{id}");
            view! {
                button(r#type="button", class="btn btn-small", disabled=move || busy.get(), on:click=move |_| act(path.clone(), Action::Edit(EditPull { state: Some(PullState::Closed), ..EditPull::default() }))) {
                    "Close"
                }
            }
        }
        PullState::Closed => {
            let path = format!("/api/pulls/{id}");
            view! {
                button(r#type="button", class="btn btn-small", disabled=move || busy.get(), on:click=move |_| act(path.clone(), Action::Edit(EditPull { state: Some(PullState::Open), ..EditPull::default() }))) {
                    "Reopen"
                }
            }
        }
        PullState::Merged => view! {},
    };
    let edit_button = if may_rewrite {
        let (title_now, body_now) = (pull.title.clone(), pull.body.clone());
        view! {
            button(r#type="button", class="btn btn-small", on:click=move |_| {
                // Opened on what it says now.
                if !editing.get() {
                    title_draft.set(title_now.clone());
                    body_draft.set(body_now.clone());
                }
                editing.set(!editing.get());
            }) { (icon("pen", "h-4 w-4")) "Edit" }
        }
    } else {
        view! {}
    };
    let editor = move || {
        if !editing.get() {
            return view! {};
        }
        let path = format!("/api/pulls/{id}");
        view! {
            div(class="space-y-1 rounded bg-[var(--hover)] p-1") {
                input(class="field", maxlength="200", aria-label="Title", bind:value=title_draft)
                textarea(class="field min-h-28 rounded py-1", rows="5", aria-label="What it is for", bind:value=body_draft)
                div(class="flex justify-end gap-1") {
                    button(r#type="button", class="btn btn-small", on:click=move |_| editing.set(false)) { "Cancel" }
                    button(r#type="button", class="btn btn-small btn-primary", disabled=move || busy.get(), on:click=move |_| {
                        editing.set(false);
                        act(path.clone(), Action::Edit(EditPull { title: Some(title_draft.get_clone()), body: Some(body_draft.get_clone()), state: None }));
                    }) { "Save" }
                }
            }
        }
    };

    let merge_box = match (&compare, open) {
        (_, false) => view! {},
        (None, true) => {
            let line = mergeable_line(&Mergeable::Missing, Some(&pull));
            view! { div(class="merge-box") { (line) } }
        }
        (Some(compared), true) => {
            let line = mergeable_line(&compared.mergeable, Some(&pull));
            let clean = compared.mergeable == Mergeable::Clean;
            let conflicts = matches!(compared.mergeable, Mergeable::Conflicts { .. });
            let path = format!("/api/pulls/{id}/merge");
            let controls = if conflicts {
                view! {
                    div(class="flex flex-wrap items-center gap-1") {
                        button(r#type="button", class="btn btn-primary", on:click=move |_| store.code.set(CodeView::Resolve { id })) {
                            (icon("git-diff", "h-[18px] w-[18px]")) "Resolve conflicts"
                        }
                    }
                }
            } else if clean {
                view! {
                    div(class="flex flex-wrap items-center gap-1") {
                        div(class="segmented") {
                            button(r#type="button", class="segment", aria-pressed=move || (method.get() == MergeMethod::Merge).to_string(), on:click=move |_| method.set(MergeMethod::Merge)) { "Merge commit" }
                            button(r#type="button", class="segment", aria-pressed=move || (method.get() == MergeMethod::Squash).to_string(), on:click=move |_| method.set(MergeMethod::Squash)) { "Squash" }
                        }
                        button(r#type="button", class="btn btn-primary", disabled=move || busy.get(), on:click=move |_| act(path.clone(), Action::Merge(method.get()))) {
                            (icon("git-pull-request", "h-[18px] w-[18px]")) "Merge"
                        }
                    }
                }
            } else {
                view! {}
            };
            view! { div(class="merge-box") { (line) (controls) } }
        }
    };

    let title = pull.title.clone();
    let pill = state_pill(pull.state);
    view! {
        div(class="space-y-1") {
            div(class="flex flex-wrap items-start gap-1") {
                h2(class="min-w-0 flex-1 text-lg font-semibold leading-snug tracking-tight") { (title) }
                (pill)
            }
            p(class="text-xs text-muted") { (meta) }
            (editor)
            (description)
            (reviews_view)
            div(class="flex flex-wrap items-center gap-1") {
                (review_buttons)
                (discuss)
                (edit_button)
                (state_button)
            }
            (merge_box)
        }
    }
}

/// What a pull request brings: its commits, and its changes with the comments on their lines (in the thread of its card,
/// `thread`).
fn what_it_brings(store: Store, channel: Id, thread: Id, open: bool, compare: Option<Compare>, choices: Choices) -> View {
    let Choices { tab, changes, comments, writing, comment_draft, sending, .. } = choices;
    let review = Review { store, channel, thread, changes, comments, writing, draft: comment_draft, sending };
    match compare {
        None => view! {
            p(class="text-sm text-muted") {
                (if open { "Its branches can no longer be compared." } else { "What it brought can no longer be shown." })
            }
        },
        Some(compared) => {
            let commit_count = format!("Commits {}{}", compared.commits.len(), if compared.more_commits { "+" } else { "" });
            let file_count = format!("Changes {}", compared.files.len());
            let commits = compared.commits.into_iter().map(|c| commit_row(store, c)).collect::<Vec<_>>();
            let known: Vec<(String, String)> =
                compared.files.iter().map(|f| (f.path.clone(), f.old_path.clone().unwrap_or_else(|| f.path.clone()))).collect();
            let commentable = compared.files.iter().any(|f| f.patch.is_some());
            let cut = compared.truncated;
            let files = compared.files.into_iter().map(|f| reviewed_change(review, f)).collect::<Vec<_>>();
            let truncated = if compared.truncated {
                view! { p(class="hint mt-0") { "Some changes are too long to show here: clone the repository to see them all." } }
            } else {
                view! {}
            };
            let how = if commentable {
                let coarse = web_sys::window()
                    .and_then(|w| w.match_media("(pointer: coarse)").ok().flatten())
                    .is_some_and(|q| q.matches());
                let words =
                    if coarse { "Tap a line's number to comment on it." } else { "Click a line's number to comment on it." };
                view! { p(class="hint mt-0") { (words) } }
            } else {
                view! {}
            };
            // Comments on files these changes no longer touch stay in the discussion.
            let elsewhere =
                create_selector(move || comments.with(|all| all.iter().filter(|c| !on_some_file(c, &known)).count()));
            let elsewhere_view = move || match elsewhere.get() {
                0 => view! {},
                n => {
                    // Some files are left out when there are too many: those may be the ones.
                    let files = if cut { "not shown here" } else { "these changes no longer touch" };
                    let words = if n == 1 {
                        format!("1 comment is on a file {files}: it stays in the discussion.")
                    } else {
                        format!("{n} comments are on files {files}: they stay in the discussion.")
                    };
                    view! { p(class="hint mt-0") { (words) } }
                }
            };
            // Each list is made once, then shown or hidden.
            view! {
                div(class="segmented") {
                    button(r#type="button", class="segment", aria-pressed=move || (tab.get() == 0).to_string(), on:click=move |_| tab.set(0)) { (commit_count) }
                    button(r#type="button", class="segment", aria-pressed=move || (tab.get() == 1).to_string(), on:click=move |_| tab.set(1)) { (file_count) }
                }
                div(class=move || if tab.get() == 0 { "listing p-1/2" } else { "hidden" }) { (commits) }
                div(class=move || if tab.get() == 1 { "space-y-1" } else { "hidden" }) { (how) (truncated) (elsewhere_view) (files) }
            }
        }
    }
}

/// A commit in the preview of a pull request being opened: shown, not followed (leaving would lose the form).
fn commit_line(store: Store, commit: polybius_protocol::CommitSummary) -> View {
    let sha = short(&commit.id);
    let by = crate::code::made_by(store, &commit.author, commit.author_id, commit.committer.as_deref(), commit.committer_id);
    let meta = format!("{by} · {}", when(commit.time));
    let summary = commit.summary;
    view! {
        div(class="commit-row cursor-default hover:bg-transparent") {
            span(class="min-w-0 flex-1") {
                span(class="block truncate text-sm font-medium text-text") { (summary) }
                span(class="block truncate text-xs text-muted") { (meta) }
            }
            span(class="sha") { (sha) }
        }
    }
}

/// What a button of a pull request does.
enum Action {
    Review(Verdict),
    Merge(MergeMethod),
    Edit(EditPull),
}

/// A pull request's card in the conversation: its title and state, its branches and reviews, and a way to it. Its
/// thread (under the message, as any thread) is its discussion.
pub fn card(store: Store, pull: PullRequest) -> View {
    let id = pull.id;
    let title = format!("#{} {}", pull.number, pull.title);
    let pill = state_pill(pull.state);
    let reviews = reviews_summary(&pull);
    let (source, target) = (pull.source.clone(), pull.target.clone());
    let merged_by = match (pull.state, pull.merged_by) {
        (PullState::Merged, Some(user)) => format!("merged by {}", name_of(store, user)),
        _ => String::new(),
    };
    let extra = [reviews, merged_by].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
    let commit = pull.merge_commit.as_deref().map(short);
    view! {
        div(class="pull-card") {
            div(class="flex flex-wrap items-center gap-1") {
                span(class="min-w-0 flex-1 text-[15px] font-semibold leading-snug") { (title) }
                (pill)
            }
            p(class="flex flex-wrap items-center gap-1/2 text-sm text-muted") {
                span(class="ref-name") { (source) } span { "into" } span(class="ref-name") { (target) }
                (if extra.is_empty() { view! {} } else { let extra = extra.clone(); view! { span(class="text-xs") { "· " (extra) } } })
                (match commit.clone() { Some(sha) => view! { span(class="sha") { (sha) } }, None => view! {} })
            }
            div(class="flex gap-1") {
                button(r#type="button", class="btn btn-small btn-glass", on:click=move |_| open_code(store, CodeView::Pull { id }, None)) {
                    (icon("git-pull-request", "h-4 w-4")) "Open"
                }
            }
        }
    }
}
