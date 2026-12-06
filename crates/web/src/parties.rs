//! The parties: everyone in the workspace, person or agent, each with a role in it (`head`, `member` or `agent`) shown in
//! a small tag (in a channel, `lead` for its leads; admin is no role, and shows nowhere). The sidebar lists everyone but
//! oneself (one's own element, at its bottom, opens one's notes to self), each opening one's direct conversation with
//! them (as does the + beside them, from a search). Beside each name, their
//! tag; then for a person who is here, a tag for each kind of device they are on, in the order phone, laptop, desktop
//! (the kind's icon, after their number from two on: two phones show "2" and a phone), quieter while they are idle; for
//! an agent while subagents of its run, a tag of their number and a robot. Everyone's presence follows one rule, people
//! and agents alike (the server's, `presence.rs`): a green dot on the picture while they are online, a grey one while
//! they are idle, none while they are offline. Under the name, only what they are doing wherever it happens (never
//! where): writing, recording or attaching a file, an agent thinking or, while a tool use of its own is under way, its
//! kind in a word (`Reading…`, `Executing…`); else `Online`, `Idle for 12 min` or `Last online 3 h ago`. Of someone
//! writing, the server says only to whom, as one may know it: to oneself ("Writing…"), to an agent ("Grinding…"), an
//! agent to another ("Huddling…"), to another person ("Chatting…"), or in a channel ("Collaborating…"). Each entry opens its party's
//! profile (`profile.rs`) from a button shown on hover at its end, or from a long press on a touch screen. (A head stops
//! an agent's work in the settings, Agents: `manage.rs`.) In a conversation, what people do there shows above
//! one's editable bubble, unless their live draft shows it; an agent's work never does. A direct conversation's header
//! shows its other party as their entry does (`party_lines`), and says there what they do, in place of the bubble.

use gloo_timers::callback::Interval;
use polybius_protocol::{
    Activity, Channel, ChannelKind, Device, Event, Id, NewDirect, OnDevice, PartyStatus, Presence, Role, ToolUse, WritingTo,
};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{plural, tr, trf},
    store::{Dialog, Screen, Store},
    ui::{avatar, icon, input_value, ring_frame},
};

/// A role's word in its tag, small and quiet beside a name (`head`, `lead`, `member`, `agent`), in the language shown.
pub fn role_word(role: Role) -> &'static str {
    match role {
        Role::Head => tr("head"),
        Role::Lead => tr("lead"),
        Role::Member => tr("member"),
        Role::Agent => tr("agent"),
    }
}

/// A role, small and quiet beside a name.
pub fn role_tag(role: Role) -> View {
    view! { span(class="role-tag") { (role_word(role)) } }
}

/// A party's role tag in the workspace (head, member or agent), as it is now (nothing for someone unknown): beside
/// their name in the sidebar, on one's own element, in a direct conversation.
pub fn role_tag_of(store: Store, user_id: Id) -> View {
    role_tag_in(store, user_id, None)
}

/// A party's role tag in the channel `channel` (`lead` when they lead it, else their role in the workspace), or in the
/// workspace for none (`access::role_in`), as it is now.
pub fn role_tag_in(store: Store, user_id: Id, channel: Option<Id>) -> View {
    let role = create_selector(move || store.role_of(user_id, channel));
    view! {
        (match role.get() {
            Some(role) => role_tag(role),
            None => view! {},
        })
    }
}

