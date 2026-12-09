//! A channel's publication, in its settings: its code, without the team's notes, pushed to a public repository (see
//! the server's `mirror`). The workspace's heads see it and set where it goes, which branches, what is left out, how
//! addresses are rewritten, the texts replaced and the words that must not go out; a head, or an admin, turns it on,
//! makes the deploy key (shown with Copy and the step on GitHub) and sets what the scan lets through. A dry run shows
//! exactly what would go out (the commits, the files at the tip, what the branches' `.mirror-exempt` lets through, the
//! scan); the first publication to a repository is confirmed with the number of commits it pushes.
//!
//! The workspace's own part is in the settings (`workspace_card`, its heads): the base its channels' repositories are
//! under on a git host, the host key trusted there, and the workspace's key. A channel with no address of its own shows
//! where the base sends it, as what its address is when left empty, and which key it pushes with.

use polybius_protocol::{
    ChannelKind, Id,
    access::Act,
    mirror::{
        AddressRewrite, CheckMirrorBase, EXEMPT_FILE, EditMirror, EditMirrorBase, Finding, FindingKind, GITHUB, Mirror, MirrorBase, MirrorBaseCheck, MirrorPlan,
        MirrorSettings, PublishMirror, Replacement,
    },
};
use sycamore::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{plural, pluralf, tr, trf},
    store::Store,
    ui::icon,
};

/// A list, one entry a line.
fn lines_of(list: &[String]) -> String {
    list.join("\n")
}

/// The entries of a text, one a line, blanks dropped.
fn list_of(text: &str) -> Vec<String> {
    text.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned).collect()
}

/// The address rewrites, one a line: the pattern, then what it becomes.
fn rewrites_text(rewrites: &[AddressRewrite]) -> String {
    rewrites.iter().map(|r| format!("{} {}", r.from, r.to)).collect::<Vec<_>>().join("\n")
}

/// The address rewrites written one a line (a pattern alone becomes GitHub's address for the person). A line as it was
/// `shown` names whom it did then (`AddressRewrite::party`), whatever their username is now; whom one typed or changed
/// names is found by the server, as it keeps it: whoever has that username now.
fn rewrites_of(text: &str, shown: &[AddressRewrite]) -> Vec<AddressRewrite> {
    text.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let from = words.next()?.to_owned();
            let to = words.next().unwrap_or(GITHUB).to_owned();
            let party = shown.iter().find(|s| s.from == from && s.to == to).and_then(|s| s.party);
            Some(AddressRewrite { from, to, party })
        })
        .collect()
}

/// What starts a replacement's line when it is a regular expression.
const REGEX: &str = "re:";
/// What stands between a replacement's text and what it becomes.
const ARROW: &str = " => ";

/// The replacements, one a line: the text (`re:` before a regular expression), `=>`, what it becomes.
fn replacements_text(replacements: &[Replacement]) -> String {
    let line = |r: &Replacement| {
        let from = format!("{}{}", if r.regex { REGEX } else { "" }, r.from);
        if r.to.is_empty() { format!("{from}{}", ARROW.trim_end()) } else { format!("{from}{ARROW}{}", r.to) }
    };
    replacements.iter().map(line).collect::<Vec<_>>().join("\n")
}

/// The replacements written one a line (with no `=>`, the text goes).
fn replacements_of(text: &str) -> Vec<Replacement> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| {
            let (from, to) = match line.split_once(ARROW) {
                Some((from, to)) => (from.trim(), to.trim()),
                None => (line.strip_suffix(ARROW.trim_end()).unwrap_or(line).trim(), ""),
            };
            let (from, regex) = match from.strip_prefix(REGEX) {
                Some(pattern) => (pattern, true),
                None => (from, false),
            };
            Replacement { from: from.to_owned(), to: to.to_owned(), regex }
        })
        .collect()
}

/// A commit's short id.
fn short(id: &str) -> &str {
    &id[..id.len().min(7)]
}

/// What the form holds, as the settings it would save.
#[derive(Clone, Copy)]
struct Form {
    remote: Signal<String>,
    repository: Signal<String>,
    branches: Signal<String>,
    exclude: Signal<String>,
    rewrites: Signal<String>,
    fallback: Signal<String>,
    replacements: Signal<String>,
    words: Signal<String>,
    allow: Signal<String>,
    host_key: Signal<String>,
}

impl Form {
    fn new() -> Self {
        Form {
            remote: create_signal(String::new()),
            repository: create_signal(String::new()),
            branches: create_signal(String::new()),
            exclude: create_signal(String::new()),
            rewrites: create_signal(String::new()),
            fallback: create_signal(String::new()),
            replacements: create_signal(String::new()),
            words: create_signal(String::new()),
            allow: create_signal(String::new()),
            host_key: create_signal(String::new()),
        }
    }

    /// Puts the settings in the form.
    fn fill(self, settings: &MirrorSettings) {
        self.remote.set(settings.remote.clone());
        self.repository.set(settings.repository.clone());
        self.branches.set(lines_of(&settings.branches));
        self.exclude.set(lines_of(&settings.exclude));
        self.rewrites.set(rewrites_text(&settings.rewrites));
        self.fallback.set(settings.fallback.clone());
        self.replacements.set(replacements_text(&settings.replacements));
        self.words.set(lines_of(&settings.words));
        self.allow.set(lines_of(&settings.allow));
        self.host_key.set(settings.host_key.clone());
    }

