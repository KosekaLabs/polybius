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
    AdminGrant, AgentWork, Channel, ChannelName, EditParty, Event, HeadGrant, Id, NewAgent, PartyChannels, RemoveAgent,
    RenameAgent, Role, StoppedWork, User, access::Act,
};
use sycamore::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{plural, pluralf, tr, trf},
    settings::{card, picked_file, square_picture},
    store::{Screen, Store},
    ui::{avatar, icon, with_code},
    updates::update_switch,
};

/// How often the Agents card asks where the agents' work stands while it is in sight, in milliseconds: work that waits
/// its turn, or a background command alone, changes no status it would hear of sooner.
const WORK_EVERY_MS: u32 = 3_000;

/// The parties listed in a card, in the order they joined: the agents (`Role::Agent`), or the people, heads and members
/// alike (any other), never `me`, whose profile is their own card.
pub(crate) fn listed(users: &[User], me: Id, role: Role) -> Vec<Id> {
    let agents = role == Role::Agent;
    users.iter().filter(|u| u.id != me && u.is_agent == agents && !u.removed).map(|u| u.id).collect()
}

/// How many channels a party is in, in words.
pub(crate) fn in_channels(count: usize) -> String {
    match count {
        0 => tr("In no channel").to_owned(),
        n => plural(n, "In {n} channel", "In {n} channels"),
    }
}

