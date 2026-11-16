//! The admin's two cards of the settings for the workspace's parties: the agents (their pictures, names and rights,
//! and their work under way, which the admin stops there) and the members (who they are, the channels they are in, and
//! their rights). The admin is in neither list: their profile is their own card. The server checks every change as the
//! admin's.
//!
//! Stop is here, and only here: each agent's stops all its work under way at once, in every conversation (its turns,
//! waiting ones included, and the subagents they run), with no question first, and a line says what it stopped; with
//! several agents, Stop all agents does the same for each. What a stop cuts short is answered as stopped, and never
//! runs again after a restart.

use gloo_timers::callback::Interval;
use polybius_protocol::{AgentWork, Channel, ChannelName, EditParty, Event, Id, PartyChannels, Role, StoppedWork, User};
use sycamore::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    settings::{card, picked_file, square_picture},
    store::{Screen, Store},
    ui::{avatar, icon},
    updates::update_switch,
};

/// How often the Agents card asks where the agents' work stands while it is in sight, in milliseconds: work that waits
/// its turn, or a background command alone, changes no status it would hear of sooner.
const WORK_EVERY_MS: u32 = 3_000;

/// The id of the Agent card (its model, its effort, its sign-in), which each agent's row leads to.
pub const AGENT_SETTINGS: &str = "agent-settings";

/// The parties listed under `role`, in the order they joined. Never the admin, who is in neither list.
pub(crate) fn listed(users: &[User], role: Role) -> Vec<Id> {
    users.iter().filter(|u| !u.is_admin && polybius_protocol::access::workspace_role(u) == role).map(|u| u.id).collect()
}

/// How many channels a party is in, in words.
pub(crate) fn in_channels(count: usize) -> String {
    match count {
        0 => "In no channel".to_owned(),
        1 => "In 1 channel".to_owned(),
        n => format!("In {n} channels"),
    }
}

/// A number of conversations, in words.
fn conversations(count: u32) -> String {
    if count == 1 { "1 conversation".to_owned() } else { format!("{count} conversations") }
}

/// Where the agents' work stands, as the server says (to the admin only), kept current while the settings show: as
/// they open, as an agent's status changes (a turn of its, its subagents), and every few seconds besides while the
/// card is in sight (not while the page is hidden, or the card scrolled away).
#[derive(Clone, Copy)]
struct Work {
    list: Signal<Vec<AgentWork>>,
    /// The newest question asked: only its answer counts (an older one may come after it).
    asked: Signal<u32>,
    /// The card, whose place says whether the question every few seconds is worth asking.
    card: NodeRef,
}

impl Work {
    fn follow(store: Store) -> Self {
        let work = Self { list: create_signal(Vec::new()), asked: create_signal(0), card: create_node_ref() };
        let agents_busy = create_selector(move || {
            store.statuses.with(|all| {
                let mut busy: Vec<(Id, u32)> =
                    all.values().filter(|s| s.thinking || s.subagents > 0).map(|s| (s.user_id, s.subagents)).collect();
                busy.sort_unstable();
                busy
            })
        });
        create_effect(move || {
            agents_busy.track();
            if store.screen.get() == Screen::Settings {
                work.refresh();
            }
        });
        let ticker = Interval::new(WORK_EVERY_MS, move || {
            if work.list.is_alive() && store.screen.get_untracked() == Screen::Settings && crate::ui::in_sight(work.card) {
                work.refresh();
            }
        });
        on_cleanup(move || drop(ticker));
        work
    }

    fn refresh(self) {
        // (Called after a stop's answer comes, when the settings may have gone meanwhile.)
        if !self.asked.is_alive() {
            return;
        }
        let asked = self.asked.get_untracked().wrapping_add(1);
        self.asked.set(asked);
        spawn_local(async move {
            let Ok(list) = api::get::<Vec<AgentWork>>("/api/agents/work").await else { return };
            // (The same answer as before, most of the time: nothing that shows it is told of it then.)
            if self.list.is_alive() && self.asked.get_untracked() == asked && self.list.with_untracked(|known| *known != list) {
                self.list.set(list);
            }
        });
    }

    /// An agent's work under way (tracked).
    fn of(self, agent: Id) -> AgentWork {
        self.list
            .with(|all| all.iter().find(|w| w.user_id == agent).cloned())
            .unwrap_or(AgentWork { user_id: agent, ..AgentWork::default() })
    }
}