    /// What changed from `saved`, as an edit (the admin's fields only if `admin`; under the workspace's base, the
    /// repository's name there, else its whole address).
    fn changes(self, saved: &MirrorSettings, admin: bool, base: bool) -> EditMirror {
        let differs = |now: String, was: String| (now.trim() != was.trim()).then_some(now);
        let (remote, repository) = if base {
            let now = self.repository.get_clone();
            (None, (!now.trim().is_empty()).then(|| differs(now, saved.repository.clone())).flatten())
        } else {
            (differs(self.remote.get_clone(), saved.remote.clone()), None)
        };
        let branches = differs(self.branches.get_clone(), lines_of(&saved.branches)).map(|t| list_of(&t));
        let exclude = differs(self.exclude.get_clone(), lines_of(&saved.exclude)).map(|t| list_of(&t));
        let rewrites =
            differs(self.rewrites.get_clone(), rewrites_text(&saved.rewrites)).map(|t| rewrites_of(&t, &saved.rewrites));
        let fallback = differs(self.fallback.get_clone(), saved.fallback.clone());
        let replacements =
            differs(self.replacements.get_clone(), replacements_text(&saved.replacements)).map(|t| replacements_of(&t));
        let words = differs(self.words.get_clone(), lines_of(&saved.words)).map(|t| list_of(&t));
        let (allow, host_key) = if admin {
            (
                differs(self.allow.get_clone(), lines_of(&saved.allow)).map(|t| list_of(&t)),
                differs(self.host_key.get_clone(), saved.host_key.clone()),
            )
        } else {
            (None, None)
        };
        EditMirror { remote, repository, branches, exclude, rewrites, fallback, replacements, words, allow, host_key, on: None }
    }
}

/// Whether an edit changes anything.
fn changes_anything(edit: &EditMirror) -> bool {
    *edit != EditMirror::default()
}

/// A labelled field of the form.
fn field(label: &'static str, hint: &'static str, value: Signal<String>, rows: Option<&'static str>, locked: bool) -> View {
    let control = match rows {
        Some(rows) => view! {
            textarea(class="field font-mono text-xs", rows=rows, "spellcheck"="false", autocapitalize="off", readonly=locked, bind:value=value)
        },
        None => view! {
            input(class="field font-mono text-xs", "spellcheck"="false", autocapitalize="off", autocomplete="off", readonly=locked, bind:value=value)
        },
    };
    view! {
        label(class="block") {
            span(class="label") { (label) }
            (control)
            p(class="hint") { (hint) }
        }
    }
}

/// Where the publication goes: the repository's own address; left empty, under the workspace's base (`default`, shown
/// in its place), if it has one.
/// Where it goes: under the workspace's base (`base`), its repository's name there (`name`, `suggested` offered while
/// none is chosen); else its whole address (`remote`).
fn repository_field(
    remote: Signal<String>,
    name: Signal<String>,
    base: Option<String>,
    suggested: String,
    locked: bool,
) -> View {
    match base {
        Some(base) => {
            let hint = trf(
                "Every channel of the workspace is published under its base, {base}: name its repository there. Once it is turned on, the name stays, whatever the channel is called.",
                &[("base", &base)],
            );
            view! {
                label(class="block") {
                    span(class="label") { (tr("Repository")) }
                    span(class="flex items-center gap-1/3") {
                        span(class="font-mono text-xs text-muted flex-none") { (base) }
                        input(class="field font-mono text-xs", "spellcheck"="false", autocapitalize="off", autocomplete="off", placeholder=suggested, readonly=locked, bind:value=name)
                        span(class="font-mono text-xs text-muted flex-none") { ".git" }
                    }
                    p(class="hint") { (hint) }
                }
            }
        }
        None => view! {
            label(class="block") {
                span(class="label") { (tr("Repository")) }
                input(class="field font-mono text-xs", "spellcheck"="false", autocapitalize="off", autocomplete="off", readonly=locked, bind:value=remote)
                p(class="hint") { (tr("Its SSH address, such as git@github.com:Org/repo.git. With a base for the workspace (its settings, Publishing), every channel goes under it.")) }
            }
        },
    }
}

/// A finding, in words.
fn finding_row(finding: Finding) -> View {
    let kind = match finding.kind {
        FindingKind::Excluded => tr("Left out"),
        FindingKind::Address => tr("Address"),
        FindingKind::Secret => tr("Secret"),
        FindingKind::Word => tr("Word"),
    };
    let place = match (&finding.path, finding.line, &finding.commit) {
        (Some(path), Some(line), _) => trf("{path}, line {line}", &[("path", path), ("line", &line)]),
        (Some(path), None, _) => path.clone(),
        (None, _, Some(commit)) => trf("Commit {id}", &[("id", &short(commit))]),
        _ => String::new(),
    };
    let what = finding.what;
    view! {
        li(class="py-1/3 text-xs") {
            span(class="font-medium text-record") { (kind) } " " span(class="font-mono") { (place) }
            span(class="block text-muted") { (what) }
        }
    }
}

