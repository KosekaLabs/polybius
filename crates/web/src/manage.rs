//! The admin's two cards of the settings for the workspace's parties: the agents (their pictures, names and rights)
//! and the members (who they are, the channels they are in, and their rights). The admin is in neither list: their
//! profile is their own card. The server checks every change as the admin's.

use polybius_protocol::{Channel, ChannelName, EditParty, Event, Id, PartyChannels, Role, User};
use sycamore::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    deploy::deploy_switch,
    settings::{card, picked_file, square_picture},
    store::Store,
    ui::{avatar, icon},
};

/// The id of the Agent card (its model, its effort, its sign-in), which each agent's row leads to.
pub const AGENT_SETTINGS: &str = "agent-settings";

/// The parties listed under `role`, in the order they joined. Never the admin, who is in neither list.
pub(crate) fn listed(users: &[User], role: Role) -> Vec<Id> {
    users.iter().filter(|u| !u.is_admin && u.role() == role).map(|u| u.id).collect()
}

/// How many channels a party is in, in words.
pub(crate) fn in_channels(count: usize) -> String {
    match count {
        0 => "In no channel".to_owned(),
        1 => "In 1 channel".to_owned(),
        n => format!("In {n} channels"),
    }
}

/// A right a party may have, with what it allows and its switch. Each right is a row of the same list.
fn right(name: &'static str, what: &'static str, switch: View) -> View {
    view! {
        li(class="flex flex-wrap items-center justify-between gap-x-1 gap-y-1/2 py-1/2") {
            span(class="min-w-0 flex-1") {
                span(class="block") { (name) }
                span(class="block text-xs text-faint") { (what) }
            }
            (switch)
        }
    }
}

/// The agents (the admin only): each one's picture, name, username and rights.
pub fn agents_card(store: Store) -> View {
    let agents = create_selector(move || store.users.with(|all| listed(all, Role::Agent)));
    let content = view! {
        (if agents.with(Vec::is_empty) {
            view! { p(class="hint") { "No agent is in the workspace." } }
        } else {
            view! {}
        })
        ul(class="divide-y divide-border") {
            Keyed(list=agents, view=move |id| agent_row(store, id), key=|id| *id)
        }
    };
    card("Agents", "Only the admin sees this, and changes an agent's picture and name.", content)
}

