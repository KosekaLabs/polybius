//! The heads' two cards of the settings for the workspace's parties: the agents (their pictures, names and rights, and
//! their work under way, which a head stops there) and the people (who they are, their role, the channels they are in
//! and lead, and their rights); and the admins' card of who is an admin. One is in no list: one's profile is one's own
//! card. Each control shows only to whoever may use it, by the rules the server checks every change with (`access`):
//! the heads make heads, grant the lead and set the agents; the admins grant update (root on the server alone makes an admin); watching the server is
//! granted by an admin, or passed on by a head an admin let watch it.
//!
//! Stop is here, and only here: each agent's stops all its work under way at once, in every conversation (its turns,
//! waiting ones included, and the subagents they run), with no question first, and a line says what it stopped; with
//! several agents, Stop all agents does the same for each. What a stop cuts short is answered as stopped, and never
//! runs again after a restart.

use gloo_timers::callback::Interval;
use polybius_protocol::{
    AgentWork, Channel, ChannelName, EditParty, Event, HeadGrant, Id, NewAgent, PartyChannels, RemoveAgent,
    RenameAgent, Role, StoppedWork, User, access::Act,
};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{plural, pluralf, tr, trf},
    settings::{card, picked_file, square_picture},
    store::Store,
    ui::{avatar, icon, with_code},
    updates::update_switch,
};

/// How often the Agents card asks where the agents' work stands while it is in sight, in milliseconds: work that waits
/// its turn, or a background command alone, changes no status it would hear of sooner.
const WORK_EVERY_MS: u32 = 3_000;

