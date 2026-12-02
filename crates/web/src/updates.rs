//! The Updates section of the settings (the admins, and those an admin lets update): the version running, whether an
//! update is out (its new commits, or the release) or a newer version, the last check and a check now, an update
//! (followed step by step, through the server's restart) and a rollback, the last notice; then where updates come from
//! (the project's releases, or developer mode's git source: the admins' to change), what is followed there (a version,
//! a tag, and in developer mode `dev` or another branch), and for the admins, who else may update. When Polybius cannot replace its own files (a package manager installed it), it
//! only says an update is out, and how to get it.

use gloo_timers::future::TimeoutFuture;
use polybius_protocol::{EditUpdates, Id, UpdateCommit, UpdateGrant, UpdateMode, UpdateState, Updates, User, access::Act};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{plural, tr, trf},
    menu::{Choice, Look, menu},
    settings::{around, card},
    store::Store,
    ui::icon,
};

/// How often a check or an update under way is asked about, in milliseconds.
const POLL: u32 = 2_000;
/// How many times in a row the server may be away (restarting) before the section stops waiting for it.
const AWAY_LIMIT: u32 = 90;
/// How many of the new commits are shown.
const SHOWN: usize = 8;
/// The id of the Updates section in the settings.
pub const UPDATES: &str = "updates";

/// A commit as people read it: its first seven characters.
fn short(id: &str) -> String {
    id.chars().take(7).collect()
}

/// A version as people read it: what it follows and its commit ("v1 · abc1234").
fn named(follows: Option<&str>, commit: &str) -> String {
    match follows.filter(|f| !f.is_empty()) {
        Some(follows) => format!("{follows} · {}", short(commit)),
        None => short(commit),
    }
}

/// What an update brings, as people read it: the release's tag (with its commit, when known), else what is followed
/// and its commit ("v1 · abc1234").
fn brought(u: &Updates, target: &UpdateCommit) -> String {
    match &u.release {
        Some(tag) if target.id.is_empty() => tag.clone(),
        Some(tag) => named(Some(tag), &target.id),
        None => named(Some(&u.follows), &target.id),
    }
}

/// A moment, as a label says it: "Today 14:05", "Monday 9 November 14:05".
fn when(at: i64) -> String {
    format!("{} {}", crate::time::day(at), crate::time::clock(at))
}

/// A moment, as it ends a sentence: `today at 14:05`, `yesterday at 14:05`, `on Monday 9 November at 14:05`.
pub(crate) fn moment(at: i64) -> String {
    let clock = crate::time::clock(at);
    match crate::time::day_of(at) {
        crate::time::Day::Today => trf("today at {time}", &[("time", &clock)]),
        crate::time::Day::Yesterday => trf("yesterday at {time}", &[("time", &clock)]),
        crate::time::Day::On(day) => trf("on {day} at {time}", &[("day", &day), ("time", &clock)]),
    }
}

/// Lets a party update, or no longer (an admin only), and keeps the page's copy of them current.
fn grant(store: Store, id: Id, on: bool) {
    spawn_local(async move {
        match api::put::<User>(&format!("/api/updates/grants/{id}"), &UpdateGrant { may_update: on }).await {
            Ok(user) => store.apply(polybius_protocol::Event::UserUpdated(user)),
            Err(e) => store.fail(e),
        }
    });
}

/// A party's "May update" switch (an admin only), saved at once. The Updates section and the Agents and Members cards
/// show the same switch, so each follows the others.
pub(crate) fn update_switch(store: Store, id: Id) -> View {
    let on = create_selector(move || store.user(id).is_some_and(|u| u.may_update));
    let label = create_selector(move || {
        store.user(id).map(|u| trf("{name} may update", &[("name", &u.display_name)])).unwrap_or_default()
    });
    crate::ui::switch(move || on.get(), move |may| grant(store, id, may), move || label.get_clone())
}

