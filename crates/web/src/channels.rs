//! Channels as projects: creating one (its display name, its icon, the people invited from the start), and its
//! settings, a dialog over the whole app: its display name, picture or icon and topic, who leads it, its people
//! (inviting, removing, leaving), its files, its data folder and its repository. Its leads and the workspace's heads
//! change them (`access`); the others see them. A channel keeps one lead at least, who leaves only once someone else
//! leads it (or archives it, `archive.rs`), and only a head takes a head out. A channel's slug follows its display name
//! (the server moves everything that goes by it). A direct conversation opens from its party in the sidebar, or from the parties'
//! + (`parties.rs`).

use polybius_protocol::{
    AddMember, Channel, ChannelKind, EditChannel, Event, Id, NewChannel, Role, Versioning, access::Act,
    channel_display_name,
};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{tr, trf},
    parties::{face, role_tag_in, role_tag_of},
    settings::{picked_file, square_picture},
    store::{Dialog, Pane, Store},
    ui::{Segment, channel_badge, channel_face, dialog, icon, segmented},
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
/// waits for a name), in the language shown.
fn name_problem(name: Signal<String>) -> ReadSignal<Option<&'static str>> {
    create_selector(move || {
        name.with(|n| if n.trim().is_empty() { None } else { channel_display_name(n).err().map(name_problem_words) })
    })
}

