//! Calls: a conversation's people talk, with their cameras on or not. A call belongs to a conversation (a direct one,
//! or a channel); starting one rings the conversation's other people (never its agents) on every page they have open,
//! and on their devices through a notification, for `RING` at most. Each page in a call is a leg (its live connection):
//! the pages send their sound and pictures straight to each other (WebRTC, every page to every other), and the server
//! only keeps who is in which call and carries what the pages say to find each other (offers, answers, candidates), to
//! the one page each is for. Calls live in memory only: a restart ends them, and the pages call again.
//!
//! A call ends when no page is left in it; once answered (two people in it at once), also when one person is left in it
//! and no one else is still rung, so the last one is never left alone in a call the others hung up; in a direct
//! conversation, also when the one called declines or does not answer.

use std::collections::HashMap;

use polybius_protocol::{Call, CallAction, CallLeg, Event, Id, Timestamp};
use serde_json::json;

use crate::AppState;

/// How long a call rings for those it calls.
pub const RING: std::time::Duration = std::time::Duration::from_secs(45);

/// A call under way, with what the server keeps of it beside what its people see.
#[derive(Clone, Debug)]
struct Running {
    call: Call,
    /// Which call this is, so a ring ending late never touches a newer call in the same conversation.
    serial: u64,
    direct: bool,
    /// Who is told of it: the conversation's people as it began.
    members: Vec<Id>,
    /// Whether two people were in it at once.
    answered: bool,
}

/// The calls under way, by conversation.
#[derive(Default)]
pub struct Calls {
    running: HashMap<Id, Running>,
    next_serial: u64,
}

/// What a change to the calls asks to send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Out {
    /// To the conversation's people: the call as it is now.
    Changed { members: Vec<Id>, call: Call },
    /// To the conversation's people: its call ended.
    Ended { members: Vec<Id>, channel_id: Id },
    /// To one page: it is in the call now.
    Joined { leg: u64, channel_id: Id, others: Vec<u64> },
    /// To one page: what another said to it.
    Relay { to: u64, channel_id: Id, from: u64, data: String },
    /// A call began: ring these people's devices, and stop ringing after `RING` (`serial` names the call).
    Ring { channel_id: Id, serial: u64, rung: Vec<Id>, caller: Id },
}

/// A conversation, as a call needs it.
#[derive(Clone, Debug)]
pub struct Place {
    pub channel_id: Id,
    pub direct: bool,
    /// Its people, in the order the server keeps.
    pub members: Vec<Id>,
    /// Those of its people who can take a call (not its agents).
    pub people: Vec<Id>,
}

impl Calls {
    /// The calls under way in `me`'s conversations, the oldest first.
    pub fn of(&self, me: Id) -> Vec<Call> {
        let mut calls: Vec<Call> = self.running.values().filter(|r| r.members.contains(&me)).map(|r| r.call.clone()).collect();
        calls.sort_by(|a, b| (a.started_at, a.channel_id.as_str()).cmp(&(b.started_at, b.channel_id.as_str())));
        calls
    }

    /// Whether a call is under way.
    pub fn any(&self) -> bool {
        !self.running.is_empty()
    }

    /// How many calls are under way.
    pub fn count(&self) -> usize {
        self.running.len()
    }

    /// The conversation's call, if one runs (for tests).
    #[cfg(test)]
    fn call(&self, channel_id: Id) -> Option<&Call> {
        self.running.get(&channel_id).map(|r| &r.call)
    }