/// A party's picture, with a dot while they are here, person or agent: green while they are online, grey while they are
/// idle; an agent offline but set up and ready to work, a quiet ring of green (available); offline here but connected in
/// another workspace of the server, a quiet grey ring (elsewhere). None while they are offline.
/// The dot sits in a cut-out of the picture, so what lies behind shows around it.
pub fn face(store: Store, user_id: Id, size: &'static str) -> View {
    let presence = create_selector(move || {
        store.statuses.with(|all| all.get(&user_id).map(|s| (s.presence, s.ready, s.elsewhere)).unwrap_or_default())
    });
    let picture = avatar(store, user_id, size);
    // (While a dot shows, the picture gives way around it: styles.css, `.face.present`.)
    let class = move || {
        if presence.get() == (Presence::Offline, false, false) {
            "face relative inline-flex flex-none"
        } else {
            "face present relative inline-flex flex-none"
        }
    };
    view! {
        span(class=class) {
            (picture)
            (match presence.get() {
                (Presence::Online, ..) => view! { span(class="presence online", aria-hidden="true") },
                (Presence::Idle, ..) => view! { span(class="presence idle", aria-hidden="true") },
                (Presence::Offline, true, _) => view! { span(class="presence ready", aria-hidden="true") },
                (Presence::Offline, false, true) => view! { span(class="presence elsewhere", aria-hidden="true") },
                (Presence::Offline, false, false) => view! {},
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
pub(crate) fn minutes_since(now: f64, then: i64) -> i64 {
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    let minutes = ((now - then as f64) / 60_000.0).floor() as i64;
    minutes.max(0)
}

/// A length of time, in a few words: `12 min`, `2 h`, `1 day`, `3 days` (whole ones, rounded down), in the language
/// shown.
pub(crate) fn short_span(minutes: i64) -> String {
    match minutes {
        ..60 => trf("{n} min", &[("n", &minutes)]),
        60..1440 => trf("{n} h", &[("n", &(minutes / 60))]),
        _ => plural(minutes / 1440, "{n} day", "{n} days"),
    }
}

/// How long a party has been idle, from when they were last active: `Idle for 12 min`, `Idle for 2 h`. (The server says
/// idle only after five minutes, so it never says less.)
fn idle_words(now: f64, last_active: Option<i64>) -> String {
    match last_active {
        Some(at) => trf("Idle for {time}", &[("time", &short_span(minutes_since(now, at).max(5)))]),
        None => tr("Idle").to_owned(),
    }
}

/// A week, in minutes: from then on, when a party was last online is said by its date.
const WEEK_MINUTES: i64 = 7 * 24 * 60;

/// When a party was last online: `Last online just now` (under a minute), `Last online 3 h ago`, `Last online 2 days ago`,
/// then from a week on, its date: `Last online on 3 Nov` (with its year when it is not this year's). `offset` is the
/// time zone's offset, in minutes behind UTC.
fn last_online_words(now: f64, at: i64, offset: i64) -> String {
    match minutes_since(now, at) {
        0 => tr("Last online just now").to_owned(),
        minutes if minutes < WEEK_MINUTES => trf("Last online {time} ago", &[("time", &short_span(minutes))]),
        _ => {
            #[allow(clippy::cast_possible_truncation)]
            let today = crate::profile::local_day(now as i64, offset);
            let day = crate::profile::date_words(crate::profile::local_day(at, offset), today);
            trf("Last online on {day}", &[("day", &day)])
        }
    }
}

/// Whether a party is here, in words: `Online`, `Idle for 12 min`, `Available` (an agent set up and ready, not at
/// work), `In another workspace` (connected in another workspace of the server, never what they do there), `Last
/// online 3 h ago`, or `Offline` (never online yet). `offset` is the time zone's offset, in minutes behind
/// UTC, for a date.
pub fn presence_words(status: Option<&PartyStatus>, now: f64, offset: i64) -> String {
    if status.is_some_and(|s| s.presence == Presence::Offline && s.ready) {
        return tr("Available").to_owned();
    }
    if status.is_some_and(|s| s.presence == Presence::Offline && s.elsewhere) {
        return tr("In another workspace").to_owned();
    }
    match status.map(|s| (s.presence, s.last_active, s.last_online)) {
        Some((Presence::Online, ..)) => tr("Online").to_owned(),
        Some((Presence::Idle, last_active, _)) => idle_words(now, last_active),
        Some((Presence::Offline, _, Some(at))) => last_online_words(now, at, offset),
        _ => tr("Offline").to_owned(),
    }
}

/// The time zone's offset at a moment, in minutes behind UTC (as browsers give it: -60 for an hour ahead).
pub fn offset_at(at: f64) -> i64 {
    #[allow(clippy::cast_possible_truncation)]
    let offset = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(at)).get_timezone_offset().round() as i64;
    offset
}

/// What someone is doing, alone under their name (`Recording…`), whoever they write to.
fn doing(activity: Activity) -> &'static str {
    match activity {
        Activity::Typing => tr("Writing…"),
        Activity::Recording => tr("Recording…"),
        Activity::Attaching => tr("Attaching…"),
    }
}

/// The kind of tool use an agent has under way, in a word (`Reading…`).
fn tool_words(tool: ToolUse) -> &'static str {
    match tool {
        ToolUse::Reading => tr("Reading…"),
        ToolUse::Editing => tr("Editing…"),
        ToolUse::Executing => tr("Executing…"),
        ToolUse::Searching => tr("Searching…"),
        ToolUse::Browsing => tr("Browsing…"),
        ToolUse::Delegating => tr("Delegating…"),
        ToolUse::Planning => tr("Planning…"),
        ToolUse::Remembering => tr("Remembering…"),
        ToolUse::Memorizing => tr("Memorizing…"),
        ToolUse::Writing => tr("Writing…"),
        ToolUse::Compacting => tr("Compacting…"),
        ToolUse::Building => tr("Building…"),
        ToolUse::Running => tr("Running…"),
        ToolUse::Working => tr("Working…"),
    }
}

/// What an agent is doing, in a word, as it goes on (`Thinking…`): while a tool use of its own is under way, its kind
/// (`Reading…`, `Executing…`), else waiting for a place among the agents at work while as many work as the server
/// allows, else thinking while a turn of its runs; between its turns, a job of its in the background (`Building…`, `Running…`). None while it rests, or while
/// only its subagents work (their count shows apart).
pub fn agent_state(status: Option<&PartyStatus>) -> Option<&'static str> {
    let status = status?;
    match status.tool {
        Some(tool) => Some(tool_words(tool)),
        None if status.queued => Some(tr("Waiting for a place…")),
        None if status.thinking => Some(tr("Thinking…")),
        None => None,
    }
}

/// What someone writing, recording or attaching a file is doing, in a word, by for whom: what it is, only for the one
/// looking (or when it is not said for whom); else grinding for an agent, huddling for an agent with
/// another, chatting for another person, collaborating in a channel, whatever it is.
fn writing(activity: Activity, to: Option<WritingTo>) -> &'static str {
    match to {
        Some(WritingTo::You) | None => doing(activity),
        Some(WritingTo::Agent) => tr("Grinding…"),
        Some(WritingTo::Agents) => tr("Huddling…"),
        Some(WritingTo::Others) => tr("Chatting…"),
        Some(WritingTo::Channel) => tr("Collaborating…"),
    }
}

/// What a party is doing now, wherever it happens (never where), in a word: a person or an agent writing a draft,
/// recording or attaching a file (by for whom, `Writing…`, `Grinding…`), else what an agent's own turn is doing. None while they do
/// none of these.
pub fn doing_words(status: Option<&PartyStatus>) -> Option<String> {
    if let Some(status) = status
        && let Some(activity) = status.activity
    {
        return Some(writing(activity, status.writing_to).to_owned());
    }
    agent_state(status).map(str::to_owned)
}

