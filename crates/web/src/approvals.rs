//! What the agent asks to be allowed to do as it works, the new versions of the workspace's instructions it proposes,
//! its requests to read one of the server's terminals, and its commits attributed to someone else, which Polybius holds
//! for the heads: their cards in the conversation, where whoever may decide approves or denies them (`access`), and
//! which then say who did.

use polybius_protocol::{Decide, HeldCommits, Id, PermissionRequest, TerminalRead, access::Act};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{api, store::Store, ui::icon};

/// A request's card (it looks like a pull request's): what the agent wants to do, Approve and Deny for whoever may
/// decide (anyone in the conversation or a head, or the heads only, as the heads chose; a proposal or held commits, the
/// heads always; a terminal's read, an admin), then what was decided. `author`: the agent who asks (the card's
/// message's author).
pub fn card(store: Store, request: PermissionRequest, author: Id) -> View {
    let id = request.id;
    let me = store.me.with_untracked(Clone::clone);
    // (A proposal for the workspace's instructions, shown as its diff: its cards from before heads say `admin`.)
    let proposal = request.terminal.is_none()
        && request.authorship.is_none()
        && (request.deciders == "admin" || request.tool == "AGENTS.md");
    let heads_only = request.deciders != "members";
    let pending = request.state == "pending";
    let may = if request.terminal.is_some() {
        store.may_untracked(Act::UseTerminal)
    } else if heads_only {
        store.may_untracked(Act::DecideForHeads)
    } else {
        true
    };
    let may_decide = pending && may && me.as_ref().is_some_and(|u| !u.is_agent);
    let busy = create_signal(false);
    let decide = move |allow: bool| {
        busy.set(true);
        spawn_local(async move {
            let decided = api::post::<PermissionRequest>(&format!("/api/agent/requests/{id}"), &Decide { allow }).await;
            if busy.is_alive() {
                busy.set(false);
            }
            // (The card itself changes when everyone is told.)
            if let Err(e) = decided {
                store.fail(e);
            }
        });
    };
    let (class, state_icon, state) = match request.state.as_str() {
        "allowed" => ("pull-state merged", "check-circle", "Approved"),
        "denied" => ("pull-state closed", "close-circle", "Denied"),
        "expired" => ("pull-state closed", "clock-circle", "Expired"),
        "outdated" => ("pull-state closed", "clock-circle", "Outdated"),
        _ => ("pull-state open", "shield-keyhole-minimalistic", "Waiting"),
    };
    let buttons = if may_decide {
        view! {
            div(class="flex flex-wrap gap-1/2") {
                button(r#type="button", class="btn btn-small btn-primary", disabled=move || busy.get(), on:click=move |_| decide(true)) {
                    (icon("check-circle", "h-4 w-4")) "Approve"
                }
                button(r#type="button", class="btn btn-small btn-glass", disabled=move || busy.get(), on:click=move |_| decide(false)) {
                    (icon("close-circle", "h-4 w-4")) "Deny"
                }
            }
        }
    } else {
        view! {}
    };
    let state_tag = view! { span(class=class) { (icon(state_icon, "h-3.5 w-3.5")) (state) } };
    if let Some(read) = request.terminal.clone() {
        return terminal_card(store, &request, read, author, state_tag, buttons);
    }
    if let Some(held) = request.authorship.clone() {
        return held_card(store, &request, held, author, state_tag, buttons);
    }
    let file = &request.tool;
    let said = match (request.state.as_str(), request.decided_by.as_deref()) {
        ("allowed", by) if proposal => format!("Approved by {}: {file} is updated.", by.unwrap_or("someone")),
        ("denied", by) if proposal => format!("Denied by {}: {file} stays as it was.", by.unwrap_or("someone")),
        ("expired", _) if proposal => format!("Nobody answered in time: {file} stays as it was."),
        ("outdated", _) => format!("{file} changed since this was proposed, so nothing was written."),
        ("allowed", by) => format!("Approved by {}.", by.unwrap_or("someone")),
        ("denied", by) => format!("Denied by {}.", by.unwrap_or("someone")),
        ("expired", _) => "Nobody answered in time, so it was not allowed.".to_owned(),
        _ if heads_only => "Only a head can approve or deny this.".to_owned(),
        _ => "Anyone in this conversation, or a head, can approve or deny this.".to_owned(),
    };
    // A plan reads as the text it is; a proposal, as its diff; anything else, exactly as it would run.
    let what = if request.summary.is_empty() {
        view! {}
    } else if proposal {
        let longest = request.summary.split(|c| c != '`').map(str::len).max().unwrap_or(0);
        let fence = "`".repeat(longest.max(2) + 1);
        let html = crate::markdown::render(&format!("{fence}diff\n{}{fence}\n", request.summary), &[], None);
        view! { div(class="message-body max-h-96 overflow-y-auto text-sm text-text", dangerously_set_inner_html=html) }
    } else if request.tool == "ExitPlanMode" {
        let usernames: Vec<String> = store.users.with_untracked(|us| us.iter().map(|u| u.username.clone()).collect());
        let html = crate::markdown::render(&request.summary, &usernames, None);
        view! { div(class="message-body max-h-80 overflow-y-auto break-words text-sm text-text", dangerously_set_inner_html=html) }
    } else {
        let summary = request.summary.clone();
        view! { div(class="message-body") { pre(class="max-h-60") { code { (summary) } } } }
    };
    let title = request.action.clone();
    let tool = request.tool.clone();
    view! {
        div(class="pull-card") {
            div(class="flex flex-wrap items-center gap-1") {
                span(class="min-w-0 flex-1 text-[15px] font-semibold leading-snug") { (title) }
                (state_tag)
            }
            (what)
            p(class="text-sm text-muted") { (said) " " span(class="text-xs text-faint") { "(" (tool) ")" } }
            (buttons)
        }
    }
}

