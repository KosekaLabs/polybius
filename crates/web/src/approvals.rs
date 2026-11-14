//! What the agent asks to be allowed to do as it works, and the new versions of the workspace's instructions it
//! proposes: their cards in the conversation, where whoever may decide approves or denies them, and which then say who
//! did.

use polybius_protocol::{Decide, PermissionRequest};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{api, store::Store, ui::icon};

/// A request's card (it looks like a pull request's): what the agent wants to do, Approve and Deny for whoever may
/// decide (anyone in the conversation or the admin, or the admin only, as the admin chose; a proposal, the admin
/// always), then what was decided.
pub fn card(store: Store, request: PermissionRequest) -> View {
    let id = request.id;
    let me = store.me.with_untracked(Clone::clone);
    // (A proposal for the workspace's instructions: its diff, for the admin alone.)
    let proposal = request.deciders == "admin";
    let admins_only = proposal || request.deciders == "admins";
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
    let title = request.action.clone();
    let tool = request.tool.clone();
    view! {
        div(class="pull-card") {
            div(class="flex flex-wrap items-center gap-1") {
                span(class="min-w-0 flex-1 text-[15px] font-semibold leading-snug") { (title) }
                span(class=class) { (icon(state_icon, "h-3.5 w-3.5")) (state) }
            }
            (what)
            p(class="text-sm text-muted") { (said) " " span(class="text-xs text-faint") { "(" (tool) ")" } }
            (buttons)
        }
    }
}