/// The parties listed in a card, in the order they joined: the agents (`Role::Agent`), or the people, heads and members
/// alike (any other), never `me`, whose profile is their own card.
pub(crate) fn listed(users: &[User], me: Option<Id>, role: Role) -> Vec<Id> {
    let agents = role == Role::Agent;
    users.iter().filter(|u| Some(u.id) != me && u.is_agent == agents && !u.removed).map(|u| u.id).collect()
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
                // (In a fixed order, whatever the map's, so that the same work compares the same.)
                busy.sort_unstable_by(|a, b| a.0.fixed_order(&b.0));
                busy
            })
        });
        // (Asked first as it is made, then while its place shows: the Parties card, an agent's profile.)
        create_effect(move || {
            agents_busy.track();
            store.screen.track();
            store.pane.track();
            if work.card.try_get().is_none() || crate::ui::shown(work.card) {
                work.refresh();
            }
        });
        let ticker = Interval::new(WORK_EVERY_MS, move || {
            if work.list.is_alive() && crate::ui::shown(work.card) {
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
            .unwrap_or(AgentWork { user_id: agent, places: 0, stopping: 0 })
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

/// A head starts an agent's session anew: its one session goes on whichever place it is asked in, and only this starts
/// another (it keeps failing, or its conversation is broken). Asked twice, as it cannot be undone: the next request
/// then begins a new conversation, from the agent's memory and its open requests.
fn new_session_button(store: Store, id: Id) -> View {
    let armed = create_signal(false);
    let sending = create_signal(false);
    let done = create_signal(false);
    let start = move |_| {
        if sending.get_untracked() {
            return;
        }
        if !armed.get_untracked() {
            armed.set(true);
            done.set(false);
            return;
        }
        sending.set(true);
        spawn_local(async move {
            let started = api::post::<()>(&format!("/api/agents/{id}/session/new"), &()).await;
            if !sending.is_alive() {
                return;
            }
            sending.set(false);
            armed.set(false);
            match started {
                Ok(()) => done.set(true),
                Err(e) => store.fail(e),
            }
        });
    };
    let label = move || {
        if done.get() {
            tr("Started anew")
        } else if armed.get() {
            tr("Start it anew?")
        } else {
            tr("Start a new session")
        }
    };
    view! {
        button(
            r#type="button",
            class=move || if armed.get() { "btn btn-danger" } else { "btn" },
            disabled=move || sending.get(),
            on:click=start,
        ) { (label()) }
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

/// Everyone in the workspace (whoever may see them): each party's picture, name, handle and role, a press away from
/// its profile, where its settings are (`party_settings`), for whoever may change them. For the heads, Stop all agents
/// (with several at work) and a new agent.
pub fn parties_card(store: Store) -> View {
    let me = store.me_id();
    let people = create_selector(move || store.users.with(|all| listed(all, me, Role::Member)));
    let agents = create_selector(move || store.users.with(|all| listed(all, me, Role::Agent)));
    let manages_agents = untrack(|| store.may(Act::ManageAgent));
    let work = Work::follow(store);
    let several = create_selector(move || agents.with(|all| all.len() > 1));
    let row = move |id: Id| {
        let who = create_selector(move || store.user(id).map(|u| (u.display_name, format!("@{}", u.username))).unwrap_or_default());
        view! {
            li {
                button(
                    r#type="button",
                    class="party-row",
                    title=tr("Its profile and settings"),
                    on:click=move |_| open_settings(store, id),
                ) {
                    (avatar(store, id, "h-9 w-9"))
                    span(class="min-w-0 flex-1 text-left leading-tight") {
                        span(class="flex min-w-0 items-center gap-1/2") {
                            span(class="truncate font-medium") { (who.with(|(name, _)| name.clone())) }
                            (crate::parties::role_tag_of(store, id))
                        }
                        span(class="block truncate text-xs text-faint") { (who.with(|(_, handle)| handle.clone())) }
                    }
                    (icon("alt-arrow-right", "h-4 w-4 text-faint"))
                }
            }
        }
    };
    let content = view! {
        (if manages_agents && several.get() { stop_all_row(store, work) } else { view! {} })
        div {
            span(class="label") { (tr("People")) }
            (if people.with(Vec::is_empty) {
                view! { p(class="hint mt-0") { (tr("No one else is in the workspace yet. Invite someone in the Workspace card.")) } }
            } else {
                view! {}
            })
            ul(class="party-list") { Keyed(list=people, view=row, key=|id| *id) }
        }
        div {
            span(class="label") { (tr("Agents")) }
            (if agents.with(Vec::is_empty) {
                view! { p(class="hint mt-0") { (tr("No agent is in the workspace.")) } }
            } else {
                view! {}
            })
            ul(class="party-list") { Keyed(list=agents, view=row, key=|id| *id) }
        }
        (if manages_agents { new_agent(store) } else { view! {} })
    };
    let card = card(tr("Parties"), tr("The people and agents here. Each one's settings are in its profile."), content);
    view! { div(r#ref=work.card) { (card) } }
}

/// Opens a party's profile, on its settings.
pub fn open_settings(store: Store, id: Id) {
    crate::parties::open_profile(store, id);
    // (Once the profile is in: its settings are at its end.)
    gloo_timers::callback::Timeout::new(400, move || {
        let target = web_sys::window().and_then(|w| w.document()).and_then(|d| d.get_element_by_id(&format!("settings-of-{id}")));
        if let Some(target) = target {
            let options = web_sys::ScrollIntoViewOptions::new();
            options.set_behavior(web_sys::ScrollBehavior::Smooth);
            options.set_block(web_sys::ScrollLogicalPosition::Start);
            target.scroll_into_view_with_scroll_into_view_options(&options);
        }
    })
    .forget();
}

/// A party's settings, at the end of its profile, for whoever may change them: an agent's (the heads: its picture,
/// name, handle and bio, its work and its Stop, its rights, wake-ups, usage and memory) or a person's (the heads: their
/// role, their channels and the crowns that make them a lead there, a recovery link). Nothing for anyone else, nor on
/// one's own profile (one's own settings are one's own).
pub fn party_settings(store: Store, id: Id) -> View {
    let (agent, me) = (store.user(id).is_some_and(|u| u.is_agent), store.me_id());
    let may = untrack(|| if agent { store.may(Act::ManageAgent) } else { store.may(Act::SeeParties) });
    if !may || Some(id) == me {
        return view! {};
    }
    let body = if agent {
        let work = Work::follow(store);
        view! { div(r#ref=work.card) { (agent_row(store, id, work)) } }
    } else {
        person_settings(store, id)
    };
    view! {
        section(id=format!("settings-of-{id}"), class="glass pane space-y-2 p-2 sm:p-2") {
            h2(class="text-lg font-semibold tracking-tight") { (tr("Settings")) }
            (body)
        }
    }
}

/// Making another agent (the heads): its name and its handle. It answers from where the server's configuration says,
/// with its own folders, memory, sessions and rights, and signs in to its harness's account (Claude, ChatGPT, Google) in
/// its setup, or is given a provider there.
fn new_agent(store: Store) -> View {
    let open = create_signal(false);
    let name = create_signal(String::new());
    let handle = create_signal(String::new());
    let busy = create_signal(false);
    // (The handle follows the name until it is typed itself.)
    let typed = create_signal(false);
    let harness = create_signal("polybius".to_owned());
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
        let form = NewAgent { name: name.get_clone(), username: handle.get_clone(), harness: Some(harness.get_clone()) };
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
    // What it works through: an API (Polybius's own harness), or its maker's account (Claude Code, Codex, Antigravity).
    let harnesses = move || {
        let options = polybius_protocol::HarnessKind::ALL
            .map(|kind| (kind.id().to_owned(), crate::settings::harness_label(kind.id(), kind.name())))
            .to_vec();
        crate::ui::choice(options, move || Some(harness.get_clone()), move |id| harness.set(id), "", tr("Harness"), tr("Harness"))
    };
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
                    p(class="hint") { (tr("How people mention it, as @handle: lowercase letters, digits, dots, hyphens and underscores. It gets its own folders, memory, session and rights.")) }
                    div {
                        span(class="label") { (tr("Harness")) }
                        div(class="flex flex-wrap gap-1/2") { (harnesses()) }
                        p(class="hint") { (move || match harness.with(|h| polybius_protocol::HarnessKind::of(h).and_then(|kind| kind.account())) {
                            None => tr("Once it is made, set up its provider, its key and its model in its setup.").to_owned(),
                            Some(account) => trf("Once it is made, sign it in to its own {account} account in its setup.", &[("account", &account)]),
                        }) }
                    }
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

/// One agent: its picture (added, changed or removed), its name, its handle and its bio (one Save), its work under way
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
    let remove_picture = move || {
        spawn_local(async move {
            match api::delete::<User>(&format!("/api/parties/{id}/avatar")).await {
                Ok(user) => take(user),
                Err(e) => store.fail(e),
            }
        });
    };
    // Its handle (the first agent's too: the server's configuration only gave it its first).
    let saved_handle = create_selector(move || store.user(id).map(|u| u.username).unwrap_or_default());
    let handle = create_signal(saved_handle.get_clone_untracked());
    create_effect(move || {
        let now = saved_handle.get_clone();
        handle.set(now);
    });
    let handle_changed = move || handle.with(|h| saved_handle.with(|s| h.trim().trim_start_matches('@') != s));
    // One Save for its name, handle and bio: what changed is saved.
    let save = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        let party = (changed() || bio_changed()).then(|| EditParty {
            display_name: changed().then(|| name.get_clone()),
            bio: bio_changed().then(|| bio.get_clone()),
            username: None,
        });
        let rename = handle_changed().then(|| RenameAgent { username: handle.get_clone() });
        spawn_local(async move {
            if let Some(form) = party {
                match api::patch::<User>(&format!("/api/parties/{id}"), &form).await {
                    Ok(user) => {
                        if name.is_alive() {
                            name.set(user.display_name.clone());
                            bio.set(user.bio.clone());
                        }
                        take(user);
                    }
                    Err(e) => return store.fail(e),
                }
            }
            if let Some(form) = rename {
                match api::patch::<User>(&format!("/api/agents/{id}"), &form).await {
                    Ok(user) => {
                        store.notice.set(Some(trf("It is now @{handle}.", &[("handle", &user.username)])));
                        take(user);
                    }
                    Err(e) => store.fail(e),
                }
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
    // (Updating shows only to whoever may grant it, an admin. What it reaches of the server is in the server's part of
    // the settings: `agents_server_card`.)
    let may_grant_update = untrack(|| store.may(Act::GrantUpdate));
    let updates = if may_grant_update {
        right(
            tr("May update"),
            tr("Updates and rolls back Polybius, only when someone with a terminal on the server asks it."),
            update_switch(store, id),
        )
    } else {
        view! {}
    };
    let subagents = right(
        tr("Subagents at once"),
        tr(
            "From 1, with no upper limit, for all its work together (never below one: each ticket is reviewed by a subagent before it is closed). It is told at each turn, and Polybius refuses more; a lower number stops none already running.",
        ),
        crate::subagents::limit_stepper(store, id),
    );
    let archiving = right(
        tr("Archive files and folders"),
        tr(
            "Gives it a tool that moves a file or a folder of a channel's repository into the server's archive, for the people who may change that channel.",
        ),
        crate::agent_access::archiving_switch(store, id),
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
            "How long its session may run at a stretch. Near it, its session at work is told to round things up; at it, to finish, and it is closed 10 minutes later (its next request resumes it).",
        ),
        crate::session_limit::limit_menu(store, id),
    );
    let context = right(
        tr("Context window"),
        tr(
            "The context its model works in. Its harness compacts its session before it is full: the older part of the conversation is replaced with a summary that keeps the requests still open, and the session goes on.",
        ),
        crate::context_window::window_menu(store, id),
    );
    let idle = right(
        tr("Compaction"),
        tr(
            "Past this context, its session is compacted: its harness compacts as it reaches it, and a Claude Code or Antigravity session whose turn ends past it with nothing left running is compacted then. Each turn reads the whole context again, so a smaller one costs less. From 100K to 1M; until set, 128K for Antigravity, 256K for Claude Code, 250K for the others.",
        ),
        crate::context_window::idle_stepper(store, id),
    );
    let fresh = right(
        tr("Its session"),
        tr(
            "It has one session, whichever place it is asked in, which its harness compacts as it fills. If it keeps failing, or its conversation is broken, start it anew: its next request begins a new conversation, from its memory and its open requests.",
        ),
        new_session_button(store, id),
    );
    let picture = crate::ui::picture_editor(
        avatar(store, id, "h-24 w-24"),
        move || if has_picture.get() { tr("Change the picture").to_string() } else { tr("Add a picture").to_string() },
        move || has_picture.get(),
        move || uploading.get(),
        on_picture,
        remove_picture,
    );
    let harness = create_signal(None::<String>);
    let wake_ups = crate::wakeups::section(store, id);
    let local_prompt = crate::local_prompt::section(store, id);
    let usage = crate::usage::section(store, id, harness);
    let archived = crate::archived_reading::section(store, id);
    let memory = crate::memory::agent_section(store, id);
    view! {
        div(class="space-y-2") {
            form(class="space-y-1", on:submit=save) {
                div(class="identity") {
                    (picture)
                    div(class="identity-fields") {
                        div(class="identity-names") {
                            label(class="block min-w-0") {
                                span(class="label") { (tr("Name")) }
                                input(class="field", maxlength="64", bind:value=name)
                            }
                            label(class="block min-w-0", title=tr("How people mention it, as @handle. Its folders, memory and rights stay as they are.").to_string()) {
                                span(class="label") { (tr("Handle")) }
                                div(class="field handle-field") {
                                    span(aria-hidden="true") { "@" }
                                    input(maxlength="32", autocomplete="off", autocapitalize="none", bind:value=handle)
                                }
                            }
                        }
                        label(class="block") {
                            span(class="label") { (tr("Bio")) }
                            textarea(class="field", rows="3", maxlength="300", placeholder=tr("A few words about it…"), aria-invalid=move || bio_problem.get().is_some().to_string(), bind:value=bio)
                            (match bio_problem.get() {
                                Some(problem) => view! { p(class="hint text-record", aria-live="polite") { (problem) } },
                                None => view! { p(class="hint") { (tr("Shown on its profile, to everyone here.")) } },
                            })
                        }
                    }
                }
                div(class="form-foot") {
                    button(r#type="submit", class="btn btn-primary", disabled=move || !(changed() || bio_changed() || handle_changed()) || bio_problem.get().is_some() || name.with(|n| n.trim().is_empty())) { (tr("Save")) }
                }
            }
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
                ul(class="divide-y divide-border text-sm") { (updates) (subagents) (archiving) (foreground) (session) (context) (idle) (fresh) }
            }
            div {
                span(class="label") { (tr("Wake-ups")) }
                (wake_ups)
            }
            div {
                span(class="label") { (tr("Local system prompt")) }
                (local_prompt)
            }
            div {
                span(class="label") { (tr("Archived channels")) }
                (archived)
            }
            div {
                span(class="label") { (tr("Memory")) }
                (memory)
            }
            div {
                span(class="label mb-0") { (tr("Setup")) }
                (crate::settings::agent_setup(store, id, harness))
            }
            (if first.get() == Some(false) { remove_agent(store, id) } else { view! {} })
        }
    }
}

/// What each agent reaches of the server (the admins only, in the server's part of the settings): its graphics cards,
/// reading the server and the terminals (with its latest reads), and the server's folders in its container.
pub fn agents_server_card(store: Store) -> View {
    let me = store.me_id();
    let agents = create_selector(move || store.users.with(|all| listed(all, me, Role::Agent)));
    let row = move |id: Id| {
        let gpu = right(
            tr("Graphics cards"),
            tr(
                "Lets its commands run on the server's graphics cards (CUDA, Vulkan, wgpu). They are shared with whatever else runs on the server.",
            ),
            crate::agent_access::gpu_switch(store, id),
        );
        // Reading the server and the terminals, and for whom, with its latest reads below (an admin's to grant).
        let read = crate::server_read::ServerRead::follow(store, id);
        let reading_rights = view! {
            (right(
                tr("Read the server"),
                tr("Lists folders, reads text files and runs programs that only read, on the whole server beyond its container, as the server's user. Never a file of secrets, and secret-looking values are hidden. For an admin's requests."),
                read.read_switch(),
            ))
            (right(
                tr("Read terminals"),
                tr("Its terminal tool reads the server's terminals, a snapshot at a time, secret-looking values hidden, with no card. Off, it cannot read them."),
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
        };
        let reads = view! {
            div {
                span(class="label") { (tr("Server reads")) }
                (read.calls())
            }
        };
        let section = crate::agent_access::folders_section(store, id);
        let folders = view! {
            div {
                span(class="label") { (tr("Server folders")) }
                (section)
            }
        };
        let (name, handle) = store.user(id).map(|u| (u.display_name, format!("@{}", u.username))).unwrap_or_default();
        view! {
            li(class="space-y-2 py-2 first:pt-0 last:pb-0") {
                span(class="flex min-w-0 items-center gap-1") {
                    (avatar(store, id, "h-8 w-8"))
                    span(class="min-w-0 leading-tight") {
                        span(class="block truncate font-medium") { (name) }
                        span(class="block truncate text-xs text-faint") { (handle) }
                    }
                }
                ul(class="divide-y divide-border text-sm") { (gpu) (reading_rights) }
                (folders)
                (reads)
            }
        }
    };
    let content = view! {
        (if agents.with(Vec::is_empty) {
            view! { p(class="hint") { (tr("No agent is in the workspace.")) } }
        } else {
            view! {}
        })
        ul(class="divide-y divide-border") {
            Keyed(list=agents, view=row, key=|id| *id)
        }
    };
    card(
        tr("Agents' server access"),
        tr("Only the admins see this: what each agent reaches of the server beyond its container, from its next piece of work."),
        content,
    )
}

/// The people (the heads only): each one's picture, name, handle and role (with Make head, or Remove head), the channels
/// they are in and those they lead, and their rights.
/// A person's settings (the heads), in their profile: their channels, as the server lists them, followed as who is in
/// one's channels, or leads them, changes.
fn person_settings(store: Store, id: Id) -> View {
    let places = create_signal(None::<Vec<PartyChannels>>);
    // The channels one is in: their pictures show (only to their members), and who is in them changing asks again.
    let mine = create_selector(move || {
        store.channels.with(|all| all.iter().map(|c| (c.id, c.members.clone(), c.leads.clone())).collect::<Mine>())
    });
    create_effect(move || {
        mine.track();
        spawn_local(async move {
            match api::get::<Vec<PartyChannels>>("/api/parties").await {
                Ok(list) if places.is_alive() => places.set(Some(list)),
                Ok(_) => {}
                Err(e) => store.fail(e),
            }
        });
    });
    member_row(store, id, places, mine)
}

/// One's channels, as a person's settings follow them: each one's id, who is in it and who leads it.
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
                            listed.leads = leads;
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
        if !crate::ui::confirm(&question) {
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
                let leads = channel.leads;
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
    let (may_make_head, may_grant_update) = untrack(|| (store.may(Act::MakeHead), store.may(Act::GrantUpdate)));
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
        if !crate::ui::confirm(&question) {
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
        // (A person updates only from a terminal on the server: what this lets them is the Updates card.)
        right(
            tr("May update"),
            tr("Sees Polybius's updates in the server's settings, checks for them and chooses what is followed. Updating itself is done from a terminal on the server."),
            update_switch(store, id),
        )
    } else {
        view! {}
    };
    let may_recover = create_selector(move || {
        if store.may(Act::GrantAdmin) {
            return true;
        }
        if store.user(id).is_some_and(|u| u.may_update) {
            return false;
        }
        places.with(|all| {
            all.as_ref().is_some_and(|all| all.iter().find(|p| p.party == id).is_some_and(|p| p.may_recover))
        })
    });
    let recovery_button = move || {
        if !may_recover.get() {
            return view! {};
        }
        view! {
            button(r#type="button", class="btn btn-small btn-glass shrink-0", title=tr("A link to make a new passkey, for someone who lost theirs"), on:click=make_recovery) {
                (tr("Recovery link"))
            }
        }
    };
    view! {
        div(class="space-y-1") {
            div(class="flex items-center gap-1") {
                (avatar(store, id, "h-10 w-10"))
                span(class="min-w-0 flex-1 leading-tight") {
                    span(class="flex min-w-0 items-center gap-1/2") {
                        span(class="truncate font-medium") { (who.with(|(name, _)| name.clone())) }
                        (crate::parties::role_tag_of(store, id))
                    }
                    span(class="block truncate text-xs text-faint") { (who.with(|(_, handle)| handle.clone())) }
                }
                (head_button)
                (recovery_button)
            }
            (recovery_part)
            (if untrack(|| store.may(Act::RenameParty)) { person_handle(store, id) } else { view! {} })
            div {
                span(class="label") { (count) }
                (chips)
            }
            ul(class="divide-y divide-border text-sm") { (updates) }
        }
    }
}

/// A person's handle, as a head changes it: the same field as an agent's, with its Save.
fn person_handle(store: Store, id: Id) -> View {
    let saved = create_selector(move || store.user(id).map(|u| u.username).unwrap_or_default());
    let handle = create_signal(saved.get_clone_untracked());
    create_effect(move || {
        let now = saved.get_clone();
        handle.set(now);
    });
    let typed = move || handle.with(|h| h.trim().trim_start_matches('@').to_lowercase());
    let changed = move || saved.with(|s| typed() != *s && typed().chars().count() >= 2);
    let save = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        let form = EditParty { username: Some(typed()), ..EditParty::default() };
        spawn_local(async move {
            match api::patch::<User>(&format!("/api/parties/{id}"), &form).await {
                Ok(user) => {
                    store.notice.set(Some(trf("They are now @{handle}.", &[("handle", &user.username)])));
                    store.apply(Event::UserUpdated(user));
                }
                Err(e) => store.fail(e),
            }
        });
    };
    view! {
        form(class="flex items-end gap-1", on:submit=save) {
            label(class="block min-w-0 flex-1", title=tr("How people mention them, as @handle. Their old handle is free for anyone at once.").to_string()) {
                span(class="label") { (tr("Handle")) }
                div(class="field handle-field") {
                    span(aria-hidden="true") { "@" }
                    input(maxlength="32", autocomplete="off", autocapitalize="none", bind:value=handle)
                }
            }
            button(r#type="submit", class="btn btn-glass h-11 shrink-0", disabled=move || !changed()) { (tr("Save")) }
        }
    }
}

/// Who is an admin (the admins only): access to the server itself, no role and no badge. Only root on the server
/// makes one, or unmakes one (`sudo polybius admin grant|revoke USERNAME`), never the web app.
pub fn admins_card(store: Store) -> View {
    let me = store.me_id();
    let admins = create_selector(move || store.admins.get_clone());
    let row = move |id: Id| {
        let (name, handle) = store.user(id).map(|u| (u.display_name, format!("@{}", u.username))).unwrap_or_default();
        let name_shown = if Some(id) == me { trf("{name} (you)", &[("name", &name)]) } else { name };
        view! {
            li(class="setting-row py-1/2") {
                span(class="flex min-w-0 items-center gap-1") {
                    (avatar(store, id, "h-8 w-8"))
                    span(class="min-w-0 leading-tight") {
                        span(class="block truncate font-medium") { (name_shown) }
                        span(class="block truncate text-xs text-faint") { (handle) }
                    }
                }
            }
        }
    };
    let content = view! {
        ul(class="divide-y divide-border text-sm") {
            Keyed(list=admins, view=row, key=|id| *id)
        }
        p(class="hint") {
            (with_code(
                tr("Only root on the server makes an admin, or takes it back: {grant}, {revoke}; {list} lists them. There is \
                    always one at least."),
                &[
                    ("grant", "sudo polybius admin grant USERNAME".to_owned()),
                    ("revoke", "sudo polybius admin revoke USERNAME".to_owned()),
                    ("list", "polybius admin".to_owned()),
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
    use polybius_protocol::testing::u;

    fn party(n: i64, role: Role) -> User {
        User {
            id: u(n),
            username: format!("p{n}"),
            display_name: format!("P{n}"),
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
        assert_eq!(listed(&users, Some(u(1)), Role::Member), [u(2), u(4)]);
        assert_eq!(listed(&users, Some(u(2)), Role::Head), [u(1), u(4)]);
        assert_eq!(listed(&users, Some(u(1)), Role::Agent), [u(3)]);
        assert!(listed(&[party(1, Role::Head)], Some(u(1)), Role::Member).is_empty());
        // Several agents, each listed; one a head removed is not.
        let gone = User { removed: true, ..party(6, Role::Agent) };
        let users = [party(1, Role::Head), party(3, Role::Agent), party(5, Role::Agent), gone];
        assert_eq!(listed(&users, Some(u(1)), Role::Agent), [u(3), u(5)]);
    }

    #[test]
    fn channels_are_counted_in_words() {
        assert_eq!(in_channels(0), "In no channel");
        assert_eq!(in_channels(1), "In 1 channel");
        assert_eq!(in_channels(4), "In 4 channels");
    }
}