/// A number as a sentence writes it: `2,000`.
fn grouped(n: u32) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// A request to read one of the server's terminals: the agent asking to read a terminal, why, which terminal and how
/// many of its last lines, and while it waits a warning that a terminal may show secrets; Approve and Deny for an admin
/// alone, then what was decided, and when.
fn terminal_card(
    store: Store,
    request: &PermissionRequest,
    read: TerminalRead,
    author: Id,
    state_tag: View,
    buttons: View,
) -> View {
    let agent = store
        .users
        .with_untracked(|users| users.iter().find(|u| u.id == author).map(|u| u.display_name.clone()))
        .unwrap_or_else(|| "The agent".to_owned());
    let title = format!("{agent} asks to read a terminal on the server");
    let lines = if read.lines == 1 { "Last line".to_owned() } else { format!("Last {} lines", grouped(read.lines)) };
    let when = request.decided_at.map(|at| format!(" {}", crate::reads::when(at))).unwrap_or_default();
    let by = request.decided_by.clone().unwrap_or_else(|| "someone".to_owned());
    let pending = request.state == "pending";
    let said = match request.state.as_str() {
        "allowed" => format!("Approved by {by}{when}, for one read-only snapshot."),
        "denied" => format!("Denied by {by}{when}: nothing was read."),
        "expired" => format!("Expired{when} without an answer: nothing was read."),
        _ => "Only an admin can approve or deny this.".to_owned(),
    };
    let warning = if pending {
        let warned = format!(
            "Terminal output may hold secrets (passwords, tokens, keys). Approved, {agent} is given one read-only \
             snapshot of these lines, nothing more."
        );
        view! {
            p(class="flex items-start gap-1/2 text-xs text-muted") {
                (icon("danger-triangle", "mt-px h-3.5 w-3.5 flex-none")) span { (warned) }
            }
        }
    } else {
        view! {}
    };
    let reason = request.summary.clone();
    let session = read.session;
    view! {
        div(class="pull-card") {
            div(class="flex flex-wrap items-center gap-1") {
                span(class="min-w-0 flex-1 text-[15px] font-semibold leading-snug") { (title) }
                (state_tag)
            }
            p(class="whitespace-pre-wrap break-words text-sm text-text") { (reason) }
            div(class="flex flex-wrap gap-1/2") {
                span(class="request-fact") { (icon("programming", "h-3.5 w-3.5")) (session) }
                span(class="request-fact") { (icon("list", "h-3.5 w-3.5")) (lines) }
            }
            (warning)
            p(class="text-sm text-muted") { (said) }
            (buttons)
        }
    }
}

