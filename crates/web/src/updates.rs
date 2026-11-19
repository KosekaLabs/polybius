//! The Updates section of the settings (the admins, and those an admin lets update): the version running, whether an
//! update is out (its new commits) or a newer version, the last check and a check now, an update (followed step by
//! step, through the server's restart) and a rollback, the last notice; then where updates come from (the source, the
//! admins' to change), what is followed there (a version branch, `dev` or a tag), where updates are announced, and for
//! the admins, who else may update. When Polybius cannot replace its own files (a package manager installed it), it
//! only says an update is out, and how to get it.

use gloo_timers::future::TimeoutFuture;
use polybius_protocol::{
    Announce, ChannelKind, EditUpdates, Id, UpdateCommit, UpdateGrant, UpdateState, Updates, User, access::Act,
};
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

/// Who else may update (the admins only): each party but the admins, who always may, with its switch.
fn updaters(store: Store) -> View {
    // (Rebuilt only when what the list shows changes: not when someone's picture, bio or right does, which the
    // switches follow by themselves.)
    let parties = create_selector(move || {
        let admins = store.admins.get_clone();
        store.users.with(|all| {
            all.iter()
                .filter(|u| !admins.contains(&u.id))
                .map(|u| (u.id, u.display_name.clone(), u.username.clone(), u.is_agent))
                .collect::<Vec<_>>()
        })
    });
    let rows = move || {
        let parties = parties.get_clone();
        if parties.is_empty() {
            return view! { p(class="hint") { (tr("No one else is in the workspace yet.")) } };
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
            span(class="label mb-0") { (tr("Who may update")) }
            (rows)
            p(class="hint") { (tr("You always may. Those you let update and roll back here too. The agent, when you let it, updates only for someone who may update.")) }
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

/// What can be followed, grouped: the version branches, `dev` (and any other branch), and the tags.
fn follow_choices(names: &[String]) -> Vec<Choice<String>> {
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
    for (group, wanted, mark) in
        [(tr("Version branches"), 0, "git-branch"), (tr("Development"), 1, "git-branch"), (tr("Tags"), 2, "tag")]
    {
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
    // The source as typed (an admin's), and as the server last said it.
    let source_text = create_signal(String::new());
    let source_saved = create_signal(String::new());
    let show = move |updates: Updates| {
        // (While a check or an update is followed, most answers are the same as the one before: nothing that shows
        // them is told of those.)
        if info.with_untracked(|known| known.as_ref() == Some(&updates)) {
            return;
        }
        // What is being typed stays; what was not changed follows the server.
        if source_text.with_untracked(|typed| source_saved.with_untracked(|saved| typed == saved)) {
            source_text.set(updates.source.clone());
        }
        source_saved.set(updates.source.clone());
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
                    Err(e) if e.status == 401 || e.status == 403 => {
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
                let title = trf("Update available: {version}", &[("version", &named(Some(&u.follows), &target.id))]);
                view! {
                    p(class="merge-note text-text") {
                        span(class="dot") {}
                        span { (title) span(class="text-faint") { (count) } }
                    }
                    (list)
                }
            }
            (Some(target), None) if u.running.commit.is_none() => {
                let line = trf("{version} is at {commit}.", &[("version", &u.follows), ("commit", &short(&target.id))]);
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

    // The buttons, or how to get an update where Polybius cannot install it itself.
    let can_update = move || {
        info.with(|i| {
            i.as_ref().is_some_and(|i| {
                i.target.is_some() && (i.available || i.running.commit.is_none()) && i.problem.is_none() && i.managed.is_none()
            })
        })
    };
    let cannot_roll_back = move || busy() || info.with(|i| i.as_ref().is_none_or(|i| !i.can_roll_back));
    let back_to = move || {
        info.with(|i| match i.as_ref().and_then(|i| i.previous.as_deref()) {
            Some(previous) => trf("Roll back to {commit}", &[("commit", &short(previous))]),
            None => tr("Roll back").to_owned(),
        })
    };
    let actions = move || {
        let Some(u) = info.get_clone() else { return view! {} };
        if let Some(managed) = u.managed {
            return view! { p(class="text-sm text-muted") { (managed) } };
        }
        let problem = match u.problem {
            Some(problem) => view! { p(class="hint mt-0") { (problem) } },
            None => view! {},
        };
        view! {
            div(class="flex flex-wrap items-center gap-1/2") {
                button(r#type="button", class="btn btn-primary", disabled=move || busy() || !can_update(), on:click=move |_| act("/api/updates")) {
                    (icon("download-minimalistic", "h-[18px] w-[18px]"))
                    (tr("Update"))
                }
                button(r#type="button", class="btn btn-glass", disabled=cannot_roll_back, on:click=move |_| act("/api/updates/rollback")) {
                    (icon("undo-left", "h-[18px] w-[18px]"))
                    (back_to)
                }
            }
            (problem)
            p(class="hint") { (tr("Updating builds the new version on the server, backs up the database, then restarts Polybius into it: everyone is disconnected for a few seconds. Rolling back puts the version before back the same way.")) }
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

    // Where updates come from: the source (an admin changes it), and what is followed there.
    let save_source = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        let typed = source_text.get_clone();
        // (Taken as unchanged, so the field shows the source as the server keeps it: the project's own, for an empty
        // one.)
        source_saved.set(typed.clone());
        choose(EditUpdates { source: Some(typed), ..EditUpdates::default() });
    };
    let source_changed = move || source_text.with(|typed| source_saved.with(|saved| typed.trim() != saved.trim()));
    let source = if may_source {
        view! {
            form(class="space-y-1/2", on:submit=save_source) {
                label(class="block") {
                    span(class="label") { (tr("Source")) }
                    div(class="flex items-center gap-1") {
                        input(class="field font-mono text-sm", placeholder="https://github.com/KosekaLabs/polybius", aria-label=tr("The source"), "spellcheck"="false", autocapitalize="off", autocomplete="off", bind:value=source_text)
                        (if source_changed() {
                            view! { button(r#type="submit", class="btn btn-primary h-11 shrink-0") { (tr("Save")) } }
                        } else {
                            view! {}
                        })
                    }
                }
                p(class="hint") { (tr("Any git address (https or ssh) or a folder on the server. Leave it empty for the project's own repository.")) }
            }
        }
    } else {
        view! {
            div {
                span(class="label") { (tr("Source")) }
                p(class="break-all font-mono text-sm") { (source_saved.get_clone()) }
                p(class="hint") { (tr("Only an admin changes where Polybius updates from.")) }
            }
        }
    };
    // What is followed, picked among what the source has (rebuilt only when that changes, so a poll never closes it).
    let followable = create_selector(move || info.with(|i| i.as_ref().map(|i| (i.follows.clone(), i.choices.clone()))));
    let follows = move || {
        let Some((current, names)) = followable.get_clone() else { return view! {} };
        let look = Look { name: tr("What Polybius follows"), icon: Some("git-branch"), placeholder: tr("Choose"), class: "" };
        let picked = menu(
            follow_choices(&names),
            move || Some(current.clone()),
            move |name: String| choose(EditUpdates { follows: Some(name), ..EditUpdates::default() }),
            look,
        );
        view! {
            div {
                span(class="label") { (tr("Follows")) }
                (picked)
                p(class="hint") { (tr("A version branch brings fixes and features, never a breaking change. dev is for those who develop Polybius: each new commit is an update. A tag stays on one version.")) }
            }
        }
    };
    // Where updates are announced: a channel (one of the person's), or nowhere.
    let announced = create_selector(move || info.with(|i| i.as_ref().map(|i| (i.announce, i.announce_name.clone()))));
    // (Rebuilt only when the channels' names change, not with every change to a channel, which would close the menu.)
    let channels = create_selector(move || {
        store.channels.with(|cs| {
            cs.iter()
                .filter(|c| c.kind == ChannelKind::Channel)
                .map(|c| (c.id, c.shown_name().to_owned()))
                .collect::<Vec<(Id, String)>>()
        })
    });
    let announce = move || {
        let Some((current, current_name)) = announced.get_clone() else { return view! {} };
        let mut list = channels.get_clone();
        if let (Some(id), Some(name)) = (current, current_name)
            && !list.iter().any(|(other, _)| *other == id)
        {
            list.push((id, name));
        }
        let mut choices = vec![Choice::new(None, tr("Nowhere"))];
        choices.extend(list.into_iter().map(|(id, name)| Choice::new(Some(id), name).with_icon("hashtag")));
        let look = Look { name: tr("Where updates are announced"), icon: Some("bell"), placeholder: tr("Nowhere"), class: "" };
        let picked = menu(
            choices,
            move || Some(current),
            move |to: Option<Id>| {
                let to = to.map_or(Announce::Nowhere, Announce::In);
                choose(EditUpdates { announce: Some(to), ..EditUpdates::default() });
            },
            look,
        );
        view! {
            div {
                span(class="label") { (tr("Announce updates in")) }
                (picked)
                p(class="hint") { (tr("One message there says how each update goes, changed as it goes. It always shows here too.")) }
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
            (announce)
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
        let choices = follow_choices(&names);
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
    }
}