/// A dry run's result: what would go out, the files at the tip, and the scan.
fn plan_view(plan: MirrorPlan) -> View {
    let summary = if plan.branches.is_empty() {
        tr("Nothing new would go out.").to_owned()
    } else {
        pluralf(
            plan.commits,
            "{n} commit would go out to {remote}.",
            "{n} commits would go out to {remote}.",
            &[("remote", &plan.remote)],
        )
    };
    let first = if plan.first && !plan.branches.is_empty() {
        view! { p(class="hint mt-0") { (tr("The first publication there: a head or an admin confirms it.")) } }
    } else {
        view! {}
    };
    let branches: Vec<View> = plan
        .branches
        .into_iter()
        .map(|branch| {
            let head = match &branch.from {
                None => pluralf(
                    branch.total,
                    "{branch}: {n} commit, new there.",
                    "{branch}: {n} commits, new there.",
                    &[("branch", &branch.name)],
                ),
                Some(_) => pluralf(
                    branch.total,
                    "{branch}: {n} commit since the last publication.",
                    "{branch}: {n} commits since the last publication.",
                    &[("branch", &branch.name)],
                ),
            };
            // What the scan found in it, which holds it back.
            let found = if branch.findings > 0 {
                view! { span(class="role-tag") { (plural(branch.findings, "{n} finding", "{n} findings")) } }
            } else {
                view! {}
            };
            let more = branch.total.saturating_sub(branch.commits.len() as u64);
            let rows: Vec<View> = branch
                .commits
                .into_iter()
                .map(|commit| {
                    let id = short(&commit.id).to_owned();
                    let signed = if commit.signed {
                        view! { span(class="text-faint") { " · " (tr("Signed")) } }
                    } else {
                        view! {}
                    };
                    view! {
                        li(class="truncate text-xs") {
                            span(class="font-mono text-faint") { (id) } " " (commit.summary) " "
                            span(class="text-faint") { "(" (commit.author) ")" } (signed)
                        }
                    }
                })
                .collect();
            let more = if more > 0 {
                view! { li(class="text-xs text-faint") { (plural(more, "… and {n} more.", "… and {n} more.")) } }
            } else {
                view! {}
            };
            view! {
                div {
                    p(class="flex items-center gap-1/2 text-sm") { (head) (found) }
                    ul(class="max-h-40 space-y-1/5 overflow-y-auto pl-1") { (rows) (more) }
                }
            }
        })
        .collect();
    let files = match plan.files_of {
        Some(branch) => {
            let title = trf("Files at the tip of {branch} · {count}", &[("branch", &branch), ("count", &plan.files_total)]);
            let rows: Vec<View> =
                plan.files.into_iter().map(|f| view! { li(class="truncate font-mono text-xs") { (f) } }).collect();
            view! {
                div {
                    span(class="label") { (title) }
                    ul(class="max-h-40 overflow-y-auto rounded bg-[var(--hover)] p-1/2") { (rows) }
                }
            }
        }
        None => view! {},
    };
    let exempt = if plan.exempt.is_empty() {
        view! {}
    } else {
        let title = trf("Let through the scan by the branches' {file}", &[("file", &EXEMPT_FILE)]);
        let rows: Vec<View> =
            plan.exempt.into_iter().map(|r| view! { li(class="truncate font-mono text-xs") { (r) } }).collect();
        let changed = if plan.exempt_new {
            view! { p(class="hint mt-0") { (tr("It changed since it was last published by hand: nothing goes out by itself until a head or an admin publishes by hand.")) } }
        } else {
            view! {}
        };
        view! {
            div {
                span(class="label") { (title) }
                ul(class="max-h-32 overflow-y-auto rounded bg-[var(--hover)] p-1/2") { (rows) }
                (changed)
            }
        }
    };
    let scan = if plan.findings_total == 0 {
        view! {
            p(class="flex items-center gap-1/2 text-sm") {
                (icon("shield-check", "h-4 w-4")) (tr("The scan found nothing that must not go out."))
            }
        }
    } else {
        // The first publication to a repository goes out whole or not at all; later, only the branches with findings
        // are held back.
        let said = if plan.first {
            plural(
                plan.findings_total,
                "The scan found {n} thing that must not go out: nothing is published until none is left.",
                "The scan found {n} things that must not go out: nothing is published until none is left.",
            )
        } else {
            plural(
                plan.findings_total,
                "The scan found {n} thing that must not go out: the branch it is in is held back until it is gone, and the others go out.",
                "The scan found {n} things that must not go out: the branches they are in are held back until none is left there, and the others go out.",
            )
        };
        let rows: Vec<View> = plan.findings.into_iter().map(finding_row).collect();
        view! {
            div {
                p(class="flex items-center gap-1/2 text-sm text-record") { (icon("shield-warning", "h-4 w-4")) (said) }
                ul(class="max-h-48 divide-y divide-border overflow-y-auto") { (rows) }
            }
        }
    };
    view! {
        div(class="space-y-1 rounded border border-border p-1") {
            p(class="text-sm font-medium") { (summary) }
            (first)
            (branches)
            (files)
            (exempt)
            (scan)
        }
    }
}

/// A key's public half, to copy, with what to do with it; `more` stands beside Copy.
fn key_shown(store: Store, key: String, label: &'static str, hint: &'static str, copied: &'static str, more: View) -> View {
    let copy = key.clone();
    view! {
        input(
            class="field font-mono text-xs",
            readonly=true,
            aria-label=label,
            value=key,
            on:focus=|e: web_sys::FocusEvent| {
                if let Some(input) = e.target().and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok()) {
                    input.select();
                }
            },
        )
        p(class="hint") { (hint) }
        div(class="flex flex-wrap gap-1") {
            button(r#type="button", class="btn btn-small btn-glass", on:click=move |_| crate::code::copy(store, copy.clone(), copied)) {
                (icon("copy", "h-4 w-4")) (tr("Copy"))
            }
            (more)
        }
    }
}

