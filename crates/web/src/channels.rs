//! Channels as projects: creating one (its display name, its icon, the people invited from the start), and its
//! settings, a dialog over the whole app: its display name, picture or icon and topic, who manages it, its people
//! (inviting, removing, leaving), its files, its data folder and its repository. Whoever manages it changes them (the
//! admin, and the members the admin lets); the others see them. The admin never leaves a channel, nor is removed from one: the admin
//! archives or deletes it instead (`archive.rs`). A channel keeps its slug, its fixed name, whatever its display name
//! becomes. A direct conversation opens from its party in the sidebar, or from the parties' + (`parties.rs`).

use polybius_protocol::{AddMember, Channel, ChannelKind, EditChannel, Event, Id, NewChannel, channel_display_name};
use sycamore::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    parties::{face, role_tag_of},
    settings::{picked_file, square_picture},
    store::{Dialog, Pane, Store},
    ui::{channel_badge, channel_face, dialog, icon},
};

/// Someone to choose (to invite, to talk with): a pill with their picture, names and role.
pub fn person_pill(
    store: Store,
    user_id: Id,
    chosen: impl Fn() -> bool + Copy + 'static,
    on_click: impl Fn() + 'static,
) -> View {
    let (name, username) = store.user(user_id).map_or((String::new(), String::new()), |u| (u.display_name, u.username));
    let tag = role_tag_of(store, user_id);
    view! {
        button(
            r#type="button",
            class=move || if chosen() { "menu-item bg-[var(--hover)]" } else { "menu-item" },
            aria-pressed=move || chosen().to_string(),
            on:click=move |_| on_click(),
        ) {
            (face(store, user_id, "h-8 w-8 text-[11px]"))
            span(class="min-w-0 flex-1 leading-tight") {
                span(class="flex min-w-0 items-center gap-1/2") {
                    span(class="truncate font-medium") { (name) }
                    (tag)
                }
                span(class="block truncate text-xs text-faint") { "@" (username) }
            }
            span(class=move || if chosen() { "text-accent" } else { "text-transparent" }) { (icon("check-circle", "h-5 w-5")) }
        }
    }
}

/// What is wrong with a display name being written, as the server would say it (nothing while it is empty: the button
/// waits for a name).
fn name_problem(name: Signal<String>) -> ReadSignal<Option<&'static str>> {
    create_selector(move || name.with(|n| if n.trim().is_empty() { None } else { channel_display_name(n).err() }))
}

