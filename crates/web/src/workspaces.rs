//! Several workspaces: the switcher at the top of the sidebar (the workspace's picture and name, which open a menu of
//! one's workspaces, each with a dot when something there is unread, and "New workspace" for an admin), the dialog that
//! makes one, joining one with an invite while signed in, and the card in the settings that lists them.
//!
//! The page shows one workspace at a time: the one its address names (`?w=<slug>`), else the one this device showed
//! last, else the person's first (see `api::ws_path`). Opening another loads the page again, showing it.

use polybius_protocol::{AcceptInvite, InviteInfo, NewWorkspace, Role, WorkspaceEntry, access::Act, clean_workspace_slug};
use sycamore::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{tr, trf},
    menu::Choice,
    store::{Dialog, Store},
    ui::icon,
};

/// A role in a workspace, as the switcher says it.
fn role_name(role: Role) -> String {
    match role {
        Role::Head => tr("Head").into(),
        Role::Agent => tr("Agent").into(),
        Role::Lead | Role::Member => tr("Member").into(),
    }
}

/// What the switcher's menu offers: a workspace to open, or making a new one.
#[derive(Clone, PartialEq)]
enum Pick {
    Open(String),
    New,
}

/// The workspace's picture and name, at the top of the sidebar. With other workspaces to go to (or, for an admin, one to
/// make), they open the switcher's menu; else they only show.
pub fn switcher(store: Store) -> View {
    let name = create_selector(move || store.space.with(|s| s.name.clone()));
    let offers = create_selector(move || store.workspaces.with(Vec::len) > 1 || store.may(Act::CreateWorkspace));
    let unread_elsewhere = create_selector(move || {
        let here = api::workspace();
        store.workspaces.with(|all| all.iter().any(|w| w.unread && Some(&w.slug) != here.as_ref()))
    });
    let menu = create_signal(None::<web_sys::Element>);
    let open = move |e: web_sys::MouseEvent| {
        let Some(button) = e.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) else { return };
        menu.set(Some(button));
    };
    let list = move || {
        menu.get_clone().map_or_else(
            || view! {},
            |button| {
                let here = api::workspace();
                let mut lit = 0;
                let mut choices: Vec<Choice<Pick>> = store.workspaces.with_untracked(|all| {
                    all.iter()
                        .enumerate()
                        .map(|(i, w)| {
                            let current = Some(&w.slug) == here.as_ref();
                            if current {
                                lit = i;
                            }
                            let choice = Choice::new(Pick::Open(w.slug.clone()), w.name.clone())
                                .with_icon(if current { "check" } else { "buildings" })
                                .with_detail(role_name(w.role));
                            if w.unread && !current { choice.with_dot() } else { choice }
                        })
                        .collect()
                });
                if store.may_untracked(Act::CreateWorkspace) {
                    choices.push(Choice::new(Pick::New, tr("New workspace")).with_icon("add-circle"));
                }
                crate::menu::anchored(
                    button,
                    tr("Workspaces"),
                    choices,
                    lit,
                    move |pick| match pick {
                        Pick::Open(slug) if api::workspace().as_ref() != Some(&slug) => api::open_workspace(&slug),
                        Pick::Open(_) => {}
                        Pick::New => store.dialog.set(Some(Dialog::NewWorkspace)),
                    },
                    move || menu.set(None),
                )
            },
        )
    };
    // The same element as one's own at the sidebar's bottom (`chat::Sidebar`): a pill as tall, the picture in the same
    // place and of the same size, the name a step smaller than a title, so the connection's line under it has room.
    view! {
        (if offers.get() {
            view! {
                button(
                    r#type="button",
                    class="row-pill side-row has-action workspace-switch",
                    aria-haspopup="menu",
                    aria-expanded=move || menu.with(Option::is_some).to_string(),
                    aria-label=move || trf("{name}: switch workspace", &[("name", &name.get_clone())]),
                    title=tr("Switch workspace"),
                    on:click=open,
                ) {
                    span(class="relative inline-flex flex-none") {
                        (crate::ui::workspace_icon(store, "h-9 w-9", "h-5 w-5"))
                        (if unread_elsewhere.get() { view! { span(class="workspace-dot", aria-hidden="true") } } else { view! {} })
                    }
                    span(class="min-w-0 flex-1 leading-tight") {
                        span(class="flex min-w-0 items-center gap-1/2") {
                            span(class="workspace-name truncate") { (name.get_clone()) }
                            span(class="workspace-chevron") { (icon("alt-arrow-down", "h-3.5 w-3.5")) }
                        }
                        (crate::server::status_line(store))
                    }
                }
            }
        } else {
            view! {
                div(class="row-pill side-row has-action workspace-switch still") {
                    span(class="relative inline-flex flex-none") { (crate::ui::workspace_icon(store, "h-9 w-9", "h-5 w-5")) }
                    span(class="min-w-0 flex-1 leading-tight") {
                        h2(class="workspace-name truncate") { (name.get_clone()) }
                        (crate::server::status_line(store))
                    }
                }
            }
        })
        (list)
    }
}

