//! What the agent asks to be allowed to do as it works, the new versions of the workspace's instructions it proposes,
//! and its requests to read one of the admin's terminals: their cards in the conversation, where whoever may decide
//! approves or denies them, and which then say who did.

use polybius_protocol::{Decide, Id, PermissionRequest, TerminalRead};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{api, store::Store, ui::icon};

/// A request's card (it looks like a pull request's): what the agent wants to do, Approve and Deny for whoever may
/// decide (anyone in the conversation or the admin, or the admin only, as the admin chose; a proposal or a terminal's
/// read, the admin always), then what was decided. `author`: the agent who asks (the card's message's author).
pub fn card(store: Store, request: PermissionRequest, author: Id) -> View {
    let id = request.id;
    let me = store.me.with_untracked(Clone::clone);
    // (A proposal for the workspace's instructions, shown as its diff, and a terminal's read: for the admin alone.)
    let proposal = request.deciders == "admin" && request.terminal.is_none();
    let admins_only = request.deciders == "admin" || request.deciders == "admins";
    let pending = request.state == "pending";
    let may_decide = pending && me.as_ref().is_some_and(|u| !u.is_agent && (!admins_only || u.is_admin));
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
    let file = &request.tool;
    let said = match (request.state.as_str(), request.decided_by.as_deref()) {
        ("allowed", by) if proposal => format!("Approved by {}: {file} is updated.", by.unwrap_or("someone")),
        ("denied", by) if proposal => format!("Denied by {}: {file} stays as it was.", by.unwrap_or("someone")),
        ("expired", _) if proposal => format!("Nobody answered in time: {file} stays as it was."),
        ("outdated", _) => format!("{file} changed since this was proposed, so nothing was written."),
        ("allowed", by) => format!("Approved by {}.", by.unwrap_or("someone")),
        ("denied", by) => format!("Denied by {}.", by.unwrap_or("someone")),
        ("expired", _) => "Nobody answered in time, so it was not allowed.".to_owned(),
        _ if admins_only => "Only the admin can approve or deny this.".to_owned(),
        _ => "Anyone in this conversation, or the admin, can approve or deny this.".to_owned(),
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

/// A request to read one of the admin's terminals: the agent asking to read the admin's terminal (yours, to the admin),
/// why, which terminal and how many of its last lines, and while it waits a warning that a terminal may show secrets;
/// Approve and Deny for the admin alone, then what was decided, and when.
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
    let admin = store.me.with_untracked(|me| me.as_ref().is_some_and(|u| u.is_admin && !u.is_agent));
    let whose = if admin { "your" } else { "the admin's" };
    let title = format!("{agent} asks to read {whose} terminal");
    let lines = if read.lines == 1 { "Last line".to_owned() } else { format!("Last {} lines", grouped(read.lines)) };
    let when = request.decided_at.map(|at| format!(" {}", crate::reads::when(at))).unwrap_or_default();
    let by = request.decided_by.clone().unwrap_or_else(|| "someone".to_owned());
    let pending = request.state == "pending";
    let said = match request.state.as_str() {
        "allowed" => format!("Approved by {by}{when}, for one read-only snapshot."),
        "denied" => format!("Denied by {by}{when}: nothing was read."),
        "expired" => format!("Expired{when} without an answer: nothing was read."),
        _ => "Only the admin can approve or deny this.".to_owned(),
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

#[cfg(test)]
mod tests {
    #[test]
    fn numbers_are_grouped() {
        assert_eq!(super::grouped(1), "1");
        assert_eq!(super::grouped(200), "200");
        assert_eq!(super::grouped(2000), "2,000");
        assert_eq!(super::grouped(1_234_567), "1,234,567");
    }
}