    /// `me` calls the place's people from page `leg`, or joins its call if one is under way.
    pub fn start(&mut self, place: &Place, me: Id, leg: u64, video: bool, now: Timestamp) -> Vec<Out> {
        if self.running.contains_key(&place.channel_id) {
            return self.join(place.channel_id, me, leg, video);
        }
        self.next_serial += 1;
        let serial = self.next_serial;
        let rung: Vec<Id> = place.people.iter().copied().filter(|p| *p != me).collect();
        let call = Call {
            channel_id: place.channel_id,
            started_by: me,
            started_at: now,
            legs: vec![CallLeg { leg, user_id: me, audio: true, video }],
            ringing: rung.clone(),
        };
        let running =
            Running { call: call.clone(), serial, direct: place.direct, members: place.members.clone(), answered: false };
        self.running.insert(place.channel_id, running);
        let mut out = vec![
            Out::Joined { leg, channel_id: place.channel_id, others: Vec::new() },
            Out::Changed { members: place.members.clone(), call },
        ];
        if !rung.is_empty() {
            out.push(Out::Ring { channel_id: place.channel_id, serial, rung, caller: me });
        }
        out
    }

    /// `me` joins the conversation's call from page `leg` (answers it).
    pub fn join(&mut self, channel_id: Id, me: Id, leg: u64, video: bool) -> Vec<Out> {
        let Some(running) = self.running.get_mut(&channel_id) else { return Vec::new() };
        if !running.members.contains(&me) || running.call.legs.iter().any(|l| l.leg == leg) {
            return Vec::new();
        }
        let others = running.call.legs.iter().map(|l| l.leg).collect();
        running.call.legs.push(CallLeg { leg, user_id: me, audio: true, video });
        running.call.ringing.retain(|p| *p != me);
        if people_in(&running.call) >= 2 {
            running.answered = true;
        }
        vec![
            Out::Joined { leg, channel_id, others },
            Out::Changed { members: running.members.clone(), call: running.call.clone() },
        ]
    }

    /// Page `leg` leaves the conversation's call.
    pub fn leave(&mut self, channel_id: Id, leg: u64) -> Vec<Out> {
        let Some(running) = self.running.get_mut(&channel_id) else { return Vec::new() };
        let before = running.call.legs.len();
        running.call.legs.retain(|l| l.leg != leg);
        if running.call.legs.len() == before {
            return Vec::new();
        }
        self.settle(channel_id)
    }

    /// `me` declines the conversation's call, on all their devices.
    pub fn decline(&mut self, channel_id: Id, me: Id) -> Vec<Out> {
        let Some(running) = self.running.get_mut(&channel_id) else { return Vec::new() };
        if !running.call.ringing.contains(&me) {
            return Vec::new();
        }
        running.call.ringing.retain(|p| *p != me);
        self.settle(channel_id)
    }

    /// The call `serial` stops ringing, if it still runs.
    pub fn ring_over(&mut self, channel_id: Id, serial: u64) -> Vec<Out> {
        let Some(running) = self.running.get_mut(&channel_id) else { return Vec::new() };
        if running.serial != serial || running.call.ringing.is_empty() {
            return Vec::new();
        }
        running.call.ringing.clear();
        self.settle(channel_id)
    }

    /// Page `leg` turns its sound or camera on or off.
    pub fn media(&mut self, channel_id: Id, leg: u64, audio: bool, video: bool) -> Vec<Out> {
        let Some(running) = self.running.get_mut(&channel_id) else { return Vec::new() };
        let Some(mine) = running.call.legs.iter_mut().find(|l| l.leg == leg) else { return Vec::new() };
        if (mine.audio, mine.video) == (audio, video) {
            return Vec::new();
        }
        (mine.audio, mine.video) = (audio, video);
        vec![Out::Changed { members: running.members.clone(), call: running.call.clone() }]
    }

    /// Page `from` says something to page `to`, both in the conversation's call.
    pub fn relay(&self, channel_id: Id, from: u64, to: u64, data: String) -> Vec<Out> {
        let Some(running) = self.running.get(&channel_id) else { return Vec::new() };
        let has = |leg: u64| running.call.legs.iter().any(|l| l.leg == leg);
        if from == to || !has(from) || !has(to) {
            return Vec::new();
        }
        vec![Out::Relay { to, channel_id, from, data }]
    }

