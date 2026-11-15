//! The parties: everyone in the workspace, person or agent, each with a role (`admin`, `agent` or `member`) shown in a
//! small tag. The sidebar lists everyone but oneself (one's own element, at its bottom, opens one's notes to self),
//! each opening one's direct conversation with them (as does the + beside them, from a search). Beside each name, their
//! tag, and for an agent while subagents of its run, a tag of their number and a robot. Everyone's presence follows one
//! rule, people and agents alike (the server's, `presence.rs`): a green dot on the picture while they are online, a
//! grey one while they are idle, none while they are offline. Under the name, for a person who is here, small marks of
//! the devices they are on (a phone, a computer, or both, the phone first), then what they are doing wherever it
//! happens (never where): writing, recording or attaching a file, an agent thinking or using tools; else `Online`,
//! `Idle for 12 min` or `Last online 3 h ago`. Of someone writing, the server says only to whom, as one may know it:
//! to oneself ("Writing…"), to an agent ("Grinding…"), or anything else ("Chatting…"). For the admin, an agent at work
//! has Stop inside its entry. Each entry opens its party's profile (`profile.rs`) from a button shown on hover, at its end
//! (left of Stop, when Stop shows), or from a long press on a touch screen. In a conversation, what people do there
//! shows above one's editable bubble, unless their live draft shows it; an agent's work never does.

use gloo_timers::callback::Interval;
use polybius_protocol::{
    Activity, Channel, ChannelKind, Devices, Event, Id, NewDirect, PartyStatus, Presence, Role, StopAgent, WritingTo,
};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    store::{Dialog, Screen, Store},
    ui::{avatar, icon, input_value, ring_frame},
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

/// A party's picture, with a dot while they are here, person or agent: green while they are online, grey while they are
/// idle. None while they are offline.
pub fn face(store: Store, user_id: Id, size: &'static str) -> View {
    let presence =
        create_selector(move || store.statuses.with(|all| all.get(&user_id).map(|s| s.presence).unwrap_or_default()));
    let picture = avatar(store, user_id, size);
    view! {
        span(class="relative inline-flex flex-none") {
            (picture)
            (match presence.get() {
                Presence::Online => view! { span(class="presence online", aria-hidden="true") },
                Presence::Idle => view! { span(class="presence idle", aria-hidden="true") },
                Presence::Offline => view! {},
            })
        }
    }
}

/// The time now, renewed every half a minute while the view that asks for it lives (for "Idle for 12 min").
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

/// The whole minutes from a moment to now (none before it: a clock a little behind the server's).
fn minutes_since(now: f64, then: i64) -> i64 {
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    let minutes = ((now - then as f64) / 60_000.0).floor() as i64;
    minutes.max(0)
}

/// A length of time, in a few words: `12 min`, `2 h`, `1 day`, `3 days` (whole ones, rounded down).
fn short_span(minutes: i64) -> String {
    match minutes {
        ..60 => format!("{minutes} min"),
        60..1440 => format!("{} h", minutes / 60),
        1440..2880 => "1 day".to_owned(),
        _ => format!("{} days", minutes / 1440),
    }
}

/// How long a party has been idle, from when they were last active: `Idle for 12 min`, `Idle for 2 h`. (The server says
/// idle only after five minutes, so it never says less.)
fn idle_words(now: f64, last_active: Option<i64>) -> String {
    match last_active {
        Some(at) => format!("Idle for {}", short_span(minutes_since(now, at).max(5))),
        None => "Idle".to_owned(),
    }
}

/// A week, in minutes: from then on, when a party was last online is said by its date.
const WEEK_MINUTES: i64 = 7 * 24 * 60;

/// When a party was last online: `Last online just now` (under a minute), `Last online 3 h ago`, `Last online 2 days ago`,
/// then from a week on, its date: `Last online on 3 Nov` (with its year when it is not this year's). `offset` is the
/// time zone's offset, in minutes behind UTC.
fn last_online_words(now: f64, at: i64, offset: i64) -> String {
    match minutes_since(now, at) {
        0 => "Last online just now".to_owned(),
        minutes if minutes < WEEK_MINUTES => format!("Last online {} ago", short_span(minutes)),
        _ => {
            #[allow(clippy::cast_possible_truncation)]
            let today = crate::profile::local_day(now as i64, offset);
            format!("Last online on {}", crate::profile::date_words(crate::profile::local_day(at, offset), today))
        }
    }
}