/// Whether the person agrees to `question` (asked only if `ask`).
fn agreed(ask: bool, question: &str) -> bool {
    !ask || crate::ui::confirm(question)
}

/// The deploy key's part (a head or an admin): its public half with Copy and the step on GitHub, or the button that
/// makes it. A channel that pushes with the workspace's key shows that one instead, made in the workspace's settings.
fn key_view(
    store: Store,
    channel: Id,
    key: Option<String>,
    workspace_key: Option<String>,
    info: Signal<Option<Mirror>>,
) -> View {
    if let Some(key) = workspace_key {
        let hint = tr(
            "This channel goes under the workspace's base, and is pushed with the workspace's key: its account on the host needs write access to the repository. The key is made in the workspace's settings.",
        );
        let shown = key_shown(store, key, tr("Workspace key"), hint, tr("The workspace's key is copied."), view! {});
        return view! {
            div(class="space-y-1/2") {
                span(class="label") { (tr("Workspace key")) }
                (shown)
            }
        };
    }
    let busy = create_signal(false);
    let make = move |_| {
        let replaces = info.with_untracked(|i| i.as_ref().is_some_and(|i| i.public_key.is_some()));
        if !agreed(replaces, tr("The repository needs the new key, and the old one stops working.")) {
            return;
        }
        busy.set(true);
        spawn_local(async move {
            let made = api::post::<Mirror>(&format!("/api/channels/{channel}/mirror/key"), &()).await;
            if !busy.is_alive() {
                return;
            }
            busy.set(false);
            match made {
                Ok(mirror) => info.set(Some(mirror)),
                Err(e) => store.fail(e),
            }
        });
    };
    let shown = match key {
        Some(key) => {
            let again = view! {
                button(r#type="button", class="btn btn-small btn-glass", disabled=move || busy.get(), on:click=make) {
                    (icon("refresh", "h-4 w-4")) (if busy.get() { tr("Making it…") } else { tr("Make a new key") })
                }
            };
            let hint = tr(
                "Add it to the repository with write access: on GitHub, Settings, Deploy keys, Add deploy key, Allow write access.",
            );
            key_shown(store, key, tr("Deploy key"), hint, tr("The deploy key is copied."), again)
        }
        None => view! {
            button(r#type="button", class="btn btn-small btn-glass w-fit", disabled=move || busy.get(), on:click=make) {
                (icon("key", "h-4 w-4")) (if busy.get() { tr("Making it…") } else { tr("Make the deploy key") })
            }
        },
    };
    view! {
        div(class="space-y-1/2") {
            span(class="label") { (tr("Deploy key")) }
            (shown)
        }
    }
}