    /// Page `leg` closed: it leaves every call it was in.
    pub fn gone(&mut self, leg: u64) -> Vec<Out> {
        let mut places: Vec<Id> =
            self.running.iter().filter(|(_, r)| r.call.legs.iter().any(|l| l.leg == leg)).map(|(id, _)| *id).collect();
        places.sort_unstable_by(|a, b| a.as_str().cmp(b.as_str()));
        places.into_iter().flat_map(|channel_id| self.leave(channel_id, leg)).collect()
    }

    /// After someone left or stopped being rung: the call goes on as it is now, or ends.
    fn settle(&mut self, channel_id: Id) -> Vec<Out> {
        let Some(running) = self.running.get(&channel_id) else { return Vec::new() };
        let people = people_in(&running.call);
        let over = people == 0
            || (running.answered && people < 2 && running.call.ringing.is_empty())
            || (running.direct && !running.answered && running.call.ringing.is_empty());
        if over {
            let members = running.members.clone();
            self.running.remove(&channel_id);
            return vec![Out::Ended { members, channel_id }];
        }
        vec![Out::Changed { members: running.members.clone(), call: running.call.clone() }]
    }
}

/// How many people are in a call (one with two devices in it counts once).
fn people_in(call: &Call) -> usize {
    call.legs.iter().map(|l| l.user_id).collect::<std::collections::HashSet<Id>>().len()
}

/// The conversation `channel_id`, as a call needs it, if `me` is one of its people.
async fn place(state: &AppState, channel_id: Id, me: Id) -> Option<Place> {
    let channel = crate::chat::channel_by_id(&state.db, channel_id).await.ok().flatten()?;
    if !channel.members.contains(&me) {
        return None;
    }
    let mut people = Vec::new();
    for member in &channel.members {
        if let Ok(Some(user)) = crate::auth::user_by_id(&state.db, *member).await
            && !user.is_agent
        {
            people.push(user.id);
        }
    }
    Some(Place { channel_id, direct: channel.kind == polybius_protocol::ChannelKind::Direct, members: channel.members, people })
}

/// What `me`'s page `leg` does about a call.
pub async fn act(state: &AppState, me: Id, leg: u64, action: CallAction) {
    let out = match action {
        CallAction::Start { channel_id, video } => {
            let Some(place) = place(state, channel_id, me).await else { return };
            state.live.calls(|calls| calls.start(&place, me, leg, video, crate::db::now()))
        }
        CallAction::Join { channel_id, video } => state.live.calls(|calls| calls.join(channel_id, me, leg, video)),
        CallAction::Leave { channel_id } => state.live.calls(|calls| calls.leave(channel_id, leg)),
        CallAction::Decline { channel_id } => state.live.calls(|calls| calls.decline(channel_id, me)),
        CallAction::Media { channel_id, audio, video } => state.live.calls(|calls| calls.media(channel_id, leg, audio, video)),
        CallAction::Relay { channel_id, to, data } => {
            // (Nothing a page says to another is that large: a description is a few kilobytes.)
            if data.len() > 64 * 1024 {
                return;
            }
            state.live.calls(|calls| calls.relay(channel_id, leg, to, data))
        }
    };
    send(state, out).await;
}

/// Page `leg` closed.
pub async fn gone(state: &AppState, leg: u64) {
    let out = state.live.calls(|calls| calls.gone(leg));
    send(state, out).await;
}

/// Sends what a change asks.
async fn send(state: &AppState, out: Vec<Out>) {
    for ring_out in tell(state, out) {
        if let Out::Ring { channel_id, serial, rung, caller } = ring_out {
            ring(state, channel_id, serial, rung, caller).await;
        }
    }
}