/// Whether a party is here, in words: `Online`, `Idle for 12 min`, `Last online 3 h ago`, or `Offline` (never online
/// yet). `offset` is the time zone's offset, in minutes behind UTC, for a date.
pub fn presence_words(status: Option<&PartyStatus>, now: f64, offset: i64) -> String {
    match status.map(|s| (s.presence, s.last_active, s.last_online)) {
        Some((Presence::Online, ..)) => "Online".to_owned(),
        Some((Presence::Idle, last_active, _)) => idle_words(now, last_active),
        Some((Presence::Offline, _, Some(at))) => last_online_words(now, at, offset),
        _ => "Offline".to_owned(),
    }
}

/// The time zone's offset at a moment, in minutes behind UTC (as browsers give it: -60 for an hour ahead).
pub fn offset_at(at: f64) -> i64 {
    #[allow(clippy::cast_possible_truncation)]
    let offset = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(at)).get_timezone_offset().round() as i64;
    offset
}

/// What someone is doing, in words that follow their name.
fn doing(activity: Activity) -> &'static str {
    match activity {
        Activity::Typing => "writing",
        Activity::Recording => "recording",
        Activity::Attaching => "attaching a file",
    }
}

/// What an agent is doing, in a word or two, as it goes on (`Thinking…`): using tools while a tool use of its own is
/// under way, else thinking while a turn of its runs. None while it rests, or while only its subagents work (their
/// count shows apart).
pub fn agent_state(status: Option<&PartyStatus>) -> Option<&'static str> {
    let status = status?;
    if status.tools {
        Some("Using tools…")
    } else if status.thinking {
        Some("Thinking…")
    } else {
        None
    }
}

/// What someone writing is doing, in a word, by to whom they write: to the one looking, to an agent, or anything else
/// (an older server does not say: writing).
fn writing(to: Option<WritingTo>) -> &'static str {
    match to {
        Some(WritingTo::You) | None => "Writing…",
        Some(WritingTo::Agent) => "Grinding…",
        Some(WritingTo::Others) => "Chatting…",
    }
}

/// The words under a party's name in the sidebar: what they are doing (a person or an agent writing a draft, recording
/// or attaching a file), else what an agent's own turn is doing, else their presence, the same for a person or an agent.
pub fn line_under_name(status: Option<&PartyStatus>, now: f64, offset: i64) -> String {
    if let Some(status) = status
        && status.activity == Some(Activity::Typing)
    {
        return writing(status.writing_to).to_owned();
    }
    if let Some(activity) = status.and_then(|s| s.activity) {
        let mut words = doing(activity).to_owned();
        if let Some(first) = words.get_mut(..1) {
            first.make_ascii_uppercase();
        }
        return format!("{words}…");
    }
    match agent_state(status) {
        Some(state) => state.to_owned(),
        None => presence_words(status, now, offset),
    }
}

/// The kinds of device a person is on, in words for a tooltip and a screen reader (none when they are on none).
pub fn devices_words(devices: Devices) -> Option<&'static str> {
    match (devices.phone, devices.computer) {
        (true, true) => Some("On a phone and a computer"),
        (true, false) => Some("On a phone"),
        (false, true) => Some("On a computer"),
        (false, false) => None,
    }
}

/// A phone's mark.
const PHONE_MARK: &str = "linear/smartphone";
/// A computer's mark.
const COMPUTER_MARK: &str = "linear/laptop";

/// The marks of the devices a person is on, in the order they show: a phone first, then a computer.
fn device_marks_of(devices: Devices) -> Vec<&'static str> {
    let on = [(devices.phone, PHONE_MARK), (devices.computer, COMPUTER_MARK)];
    on.into_iter().filter(|(on, _)| *on).map(|(_, mark)| mark).collect()
}

/// The devices a person is on, as small marks opening the line under their name: a phone, a computer, or both side by
/// side, the phone first; dimmer while they are idle. Nothing while they are offline, nor for an agent.
fn device_marks(store: Store, user_id: Id) -> View {
    let shown = create_selector(move || {
        if store.user(user_id).is_none_or(|u| u.is_agent) {
            return None;
        }
        store.statuses.with(|all| {
            let status = all.get(&user_id)?;
            let here = status.presence != Presence::Offline && devices_words(status.devices).is_some();
            here.then_some((status.devices, status.presence == Presence::Idle))
        })
    });
    view! {
        (match shown.get() {
            Some((devices, idle)) => {
                let words = devices_words(devices).unwrap_or_default();
                let class = if idle { "side-devices idle" } else { "side-devices" };
                // (Each mark is lowered by the empty margin under its drawing, so its visible bottom sits on the baseline.)
                let marks: Vec<View> = device_marks_of(devices)
                    .into_iter()
                    .map(|mark| icon(mark, if mark == PHONE_MARK { "h-3 w-3 mark-phone" } else { "h-3 w-3 mark-computer" }))
                    .collect();
                view! {
                    span(class=class, role="img", title=words, aria-label=words) { (marks) }
                }
            }
            None => view! {},
        })
    }
}