/// One agent: its picture (added, changed or removed), its name, its bio, its username (read only) and its rights.
fn agent_row(store: Store, id: Id) -> View {
    let name = create_signal(
        store.users.with_untracked(|all| all.iter().find(|u| u.id == id).map(|u| u.display_name.clone()).unwrap_or_default()),
    );
    let saved = create_selector(move || store.user(id).map(|u| u.display_name).unwrap_or_default());
    let handle = create_selector(move || store.user(id).map(|u| format!("@{}", u.username)).unwrap_or_default());
    let has_picture = create_selector(move || store.user(id).is_some_and(|u| u.avatar.is_some()));
    let changed = move || name.with(|n| saved.with(|s| n != s));
    let bio = create_signal(store.user(id).map(|u| u.bio).unwrap_or_default());
    let saved_bio = create_selector(move || store.user(id).map(|u| u.bio).unwrap_or_default());
    let bio_changed = move || bio.with(|b| saved_bio.with(|s| b.trim() != s));
    let bio_problem = create_selector(move || bio.with(|b| polybius_protocol::clean_bio(b).err()));
    let save_bio = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        let form = EditParty { bio: Some(bio.get_clone()), ..EditParty::default() };
        spawn_local(async move {
            match api::patch::<User>(&format!("/api/parties/{id}"), &form).await {
                Ok(user) => {
                    if bio.is_alive() {
                        bio.set(user.bio.clone());
                    }
                    store.apply(Event::UserUpdated(user));
                }
                Err(e) => store.fail(e),
            }
        });
    };
    let picker = create_node_ref();
    let uploading = create_signal(false);
    let take = move |user: User| store.apply(Event::UserUpdated(user));
    let on_picture = move |e: web_sys::Event| {
        let Some(file) = picked_file(&e) else { return };
        uploading.set(true);
        spawn_local(async move {
            let picture = square_picture(&file).await;
            match api::send_blob::<User>("PUT", &format!("/api/parties/{id}/avatar"), &picture).await {
                Ok(user) => take(user),
                Err(e) => store.fail(e),
            }
            if uploading.is_alive() {
                uploading.set(false);
            }
        });
    };
    let remove_picture = move |_| {
        spawn_local(async move {
            match api::delete::<User>(&format!("/api/parties/{id}/avatar")).await {
                Ok(user) => take(user),
                Err(e) => store.fail(e),
            }
        });
    };
    let save = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        let form = EditParty { display_name: Some(name.get_clone()), ..EditParty::default() };
        spawn_local(async move {
            match api::patch::<User>(&format!("/api/parties/{id}"), &form).await {
                Ok(user) => {
                    if name.is_alive() {
                        name.set(user.display_name.clone());
                    }
                    store.notice.set(Some(format!("The agent is now called {}.", user.display_name)));
                    take(user);
                }
                Err(e) => store.fail(e),
            }
        });
    };
    // The Agent card is further down the same page.
    let open_settings = move |_| {
        let card = web_sys::window().and_then(|w| w.document()).and_then(|d| d.get_element_by_id(AGENT_SETTINGS));
        if let Some(card) = card {
            card.scroll_into_view();
        }
    };
    let deploys =
        right("May deploy", "Deploys and rolls back Polybius, only for someone who may deploy too.", deploy_switch(store, id));
    let subagents = right(
        "Subagents at once",
        "From 0 to 10, for all its work together. It is told at each turn, and Polybius refuses more; a lower number stops none already running.",
        crate::subagents::limit_stepper(store, id),
    );
    let looks = crate::looks::section(store, id);
    view! {
        li(class="space-y-2 py-2 first:pt-0 last:pb-0") {
            div(class="flex items-center gap-2") {
                (avatar(store, id, "h-20 w-20 text-2xl"))
                div(class="flex flex-wrap gap-1") {
                    input(r#ref=picker, r#type="file", accept="image/png,image/jpeg,image/gif,image/webp,image/*", class="hidden", on:change=on_picture)
                    button(r#type="button", class="btn btn-glass", disabled=move || uploading.get(), on:click=move |_| {
                        if let Some(input) = picker.try_get().and_then(|n| n.dyn_into::<web_sys::HtmlElement>().ok()) { input.click(); }
                    }) {
                        (icon("camera-add", "h-[18px] w-[18px]"))
                        (if uploading.get() { "Uploading…" } else if has_picture.get() { "Change the picture" } else { "Add a picture" })
                    }
                    (if has_picture.get() {
                        view! { button(r#type="button", class="btn btn-danger", on:click=remove_picture) { "Remove" } }
                    } else {
                        view! {}
                    })
                }
            }
            form(class="flex items-end gap-1", on:submit=save) {
                label(class="block min-w-0 flex-1") {
                    span(class="label") { "Name" }
                    input(class="field", maxlength="64", bind:value=name)
                }
                (if changed() {
                    view! { button(r#type="submit", class="btn btn-primary h-11") { "Save" } }
                } else {
                    view! {}
                })
            }
            form(class="block", on:submit=save_bio) {
                label(class="block") {
                    span(class="label") { "Bio" }
                    textarea(class="field", rows="3", maxlength="300", placeholder="A few words about it", aria-invalid=move || bio_problem.get().is_some().to_string(), bind:value=bio)
                }
                (match bio_problem.get() {
                    Some(problem) => view! { p(class="hint text-record", aria-live="polite") { (problem) } },
                    None => view! { p(class="hint") { "Shown on its profile, to everyone here." } },
                })
                (if bio_changed() {
                    view! {
                        div(class="flex justify-end pt-1/2") {
                            button(r#type="submit", class="btn btn-primary", disabled=move || bio_problem.get().is_some()) { "Save the bio" }
                        }
                    }
                } else {
                    view! {}
                })
            }
            div {
                span(class="label") { "Username" }
                p(class="text-sm") { (handle.get_clone()) }
                p(class="hint") { "How people mention it. The server's configuration sets it." }
            }
            div {
                span(class="label mb-0") { "Rights" }
                ul(class="divide-y divide-border text-sm") { (deploys) (subagents) }
            }
            div {
                span(class="label") { "Scheduled looks" }
                (looks)
            }
            button(r#type="button", class="btn btn-small btn-glass", on:click=open_settings) {
                (icon("settings", "h-4 w-4")) "Model, effort and sign-in"
            }
        }
    }
}

/// The members (the admin only): each one's picture, name and handle, the channels they are in, and their rights.
pub fn members_card(store: Store) -> View {
    let members = create_selector(move || store.users.with(|all| listed(all, Role::Member)));
    let places = create_signal(None::<Vec<PartyChannels>>);
    // The channels the admin is in: a member is removed only from one of those, as in the channel's own settings.
    let mine =
        create_selector(move || store.channels.with(|all| all.iter().map(|c| (c.id, c.members.clone())).collect::<Vec<_>>()));
    let load = move || {
        spawn_local(async move {
            match api::get::<Vec<PartyChannels>>("/api/parties").await {
                Ok(list) if places.is_alive() => places.set(Some(list)),
                Ok(_) => {}
                Err(e) => store.fail(e),
            }
        });
    };
    // Asked again when someone joins, and when who is in one of the admin's channels changes (a removal included).
    create_effect(move || {
        members.track();
        mine.track();
        load();
    });
    let content = view! {
        (if members.with(Vec::is_empty) {
            view! { p(class="hint") { "No one else is in the workspace yet. Invite someone in the Workspace card." } }
        } else {
            view! {}
        })
        ul(class="divide-y divide-border") {
            Keyed(list=members, view=move |id| member_row(store, id, places, mine), key=|id| *id)
        }
    };
    card(
        "Members",
        "Only the admin sees this. Members change their own name and picture. A crown lets a member manage that channel.",
        content,
    )
}

/// Lets a member manage one of their channels, or no longer, and marks it so in the list (the admin only).
fn set_manager(store: Store, places: Signal<Option<Vec<PartyChannels>>>, party: Id, channel: Id, manages: bool) {
    spawn_local(async move {
        let path = format!("/api/channels/{channel}/managers/{party}");
        let done = if manages { api::put::<Channel>(&path, &()).await } else { api::delete::<Channel>(&path).await };
        match done {
            Ok(changed) => {
                // (Kept only where the admin is in it: a channel they are not in stays out of their sidebar.)
                if store.channel(changed.id).is_some() {
                    store.apply(Event::ChannelUpdated(changed));
                }
                if places.is_alive() {
                    places.update(|all| {
                        let theirs = all.iter_mut().flatten().filter(|p| p.party == party).flat_map(|p| p.channels.iter_mut());
                        for listed in theirs.filter(|c| c.id == channel) {
                            listed.manages = manages;
                        }
                    });
                }
            }
            Err(e) => store.fail(e),
        }
    });
}

/// One member: their picture, name and handle, the channels they are in (removable from those the admin is in, each
/// with a crown to let them manage it), and their rights.
fn member_row(store: Store, id: Id, places: Signal<Option<Vec<PartyChannels>>>, mine: ReadSignal<Vec<(Id, Vec<Id>)>>) -> View {
    let who = create_selector(move || store.user(id).map(|u| (u.display_name, format!("@{}", u.username))).unwrap_or_default());
    let channels = create_selector(move || {
        places.with(|all| {
            all.as_ref().map(|all| all.iter().find(|p| p.party == id).map(|p| p.channels.clone()).unwrap_or_default())
        })
    });
    let remove = move |channel: &ChannelName| {
        let person = who.with_untracked(|(name, _)| name.clone());
        let question = format!("Remove {person} from #{}? They will need someone in it to invite them back.", channel.name);
        if !web_sys::window().and_then(|w| w.confirm_with_message(&question).ok()).unwrap_or(false) {
            return;
        }
        let path = format!("/api/channels/{}/members/{id}", channel.id);
        spawn_local(async move {
            if let Err(e) = api::delete::<()>(&path).await {
                store.fail(e);
            }
        });
    };
    let count = move || channels.with(|c| c.as_ref().map(|c| in_channels(c.len())).unwrap_or_else(|| "Channels".to_owned()));
    let chips = move || {
        let Some(list) = channels.get_clone() else { return view! { p(class="hint mt-0") { "Looking…" } } };
        let person = who.with_untracked(|(name, _)| name.clone());
        let chips = list
            .into_iter()
            .map(|channel| {
                let removable = mine.with(|all| all.iter().any(|(c, _)| *c == channel.id));
                // (A channel's picture is shown to its members only.)
                let glyph = match channel.picture.filter(|_| removable) {
                    Some(version) => {
                        let src = format!("/api/channels/{}/picture?v={version}", channel.id);
                        view! { img(class="h-3.5 w-3.5 shrink-0 rounded-full object-cover", src=src, alt="", loading="lazy") }
                    }
                    None => icon(channel.icon.clone().unwrap_or_else(|| "linear/hashtag".into()), "h-3.5 w-3.5 shrink-0"),
                };
                let name = channel.name.clone();
                let manages = channel.manages;
                let channel_id = channel.id;
                let crown = {
                    let label = if manages {
                        format!("{person} manages {}: let them no longer", channel.name)
                    } else {
                        format!("Let {person} manage {}", channel.name)
                    };
                    let title = label.clone();
                    view! {
                        button(
                            r#type="button",
                            class="manage-toggle",
                            aria-pressed=manages.to_string(),
                            title=title,
                            aria-label=label,
                            on:click=move |_| set_manager(store, places, id, channel_id, !manages),
                        ) { (icon(if manages { "bold/crown-minimalistic" } else { "crown-minimalistic" }, "h-3.5 w-3.5")) }
                    }
                };
                let action = if removable {
                    let label = format!("Remove {person} from #{}", channel.name);
                    let title = label.clone();
                    view! {
                        button(r#type="button", class="btn btn-icon btn-danger h-5 w-5", title=title, aria-label=label, on:click=move |_| remove(&channel)) {
                            (icon("close-circle", "h-3.5 w-3.5"))
                        }
                    }
                } else {
                    view! {}
                };
                view! {
                    li(class="glass-chip inline-flex max-w-full items-center gap-1/3 rounded-full py-1/5 pl-1/2 pr-1/2 text-xs") {
                        (glyph)
                        span(class="truncate") { (name) }
                        (crown)
                        (action)
                    }
                }
            })
            .collect::<Vec<_>>();
        view! { ul(class="flex flex-wrap gap-1/2") { (chips) } }
    };
    let deploys = right("May deploy", "Deploys and rolls back Polybius.", deploy_switch(store, id));
    view! {
        li(class="space-y-1 py-2 first:pt-0 last:pb-0") {
            div(class="flex items-center gap-1") {
                (avatar(store, id, "h-10 w-10 text-sm"))
                span(class="min-w-0 flex-1 leading-tight") {
                    span(class="block truncate font-medium") { (who.with(|(name, _)| name.clone())) }
                    span(class="block truncate text-xs text-faint") { (who.with(|(_, handle)| handle.clone())) }
                }
            }
            div {
                span(class="label") { (count) }
                (chips)
            }
            ul(class="divide-y divide-border text-sm") { (deploys) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn party(id: Id, is_admin: bool, is_agent: bool) -> User {
        User {
            id,
            username: format!("p{id}"),
            display_name: format!("P{id}"),
            is_admin,
            is_agent,
            avatar: None,
            may_deploy: is_admin,
            github_login: None,
            github_id: None,
            bio: String::new(),
        }
    }

    #[test]
    fn each_list_holds_its_role_and_never_the_admin() {
        let users = [party(1, true, false), party(2, false, false), party(3, false, true), party(4, false, false)];
        assert_eq!(listed(&users, Role::Member), [2, 4]);
        assert_eq!(listed(&users, Role::Agent), [3]);
        assert!(listed(&users, Role::Admin).is_empty());
        assert!(listed(&[party(1, true, false)], Role::Member).is_empty());
    }

    #[test]
    fn channels_are_counted_in_words() {
        assert_eq!(in_channels(0), "In no channel");
        assert_eq!(in_channels(1), "In 1 channel");
        assert_eq!(in_channels(4), "In 4 channels");
    }
}