/// The words under a party's name in the sidebar: what they are doing (`doing_words`), else their presence, the same
/// for a person or an agent.
pub fn line_under_name(status: Option<&PartyStatus>, now: f64, offset: i64) -> String {
    doing_words(status).unwrap_or_else(|| presence_words(status, now, offset))
}

/// The words under a party's name in the header of one's direct conversation with them: the sidebar's, but their
/// presence after their handle (`@ada · Idle for 12 min`); what they are doing alone, as in the sidebar.
pub fn line_in_header(status: Option<&PartyStatus>, handle: &str, now: f64, offset: i64) -> String {
    doing_words(status).unwrap_or_else(|| format!("@{handle} · {}", presence_words(status, now, offset)))
}

/// A kind of device's icon (Solar's Linear style, as the sidebar's): a smartphone, a laptop, a monitor.
pub fn device_icon(kind: Device) -> &'static str {
    match kind {
        Device::Phone => "linear/smartphone",
        Device::Laptop => "linear/laptop",
        Device::Desktop => "linear/monitor",
    }
}

/// A kind of device in a word, for a label (`Phone`, `Laptop`, `Desktop`), in the language shown: the protocol's
/// `Device::label` is English.
pub fn device_word(kind: Device) -> &'static str {
    match kind {
        Device::Phone => tr("Phone"),
        Device::Laptop => tr("Laptop"),
        Device::Desktop => tr("Desktop"),
    }
}

/// A number of devices of a kind, in words: `1 phone`, `2 laptops`.
pub fn kind_words(kind: Device, count: usize) -> String {
    match kind {
        Device::Phone => plural(count, "{n} phone", "{n} phones"),
        Device::Laptop => plural(count, "{n} laptop", "{n} laptops"),
        Device::Desktop => plural(count, "{n} desktop", "{n} desktops"),
    }
}

/// The devices a person is on, by kind in the order they show (a phone, a laptop, a desktop), each kind with the names
/// of its devices (empty for a page that names none).
pub fn device_groups(on: &[OnDevice]) -> Vec<(Device, Vec<String>)> {
    Device::ALL
        .into_iter()
        .filter_map(|kind| {
            let names: Vec<String> = on.iter().filter(|d| d.kind == kind).map(|d| d.name.clone()).collect();
            (!names.is_empty()).then_some((kind, names))
        })
        .collect()
}

/// A kind's devices in words, for a tag's tooltip and a screen reader: `Phone: iPhone`, `2 phones: iPhone, Pixel`
/// (those without a name only counted).
pub fn device_tag_words(kind: Device, names: &[String]) -> String {
    let devices = if names.len() == 1 { device_word(kind).to_owned() } else { kind_words(kind, names.len()) };
    let named: Vec<&str> = names.iter().map(String::as_str).filter(|n| !n.is_empty()).collect();
    if named.is_empty() { devices } else { trf("{devices}: {names}", &[("devices", &devices), ("names", &named.join(", "))]) }
}

/// The devices a person is on, as tags after their role: one per kind, in the order phone, laptop, desktop, each the
/// kind's icon after their number from two on; quieter while they are idle. Nothing while they are offline, nor for an
/// agent.
fn device_tags(store: Store, user_id: Id) -> View {
    let shown = create_selector(move || {
        if store.user(user_id).is_none_or(|u| u.is_agent) {
            return None;
        }
        store.statuses.with(|all| {
            let status = all.get(&user_id)?;
            let here = status.presence != Presence::Offline && !status.on.is_empty();
            here.then(|| (device_groups(&status.on), status.presence == Presence::Idle))
        })
    });
    view! {
        (match shown.get_clone() {
            Some((groups, idle)) => {
                let class = if idle { "role-tag device-tag idle" } else { "role-tag device-tag" };
                groups
                    .into_iter()
                    .map(|(kind, names)| {
                        let words = device_tag_words(kind, &names);
                        let label = words.clone();
                        // (The number only from two on, as the subagents' tag has it.)
                        let count = if names.len() > 1 {
                            let count = names.len().to_string();
                            view! { span(class="tag-count") { (count) } }
                        } else {
                            view! {}
                        };
                        let mark = icon(device_icon(kind), &format!("mark-{}", kind.as_str()));
                        view! {
                            span(class=class, role="img", title=words, aria-label=label) {
                                span(class="device-tag-line") { (count) (mark) }
                            }
                        }
                    })
                    .collect::<Vec<View>>()
                    .into()
            }
            None => view! {},
        })
    }
}

/// How many subagents run, said in full for a tooltip and a screen reader.
fn subagents_words(count: u32) -> String {
    match count {
        0 => tr("No subagent at work").to_owned(),
        n => plural(n, "{n} subagent at work", "{n} subagents at work"),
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

/// What people are doing in a place, in words: `Bo is writing…`, `Bo and Cy are writing…`, `Ada is recording…`.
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
        if !names.is_empty() {
            phrases.push(people_doing(activity, &names));
        }
    }
    (!phrases.is_empty()).then(|| phrases.join(" · "))
}

