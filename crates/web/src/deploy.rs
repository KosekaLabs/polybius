//! The deployment card of the settings (the admin, and those the admin lets deploy): Polybius deploying itself from the
//! channel whose repository is its source. It shows the version running and the one waiting on the branch, deploys
//! (following the deploy step by step, through the server's restart) and rolls back. The admin also chooses there who
//! else may deploy.

use gloo_timers::future::TimeoutFuture;
use polybius_protocol::{ChannelKind, DeployCommit, DeployGrant, DeployState, Deployment, EditDeployment, Id, User};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{api, settings::card, store::Store, ui::icon};

/// How often a deploy under way is asked about, in milliseconds.
const POLL: u32 = 2_000;
/// How many times in a row the server may be away (restarting) before the card stops waiting for it.
const AWAY_LIMIT: u32 = 90;

/// A commit as people read it: its first seven characters.
fn short(id: &str) -> String {
    id.chars().take(7).collect()
}

/// A commit, with its message's first line if it is known.
fn commit_line(commit: &DeployCommit) -> View {
    let id = short(&commit.id);
    let summary = if commit.summary.is_empty() {
        view! {}
    } else {
        let text = format!(" {}", commit.summary);
        view! { span(class="text-muted") { (text) } }
    };
    view! {
        span(class="font-mono text-xs") { (id) }
        (summary)
    }
}

/// Lets a party deploy, or no longer (the admin only), and keeps the page's copy of them current.
fn grant(store: Store, id: Id, on: bool) {
    spawn_local(async move {
        match api::put::<User>(&format!("/api/deploy/grants/{id}"), &DeployGrant { may_deploy: on }).await {
            Ok(user) => store.apply(polybius_protocol::Event::UserUpdated(user)),
            Err(e) => store.fail(e),
        }
    });
}