/// How often the switcher's list (its dots) is asked again while the page shows, in milliseconds: the live connection is
/// the shown workspace's, so what is new in the others comes this way.
const FRESH_EVERY_MS: u32 = 60_000;

/// Asks the server for one's workspaces again now and then while the page shows and there are others, for the dots of
/// the switcher (started once, for the page's life).
pub fn keep_fresh(store: Store) {
    thread_local!(static STARTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    if STARTED.with(|started| started.replace(true)) {
        return;
    }
    gloo_timers::callback::Interval::new(FRESH_EVERY_MS, move || {
        let hidden = web_sys::window()
            .and_then(|w| w.document())
            .is_some_and(|d| d.visibility_state() == web_sys::VisibilityState::Hidden);
        if hidden || store.workspaces.with_untracked(Vec::len) < 2 {
            return;
        }
        spawn_local(async move {
            if let Ok(list) = api::get::<Vec<WorkspaceEntry>>("/api/workspaces").await {
                store.workspaces.set(list);
            }
        });
    })
    .forget();
}

/// A workspace's short name made from its name (lowercase letters, digits and hyphens), as a suggestion.
pub fn slug_from(name: &str) -> String {
    let mut slug = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            slug.push(c);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
        if slug.len() >= 32 {
            break;
        }
    }
    slug.trim_end_matches('-').to_owned()
}