/// Some people doing one thing, as a whole sentence for each number of them (so that a language agrees its verb with
/// them): `Bo is writing…`, `Bo and Cy are writing…`, `Bo, Cy and Di are writing…`, `4 people are writing…`.
fn people_doing(activity: Activity, names: &[&str]) -> String {
    let n = names.len();
    match (activity, names) {
        (Activity::Typing, [name]) => trf("{name} is writing…", &[("name", name)]),
        (Activity::Typing, [first, second]) => {
            trf("{first} and {second} are writing…", &[("first", first), ("second", second)])
        }
        (Activity::Typing, [first, second, third]) => {
            trf("{first}, {second} and {third} are writing…", &[("first", first), ("second", second), ("third", third)])
        }
        (Activity::Typing, _) => trf("{n} people are writing…", &[("n", &n)]),
        (Activity::Recording, [name]) => trf("{name} is recording…", &[("name", name)]),
        (Activity::Recording, [first, second]) => {
            trf("{first} and {second} are recording…", &[("first", first), ("second", second)])
        }
        (Activity::Recording, [first, second, third]) => {
            trf("{first}, {second} and {third} are recording…", &[("first", first), ("second", second), ("third", third)])
        }
        (Activity::Recording, _) => trf("{n} people are recording…", &[("n", &n)]),
        (Activity::Attaching, [name]) => trf("{name} is attaching a file…", &[("name", name)]),
        (Activity::Attaching, [first, second]) => {
            trf("{first} and {second} are attaching a file…", &[("first", first), ("second", second)])
        }
        (Activity::Attaching, [first, second, third]) => trf(
            "{first}, {second} and {third} are attaching a file…",
            &[("first", first), ("second", second), ("third", third)],
        ),
        (Activity::Attaching, _) => trf("{n} people are attaching a file…", &[("n", &n)]),
    }
}