/// Sends the events a change asks, and gives back the rings it asks.
fn tell(state: &AppState, out: Vec<Out>) -> Vec<Out> {
    let mut rings = Vec::new();
    for out in out {
        match out {
            Out::Changed { members, call } => state.live.send(Some(members), Event::CallChanged(call)),
            Out::Ended { members, channel_id } => state.live.send(Some(members), Event::CallEnded { channel_id }),
            Out::Joined { leg, channel_id, others } => {
                state.live.send_to(leg, Event::CallJoined { channel_id, leg, others });
            }
            Out::Relay { to, channel_id, from, data } => {
                state.live.send_to(to, Event::CallRelay { channel_id, from, data });
            }
            ring @ Out::Ring { .. } => rings.push(ring),
        }
    }
    rings
}

/// Rings `rung`'s devices through a notification (their pages ring by themselves), and stops ringing after `RING`.
async fn ring(state: &AppState, channel_id: Id, serial: u64, rung: Vec<Id>, caller: Id) {
    let name = crate::auth::user_by_id(&state.db, caller).await.ok().flatten().map(|u| u.display_name).unwrap_or_default();
    let channel = crate::chat::channel_by_id(&state.db, channel_id).await.ok().flatten();
    let in_channel =
        channel.as_ref().filter(|c| c.kind == polybius_protocol::ChannelKind::Channel).map(|c| c.shown_name().to_owned());
    // (A call is a call, camera or not: each chooses theirs as they answer.)
    let title = match &in_channel {
        Some(_) => polybius_protocol::words::words("{name} starts a call in {channel}"),
        None => polybius_protocol::words::words("{name} is calling you"),
    };
    let title = title.with("name", &name).with("channel", in_channel.as_deref().unwrap_or_default());
    crate::push::alert(state, rung, move |language| {
        json!({
            "title": title.render(language),
            "body": polybius_protocol::words::words("Open Polybius to answer").render(language),
            "channel": channel_id,
            "tag": format!("call{channel_id}"),
        })
    });
    let state = state.clone();
    tokio::spawn(async move {
        tokio::time::sleep(RING).await;
        // (A ring ending never rings again.)
        let out = state.live.calls(|calls| calls.ring_over(channel_id, serial));
        tell(&state, out);
    });
}

/// `GET /api/calls/ice`: the servers a page asks to find a way to the others' (WebRTC's ICE servers): Polybius's own
/// relay (see `call_relay`), with credentials of the person's own, and the servers `POLYBIUS_ICE_SERVERS` adds (their
/// addresses, separated by spaces or commas), with `POLYBIUS_TURN_USERNAME` and `POLYBIUS_TURN_PASSWORD` for a relay
/// (TURN) among them. No one else's server unless it is given there.
pub async fn ice(crate::auth::CurrentUser(me): crate::auth::CurrentUser) -> axum::Json<serde_json::Value> {
    let given = std::env::var("POLYBIUS_ICE_SERVERS").ok();
    let username = std::env::var("POLYBIUS_TURN_USERNAME").ok().filter(|s| !s.is_empty());
    let password = std::env::var("POLYBIUS_TURN_PASSWORD").ok().filter(|s| !s.is_empty());
    let mut servers = crate::call_relay::ice_servers(me.id);
    servers.extend(ice_servers(given.as_deref(), username, password));
    axum::Json(json!({ "iceServers": servers }))
}