/// The publication's panel, once its settings came.
fn panel(store: Store, channel: Id, info: Signal<Option<Mirror>>) -> View {
    let form = Form::new();
    let saved = create_selector(move || info.with(|i| i.as_ref().map(|i| i.settings.clone())));
    // The form follows what the server keeps, each time it changes.
    create_effect(move || {
        if let Some(settings) = saved.get_clone() {
            untrack(|| form.fill(&settings));
        }
    });
    let (may_set, may_allow) = info.with_untracked(|i| i.as_ref().map_or((false, false), |i| (i.may_set, i.may_allow)));
    let plan = create_signal(None::<MirrorPlan>);
    let running = create_signal(false);
    let under_base = info.with_untracked(|i| i.as_ref().is_some_and(|i| i.base.is_some()));
    let changed = create_memo(move || {
        let Some(saved) = saved.get_clone() else { return false };
        changes_anything(&form.changes(&saved, may_allow, under_base))
    });
    let send = move |edit: EditMirror| {
        spawn_local(async move {
            match api::patch::<Mirror>(&format!("/api/channels/{channel}/mirror"), &edit).await {
                Ok(mirror) if info.is_alive() => {
                    info.set(Some(mirror));
                    plan.set(None);
                }
                Ok(_) => {}
                Err(e) => store.fail(e),
            }
        });
    };
    let save = move |_| {
        if let Some(saved) = saved.get_clone_untracked() {
            send(form.changes(&saved, may_allow, under_base));
        }
    };
    let undo = move |_| {
        if let Some(saved) = saved.get_clone_untracked() {
            form.fill(&saved);
        }
    };
    let on = create_selector(move || saved.with(|s| s.as_ref().is_some_and(|s| s.on)));
    let set_on = move |value: bool| {
        if on.get_untracked() != value {
            send(EditMirror { on: Some(value), ..EditMirror::default() });
        }
    };
    let dry_run = move |_| {
        running.set(true);
        spawn_local(async move {
            let found = api::post::<MirrorPlan>(&format!("/api/channels/{channel}/mirror/dry-run"), &()).await;
            if !running.is_alive() {
                return;
            }
            running.set(false);
            match found {
                Ok(found) => plan.set(Some(found)),
                Err(e) => store.fail(e),
            }
        });
    };
    let publish = move |commits: Option<u64>| {
        if let Some(n) = commits {
            let remote = info.with_untracked(|i| i.as_ref().map(Mirror::destination).unwrap_or_default());
            let question = pluralf(
                n,
                "This pushes {n} commit to {remote}, for everyone to see. Publish it?",
                "This pushes {n} commits to {remote}, for everyone to see. Publish them?",
                &[("remote", &remote)],
            );
            if !crate::ui::confirm(&question) {
                return;
            }
        }
        running.set(true);
        spawn_local(async move {
            let done =
                api::post::<Mirror>(&format!("/api/channels/{channel}/mirror/publish"), &PublishMirror { commits }).await;
            if !running.is_alive() {
                return;
            }
            running.set(false);
            plan.set(None);
            match done {
                Ok(mirror) => info.set(Some(mirror)),
                Err(e) => {
                    store.fail(e);
                    // (What it said is kept as the last try.)
                    if let Ok(mirror) = api::get::<Mirror>(&format!("/api/channels/{channel}/mirror")).await
                        && info.is_alive()
                    {
                        info.set(Some(mirror));
                    }
                }
            }
        });
    };

    let status = move || {
        let Some(mirror) = info.get_clone() else { return view! {} };
        let state = if mirror.settings.on {
            tr("On: each change to a branch it publishes goes out by itself, once a scan finds nothing that must not go out.")
        } else {
            tr("Off: nothing leaves the server until a head or an admin turns it on.")
        };
        let destination = mirror.destination();
        let published = match mirror.published.filter(|p| p.remote == destination && !p.remote.is_empty()) {
            Some(p) => trf("Published {when} to {remote}.", &[("when", &crate::updates::moment(p.at)), ("remote", &p.remote)]),
            None => tr("Never published to this repository.").to_owned(),
        };
        let last = match mirror.last.filter(|l| !l.ok) {
            Some(last) => view! { p(class="text-xs text-record") { (trf("Last try: {said}", &[("said", &last.said)])) } },
            None => view! {},
        };
        let watched = match mirror.watched.filter(|w| w.remote == destination) {
            Some(w) => {
                let found = (!w.foreign.is_empty()).then(|| {
                    let refs: Vec<String> = w.foreign.iter().map(foreign_ref_words).collect();
                    trf(
                        "The repository holds what Polybius did not push there, found {when}: {refs}. Someone pushed to it outside Polybius, or deleted what it pushed.",
                        &[("refs", &refs.join("; ")), ("when", &crate::updates::moment(w.at))],
                    )
                });
                let found = match found {
                    Some(found) => view! { p(class="text-xs text-record") { (found) } },
                    None if w.unseen && w.problem.is_none() => view! {
                        p(class="text-xs text-muted") { (tr("Nothing there can be seen: no repository, or a private one its key may not read.")) }
                    },
                    None => view! {},
                };
                let problem = match w.problem {
                    Some(problem) => view! { p(class="text-xs text-muted") { (trf("Polybius could not look at the repository: {problem}", &[("problem", &problem)])) } },
                    None => view! {},
                };
                view! { (found) (problem) }
            }
            None => view! {},
        };
        view! {
            p(class="text-sm text-muted") { (state) " " (published) }
            (last)
            (watched)
        }
    };
    let locked = !may_set;
    let (base, suggested) =
        info.with_untracked(|i| i.as_ref().map(|i| (i.base.clone(), i.suggested.clone())).unwrap_or_default());
    let repository = repository_field(form.remote, form.repository, base, suggested, locked);
    let fields = view! {
        (repository)
        (field(
            tr("Branches"),
            tr("One a line, by name or pattern: dev and the version branches by default. No other branch goes out, and no tag."),
            form.branches,
            Some("2"),
            locked,
        ))
        (field(
            tr("Left out"),
            tr("One pattern a line, as in a .gitignore: the team's notes by default. A branch's .internal file names more."),
            form.exclude,
            Some("5"),
            locked,
        ))
        (field(
            tr("Addresses"),
            tr("One a line: a pattern, then github (GitHub's address for the person, if they linked their account), github:username (that person's) or an address."),
            form.rewrites,
            Some("2"),
            locked,
        ))
        (field(tr("Otherwise"), tr("For someone with no GitHub account linked: {user} is their username."), form.fallback, None, locked))
        (field(
            tr("Replaced"),
            tr("One a line: a text, then => and what it becomes (nothing: it goes), in every file and message published. re: before it makes it a regular expression."),
            form.replacements,
            Some("3"),
            locked,
        ))
        (field(
            tr("Words that must not go out"),
            tr("One a line: the scan refuses any file, path or message that holds one."),
            form.words,
            Some("2"),
            locked,
        ))
    };
    let admin_fields = if may_allow {
        view! {
            (field(
                tr("Not searched for secrets"),
                tr("Files made to look like keys or tokens (test data), one pattern a line. A head or an admin sets them."),
                form.allow,
                Some("2"),
                false,
            ))
            (field(tr("Host key"), tr("For a server other than GitHub: its line of known_hosts."), form.host_key, Some("1"), false))
        }
    } else {
        view! {}
    };
    let switch = if may_allow {
        view! {
            div(class="setting-row") {
                span {
                    span(class="block") { (tr("Publishing")) }
                    span(class="block text-xs text-faint") { (tr("Off until a head or an admin turns it on.")) }
                }
                (crate::ui::switch(move || on.get(), set_on, tr("Publishing")))
            }
        }
    } else {
        view! {}
    };
    let key = move || {
        if !may_allow {
            return view! {};
        }
        let (key, workspace_key) =
            info.with(|i| i.as_ref().map_or((None, None), |i| (i.public_key.clone(), i.workspace_key.clone())));
        untrack(|| key_view(store, channel, key, workspace_key, info))
    };
    let actions = move || {
        let first = info.with(|i| i.as_ref().is_none_or(|i| i.published.as_ref().is_none_or(|p| p.remote != i.destination())));
        let ready = plan.with(|p| p.as_ref().map(|p| (p.commits, p.findings_total == 0 && !p.branches.is_empty())));
        let publish_button = match (on.get(), first, ready) {
            // The first: a head or an admin, after a dry run that found nothing.
            (true, true, Some((n, true))) if may_allow => view! {
                button(r#type="button", class="btn btn-small btn-primary", disabled=move || running.get(), on:click=move |_| publish(Some(n))) {
                    (icon("cloud-upload", "h-4 w-4")) (plural(n, "Publish {n} commit", "Publish {n} commits"))
                }
            },
            (true, false, _) => view! {
                button(r#type="button", class="btn btn-small btn-glass", disabled=move || running.get(), on:click=move |_| publish(None)) {
                    (icon("cloud-upload", "h-4 w-4")) (tr("Publish now"))
                }
            },
            _ => view! {},
        };
        view! {
            div(class="flex flex-wrap gap-1") {
                button(r#type="button", class="btn btn-small btn-glass", disabled=move || running.get() || changed.get(), on:click=dry_run) {
                    (icon("eye", "h-4 w-4")) (if running.get() { tr("Checking…") } else { tr("Dry run") })
                }
                (publish_button)
            }
        }
    };
    view! {
        div(class="space-y-2 rounded bg-[var(--hover)] p-1") {
            (status)
            (if locked { view! { p(class="hint mt-0") { (tr("Only the workspace's heads change these.")) } } } else { view! {} })
            (switch)
            (key)
            (fields)
            (admin_fields)
            (if locked {
                view! {}
            } else {
                view! {
                    div(class="form-foot") {
                        button(r#type="button", class="btn", disabled=move || !changed.get(), on:click=undo) { (tr("Undo")) }
                        button(r#type="button", class="btn btn-primary", disabled=move || !changed.get(), on:click=save) { (tr("Save")) }
                    }
                }
            })
            (actions)
            (move || match plan.get_clone() {
                Some(found) => plan_view(found),
                None => view! {},
            })
        }
    }
}

/// The row in a channel's settings (the heads and the admins, for a channel whose repository is hosted here), opening
/// its publication.
pub fn settings_row(store: Store, channel: Id) -> View {
    let hosted = untrack(|| store.channel(channel).is_some_and(|c| c.kind == ChannelKind::Channel && c.repository.is_some()));
    let may = untrack(|| store.may(Act::SetMirror) || store.may(Act::AllowMirror));
    if !hosted || !may {
        return view! {};
    }
    let open = create_signal(false);
    let info = create_signal(None::<Mirror>);
    create_effect(move || {
        if !open.get() {
            return;
        }
        spawn_local(async move {
            match api::get::<Mirror>(&format!("/api/channels/{channel}/mirror")).await {
                Ok(got) if info.is_alive() => info.set(Some(got)),
                Ok(_) => {}
                Err(e) => store.fail(e),
            }
        });
    });
    let loaded = create_selector(move || info.with(Option::is_some));
    view! {
        div(class="space-y-1") {
            div(class="flex items-center gap-1 rounded bg-[var(--hover)] p-1 pl-2") {
                span(class="channel-badge h-9 w-9") { (icon("cloud-upload", "h-[18px] w-[18px]")) }
                div(class="min-w-0 flex-1") {
                    p(class="text-sm font-medium") { (tr("Publish to GitHub")) }
                    p(class="text-xs text-muted") { (tr("Its code, without the team's notes, in a public repository.")) }
                }
                button(r#type="button", class="btn btn-small btn-glass", aria-expanded=move || open.get().to_string(), on:click=move |_| open.set(!open.get())) {
                    (if open.get() { tr("Hide") } else { tr("Show") })
                }
            }
            (move || match (open.get(), loaded.get()) {
                (false, _) => view! {},
                (true, false) => view! { p(class="hint mt-0") { (tr("Loading…")) } },
                (true, true) => untrack(|| panel(store, channel, info)),
            })
        }
    }
}

/// Where the check of a base being written stands.
#[derive(Clone)]
enum BaseChecked {
    Checking,
    Answer(MirrorBaseCheck),
    /// Not an address a base can be: why.
    Wrong(String),
}

/// The workspace's publishing, in its settings (its heads): the base its channels' repositories are under on a git host,
/// the host key trusted there, and the workspace's key (its public half with Copy, or the button that makes it).
pub fn workspace_card(store: Store) -> View {
    let info = create_signal(None::<MirrorBase>);
    let base = create_signal(String::new());
    let host_key = create_signal(String::new());
    let busy = create_signal(false);
    // (What the server keeps goes into the fields when it is read, and when it is saved.)
    let show = move |got: MirrorBase| {
        base.set(got.base.clone());
        host_key.set(got.host_key.clone());
        info.set(Some(got));
    };
    spawn_local(async move {
        match api::get::<MirrorBase>("/api/mirror").await {
            Ok(got) if info.is_alive() => show(got),
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
    let changed = create_memo(move || {
        let Some(saved) = info.get_clone() else { return false };
        base.with(|b| b.trim() != saved.base) || host_key.with(|k| k.trim() != saved.host_key.trim())
    });
    // The base being written, checked as it is written (half a second after the last key): whether it can be a base
    // and, on GitHub, whether its account is there. Each check carries its number, so only the latest one shows.
    let checked = create_signal(None::<BaseChecked>);
    let asked = create_signal(0u32);
    create_effect(move || {
        let written = base.with(|b| b.trim().to_owned());
        let saved = info.with(|i| i.as_ref().map(|i| i.base.clone()));
        let number = asked.get_untracked().wrapping_add(1);
        asked.set_silent(number);
        if saved.is_none() || written.is_empty() || saved.as_deref() == Some(written.as_str()) {
            checked.set(None);
            return;
        }
        checked.set(Some(BaseChecked::Checking));
        spawn_local(async move {
            gloo_timers::future::TimeoutFuture::new(500).await;
            if !asked.is_alive() || asked.get_untracked() != number {
                return;
            }
            let answer = api::post::<MirrorBaseCheck>("/api/mirror/check", &CheckMirrorBase { base: written }).await;
            if asked.is_alive() && asked.get_untracked() == number {
                checked.set(Some(match answer {
                    Ok(answer) => BaseChecked::Answer(answer),
                    Err(e) => BaseChecked::Wrong(e.message),
                }));
            }
        });
    });
    // (A base known to be wrong is not saved.)
    let wrong = create_memo(move || {
        checked.with(|c| matches!(c, Some(BaseChecked::Wrong(_) | BaseChecked::Answer(MirrorBaseCheck::Missing { .. }))))
    });
    let check_line = move || match checked.get_clone() {
        None => view! {},
        Some(BaseChecked::Checking) => view! { p(class="hint") { (tr("Checking…")) } },
        Some(BaseChecked::Wrong(problem)) => view! { p(class="hint text-record") { (problem) } },
        Some(BaseChecked::Answer(MirrorBaseCheck::Found { login, organization, name })) => {
            let said = match (organization, name) {
                (true, Some(name)) => trf("Found on GitHub: the organisation {login} ({name}).", &[("login", &login), ("name", &name)]),
                (true, None) => trf("Found on GitHub: the organisation {login}.", &[("login", &login)]),
                (false, Some(name)) => trf("Found on GitHub: the account {login} ({name}).", &[("login", &login), ("name", &name)]),
                (false, None) => trf("Found on GitHub: the account {login}.", &[("login", &login)]),
            };
            view! { p(class="hint hint-ok") { (said) } }
        }
        Some(BaseChecked::Answer(MirrorBaseCheck::Missing { login })) => {
            let said = trf("GitHub has no account or organisation named {login}.", &[("login", &login)]);
            view! { p(class="hint text-record") { (said) } }
        }
        Some(BaseChecked::Answer(MirrorBaseCheck::Unknown { host })) => {
            let said = trf("{host} could not be asked whether this account is there: only GitHub can be, when it answers.", &[("host", &host)]);
            view! { p(class="hint") { (said) } }
        }
    };
    let save = move |_| {
        if wrong.get_untracked() {
            return;
        }
        let Some(saved) = info.get_clone_untracked() else { return };
        let (new_base, new_host_key) = (base.get_clone_untracked(), host_key.get_clone_untracked());
        let moves = new_base.trim() != saved.base;
        let question = plural(
            saved.channels.len(),
            "Changing the base turns publishing off for the {n} channel published under it, until it is turned on again and its first publication to the new repository confirmed. Change it?",
            "Changing the base turns publishing off for the {n} channels published under it, until each is turned on again and its first publication to the new repository confirmed. Change it?",
        );
        if !agreed(moves && !saved.channels.is_empty(), &question) {
            return;
        }
        let form = EditMirrorBase {
            base: moves.then_some(new_base),
            host_key: Some(new_host_key).filter(|k| k.trim() != saved.host_key.trim()),
        };
        spawn_local(async move {
            match api::patch::<MirrorBase>("/api/mirror", &form).await {
                Ok(got) if info.is_alive() => show(got),
                Ok(_) => {}
                Err(e) => store.fail(e),
            }
        });
    };
    let undo = move |_| {
        if let Some(saved) = info.get_clone_untracked() {
            show(saved);
        }
    };
    let make = move |_| {
        let replaces = info.with_untracked(|i| i.as_ref().is_some_and(|i| i.public_key.is_some()));
        if !agreed(replaces, tr("The account on the host needs the new key, and the old one stops working.")) {
            return;
        }
        busy.set(true);
        spawn_local(async move {
            let made = api::post::<MirrorBase>("/api/mirror/key", &()).await;
            if !busy.is_alive() {
                return;
            }
            busy.set(false);
            match made {
                // (Only the key changed: what is being written in the fields stays.)
                Ok(got) => info.set(Some(got)),
                Err(e) => store.fail(e),
            }
        });
    };
    let under = move || match info.with(|i| i.as_ref().map_or(0, |i| i.channels.len())) {
        0 => view! {},
        n => {
            let said = plural(n, "{n} channel is published under it now.", "{n} channels are published under it now.");
            view! { p(class="hint") { (said) } }
        }
    };
    let key = move || {
        let key = info.with(|i| i.as_ref().and_then(|i| i.public_key.clone()));
        untrack(|| match key {
            Some(key) => {
                let again = view! {
                    button(r#type="button", class="btn btn-small btn-glass", disabled=move || busy.get(), on:click=make) {
                        (icon("refresh", "h-4 w-4")) (if busy.get() { tr("Making it…") } else { tr("Make a new key") })
                    }
                };
                let hint = tr(
                    "Give it to an account on the git host that may write to the workspace's repositories (a machine account, say). The channels under the base are pushed with it; without it, each with its own deploy key.",
                );
                key_shown(store, key, tr("Workspace key"), hint, tr("The workspace's key is copied."), again)
            }
            None => view! {
                button(r#type="button", class="btn btn-small btn-glass w-fit", disabled=move || busy.get(), on:click=make) {
                    (icon("key", "h-4 w-4")) (if busy.get() { tr("Making it…") } else { tr("Make the workspace's key") })
                }
                p(class="hint") {
                    (tr("One key for an account on the git host that may write to the workspace's repositories. Without it, each channel under the base is pushed with its own deploy key."))
                }
            },
        })
    };
    let content = view! {
        div {
            label(class="block") {
                span(class="label") { (tr("Base")) }
                input(class="field font-mono text-xs", "spellcheck"="false", autocapitalize="off", autocomplete="off", placeholder="git@example.com:acme/", bind:value=base)
            }
            (check_line)
            p(class="hint") {
                (tr("Where the workspace's repositories are on its git host, up to a repository's name. Every channel is then published under it: the base, the repository's name set in the channel's settings (its own name offered), then .git. Each channel is still turned on, and its first publication confirmed, in its own settings."))
            }
            (under)
        }
        (field(
            tr("Host key"),
            tr("For a host other than GitHub: its line of known_hosts. The channels published under the base trust it."),
            host_key,
            Some("1"),
            false,
        ))
        div(class="form-foot") {
            button(r#type="button", class="btn", disabled=move || !changed.get(), on:click=undo) { (tr("Undo")) }
            button(r#type="button", class="btn btn-primary", disabled=move || !changed.get() || wrong.get(), on:click=save) { (tr("Save")) }
        }
        div(class="space-y-1/2") {
            span(class="label") { (tr("Workspace key")) }
            (key)
        }
    };
    crate::settings::card(tr("Publishing"), tr("Where the channels' code is published. Only the heads see this."), content)
}

/// A ref of the repository published to that Polybius did not leave as it is, in words.
fn foreign_ref_words(found: &polybius_protocol::mirror::ForeignRef) -> String {
    let name = match (found.name.strip_prefix("refs/heads/"), found.name.strip_prefix("refs/tags/")) {
        (Some(branch), _) => trf("branch {name}", &[("name", &branch)]),
        (None, Some(tag)) => trf("tag {name}", &[("name", &tag)]),
        (None, None) => found.name.clone(),
    };
    let short = |commit: &str| commit.chars().take(12).collect::<String>();
    match (&found.published, found.commit.is_empty()) {
        (Some(ours), true) => trf("{name} is gone (Polybius published {ours})", &[("name", &name), ("ours", &short(ours))]),
        (Some(ours), false) => trf(
            "{name} is at {commit} (Polybius published {ours})",
            &[("name", &name), ("commit", &short(&found.commit)), ("ours", &short(ours))],
        ),
        (None, _) => trf("{name} at {commit} (Polybius never published it)", &[("name", &name), ("commit", &short(&found.commit))]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_and_rewrites_read_one_a_line() {
        assert_eq!(list_of(" dev \n\nv[0-9]*\n"), ["dev", "v[0-9]*"]);
        let rewrites = rewrites_of("*@host.example github\nteam@* noreply@example.org\n*@other.example\n", &[]);
        assert_eq!(
            rewrites,
            [
                AddressRewrite { from: "*@host.example".into(), to: "github".into(), party: None },
                AddressRewrite { from: "team@*".into(), to: "noreply@example.org".into(), party: None },
                AddressRewrite { from: "*@other.example".into(), to: "github".into(), party: None },
            ]
        );
        assert_eq!(rewrites_text(&rewrites[..2]), "*@host.example github\nteam@* noreply@example.org");
        // A line left as it was shown names whom it did; one changed, whoever has the username now (found by the server).
        let shown =
            |to: &str| AddressRewrite { from: "ada@old.example".into(), to: to.into(), party: Some(polybius_protocol::testing::u(1)) };
        let given = rewrites_of("ada@old.example github:adele\nbo@old.example github:bo", &[shown("github:adele")]);
        assert_eq!(given[0], shown("github:adele"));
        assert_eq!(given[1].party, None);
        assert_eq!(rewrites_of("ada@old.example github:ada", &[shown("github:adele")])[0].party, None);
        assert_eq!(short("0123456789abcdef"), "0123456");
    }

    #[test]
    fn replacements_read_one_a_line() {
        let replacement = |from: &str, to: &str, regex| Replacement { from: from.into(), to: to.into(), regex };
        let read = replacements_of(" Garden => Orchard \n\nre:(?i)\\bgarden\\b => orchard\nsecret =>\nplan\na => b => c\n");
        assert_eq!(
            read,
            [
                replacement("Garden", "Orchard", false),
                replacement(r"(?i)\bgarden\b", "orchard", true),
                replacement("secret", "", false),
                replacement("plan", "", false),
                replacement("a", "b => c", false),
            ]
        );
        assert_eq!(replacements_text(&read[..3]), "Garden => Orchard\nre:(?i)\\bgarden\\b => orchard\nsecret =>");
        assert_eq!(replacements_of(&replacements_text(&read)), read, "written and read back, the same");
    }
}
