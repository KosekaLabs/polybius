//! Channels as projects: creating one (its name written freely, its icon, the people invited from the start), its
//! details (renaming it, its topic and icon, its people: inviting, removing, leaving, and adding its project folder or
//! its repository),
//! starting a direct conversation, and the icon picker over the whole Solar set.

use polybius_protocol::{AddMember, Channel, ChannelKind, EditChannel, Event, Id, NewChannel, NewDirect};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    store::{Dialog, Pane, Store},
    ui::{avatar, channel_badge, dialog, icon, input_value},
};

/// Someone to choose (to invite, to talk with): a pill with their picture and names.
fn person_pill(store: Store, user_id: Id, chosen: impl Fn() -> bool + Copy + 'static, on_click: impl Fn() + 'static) -> View {
    let (name, username, agent) =
        store.user(user_id).map_or((String::new(), String::new(), false), |u| (u.display_name, u.username, u.is_agent));
    view! {
        button(
            r#type="button",
            class=move || if chosen() { "menu-item bg-[var(--hover)]" } else { "menu-item" },
            aria-pressed=move || chosen().to_string(),
            on:click=move |_| on_click(),
        ) {
            (avatar(store, user_id, "h-8 w-8 text-[11px]"))
            span(class="min-w-0 flex-1 leading-tight") {
                span(class="block truncate font-medium") { (name) (if agent { " · agent" } else { "" }) }
                span(class="block truncate text-xs text-faint") { "@" (username) }
            }
            span(class=move || if chosen() { "text-accent" } else { "text-transparent" }) { (icon("check-circle", "h-5 w-5")) }
        }
    }
}

