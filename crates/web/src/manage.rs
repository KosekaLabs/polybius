//! The heads' two cards of the settings for the workspace's parties: the agents (their pictures, names and rights, and
//! their work under way, which a head stops there) and the people (who they are, their role, the channels they are in
//! and lead, and their rights); and the admins' card of who is an admin. One is in no list: one's profile is one's own
//! card. Each control shows only to whoever may use it, by the rules the server checks every change with (`access`):
//! the heads make heads, grant the lead and set the agents; the admins grant update and admin; watching the server is
//! granted by an admin, or passed on by a head an admin let watch it.
//!
//! Stop is here, and only here: each agent's stops all its work under way at once, in every conversation (its turns,
//! waiting ones included, and the subagents they run), with no question first, and a line says what it stopped; with
//! several agents, Stop all agents does the same for each. What a stop cuts short is answered as stopped, and never
//! runs again after a restart.

use gloo_timers::callback::Interval;
use polybius_protocol::{
    AdminGrant, AgentWork, Channel, ChannelName, EditParty, Event, HeadGrant, Id, PartyChannels, Role, StoppedWork, User,
    access::Act,
};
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

/// The parties listed in a card, in the order they joined: the agents (`Role::Agent`), or the people, heads and members
/// alike (any other), never `me`, whose profile is their own card.
pub(crate) fn listed(users: &[User], me: Id, role: Role) -> Vec<Id> {
    let agents = role == Role::Agent;
    users.iter().filter(|u| u.id != me && u.is_agent == agents).map(|u| u.id).collect()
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

/// The agents (the heads only): each one's picture, name, username, work under way (with its Stop) and rights; with
/// several agents, Stop all agents at the top.
pub fn agents_card(store: Store) -> View {
    let me = store.me_id();
    let agents = create_selector(move || store.users.with(|all| listed(all, me, Role::Agent)));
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
    let card = card("Agents", "Only the heads see this, change an agent's picture and name, and stop its work.", content);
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
    // (Each right shows only to whoever may grant it: updating and the server's folders and cards, an admin; watching
    // the server, an admin or a head passing it on.)
    let (may_grant_update, may_grant_monitor, may_give_server) =
        untrack(|| (store.may(Act::GrantUpdate), store.may(Act::GrantMonitor), store.may(Act::GiveAgentServerAccess)));
    let updates = if may_grant_update {
        right("May update", "Updates and rolls back Polybius, only for someone who may update too.", update_switch(store, id))
    } else {
        view! {}
    };
    let monitors = if may_grant_monitor {
        right(
            "May monitor the server",
            "Lets it watch the server's resources. It has no tool for that yet.",
            crate::monitor::monitor_control(store, id),
        )
    } else {
        view! {}
    };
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
    let gpu = if may_give_server {
        right(
            "Graphics cards",
            "Lets its commands run on the server's graphics cards (CUDA, Vulkan, wgpu). They are shared with whatever else runs on the server.",
            crate::agent_access::gpu_switch(store, id),
        )
    } else {
        view! {}
    };
    // Reading the server and the terminals, and for whom, with its latest reads below (an admin's to grant).
    let reading = may_give_server.then(|| crate::server_read::ServerRead::follow(store, id));
    let reading_rights = match reading {
        Some(read) => view! {
            (right(
                "Read the server",
                "Lists folders, reads text files and runs programs that only read, on the whole server beyond its container, as the server's user. Never a file of secrets, and secret-looking values are hidden. For an admin's requests.",
                read.read_switch(),
            ))
            (right(
                "Read terminals without asking",
                "Its terminal tool then reads an admin's terminal at once, with no card, secret-looking values hidden. For an admin's requests.",
                read.terminals_switch(),
            ))
            (if read.anyone_matters() {
                right(
                    "Anyone may ask it to read the server",
                    "Lets it read the server and the terminals for anyone's requests, not only an admin's.",
                    read.anyone_switch(),
                )
            } else {
                view! {}
            })
        },
        None => view! {},
    };
    let reads = match reading {
        Some(read) => view! {
            div {
                span(class="label") { "Server reads" }
                (read.calls())
            }
        },
        None => view! {},
    };
    let wake = right(
        "Tell it when someone comes back online",
        "After 10 minutes or more offline, once an hour at most for each person. It is told in its direct conversation with them, for it alone, and answers there only if it has something for them.",
        crate::wake::wake_switch(store, id),
    );
    let looks = crate::looks::section(store, id);
    let archived = crate::archived_reading::section(store, id);
    let folders = if may_give_server {
        let section = crate::agent_access::folders_section(store, id);
        view! {
            div {
                span(class="label") { "Server folders" }
                (section)
            }
        }
    } else {
        view! {}
    };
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
                ul(class="divide-y divide-border text-sm") { (updates) (monitors) (subagents) (session) (gpu) (reading_rights) (wake) }
            }
            div {
                span(class="label") { "Scheduled looks" }
                (looks)
            }
            div {
                span(class="label") { "Archived channels" }
                (archived)
            }
            (folders)
            (reads)
            button(r#type="button", class="btn btn-small btn-glass", on:click=open_settings) {
                (icon("settings", "h-4 w-4")) "Model, effort and sign-in"
            }
        }
    }
}