/// Commits the agent made that are attributed to someone else than whom it worked for (or itself), which Polybius holds
/// on a branch of their own: whom they are attributed to, where and for whom, each commit (short hash, subject, author,
/// and committer when it is not the agent), and while it waits a warning of what approving does; Approve and Deny for
/// a head, then what was decided, when, and where they went.
fn held_card(store: Store, request: &PermissionRequest, held: HeldCommits, author: Id, state_tag: View, buttons: View) -> View {
    let agent = store
        .users
        .with_untracked(|users| users.iter().find(|u| u.id == author).map(|u| u.display_name.clone()))
        .unwrap_or_else(|| "The agent".to_owned());
    let n = held.commits.len() + held.more as usize;
    let count = if n == 1 { "1 commit".to_owned() } else { format!("{n} commits") };
    let title = format!("{agent} made {count} attributed to {}", names_in_words(&held.attributed_to));
    let them = if n == 1 { "it" } else { "them" };
    let when = request.decided_at.map(|at| format!(" {}", crate::reads::when(at))).unwrap_or_default();
    let by = request.decided_by.clone().unwrap_or_else(|| "someone".to_owned());
    let branch = held.branch.clone();
    let said = match request.state.as_str() {
        "allowed" => match &held.outcome {
            Some(went) => format!("Approved by {by}{when}. {went}"),
            None => format!("Approved by {by}{when}."),
        },
        "denied" => {
            let stay = if n + held.others as usize == 1 { "it stays" } else { "they stay" };
            format!("Denied by {by}{when}: {stay} on the branch {branch}, not brought in.")
        }
        "outdated" => format!("The branch {branch} changed since, so nothing came in."),
        _ => "Only a head can approve or deny this.".to_owned(),
    };
    let warning = if request.state == "pending" {
        let warned = if n == 1 {
            "Approved, it comes in as it is, under the name it carries.".to_owned()
        } else {
            "Approved, they come in as they are, under the names they carry.".to_owned()
        };
        view! {
            p(class="flex items-start gap-1/2 text-xs text-muted") {
                (icon("danger-triangle", "mt-px h-3.5 w-3.5 flex-none")) span { (warned) }
            }
        }
    } else {
        view! {}
    };
    let asked = held.asked_by.clone().map_or_else(|| "On its own".to_owned(), |who| format!("Asked by {who}"));
    let commits: Vec<View> = held
        .commits
        .iter()
        .map(|commit| {
            let (id, subject) = (commit.id.clone(), commit.subject.clone());
            let by = match &commit.committer {
                Some(committer) => format!("by {}, committed by {committer}", commit.author),
                None => format!("by {}", commit.author),
            };
            view! {
                li(class="flex min-w-0 flex-wrap items-baseline gap-x-1 gap-y-0") {
                    code(class="font-mono text-xs text-muted") { (id) }
                    span(class="min-w-0 break-words text-text") { (subject) }
                    span(class="min-w-0 break-words text-xs text-muted") { (by) }
                }
            }
        })
        .collect();
    let more = match held.more {
        0 => view! {},
        more => view! { li(class="text-xs text-muted") { (format!("and {more} more")) } },
    };
    let others = match held.others {
        0 => view! {},
        1 => view! { p(class="text-xs text-muted") { (format!("1 more commit of the same work waits with {them}.")) } },
        others => {
            view! { p(class="text-xs text-muted") { (format!("{others} more commits of the same work wait with {them}.")) } }
        }
    };
    let channel = held.channel.clone();
    view! {
        div(class="pull-card") {
            div(class="flex flex-wrap items-center gap-1") {
                span(class="min-w-0 flex-1 text-[15px] font-semibold leading-snug") { (title) }
                (state_tag)
            }
            div(class="flex flex-wrap gap-1/2") {
                span(class="request-fact") { (icon("hashtag", "h-3.5 w-3.5")) (channel.trim_start_matches('#').to_owned()) }
                span(class="request-fact") { (icon("user-circle", "h-3.5 w-3.5")) (asked) }
                span(class="request-fact") { (icon("git-branch", "h-3.5 w-3.5")) (branch.clone()) }
            }
            ul(class="space-y-1/3 text-sm") { (commits) (more) }
            (others)
            (warning)
            p(class="text-sm text-muted") { (said) }
            (buttons)
        }
    }
}

/// People, in words: `A`, `A and B`, `A, B and C`, `A, B, C and 2 more`.
fn names_in_words(names: &[String]) -> String {
    match names {
        [] => "someone else".to_owned(),
        [one] => one.clone(),
        [first @ .., last] if names.len() <= 4 => format!("{} and {last}", first.join(", ")),
        _ => format!("{} and {} more", names[..3].join(", "), names.len() - 3),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn people_are_named_in_words() {
        let names = |n: &[&str]| super::names_in_words(&n.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
        assert_eq!(names(&["Bo (bo@example.com)"]), "Bo (bo@example.com)");
        assert_eq!(names(&["A", "B"]), "A and B");
        assert_eq!(names(&["A", "B", "C", "D"]), "A, B, C and D");
        assert_eq!(names(&["A", "B", "C", "D", "E"]), "A, B, C and 2 more");
    }

    #[test]
    fn numbers_are_grouped() {
        assert_eq!(super::grouped(1), "1");
        assert_eq!(super::grouped(200), "200");
        assert_eq!(super::grouped(2000), "2,000");
        assert_eq!(super::grouped(1_234_567), "1,234,567");
    }
}
