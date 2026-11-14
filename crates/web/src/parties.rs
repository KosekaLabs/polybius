//! The parties: everyone in the workspace, person or agent, each with a role (`admin`, `agent` or `member`) shown in a
//! small tag beside their name. The sidebar lists them, oneself first (one's notes to self), each opening one's direct
//! conversation with them (as does the + beside them, from a search), with what each
//! is doing wherever it happens (never where): a person typing, recording or attaching a file, and online, away or last
//! seen; an agent thinking, its step where one may see it, its subagents running, and Stop for whoever may stop its
//! work. In a conversation, what people do there shows above one's editable bubble, unless their live draft shows it;
//! an agent's thinking never does.

use gloo_timers::callback::Interval;
use polybius_protocol::{
    Activity, AgentJob, Channel, ChannelKind, Event, Id, NewDirect, PartyStatus, Presence, Role, StopAgent,
};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    store::{Dialog, Screen, Store},
    ui::{avatar, icon, input_value},
};

/// A role, small and quiet beside a name.
pub fn role_tag(role: Role) -> View {
    view! { span(class="role-tag") { (role.label()) } }
}

/// A party's role tag, as their profile says now (nothing for someone unknown).
pub fn role_tag_of(store: Store, user_id: Id) -> View {
    let role = create_selector(move || store.user(user_id).map(|u| u.role()));
    view! {
        (match role.get() {
            Some(role) => role_tag(role),
            None => view! {},
        })
    }
}

/// A party's picture, with a dot when a person is here: online, or away. None when they are offline, nor for an agent.
pub fn face(store: Store, user_id: Id, size: &'static str) -> View {
    let presence = create_selector(move || {
        if store.user(user_id).is_none_or(|u| u.is_agent) {
            return Presence::Offline;
        }
        store.statuses.with(|all| all.get(&user_id).map(|s| s.presence).unwrap_or_default())
    });
    let picture = avatar(store, user_id, size);
    view! {
        span(class="relative inline-flex flex-none") {
            (picture)
            (match presence.get() {
                Presence::Online => view! { span(class="presence online", aria-hidden="true") },
                Presence::Away => view! { span(class="presence away", aria-hidden="true") },
                Presence::Offline => view! {},
            })
        }
    }
}

/// The time now, renewed every half a minute while the view that asks for it lives (for "last seen 5 minutes ago").
pub fn clock() -> ReadSignal<f64> {
    let now = create_signal(js_sys::Date::now());
    let ticker = Interval::new(30_000, move || {
        if now.is_alive() {
            now.set(js_sys::Date::now());
        }
    });
    on_cleanup(move || drop(ticker));
    *now
}

/// How long ago a moment was, in words.
pub fn ago(now: f64, then: i64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let minutes = ((now - then as f64) / 60_000.0).max(0.0);
    let plural = |n: f64, one: &str| {
        #[allow(clippy::cast_possible_truncation)]
        let n = n.floor() as i64;
        if n == 1 { format!("1 {one} ago") } else { format!("{n} {one}s ago") }
    };
    if minutes < 1.0 {
        "just now".to_owned()
    } else if minutes < 60.0 {
        plural(minutes, "minute")
    } else if minutes < 24.0 * 60.0 {
        plural(minutes / 60.0, "hour")
    } else if minutes < 48.0 * 60.0 {
        "yesterday".to_owned()
    } else if minutes < 30.0 * 24.0 * 60.0 {
        plural(minutes / (24.0 * 60.0), "day")
    } else if minutes < 365.0 * 24.0 * 60.0 {
        plural(minutes / (30.0 * 24.0 * 60.0), "month")
    } else {
        plural(minutes / (365.0 * 24.0 * 60.0), "year")
    }
}

/// Whether a person is here, in words: `Online`, `Away`, `Last seen 5 minutes ago`, or `Offline`.
pub fn presence_words(status: Option<&PartyStatus>, now: f64) -> String {
    match status.map(|s| (s.presence, s.last_seen)) {
        Some((Presence::Online, _)) => "Online".to_owned(),
        Some((Presence::Away, _)) => "Away".to_owned(),
        Some((Presence::Offline, Some(at))) => format!("Last seen {}", ago(now, at)),
        _ => "Offline".to_owned(),
    }
}