/// How many subagents run, said in full for a tooltip and a screen reader.
fn subagents_words(count: u32) -> String {
    match count {
        0 => "No subagent at work".to_owned(),
        1 => "1 subagent at work".to_owned(),
        n => format!("{n} subagents at work"),
    }
}

/// How many of an agent's subagents run, as a tag of its own after its role while any do: their number, then a robot.
/// It fades in as the first starts and out as the last ends, showing the last number meanwhile.
fn subagents_tag(store: Store, user_id: Id) -> View {
    let count = create_selector(move || store.statuses.with(|all| all.get(&user_id).map_or(0, |s| s.subagents)));
    let shown = create_signal(count.get_untracked());
    create_effect(move || {
        let n = count.get();
        if n > 0 {
            shown.set(n);
        }
    });
    let words = create_selector(move || subagents_words(shown.get()));
    view! {
        span(
            class=move || if count.get() > 0 { "role-tag count-tag" } else { "role-tag count-tag gone" },
            role="img",
            title=move || words.get_clone(),
            aria-label=move || words.get_clone(),
        ) {
            span(class="count-tag-line") {
                (shown.get().to_string())
                (icon("linear/bot", ""))
            }
        }
    }
}

/// What people are doing in a place, in words: `Amon is writing…`, `Amon and Kai are writing…`, `Ada is recording…`.
/// Each person shows once, with what shows first (recording, then attaching, then writing).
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

/// One's direct conversation with someone, once there is one (with oneself: one's notes to self).
pub fn direct_with(store: Store, user_id: Id) -> Option<Id> {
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

/// Opens one's direct conversation with someone (with oneself: one's notes to self), starting it if there is none yet.
pub fn open_direct(store: Store, user_id: Id) {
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

/// The pieces of work of an agent's that the admin may stop from its entry: every one under way where the admin is.
/// Always none for anyone else, as the server allows only the admin to stop the agent's work.
fn stop_targets(store: Store, agent: Id) -> ReadSignal<Vec<(u64, Id, Option<Id>)>> {
    create_selector(move || {
        if !store.is_admin() {
            return Vec::new();
        }
        store
            .jobs
            .with(|jobs| jobs.iter().filter(|j| j.user_id == agent).map(|j| (j.id, j.channel_id, j.thread_root)).collect())
    })
}

/// Stop, inside an agent's entry on its right edge, while there is work to stop: a red square in a circle.
fn stop_button(store: Store, targets: ReadSignal<Vec<(u64, Id, Option<Id>)>>) -> View {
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
        } else {
            view! {
                button(
                    r#type="button",
                    class="btn btn-icon btn-danger side-action",
                    aria-label="Stop the agent's work",
                    title=if stopping.get() { "Stopping" } else { "Stop the agent's work" },
                    disabled=stopping.get(),
                    on:click=stop,
                ) { (icon("bold/stop", "h-4 w-4")) }
            }
        })
    }
}

