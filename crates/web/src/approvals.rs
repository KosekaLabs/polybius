//! What the agent asks to be allowed to do as it works: its card in the conversation, where whoever may decide approves
//! or denies it, and which then says who did.

use polybius_protocol::{Decide, PermissionRequest};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{api, store::Store, ui::icon};

/// A request's card (it looks like a pull request's): what the agent wants to do, Approve and Deny for whoever may
/// decide (anyone in the conversation or an admin, or admins only, as the admins chose), then what was decided.
pub fn card(store: Store, request: PermissionRequest) -> View {
    let id = request.id;
    let me = store.me.with_untracked(Clone::clone);
    let admins_only = request.deciders == "admins";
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
        _ => ("pull-state open", "shield-keyhole-minimalistic", "Waiting"),
    };
    let said = match (request.state.as_str(), request.decided_by.as_deref()) {
        ("allowed", by) => format!("Approved by {}.", by.unwrap_or("someone")),
        ("denied", by) => format!("Denied by {}.", by.unwrap_or("someone")),
        ("expired", _) => "Nobody answered in time, so it was not allowed.".to_owned(),
        _ if admins_only => "Only the admin can approve or deny this.".to_owned(),
        _ => "Anyone in this conversation, or the admin, can approve or deny this.".to_owned(),
    };
    // A plan reads as the text it is; anything else, exactly as it would run.
    let what = if request.summary.is_empty() {
        view! {}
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