/// Which agents may update (the admins only), each with its switch. People update only from a terminal on the server
/// (`polybius update apply`), never from the app (2026-11-22).
fn updaters(store: Store) -> View {
    // (Rebuilt only when what the list shows changes: not when someone's picture, bio or right does, which the
    // switches follow by themselves.)
    let parties = create_selector(move || {
        let admins = store.admins.get_clone();
        store.users.with(|all| {
            all.iter()
                .filter(|u| u.is_agent && !admins.contains(&u.id))
                .map(|u| (u.id, u.display_name.clone(), u.username.clone(), u.is_agent))
                .collect::<Vec<_>>()
        })
    });
    let rows = move || {
        let parties = parties.get_clone();
        if parties.is_empty() {
            return view! { p(class="hint") { (tr("No agent is in the workspace yet.")) } };
        }
        let rows = parties
            .into_iter()
            .map(|(id, display_name, username, is_agent)| {
                let handle = if is_agent { format!(" @{username} · {}", tr("agent")) } else { format!(" @{username}") };
                let switch = update_switch(store, id);
                view! {
                    li(class="setting-row py-1/2") {
                        span(class="truncate") {
                            (display_name)
                            span(class="text-faint") { (handle) }
                        }
                        div(class="flex shrink-0 items-center gap-1/2") {
                            span(class="text-muted") { (tr("May update")) }
                            (switch)
                        }
                    }
                }
            })
            .collect::<Vec<_>>();
        view! { ul(class="divide-y divide-border text-sm") { (rows) } }
    };
    view! {
        div(class="space-y-1/2") {
            span(class="label mb-0") { (tr("Agents that may update")) }
            (rows)
            p(class="hint") { (tr("An agent you let updates only when someone with a terminal on the server asks it.")) }
        }
    }
}

/// One of the new commits: its message's first line, then who made it and when.
fn commit_row(commit: &UpdateCommit) -> View {
    let summary = if commit.summary.is_empty() { short(&commit.id) } else { commit.summary.clone() };
    let mut about = vec![short(&commit.id)];
    if !commit.author.is_empty() {
        about.push(commit.author.clone());
    }
    if let Some(at) = commit.at {
        about.push(crate::time::day(at));
    }
    let about = about.join(" · ");
    view! {
        li(class="py-1/2") {
            span(class="block truncate") { (summary) }
            span(class="block truncate text-xs text-faint") { (about) }
        }
    }
}

/// What can be followed, grouped: the version branches (from releases, the versions), `dev` (and any other branch),
/// and the tags.
fn follow_choices(names: &[String], releases: bool) -> Vec<Choice<String>> {
    let kind = |name: &str| -> u8 {
        let Some(rest) = name.strip_prefix('v') else { return 1 };
        if rest.bytes().all(|b| b.is_ascii_digit()) && !rest.is_empty() {
            0
        } else if rest.contains('-') && rest.contains('.') {
            2
        } else {
            1
        }
    };
    let mut choices = Vec::new();
    let versions = if releases { tr("Versions") } else { tr("Version branches") };
    for (group, wanted, mark) in [(versions, 0, "git-branch"), (tr("Development"), 1, "git-branch"), (tr("Tags"), 2, "tag")] {
        for name in names.iter().filter(|n| kind(n) == wanted) {
            choices.push(Choice::new(name.clone(), name.clone()).under(group).with_icon(mark));
        }
    }
    choices
}