/// The people (the heads only): each one's picture, name, handle and role (with Make head, or Remove head), the channels
/// they are in and those they lead, and their rights.
pub fn members_card(store: Store) -> View {
    let me = store.me_id();
    let members = create_selector(move || store.users.with(|all| listed(all, me, Role::Member)));
    let places = create_signal(None::<Vec<PartyChannels>>);
    // The channels one is in: their pictures show (only to their members), and who is in them changing asks again.
    let mine = create_selector(move || {
        store.channels.with(|all| all.iter().map(|c| (c.id, c.members.clone(), c.leads.clone())).collect::<Mine>())
    });
    let load = move || {
        spawn_local(async move {
            match api::get::<Vec<PartyChannels>>("/api/parties").await {
                Ok(list) if places.is_alive() => places.set(Some(list)),
                Ok(_) => {}
                Err(e) => store.fail(e),
            }
        });
    };
    // Asked again when someone joins, and when who is in, or leads, one of one's channels changes.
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
        "People",
        "Only the heads see this. People change their own name and picture. A head runs the workspace; a crown makes someone a lead of that channel, who runs it.",
        content,
    )
}

/// One's channels, as the People card follows them: each one's id, who is in it and who leads it.
type Mine = Vec<(Id, Vec<Id>, Vec<Id>)>;

/// Makes someone a lead of a channel, or no longer, and marks it so in the list (the heads).
fn set_lead(store: Store, places: Signal<Option<Vec<PartyChannels>>>, party: Id, channel: Id, leads: bool) {
    spawn_local(async move {
        let path = format!("/api/channels/{channel}/leads/{party}");
        let done = if leads { api::put::<Channel>(&path, &()).await } else { api::delete::<Channel>(&path).await };
        match done {
            Ok(changed) => {
                // (Kept only where one is in it: a channel one is not in stays out of one's sidebar.)
                if store.channel(changed.id).is_some() {
                    store.apply(Event::ChannelUpdated(changed));
                }
                if places.is_alive() {
                    places.update(|all| {
                        let theirs = all.iter_mut().flatten().filter(|p| p.party == party).flat_map(|p| p.channels.iter_mut());
                        for listed in theirs.filter(|c| c.id == channel) {
                            listed.manages = leads;
                        }
                    });
                }
            }
            Err(e) => store.fail(e),
        }
    });
}

/// Makes someone a head of the workspace, or no longer (the heads).
fn set_head(store: Store, id: Id, head: bool) {
    spawn_local(async move {
        match api::put::<User>(&format!("/api/parties/{id}/head"), &HeadGrant { head }).await {
            Ok(user) => store.apply(Event::UserUpdated(user)),
            Err(e) => store.fail(e),
        }
    });
}