/// Stops all of an agent's work under way, in every conversation: in how many it stopped something.
async fn stop_work(agent: Id) -> Result<u32, api::ApiError> {
    api::post::<StoppedWork>(&format!("/api/agents/{agent}/stop"), &()).await.map(|stopped| stopped.places)
}

/// What an agent has under way, and its Stop: all its work at once, in every conversation, with no question first.
/// Then a line says what it stopped, until its work begins again.
fn work_row(store: Store, id: Id, work: Work) -> View {
    let now = create_selector(move || work.of(id));
    let sending = create_signal(false);
    let result = create_signal(None::<String>);
    create_effect(move || {
        if now.with(|w| w.places > 0) && !sending.get_untracked() {
            result.set(None);
        }
    });
    let stop = move |_| {
        if sending.get_untracked() || now.with_untracked(|w| w.places == 0) {
            return;
        }
        sending.set(true);
        spawn_local(async move {
            let stopped = stop_work(id).await;
            if !sending.is_alive() {
                return;
            }
            sending.set(false);
            let name = store.user(id).map(|u| u.display_name).unwrap_or_default();
            match stopped {
                Ok(0) => result.set(Some(format!("{name} had nothing under way any more."))),
                Ok(places) => result.set(Some(format!("Stopped {name}'s work in {}.", conversations(places)))),
                Err(e) => store.fail(e),
            }
            work.refresh();
        });
    };
    let stopping = move || sending.get() || now.with(|w| w.places == 0 && w.stopping > 0);
    let state = move || {
        let w = now.get_clone();
        if w.places > 0 {
            format!("At work in {}", conversations(w.places))
        } else if w.stopping > 0 {
            "Stopping…".to_owned()
        } else {
            "Nothing under way".to_owned()
        }
    };
    view! {
        div(class="setting-row py-1/2 text-sm") {
            span {
                span(class="block") { (state()) }
                span(class="block text-xs text-faint", aria-live="polite") {
                    (result.get_clone().unwrap_or_else(|| "Stop ends its turns and their subagents, in every conversation.".to_owned()))
                }
            }
            button(
                r#type="button",
                class="btn btn-danger",
                disabled=move || sending.get() || now.with(|w| w.places == 0),
                on:click=stop,
            ) {
                (icon("stop-circle", "h-[18px] w-[18px]"))
                (if stopping() { "Stopping…" } else { "Stop" })
            }
        }
    }
}

/// With several agents, at the top of their card: Stop all agents, each one's work as its own Stop would.
fn stop_all_row(store: Store, work: Work) -> View {
    let at_work = create_selector(move || {
        work.list.with(|all| all.iter().filter(|w| w.places > 0).map(|w| w.user_id).collect::<Vec<Id>>())
    });
    let ending = create_selector(move || work.list.with(|all| all.iter().any(|w| w.stopping > 0)));
    let sending = create_signal(false);
    let result = create_signal(None::<String>);
    create_effect(move || {
        if !at_work.with(Vec::is_empty) && !sending.get_untracked() {
            result.set(None);
        }
    });
    let stop = move |_| {
        let agents = at_work.get_clone_untracked();
        if agents.is_empty() || sending.get_untracked() {
            return;
        }
        sending.set(true);
        spawn_local(async move {
            let mut places = 0;
            let mut failed = None;
            for agent in agents {
                match stop_work(agent).await {
                    Ok(stopped) => places += stopped,
                    Err(e) => failed = Some(e),
                }
            }
            if !sending.is_alive() {
                return;
            }
            sending.set(false);
            if let Some(e) = failed {
                store.fail(e);
            }
            result.set(Some(if places == 0 {
                "The agents had nothing under way any more.".to_owned()
            } else {
                format!("Stopped the agents' work in {}.", conversations(places))
            }));
            work.refresh();
        });
    };
    let stopping = move || sending.get() || (at_work.with(Vec::is_empty) && ending.get());
    view! {
        div(class="setting-row text-sm") {
            span(class="text-muted", aria-live="polite") {
                (result.get_clone().unwrap_or_else(|| "Stops every agent's work, in every conversation.".to_owned()))
            }
            button(
                r#type="button",
                class="btn btn-danger",
                disabled=move || sending.get() || at_work.with(Vec::is_empty),
                on:click=stop,
            ) {
                (icon("stop-circle", "h-[18px] w-[18px]"))
                (if stopping() { "Stopping…" } else { "Stop all agents" })
            }
        }
    }
}