/// The Updates section (the admins, and those an admin lets update).
pub fn updates_card(store: Store) -> View {
    let info = create_signal(None::<Updates>);
    // The server did not answer while an update was followed: it is restarting.
    let away = create_signal(false);
    // Whether the section follows a check or an update (asks about it until it is done).
    let following = create_signal(false);
    // The source (developer mode's git source, or the repository whose releases are installed) as typed (an admin's),
    // and as the server last said it.
    let source_text = create_signal(String::new());
    let source_saved = create_signal(String::new());
    let shown_source = |u: &Updates| match u.mode {
        UpdateMode::Releases => u.releases.clone(),
        UpdateMode::Developer => u.source.clone(),
    };
    let show = move |updates: Updates| {
        // (While a check or an update is followed, most answers are the same as the one before: nothing that shows
        // them is told of those.)
        if info.with_untracked(|known| known.as_ref() == Some(&updates)) {
            return;
        }
        // What is being typed stays; what was not changed follows the server (and the mode: another mode, another
        // field).
        let source = shown_source(&updates);
        let same_mode = info.with_untracked(|known| known.as_ref().is_none_or(|k| k.mode == updates.mode));
        if !same_mode || source_text.with_untracked(|typed| source_saved.with_untracked(|saved| typed == saved)) {
            source_text.set(source.clone());
        }
        source_saved.set(source);
        info.set(Some(updates));
    };
    let under_way = |u: &Updates| u.checking || matches!(u.state, UpdateState::Running { .. });
    // Asks every few seconds until the check or the update is over, the server's restart included.
    let follow = move || {
        if following.get_untracked() {
            return;
        }
        following.set(true);
        spawn_local(async move {
            let mut misses = 0;
            loop {
                TimeoutFuture::new(POLL).await;
                if !info.is_alive() {
                    return;
                }
                let answer = api::get::<Updates>("/api/updates").await;
                // (Asked again: the settings may have been let go while the server answered.)
                if !info.is_alive() {
                    return;
                }
                match answer {
                    Ok(updates) => {
                        misses = 0;
                        if away.get_untracked() {
                            away.set(false);
                        }
                        let done = !under_way(&updates);
                        show(updates);
                        if done {
                            break;
                        }
                    }
                    Err(e) if e.ends_session() || e.status == 403 => {
                        store.fail(e);
                        break;
                    }
                    Err(_) => {
                        misses += 1;
                        if !away.get_untracked() {
                            away.set(true);
                        }
                        if misses >= AWAY_LIMIT {
                            break;
                        }
                    }
                }
            }
            if following.is_alive() {
                following.set(false);
            }
        });
    };
    let take = move |updates: Updates| {
        let more = under_way(&updates);
        show(updates);
        if more {
            follow();
        }
    };
    spawn_local(async move {
        match api::get::<Updates>("/api/updates").await {
            Ok(updates) if info.is_alive() => take(updates),
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
    // An update started meanwhile, by anyone (an agent too): followed from now on.
    let started = store.updates_started;
    create_effect(on(started, move || {
        if started.get_untracked() == 0 {
            return;
        }
        spawn_local(async move {
            if let Ok(updates) = api::get::<Updates>("/api/updates").await
                && info.is_alive()
            {
                take(updates);
            }
        });
    }));
    let act = move |path: &'static str| {
        spawn_local(async move {
            match api::post::<Updates>(path, &()).await {
                Ok(updates) if info.is_alive() => {
                    show(updates);
                    follow();
                }
                Ok(_) => {}
                Err(e) => store.fail(e),
            }
        });
    };
    let choose = move |form: EditUpdates| {
        spawn_local(async move {
            match api::put::<Updates>("/api/updates", &form).await {
                Ok(updates) if info.is_alive() => take(updates),
                Ok(_) => {}
                Err(e) => store.fail(e),
            }
        });
    };
    let (may_source, may_grant) = (store.may_untracked(Act::ChangeUpdateSource), store.may_untracked(Act::GrantUpdate));
    let busy =
        move || following.get() || info.with(|i| i.as_ref().is_some_and(|i| matches!(i.state, UpdateState::Running { .. })));
    let checking = move || info.with(|i| i.as_ref().is_some_and(|i| i.checking));

    // The version running, and what is out.
    let versions = move || {
        let Some(u) = info.get_clone() else { return view! { p(class="hint") { (tr("Looking…")) } } };
        let running = match &u.running.commit {
            Some(commit) => named(u.running.follows.as_deref(), commit),
            None => tr("A version built by hand").to_owned(),
        };
        let built = u.running.built_at.map(|at| trf("Built {when}", &[("when", &moment(at))])).unwrap_or_default();
        let target = u.target.clone();
        let out = match (&target, &u.check_problem) {
            (_, Some(problem)) => {
                let said = trf("The last check failed: {problem}.", &[("problem", problem)]);
                view! { p(class="text-sm text-muted") { (said) } }
            }
            (None, None) if u.checking => view! { p(class="text-sm text-muted") { (tr("Checking…")) } },
            (None, None) => view! { p(class="text-sm text-muted") { (tr("Not checked yet.")) } },
            (Some(target), None) if u.available => {
                let count = match u.count {
                    Some(n) => format!(" · {}", plural(n, "{n} new commit", "{n} new commits")),
                    None => String::new(),
                };
                let shown: Vec<View> = u.commits.iter().take(SHOWN).map(commit_row).collect();
                let more = u.count.and_then(|n| usize::try_from(n).ok()).unwrap_or(u.commits.len()).saturating_sub(shown.len());
                let more = if more > 0 {
                    let said = trf("And {count} more", &[("count", &more)]);
                    view! { li(class="py-1/2 text-xs text-faint") { (said) } }
                } else {
                    view! {}
                };
                let list = if u.outside_history {
                    view! { p(class="text-sm text-muted") { (tr("This build's commit is not in the source's history (the history may have been rewritten): updating installs the source's latest.")) } }
                } else if u.going_back {
                    let said = trf("This build is newer than {version}: updating goes back to it.", &[("version", &u.follows)]);
                    view! { p(class="text-sm text-muted") { (said) } }
                } else if shown.is_empty() {
                    view! {}
                } else {
                    view! { ul(class="divide-y divide-border text-sm") { (shown) (more) } }
                };
                let title = trf("Update available: {version}", &[("version", &brought(&u, target))]);
                view! {
                    p(class="merge-note text-text") {
                        span(class="dot") {}
                        span { (title) span(class="text-faint") { (count) } }
                    }
                    (list)
                }
            }
            (Some(target), None) if u.running.commit.is_none() => {
                let line = match &u.release {
                    Some(tag) => trf("The newest release of {version} is {release}.", &[("version", &u.follows), ("release", tag)]),
                    None => trf("{version} is at {commit}.", &[("version", &u.follows), ("commit", &short(&target.id))]),
                };
                view! { p(class="text-sm text-muted") { (line) } }
            }
            (Some(_), None) => {
                view! { p(class="merge-note clean") { (icon("check-circle", "h-4 w-4 shrink-0")) (tr("Up to date")) } }
            }
        };
        // What the running version is, described by the check when it is what is followed.
        let about = match target.filter(|t| u.running.commit.as_deref() == Some(t.id.as_str()) && !t.summary.is_empty()) {
            Some(t) => {
                let said = format!(" {}", t.summary);
                view! { span(class="text-muted") { (said) } }
            }
            None => view! {},
        };
        let built = if built.is_empty() {
            view! {}
        } else {
            view! { span(class="block text-xs text-faint") { (built) } }
        };
        let (before, after) = around(tr("Running {version}"), "version");
        view! {
            div(class="space-y-1") {
                div(class="text-sm") {
                    span(class="text-muted") { (before) }
                    span(class="font-mono text-xs") { (running) }
                    span(class="text-muted") { (after) }
                    (about)
                    (built)
                }
                (out)
            }
        }
    };

    // A newer version: "Polybius v2 is out", with a move to it (never made by itself: a new version may need care).
    let newer = move || {
        let Some(u) = info.get_clone() else { return view! {} };
        let Some(newest) = u.newer.first().cloned() else { return view! {} };
        let following_tag = u.follows.starts_with('v') && u.follows.contains('-');
        let said = if following_tag {
            trf("Newer versions are out: {versions}.", &[("versions", &u.newer.join(", "))])
        } else {
            trf("Polybius {version} is out.", &[("version", &newest)])
        };
        let label = trf("Move to {version}", &[("version", &newest)]);
        view! {
            div(class="flex flex-wrap items-center gap-1/2") {
                p(class="merge-note text-text") { span(class="dot") {} span { (said) } }
                button(
                    r#type="button",
                    class="btn btn-glass btn-small",
                    disabled=busy,
                    on:click=move |_| choose(EditUpdates { follows: Some(newest.clone()), ..EditUpdates::default() }),
                ) { (label) }
            }
            p(class="hint mt-0") { (tr("A new version may need care: read what changed before you move to it.")) }
        }
    };

    // How often it checks (as often as the source calls for), and that it installs what it follows by itself: the
    // nature of each mode, nothing to turn on (2026-12-01). Where a package manager updates it, `actions` says so.
    let auto_said = move || {
        let Some(u) = info.get_clone() else { return view! {} };
        if u.managed.is_some() {
            return view! {};
        }
        let every = trf("Checks every {minutes} min.", &[("minutes", &u.every_minutes)]);
        let auto = match u.mode {
            UpdateMode::Developer => tr("Installs each new commit by itself, never an older one, restarting once no call is under way."),
            UpdateMode::Releases => tr("Installs each new release of what it follows by itself, restarting once no call is under way."),
        };
        let said = format!("{every} {auto}");
        view! { p(class="hint mt-0") { (said) } }
    };

    // The last check, and a check now.
    let checked = move || {
        let said = if checking() {
            tr("Checking…").to_owned()
        } else {
            info.with(|i| i.as_ref().and_then(|i| i.checked_at))
                .map(|at| trf("Checked {when}", &[("when", &moment(at))]))
                .unwrap_or_default()
        };
        view! {
            div(class="flex flex-wrap items-center gap-1/2") {
                span(class="text-xs text-faint") { (said) }
                button(r#type="button", class="btn btn-glass btn-small", disabled=move || checking() || busy(), on:click=move |_| act("/api/updates/check")) {
                    (icon("refresh", "h-4 w-4"))
                    (tr("Check now"))
                }
            }
            (auto_said())
        }
    };

    // Where an update stands.
    let status = move || {
        let Some(u) = info.get_clone() else { return view! {} };
        if away.get() {
            return view! { p(class="merge-note") { (icon("restart", "h-4 w-4 shrink-0")) (tr("Restarting…")) } };
        }
        match u.state {
            UpdateState::Running { commit, step, started_at, said } => {
                #[allow(clippy::cast_possible_truncation)]
                let now = js_sys::Date::now() as i64;
                let minutes = (now - started_at).max(0) / 60_000;
                let what = commit.as_deref().map(short).unwrap_or_default();
                // (The step is the server's, said in the language shown by its words.)
                let step = said.as_ref().map_or_else(|| crate::i18n::server(&step), crate::i18n::said);
                let said = if minutes > 0 {
                    trf("{step}… {commit} · {minutes} min", &[("step", &step), ("commit", &what), ("minutes", &minutes)])
                } else {
                    trf("{step}… {commit}", &[("step", &step), ("commit", &what)])
                };
                view! {
                    p(class="merge-note") {
                        (icon("refresh", "h-4 w-4 shrink-0"))
                        (said)
                    }
                }
            }
            UpdateState::Failed { commit, problem, log, .. } => {
                let what = commit.as_deref().map(short).unwrap_or_default();
                let log = if log.is_empty() {
                    view! {}
                } else {
                    view! { pre(class="max-h-60 overflow-auto whitespace-pre-wrap break-words rounded border border-border bg-surface p-1/2 font-mono text-xs text-muted") { (log) } }
                };
                view! {
                    p(class="merge-note conflict") { (icon("danger-triangle", "h-4 w-4 shrink-0")) (trf("{commit} failed: {problem}.", &[("commit", &what), ("problem", &problem)])) }
                    (log)
                }
            }
            UpdateState::Idle => view! {},
        }
    };

    // How to update now or go back: from a terminal on the server only, never a button (2026-11-22); or how to get
    // an update where Polybius cannot install it itself.
    let actions = move || {
        let Some(u) = info.get_clone() else { return view! {} };
        if let Some(managed) = u.managed {
            return view! { p(class="text-sm text-muted") { (managed) } };
        }
        let problem = match u.problem {
            Some(problem) => view! { p(class="hint mt-0") { (problem) } },
            None => view! {},
        };
        let how = match u.mode {
            UpdateMode::Releases => tr("An update downloads the release and checks its signature, a rollback takes the version before; each backs up the data, then restarts Polybius: everyone is disconnected for a few seconds."),
            UpdateMode::Developer => tr("Each builds the version, backs up the database, then restarts Polybius into it: everyone is disconnected for a few seconds."),
        };
        view! {
            (problem)
            div(class="hint space-y-1/3") {
                p { (tr("To update now or go back, from a terminal on the server, in the Server view:")) }
                p { code(class="font-mono") { "polybius update apply" } " · " (tr("updates it now")) }
                p { code(class="font-mono") { "polybius rollback" } " · " (tr("puts the version before back")) }
                p { (how) }
            }
        }
    };

    // The last notice ("Updated to v1 · abc1234"), as the channel chosen sees it.
    let notice = move || match info.with(|i| i.as_ref().and_then(|i| i.notice.clone())) {
        Some(notice) => {
            let at = when(notice.at);
            let text = notice.words.as_ref().map_or(notice.text, crate::i18n::said);
            view! {
                p(class="text-xs text-faint") {
                    (text) " · " (at)
                }
            }
        }
        None => view! {},
    };

    // Where updates come from: the releases or developer mode, with the repository or the source (an admin changes
    // them), and what is followed there.
    let save_source = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        let typed = source_text.get_clone();
        // (Taken as unchanged, so the field shows the address as the server keeps it: the project's own, for an empty
        // one.)
        source_saved.set(typed.clone());
        let releases = info.with_untracked(|i| i.as_ref().is_some_and(|i| i.mode == UpdateMode::Releases));
        choose(if releases {
            EditUpdates { releases: Some(typed), ..EditUpdates::default() }
        } else {
            EditUpdates { source: Some(typed), ..EditUpdates::default() }
        });
    };
    let source_changed = move || source_text.with(|typed| source_saved.with(|saved| typed.trim() != saved.trim()));
    // (Rebuilt only when the mode changes, so a poll never closes its menu.)
    let mode = create_selector(move || info.with(|i| i.as_ref().map(|i| i.mode)));
    let source = move || {
        let Some(current) = mode.get() else { return view! {} };
        let releases = current == UpdateMode::Releases;
        let (label, hint, placeholder) = if releases {
            (
                tr("Repository"),
                tr("Polybius installs the newest release of what it follows, signed, built for this machine: nothing is built on the server. Leave the address empty for the project's own repository on GitHub."),
                "https://github.com/KosekaLabs/polybius",
            )
        } else {
            (
                tr("Source"),
                tr("Any git address (https or ssh) or a folder on the server. Leave it empty for the project's own repository."),
                "https://github.com/KosekaLabs/polybius",
            )
        };
        if may_source {
            let look = Look { name: tr("Where Polybius updates from"), icon: None, placeholder: tr("Choose"), class: "" };
            let modes = vec![
                Choice::new(UpdateMode::Releases, tr("Releases")).with_icon("box"),
                Choice::new(UpdateMode::Developer, tr("Developer mode")).with_icon("code"),
            ];
            let picked = menu(
                modes,
                move || Some(current),
                move |mode: UpdateMode| choose(EditUpdates { mode: Some(mode), ..EditUpdates::default() }),
                look,
            );
            view! {
                div {
                    span(class="label") { (tr("Updates from")) }
                    (picked)
                    p(class="hint") { (tr("Releases: the project's signed releases. Developer mode: a git repository, built on the server, for those who develop Polybius.")) }
                }
                form(class="space-y-1/2", on:submit=save_source) {
                    label(class="block") {
                        span(class="label") { (label) }
                        div(class="flex items-center gap-1") {
                            input(class="field font-mono text-sm", placeholder=placeholder, aria-label=label, "spellcheck"="false", autocapitalize="off", autocomplete="off", bind:value=source_text)
                            button(r#type="submit", class="btn btn-primary h-11 shrink-0", disabled=move || !source_changed()) { (tr("Save")) }
                        }
                    }
                    p(class="hint") { (hint) }
                }
            }
        } else {
            let from = if releases { tr("Releases") } else { tr("Developer mode") };
            view! {
                div {
                    span(class="label") { (tr("Updates from")) }
                    p(class="text-sm") { (from) }
                    span(class="label") { (label) }
                    p(class="break-all font-mono text-sm") { (source_saved.get_clone()) }
                    p(class="hint") { (tr("Only an admin changes where Polybius updates from.")) }
                }
            }
        }
    };
    // What is followed, picked among what the source has (rebuilt only when that changes, so a poll never closes it).
    let followable =
        create_selector(move || info.with(|i| i.as_ref().map(|i| (i.follows.clone(), i.choices.clone(), i.mode))));
    let follows = move || {
        let Some((current, names, mode)) = followable.get_clone() else { return view! {} };
        let releases = mode == UpdateMode::Releases;
        let look = Look { name: tr("What Polybius follows"), icon: Some("git-branch"), placeholder: tr("Choose"), class: "" };
        let picked = menu(
            follow_choices(&names, releases),
            move || Some(current.clone()),
            move |name: String| choose(EditUpdates { follows: Some(name), ..EditUpdates::default() }),
            look,
        );
        let hint = if releases {
            tr("A version brings its newest release: fixes and features, never a breaking change. A tag stays on one release.")
        } else {
            tr("A version branch brings fixes and features, never a breaking change. dev is for those who develop Polybius: each new commit is installed. A tag stays on one version.")
        };
        view! {
            div {
                span(class="label") { (tr("Follows")) }
                (picked)
                p(class="hint") { (hint) }
            }
        }
    };
    let grants = if may_grant {
        updaters(store)
    } else {
        view! {}
    };
    let content = view! {
        div(class="space-y-1") {
            (versions)
            (newer)
            (checked)
            (status)
            (actions)
            (notice)
        }
        div(class="space-y-1 border-t border-border pt-2") {
            (source)
            (follows)
        }
        (grants)
    };
    card(tr("Updates"), "", view! { div(class="space-y-2") { (content) } })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_read_as_what_they_follow() {
        let id = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(named(Some("v1"), id), "v1 · 0123456");
        assert_eq!(named(None, id), "0123456");
    }

    #[test]
    fn what_can_be_followed_comes_grouped() {
        let names: Vec<String> = ["dev", "v2", "v1", "v1-bravo.1", "v1-alameda.0", "main"].map(String::from).to_vec();
        let choices = follow_choices(&names, false);
        let grouped: Vec<(&str, &str)> = choices.iter().map(|c| (c.group.unwrap_or_default(), c.label.as_str())).collect();
        assert_eq!(
            grouped,
            [
                ("Version branches", "v2"),
                ("Version branches", "v1"),
                ("Development", "dev"),
                ("Development", "main"),
                ("Tags", "v1-bravo.1"),
                ("Tags", "v1-alameda.0"),
            ]
        );
        // From releases, the versions are not branches.
        let releases = follow_choices(&names[1..3], true);
        assert_eq!(releases.iter().map(|c| c.group.unwrap_or_default()).collect::<Vec<_>>(), ["Versions", "Versions"]);
    }
}