/// The dialog that makes a workspace (an admin): its name, and its short name in addresses (made from the name until
/// changed). Made, it opens.
pub fn new_workspace(store: Store) -> View {
    let name = create_signal(String::new());
    let slug = create_signal(String::new());
    let slug_touched = create_signal(false);
    let busy = create_signal(false);
    create_effect(move || {
        let made = slug_from(&name.get_clone());
        if !slug_touched.get_untracked() {
            slug.set(made);
        }
    });
    let ready = move || !name.with(|n| n.trim().is_empty()) && slug.with(|s| clean_workspace_slug(s).is_ok());
    let create = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        if busy.get() || !ready() {
            return;
        }
        busy.set(true);
        let form = NewWorkspace { slug: slug.get_clone(), name: name.get_clone().trim().to_owned() };
        spawn_local(async move {
            match api::post::<WorkspaceEntry>("/api/workspaces", &form).await {
                Ok(made) => api::open_workspace(&made.slug),
                Err(e) => {
                    if busy.is_alive() {
                        busy.set(false);
                    }
                    store.fail(e);
                }
            }
        });
    };
    view! {
        form(class="space-y-2", on:submit=create) {
            p(class="text-sm text-muted") {
                (tr("A workspace has its own people, channels and agent. You are its head: invite people into it from its settings."))
            }
            label(class="block") {
                span(class="label") { (tr("Name")) }
                input(class="field", r#type="text", maxlength="64", autocomplete="off", bind:value=name)
            }
            label(class="block") {
                span(class="label") { (tr("Short name")) }
                input(class="field", r#type="text", maxlength="32", autocomplete="off", autocapitalize="off", "spellcheck"="false", bind:value=slug, on:input=move |_| slug_touched.set(true))
                p(class="hint") { (tr("In its address: 2 to 32 lowercase letters, digits and hyphens. It never changes.")) }
            }
            div(class="flex justify-end gap-1 pt-1/3") {
                button(r#type="button", class="btn", on:click=move |_| store.dialog.set(None)) { (tr("Cancel")) }
                button(r#type="submit", class="btn btn-primary", disabled=move || busy.get() || !ready()) {
                    (if busy.get() { tr("Creating…") } else { tr("Create the workspace") })
                }
            }
        }
    }
}

/// The invite in the address (`?invite=...`), if any.
pub fn invite_in_address() -> Option<String> {
    let search = web_sys::window()?.location().search().ok()?;
    web_sys::UrlSearchParams::new_with_str(&search).ok()?.get("invite").filter(|i| !i.is_empty())
}

/// Takes the invite out of the address (the workspace stays named).
fn forget_invite_in_address() {
    let Some(window) = web_sys::window() else { return };
    let Ok(href) = window.location().href() else { return };
    let Ok(url) = web_sys::Url::new(&href) else { return };
    url.search_params().delete("invite");
    if let Ok(history) = window.history() {
        let _ = history.replace_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some(&url.href()));
    }
}

/// Joins the workspace an invite is to, signed in, and opens it; answers whether it did.
pub async fn accept(invite: String) -> Result<(), api::ApiError> {
    let joined = api::post::<WorkspaceEntry>("/api/invites/accept", &AcceptInvite { invite }).await?;
    api::open_workspace(&joined.slug);
    Ok(())
}

/// Offers to join the workspace an invite in the address is to, when someone signed in opens its link (unless they are
/// in it already: then it is only taken out of the address).
pub fn offer_invite(store: Store) {
    let Some(token) = invite_in_address() else { return };
    spawn_local(async move {
        let Ok(info) = api::get::<InviteInfo>(&format!("/api/invites/{}", crate::markdown::encode(&token))).await else {
            forget_invite_in_address();
            return;
        };
        let member = store.workspaces.with_untracked(|all| all.iter().any(|w| w.slug == info.slug));
        if member || !info.valid {
            forget_invite_in_address();
            if member && api::workspace().as_ref() != Some(&info.slug) {
                api::open_workspace(&info.slug);
            }
            return;
        }
        store.invite.set(Some((token, info)));
        store.dialog.set(Some(Dialog::JoinWorkspace));
    });
}

/// The dialog that joins the workspace of the invite opened (see `offer_invite`).
pub fn join_workspace(store: Store) -> View {
    let busy = create_signal(false);
    let Some((token, info)) = store.invite.get_clone_untracked() else { return view! {} };
    let said = trf("You were invited into {name}. Join it?", &[("name", &info.name)]);
    let join = move |_| {
        if busy.get() {
            return;
        }
        busy.set(true);
        let token = token.clone();
        spawn_local(async move {
            if let Err(e) = accept(token).await {
                if busy.is_alive() {
                    busy.set(false);
                }
                forget_invite_in_address();
                store.dialog.set(None);
                store.fail(e);
            }
        });
    };
    let later = move |_| {
        forget_invite_in_address();
        store.dialog.set(None);
    };
    view! {
        div(class="space-y-2") {
            p(class="text-sm text-muted") { (said) }
            div(class="flex justify-end gap-1 pt-1/3") {
                button(r#type="button", class="btn", on:click=later) { (tr("Not now")) }
                button(r#type="button", class="btn btn-primary", disabled=move || busy.get(), on:click=join) {
                    (if busy.get() { tr("Joining…") } else { tr("Join") })
                }
            }
        }
    }
}

/// The settings' card of one's workspaces (an admin's, who makes them): each with one's role there, and "New
/// workspace".
pub fn workspaces_card(store: Store) -> View {
    let rows = move || {
        let here = api::workspace();
        store
            .workspaces
            .get_clone()
            .into_iter()
            .map(|w| {
                let current = Some(&w.slug) == here.as_ref();
                let slug = w.slug.clone();
                let role = role_name(w.role);
                view! {
                    div(class="flex items-center gap-1 py-1/3") {
                        span(class="min-w-0 flex-1") {
                            span(class="block truncate font-medium") { (w.name.clone()) }
                            span(class="block truncate text-sm text-muted") { (format!("{} · {role}", w.slug)) }
                        }
                        (if current {
                            view! { span(class="text-sm text-muted") { (tr("Shown")) } }
                        } else {
                            let slug = slug.clone();
                            view! {
                                button(r#type="button", class="btn btn-glass btn-small", on:click=move |_| api::open_workspace(&slug)) {
                                    (tr("Open"))
                                }
                            }
                        })
                    }
                }
            })
            .collect::<Vec<View>>()
    };
    let content = view! {
        div(class="divide-y divide-[var(--border)]") { (rows) }
        div(class="flex justify-end pt-1") {
            button(r#type="button", class="btn btn-glass", on:click=move |_| store.dialog.set(Some(Dialog::NewWorkspace))) {
                (icon("add-circle", "h-[18px] w-[18px]")) (tr("New workspace"))
            }
        }
    };
    crate::settings::card(
        tr("Workspaces"),
        tr("Each has its own people, channels and agent. Its heads invite people into it."),
        content,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_name_is_made_from_a_name() {
        assert_eq!(slug_from("Atlas Labs"), "atlas-labs");
        assert_eq!(slug_from("  Équipe 2 — R&D!  "), "quipe-2-r-d");
        assert_eq!(slug_from("---"), "");
        assert!(clean_workspace_slug(&slug_from("A team with a very long name indeed, longer than that")).is_ok());
    }
}