/// A problem the protocol's check finds with a channel's name (`channel_display_name`, in English, which the server
/// says too), in the language shown; one this page does not know, as the check says it.
fn name_problem_words(problem: &'static str) -> &'static str {
    match problem {
        "A channel needs a name." => tr("A channel needs a name."),
        "A channel's name is at most 64 characters." => tr("A channel's name is at most 64 characters."),
        "A channel's name holds only letters, digits, spaces, hyphens, underscores and dots." => {
            tr("A channel's name holds only letters, digits, spaces, hyphens, underscores and dots.")
        }
        "A channel's name starts and ends with a letter or a digit." => {
            tr("A channel's name starts and ends with a letter or a digit.")
        }
        other => other,
    }
}

/// The channel's name, topic and icon fields, shared by the creation and the settings, laid out as every picture
/// beside its names (`.identity`): `face` is its picture or icon on the left (a button), the name over the topic on
/// its right. The name is checked as it is written, what is wrong said on its label's line (nothing moves).
fn identity_fields(
    name: Signal<String>,
    topic: Signal<String>,
    chosen_icon: Signal<Option<String>>,
    picking: Signal<bool>,
    locked: bool,
    face: View,
) -> View {
    let problem = name_problem(name);
    view! {
        div(class="identity") {
            (face)
            div(class="identity-fields") {
                label(class="block", title=tr("Letters, digits, spaces, hyphens, underscores and dots.")) {
                    span(class="label flex justify-between gap-1") {
                        span { (tr("Name")) }
                        (match problem.get() {
                            Some(problem) => view! { span(class="truncate font-normal text-record", aria-live="polite") { (problem) } },
                            None => view! {},
                        })
                    }
                    input(
                        class="field",
                        placeholder=tr("Website redesign"),
                        maxlength="64",
                        disabled=locked,
                        aria-invalid=move || problem.get().is_some().to_string(),
                        bind:value=name,
                    )
                }
                label(class="block") {
                    span(class="label") { (tr("Topic")) }
                    input(class="field", placeholder=tr("What this channel is for…"), maxlength="250", disabled=locked, bind:value=topic)
                }
            }
        }
        (if picking.get() {
            view! {
                div(class="mt-2 rounded bg-[var(--hover)] p-1") {
                    // Suggested from the channel's name, as it is when the picker opens.
                    (crate::icons::icon_picker(chosen_icon, true, name.get_clone_untracked()))
                    div(class="flex justify-end pt-1") {
                        button(r#type="button", class="btn btn-small", on:click=move |_| { chosen_icon.set(None); picking.set(false); }) { (tr("No icon")) }
                        button(r#type="button", class="btn btn-small btn-glass", on:click=move |_| picking.set(false)) { (tr("Done")) }
                    }
                }
            }
        } else {
            view! {}
        })
    }
}

/// How a channel's repository is versioned: Phased Versioning (the default) or Semantic Versioning.
fn versioning_field(chosen: impl Fn() -> Option<Versioning> + 'static, pick: impl Fn(Versioning) + 'static) -> View {
    let segments = vec![
        Segment::new(Versioning::Phased, tr("Phased Versioning")),
        Segment::new(Versioning::Semantic, tr("Semantic Versioning")),
    ];
    let control = segmented(segments, chosen, pick, "glass-chip", tr("Versioning"));
    view! {
        div {
            span(class="label") { (tr("Versioning")) }
            (control)
            p(class="hint") { (tr("How its repository's versions are written: its agents cut releases by these rules (vN-phase.i, or vX.Y.Z).")) }
        }
    }
}

/// Creating a channel.
fn new_channel(store: Store) -> View {
    let name = create_signal(String::new());
    let topic = create_signal(String::new());
    let chosen_icon = create_signal(None::<String>); // a hash, until one is chosen
    let picking = create_signal(false);
    let invited = create_signal(Vec::<Id>::new());
    let versioning = create_signal(Versioning::default());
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
            versioning: versioning.get(),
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
            let said = trf(
                "Mentioning @{handle} in the channel also brings {name} in.",
                &[("handle", &agent.username), ("name", &agent.display_name)],
            );
            view! { p(class="hint") { (said) } }
        }
        None => view! {},
    };
    view! {
        form(class="space-y-2", on:submit=create) {
            p(class="text-sm text-muted") {
                (tr("A channel is a project: only the people in it see it, its messages and its files. You lead it: its leads, and the heads, invite others."))
            }
            (identity_fields(
                name,
                topic,
                chosen_icon,
                picking,
                false,
                icon_button(picking, false, view! { (channel_badge(chosen_icon.get_clone(), "h-24 w-24", "h-10 w-10")) }),
            ))
            div {
                span(class="label") { (tr("People")) }
                div(class="space-y-1/5") { (others) }
                (agent_hint)
            }
            (versioning_field(move || Some(versioning.get()), move |v| versioning.set(v)))
            div(class="flex justify-end gap-1 pt-1/3") {
                button(r#type="button", class="btn", on:click=move |_| store.dialog.set(None)) { (tr("Cancel")) }
                button(r#type="submit", class="btn btn-primary", disabled=move || busy.get() || name.with(|n| channel_display_name(n).is_err())) {
                    (if busy.get() { tr("Creating…") } else { tr("Create the channel") })
                }
            }
        }
    }
}

/// A channel's icon as a button that opens the icon picker (making a channel, or a channel without a picture's way
/// to choose one): grows a touch under the pointer.
fn icon_button(picking: Signal<bool>, locked: bool, face: View) -> View {
    view! {
        button(
            r#type="button",
            class="flex-none self-start rounded-full transition-transform hover:scale-105 disabled:hover:scale-100",
            disabled=locked,
            aria-label=tr("Choose the icon"),
            title=tr("Choose the icon"),
            on:click=move |_| picking.set(!picking.get()),
        ) { (face) }
    }
}

/// The channel's picture, in its settings (`ui::picture_editor`): uploaded (made square, as a profile picture is),
/// changed or removed. `face` shows it (or its icon).
fn channel_picture(store: Store, id: Id, has_picture: ReadSignal<bool>, face: View) -> View {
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
    let remove = move || {
        spawn_local(async move {
            match api::delete::<Channel>(&format!("/api/channels/{id}/picture")).await {
                Ok(channel) => store.apply(Event::ChannelUpdated(channel)),
                Err(e) => store.fail(e),
            }
        });
    };
    crate::ui::picture_editor(
        face,
        move || if has_picture.get() { tr("Change the picture").to_string() } else { tr("Upload a picture").to_string() },
        move || has_picture.get(),
        move || uploading.get(),
        on_picture,
        remove,
    )
}

/// Makes someone in the channel one of its leads, or no longer (its leads and the heads).
fn set_lead(store: Store, id: Id, user_id: Id, leads: bool) {
    spawn_local(async move {
        let path = format!("/api/channels/{id}/leads/{user_id}");
        let done = if leads { api::put::<Channel>(&path, &()).await } else { api::delete::<Channel>(&path).await };
        match done {
            Ok(channel) => store.apply(Event::ChannelUpdated(channel)),
            Err(e) => store.fail(e),
        }
    });
}

/// Who leads the channel (its leads and the heads see it): each person in it, with a Lead switch. It keeps one lead at
/// least, so the last one's switch is refused.
fn leads_section(store: Store, id: Id) -> View {
    let me = store.me_id();
    let people = create_selector(move || {
        let Some(channel) = store.channel(id) else { return Vec::new() };
        store.users.with(|all| all.iter().filter(|u| channel.members.contains(&u.id) && !u.is_agent).map(|u| u.id).collect())
    });
    view! {
        div {
            span(class="label") { (tr("Who leads it")) }
            p(class="hint mt-0 mb-1") { (tr("Its leads change its name, picture, icon and topic, invite and remove people, choose its other leads and archive it. The heads may too. It keeps one lead at least.")) }
            ul(class="divide-y divide-border text-sm") {
                Keyed(
                    list=people,
                    view=move |user| {
                        let on = create_selector(move || store.channel(id).is_some_and(|c| c.leads.contains(&user)));
                        let name = store.user(user).map(|u| u.display_name).unwrap_or_default();
                        let label = trf("{name} leads the channel", &[("name", &name)]);
                        let switch = crate::ui::switch(move || on.get(), move |leads| set_lead(store, id, user, leads), label);
                        let shown = if user == me { trf("{name} (you)", &[("name", &name)]) } else { name };
                        view! {
                            li(class="flex items-center gap-1 py-1/2") {
                                (face(store, user, "h-8 w-8 text-[11px]"))
                                span(class="min-w-0 flex-1 truncate") { (shown) }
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

/// Where the channel sits among the channels, for everyone (a head only): a place up or down, from the keyboard as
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
            span(class="label mb-0") { (tr("Place in the sidebar")) }
            div(class="flex items-center gap-1 rounded bg-[var(--hover)] p-1 pl-2") {
                span(class="channel-badge h-9 w-9") { (icon("sort-vertical", "h-[18px] w-[18px]")) }
                div(class="min-w-0 flex-1") {
                    p(class="text-sm font-medium", aria-live="polite") {
                        (move || place.get().map(|(i, n)| trf("{place} of {count}", &[("place", &(i + 1)), ("count", &n)])).unwrap_or_default())
                    }
                    p(class="text-xs text-muted") { (tr("Everyone sees their channels in this order. You can also drag it in the sidebar.")) }
                }
                button(r#type="button", class="btn btn-icon btn-small btn-glass", aria-label=tr("Move up"), title=tr("Move up"), disabled=first, on:click=move |_| move_by(true)) {
                    (icon("alt-arrow-up", "h-4 w-4"))
                }
                button(r#type="button", class="btn btn-icon btn-small btn-glass", aria-label=tr("Move down"), title=tr("Move down"), disabled=last, on:click=move |_| move_by(false)) {
                    (icon("alt-arrow-down", "h-4 w-4"))
                }
            }
        }
    }
}

/// Shows a channel's details and settings in the stage, as a direct conversation shows its profile: the channel opens
/// (if another was), on its details; the Chat segment of its header's toggle brings the conversation back.
pub fn open_details(store: Store, id: Id) {
    if store.current.get_untracked() != Some(id) || store.screen.get_untracked() != crate::store::Screen::Chat {
        store.open(id);
    }
    crate::ui::cross_fade(move || store.pane.set(Pane::Details));
}

/// From the channel's header: its details, or back to its conversation from them.
pub fn toggle_details(store: Store, id: Id) {
    if store.pane.get_untracked() == Pane::Details && store.current.get_untracked() == Some(id) {
        crate::ui::cross_fade(move || store.pane.set(Pane::Chat));
    } else {
        open_details(store, id);
    }
}

/// A channel's details and settings, in the stage (`Pane::Details`): what its leads and the heads change, and what
/// anyone in it sees (its people, its files, its versioning).
/// Its display name, picture or icon and topic, who leads it, its folder, its people, and for a head its place among the
/// channels: its leads and the heads change them; the others see them.
pub(crate) fn channel_settings(store: Store, id: Id) -> View {
    let Some(channel) = store.channel(id).filter(|c| c.kind == ChannelKind::Channel) else {
        return view! { p(class="text-sm text-muted") { (tr("This channel is gone.")) } };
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
    let leads = create_selector(move || store.channel(id).map(|c| c.leads).unwrap_or_default());
    let me = store.me_id();
    // Its leads and the heads change it, and who is in it and leads it (`access`, as the server decides).
    let (may_manage, may_remove, may_lead, may_order, may_archive, may_delete) = untrack(|| {
        (
            store.may_in(Act::EditChannel, id),
            store.may_in(Act::ManageChannelMembers, id),
            store.may_in(Act::GrantLead, id),
            store.may(Act::OrderChannels),
            store.may_in(Act::ArchiveChannel, id),
            store.may(Act::DeleteChannel),
        )
    });
    let i_am_head = untrack(|| store.role_of(me, None) == Some(Role::Head));
    let creator = channel.created_by;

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
            versioning: None,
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
            tr("Leave this channel? You will need someone in it to invite you back.")
        } else {
            tr("Remove this person from the channel?")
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
        Some(version) => channel_face(id, Some(version), None, "h-24 w-24", "h-10 w-10"),
        None => channel_badge(chosen_icon.get_clone(), "h-24 w-24", "h-10 w-10"),
    };
    // Its leads and the heads change its picture (the picture is the button) and choose its icon (shown while it has
    // no picture, and chosen from beside the picture's Remove); the others see them.
    let face_view = if may_manage {
        view! {
            div(class="flex flex-none flex-col items-center") {
                (channel_picture(store, id, has_picture, view! { (shown_face) }))
                button(r#type="button", class="btn btn-small", on:click=move |_| picking.set(!picking.get())) {
                    (icon("palette", "h-4 w-4")) (tr("Icon"))
                }
            }
        }
    } else {
        view! { div(class="flex-none") { (shown_face) } }
    };
    let identity = identity_fields(name, topic, chosen_icon, picking, !may_manage, face_view);

    view! {
        div(class="space-y-2") {
            (if may_manage { view! {} } else {
                view! { p(class="hint mt-0") { (tr("Only its leads, and the workspace's heads, change it and invite people into it.")) } }
            })
            form(class="space-y-2", on:submit=save) {
                (identity)
                (if may_manage {
                    view! {
                        div(class="form-foot") {
                            button(r#type="button", class="btn", disabled=move || !changed(), on:click=move |_| {
                                if let Some((n, t, i)) = saved.get_clone() { name.set(n); topic.set(t); chosen_icon.set(i); }
                            }) { (tr("Undo")) }
                            button(r#type="submit", class="btn btn-primary", disabled=move || !changed() || name.with(|n| channel_display_name(n).is_err())) { (tr("Save")) }
                        }
                    }
                } else {
                    view! {}
                })
            }
            (if may_lead { leads_section(store, id) } else { view! {} })
            div(class="flex items-center gap-1 rounded bg-[var(--hover)] p-1 pl-2") {
                span(class="channel-badge h-9 w-9") { (icon("folder-with-files", "h-[18px] w-[18px]")) }
                div(class="min-w-0 flex-1") {
                    p(class="text-sm font-medium") { (tr("Files")) }
                    p(class="text-xs text-muted") { (tr("Notes, canvases, pages, PDFs and code, kept in this channel's repository.")) }
                }
                button(r#type="button", class="btn btn-small btn-glass", on:click=move |_| crate::ui::cross_fade(move || store.pane.set(Pane::Folder))) { (tr("Open")) }
            }
            (crate::instructions::channel_section(store, id, false))
            (if may_manage {
                versioning_field(
                    move || store.channel(id).map(|c| c.versioning),
                    move |v| {
                        let form = EditChannel { versioning: Some(v), ..EditChannel::default() };
                        spawn_local(async move {
                            match api::patch::<Channel>(&format!("/api/channels/{id}"), &form).await {
                                Ok(channel) => store.apply(Event::ChannelUpdated(channel)),
                                Err(e) => store.fail(e),
                            }
                        });
                    },
                )
            } else {
                let said = match untrack(|| store.channel(id).map(|c| c.versioning)).unwrap_or_default() {
                    Versioning::Phased => tr("Its repository follows Phased Versioning."),
                    Versioning::Semantic => tr("Its repository follows Semantic Versioning."),
                };
                view! { p(class="hint") { (said) } }
            })
            (crate::data_folder::settings_row(store, id))
            (crate::memory::channel_section(store, id))
            (crate::mirror::settings_row(store, id))
            (if importing.get() {
                untrack(|| crate::code::import_form(store, id, None))
            } else {
                view! {
                    button(r#type="button", class="btn btn-small w-fit", on:click=move |_| importing.set(true)) {
                        (icon("import", "h-4 w-4")) (tr("Bring in a project from GitHub or elsewhere"))
                    }
                }
            })
            div {
                div(class="flex items-center justify-between pb-1/2") {
                    span(class="label mb-0") { (move || trf("People · {count}", &[("count", &members.with(Vec::len))])) }
                    (if may_manage {
                        view! {
                            button(r#type="button", class="btn btn-small btn-glass", on:click=move |_| inviting.set(!inviting.get())) {
                                (icon("user-plus-rounded", "h-4 w-4")) (if inviting.get() { tr("Done") } else { tr("Invite") })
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
                                view! { p(class="px-1 py-1 text-sm text-faint") { (tr("Everyone in the workspace is here.")) } }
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
                            let handle = if user == creator {
                                trf("@{handle} · created it", &[("handle", &username)])
                            } else {
                                format!("@{username}")
                            };
                            let display = if user == me { trf("{name} (you)", &[("name", &display)]) } else { display };
                            let picture = face(store, user, "h-8 w-8 text-[11px]");
                            let tag = role_tag_in(store, user, Some(id));
                            // (Its last lead stays until someone else leads it; only a head takes a head out.)
                            let last_lead = move || leads.with(|l| l.as_slice() == [user]);
                            let head = store.role_of(user, None) == Some(Role::Head);
                            let stays = move || last_lead() || (user != me && head && !i_am_head);
                            view! {
                                div(class="menu-item") {
                                    (picture)
                                    span(class="min-w-0 flex-1 leading-tight") {
                                        span(class="flex min-w-0 items-center gap-1/2") {
                                            span(class="truncate font-medium") { (display) }
                                            (tag)
                                        }
                                        span(class="block truncate text-xs text-faint") { (handle) }
                                    }
                                    (if stays() {
                                        view! {}
                                    } else if user == me {
                                        view! { button(r#type="button", class="btn btn-small btn-danger", on:click=move |_| remove(user)) { (tr("Leave")) } }
                                    } else if may_remove {
                                        view! {
                                            button(r#type="button", class="btn btn-icon btn-small btn-danger", aria-label=tr("Remove from the channel"), title=tr("Remove from the channel"), on:click=move |_| remove(user)) {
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
            (if may_order { place_in_list(store, id) } else { view! {} })
            (if may_archive { crate::archive::channel_actions(store, id, may_delete) } else { view! {} })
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
                Dialog::NewChannel => dialog(close, tr("New channel"), false, new_channel(store)),
                Dialog::RailNewChannel => dialog(close, tr("New channel"), false, crate::rail::new_channel_preview()),
                Dialog::RailEdit => dialog(close, tr("Edit the sidebar"), false, crate::rail::edit_preview(store, close)),
                Dialog::NewDirect => dialog(close, tr("New conversation"), false, crate::parties::new_conversation(store)),
                Dialog::EntryIcon(id) => dialog(close, tr("Icon"), false, crate::notes::entry_icon(store, id)),
                Dialog::History(id) => {
                    dialog(close, tr("Edit history"), false, crate::message_history::versions_view(store, id))
                }
                Dialog::NewWorkspace => dialog(close, tr("New workspace"), false, crate::workspaces::new_workspace(store)),
                Dialog::JoinWorkspace => dialog(close, tr("Join a workspace"), false, crate::workspaces::join_workspace(store)),
                Dialog::NoAccess => dialog(close, tr("No access"), false, crate::doc_links::no_access(store)),
                Dialog::BrowserTab(id) => {
                    crate::ui::dialog_sized(close, tr("Browser tab"), "max-w-5xl", crate::browser_tabs::tab_view(store, id))
                }
            }),
        })
        }
    }
}