/// The channel's name, topic and icon fields, shared by the creation and the settings: `face` draws its picture or
/// icon, `under_name` says more under the name. The name is checked as it is written.
fn identity_fields(
    name: Signal<String>,
    topic: Signal<String>,
    chosen_icon: Signal<Option<String>>,
    picking: Signal<bool>,
    locked: bool,
    face: impl Fn() -> View + 'static,
    under_name: View,
) -> View {
    let problem = name_problem(name);
    view! {
        div(class="flex items-start gap-1") {
            // The picture sits beside the name's field, centred on it: an unseen copy of the field's label above it
            // takes the label's height (the picture is as tall as the field).
            div(class="flex flex-none flex-col") {
                span(class="label invisible w-0 overflow-hidden whitespace-nowrap px-0", aria-hidden="true") { "Name" }
                button(
                    r#type="button",
                    class="rounded-full transition-transform hover:scale-105 disabled:hover:scale-100",
                    disabled=locked,
                    aria-label="Choose the icon",
                    title="Choose the icon",
                    on:click=move |_| picking.set(!picking.get()),
                ) { (face()) }
            }
            div(class="min-w-0 flex-1 space-y-1") {
                label(class="block") {
                    span(class="label") { "Name" }
                    input(
                        class="field",
                        placeholder="Website redesign",
                        maxlength="64",
                        disabled=locked,
                        aria-invalid=move || problem.get().is_some().to_string(),
                        bind:value=name,
                    )
                    (match problem.get() {
                        Some(problem) => view! { p(class="hint text-record", aria-live="polite") { (problem) } },
                        None => view! {},
                    })
                    (under_name)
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
        if busy.get() || name.with(|n| channel_display_name(n).is_err()) {
            return;
        }
        busy.set(true);
        let form = NewChannel {
            display_name: name.get_clone(),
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
    // (Only when the workspace has an agent, by its own handle and name.)
    let agent_hint = match store.agent() {
        Some(agent) => {
            let said = format!("Mentioning @{} in the channel also brings {} in.", agent.username, agent.display_name);
            view! { p(class="hint") { (said) } }
        }
        None => view! {},
    };
    view! {
        form(class="space-y-2", on:submit=create) {
            p(class="text-sm text-muted") {
                "A channel is a project: only the people in it see it, its messages and its files. The admin, and those the admin lets manage it, invite others."
            }
            (identity_fields(
                name,
                topic,
                chosen_icon,
                picking,
                false,
                move || channel_badge(chosen_icon.get_clone(), "h-11 w-11", "h-5 w-5"),
                view! { p(class="hint") { "Letters, digits, spaces, hyphens, underscores and dots." } },
            ))
            div {
                span(class="label") { "People" }
                div(class="space-y-1/5") { (others) }
                (agent_hint)
            }
            div(class="flex justify-end gap-1 pt-1/3") {
                button(r#type="button", class="btn", on:click=move |_| store.dialog.set(None)) { "Cancel" }
                button(r#type="submit", class="btn btn-primary", disabled=move || busy.get() || name.with(|n| channel_display_name(n).is_err())) {
                    (if busy.get() { "Creating…" } else { "Create the channel" })
                }
            }
        }
    }
}

/// The channel's picture, in its settings: uploaded (made square, as a profile picture is), changed or removed.
fn picture_buttons(store: Store, id: Id, has_picture: ReadSignal<bool>) -> View {
    let picker = create_node_ref();
    let uploading = create_signal(false);
    let on_picture = move |e: web_sys::Event| {
        let Some(file) = picked_file(&e) else { return };
        uploading.set(true);
        spawn_local(async move {
            let picture = square_picture(&file).await;
            match api::send_blob::<Channel>("PUT", &format!("/api/channels/{id}/picture"), &picture).await {
                Ok(channel) => store.apply(Event::ChannelUpdated(channel)),
                Err(e) => store.fail(e),
            }
            if uploading.is_alive() {
                uploading.set(false);
            }
        });
    };
    let remove = move |_| {
        spawn_local(async move {
            match api::delete::<Channel>(&format!("/api/channels/{id}/picture")).await {
                Ok(channel) => store.apply(Event::ChannelUpdated(channel)),
                Err(e) => store.fail(e),
            }
        });
    };
    view! {
        div(class="flex flex-wrap gap-1 pt-1/2") {
            input(r#ref=picker, r#type="file", accept="image/png,image/jpeg,image/gif,image/webp,image/*", class="hidden", on:change=on_picture)
            button(r#type="button", class="btn btn-small btn-glass", disabled=move || uploading.get(), on:click=move |_| {
                if let Some(input) = picker.try_get().and_then(|n| n.dyn_into::<web_sys::HtmlElement>().ok()) { input.click(); }
            }) {
                (icon("camera-add", "h-4 w-4"))
                (if uploading.get() { "Uploading…" } else if has_picture.get() { "Change the picture" } else { "Upload a picture" })
            }
            (if has_picture.get() {
                view! { button(r#type="button", class="btn btn-small btn-danger", on:click=remove) { "Remove the picture" } }
            } else {
                view! {}
            })
        }
    }
}

/// Lets a member manage the channel, or no longer (the admin only).
fn set_manager(store: Store, id: Id, user_id: Id, manages: bool) {
    spawn_local(async move {
        let path = format!("/api/channels/{id}/managers/{user_id}");
        let done = if manages { api::put::<Channel>(&path, &()).await } else { api::delete::<Channel>(&path).await };
        match done {
            Ok(channel) => store.apply(Event::ChannelUpdated(channel)),
            Err(e) => store.fail(e),
        }
    });
}

/// Who manages the channel, besides the admin (the admin only): each person in it, with an On and Off switch.
fn managers_section(store: Store, id: Id) -> View {
    let people = create_selector(move || {
        let Some(channel) = store.channel(id) else { return Vec::new() };
        store.users.with(|all| {
            all.iter().filter(|u| channel.members.contains(&u.id) && !u.is_agent && !u.is_admin).map(|u| u.id).collect()
        })
    });
    view! {
        div {
            span(class="label") { "Who manages it" }
            p(class="hint mt-0 mb-1") { "Besides you, those you let change its name, picture, icon and topic, and invite and remove people." }
            (if people.with(Vec::is_empty) {
                view! { p(class="px-1 py-1 text-sm text-faint") { "No one else is in this channel yet." } }
            } else {
                view! {}
            })
            ul(class="divide-y divide-border text-sm") {
                Keyed(
                    list=people,
                    view=move |user| {
                        let on = create_selector(move || store.channel(id).is_some_and(|c| c.managers.contains(&user)));
                        let name = store.user(user).map(|u| u.display_name).unwrap_or_default();
                        let label = format!("{name} manages the channel");
                        let switch = crate::ui::switch(move || on.get(), move |manages| set_manager(store, id, user, manages), label);
                        view! {
                            li(class="flex items-center gap-1 py-1/2") {
                                (face(store, user, "h-8 w-8 text-[11px]"))
                                span(class="min-w-0 flex-1 truncate") { (name) }
                                (switch)
                            }
                        }
                    },
                    key=|id| *id,
                )
            }
        }
    }
}

/// Where the channel sits among the channels, for everyone (the admin only): a place up or down, from the keyboard as
/// well, as dragging it in the sidebar does (`public/ui/reorder.js`).
fn place_in_list(store: Store, id: Id) -> View {
    let place = create_selector(move || {
        let ids = store.channel_ids();
        ids.iter().position(|c| *c == id).map(|i| (i, ids.len()))
    });
    let move_by = move |up: bool| {
        let mut ids = store.channel_ids();
        let Some(i) = ids.iter().position(|c| *c == id) else { return };
        let j = if up { i.checked_sub(1) } else { Some(i + 1).filter(|j| *j < ids.len()) };
        if let Some(j) = j {
            ids.swap(i, j);
            store.reorder_channels(ids);
        }
    };
    let first = move || place.get().is_none_or(|(i, _)| i == 0);
    let last = move || place.get().is_none_or(|(i, n)| i + 1 == n);
    view! {
        div(class="space-y-1") {
            span(class="label mb-0") { "Place in the sidebar" }
            div(class="flex items-center gap-1 rounded bg-[var(--hover)] p-1 pl-2") {
                span(class="channel-badge h-9 w-9") { (icon("sort-vertical", "h-[18px] w-[18px]")) }
                div(class="min-w-0 flex-1") {
                    p(class="text-sm font-medium", aria-live="polite") {
                        (move || place.get().map(|(i, n)| format!("{} of {n}", i + 1)).unwrap_or_default())
                    }
                    p(class="text-xs text-muted") { "Everyone sees their channels in this order. You can also drag it in the sidebar." }
                }
                button(r#type="button", class="btn btn-icon btn-small btn-glass", aria-label="Move up", title="Move up", disabled=first, on:click=move |_| move_by(true)) {
                    (icon("alt-arrow-up", "h-4 w-4"))
                }
                button(r#type="button", class="btn btn-icon btn-small btn-glass", aria-label="Move down", title="Move down", disabled=last, on:click=move |_| move_by(false)) {
                    (icon("alt-arrow-down", "h-4 w-4"))
                }
            }
        }
    }
}

/// A channel's settings: its display name, picture or icon and topic, who manages it, its folder, its people, and for
/// the admin its place among the channels. Whoever manages it changes them; the others see them.
fn channel_settings(store: Store, id: Id) -> View {
    let Some(channel) = store.channel(id).filter(|c| c.kind == ChannelKind::Channel) else {
        return view! { p(class="text-sm text-muted") { "This channel is gone." } };
    };
    let name = create_signal(channel.shown_name().to_owned());
    let topic = create_signal(channel.topic.clone());
    let chosen_icon = create_signal(channel.icon.clone());
    let picking = create_signal(false);
    let inviting = create_signal(false);
    let importing = create_signal(false);
    let saved = create_selector(move || store.channel(id).map(|c| (c.shown_name().to_owned(), c.topic, c.icon)));
    let picture = create_selector(move || store.channel(id).and_then(|c| c.picture));
    let has_picture = create_selector(move || picture.get().is_some());
    let icon_changed = move || saved.with(|s| s.as_ref().is_some_and(|(_, _, i)| chosen_icon.with(|x| x != i)));
    let changed = move || {
        saved.with(|s| s.as_ref().is_some_and(|(n, t, _)| name.with(|x| x != n) || topic.with(|x| x != t))) || icon_changed()
    };
    let members = create_selector(move || store.channel(id).map(|c| c.members).unwrap_or_default());
    let managers = create_selector(move || store.channel(id).map(|c| c.managers).unwrap_or_default());
    let me = store.me_id();
    let is_admin = store.is_admin();
    // Whoever manages it changes it, and who is in it; its creator may remove people too.
    let may_manage = store.me.with_untracked(|m| m.as_ref().is_some_and(|m| channel.manageable_by(m)));
    let may_remove = may_manage || channel.created_by == me;
    let creator = channel.created_by;
    let slug = channel.name.clone();

    let save = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        if name.with(|n| channel_display_name(n).is_err()) {
            return;
        }
        // (An icon is sent only when chosen anew: it takes the picture's place.)
        let form = EditChannel {
            display_name: Some(name.get_clone()),
            topic: Some(topic.get_clone()),
            icon: icon_changed().then(|| chosen_icon.get_clone().unwrap_or_default()),
        };
        spawn_local(async move {
            match api::patch::<Channel>(&format!("/api/channels/{id}"), &form).await {
                Ok(channel) => {
                    if name.is_alive() {
                        name.set(channel.shown_name().to_owned());
                    }
                    store.apply(Event::ChannelUpdated(channel));
                }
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
    // Its picture, unless an icon was just chosen to take its place.
    let shown_face = move || match picture.get().filter(|_| !icon_changed()) {
        Some(version) => channel_face(id, Some(version), None, "h-11 w-11", "h-5 w-5"),
        None => channel_badge(chosen_icon.get_clone(), "h-11 w-11", "h-5 w-5"),
    };
    let under_name = view! {
        p(class="hint") { "Its fixed name, which never changes, is " span(class="font-mono") { "#" (slug) } "." }
        (if may_manage { picture_buttons(store, id, has_picture) } else { view! {} })
    };
    let identity = identity_fields(name, topic, chosen_icon, picking, !may_manage, shown_face, under_name);

    view! {
        div(class="space-y-2") {
            (if may_manage { view! {} } else {
                view! { p(class="hint mt-0") { "Only the admin, and those the admin lets manage this channel, change it and invite people into it." } }
            })
            form(class="space-y-2", on:submit=save) {
                (identity)
                (if changed() {
                    view! {
                        div(class="flex justify-end gap-1") {
                            button(r#type="button", class="btn", on:click=move |_| {
                                if let Some((n, t, i)) = saved.get_clone() { name.set(n); topic.set(t); chosen_icon.set(i); }
                            }) { "Undo" }
                            button(r#type="submit", class="btn btn-primary", disabled=move || name.with(|n| channel_display_name(n).is_err())) { "Save" }
                        }
                    }
                } else {
                    view! {}
                })
            }
            (if is_admin { managers_section(store, id) } else { view! {} })
            div(class="flex items-center gap-1 rounded bg-[var(--hover)] p-1 pl-2") {
                span(class="channel-badge h-9 w-9") { (icon("folder-with-files", "h-[18px] w-[18px]")) }
                div(class="min-w-0 flex-1") {
                    p(class="text-sm font-medium") { "Files" }
                    p(class="text-xs text-muted") { "Notes, canvases, pages, PDFs and code, kept in this channel's repository." }
                }
                button(r#type="button", class="btn btn-small btn-glass", on:click=move |_| { store.pane.set(Pane::Folder); store.dialog.set(None); }) { "Open" }
            }
            (crate::data_folder::settings_row(store, id))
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
                    (if may_manage {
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
                            let (display, username) = store.user(user).map_or((String::new(), String::new()), |u| (u.display_name, u.username));
                            let note = move || {
                                let manages = managers.with(|m| m.contains(&user));
                                match (user == creator, manages) {
                                    (true, true) => " · created it · manages it",
                                    (true, false) => " · created it",
                                    (false, true) => " · manages it",
                                    (false, false) => "",
                                }
                            };
                            let picture = face(store, user, "h-8 w-8 text-[11px]");
                            let tag = role_tag_of(store, user);
                            // (The admin never leaves, nor is removed.)
                            let stays = store.user(user).is_some_and(|u| u.is_admin);
                            view! {
                                div(class="menu-item") {
                                    (picture)
                                    span(class="min-w-0 flex-1 leading-tight") {
                                        span(class="flex min-w-0 items-center gap-1/2") {
                                            span(class="truncate font-medium") { (display) (if user == me { " (you)" } else { "" }) }
                                            (tag)
                                        }
                                        span(class="block truncate text-xs text-faint") { "@" (username) (note) }
                                    }
                                    (if stays {
                                        view! {}
                                    } else if user == me {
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
            (if is_admin { place_in_list(store, id) } else { view! {} })
            (if is_admin { crate::archive::channel_actions(store, id) } else { view! {} })
        }
    }
}

/// The dialog open over the app, if any.
#[component]
pub fn Dialogs() -> View {
    let store = use_context::<Store>();
    // A dialog closed stays a moment, going as it came.
    let (shown, leaving) = crate::ui::linger(move || store.dialog.get(), crate::ui::LEAVING_MS);
    let which = create_selector(move || shown.get());
    let close = move || store.dialog.set(None);
    view! {
        div(class=move || if leaving.get() { "contents leaving" } else { "contents" }) {
        (match which.get() {
            None => view! {},
            Some(kind) => untrack(|| match kind {
                Dialog::NewChannel => dialog(close, "New channel", false, new_channel(store)),
                Dialog::NewDirect => dialog(close, "New conversation", false, crate::parties::new_conversation(store)),
                Dialog::Channel(id) => {
                    let manages = store.channel(id).is_some_and(|c| store.me.with(|me| me.as_ref().is_some_and(|me| c.manageable_by(me))));
                    dialog(close, if manages { "Channel settings" } else { "Channel" }, false, channel_settings(store, id))
                }
                Dialog::EntryIcon(id) => dialog(close, "Icon", false, crate::notes::entry_icon(store, id)),
                Dialog::Profile(id) => dialog(close, "Profile", true, crate::profile::party_profile(store, id)),
            }),
        })
        }
    }
}