/// The channel's name, topic and icon fields, shared by the creation and the details.
fn identity_fields(
    name: Signal<String>,
    topic: Signal<String>,
    chosen_icon: Signal<Option<String>>,
    picking: Signal<bool>,
    locked: bool,
) -> View {
    view! {
        div(class="flex items-start gap-1") {
            button(
                r#type="button",
                class="mt-2 rounded-full transition-transform hover:scale-105 disabled:hover:scale-100",
                disabled=locked,
                aria-label="Choose the icon",
                title="Choose the icon",
                on:click=move |_| picking.set(!picking.get()),
            ) { (channel_badge(chosen_icon.get_clone(), "h-11 w-11", "h-5 w-5")) }
            div(class="min-w-0 flex-1 space-y-1") {
                label(class="block") {
                    span(class="label") { "Name" }
                    input(class="field", placeholder="Website redesign", maxlength="80", disabled=locked, bind:value=name)
                }
                label(class="block") {
                    span(class="label") { "Topic" }
                    input(class="field", placeholder="What this channel is for", maxlength="250", disabled=locked, bind:value=topic)
                }
            }
        }
        (if picking.get() {
            view! {
                div(class="mt-2 rounded bg-[var(--hover)] p-1") {
                    // Suggested from the channel's name, as it is when the picker opens.
                    (crate::icons::icon_picker(chosen_icon, true, name.get_clone_untracked()))
                    div(class="flex justify-end pt-1") {
                        button(r#type="button", class="btn btn-small", on:click=move |_| { chosen_icon.set(None); picking.set(false); }) { "No icon" }
                        button(r#type="button", class="btn btn-small btn-glass", on:click=move |_| picking.set(false)) { "Done" }
                    }
                }
            }
        } else {
            view! {}
        })
    }
}

/// Creating a channel.
fn new_channel(store: Store) -> View {
    let name = create_signal(String::new());
    let topic = create_signal(String::new());
    let chosen_icon = create_signal(Some("linear/chat-round-dots".to_owned()));
    let picking = create_signal(false);
    let invited = create_signal(Vec::<Id>::new());
    let busy = create_signal(false);
    let me = store.me_id();
    let others: Vec<View> = store
        .users
        .with_untracked(|us| us.iter().filter(|u| u.id != me).map(|u| u.id).collect::<Vec<_>>())
        .into_iter()
        .map(|id| {
            person_pill(
                store,
                id,
                move || invited.with(|v| v.contains(&id)),
                move || {
                    invited.update(|v| {
                        if let Some(i) = v.iter().position(|x| *x == id) {
                            v.remove(i);
                        } else {
                            v.push(id);
                        }
                    });
                },
            )
        })
        .collect();
    let create = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        if busy.get() || name.with(|n| n.trim().is_empty()) {
            return;
        }
        busy.set(true);
        let form = NewChannel {
            name: name.get_clone(),
            topic: topic.get_clone(),
            icon: chosen_icon.get_clone(),
            members: invited.get_clone(),
        };
        spawn_local(async move {
            match api::post::<Channel>("/api/channels", &form).await {
                Ok(channel) => {
                    store.apply(Event::ChannelUpdated(channel.clone()));
                    store.open(channel.id);
                    store.dialog.set(None);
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
    view! {
        form(class="space-y-2", on:submit=create) {
            p(class="text-sm text-muted") {
                "A channel is a project: only the people in it see it, its messages and its files. Anyone in it can invite others."
            }
            (identity_fields(name, topic, chosen_icon, picking, false))
            div {
                span(class="label") { "People" }
                div(class="space-y-1/5") { (others) }
                p(class="hint") { "Mentioning @claude in the channel also brings Claude in." }
            }
            div(class="flex justify-end gap-1 pt-1/3") {
                button(r#type="button", class="btn", on:click=move |_| store.dialog.set(None)) { "Cancel" }
                button(r#type="submit", class="btn btn-primary", disabled=move || busy.get() || name.with(|n| n.trim().is_empty())) {
                    (if busy.get() { "Creating…" } else { "Create the channel" })
                }
            }
        }
    }
}

/// Starting a direct conversation (with oneself: notes to self).
fn new_direct(store: Store) -> View {
    let query = create_signal(String::new());
    let me = store.me_id();
    let people = create_memo(move || {
        let q = query.with(|q| q.trim().to_lowercase());
        store.users.with(|us| {
            let mut list: Vec<(u8, String, Id)> = us
                .iter()
                .filter(|u| q.is_empty() || u.display_name.to_lowercase().contains(&q) || u.username.contains(&q))
                .map(|u| (if u.id == me { 2 } else { u8::from(!u.is_agent) }, u.display_name.to_lowercase(), u.id))
                .collect();
            list.sort();
            list.into_iter().map(|(_, _, id)| id).collect::<Vec<_>>()
        })
    });
    let start = move |user_id: Id| {
        spawn_local(async move {
            match api::post::<Channel>("/api/directs", &NewDirect { user_id }).await {
                Ok(channel) => {
                    store.apply(Event::ChannelUpdated(channel.clone()));
                    store.open(channel.id);
                    store.dialog.set(None);
                }
                Err(e) => store.fail(e),
            }
        });
    };
    view! {
        div(class="space-y-1") {
            input(class="field", placeholder="Search people", autocomplete="off", on:input=move |e: web_sys::Event| query.set(input_value(&e)))
            div(class="space-y-1/5") {
                Keyed(
                    list=people,
                    view=move |id| person_pill(store, id, || false, move || start(id)),
                    key=|id| *id,
                )
            }
        }
    }
}

/// A channel's details: its name, topic and icon, its folder, its people.
fn channel_details(store: Store, id: Id) -> View {
    let Some(channel) = store.channel(id).filter(|c| c.kind == ChannelKind::Channel) else {
        return view! { p(class="text-sm text-muted") { "This channel is gone." } };
    };
    let name = create_signal(channel.name.clone());
    let topic = create_signal(channel.topic.clone());
    let chosen_icon = create_signal(channel.icon.clone());
    let picking = create_signal(false);
    let inviting = create_signal(false);
    let importing = create_signal(false);
    let saved = create_selector(move || store.channel(id).map(|c| (c.name, c.topic, c.icon)));
    let changed = move || {
        saved.with(|s| {
            s.as_ref().is_some_and(|(n, t, i)| name.with(|x| x != n) || topic.with(|x| x != t) || chosen_icon.with(|x| x != i))
        })
    };
    let members = create_selector(move || store.channel(id).map(|c| c.members).unwrap_or_default());
    let me = store.me_id();
    let may_remove = store.is_admin() || channel.created_by == me;
    // Every newcomer joins the space's first channel: what it is, only an admin changes.
    // What a channel is called and shows, and who is in it, is an admin's to change.
    let may_edit = store.is_admin();
    let creator = channel.created_by;

    let save = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        let form = EditChannel {
            name: Some(name.get_clone()),
            topic: Some(topic.get_clone()),
            icon: Some(chosen_icon.get_clone().unwrap_or_default()),
        };
        spawn_local(async move {
            match api::patch::<Channel>(&format!("/api/channels/{id}"), &form).await {
                Ok(channel) => store.apply(Event::ChannelUpdated(channel)),
                Err(e) => store.fail(e),
            }
        });
    };
    let invite = move |user_id: Id| {
        spawn_local(async move {
            match api::post::<Channel>(&format!("/api/channels/{id}/members"), &AddMember { user_id }).await {
                Ok(channel) => store.apply(Event::ChannelUpdated(channel)),
                Err(e) => store.fail(e),
            }
        });
    };
    let remove = move |user_id: Id| {
        let leaving = user_id == me;
        let question = if leaving {
            "Leave this channel? You will need someone in it to invite you back."
        } else {
            "Remove this person from the channel?"
        };
        let confirmed = web_sys::window().and_then(|w| w.confirm_with_message(question).ok()).unwrap_or(false);
        if !confirmed {
            return;
        }
        spawn_local(async move {
            match api::delete::<()>(&format!("/api/channels/{id}/members/{user_id}")).await {
                Ok(()) if leaving => store.apply(Event::ChannelLeft { channel_id: id }),
                Ok(()) => {}
                Err(e) => store.fail(e),
            }
        });
    };
    let outsiders = create_memo(move || {
        let inside = members.get_clone();
        store.users.with(|us| us.iter().filter(|u| !inside.contains(&u.id)).map(|u| u.id).collect::<Vec<_>>())
    });

    view! {
        div(class="space-y-2") {
            (if may_edit { view! {} } else {
                view! { p(class="hint mt-0") { "Only the admin changes a channel's name, topic and icon, and invites people into it." } }
            })
            form(class="space-y-2", on:submit=save) {
                (identity_fields(name, topic, chosen_icon, picking, !may_edit))
                (if changed() {
                    view! {
                        div(class="flex justify-end gap-1") {
                            button(r#type="button", class="btn", on:click=move |_| {
                                if let Some((n, t, i)) = saved.get_clone() { name.set(n); topic.set(t); chosen_icon.set(i); }
                            }) { "Undo" }
                            button(r#type="submit", class="btn btn-primary") { "Save" }
                        }
                    }
                } else {
                    view! {}
                })
            }
            div(class="flex items-center gap-1 rounded bg-[var(--hover)] p-1 pl-2") {
                span(class="channel-badge h-9 w-9") { (icon("folder-with-files", "h-[18px] w-[18px]")) }
                div(class="min-w-0 flex-1") {
                    p(class="text-sm font-medium") { "Files" }
                    p(class="text-xs text-muted") { "Notes, whiteboards, PDFs and code, kept in this channel's repository." }
                }
                button(r#type="button", class="btn btn-small btn-glass", on:click=move |_| { store.pane.set(Pane::Folder); store.dialog.set(None); }) { "Open" }
            }
            (if importing.get() {
                untrack(|| crate::code::import_form(store, id, None))
            } else {
                view! {
                    button(r#type="button", class="btn btn-small w-fit", on:click=move |_| importing.set(true)) {
                        (icon("import", "h-4 w-4")) "Bring in a project from GitHub or elsewhere"
                    }
                }
            })
            div {
                div(class="flex items-center justify-between pb-1/2") {
                    span(class="label mb-0") { (move || format!("People · {}", members.with(Vec::len))) }
                    (if may_edit {
                        view! {
                            button(r#type="button", class="btn btn-small btn-glass", on:click=move |_| inviting.set(!inviting.get())) {
                                (icon("user-plus-rounded", "h-4 w-4")) (if inviting.get() { "Done" } else { "Invite" })
                            }
                        }
                    } else {
                        view! {}
                    })
                }
                (if inviting.get() {
                    view! {
                        div(class="mb-1 rounded bg-[var(--hover)] p-1/2") {
                            (if outsiders.with(Vec::is_empty) {
                                view! { p(class="px-1 py-1 text-sm text-faint") { "Everyone in the workspace is here." } }
                            } else {
                                view! {
                                    Keyed(
                                        list=outsiders,
                                        view=move |user| person_pill(store, user, || false, move || invite(user)),
                                        key=|id| *id,
                                    )
                                }
                            })
                        }
                    }
                } else {
                    view! {}
                })
                div(class="space-y-1/5") {
                    Keyed(
                        list=members,
                        view=move |user| {
                            let (display, username, agent) = store.user(user).map_or((String::new(), String::new(), false), |u| (u.display_name, u.username, u.is_agent));
                            let note = if user == creator { " · created it" } else if agent { " · agent" } else { "" };
                            view! {
                                div(class="menu-item") {
                                    (avatar(store, user, "h-8 w-8 text-[11px]"))
                                    span(class="min-w-0 flex-1 leading-tight") {
                                        span(class="block truncate font-medium") { (display) (if user == me { " (you)" } else { "" }) }
                                        span(class="block truncate text-xs text-faint") { "@" (username) (note) }
                                    }
                                    (if user == me {
                                        view! { button(r#type="button", class="btn btn-small btn-danger", on:click=move |_| remove(user)) { "Leave" } }
                                    } else if may_remove {
                                        view! {
                                            button(r#type="button", class="btn btn-icon btn-small btn-danger", aria-label="Remove from the channel", title="Remove from the channel", on:click=move |_| remove(user)) {
                                                (icon("close-circle", "h-4 w-4"))
                                            }
                                        }
                                    } else {
                                        view! {}
                                    })
                                }
                            }
                        },
                        key=|id| *id,
                    )
                }
            }
        }
    }
}

/// The dialog open over the app, if any.
#[component]
pub fn Dialogs() -> View {
    let store = use_context::<Store>();
    let which = create_selector(move || store.dialog.get());
    let close = move || store.dialog.set(None);
    view! {
        (match which.get() {
            None => view! {},
            Some(kind) => untrack(|| match kind {
                Dialog::NewChannel => dialog(close, "New channel", false, new_channel(store)),
                Dialog::NewDirect => dialog(close, "New conversation", false, new_direct(store)),
                Dialog::Channel(id) => dialog(close, "Channel", false, channel_details(store, id)),
                Dialog::EntryIcon(id) => dialog(close, "Icon", false, crate::notes::entry_icon(store, id)),
            }),
        })
    }
}