/// What someone is doing, in words that follow their name.
fn doing(activity: Activity) -> &'static str {
    match activity {
        Activity::Typing => "typing",
        Activity::Recording => "recording",
        Activity::Attaching => "attaching a file",
    }
}

/// The line under a party's name in the sidebar, if they are doing anything: what a person (or, later, an agent writing
/// through a draft) is doing, else an agent's work: its step when one may see it (else that it thinks), and how many of
/// its subagents run.
pub fn status_line(status: Option<&PartyStatus>, step: Option<&str>) -> Option<String> {
    let status = status?;
    if let Some(activity) = status.activity {
        let mut words = doing(activity).to_owned();
        if let Some(first) = words.get_mut(..1) {
            first.make_ascii_uppercase();
        }
        return Some(format!("{words}…"));
    }
    let mut parts = Vec::new();
    if status.thinking {
        parts.push(step.filter(|s| !s.is_empty()).map_or_else(|| "Thinking".to_owned(), str::to_owned));
    }
    match status.subagents {
        0 => {}
        1 => parts.push("1 subagent".to_owned()),
        n => parts.push(format!("{n} subagents")),
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// What people are doing in a place, in words: `Amon is typing…`, `Amon and Kai are typing…`, `Ada is recording…`.
/// Each person shows once, with what shows first (recording, then attaching, then typing).
pub fn describe(people: &[(String, Activity)]) -> Option<String> {
    let mut each: Vec<(String, Activity)> = Vec::new();
    for (name, activity) in people {
        match each.iter_mut().find(|(n, _)| n == name) {
            Some(known) => known.1 = known.1.max(*activity),
            None => each.push((name.clone(), *activity)),
        }
    }
    let mut phrases = Vec::new();
    for activity in [Activity::Recording, Activity::Attaching, Activity::Typing] {
        let names: Vec<&str> = each.iter().filter(|(_, a)| *a == activity).map(|(n, _)| n.as_str()).collect();
        let who = match names.as_slice() {
            [] => continue,
            [one] => format!("{one} is"),
            [first, second] => format!("{first} and {second} are"),
            [first, second, third] => format!("{first}, {second} and {third} are"),
            many => format!("{} people are", many.len()),
        };
        phrases.push(format!("{who} {}…", doing(activity)));
    }
    (!phrases.is_empty()).then(|| phrases.join(" · "))
}

/// One's direct conversation with someone, once there is one.
fn direct_with(store: Store, user_id: Id) -> Option<Id> {
    let me = store.me_id();
    store.channels.with(|cs| {
        cs.iter()
            .find(|c| {
                c.kind == ChannelKind::Direct
                    && c.members.contains(&user_id)
                    && c.members.iter().all(|m| *m == me || *m == user_id)
            })
            .map(|c| c.id)
    })
}

/// Opens one's direct conversation with someone, starting it if there is none yet.
fn open_direct(store: Store, user_id: Id) {
    if let Some(id) = direct_with(store, user_id) {
        store.open(id);
        return;
    }
    spawn_local(async move {
        match api::post::<Channel>("/api/directs", &NewDirect { user_id }).await {
            Ok(channel) => {
                store.apply(Event::ChannelUpdated(channel.clone()));
                store.open(channel.id);
            }
            Err(e) => store.fail(e),
        }
    });
}

/// Stop, for the agent's pieces of work that `which` picks, among those the person may stop (the ones they asked for;
/// every one, for the admin): an icon (`compact`), or the word. None while there is nothing to stop.
pub fn stop_control(store: Store, which: impl Fn(&AgentJob) -> bool + Copy + 'static, compact: bool) -> View {
    let targets = create_selector(move || {
        let me = store.me_id();
        let admin = store.is_admin();
        store.jobs.with(|jobs| {
            jobs.iter()
                .filter(|j| which(j) && (admin || j.asker_id == me))
                .map(|j| (j.id, j.channel_id, j.thread_root))
                .collect::<Vec<_>>()
        })
    });
    // Once pressed, it stays pressed until the work it stopped has ended.
    let stopping = create_signal(false);
    create_effect(move || {
        let none = targets.with(Vec::is_empty);
        if none && stopping.get_untracked() {
            stopping.set(false);
        }
    });
    let stop = move |_| {
        let list = targets.get_clone_untracked();
        if list.is_empty() || stopping.get_untracked() {
            return;
        }
        if list.len() > 1 {
            let question = format!("Stop {} pieces of work?", list.len());
            let confirmed = web_sys::window().and_then(|w| w.confirm_with_message(&question).ok()).unwrap_or(false);
            if !confirmed {
                return;
            }
        }
        stopping.set(true);
        spawn_local(async move {
            for (id, channel_id, thread_root) in list {
                let form = StopAgent { channel_id, thread_root, id: Some(id) };
                if let Err(e) = api::post::<()>("/api/agent/stop", &form).await {
                    store.notice.set(Some(e.message));
                    if stopping.is_alive() {
                        stopping.set(false);
                    }
                }
            }
        });
    };
    view! {
        (if targets.with(Vec::is_empty) {
            view! {}
        } else if compact {
            view! {
                button(
                    r#type="button",
                    class="btn btn-icon btn-small btn-danger shrink-0",
                    aria-label="Stop the agent's work",
                    title=if stopping.get() { "Stopping" } else { "Stop the agent's work" },
                    disabled=stopping.get(),
                    on:click=stop,
                ) { (icon("bold/stop", "h-4 w-4")) }
            }
        } else {
            view! {
                button(
                    r#type="button",
                    class="btn btn-small btn-danger shrink-0",
                    aria-label="Stop the agent's work here",
                    title="Stop the agent's work here",
                    disabled=stopping.get(),
                    on:click=stop,
                ) {
                    (icon("bold/stop", "h-4 w-4"))
                    span(class="hidden sm:inline") { (if stopping.get() { "Stopping" } else { "Stop" }) }
                }
            }
        })
    }
}

/// What the agent's work one may see says while it waits for another piece of work to finish.
const WAITING: &str = "Waiting for another job to finish";

/// A party in the sidebar: their picture (with a dot when a person is here), their name and role, what they are doing,
/// a drop when their conversation with one has something new, and for an agent at work, Stop. Oneself is marked "you",
/// and opens one's notes to self.
fn party_row(store: Store, user_id: Id, now: ReadSignal<f64>) -> View {
    let direct = create_selector(move || direct_with(store, user_id));
    let name = create_selector(move || store.user(user_id).map(|u| u.display_name).unwrap_or_default());
    let agent = store.user(user_id).is_some_and(|u| u.is_agent);
    let myself = user_id == store.me_id();
    // The step shown is that of the agent's work one may see: one that works, else one that waits its turn.
    let step = create_selector(move || {
        store.jobs.with(|jobs| {
            let mine = |j: &&AgentJob| j.user_id == user_id;
            match jobs.iter().filter(mine).find(|j| !j.waiting) {
                Some(working) => Some(working.step.clone()),
                None => jobs.iter().any(|j| mine(&j)).then(|| WAITING.to_owned()),
            }
        })
    });
    let line = create_selector(move || {
        if myself {
            return Some("Notes to self".to_owned());
        }
        let step = step.get_clone();
        let line = store.statuses.with(|all| status_line(all.get(&user_id), step.as_deref()));
        line.or_else(|| step.filter(|s| s == WAITING))
    });
    let tip = move || {
        if myself {
            "Your notes to self".to_owned()
        } else if agent {
            let step = step.get_clone().filter(|s| !s.is_empty());
            let thinking = store.statuses.with(|all| all.get(&user_id).is_some_and(|s| s.thinking));
            match (thinking, step) {
                (true, Some(step)) => format!("Thinking: {step}"),
                (true, None) => "Thinking".to_owned(),
                _ => "Agent".to_owned(),
            }
        } else {
            let at = now.get();
            store.statuses.with(|all| presence_words(all.get(&user_id), at))
        }
    };
    let active = move || direct.get().is_some_and(|id| store.current.get() == Some(id) && store.screen.get() == Screen::Chat);
    let unread =
        move || direct.get().is_some_and(|id| store.unread.with(|u| u.contains(&id)) && store.current.get() != Some(id));
    let class = move || match (active(), unread()) {
        (true, _) => "row-pill party-row active",
        (false, true) => "row-pill party-row unread",
        (false, false) => "row-pill party-row",
    };
    let picture = face(store, user_id, "h-6 w-6 text-[10px]");
    let tag = if myself {
        view! { span(class="role-tag") { "you" } }
    } else {
        role_tag_of(store, user_id)
    };
    let stop = if agent {
        stop_control(store, move |j| j.user_id == user_id, true)
    } else {
        view! {}
    };
    view! {
        div(class="flex items-center gap-1/3") {
            button(
                r#type="button",
                class=class,
                title=tip,
                aria-current=move || if active() { "page" } else { "false" },
                on:click=move |_| open_direct(store, user_id),
            ) {
                (picture)
                span(class="min-w-0 flex-1 leading-tight") {
                    span(class="flex min-w-0 items-center gap-1/2") {
                        span(class="truncate") { (name.get_clone()) }
                        (tag)
                    }
                    (match line.get_clone() {
                        Some(text) => view! { span(class="party-line") { (text) } },
                        None => view! {},
                    })
                }
                (if unread() { view! { span(class="dot") } } else { view! {} })
            }
            (stop)
        }
    }
}

/// The sidebar's parties: oneself first, then the agents, then the people by name; and a + to start a conversation
/// from a search.
pub fn parties_section(store: Store) -> View {
    let now = clock();
    let parties = create_selector(move || {
        let me = store.me_id();
        let mut list: Vec<(u8, String, Id)> = store.users.with(|us| {
            us.iter()
                .map(|u| (if u.id == me { 0 } else { 1 + u8::from(!u.is_agent) }, u.display_name.to_lowercase(), u.id))
                .collect()
        });
        list.sort();
        list.into_iter().map(|(_, _, id)| id).collect::<Vec<_>>()
    });
    let alone = create_selector(move || {
        let me = store.me_id();
        store.users.with(|us| us.iter().all(|u| u.id == me))
    });
    view! {
        div(class="flex items-center justify-between pt-2 pb-1/2") {
            span(class="section-label") { "Parties" }
            button(
                r#type="button",
                class="btn btn-icon btn-small",
                aria-label="New conversation",
                title="New conversation",
                on:click=move |_| store.dialog.set(Some(Dialog::NewDirect)),
            ) { (icon("add-circle", "h-[18px] w-[18px]")) }
        }
        div(class="space-y-1/5") {
            Keyed(list=parties, view=move |id| party_row(store, id, now), key=|id| *id)
            (if alone.get() {
                view! { p(class="px-1 py-1 text-xs text-faint") { "No one else yet: the admin invites people in." } }
            } else {
                view! {}
            })
        }
    }
}

/// Starting a direct conversation from a search: the agents first, then people by name, oneself last (notes to self).
pub fn new_conversation(store: Store) -> View {
    let query = create_signal(String::new());
    let people = create_memo(move || {
        let me = store.me_id();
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
        store.dialog.set(None);
        open_direct(store, user_id);
    };
    view! {
        div(class="space-y-1") {
            input(class="field", placeholder="Search people", autocomplete="off", on:input=move |e: web_sys::Event| query.set(input_value(&e)))
            div(class="space-y-1/5") {
                Keyed(
                    list=people,
                    view=move |id| crate::channels::person_pill(store, id, || false, move || start(id)),
                    key=|id| *id,
                )
            }
        }
    }
}

/// What others are doing in a place (a conversation, or a thread in it), above its editable bubble: those whose draft
/// shows there say it themselves, in their own bubble.
pub fn here(store: Store, channel_id: Id, thread_root: Option<Id>) -> View {
    let words = create_selector(move || {
        let me = store.me_id();
        let drafting = store.shared_drafts.with(|all| crate::drafts::writers_in(all, channel_id, thread_root, me));
        let doing: Vec<(Id, Activity)> = store.activities.with(|all| {
            all.iter()
                .filter(|a| a.channel_id == channel_id && a.thread_root == thread_root && a.user_id != me)
                .filter(|a| !drafting.contains(&a.user_id))
                .map(|a| (a.user_id, a.activity))
                .collect()
        });
        let named: Vec<(String, Activity)> =
            doing.into_iter().filter_map(|(id, activity)| store.user(id).map(|u| (u.display_name, activity))).collect();
        describe(&named)
    });
    view! {
        div(aria-live="polite") {
            (match words.get_clone() {
                Some(text) => view! {
                    div(class="spawn mb-1/2 flex items-center gap-1/2 pl-2 text-xs text-muted") {
                        span(class="thinking-dots shrink-0", aria-hidden="true") { i() i() i() }
                        span(class="truncate") { (text) }
                    }
                },
                None => view! {},
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: f64 = 60_000.0;

    #[test]
    fn how_long_ago() {
        let now = 1_000.0 * 24.0 * 60.0 * MINUTE;
        #[allow(clippy::cast_possible_truncation)]
        let then = |minutes: f64| (now - minutes * MINUTE) as i64;
        assert_eq!(ago(now, then(0.2)), "just now");
        assert_eq!(ago(now, then(1.0)), "1 minute ago");
        assert_eq!(ago(now, then(5.5)), "5 minutes ago");
        assert_eq!(ago(now, then(60.0)), "1 hour ago");
        assert_eq!(ago(now, then(23.0 * 60.0)), "23 hours ago");
        assert_eq!(ago(now, then(30.0 * 60.0)), "yesterday");
        assert_eq!(ago(now, then(3.0 * 24.0 * 60.0)), "3 days ago");
        assert_eq!(ago(now, then(65.0 * 24.0 * 60.0)), "2 months ago");
        assert_eq!(ago(now, then(800.0 * 24.0 * 60.0)), "2 years ago");
        // (A clock a little behind the server's is not in the future.)
        assert_eq!(ago(now, then(-2.0)), "just now");
    }

    #[test]
    fn presence_in_words() {
        let status = |presence, last_seen| PartyStatus { user_id: 1, presence, last_seen, ..PartyStatus::default() };
        assert_eq!(presence_words(Some(&status(Presence::Online, Some(0))), 0.0), "Online");
        assert_eq!(presence_words(Some(&status(Presence::Away, None)), 0.0), "Away");
        assert_eq!(presence_words(Some(&status(Presence::Offline, Some(0))), 7.0 * MINUTE), "Last seen 7 minutes ago");
        assert_eq!(presence_words(Some(&status(Presence::Offline, None)), 0.0), "Offline");
        assert_eq!(presence_words(None, 0.0), "Offline");
    }

    #[test]
    fn lines_under_names() {
        let typing = PartyStatus { activity: Some(Activity::Typing), ..PartyStatus::default() };
        assert_eq!(status_line(Some(&typing), None).as_deref(), Some("Typing…"));
        let attaching = PartyStatus { activity: Some(Activity::Attaching), ..PartyStatus::default() };
        assert_eq!(status_line(Some(&attaching), None).as_deref(), Some("Attaching a file…"));
        let thinking = PartyStatus { thinking: true, ..PartyStatus::default() };
        assert_eq!(status_line(Some(&thinking), None).as_deref(), Some("Thinking"));
        assert_eq!(status_line(Some(&thinking), Some("Running cargo test")).as_deref(), Some("Running cargo test"));
        let both = PartyStatus { thinking: true, subagents: 2, ..PartyStatus::default() };
        assert_eq!(status_line(Some(&both), Some("")).as_deref(), Some("Thinking · 2 subagents"));
        let tasks = PartyStatus { subagents: 1, ..PartyStatus::default() };
        assert_eq!(status_line(Some(&tasks), Some("Reading a file")).as_deref(), Some("1 subagent"));
        assert_eq!(status_line(Some(&PartyStatus::default()), None), None);
        assert_eq!(status_line(None, None), None);
    }

    #[test]
    fn what_people_do_here() {
        let one = |name: &str, activity| (name.to_owned(), activity);
        assert_eq!(describe(&[]), None);
        assert_eq!(describe(&[one("Amon", Activity::Typing)]).as_deref(), Some("Amon is typing…"));
        assert_eq!(
            describe(&[one("Amon", Activity::Typing), one("Kai", Activity::Typing)]).as_deref(),
            Some("Amon and Kai are typing…")
        );
        // Each person once, with what shows first.
        assert_eq!(
            describe(&[one("Amon", Activity::Typing), one("Amon", Activity::Recording), one("Kai", Activity::Attaching)])
                .as_deref(),
            Some("Amon is recording… · Kai is attaching a file…")
        );
        let many: Vec<(String, Activity)> = ["A", "B", "C", "D"].iter().map(|n| one(n, Activity::Typing)).collect();
        assert_eq!(describe(&many).as_deref(), Some("4 people are typing…"));
    }
}