/// A problem the protocol's check finds with a bio (`clean_bio`, in English, which the server says too), in the
/// language shown; one this page does not know, as the check says it.
pub(crate) fn bio_problem_words(problem: &'static str) -> &'static str {
    match problem {
        "A bio is 300 characters at most." => tr("A bio is 300 characters at most."),
        "A bio is 5 lines at most." => tr("A bio is 5 lines at most."),
        "A bio holds no control characters." => tr("A bio holds no control characters."),
        other => other,
    }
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
                Ok(0) => result.set(Some(trf("{name} had nothing under way any more.", &[("name", &name)]))),
                Ok(places) => result.set(Some(pluralf(
                    places,
                    "Stopped {name}'s work in {n} conversation.",
                    "Stopped {name}'s work in {n} conversations.",
                    &[("name", &name)],
                ))),
                Err(e) => store.fail(e),
            }
            work.refresh();
        });
    };
    let stopping = move || sending.get() || now.with(|w| w.places == 0 && w.stopping > 0);
    let state = move || {
        let w = now.get_clone();
        if w.places > 0 {
            plural(w.places, "At work in {n} conversation", "At work in {n} conversations")
        } else if w.stopping > 0 {
            tr("Stopping…").to_owned()
        } else {
            tr("Nothing under way").to_owned()
        }
    };
    view! {
        div(class="setting-row py-1/2 text-sm") {
            span {
                span(class="block") { (state()) }
                span(class="block text-xs text-faint", aria-live="polite") {
                    (result.get_clone().unwrap_or_else(|| tr("Stop ends its turns and their subagents, in every conversation.").to_owned()))
                }
            }
            button(
                r#type="button",
                class="btn btn-danger",
                disabled=move || sending.get() || now.with(|w| w.places == 0),
                on:click=stop,
            ) {
                (icon("stop-circle", "h-[18px] w-[18px]"))
                (if stopping() { tr("Stopping…") } else { tr("Stop") })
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
                tr("The agents had nothing under way any more.").to_owned()
            } else {
                plural(
                    places,
                    "Stopped the agents' work in {n} conversation.",
                    "Stopped the agents' work in {n} conversations.",
                )
            }));
            work.refresh();
        });
    };
    let stopping = move || sending.get() || (at_work.with(Vec::is_empty) && ending.get());
    view! {
        div(class="setting-row text-sm") {
            span(class="text-muted", aria-live="polite") {
                (result.get_clone().unwrap_or_else(|| tr("Stops every agent's work, in every conversation.").to_owned()))
            }
            button(
                r#type="button",
                class="btn btn-danger",
                disabled=move || sending.get() || at_work.with(Vec::is_empty),
                on:click=stop,
            ) {
                (icon("stop-circle", "h-[18px] w-[18px]"))
                (if stopping() { tr("Stopping…") } else { tr("Stop all agents") })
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
            view! { p(class="hint") { (tr("No agent is in the workspace.")) } }
        } else {
            view! {}
        })
        (if several.get() { stop_all_row(store, work) } else { view! {} })
        ul(class="divide-y divide-border") {
            Keyed(list=agents, view=move |id| agent_row(store, id, work), key=|id| *id)
        }
        (new_agent(store))
    };
    let card = card(
        tr("Agents"),
        tr("Only the heads see this, make agents, change each one's picture, name and setup, and stop its work."),
        content,
    );
    view! { div(r#ref=work.card) { (card) } }
}

/// Making another agent (the heads): its name and its handle. It answers from where the server's configuration says,
/// with its own folders, memory, sessions and rights, and signs in to its own Claude account in its setup.
fn new_agent(store: Store) -> View {
    let open = create_signal(false);
    let name = create_signal(String::new());
    let handle = create_signal(String::new());
    let busy = create_signal(false);
    // (The handle follows the name until it is typed itself.)
    let typed = create_signal(false);
    let suggest = move |name: &str| -> String {
        let mut out = String::new();
        for c in name.trim().to_lowercase().chars() {
            if c.is_ascii_alphanumeric() || "._-".contains(c) {
                out.push(c);
            } else if c.is_whitespace() && !out.ends_with('-') && !out.is_empty() {
                out.push('-');
            }
        }
        out.chars().take(32).collect()
    };
    create_effect(move || {
        let wanted = name.with(|n| suggest(n));
        if !typed.get_untracked() {
            handle.set(wanted);
        }
    });
    let make = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        let form = NewAgent { name: name.get_clone(), username: handle.get_clone(), harness: None };
        busy.set(true);
        spawn_local(async move {
            let made = api::post::<User>("/api/agents", &form).await;
            if !busy.is_alive() {
                return;
            }
            busy.set(false);
            match made {
                Ok(user) => {
                    store.notice.set(Some(trf("{name} is in the workspace now.", &[("name", &user.display_name)])));
                    store.apply(Event::UserJoined(user));
                    name.set(String::new());
                    typed.set(false);
                    open.set(false);
                }
                Err(e) => store.fail(e),
            }
        });
    };
    let ready = move || !busy.get() && name.with(|n| !n.trim().is_empty()) && handle.with(|h| h.trim().chars().count() >= 2);
    view! {
        (if open.get() {
            view! {
                form(class="space-y-1 pt-2", on:submit=make) {
                    span(class="label mb-0") { (tr("New agent")) }
                    div(class="flex flex-wrap items-end gap-1") {
                        label(class="block min-w-[10rem] flex-1") {
                            span(class="label") { (tr("Name")) }
                            input(class="field", maxlength="64", autocomplete="off", bind:value=name)
                        }
                        label(class="block min-w-[10rem] flex-1") {
                            span(class="label") { (tr("Handle")) }
                            input(class="field", maxlength="32", autocomplete="off", autocapitalize="none", bind:value=handle, on:input=move |_| typed.set(true))
                        }
                    }
                    p(class="hint") { (tr("How people mention it, as @handle: lowercase letters, digits, dots, hyphens and underscores. It gets its own folders, memory, sessions and rights; sign it in to its own Claude account in its setup once it is made.")) }
                    div(class="flex justify-end gap-1/2") {
                        button(r#type="button", class="btn", on:click=move |_| open.set(false)) { (tr("Cancel")) }
                        button(r#type="submit", class="btn btn-primary", disabled=move || !ready()) {
                            (move || if busy.get() { tr("Making it…") } else { tr("Make the agent") })
                        }
                    }
                }
            }
        } else {
            view! {
                div(class="pt-2") {
                    button(r#type="button", class="btn btn-glass", on:click=move |_| open.set(true)) {
                        (icon("add-circle", "h-[18px] w-[18px]")) (tr("New agent"))
                    }
                }
            }
        })
    }
}

/// An agent's handle (the heads): editable for an agent made in the settings, read only for the first agent, whose
/// handle is the server's configuration's (`first` says which, as the server does; unknown until its setup is read).
fn handle_field(store: Store, id: Id, first: Signal<Option<bool>>) -> View {
    let saved = create_selector(move || store.user(id).map(|u| u.username).unwrap_or_default());
    let handle = create_signal(saved.get_clone_untracked());
    create_effect(move || {
        let now = saved.get_clone();
        handle.set(now);
    });
    let changed = move || handle.with(|h| saved.with(|s| h.trim().trim_start_matches('@') != s));
    let save = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        let form = RenameAgent { username: handle.get_clone() };
        spawn_local(async move {
            match api::patch::<User>(&format!("/api/agents/{id}"), &form).await {
                Ok(user) => {
                    store.notice.set(Some(trf("It is now @{handle}.", &[("handle", &user.username)])));
                    store.apply(Event::UserUpdated(user));
                }
                Err(e) => store.fail(e),
            }
        });
    };
    view! {
        (match first.get() {
            Some(false) => view! {
                form(class="block", on:submit=save) {
                    div(class="flex items-end gap-1") {
                        label(class="block min-w-0 flex-1") {
                            span(class="label") { (tr("Handle")) }
                            input(class="field", maxlength="32", autocomplete="off", autocapitalize="none", bind:value=handle)
                        }
                        (if changed() {
                            view! { button(r#type="submit", class="btn btn-primary h-11") { (tr("Save")) } }
                        } else {
                            view! {}
                        })
                    }
                    p(class="hint") { (tr("How people mention it, as @handle. Its folders, memory and rights stay as they are.")) }
                }
            },
            _ => view! {
                div {
                    span(class="label") { (tr("Handle")) }
                    p(class="text-sm") { "@" (saved.get_clone()) }
                    p(class="hint") { (tr("How people mention it. The server's configuration sets it.")) }
                }
            },
        })
    }
}

/// Removing an agent made in the settings (the heads), once confirmed: its work stops, its messages stay, and its
/// memory goes with it, or is kept, as chosen.
fn remove_agent(store: Store, id: Id) -> View {
    let asking = create_signal(false);
    let erase = create_signal(false);
    let busy = create_signal(false);
    let name = create_selector(move || store.user(id).map(|u| u.display_name).unwrap_or_default());
    let handle = create_selector(move || store.user(id).map(|u| u.username).unwrap_or_default());
    // (Removing is for good: the head types the agent's handle first.)
    let typed = create_signal(String::new());
    let confirmed = move || typed.with(|t| handle.with(|h| !h.is_empty() && t.trim().trim_start_matches('@') == h));
    let remove = move |_| {
        if !confirmed() {
            return;
        }
        let form = RemoveAgent { erase_memory: erase.get() };
        busy.set(true);
        spawn_local(async move {
            let done = api::post::<()>(&format!("/api/agents/{id}/remove"), &form).await;
            if busy.is_alive() {
                busy.set(false);
            }
            match done {
                Ok(()) => {
                    store.notice.set(Some(trf("{name} was removed.", &[("name", &name.get_clone_untracked())])));
                    store.users.update(|all| {
                        if let Some(user) = all.iter_mut().find(|u| u.id == id) {
                            user.removed = true;
                        }
                    });
                }
                Err(e) => store.fail(e),
            }
        });
    };
    view! {
        (if asking.get() {
            view! {
                div(class="space-y-1 rounded-[var(--radius)] border border-border p-1") {
                    p(class="text-sm") { (trf("Remove {name}? Its work stops, and it leaves the workspace for good. What it wrote stays.", &[("name", &name.get_clone())])) }
                    label(class="block") {
                        span(class="label") { (trf("Type {handle} to confirm", &[("handle", &handle.get_clone())])) }
                        input(class="field", maxlength="40", autocomplete="off", autocapitalize="none", bind:value=typed)
                    }
                    div(class="setting-row") {
                        span(class="text-sm") { (tr("Erase its memory too")) }
                        (crate::ui::switch(move || erase.get(), move |on| erase.set(on), tr("Erase its memory too")))
                    }
                    div(class="flex justify-end gap-1/2") {
                        button(r#type="button", class="btn", on:click=move |_| { asking.set(false); typed.set(String::new()); }) { (tr("Cancel")) }
                        button(r#type="button", class="btn btn-danger", disabled=move || busy.get() || !confirmed(), on:click=remove) {
                            (move || if busy.get() { tr("Removing…") } else { tr("Remove the agent") })
                        }
                    }
                }
            }
        } else {
            view! {
                button(r#type="button", class="btn btn-small btn-danger w-fit", on:click=move |_| asking.set(true)) { (tr("Remove the agent")) }
            }
        })
    }
}

/// One agent: its picture (added, changed or removed), its name, its bio, its username (read only), its work under way
/// with its Stop, what its requests took lately, and its rights.
fn agent_row(store: Store, id: Id, work: Work) -> View {
    let name = create_signal(
        store.users.with_untracked(|all| all.iter().find(|u| u.id == id).map(|u| u.display_name.clone()).unwrap_or_default()),
    );
    let saved = create_selector(move || store.user(id).map(|u| u.display_name).unwrap_or_default());
    let has_picture = create_selector(move || store.user(id).is_some_and(|u| u.avatar.is_some()));
    let changed = move || name.with(|n| saved.with(|s| n != s));
    let bio = create_signal(store.user(id).map(|u| u.bio).unwrap_or_default());
    let saved_bio = create_selector(move || store.user(id).map(|u| u.bio).unwrap_or_default());
    let bio_changed = move || bio.with(|b| saved_bio.with(|s| b.trim() != s));
    let bio_problem = create_selector(move || bio.with(|b| polybius_protocol::clean_bio(b).err().map(bio_problem_words)));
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
                    store.notice.set(Some(trf("The agent is now called {name}.", &[("name", &user.display_name)])));
                    take(user);
                }
                Err(e) => store.fail(e),
            }
        });
    };
    // Whether it is the first agent (the configured one), as its setup says (none until read).
    let first = create_signal(None::<bool>);
    spawn_local(async move {
        if let Ok(setup) = api::get::<polybius_protocol::AgentSetup>(&format!("/api/agents/{id}/setup")).await
            && first.is_alive()
        {
            first.set(Some(setup.first));
        }
    });
    // (Each right shows only to whoever may grant it: updating and the server's folders and cards, an admin; watching
    // the server, an admin or a head passing it on.)
    let (may_grant_update, may_grant_monitor, may_give_server) =
        untrack(|| (store.may(Act::GrantUpdate), store.may(Act::GrantMonitor), store.may(Act::GiveAgentServerAccess)));
    let updates = if may_grant_update {
        right(
            tr("May update"),
            tr("Updates and rolls back Polybius, only for someone who may update too."),
            update_switch(store, id),
        )
    } else {
        view! {}
    };
    let monitors = if may_grant_monitor {
        right(
            tr("May monitor the server"),
            tr("Lets it watch the server's resources. It has no tool for that yet."),
            crate::monitor::monitor_control(store, id),
        )
    } else {
        view! {}
    };
    let subagents = right(
        tr("Subagents at once"),
        tr(
            "From 0 to 10, for all its work together. It is told at each turn, and Polybius refuses more; a lower number stops none already running.",
        ),
        crate::subagents::limit_stepper(store, id),
    );
    let foreground = right(
        tr("Foreground commands"),
        tr(
            "The longest one of its shell commands may keep it waiting. Builds, tests, installs, downloads, servers and every wait go to the background by themselves, so it always answers.",
        ),
        crate::bash_ceiling::ceiling_menu(store, id),
    );
    let session = right(
        tr("Session limit"),
        tr(
            "How long each of its sessions may run. Near it, a session at work is told to round things up; at it, to finish, and it is closed 10 minutes later.",
        ),
        crate::session_limit::limit_menu(store, id),
    );
    let context = right(
        tr("Context window"),
        tr(
            "Polybius rolls each session over before its context is full: the agent is told to save what matters and write a handoff, then a fresh session starts with its memory and that handoff. Claude Code's own compaction is off.",
        ),
        crate::context_window::window_menu(store, id),
    );
    let idle = right(
        tr("Rollover once idle"),
        tr(
            "Past this context, a session whose turn ends with nothing left running rolls over by itself: each turn reads the whole context again, so a smaller one costs less. From 100K to 1M; 250K until set.",
        ),
        crate::context_window::idle_stepper(store, id),
    );
    let gpu = if may_give_server {
        right(
            tr("Graphics cards"),
            tr(
                "Lets its commands run on the server's graphics cards (CUDA, Vulkan, wgpu). They are shared with whatever else runs on the server.",
            ),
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
                tr("Read the server"),
                tr("Lists folders, reads text files and runs programs that only read, on the whole server beyond its container, as the server's user. Never a file of secrets, and secret-looking values are hidden. For an admin's requests."),
                read.read_switch(),
            ))
            (right(
                tr("Read terminals without asking"),
                tr("Its terminal tool then reads an admin's terminal at once, with no card, secret-looking values hidden. For an admin's requests."),
                read.terminals_switch(),
            ))
            (if read.anyone_matters() {
                right(
                    tr("Anyone may ask it to read the server"),
                    tr("Lets it read the server and the terminals for anyone's requests, not only an admin's."),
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
                span(class="label") { (tr("Server reads")) }
                (read.calls())
            }
        },
        None => view! {},
    };
    let wake_ups = crate::wakeups::section(store, id);
    let usage = crate::usage::section(store, id);
    let archived = crate::archived_reading::section(store, id);
    let memory = crate::memory::agent_section(store, id);
    let folders = if may_give_server {
        let section = crate::agent_access::folders_section(store, id);
        view! {
            div {
                span(class="label") { (tr("Server folders")) }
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
                        (if uploading.get() { tr("Uploading…") } else if has_picture.get() { tr("Change the picture") } else { tr("Add a picture") })
                    }
                    (if has_picture.get() {
                        view! { button(r#type="button", class="btn btn-danger", on:click=remove_picture) { (tr("Remove")) } }
                    } else {
                        view! {}
                    })
                }
            }
            form(class="flex items-end gap-1", on:submit=save) {
                label(class="block min-w-0 flex-1") {
                    span(class="label") { (tr("Name")) }
                    input(class="field", maxlength="64", bind:value=name)
                }
                (if changed() {
                    view! { button(r#type="submit", class="btn btn-primary h-11") { (tr("Save")) } }
                } else {
                    view! {}
                })
            }
            form(class="block", on:submit=save_bio) {
                label(class="block") {
                    span(class="label") { (tr("Bio")) }
                    textarea(class="field", rows="3", maxlength="300", placeholder=tr("A few words about it…"), aria-invalid=move || bio_problem.get().is_some().to_string(), bind:value=bio)
                }
                (match bio_problem.get() {
                    Some(problem) => view! { p(class="hint text-record", aria-live="polite") { (problem) } },
                    None => view! { p(class="hint") { (tr("Shown on its profile, to everyone here.")) } },
                })
                (if bio_changed() {
                    view! {
                        div(class="flex justify-end pt-1/2") {
                            button(r#type="submit", class="btn btn-primary", disabled=move || bio_problem.get().is_some()) { (tr("Save the bio")) }
                        }
                    }
                } else {
                    view! {}
                })
            }
            (handle_field(store, id, first))
            div {
                span(class="label mb-0") { (tr("Work")) }
                (work_row(store, id, work))
            }
            (crate::running::running_list(store, id))
            div {
                span(class="label") { (tr("Usage")) }
                (usage)
            }
            div {
                span(class="label mb-0") { (tr("Rights")) }
                ul(class="divide-y divide-border text-sm") { (updates) (monitors) (subagents) (foreground) (session) (context) (idle) (gpu) (reading_rights) }
            }
            div {
                span(class="label") { (tr("Wake-ups")) }
                (wake_ups)
            }
            div {
                span(class="label") { (tr("Archived channels")) }
                (archived)
            }
            div {
                span(class="label") { (tr("Memory")) }
                (memory)
            }
            (folders)
            (reads)
            div {
                span(class="label mb-0") { (tr("Setup")) }
                (crate::settings::agent_setup(store, id))
            }
            (if first.get() == Some(false) { remove_agent(store, id) } else { view! {} })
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
            view! { p(class="hint") { (tr("No one else is in the workspace yet. Invite someone in the Workspace card.")) } }
        } else {
            view! {}
        })
        ul(class="divide-y divide-border") {
            Keyed(list=members, view=move |id| member_row(store, id, places, mine), key=|id| *id)
        }
    };
    card(
        tr("People"),
        tr(
            "Only the heads see this. People change their own name and picture. A head runs the workspace; a crown makes someone a lead of that channel, who runs it.",
        ),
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
        let question = trf(
            "Remove {person} from #{channel}? They will need someone in it to invite them back.",
            &[("person", &person), ("channel", &channel.name)],
        );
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
    let count =
        move || channels.with(|c| c.as_ref().map(|c| in_channels(c.len())).unwrap_or_else(|| tr("Channels").to_owned()));
    let chips = move || {
        let Some(list) = channels.get_clone() else { return view! { p(class="hint mt-0") { (tr("Looking…")) } } };
        let person = who.with_untracked(|(name, _)| name.clone());
        let chips = list
            .into_iter()
            .map(|channel| {
                let seen = mine.with(|all| all.iter().any(|(c, _, _)| *c == channel.id));
                // (A channel's picture is shown to its members only.)
                let glyph = match channel.picture.filter(|_| seen) {
                    Some(version) => {
                        let src = crate::api::ws_path(&format!("/api/channels/{}/picture?v={version}", channel.id));
                        view! { img(class="face-picture h-3.5 w-3.5 rounded-full", src=src, alt="", loading="lazy") }
                    }
                    None => icon(channel.icon.clone().unwrap_or_else(|| "linear/hashtag".into()), "h-3.5 w-3.5 shrink-0"),
                };
                let name = channel.name.clone();
                let leads = channel.manages;
                let channel_id = channel.id;
                let crown = {
                    let label = if leads {
                        trf("{person} leads {channel}: no longer", &[("person", &person), ("channel", &channel.name)])
                    } else {
                        trf("Make {person} a lead of {channel}", &[("person", &person), ("channel", &channel.name)])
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
                let label = trf("Remove {person} from #{channel}", &[("person", &person), ("channel", &channel.name)]);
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
        let label = if on {
            trf("{person} is a head: no longer", &[("person", &person)])
        } else {
            trf("Make {person} a head of the workspace", &[("person", &person)])
        };
        let title = label.clone();
        view! {
            button(r#type="button", class="btn btn-small btn-glass shrink-0", title=title, aria-label=label, on:click=move |_| set_head(store, id, !on)) {
                (if on { tr("Remove head") } else { tr("Make head") })
            }
        }
    };
    // A recovery link, for someone who lost every passkey: shown here, to copy and send them.
    let recovery = create_signal(None::<String>);
    let make_recovery = move |_| {
        let person = who.with_untracked(|(name, _)| name.clone());
        let question = trf(
            "Make a recovery link for {person}? It lets whoever opens it make a new passkey for their account, once, within a day, and signs out their other devices. Send it only to them.",
            &[("person", &person)],
        );
        if !web_sys::window().and_then(|w| w.confirm_with_message(&question).ok()).unwrap_or(false) {
            return;
        }
        spawn_local(async move {
            match api::post::<polybius_protocol::Recovery>(&format!("/api/users/{id}/recovery"), &()).await {
                Ok(made) if recovery.is_alive() => {
                    let origin = web_sys::window().and_then(|w| w.location().origin().ok()).unwrap_or_default();
                    recovery.set(Some(format!("{origin}/?recover={}", made.token)));
                }
                Ok(_) => {}
                Err(e) => store.fail(e),
            }
        });
    };
    let recovery_part = move || match recovery.get_clone() {
        Some(link) => {
            let copied = link.clone();
            view! {
                div(class="space-y-1/2") {
                    div(class="flex items-center gap-1") {
                        input(class="field min-w-0 flex-1 text-sm", readonly=true, value=link)
                        button(
                            r#type="button",
                            class="btn btn-glass h-11 shrink-0",
                            on:click=move |_| crate::code::copy(store, copied.clone(), tr("The recovery link is copied.")),
                        ) { (icon("copy", "h-[18px] w-[18px]")) (tr("Copy")) }
                    }
                    p(class="hint mt-0") { (tr("It works once, for a day. Send it to them only, through a way you trust.")) }
                }
            }
        }
        None => view! {},
    };
    let updates = if may_grant_update {
        right(tr("May update"), tr("Updates and rolls back Polybius."), update_switch(store, id))
    } else {
        view! {}
    };
    let monitors = if may_grant_monitor {
        right(
            tr("May monitor the server"),
            tr("Sees the server's resources live: its processors, memory, disks, network and processes."),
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
                button(r#type="button", class="btn btn-small btn-glass shrink-0", title=tr("A link to make a new passkey, for someone who lost theirs"), on:click=make_recovery) {
                    (tr("Recovery link"))
                }
            }
            (recovery_part)
            div {
                span(class="label") { (count) }
                (chips)
            }
            ul(class="divide-y divide-border text-sm") { (updates) (monitors) }
        }
    }
}

/// Makes someone an admin, or no longer, the one deciding confirming it is them with one of their passkeys (the
/// admins).
fn set_admin(store: Store, id: Id, admin: bool, done: impl Fn() + 'static) {
    spawn_local(async move {
        let confirmed = match crate::passkeys::confirm().await {
            Ok(answer) => answer,
            Err(e) => {
                store.fail(e);
                done();
                return;
            }
        };
        let grant = AdminGrant { admin, password: String::new(), passkey: Some(confirmed) };
        match api::put::<Vec<Id>>(&format!("/api/admins/{id}"), &grant).await {
            Ok(ids) => {
                store.admins.set(ids);
                done();
            }
            Err(e) => store.fail(e),
        }
    });
}

/// Who is an admin (the admins only): access to the server itself, no role and no badge. Each admin, and Make an admin
/// for the people who are not; a change asks the one making it for their passkey, and the other admins are told. The
/// server's command line does the same.
pub fn admins_card(store: Store) -> View {
    let me = store.me_id();
    let admins = create_selector(move || store.admins.get_clone());
    let others = create_selector(move || {
        let admins = store.admins.get_clone();
        store.users.with(|all| all.iter().filter(|u| !u.is_agent && !admins.contains(&u.id)).map(|u| u.id).collect::<Vec<_>>())
    });
    // The change waiting for the passkey: whom, and whether they become an admin.
    let asking = create_signal(None::<(Id, bool)>);
    let busy = create_signal(false);
    let confirm = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        let Some((id, admin)) = asking.get_untracked() else { return };
        busy.set(true);
        set_admin(store, id, admin, move || {
            if asking.is_alive() {
                asking.set(None);
                busy.set(false);
            }
        });
    };
    let row = move |id: Id, admin: bool| {
        let (name, handle) = store.user(id).map(|u| (u.display_name, format!("@{}", u.username))).unwrap_or_default();
        let name_shown = if id == me { trf("{name} (you)", &[("name", &name)]) } else { name.clone() };
        let action = if admin && admins.with(Vec::len) <= 1 {
            view! {}
        } else {
            let (word, label) = if admin {
                (tr("Remove"), trf("{name} is an admin: no longer", &[("name", &name)]))
            } else {
                (tr("Make an admin"), trf("Make {name} an admin", &[("name", &name)]))
            };
            let title = label.clone();
            view! {
                button(r#type="button", class="btn btn-small btn-glass shrink-0", title=title, aria-label=label, on:click=move |_| {
                    asking.set(Some((id, !admin)));
                }) { (word) }
            }
        };
        view! {
            li(class="setting-row py-1/2") {
                span(class="flex min-w-0 items-center gap-1") {
                    (avatar(store, id, "h-8 w-8 text-[11px]"))
                    span(class="min-w-0 leading-tight") {
                        span(class="block truncate font-medium") { (name_shown) }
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
            if admin {
                trf("Make {name} an admin?", &[("name", &name)])
            } else {
                trf("{name} will no longer be an admin.", &[("name", &name)])
            }
        })
    };
    let content = view! {
        div {
            span(class="label") { (tr("Admins")) }
            ul(class="divide-y divide-border text-sm") {
                Keyed(list=admins, view=move |id| row(id, true), key=|id| *id)
            }
        }
        (if others.with(Vec::is_empty) {
            view! {}
        } else {
            view! {
                div {
                    span(class="label") { (tr("Everyone else")) }
                    ul(class="divide-y divide-border text-sm") {
                        Keyed(list=others, view=move |id| row(id, false), key=|id| *id)
                    }
                }
            }
        })
        (match question() {
            Some(question) => view! {
                form(class="space-y-1 rounded bg-[var(--hover)] p-1", on:submit=confirm) {
                    p(class="text-sm") { (question) " " (tr("The other admins are told.")) }
                    div(class="flex justify-end gap-1") {
                        button(r#type="button", class="btn", on:click=move |_| asking.set(None)) { (tr("Cancel")) }
                        button(r#type="submit", class="btn btn-primary", disabled=move || busy.get()) {
                            (crate::ui::icon("key", "h-[18px] w-[18px]")) (tr("Confirm with my passkey"))
                        }
                    }
                }
            },
            None => view! {},
        })
        p(class="hint") {
            (with_code(
                tr("On the server, whoever holds it does the same: {list} lists the admins, {grant} makes one, and {revoke} \
                    takes it back. There is always one at least."),
                &[
                    ("list", "polybius admin".to_owned()),
                    ("grant", "polybius admin grant USERNAME".to_owned()),
                    ("revoke", "polybius admin revoke USERNAME".to_owned()),
                ],
            ))
        }
    };
    card(
        tr("Admins"),
        tr(
            "Only the admins see this. An admin reaches the server itself: its terminal, updates, backups, build folders and address. It is no role, and shows nowhere.",
        ),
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
            removed: false,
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
        // Several agents, each listed; one a head removed is not.
        let gone = User { removed: true, ..party(6, Role::Agent) };
        let users = [party(1, Role::Head), party(3, Role::Agent), party(5, Role::Agent), gone];
        assert_eq!(listed(&users, 1, Role::Agent), [3, 5]);
    }

    #[test]
    fn channels_are_counted_in_words() {
        assert_eq!(in_channels(0), "In no channel");
        assert_eq!(in_channels(1), "In 1 channel");
        assert_eq!(in_channels(4), "In 4 channels");
    }
}