/// One's direct conversation with someone, once there is one (with oneself: one's notes to self).
pub fn direct_with(store: Store, user_id: Id) -> Option<Id> {
    let me = store.me_id();
    store.channels.with(|cs| {
        cs.iter()
            .find(|c| {
                c.kind == ChannelKind::Direct
                    && c.members.contains(&user_id)
                    && c.members.iter().all(|m| Some(*m) == me || *m == user_id)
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

/// Shows someone's profile (one's own, with oneself) in the stage: one's conversation with them opens (started if
/// there is none yet) on their profile, whose button in its header brings the conversation back.
pub fn open_profile(store: Store, user_id: Id) {
    if let Some(id) = direct_with(store, user_id) {
        store.open(id);
        crate::ui::cross_fade(move || store.pane.set(crate::store::Pane::Profile));
        return;
    }
    spawn_local(async move {
        match api::post::<Channel>("/api/directs", &NewDirect { user_id }).await {
            Ok(channel) => {
                store.apply(Event::ChannelUpdated(channel.clone()));
                store.open(channel.id);
                store.pane.set(crate::store::Pane::Profile);
            }
            Err(e) => store.fail(e),
        }
    });
}

/// Where a party's lines show: their entry in the sidebar, or the header of one's direct conversation with them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lines {
    /// The sidebar's entry: the name in the entry's size, the line under it small and faint.
    Entry,
    /// A direct conversation's header: the name its heading, larger and bolder; the line under it small and muted, their
    /// handle before their presence (`line_in_header`); and what they are doing said to a screen reader as it changes.
    Header,
}

/// A party's name and the line under it, the same in their sidebar entry and in the header of one's direct
/// conversation with them, live: their name with their role right beside it, then for a person who is here the devices
/// they are on (for an agent, how many of its subagents run, while any do); under them, what they are doing, else their
/// presence. The place around them (the entry's pill, the header's button) is the caller's.
/// `beside`: what goes beside the name, after its tags (in the sidebar, the mark of a voice message playing).
pub fn party_lines(store: Store, user_id: Id, now: ReadSignal<f64>, place: Lines, beside: View) -> View {
    let name = create_selector(move || store.user(user_id).map(|u| u.display_name).unwrap_or_default());
    let handle = create_selector(move || store.user(user_id).map(|u| u.username).unwrap_or_default());
    let agent = store.user(user_id).is_some_and(|u| u.is_agent);
    let line = create_selector(move || {
        let at = now.get();
        let offset = offset_at(at);
        // (The handle copied out first: nothing else is read while the statuses are.)
        let handle = handle.get_clone();
        store.statuses.with(|all| match place {
            Lines::Entry => line_under_name(all.get(&user_id), at, offset),
            Lines::Header => line_in_header(all.get(&user_id), &handle, at, offset),
        })
    });
    let tag = role_tag_of(store, user_id);
    // (Only an agent has subagents; only a person, devices.)
    let tags = if agent { subagents_tag(store, user_id) } else { device_tags(store, user_id) };
    match place {
        Lines::Entry => view! {
            span(class="flex min-w-0 items-center gap-1/2") {
                span(class="truncate") { (name.get_clone()) }
                (tag)
                (tags)
                (beside)
            }
            span(class="side-line") {
                span(class="truncate") { (line.get_clone()) }
            }
        },
        Lines::Header => {
            // The header's line changes every minute with the presence: a screen reader is told only what they do.
            let doing = create_selector(move || store.statuses.with(|all| doing_words(all.get(&user_id))));
            view! {
                span(class="flex min-w-0 items-center gap-1/2") {
                    h1(class="truncate text-[15px] font-semibold leading-tight tracking-tight") { (name.get_clone()) }
                    (tag)
                    (tags)
                    (beside)
                }
                // (Hidden from a screen reader only while it says what they do: the line below says it, as it changes.)
                p(
                    class="truncate text-xs text-muted",
                    aria-hidden=move || if doing.with(Option::is_some) { "true" } else { "false" },
                ) { (line.get_clone()) }
                span(class="sr-only", aria-live="polite") { (doing.get_clone().unwrap_or_default()) }
            }
        }
    }
}

/// A party in the sidebar: their picture (with a dot while they are here), their name with their role right beside it,
/// then for a person who is here the devices they are on (for an agent, how many of its subagents run, while any do),
/// and under them what they are doing, else their presence; a ring around the picture when their conversation with one has something new, and a
/// mark beside their name while a voice message from that conversation plays, which stops it; and the button that opens their profile.
fn party_row(store: Store, user_id: Id, now: ReadSignal<f64>) -> View {
    let direct = create_selector(move || direct_with(store, user_id));
    let name = create_selector(move || store.user(user_id).map(|u| u.display_name).unwrap_or_default());
    let active = move || direct.get().is_some_and(|id| store.current.get() == Some(id) && store.screen.get() == Screen::Chat);
    let unread =
        move || direct.get().is_some_and(|id| store.unread.with(|u| u.contains(&id)) && store.current.get() != Some(id));
    let class = move || {
        let state = match (active(), unread()) {
            (true, _) => " active",
            (false, true) => " unread",
            (false, false) => "",
        };
        format!("row-pill side-row{state}")
    };
    let picture = ring_frame(view! {
        (face(store, user_id, "h-9 w-9 text-xs"))
        (crate::attachments::recording_mark(move || direct.get()))
    });
    // While a voice message from one's conversation with them plays, a mark beside their name stops it (and a button of
    // its own, apart from the row, for the keyboard).
    let (stop_voice, playing) = crate::player::playing_controls(store, move || direct.get());
    let mark_press = crate::player::mark_press();
    let lines = party_lines(store, user_id, now, Lines::Entry, crate::player::playing_mark(playing));
    let held = crate::chat::hold_to_open(store, crate::chat::Held::Profile(user_id));
    view! {
        div(class="side-entry with-action") {
            (stop_voice)
            button(
                r#type="button",
                class=class,
                aria-current=move || if active() { "page" } else { "false" },
                on:click=move |e: web_sys::MouseEvent| if !mark_press(&e) { open_direct(store, user_id) },
                on:pointerdown=held,
                on:pointermove=held,
                on:pointerup=held,
                on:pointercancel=held,
                on:contextmenu=move |e: web_sys::MouseEvent| if crate::chat::held_press() { e.prevent_default() },
            ) {
                (picture)
                span(class="min-w-0 flex-1 leading-tight") { (lines) }
            }
            button(
                r#type="button",
                class="btn btn-icon side-action side-gear",
                aria-label=move || trf("{name}'s profile", &[("name", &name.get_clone())]),
                title=tr("Profile"),
                on:click=move |_| open_profile(store, user_id),
            ) { (icon("user-circle", "h-5 w-5")) }
        }
    }
}

/// The parties the sidebar lists, as its PARTIES title counts them: everyone in the workspace but oneself (whose own
/// element sits apart, at the sidebar's bottom), the agents first, then people by name (by handle, for the same name).
fn listed_parties(users: &[polybius_protocol::User], me: Option<Id>) -> Vec<Id> {
    let mut list: Vec<(bool, String, &str, Id)> = users
        .iter()
        .filter(|u| Some(u.id) != me && !u.removed)
        .map(|u| (!u.is_agent, u.display_name.to_lowercase(), u.username.as_str(), u.id))
        .collect();
    list.sort_by(|a, b| (a.0, &a.1, a.2).cmp(&(b.0, &b.1, b.2)));
    list.into_iter().map(|(_, _, _, id)| id).collect()
}

/// The sidebar's parties, everyone but oneself: the agents first, then the people by name; and a + to start a
/// conversation from a search.
pub fn parties_section(store: Store) -> View {
    let now = clock();
    let parties = create_selector(move || {
        let me = store.me_id();
        store.users.with(|us| listed_parties(us, me))
    });
    view! {
        div(class="side-heading pt-2") {
            span(class="section-label") { (tr("Parties")) (crate::chat::section_count(move || parties.with(Vec::len))) }
            button(
                r#type="button",
                class="btn btn-icon side-add",
                aria-label=tr("New conversation"),
                title=tr("New conversation"),
                on:click=move |_| store.dialog.set(Some(Dialog::NewDirect)),
            ) { (icon("add-circle", "h-5 w-5")) }
        }
        div(class="space-y-1/5") {
            Keyed(list=parties, view=move |id| party_row(store, id, now), key=|id| *id)
            (if parties.with(Vec::is_empty) {
                view! { p(class="px-1 py-1 text-xs text-faint") { (tr("No one else yet: a head invites people in.")) } }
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
            let mut list: Vec<(u8, String, &str, Id)> = us
                .iter()
                .filter(|u| !u.removed)
                .filter(|u| q.is_empty() || u.display_name.to_lowercase().contains(&q) || u.username.contains(&q))
                .map(|u| {
                    let rank = if Some(u.id) == me { 2 } else { u8::from(!u.is_agent) };
                    (rank, u.display_name.to_lowercase(), u.username.as_str(), u.id)
                })
                .collect();
            list.sort_by(|a, b| (a.0, &a.1, a.2).cmp(&(b.0, &b.1, b.2)));
            list.into_iter().map(|(_, _, _, id)| id).collect::<Vec<_>>()
        })
    });
    let start = move |user_id: Id| {
        store.dialog.set(None);
        open_direct(store, user_id);
    };
    view! {
        div(class="space-y-1") {
            input(class="field", placeholder=tr("Search people…"), autocomplete="off", on:input=move |e: web_sys::Event| query.set(input_value(&e)))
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

/// Whether what others do in a place shows above its editable bubble: everywhere but in a direct conversation itself,
/// whose header says it (its other party's line, `line_in_header`). A thread's pane, which covers the header on a
/// phone, still shows it.
pub fn shown_above_bubble(kind: ChannelKind, thread_root: Option<Id>) -> bool {
    kind != ChannelKind::Direct || thread_root.is_some()
}

/// What others are doing in a place (a conversation, or a thread in it), above its editable bubble: those whose draft
/// shows there say it themselves, in their own bubble. Nothing in a direct conversation itself (`shown_above_bubble`).
pub fn here(store: Store, channel_id: Id, thread_root: Option<Id>) -> View {
    let kind = untrack(|| store.channel(channel_id).map(|c| c.kind));
    if kind.is_some_and(|kind| !shown_above_bubble(kind, thread_root)) {
        return view! {};
    }
    let words = create_selector(move || {
        let me = store.me_id();
        let drafting = store.shared_drafts.with(|all| crate::drafts::writers_in(all, channel_id, thread_root, me));
        let doing: Vec<(Id, Activity)> = store.activities.with(|all| {
            all.iter()
                .filter(|a| a.channel_id == channel_id && a.thread_root == thread_root && Some(a.user_id) != me)
                .filter(|a| !drafting.contains(&a.user_id))
                .map(|a| (a.user_id, a.activity))
                .collect()
        });
        let named: Vec<(String, Activity)> =
            doing.into_iter().filter_map(|(id, activity)| store.user(id).map(|u| (u.display_name, activity))).collect();
        describe(&named)
    });
    // (Over the message box's blur past its top edge, which would blur it: `prompt.css`, `.pbx-band`.)
    view! {
        div(class="over-box relative z-[3]", aria-live="polite") {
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
    use polybius_protocol::testing::u;

    const MINUTE: f64 = 60_000.0;

    fn party(n: i64, name: &str, agent: bool) -> polybius_protocol::User {
        serde_json::from_value(serde_json::json!({
            "id": u(n), "username": name.to_lowercase(), "display_name": name, "is_agent": agent,
        }))
        .unwrap()
    }

    #[test]
    fn the_parties_title_counts_everyone_listed_but_oneself() {
        let users = [party(1, "Cy", false), party(2, "Ada", false), party(3, "Eve", true), party(4, "bo", false)];
        // Seen by Cy: the agent first, then people by name; Cy's own element is apart, at the sidebar's bottom.
        assert_eq!(listed_parties(&users, Some(u(1))), [u(3), u(2), u(4)]);
        assert_eq!(listed_parties(&users, Some(u(1))).len(), 3);
        // Someone joining counts at once; alone in a workspace, no one is listed.
        let mut more = users.to_vec();
        more.push(party(5, "Di", false));
        assert_eq!(listed_parties(&more, Some(u(1))).len(), 4);
        assert!(listed_parties(&users[..1], Some(u(1))).is_empty());
        // Several agents, by name before the people; one removed is no longer a party.
        more.push(party(6, "Aria", true));
        let mut gone = party(7, "Zed", true);
        gone.removed = true;
        more.push(gone);
        assert_eq!(listed_parties(&more, Some(u(1))), [u(6), u(3), u(2), u(4), u(5)]);
    }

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
        // Since when is not always known.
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
            presence,
            last_active,
            last_online,
            ..PartyStatus::of(u(1))
        };
        assert_eq!(presence_words(Some(&status(Presence::Online, None, Some(0))), now, 0), "Online");
        let idle = status(Presence::Idle, Some(before(now, 12.0)), Some(0));
        assert_eq!(presence_words(Some(&idle), now, 0), "Idle for 12 min");
        let offline = status(Presence::Offline, None, Some(before(now, 7.0)));
        assert_eq!(presence_words(Some(&offline), now, 0), "Last online 7 min ago");
        assert_eq!(presence_words(Some(&status(Presence::Offline, None, None)), now, 0), "Offline");
        assert_eq!(presence_words(None, now, 0), "Offline");
        // An agent set up and ready, not at work: available, not gone.
        let ready = PartyStatus { ready: true, ..offline };
        assert_eq!(presence_words(Some(&ready), now, 0), "Available");
        let elsewhere =
            PartyStatus { presence: Presence::Offline, elsewhere: true, last_online: Some(1), ..PartyStatus::of(u(1)) };
        assert_eq!(presence_words(Some(&elsewhere), now, 0), "In another workspace");
    }

    #[test]
    fn lines_under_names() {
        let now = 1_000.0 * 24.0 * 60.0 * MINUTE;
        let line = |status: &PartyStatus| line_under_name(Some(status), now, 0);
        // What someone does comes first, for a person or an agent writing through a draft.
        let typing = PartyStatus { activity: Some(Activity::Typing), ..PartyStatus::of(u(1)) };
        assert_eq!(line(&typing), "Writing…");
        let attaching = PartyStatus { activity: Some(Activity::Attaching), ..PartyStatus::of(u(1)) };
        assert_eq!(line(&attaching), "Attaching…");
        let drafting = PartyStatus { activity: Some(Activity::Typing), thinking: true, ..PartyStatus::of(u(1)) };
        assert_eq!(line(&drafting), "Writing…");
        // Then what an agent's own turn does.
        let thinking = PartyStatus { presence: Presence::Online, thinking: true, ..PartyStatus::of(u(1)) };
        assert_eq!(line(&thinking), "Thinking…");
        // Else the presence, the same for a person or an agent: an agent whose subagents alone work is online, then
        // idle; at rest, like someone offline.
        let online = PartyStatus { presence: Presence::Online, subagents: 2, ..PartyStatus::of(u(1)) };
        assert_eq!(line(&online), "Online");
        let idle = PartyStatus { presence: Presence::Idle, last_active: Some(before(now, 125.0)), ..online.clone() };
        assert_eq!(line(&idle), "Idle for 2 h");
        let at_rest = PartyStatus { last_online: Some(before(now, 3.0 * 60.0)), ..PartyStatus::of(u(1)) };
        assert_eq!(line(&at_rest), "Last online 3 h ago");
        assert_eq!(line(&PartyStatus::of(u(1))), "Offline");
        assert_eq!(line_under_name(None, now, 0), "Offline");
    }

    #[test]
    fn writing_in_words_by_to_whom() {
        let writes = |writing_to| PartyStatus { activity: Some(Activity::Typing), writing_to, ..PartyStatus::of(u(1)) };
        let line = |status: &PartyStatus| line_under_name(Some(status), 0.0, 0);
        // To the one looking, to an agent, anything else.
        assert_eq!(line(&writes(Some(WritingTo::You))), "Writing…");
        assert_eq!(line(&writes(Some(WritingTo::Agent))), "Grinding…");
        assert_eq!(line(&writes(Some(WritingTo::Others))), "Chatting…");
        // An agent writing through its draft, the same, before its state.
        let drafting = PartyStatus { thinking: true, ..writes(Some(WritingTo::Agent)) };
        assert_eq!(line(&drafting), "Grinding…");
        // Not said for whom: writing.
        assert_eq!(line(&writes(None)), "Writing…");
        // Recording and attaching the same: what it is only for the one it is for; else for whom, whatever it is.
        let recording = PartyStatus { activity: Some(Activity::Recording), ..writes(Some(WritingTo::You)) };
        assert_eq!(line(&recording), "Recording…");
        assert_eq!(line(&PartyStatus { writing_to: Some(WritingTo::Agent), ..recording.clone() }), "Grinding…");
        assert_eq!(line(&PartyStatus { writing_to: Some(WritingTo::Others), ..recording.clone() }), "Chatting…");
        assert_eq!(line(&PartyStatus { writing_to: Some(WritingTo::Channel), ..recording.clone() }), "Collaborating…");
        let attaching = PartyStatus { activity: Some(Activity::Attaching), ..writes(Some(WritingTo::You)) };
        assert_eq!(line(&attaching), "Attaching…");
        assert_eq!(line(&PartyStatus { writing_to: Some(WritingTo::Agent), ..attaching.clone() }), "Grinding…");
        assert_eq!(line(&PartyStatus { writing_to: Some(WritingTo::Channel), ..attaching }), "Collaborating…");
        assert_eq!(line(&writes(Some(WritingTo::Channel))), "Collaborating…");
        // An agent writing to another agent, whoever looks (but that agent): huddling.
        assert_eq!(line(&PartyStatus { thinking: true, ..writes(Some(WritingTo::Agents)) }), "Huddling…");
    }

    #[test]
    fn lines_in_a_direct_conversations_header() {
        let now = 1_000.0 * 24.0 * 60.0 * MINUTE;
        let line = |status: &PartyStatus| line_in_header(Some(status), "ada", now, 0);
        // What they do, alone, word for word as their entry says it: to the one looking, elsewhere, an agent's own work.
        let writes = |writing_to| PartyStatus { activity: Some(Activity::Typing), writing_to, ..PartyStatus::of(u(1)) };
        assert_eq!(line(&writes(Some(WritingTo::You))), "Writing…");
        assert_eq!(line(&writes(Some(WritingTo::Others))), "Chatting…");
        assert_eq!(line(&writes(Some(WritingTo::Agent))), "Grinding…");
        let recording = PartyStatus { activity: Some(Activity::Recording), ..PartyStatus::of(u(1)) };
        assert_eq!(line(&recording), "Recording…");
        let thinking = PartyStatus { presence: Presence::Online, thinking: true, ..PartyStatus::of(u(1)) };
        assert_eq!(line(&thinking), "Thinking…");
        let tools = PartyStatus { tool: Some(ToolUse::Executing), ..thinking.clone() };
        assert_eq!(line(&tools), "Executing…");
        for status in [writes(Some(WritingTo::You)), recording, thinking, tools] {
            assert_eq!(line(&status), line_under_name(Some(&status), now, 0));
            assert_eq!(doing_words(Some(&status)).as_deref(), Some(line(&status).as_str()));
        }
        // Else their handle, then their presence as their entry says it, for a person or an agent.
        let online = PartyStatus { presence: Presence::Online, subagents: 2, ..PartyStatus::of(u(1)) };
        assert_eq!(line(&online), "@ada · Online");
        let idle = PartyStatus { presence: Presence::Idle, last_active: Some(before(now, 5.0)), ..PartyStatus::of(u(1)) };
        assert_eq!(line(&idle), "@ada · Idle for 5 min");
        let gone = PartyStatus { last_online: Some(before(now, 125.0)), ..PartyStatus::of(u(1)) };
        assert_eq!(line(&gone), "@ada · Last online 2 h ago");
        assert_eq!(line_in_header(None, "ada", now, 0), "@ada · Offline");
        assert_eq!(doing_words(Some(&online)), None);
        assert_eq!(doing_words(None), None);
    }

    #[test]
    fn what_others_do_shows_above_the_bubble_but_in_a_direct_conversation() {
        assert!(shown_above_bubble(ChannelKind::Channel, None));
        assert!(shown_above_bubble(ChannelKind::Channel, Some(polybius_protocol::testing::m(7))));
        // A direct conversation's header says it; its thread's pane, which may cover the header, still does.
        assert!(!shown_above_bubble(ChannelKind::Direct, None));
        assert!(shown_above_bubble(ChannelKind::Direct, Some(polybius_protocol::testing::m(7))));
    }

    fn on(devices: &[(Device, &str)]) -> Vec<OnDevice> {
        devices.iter().map(|(kind, name)| OnDevice { kind: *kind, name: (*name).to_owned() }).collect()
    }

    #[test]
    fn device_tags_by_kind_phone_first() {
        use Device::{Desktop, Laptop, Phone};
        let groups = device_groups(&on(&[(Laptop, "Mac"), (Desktop, "Studio"), (Phone, "Pixel"), (Phone, "iPhone")]));
        let kinds: Vec<Device> = groups.iter().map(|(kind, _)| *kind).collect();
        assert_eq!(kinds, [Phone, Laptop, Desktop]);
        assert_eq!(groups[0].1, ["Pixel", "iPhone"]);
        assert!(device_groups(&[]).is_empty());
        assert_eq!(device_groups(&on(&[(Desktop, "PC")])), [(Desktop, vec!["PC".to_owned()])]);
        assert_eq!([Phone, Laptop, Desktop].map(device_icon), ["linear/smartphone", "linear/laptop", "linear/monitor"]);
    }

    #[test]
    fn device_tags_in_words() {
        let names = |list: &[&str]| list.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        assert_eq!(device_tag_words(Device::Phone, &names(&["iPhone"])), "Phone: iPhone");
        assert_eq!(device_tag_words(Device::Phone, &names(&["iPhone", "Pixel"])), "2 phones: iPhone, Pixel");
        assert_eq!(
            device_tag_words(Device::Laptop, &names(&["Mac", "Windows PC", "Linux PC"])),
            "3 laptops: Mac, Windows PC, Linux PC"
        );
        // Pages that name no device are only counted.
        assert_eq!(device_tag_words(Device::Desktop, &names(&[""])), "Desktop");
        assert_eq!(device_tag_words(Device::Laptop, &names(&["", "Mac"])), "2 laptops: Mac");
    }

    #[test]
    fn an_agent_thinks_or_uses_tools() {
        let thinking = PartyStatus { thinking: true, ..PartyStatus::of(u(1)) };
        assert_eq!(agent_state(Some(&thinking)), Some("Thinking…"));
        // Waiting for a place among the agents at work: it says so, never thinking.
        let queued = PartyStatus { queued: true, ..PartyStatus::of(u(1)) };
        assert_eq!(agent_state(Some(&queued)), Some("Waiting for a place…"));
        // A tool use of its own under way: its kind, in a word.
        let using = |tool| PartyStatus { thinking: true, tool: Some(tool), ..PartyStatus::of(u(1)) };
        let words = [
            (ToolUse::Reading, "Reading…"),
            (ToolUse::Editing, "Editing…"),
            (ToolUse::Executing, "Executing…"),
            (ToolUse::Searching, "Searching…"),
            (ToolUse::Browsing, "Browsing…"),
            (ToolUse::Delegating, "Delegating…"),
            (ToolUse::Planning, "Planning…"),
            (ToolUse::Remembering, "Remembering…"),
            (ToolUse::Memorizing, "Memorizing…"),
            (ToolUse::Writing, "Writing…"),
            (ToolUse::Compacting, "Compacting…"),
            (ToolUse::Building, "Building…"),
            (ToolUse::Running, "Running…"),
            (ToolUse::Working, "Working…"),
        ];
        for (tool, said) in words {
            assert_eq!(agent_state(Some(&using(tool))), Some(said));
            assert_eq!(doing_words(Some(&using(tool))).as_deref(), Some(said));
        }
        // Its draft changing comes first, said by to whom it writes.
        let drafting =
            PartyStatus { activity: Some(Activity::Typing), writing_to: Some(WritingTo::Others), ..using(ToolUse::Reading) };
        assert_eq!(doing_words(Some(&drafting)).as_deref(), Some("Chatting…"));
        // Its subagents alone at work leave it at rest: their count shows apart.
        let tasks = PartyStatus { subagents: 2, ..PartyStatus::of(u(1)) };
        assert_eq!(agent_state(Some(&tasks)), None);
        assert_eq!(agent_state(Some(&PartyStatus::of(u(1)))), None);
        assert_eq!(agent_state(None), None);
        assert_eq!(subagents_words(0), "No subagent at work");
        assert_eq!(subagents_words(1), "1 subagent at work");
        assert_eq!(subagents_words(3), "3 subagents at work");
    }

    #[test]
    fn what_people_do_here() {
        let one = |name: &str, activity| (name.to_owned(), activity);
        assert_eq!(describe(&[]), None);
        assert_eq!(describe(&[one("Bo", Activity::Typing)]).as_deref(), Some("Bo is writing…"));
        assert_eq!(
            describe(&[one("Bo", Activity::Typing), one("Cy", Activity::Typing)]).as_deref(),
            Some("Bo and Cy are writing…")
        );
        // Each person once, with what shows first.
        assert_eq!(
            describe(&[one("Bo", Activity::Typing), one("Bo", Activity::Recording), one("Cy", Activity::Attaching)]).as_deref(),
            Some("Bo is recording… · Cy is attaching a file…")
        );
        let many: Vec<(String, Activity)> = ["A", "B", "C", "D"].iter().map(|n| one(n, Activity::Typing)).collect();
        assert_eq!(describe(&many).as_deref(), Some("4 people are writing…"));
    }
}