/// A right a party may have, with what it allows and its switch. Each right is a row of the same list.
fn right(name: &'static str, what: &'static str, switch: View) -> View {
    view! {
        li(class="setting-row py-1/2") {
            span {
                span(class="block") { (name) }
                span(class="block text-xs text-faint") { (what) }
            }
            (switch)
        }
    }
}

/// The agents (the admin only): each one's picture, name, username, work under way (with its Stop) and rights; with
/// several agents, Stop all agents at the top.
pub fn agents_card(store: Store) -> View {
    let agents = create_selector(move || store.users.with(|all| listed(all, Role::Agent)));
    let work = Work::follow(store);
    let several = create_selector(move || agents.with(|all| all.len() > 1));
    let content = view! {
        (if agents.with(Vec::is_empty) {
            view! { p(class="hint") { "No agent is in the workspace." } }
        } else {
            view! {}
        })
        (if several.get() { stop_all_row(store, work) } else { view! {} })
        ul(class="divide-y divide-border") {
            Keyed(list=agents, view=move |id| agent_row(store, id, work), key=|id| *id)
        }
    };
    let card = card("Agents", "Only the admin sees this, changes an agent's picture and name, and stops its work.", content);
    view! { div(r#ref=work.card) { (card) } }
}

/// One agent: its picture (added, changed or removed), its name, its bio, its username (read only), its work under way
/// with its Stop, and its rights.
fn agent_row(store: Store, id: Id, work: Work) -> View {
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
    let updates =
        right("May update", "Updates and rolls back Polybius, only for someone who may update too.", update_switch(store, id));
    let monitors = right(
        "May monitor the server",
        "Lets it watch the server's resources. It has no tool for that yet.",
        crate::monitor::monitor_switch(store, id),
    );
    let subagents = right(
        "Subagents at once",
        "From 0 to 10, for all its work together. It is told at each turn, and Polybius refuses more; a lower number stops none already running.",
        crate::subagents::limit_stepper(store, id),
    );
    let session = right(
        "Session limit",
        "How long each of its sessions may run. Near it, a session at work is told to round things up; at it, to finish, and it is closed 10 minutes later.",
        crate::session_limit::limit_menu(store, id),
    );
    let gpu = right(
        "Graphics cards",
        "Lets its commands run on the server's graphics cards (CUDA, Vulkan, wgpu). They are shared with whatever else runs on the server.",
        crate::agent_access::gpu_switch(store, id),
    );
    let wake = right(
        "Tell it when someone comes back online",
        "After 10 minutes or more offline, once an hour at most for each person. It is told in its direct conversation with them, for it alone, and answers there only if it has something for them.",
        crate::wake::wake_switch(store, id),
    );
    let looks = crate::looks::section(store, id);
    let archived = crate::archived_reading::section(store, id);
    let folders = crate::agent_access::folders_section(store, id);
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
                span(class="label mb-0") { "Work" }
                (work_row(store, id, work))
            }
            div {
                span(class="label mb-0") { "Rights" }
                ul(class="divide-y divide-border text-sm") { (updates) (monitors) (subagents) (session) (gpu) (wake) }
            }
            div {
                span(class="label") { "Scheduled looks" }
                (looks)
            }
            div {
                span(class="label") { "Archived channels" }
                (archived)
            }
            div {
                span(class="label") { "Server folders" }
                (folders)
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
                        view! { img(class="face-picture h-3.5 w-3.5 rounded-full", src=src, alt="", loading="lazy") }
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
    let updates = right("May update", "Updates and rolls back Polybius.", update_switch(store, id));
    let monitors = right(
        "May monitor the server",
        "Sees the server's resources live: its processors, memory, disks, network and processes.",
        crate::monitor::monitor_switch(store, id),
    );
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
            ul(class="divide-y divide-border text-sm") { (updates) (monitors) }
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
            role: if is_admin {
                Role::Head
            } else if is_agent {
                Role::Agent
            } else {
                Role::Member
            },
            is_admin,
            is_agent,
            avatar: None,
            may_update: is_admin,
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
        assert!(listed(&users, Role::Head).is_empty());
        assert!(listed(&[party(1, true, false)], Role::Member).is_empty());
    }

    #[test]
    fn channels_are_counted_in_words() {
        assert_eq!(in_channels(0), "In no channel");
        assert_eq!(in_channels(1), "In 1 channel");
        assert_eq!(in_channels(4), "In 4 channels");
    }
}