/// A party in the sidebar: their picture (with a dot while they are here), their name with their role right beside it
/// (and for an agent, how many of its subagents run, while any do), and under them the devices a person who is here is
/// on, then what they are doing, else their presence; a ring around the picture when their conversation with one has something new, and a
/// stop over it while a voice message from that conversation plays; for the admin, Stop inside an agent's entry while
/// it works; and the button that opens their profile.
fn party_row(store: Store, user_id: Id, now: ReadSignal<f64>) -> View {
    let direct = create_selector(move || direct_with(store, user_id));
    let name = create_selector(move || store.user(user_id).map(|u| u.display_name).unwrap_or_default());
    let agent = store.user(user_id).is_some_and(|u| u.is_agent);
    let line = create_selector(move || {
        let at = now.get();
        let offset = offset_at(at);
        store.statuses.with(|all| line_under_name(all.get(&user_id), at, offset))
    });
    let targets = if agent { stop_targets(store, user_id) } else { *create_signal(Vec::new()) };
    let active = move || direct.get().is_some_and(|id| store.current.get() == Some(id) && store.screen.get() == Screen::Chat);
    let unread =
        move || direct.get().is_some_and(|id| store.unread.with(|u| u.contains(&id)) && store.current.get() != Some(id));
    let class = move || {
        let state = match (active(), unread()) {
            (true, _) => " active",
            (false, true) => " unread",
            (false, false) => "",
        };
        let room = if targets.with(Vec::is_empty) { "" } else { " has-action" };
        format!("row-pill side-row{state}{room}")
    };
    let picture =
        ring_frame(view! { (face(store, user_id, "h-9 w-9 text-xs")) (crate::player::stop_veil(move || direct.get())) });
    // While a voice message from one's conversation with them plays, a stop over the picture (a button of its own).
    let stop_voice = crate::player::stop_over_picture(store, move || direct.get());
    let tag = role_tag_of(store, user_id);
    // (Only an agent has subagents.)
    let count = if agent {
        subagents_tag(store, user_id)
    } else {
        view! {}
    };
    let stop = if agent {
        stop_button(store, targets)
    } else {
        view! {}
    };
    let held = crate::chat::hold_to_open(store, Dialog::Profile(user_id));
    let profile_class = move || {
        if targets.with(Vec::is_empty) {
            "btn btn-icon side-action side-gear"
        } else {
            "btn btn-icon side-action side-gear beside-stop"
        }
    };
    view! {
        div(class="side-entry with-profile") {
            (stop_voice)
            button(
                r#type="button",
                class=class,
                aria-current=move || if active() { "page" } else { "false" },
                on:click=move |_| open_direct(store, user_id),
                on:pointerdown=held,
                on:pointermove=held,
                on:pointerup=held,
                on:pointercancel=held,
                on:contextmenu=move |e: web_sys::MouseEvent| if crate::chat::held_press() { e.prevent_default() },
            ) {
                (picture)
                span(class="min-w-0 flex-1 leading-tight") {
                    span(class="flex min-w-0 items-center gap-1/2") {
                        span(class="truncate") { (name.get_clone()) }
                        (tag)
                        (count)
                    }
                    span(class="side-line") {
                        (device_marks(store, user_id))
                        span(class="truncate") { (line.get_clone()) }
                    }
                }
            }
            (stop)
            button(
                r#type="button",
                class=profile_class,
                aria-label=move || format!("{}'s profile", name.get_clone()),
                title="Profile",
                on:click=move |_| store.dialog.set(Some(Dialog::Profile(user_id))),
            ) { (icon("user-circle", "h-5 w-5")) }
        }
    }
}