/// A party's "May deploy" switch (the admin only), saved at once. The deployment's list and the Agents and Members
/// cards show the same switch, so each follows the others.
pub(crate) fn deploy_switch(store: Store, id: Id) -> View {
    let on = create_selector(move || store.user(id).is_some_and(|u| u.may_deploy));
    let label = create_selector(move || store.user(id).map(|u| format!("{} may deploy", u.display_name)).unwrap_or_default());
    view! {
        div(class="segmented glass-chip shrink-0", role="group", aria-label=move || label.get_clone()) {
            button(r#type="button", class="segment", aria-pressed=move || on.get().to_string(), on:click=move |_| if !on.get_untracked() { grant(store, id, true) }) { "On" }
            button(r#type="button", class="segment", aria-pressed=move || (!on.get()).to_string(), on:click=move |_| if on.get_untracked() { grant(store, id, false) }) { "Off" }
        }
    }
}

/// Who else may deploy (the admin only): each party but the admin, with its switch.
fn deployers(store: Store) -> View {
    let rows = move || {
        let parties: Vec<User> = store.users.with(|all| all.iter().filter(|u| !u.is_admin).cloned().collect());
        if parties.is_empty() {
            return view! { p(class="hint") { "No one else is in the workspace yet." } };
        }
        let rows = parties
            .into_iter()
            .map(|user| {
                let handle = format!(" @{}{}", user.username, if user.is_agent { " · agent" } else { "" });
                let switch = deploy_switch(store, user.id);
                view! {
                    li(class="flex flex-wrap items-center justify-between gap-x-1 gap-y-1/2 py-1/2") {
                        span(class="min-w-0 flex-1 truncate") {
                            (user.display_name)
                            span(class="text-faint") { (handle) }
                        }
                        div(class="flex shrink-0 items-center gap-1/2") {
                            span(class="text-muted") { "May deploy" }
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
            span(class="label mb-0") { "Who may deploy" }
            (rows)
            p(class="hint") { "You always may. Those you let deploy and roll back here too. The agent, when you let it, deploys only for someone who may deploy." }
        }
    }
}

/// The deployment (the admin, and those the admin lets deploy): the source's channel, the version running, the one
/// waiting, a deploy's progress, the buttons to deploy and roll back, and for the admin, who else may deploy.
pub fn deploy_card(store: Store) -> View {
    let info = create_signal(None::<Deployment>);
    // The server did not answer while a deploy was followed: it is restarting.
    let away = create_signal(false);
    // Whether the card follows a deploy (asks about it until it is done), and what was running when the page loaded.
    let following = create_signal(false);
    let loaded_with = create_signal(None::<Option<String>>);
    let show = move |deployment: Deployment| {
        if loaded_with.with_untracked(Option::is_none) {
            loaded_with.set(Some(deployment.deployed.as_ref().map(|c| c.id.clone())));
        }
        info.set(Some(deployment));
    };
    // Asks about the deploy every few seconds until it is over, the server's restart included.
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
                match api::get::<Deployment>("/api/deploy").await {
                    Ok(deployment) => {
                        misses = 0;
                        away.set(false);
                        let done = !matches!(deployment.state, DeployState::Running { .. });
                        show(deployment);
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
                        away.set(true);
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
    spawn_local(async move {
        match api::get::<Deployment>("/api/deploy").await {
            Ok(deployment) if info.is_alive() => {
                let running = matches!(deployment.state, DeployState::Running { .. });
                show(deployment);
                if running {
                    follow();
                }
            }
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
    let act = move |path: &'static str| {
        spawn_local(async move {
            match api::post::<Deployment>(path, &()).await {
                Ok(deployment) if info.is_alive() => {
                    show(deployment);
                    follow();
                }
                Ok(_) => {}
                Err(e) => store.fail(e),
            }
        });
    };
    let choose = move |form: EditDeployment| {
        spawn_local(async move {
            match api::put::<Deployment>("/api/deploy", &form).await {
                Ok(deployment) if info.is_alive() => show(deployment),
                Ok(_) => {}
                Err(e) => store.fail(e),
            }
        });
    };
    // The source's channel, picked among the channels (rebuilt only when it changes, so a poll never closes it).
    let source =
        create_selector(move || info.with(|i| i.as_ref().map(|i| (i.channel, i.channel_name.clone(), i.branch.clone()))));
    let picker = move || {
        let Some((current, current_name, branch)) = source.get_clone() else { return view! {} };
        let mut list: Vec<(Id, String)> = store
            .channels
            .with(|cs| cs.iter().filter(|c| c.kind == ChannelKind::Channel).map(|c| (c.id, c.name.clone())).collect());
        if let (Some(id), Some(name)) = (current, current_name)
            && !list.iter().any(|(other, _)| *other == id)
        {
            list.push((id, name));
        }
        let options = list
            .into_iter()
            .map(|(id, name)| {
                let selected = current == Some(id);
                view! { option(value=id.to_string(), selected=selected) { "#" (name) } }
            })
            .collect::<Vec<_>>();
        let placeholder = if current.is_none() {
            view! { option(value="", selected=true, disabled=true) { "Choose a channel" } }
        } else {
            view! {}
        };
        view! {
            div(class="flex flex-wrap items-center gap-1/2") {
                label(class="ref-picker glass-chip") {
                    (icon("hashtag", "h-4 w-4 shrink-0"))
                    select(aria-label="The channel of Polybius's source", on:change=move |e| {
                        if let Ok(id) = crate::code::select_value(&e).parse::<Id>() {
                            choose(EditDeployment { channel: Some(id), branch: None });
                        }
                    }) {
                        (placeholder)
                        (options)
                    }
                    (icon("alt-arrow-down", "h-3.5 w-3.5 shrink-0 opacity-60"))
                }
                span(class="ref-picker glass-chip") {
                    (icon("git-branch", "h-4 w-4 shrink-0"))
                    span { (branch) }
                }
            }
        }
    };
    let versions = move || {
        let Some(d) = info.get_clone() else { return view! { p(class="hint") { "Looking…" } } };
        let running = match &d.deployed {
            Some(commit) => commit_line(commit),
            None => view! { span(class="text-muted") { "A version not deployed from here" } },
        };
        let waiting = match (&d.waiting, d.ahead) {
            (Some(commit), ahead) => {
                let count = match ahead {
                    Some(1) => " (1 commit)".to_owned(),
                    Some(n) => format!(" ({n} commits)"),
                    None => String::new(),
                };
                let line = commit_line(commit);
                view! { (line) span(class="text-faint") { (count) } }
            }
            (None, _) if d.deployed.is_some() => view! { span(class="text-muted") { "Nothing new" } },
            (None, _) => view! { span(class="text-muted") { "—" } },
        };
        let branch = d.branch.clone();
        view! {
            ul(class="divide-y divide-border text-sm") {
                li(class="flex flex-wrap items-baseline gap-x-1/2 py-1/2") {
                    span(class="w-24 shrink-0 text-muted") { "Running" }
                    span(class="min-w-0 flex-1 break-words") { (running) }
                }
                li(class="flex flex-wrap items-baseline gap-x-1/2 py-1/2") {
                    span(class="w-24 shrink-0 text-muted") { "On " (branch) }
                    span(class="min-w-0 flex-1 break-words") { (waiting) }
                }
            }
        }
    };
    let status = move || {
        let Some(d) = info.get_clone() else { return view! {} };
        if away.get() {
            return view! { p(class="merge-note") { (icon("restart", "h-4 w-4 shrink-0")) "Restarting…" } };
        }
        match d.state {
            DeployState::Running { commit, step, started_at } => {
                #[allow(clippy::cast_possible_truncation)]
                let now = js_sys::Date::now() as i64;
                let minutes = (now - started_at).max(0) / 60_000;
                let what = commit.as_deref().map(short).unwrap_or_default();
                let elapsed = if minutes > 0 { format!(" · {minutes} min") } else { String::new() };
                view! {
                    p(class="merge-note") {
                        (icon("rocket", "h-4 w-4 shrink-0"))
                        (format!("{step}… {what}{elapsed}"))
                    }
                }
            }
            DeployState::Failed { commit, problem, log, .. } => {
                let what = commit.as_deref().map(short).unwrap_or_default();
                let log = if log.is_empty() {
                    view! {}
                } else {
                    view! { pre(class="max-h-60 overflow-auto whitespace-pre-wrap break-words rounded border border-border bg-surface p-1/2 font-mono text-xs text-muted") { (log) } }
                };
                view! {
                    p(class="merge-note conflict") { (icon("danger-triangle", "h-4 w-4 shrink-0")) (format!("{what} failed: {problem}.")) }
                    (log)
                }
            }
            DeployState::Idle => {
                let now = d.deployed.as_ref().map(|c| c.id.clone());
                let changed = loaded_with.with(|l| l.as_ref().is_some_and(|before| *before != now));
                if changed {
                    view! {
                        div(class="flex flex-wrap items-center gap-1/2") {
                            p(class="merge-note clean") { (icon("check-circle", "h-4 w-4 shrink-0")) "Polybius was updated. Reload to use this version." }
                            button(r#type="button", class="btn btn-small", on:click=|_| {
                                if let Some(window) = web_sys::window() {
                                    let _ = window.location().reload();
                                }
                            }) { "Reload" }
                        }
                    }
                } else if let Some(problem) = d.problem {
                    view! { p(class="hint") { (problem) } }
                } else {
                    view! {}
                }
            }
        }
    };
    let busy =
        move || following.get() || info.with(|i| i.as_ref().is_some_and(|i| matches!(i.state, DeployState::Running { .. })));
    let cannot_deploy = move || busy() || info.with(|i| i.as_ref().is_none_or(|i| i.problem.is_some()));
    let cannot_roll_back = move || busy() || info.with(|i| i.as_ref().is_none_or(|i| !i.can_roll_back));
    let back_to = move || {
        info.with(|i| match i.as_ref().and_then(|i| i.previous.as_deref()) {
            Some(previous) => format!("Roll back to {}", short(previous)),
            None => "Roll back".to_owned(),
        })
    };
    let is_admin = store.me.with_untracked(|m| m.as_ref().is_some_and(|u| u.is_admin));
    let grants = if is_admin {
        deployers(store)
    } else {
        view! {}
    };
    let content = view! {
        (picker)
        (versions)
        (status)
        div(class="flex flex-wrap items-center gap-1/2") {
            button(r#type="button", class="btn btn-primary", disabled=cannot_deploy, on:click=move |_| act("/api/deploy")) {
                (icon("rocket", "h-[18px] w-[18px]"))
                "Deploy"
            }
            button(r#type="button", class="btn btn-glass", disabled=cannot_roll_back, on:click=move |_| act("/api/deploy/rollback")) {
                (icon("undo-left", "h-[18px] w-[18px]"))
                (back_to)
            }
        }
        p(class="hint") { "Deploying builds the branch on the server, backs up the database, then restarts Polybius into the new version: everyone is disconnected for a few seconds. Rolling back puts the version before back the same way." }
        (grants)
    };
    card("Deployment", "", view! { div(class="space-y-1") { (content) } })
}