/// One person: their picture, name, handle and role (Make head, or Remove head), the channels they are in (each with a
/// crown that makes them its lead, or no longer, and removable), and their rights.
fn member_row(store: Store, id: Id, places: Signal<Option<Vec<PartyChannels>>>, mine: ReadSignal<Mine>) -> View {
    let who = create_selector(move || store.user(id).map(|u| (u.display_name, format!("@{}", u.username))).unwrap_or_default());
    let head = create_selector(move || store.role_of(id, None) == Some(Role::Head));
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
                let seen = mine.with(|all| all.iter().any(|(c, _, _)| *c == channel.id));
                // (A channel's picture is shown to its members only.)
                let glyph = match channel.picture.filter(|_| seen) {
                    Some(version) => {
                        let src = format!("/api/channels/{}/picture?v={version}", channel.id);
                        view! { img(class="face-picture h-3.5 w-3.5 rounded-full", src=src, alt="", loading="lazy") }
                    }
                    None => icon(channel.icon.clone().unwrap_or_else(|| "linear/hashtag".into()), "h-3.5 w-3.5 shrink-0"),
                };
                let name = channel.name.clone();
                let leads = channel.manages;
                let channel_id = channel.id;
                let crown = {
                    let label = if leads {
                        format!("{person} leads {}: no longer", channel.name)
                    } else {
                        format!("Make {person} a lead of {}", channel.name)
                    };
                    let title = label.clone();
                    view! {
                        button(
                            r#type="button",
                            class="manage-toggle",
                            aria-pressed=leads.to_string(),
                            title=title,
                            aria-label=label,
                            on:click=move |_| set_lead(store, places, id, channel_id, !leads),
                        ) { (icon(if leads { "bold/crown-minimalistic" } else { "crown-minimalistic" }, "h-3.5 w-3.5")) }
                    }
                };
                let label = format!("Remove {person} from #{}", channel.name);
                let title = label.clone();
                let action = view! {
                    button(r#type="button", class="btn btn-icon btn-danger h-5 w-5", title=title, aria-label=label, on:click=move |_| remove(&channel)) {
                        (icon("close-circle", "h-3.5 w-3.5"))
                    }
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
    let (may_make_head, may_grant_update, may_grant_monitor) =
        untrack(|| (store.may(Act::MakeHead), store.may(Act::GrantUpdate), store.may(Act::GrantMonitor)));
    let head_button = move || {
        if !may_make_head {
            return view! {};
        }
        let on = head.get();
        let person = who.with_untracked(|(name, _)| name.clone());
        let label =
            if on { format!("{person} is a head: no longer") } else { format!("Make {person} a head of the workspace") };
        let title = label.clone();
        view! {
            button(r#type="button", class="btn btn-small btn-glass shrink-0", title=title, aria-label=label, on:click=move |_| set_head(store, id, !on)) {
                (if on { "Remove head" } else { "Make head" })
            }
        }
    };
    let updates = if may_grant_update {
        right("May update", "Updates and rolls back Polybius.", update_switch(store, id))
    } else {
        view! {}
    };
    let monitors = if may_grant_monitor {
        right(
            "May monitor the server",
            "Sees the server's resources live: its processors, memory, disks, network and processes.",
            crate::monitor::monitor_control(store, id),
        )
    } else {
        view! {}
    };
    view! {
        li(class="space-y-1 py-2 first:pt-0 last:pb-0") {
            div(class="flex items-center gap-1") {
                (avatar(store, id, "h-10 w-10 text-sm"))
                span(class="min-w-0 flex-1 leading-tight") {
                    span(class="flex min-w-0 items-center gap-1/2") {
                        span(class="truncate font-medium") { (who.with(|(name, _)| name.clone())) }
                        (crate::parties::role_tag_of(store, id))
                    }
                    span(class="block truncate text-xs text-faint") { (who.with(|(_, handle)| handle.clone())) }
                }
                (head_button)
            }
            div {
                span(class="label") { (count) }
                (chips)
            }
            ul(class="divide-y divide-border text-sm") { (updates) (monitors) }
        }
    }
}

/// Makes someone an admin, or no longer, with the password of the one deciding typed again (the admins).
fn set_admin(store: Store, id: Id, admin: bool, password: String, done: impl Fn() + 'static) {
    spawn_local(async move {
        match api::put::<Vec<Id>>(&format!("/api/admins/{id}"), &AdminGrant { admin, password }).await {
            Ok(ids) => {
                store.admins.set(ids);
                done();
            }
            Err(e) => store.fail(e),
        }
    });
}

/// Who is an admin (the admins only): access to the server itself, no role and no badge. Each admin, and Make an admin
/// for the people who are not; a change asks the password of the one making it, and the other admins are told. The
/// server's command line does the same.
pub fn admins_card(store: Store) -> View {
    let me = store.me_id();
    let admins = create_selector(move || store.admins.get_clone());
    let others = create_selector(move || {
        let admins = store.admins.get_clone();
        store.users.with(|all| all.iter().filter(|u| !u.is_agent && !admins.contains(&u.id)).map(|u| u.id).collect::<Vec<_>>())
    });
    // The change waiting for the password: whom, and whether they become an admin.
    let asking = create_signal(None::<(Id, bool)>);
    let password = create_signal(String::new());
    let confirm = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        let Some((id, admin)) = asking.get_untracked() else { return };
        let typed = password.get_clone_untracked();
        set_admin(store, id, admin, typed, move || {
            if asking.is_alive() {
                asking.set(None);
                password.set(String::new());
            }
        });
    };
    let row = move |id: Id, admin: bool| {
        let (name, handle) = store.user(id).map(|u| (u.display_name, format!("@{}", u.username))).unwrap_or_default();
        let you = if id == me { " (you)" } else { "" };
        let action = if admin && admins.with(Vec::len) <= 1 {
            view! {}
        } else {
            let (word, label) = if admin {
                ("Remove", format!("{name} is an admin: no longer"))
            } else {
                ("Make an admin", format!("Make {name} an admin"))
            };
            let title = label.clone();
            view! {
                button(r#type="button", class="btn btn-small btn-glass shrink-0", title=title, aria-label=label, on:click=move |_| {
                    password.set(String::new());
                    asking.set(Some((id, !admin)));
                }) { (word) }
            }
        };
        view! {
            li(class="setting-row py-1/2") {
                span(class="flex min-w-0 items-center gap-1") {
                    (avatar(store, id, "h-8 w-8 text-[11px]"))
                    span(class="min-w-0 leading-tight") {
                        span(class="block truncate font-medium") { (name) (you) }
                        span(class="block truncate text-xs text-faint") { (handle) }
                    }
                }
                (action)
            }
        }
    };
    let question = move || {
        asking.get().map(|(id, admin)| {
            let name = store.user(id).map(|u| u.display_name).unwrap_or_default();
            if admin { format!("Make {name} an admin?") } else { format!("{name} will no longer be an admin.") }
        })
    };
    let content = view! {
        div {
            span(class="label") { "Admins" }
            ul(class="divide-y divide-border text-sm") {
                Keyed(list=admins, view=move |id| row(id, true), key=|id| *id)
            }
        }
        (if others.with(Vec::is_empty) {
            view! {}
        } else {
            view! {
                div {
                    span(class="label") { "Everyone else" }
                    ul(class="divide-y divide-border text-sm") {
                        Keyed(list=others, view=move |id| row(id, false), key=|id| *id)
                    }
                }
            }
        })
        (match question() {
            Some(question) => view! {
                form(class="space-y-1 rounded bg-[var(--hover)] p-1", on:submit=confirm) {
                    p(class="text-sm") { (question) " The other admins are told." }
                    label(class="block") {
                        span(class="label") { "Type your password to confirm" }
                        input(class="field", r#type="password", autocomplete="current-password", bind:value=password)
                    }
                    div(class="flex justify-end gap-1") {
                        button(r#type="button", class="btn", on:click=move |_| asking.set(None)) { "Cancel" }
                        button(r#type="submit", class="btn btn-primary", disabled=move || password.with(String::is_empty)) { "Confirm" }
                    }
                }
            },
            None => view! {},
        })
        p(class="hint") {
            "On the server, whoever holds it does the same: " span(class="font-mono") { "polybius admin" }
            " lists the admins, " span(class="font-mono") { "polybius admin grant USERNAME" } " makes one, and "
            span(class="font-mono") { "polybius admin revoke USERNAME" } " takes it back. There is always one at least."
        }
    };
    card(
        "Admins",
        "Only the admins see this. An admin reaches the server itself: its terminal, updates, backups, build folders and address. It is no role, and shows nowhere.",
        content,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn party(id: Id, role: Role) -> User {
        User {
            id,
            username: format!("p{id}"),
            display_name: format!("P{id}"),
            role,
            is_agent: role == Role::Agent,
            avatar: None,
            may_update: false,
            github_login: None,
            github_id: None,
            bio: String::new(),
        }
    }

    #[test]
    fn each_list_holds_its_people_or_its_agents_never_oneself() {
        let users = [party(1, Role::Head), party(2, Role::Member), party(3, Role::Agent), party(4, Role::Head)];
        // The people, heads and members alike, but oneself; the agents apart.
        assert_eq!(listed(&users, 1, Role::Member), [2, 4]);
        assert_eq!(listed(&users, 2, Role::Head), [1, 4]);
        assert_eq!(listed(&users, 1, Role::Agent), [3]);
        assert!(listed(&[party(1, Role::Head)], 1, Role::Member).is_empty());
    }

    #[test]
    fn channels_are_counted_in_words() {
        assert_eq!(in_channels(0), "In no channel");
        assert_eq!(in_channels(1), "In 1 channel");
        assert_eq!(in_channels(4), "In 4 channels");
    }
}