/// The sidebar's parties, everyone but oneself: the agents first, then the people by name; and a + to start a
/// conversation from a search.
pub fn parties_section(store: Store) -> View {
    let now = clock();
    let parties = create_selector(move || {
        let me = store.me_id();
        let mut list: Vec<(bool, String, Id)> = store
            .users
            .with(|us| us.iter().filter(|u| u.id != me).map(|u| (!u.is_agent, u.display_name.to_lowercase(), u.id)).collect());
        list.sort();
        list.into_iter().map(|(_, _, id)| id).collect::<Vec<_>>()
    });
    view! {
        div(class="side-heading pt-2") {
            span(class="section-label") { "Parties" }
            button(
                r#type="button",
                class="btn btn-icon side-add",
                aria-label="New conversation",
                title="New conversation",
                on:click=move |_| store.dialog.set(Some(Dialog::NewDirect)),
            ) { (icon("add-circle", "h-5 w-5")) }
        }
        div(class="space-y-1/5") {
            Keyed(list=parties, view=move |id| party_row(store, id, now), key=|id| *id)
            (if parties.with(Vec::is_empty) {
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

    /// A moment some minutes before `now`.
    #[allow(clippy::cast_possible_truncation)]
    fn before(now: f64, minutes: f64) -> i64 {
        (now - minutes * MINUTE) as i64
    }

    #[test]
    fn spans_of_time_in_a_few_words() {
        assert_eq!(short_span(0), "0 min");
        assert_eq!(short_span(12), "12 min");
        assert_eq!(short_span(59), "59 min");
        assert_eq!(short_span(60), "1 h");
        assert_eq!(short_span(150), "2 h");
        assert_eq!(short_span(23 * 60 + 59), "23 h");
        assert_eq!(short_span(24 * 60), "1 day");
        assert_eq!(short_span(47 * 60), "1 day");
        assert_eq!(short_span(3 * 24 * 60 + 5), "3 days");
    }

    #[test]
    fn how_long_idle() {
        let now = 1_000.0 * 24.0 * 60.0 * MINUTE;
        assert_eq!(idle_words(now, Some(before(now, 12.5))), "Idle for 12 min");
        assert_eq!(idle_words(now, Some(before(now, 125.0))), "Idle for 2 h");
        assert_eq!(idle_words(now, Some(before(now, 3.0 * 24.0 * 60.0))), "Idle for 3 days");
        // Idle starts at five minutes, whatever a clock behind the server's makes of it.
        assert_eq!(idle_words(now, Some(before(now, 4.0))), "Idle for 5 min");
        assert_eq!(idle_words(now, Some(before(now, -1.0))), "Idle for 5 min");
        // An older server does not say since when.
        assert_eq!(idle_words(now, None), "Idle");
    }

    #[test]
    fn when_last_online() {
        // Monday 16 November 2026, at noon UTC.
        let now = 1_794_830_400_000.0;
        assert_eq!(last_online_words(now, before(now, 0.2), 0), "Last online just now");
        assert_eq!(last_online_words(now, before(now, 1.0), 0), "Last online 1 min ago");
        assert_eq!(last_online_words(now, before(now, 59.9), 0), "Last online 59 min ago");
        assert_eq!(last_online_words(now, before(now, 3.0 * 60.0), 0), "Last online 3 h ago");
        assert_eq!(last_online_words(now, before(now, 30.0 * 60.0), 0), "Last online 1 day ago");
        assert_eq!(last_online_words(now, before(now, 6.9 * 24.0 * 60.0), 0), "Last online 6 days ago");
        // From a week on, the date, where the person is.
        assert_eq!(last_online_words(now, before(now, 7.0 * 24.0 * 60.0), 0), "Last online on 9 Nov");
        assert_eq!(last_online_words(now, before(now, (7.0 * 24.0 + 12.5) * 60.0), 0), "Last online on 8 Nov");
        assert_eq!(last_online_words(now, before(now, (7.0 * 24.0 + 12.5) * 60.0), -60), "Last online on 9 Nov");
        assert_eq!(last_online_words(now, before(now, 400.0 * 24.0 * 60.0), 0), "Last online on 12 Oct 2025");
        // (A clock a little behind the server's is not in the future.)
        assert_eq!(last_online_words(now, before(now, -2.0), 0), "Last online just now");
    }

    #[test]
    fn presence_in_words() {
        let now = 1_000.0 * 24.0 * 60.0 * MINUTE;
        let status = |presence, last_active, last_online| PartyStatus {
            user_id: 1,
            presence,
            last_active,
            last_online,
            ..PartyStatus::default()
        };
        assert_eq!(presence_words(Some(&status(Presence::Online, None, Some(0))), now, 0), "Online");
        let idle = status(Presence::Idle, Some(before(now, 12.0)), Some(0));
        assert_eq!(presence_words(Some(&idle), now, 0), "Idle for 12 min");
        let offline = status(Presence::Offline, None, Some(before(now, 7.0)));
        assert_eq!(presence_words(Some(&offline), now, 0), "Last online 7 min ago");
        assert_eq!(presence_words(Some(&status(Presence::Offline, None, None)), now, 0), "Offline");
        assert_eq!(presence_words(None, now, 0), "Offline");
    }

    #[test]
    fn lines_under_names() {
        let now = 1_000.0 * 24.0 * 60.0 * MINUTE;
        let line = |status: &PartyStatus| line_under_name(Some(status), now, 0);
        // What someone does comes first, for a person or an agent writing through a draft.
        let typing = PartyStatus { activity: Some(Activity::Typing), ..PartyStatus::default() };
        assert_eq!(line(&typing), "Writing…");
        let attaching = PartyStatus { activity: Some(Activity::Attaching), ..PartyStatus::default() };
        assert_eq!(line(&attaching), "Attaching a file…");
        let drafting = PartyStatus { activity: Some(Activity::Typing), thinking: true, ..PartyStatus::default() };
        assert_eq!(line(&drafting), "Writing…");
        // Then what an agent's own turn does.
        let thinking = PartyStatus { presence: Presence::Online, thinking: true, ..PartyStatus::default() };
        assert_eq!(line(&thinking), "Thinking…");
        // Else the presence, the same for a person or an agent: an agent whose subagents alone work is online, then
        // idle; at rest, like someone offline.
        let online = PartyStatus { presence: Presence::Online, subagents: 2, ..PartyStatus::default() };
        assert_eq!(line(&online), "Online");
        let idle = PartyStatus { presence: Presence::Idle, last_active: Some(before(now, 125.0)), ..online.clone() };
        assert_eq!(line(&idle), "Idle for 2 h");
        let at_rest = PartyStatus { last_online: Some(before(now, 3.0 * 60.0)), ..PartyStatus::default() };
        assert_eq!(line(&at_rest), "Last online 3 h ago");
        assert_eq!(line(&PartyStatus::default()), "Offline");
        assert_eq!(line_under_name(None, now, 0), "Offline");
    }

    #[test]
    fn writing_in_words_by_to_whom() {
        let writes = |writing_to| PartyStatus { activity: Some(Activity::Typing), writing_to, ..PartyStatus::default() };
        let line = |status: &PartyStatus| line_under_name(Some(status), 0.0, 0);
        // To the one looking, to an agent, anything else.
        assert_eq!(line(&writes(Some(WritingTo::You))), "Writing…");
        assert_eq!(line(&writes(Some(WritingTo::Agent))), "Grinding…");
        assert_eq!(line(&writes(Some(WritingTo::Others))), "Chatting…");
        // An agent writing through its draft, the same, before its state.
        let drafting = PartyStatus { thinking: true, ..writes(Some(WritingTo::Agent)) };
        assert_eq!(line(&drafting), "Grinding…");
        // An older server says nothing of to whom: writing.
        assert_eq!(line(&writes(None)), "Writing…");
        // Recording and attaching stay as they are, whatever is said of writing.
        let recording = PartyStatus { activity: Some(Activity::Recording), ..writes(Some(WritingTo::Others)) };
        assert_eq!(line(&recording), "Recording…");
    }

    #[test]
    fn device_marks_phone_first() {
        let on = |phone, computer| Devices { phone, computer };
        assert_eq!(device_marks_of(on(true, true)), ["linear/smartphone", "linear/laptop"]);
        assert_eq!(device_marks_of(on(true, false)), ["linear/smartphone"]);
        assert_eq!(device_marks_of(on(false, true)), ["linear/laptop"]);
        assert!(device_marks_of(on(false, false)).is_empty());
    }

    #[test]
    fn devices_in_words() {
        let on = |phone, computer| Devices { phone, computer };
        assert_eq!(devices_words(on(true, false)), Some("On a phone"));
        assert_eq!(devices_words(on(false, true)), Some("On a computer"));
        assert_eq!(devices_words(on(true, true)), Some("On a phone and a computer"));
        assert_eq!(devices_words(on(false, false)), None);
    }

    #[test]
    fn an_agent_thinks_or_uses_tools() {
        let thinking = PartyStatus { thinking: true, ..PartyStatus::default() };
        assert_eq!(agent_state(Some(&thinking)), Some("Thinking…"));
        let tools = PartyStatus { thinking: true, tools: true, ..PartyStatus::default() };
        assert_eq!(agent_state(Some(&tools)), Some("Using tools…"));
        // Its subagents alone at work leave it at rest: their count shows apart.
        let tasks = PartyStatus { subagents: 2, ..PartyStatus::default() };
        assert_eq!(agent_state(Some(&tasks)), None);
        assert_eq!(agent_state(Some(&PartyStatus::default())), None);
        assert_eq!(agent_state(None), None);
        assert_eq!(subagents_words(0), "No subagent at work");
        assert_eq!(subagents_words(1), "1 subagent at work");
        assert_eq!(subagents_words(3), "3 subagents at work");
    }

    #[test]
    fn what_people_do_here() {
        let one = |name: &str, activity| (name.to_owned(), activity);
        assert_eq!(describe(&[]), None);
        assert_eq!(describe(&[one("Amon", Activity::Typing)]).as_deref(), Some("Amon is writing…"));
        assert_eq!(
            describe(&[one("Amon", Activity::Typing), one("Kai", Activity::Typing)]).as_deref(),
            Some("Amon and Kai are writing…")
        );
        // Each person once, with what shows first.
        assert_eq!(
            describe(&[one("Amon", Activity::Typing), one("Amon", Activity::Recording), one("Kai", Activity::Attaching)])
                .as_deref(),
            Some("Amon is recording… · Kai is attaching a file…")
        );
        let many: Vec<(String, Activity)> = ["A", "B", "C", "D"].iter().map(|n| one(n, Activity::Typing)).collect();
        assert_eq!(describe(&many).as_deref(), Some("4 people are writing…"));
    }
}