/// The ICE servers, as a page's `RTCPeerConnection` takes them.
fn ice_servers(given: Option<&str>, username: Option<String>, password: Option<String>) -> Vec<serde_json::Value> {
    given
        .unwrap_or_default()
        .split([' ', ','])
        .map(str::trim)
        .filter(|url| url.starts_with("stun:") || url.starts_with("turn:") || url.starts_with("turns:"))
        .map(|url| match (url.starts_with("turn"), &username, &password) {
            (true, Some(user), Some(pass)) => json!({ "urls": url, "username": user, "credential": pass }),
            _ => json!({ "urls": url }),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{c, u};

    const ADA: Id = Id::constant("1whtsi9ed62m"); // u(1)
    const BO: Id = Id::constant("8bha1d9o3190"); // u(2)
    const CY: Id = Id::constant("i0yofyljcuf5"); // u(3)
    const AGENT: Id = Id::constant("9oxzf32sj53a"); // u(9)

    fn direct() -> Place {
        Place { channel_id: c(10), direct: true, members: vec![ADA, BO], people: vec![ADA, BO] }
    }

    fn channel() -> Place {
        Place { channel_id: c(20), direct: false, members: vec![ADA, BO, CY, AGENT], people: vec![ADA, BO, CY] }
    }

    fn ended(out: &[Out]) -> bool {
        out.iter().any(|o| matches!(o, Out::Ended { .. }))
    }

    #[test]
    fn a_call_rings_the_others_and_the_one_who_answers_offers_to_those_in_it() {
        let mut calls = Calls::default();
        let out = calls.start(&channel(), ADA, 100, false, 5);
        assert_eq!(out[0], Out::Joined { leg: 100, channel_id: c(20), others: vec![] });
        // Its people are rung, never its agent nor the caller.
        assert!(matches!(&out[2], Out::Ring { rung, caller: ADA, .. } if *rung == vec![BO, CY]));
        assert_eq!(calls.call(c(20)).unwrap().ringing, [BO, CY]);
        // Everyone in the conversation is told, its agent too (its page shows the call).
        assert!(matches!(&out[1], Out::Changed { members, .. } if members.len() == 4));

        let out = calls.join(c(20), BO, 200, true);
        assert_eq!(out[0], Out::Joined { leg: 200, channel_id: c(20), others: vec![100] });
        let call = calls.call(c(20)).unwrap();
        assert_eq!(call.ringing, [CY]);
        assert_eq!(call.legs[1], CallLeg { leg: 200, user_id: BO, audio: true, video: true });

        // Starting where a call runs joins it.
        let out = calls.start(&channel(), CY, 300, false, 9);
        assert_eq!(out[0], Out::Joined { leg: 300, channel_id: c(20), others: vec![100, 200] });
        assert_eq!(calls.call(c(20)).unwrap().started_by, ADA);
        assert!(!out.iter().any(|o| matches!(o, Out::Ring { .. })));
        // A page joins once; one not of its people never.
        assert!(calls.join(c(20), CY, 300, false).is_empty());
        assert!(calls.join(c(20), u(42), 400, false).is_empty());
    }

    #[test]
    fn a_channels_call_ends_when_one_is_left_alone() {
        let mut calls = Calls::default();
        let out = calls.start(&channel(), ADA, 100, false, 5);
        let Some(Out::Ring { serial, .. }) = out.last() else { panic!() };
        calls.join(c(20), BO, 200, false);
        calls.join(c(20), CY, 300, false);
        // Three in it: one hangs up, the two others go on.
        assert!(!ended(&calls.leave(c(20), 100)));
        // A second hangs up: the last one is not left alone in it.
        assert!(ended(&calls.leave(c(20), 300)));
        assert!(calls.call(c(20)).is_none());

        // While someone is still rung, the one left waits for them; the ring over, the call ends.
        let out = calls.start(&channel(), ADA, 100, false, 5);
        let Some(Out::Ring { serial: later, .. }) = out.last() else { panic!() };
        assert_ne!(serial, later);
        calls.join(c(20), BO, 200, false);
        assert!(!ended(&calls.leave(c(20), 200)), "Cy is still rung");
        assert!(ended(&calls.ring_over(c(20), *later)));

        // Two pages of one person count once: the other leaving ends it.
        calls.start(&channel(), ADA, 100, false, 5);
        calls.join(c(20), ADA, 101, false);
        calls.join(c(20), BO, 200, false);
        calls.join(c(20), CY, 300, false);
        assert!(!ended(&calls.leave(c(20), 200)));
        assert!(ended(&calls.leave(c(20), 300)), "Ada alone, on two pages");
    }

    #[test]
    fn a_channels_call_no_one_answered_waits_for_its_caller() {
        let mut calls = Calls::default();
        let out = calls.start(&channel(), ADA, 100, false, 5);
        let Some(Out::Ring { serial, .. }) = out.last() else { panic!() };
        assert!(!ended(&calls.ring_over(c(20), *serial)));
        // The caller stays, for others to join, until they hang up.
        assert!(ended(&calls.leave(c(20), 100)));
    }

    #[test]
    fn a_direct_call_ends_when_either_leaves_declines_or_does_not_answer() {
        let mut calls = Calls::default();
        calls.start(&direct(), ADA, 100, false, 5);
        calls.join(c(10), BO, 200, false);
        assert!(ended(&calls.leave(c(10), 200)), "one hung up after answering");

        calls.start(&direct(), ADA, 100, false, 5);
        assert!(calls.decline(c(10), ADA).is_empty(), "the caller is not rung");
        assert!(ended(&calls.decline(c(10), BO)), "declined");

        let out = calls.start(&direct(), ADA, 100, true, 5);
        let Some(Out::Ring { serial, .. }) = out.last() else { panic!("{out:?}") };
        assert!(calls.ring_over(c(10), serial + 1).is_empty(), "an older call's ring never ends a newer call");
        assert!(ended(&calls.ring_over(c(10), *serial)), "not answered");

        calls.start(&direct(), ADA, 100, false, 5);
        assert!(ended(&calls.leave(c(10), 100)), "the caller gave up");
    }

    #[test]
    fn a_ring_over_in_a_channel_keeps_the_call() {
        let mut calls = Calls::default();
        let out = calls.start(&channel(), ADA, 100, false, 5);
        let Some(Out::Ring { serial, .. }) = out.last() else { panic!() };
        let out = calls.ring_over(c(20), *serial);
        assert!(!ended(&out));
        assert!(calls.call(c(20)).unwrap().ringing.is_empty());
    }

    #[test]
    fn pages_speak_only_to_pages_in_the_same_call() {
        let mut calls = Calls::default();
        calls.start(&channel(), ADA, 100, false, 5);
        calls.join(c(20), BO, 200, false);
        assert_eq!(
            calls.relay(c(20), 100, 200, "x".into()),
            [Out::Relay { to: 200, channel_id: c(20), from: 100, data: "x".into() }]
        );
        assert!(calls.relay(c(20), 100, 999, "x".into()).is_empty());
        assert!(calls.relay(c(20), 999, 100, "x".into()).is_empty());
        assert!(calls.relay(c(10), 100, 200, "x".into()).is_empty());
    }

    #[test]
    fn sound_and_camera_are_told_and_a_closed_page_leaves() {
        let mut calls = Calls::default();
        calls.start(&channel(), ADA, 100, false, 5);
        calls.join(c(20), BO, 200, false);
        assert_eq!(calls.media(c(20), 100, false, true).len(), 1);
        assert!(calls.media(c(20), 100, false, true).is_empty(), "nothing changed");
        assert!(calls.media(c(20), 999, true, true).is_empty());
        let leg = calls.call(c(20)).unwrap().legs[0];
        assert_eq!((leg.audio, leg.video), (false, true));
        calls.gone(200);
        assert_eq!(calls.call(c(20)).unwrap().legs.len(), 1);
        assert_eq!(calls.of(BO).len(), 1, "its people still see it");
        assert!(calls.of(u(42)).is_empty());
    }

    #[test]
    fn ice_servers_come_from_the_setting() {
        assert!(ice_servers(None, None, None).is_empty(), "no one else's server unless given");
        assert!(ice_servers(Some(""), None, None).is_empty());
        let both = ice_servers(
            Some("stun:stun.example.com:3478, turn:turn.example.com:3478 http://nope"),
            Some("u".into()),
            Some("p".into()),
        );
        assert_eq!(
            both,
            [
                json!({ "urls": "stun:stun.example.com:3478" }),
                json!({ "urls": "turn:turn.example.com:3478", "username": "u", "credential": "p" })
            ]
        );
    }
}
