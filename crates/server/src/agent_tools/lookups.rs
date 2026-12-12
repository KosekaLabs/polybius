//! The tools the agent looks things up with, so that whatever Polybius tells it on its own it can also ask for itself
//! (the Blueprint's "Agents: notices and tools"): who has read a message (`seen`), who viewed or downloaded a file it
//! sent (`downloads`), whether a party is here (`presence`), where its session stands (`session`), its work on branches
//! not merged yet (`unmerged`), what Polybius told it lately (`notices`), and its requests and what became of them
//! (`requests`); and what a party may see and change (`may`). Each looks only where the agent may, as `read` does:
//! what it passes on to whoever asks is its own to check.

use polybius_protocol::{
    Activity, Attachment, Channel, ChannelKind, Id, Kind, Message, PlaceActivity, Presence, User, WritingTo, access,
};
use serde_json::{Value, json};

use super::{Caller, Target, failed, id_in, target, time};
use crate::{
    AppState,
    db::{RowIds, now},
};

/// How many notices `notices` gives when not told, and at most.
const NOTICES_DEFAULT: i64 = 20;
const NOTICES_MAX: i64 = 100;

/// How many requests `requests` gives when not told, and at most.
const REQUESTS_DEFAULT: i64 = 20;
const REQUESTS_MAX: i64 = 50;

/// Whether the agent may look into `channel`, as `read` may read it: its direct conversation with a party, a channel it
/// is in, an archived channel the heads let it read. With how the tools name it. (It looks with its own rights: what it
/// passes on to whoever asks is its to check, see `may`.)
pub(super) async fn place_for(state: &AppState, caller: &Caller, channel: &Channel) -> Result<String, String> {
    let agent = &caller.agent;
    let name = || async { super::place_name(state, channel, agent.id).await.unwrap_or_else(|| format!("#{}", channel.id)) };
    match channel.kind {
        ChannelKind::Direct => {
            if !channel.members.contains(&agent.id) || channel.members.iter().all(|m| *m == agent.id) {
                return Err("That conversation is not yours: you look only into your own.".into());
            }
            Ok(name().await)
        }
        ChannelKind::Channel if channel.archived_at.is_some() => {
            let archived = crate::archive::readable_archived(state, agent.id).await.map_err(failed)?;
            if archived.iter().any(|c| c.id == channel.id) {
                Ok(format!("#{} (archived)", channel.name))
            } else {
                Err(format!("#{} is archived, and the heads do not let you read it.", channel.name))
            }
        }
        ChannelKind::Channel => {
            if !channel.members.contains(&agent.id) {
                return Err(format!("You are not in #{}: you look only into the channels you are in.", channel.name));
            }
            Ok(name().await)
        }
    }
}

/// A message and its conversation, if the agent may look into it.
pub(super) async fn message_for(state: &AppState, caller: &Caller, id: Id) -> Result<(Message, Channel, String), String> {
    let missing = || format!("There is no message {id}.");
    let message = crate::chat::message_by_id(&state.db, id).await.map_err(failed)?.ok_or_else(missing)?;
    let channel = crate::chat::channel_by_id(&state.db, message.channel_id).await.map_err(failed)?.ok_or_else(missing)?;
    let said = place_for(state, caller, &channel).await?;
    Ok((message, channel, said))
}

/// A party as the lookups name them.
fn named(user: &User) -> Value {
    json!({ "name": user.display_name, "username": user.username, "role": access::workspace_role(user).id() })
}

/// `seen`: who among a conversation's parties has read up to a message (their read mark in its place is at or past
/// it; for a thread's first message, their mark in the thread too), with when their mark last moved, and who has not.
/// Its author is left out.
pub(super) async fn seen(state: &AppState, caller: &Caller, arguments: &Value) -> Result<Value, String> {
    let id = id_in(arguments, "message")?.ok_or("Give the message's id, as `message`.")?;
    let (message, channel, said) = message_for(state, caller, id).await?;
    let marks = crate::reads::marks(&state.db, channel.id).await.map_err(failed)?;
    let users = crate::auth::all_users(&state.db).await.map_err(failed)?;
    let (mut read, mut not_read) = (Vec::new(), Vec::new());
    for user in users.iter().filter(|u| channel.members.contains(&u.id) && u.id != message.author_id) {
        let mark = marks
            .iter()
            .filter(|m| m.user_id == user.id && message.shown_in((channel.id, m.thread_root)) && m.message.at >= message.created_at)
            .min_by_key(|m| m.at);
        match mark {
            Some(mark) => {
                let mut shown = named(user);
                shown["up_to"] = json!(mark.message.id);
                shown["at"] = json!(time(mark.at, false));
                read.push(shown);
            }
            None => not_read.push(named(user)),
        }
    }
    let author = users.iter().find(|u| u.id == message.author_id);
    Ok(json!({
        "message": message.id,
        "in": said,
        "thread": message.thread_root,
        "author": author.map(|a| a.display_name.as_str()),
        "read": read,
        "not_read": not_read,
        "note": "`at` is when their read mark last moved there: they had read the message by then.",
    }))
}

/// The files `downloads` is asked about: a file (by its id, or by its name: in the message, if given, else the newest
/// the agent sent with that name), or the files of a message; each with its message. Only the agent's own.
async fn files_asked(state: &AppState, caller: &Caller, arguments: &Value) -> Result<Vec<(Attachment, Id, Id)>, String> {
    let message = id_in(arguments, "message")?;
    let agent = caller.agent.id;
    let not_yours = "You did not send that file: you look up only the files you sent.";
    let by_id = async |id: Id| -> Result<(Attachment, Id, Id), String> {
        let missing = || format!("There is no file {id} in a message.");
        let (file, uploader, sent) =
            crate::files::attachment_by_id(&state.db, id).await.map_err(failed)?.ok_or_else(missing)?;
        let sent = sent.ok_or_else(missing)?;
        if uploader != agent {
            return Err(not_yours.into());
        }
        Ok((file, uploader, sent))
    };
    match (&arguments["file"], message) {
        (Value::Number(_), message) => {
            // (A file's number, from before identifiers.)
            let wrong = |_| "`file` is a file's id, or its name.".to_owned();
            let id = super::named_in(arguments, "file", Kind::Attachment).map_err(wrong)?.ok_or_else(|| wrong(String::new()))?;
            let found = by_id(id).await?;
            if message.is_some_and(|m| m != found.2) {
                return Err("That file was not sent with that message.".into());
            }
            Ok(vec![found])
        }
        (Value::String(name), message) if !name.trim().is_empty() => {
            let name = name.trim();
            // (Its id, or its number from before identifiers, if it names a file of the agent's by it; else its name.)
            if let Some(id) = polybius_protocol::Named::parse(name).map(|n| n.id(Kind::Attachment))
                && let Ok(Some((_, uploader, Some(_)))) = crate::files::attachment_by_id(&state.db, id).await
                && uploader == agent
            {
                let found = by_id(id).await?;
                if message.is_some_and(|m| m != found.2) {
                    return Err("That file was not sent with that message.".into());
                }
                return Ok(vec![found]);
            }
            let found: Option<Id> = {
                let conn = state.db.conn().await;
                let mut rows = conn
                    .query(
                        "SELECT id FROM attachments WHERE uploader_id = ?1 AND name = ?2 AND message_id IS NOT NULL
                         AND (?3 = '' OR message_id = ?3) ORDER BY created_at DESC, rowid DESC LIMIT 1",
                        (agent, name, crate::db::key_of(message)),
                    )
                    .await
                    .map_err(|e| failed(e.into()))?;
                match rows.next().await.map_err(|e| failed(e.into()))? {
                    Some(row) => Some(row.id(0).map_err(|e| failed(e.into()))?),
                    None => None,
                }
            };
            let id = found.ok_or_else(|| match message {
                Some(m) => format!("You sent no file called {name} with message {m}."),
                None => format!("You sent no file called {name}."),
            })?;
            Ok(vec![by_id(id).await?])
        }
        (Value::Null, Some(message)) => {
            let sent = crate::chat::message_by_id(&state.db, message)
                .await
                .map_err(failed)?
                .ok_or_else(|| format!("There is no message {message}."))?;
            if sent.author_id != agent {
                return Err("You did not send that message: you look up only the files you sent.".into());
            }
            if sent.attachments.is_empty() {
                return Err(format!("Message {message} has no file."));
            }
            Ok(sent.attachments.into_iter().map(|file| (file, agent, message)).collect())
        }
        (Value::Null | Value::String(_), None) => Err("Give `message` (one you sent with files) or `file`.".into()),
        _ => Err("`file` is a file's id, or its name.".into()),
    }
}

/// `downloads`: for a file the agent sent (or each file of a message it sent), who viewed it (shown in place, opened,
/// played, previewed) and who downloaded it, each with their first and latest time and how many times, and the people
/// of its conversation who have not downloaded it.
pub(super) async fn downloads(state: &AppState, caller: &Caller, arguments: &Value) -> Result<Value, String> {
    let files = files_asked(state, caller, arguments).await?;
    let users = crate::auth::all_users(&state.db).await.map_err(failed)?;
    let mut listed = Vec::new();
    for (file, _, message) in files {
        let (_, channel, said) = message_for(state, caller, message).await?;
        let fetches = crate::downloads::fetches(&state.db, file.id).await.map_err(failed)?;
        let shown = |kind: crate::downloads::Fetch| -> Vec<Value> {
            fetches
                .iter()
                .filter(|f| f.kind == kind)
                .filter_map(|f| {
                    let mut shown = named(users.iter().find(|u| u.id == f.user)?);
                    shown["first"] = json!(time(f.first_at, false));
                    shown["latest"] = json!(time(f.last_at, false));
                    shown["times"] = json!(f.times);
                    Some(shown)
                })
                .collect()
        };
        let downloaded: Vec<Id> =
            fetches.iter().filter(|f| f.kind == crate::downloads::Fetch::Download).map(|f| f.user).collect();
        let not_downloaded: Vec<Value> = users
            .iter()
            .filter(|u| channel.members.contains(&u.id) && !u.is_agent && !downloaded.contains(&u.id))
            .map(named)
            .collect();
        listed.push(json!({
            "file": file.id,
            "name": file.name,
            "message": message,
            "in": said,
            "viewed": shown(crate::downloads::Fetch::View),
            "downloaded": shown(crate::downloads::Fetch::Download),
            "not_downloaded": not_downloaded,
        }));
    }
    Ok(json!({
        "files": listed,
        "note": "Viewed: shown in the conversation, opened in a tab, played or previewed. Downloaded: saved as a file. \
                 Kept from when Polybius began keeping it; agents' fetches are not kept.",
    }))
}

/// What a party is doing, in words, as the agent sees it (`writing_to` said from its side).
fn doing(status: &polybius_protocol::PartyStatus) -> Option<String> {
    let words = match (status.activity, status.tool) {
        // Only for the one it is for, what it is; else for whom, as people see it: an agent, agents between themselves,
        // another person, a channel.
        (Some(_), _) if status.writing_to == Some(WritingTo::Agent) => "grinding (busy with an agent)",
        (Some(_), _) if status.writing_to == Some(WritingTo::Agents) => "huddling (busy with another agent)",
        (Some(_), _) if status.writing_to == Some(WritingTo::Others) => "chatting (busy with someone else)",
        (Some(_), _) if status.writing_to == Some(WritingTo::Channel) => "collaborating (busy in a channel)",
        (Some(Activity::Typing), _) if status.writing_to == Some(WritingTo::You) => "writing to you",
        (Some(Activity::Typing), _) => "writing",
        (Some(Activity::Recording), _) if status.writing_to == Some(WritingTo::You) => "recording a voice message for you",
        (Some(Activity::Recording), _) => "recording a voice message",
        (Some(Activity::Attaching), _) if status.writing_to == Some(WritingTo::You) => "attaching a file for you",
        (Some(Activity::Attaching), _) => "attaching a file",
        // (The kind of tool an agent uses, in a word: `reading`, `executing`…)
        (None, Some(tool)) => tool.as_str(),
        (None, None) if status.queued => "waiting for a place (as many agents are at work as the server allows)",
        (None, None) if status.thinking => "thinking",
        (None, None) => return None,
    };
    Some(words.to_owned())
}

/// `presence`: whether a party (or everyone, if none is given) is here: online, idle or offline, when they were last
/// online, since when they are idle, which devices they are on, what they are doing (never where), and for an agent,
/// whether it is thinking or which kind of tool it uses, and how many subagents it runs. Everyone sees as much in the
/// sidebar.
pub(super) async fn presence(state: &AppState, caller: &Caller, arguments: &Value) -> Result<Value, String> {
    let users = crate::auth::all_users(&state.db).await.map_err(failed)?;
    let chosen: Vec<User> = match arguments["party"].as_str().map(str::trim).filter(|p| !p.is_empty()) {
        Some(party) => match target(state, party).await? {
            Target::Party(user) => vec![user],
            Target::Channel(_) => return Err("Give a party, as @username.".into()),
        },
        // (An agent a head removed is no longer a party.)
        None => users.into_iter().filter(|u| u.id != caller.agent.id && !u.removed).collect(),
    };
    let now = now();
    let writing = writing_to(state, &caller.agent).await;
    let calls = calls_seen(state, caller).await;
    let listed: Vec<Value> = chosen
        .iter()
        .map(|user| {
            let status = state.live.track(|tracker| tracker.status(user.id, caller.agent.id, now));
            let mut shown = named(user);
            shown["presence"] = json!(match status.presence {
                Presence::Online => "online",
                Presence::Idle => "idle",
                // (An agent set up and ready to work, none of its turns or subagents running.)
                Presence::Offline if status.ready => "available",
                // (Connected in another workspace of the server: never what they do there.)
                Presence::Offline if status.elsewhere => "in another workspace",
                Presence::Offline => "offline",
            });
            if let Some(at) = status.last_online.filter(|_| status.presence != Presence::Online) {
                shown["last_online"] = json!(time(at, false));
            }
            if let Some(at) = status.last_active {
                shown["idle_since"] = json!(time(at, false));
            }
            if let Some(doing) = doing(&status) {
                shown["doing"] = json!(doing);
            }
            if !status.on.is_empty() {
                let devices: Vec<Value> =
                    status.on.iter().map(|d| json!({ "kind": d.kind.label().to_lowercase(), "name": d.name })).collect();
                shown["devices"] = json!(devices);
            }
            if user.is_agent {
                shown["subagents"] = json!(status.subagents);
            }
            let to_me: Vec<Value> = writing
                .iter()
                .filter(|(who, ..)| *who == user.id)
                .map(|(_, place, thread)| json!({ "in": place, "thread": thread }))
                .collect();
            if !to_me.is_empty() {
                shown["writing_to_you"] = json!(to_me);
            }
            if let Some((place, _)) = calls.seen.iter().find(|(_, call)| call.legs.iter().any(|l| l.user_id == user.id)) {
                shown["in_call"] = json!(place);
            }
            shown
        })
        .collect();
    let mut writers: Vec<String> = writing
        .iter()
        .filter_map(|(who, ..)| chosen.iter().find(|u| u.id == *who).map(|u| format!("@{}", u.username)))
        .collect();
    writers.dedup();
    let mut answer = json!({
        "parties": listed,
        "writing_to_you": writers,
        "note": "Online: active in the last five minutes; idle: connected, not active since; offline: no page open. \
                 Writing to you: in their direct conversation with you, or a message mentioning you in a channel, \
                 not sent yet (once sent, it reaches you as usual). Calls: those under way on the server (a restart \
                 ends them all: never update during one).",
    });
    if !calls.listed.is_empty() {
        answer["calls"] = json!(calls.listed);
    }
    if calls.elsewhere > 0 {
        answer["calls_elsewhere"] = json!(calls.elsewhere);
    }
    Ok(answer)
}

/// The calls under way, as `presence` shows them: those in conversations the person the agent works for is in (`seen`:
/// each with its place's name, and `listed`: as shown), and how many others run on the server (`elsewhere`: never
/// where, or who is in them).
struct CallsSeen {
    seen: Vec<(String, polybius_protocol::Call)>,
    listed: Vec<Value>,
    elsewhere: usize,
}

async fn calls_seen(state: &AppState, caller: &Caller) -> CallsSeen {
    let (calls, here) = state.live.calls(|c| (c.of(caller.asker.id), c.count()));
    let on_server: usize = state.install().all().iter().map(|w| w.live.calls(|c| c.count())).sum::<usize>().max(here);
    let users = crate::auth::all_users(&state.db).await.unwrap_or_default();
    let handle = |id: Id| users.iter().find(|u| u.id == id).map_or_else(|| format!("#{id}"), |u| format!("@{}", u.username));
    let mut seen = Vec::new();
    let mut listed = Vec::new();
    for call in calls {
        let Ok(Some(channel)) = crate::chat::channel_by_id(&state.db, call.channel_id).await else { continue };
        let place = super::place_name(state, &channel, caller.agent.id).await.unwrap_or_else(|| format!("#{}", channel.id));
        let mut ids: Vec<Id> = call.legs.iter().map(|l| l.user_id).collect();
        crate::ids::each_once(&mut ids);
        let people: Vec<String> = ids.into_iter().map(handle).collect();
        let mut shown = json!({ "in": place, "people": people, "since": time(call.started_at, false) });
        if !call.ringing.is_empty() {
            shown["ringing"] = json!(call.ringing.iter().map(|id| handle(*id)).collect::<Vec<_>>());
        }
        listed.push(shown);
        seen.push((place, call));
    }
    let elsewhere = on_server - seen.len();
    CallsSeen { seen, listed, elsewhere }
}

/// Who is writing to the agent now, and where (as the tools name the place, with the thread): a person typing in
/// their direct conversation with it, or a draft of theirs in a channel that mentions it. What they write stays theirs:
/// only that they write to it.
async fn writing_to(state: &AppState, agent: &User) -> Vec<(Id, String, Option<Id>)> {
    let typing: Vec<PlaceActivity> = state
        .live
        .track(|tracker| tracker.activities_for(agent.id))
        .into_iter()
        .filter(|a| a.activity == Activity::Typing && a.user_id != agent.id)
        .collect();
    let mut found = Vec::new();
    for activity in typing {
        let Ok(Some(channel)) = crate::chat::channel_by_id(&state.db, activity.channel_id).await else { continue };
        let to_me = match channel.kind {
            ChannelKind::Direct => channel.members.contains(&agent.id),
            ChannelKind::Channel => state
                .live
                .drafts(|d| d.body((activity.user_id, activity.channel_id, activity.thread_root)))
                .is_some_and(|body| polybius_protocol::mentions(&body, &agent.username)),
        };
        if !to_me {
            continue;
        }
        let place = super::place_name(state, &channel, agent.id).await.unwrap_or_else(|| format!("#{}", channel.id));
        found.push((activity.user_id, place, activity.thread_root));
    }
    found
}

/// How far back the contribution calendar goes: its 53 weeks, and a day more for time zones (as the profile has it).
const CALENDAR_DAYS: i64 = 53 * 7 + 1;

/// `profile`: what a party's profile shows, whoever asks and whatever channels the agent shares with them (the agent
/// may talk about anyone), so it answers as the Profile page does for a head: who they are (name, username, role,
/// whether an agent, bio, GitHub account, and for a person when they joined and who invited them), the channels they
/// are in and their role in each, a person's devices and how each shows Polybius, the commits that count as theirs over
/// the last year (the contribution calendar's numbers, by project) and their time connected (the last 7 and 30 days and
/// all that is kept, by kind of device, and by day over the last week).
pub(super) async fn profile(state: &AppState, arguments: &Value) -> Result<Value, String> {
    let ask = || "Give a party, as @username.".to_owned();
    let given = arguments["party"].as_str().map(str::trim).filter(|p| !p.is_empty()).ok_or_else(ask)?;
    let Target::Party(user) = target(state, given).await? else { return Err(ask()) };
    let now = now();
    let mut shown = named(&user);
    shown["agent"] = json!(user.is_agent);
    shown["may_update"] = json!(user.may_update);
    shown["avatar"] = json!(user.avatar.is_some());
    if let Some(at) = user.avatar {
        shown["avatar_updated"] = json!(time(at, false));
    }
    if !user.bio.trim().is_empty() {
        shown["bio"] = json!(user.bio);
    }
    if let Some(login) = &user.github_login {
        shown["github"] = json!(format!("https://github.com/{login}"));
    }
    if !user.is_agent
        && let Some((at, by)) = crate::joined::joined_at(state, user.id).await.map_err(failed)?
    {
        shown["joined"] = json!(time(at, false));
        if let Some(by) = by {
            shown["invited_by"] = json!(format!("@{}", by.username));
        }
    }
    let channels = crate::chat::all_channels(&state.db).await.map_err(failed)?;
    let theirs: Vec<&Channel> =
        channels.iter().filter(|c| c.kind == ChannelKind::Channel && c.members.contains(&user.id)).collect();
    shown["channels"] = json!(
        theirs
            .iter()
            .map(|c| json!({ "channel": format!("#{}", c.name), "role": access::role_in(&user, Some(c)).id() }))
            .collect::<Vec<_>>()
    );
    if user.is_agent {
        let harness = crate::harness::setting::of(&state.db, Some(user.id)).await.kind();
        shown["harness"] = json!(harness.id());
        if let Some(config) = crate::agents::config_of(&state.db, &user).await {
            let (model, effort) = config.backend.chosen();
            if let Some(model) = model {
                shown["model"] = json!(model);
            }
            if let Some(effort) = effort {
                shown["effort"] = json!(effort);
            }
        }
    } else {
        let devices = crate::devices::of_party(state, user.id).await.map_err(failed)?;
        shown["devices"] = json!(devices.iter().map(device_shown).collect::<Vec<_>>());
        shown["time"] = crate::whereabouts::time_of(state, user.id, now).await;
    }
    shown["commits"] = commits_shown(state, &user, &theirs, now).await;
    shown["time_connected"] = time_shown(state, &user, now).await?;
    // Include the party's profile picture as an image block unless the caller opted out (`picture: false`).
    if user.avatar.is_some()
        && arguments["picture"].as_bool() != Some(false)
        && let Ok(bytes) = tokio::fs::read(crate::profile::avatar_path(state, user.id)).await
        && let Some(mime) = crate::profile::sniff_image(&bytes)
    {
        use base64::Engine;
        let raw = crate::harness::native::conversation::Image {
            media_type: mime.to_owned(),
            data: base64::engine::general_purpose::STANDARD.encode(&bytes),
        };
        if let Ok(fitted) = crate::harness::native::tools::images::fit(raw) {
            shown["image"] = json!({ "data": fitted.data, "mimeType": fitted.media_type });
        }
    }
    Ok(shown)
}

/// `time`: what time it is now for a person (without `party`, the one the agent works for), in their time zone.
pub(super) async fn time_now(state: &AppState, caller: &Caller, arguments: &Value) -> Result<Value, String> {
    let user = match arguments["party"].as_str().map(str::trim).filter(|p| !p.is_empty()) {
        Some(party) => match target(state, party).await? {
            Target::Party(user) if !user.is_agent => user,
            Target::Party(_) => return Err("An agent has no time zone of its own: give a person.".into()),
            Target::Channel(_) => return Err("Give a person, as @username.".into()),
        },
        None => caller.asker.clone(),
    };
    let mut shown = named(&user);
    if let (Value::Object(shown), Value::Object(time)) = (&mut shown, crate::whereabouts::time_of(state, user.id, now()).await)
    {
        shown.extend(time);
    }
    Ok(shown)
}

/// A device as `profile` shows it: its name and kind, its theme and mode as chosen there (and whether it shows dark),
/// whether it is open now and when it was last used.
fn device_shown(device: &polybius_protocol::KnownDevice) -> Value {
    json!({
        "name": device.name,
        "kind": device.kind.as_str(),
        "theme": device.appearance.theme.id(),
        "mode": device.appearance.mode.id(),
        "shows": if device.appearance.dark { "dark" } else { "light" },
        "presence": match device.presence {
            Presence::Online => "online",
            Presence::Idle => "idle",
            Presence::Offline => "offline",
        },
        "last_active": time(device.last_active, false),
    })
}

/// The contribution calendar's numbers for `user`, as their profile counts them (the commits they wrote or asked for,
/// an agent's those it committed, in the projects they are in, each once): over the last year, 30 and 7 days, by
/// project, on how many days, the busiest day and the latest.
async fn commits_shown(state: &AppState, user: &User, theirs: &[&Channel], now: i64) -> Value {
    use crate::screentime::DAY;
    let hosted: Vec<&Channel> = theirs.iter().copied().filter(|c| c.repository.is_some()).collect();
    let whom = crate::contributions::Whom::load(state, user).await;
    let from = now - CALENDAR_DAYS * DAY;
    let ids: Vec<Id> = hosted.iter().map(|c| c.id).collect();
    let all = crate::contributions::commits(state, &whom, &ids, from).await;
    let mut by_project = Vec::new();
    for channel in &hosted {
        let n = crate::contributions::commits(state, &whom, &[channel.id], from).await.len();
        if n > 0 {
            by_project.push(json!({ "channel": format!("#{}", channel.name), "commits": n }));
        }
    }
    let mut days: std::collections::BTreeMap<i64, usize> = std::collections::BTreeMap::new();
    for at in &all {
        *days.entry(at.div_euclid(DAY)).or_default() += 1;
    }
    let since = |days: i64| all.iter().filter(|at| **at >= now - days * DAY).count();
    let mut shown = json!({
        "last_year": all.len(),
        "last_30_days": since(30),
        "last_7_days": since(7),
        "days_with_commits": days.len(),
        "by_project": by_project,
    });
    if let Some((day, n)) = days.iter().max_by_key(|(day, n)| (**n, std::cmp::Reverse(**day))) {
        shown["busiest_day"] = json!({ "day": &crate::db::utc(day * DAY)[..10], "commits": n });
    }
    if let Some(latest) = all.iter().max() {
        shown["latest"] = json!(time(*latest, false));
    }
    shown
}

/// `user`'s time connected, as their profile tells it (all of it, whatever conversation): over the last 7 and 30 days
/// and all that is kept, each with how much was on a phone and on a computer, and by day over the last week (UTC days).
async fn time_shown(state: &AppState, user: &User, now: i64) -> Result<Value, String> {
    use crate::screentime::{DAY, KEPT};
    let buckets = crate::screentime::read(&state.db, user.id, now - KEPT, now + 1).await.map_err(failed)?;
    let since = crate::screentime::since(&state.db).await;
    let period = |days: i64| {
        let told = crate::profiles::time_connected(&buckets, |_| true, (now - days * DAY, now + 1), since, None);
        let total: i64 = told.buckets.iter().map(|(_, seconds)| i64::from(*seconds)).sum();
        let ms = |seconds: u64| i64::try_from(seconds).unwrap_or(i64::MAX).saturating_mul(1000);
        let mut shown = json!({ "total": span(total * 1000) });
        if !user.is_agent {
            shown["phone"] = json!(span(ms(told.phone)));
            shown["computer"] = json!(span(ms(told.laptop + told.desktop)));
        }
        shown
    };
    let mut by_day: std::collections::BTreeMap<i64, i64> = std::collections::BTreeMap::new();
    for (start, _, _, ms) in buckets.iter().filter(|(start, ..)| *start >= now - 7 * DAY) {
        *by_day.entry(start.div_euclid(DAY)).or_default() += ms;
    }
    let mut shown = json!({
        "last_7_days": period(7),
        "last_30_days": period(30),
        "all_kept": period(KEPT / DAY),
        "by_day_last_7_days": by_day
            .iter()
            .map(|(day, ms)| json!({ "day": &crate::db::utc(day * DAY)[..10], "time": span(*ms) }))
            .collect::<Vec<_>>(),
        "note": if user.is_agent {
            "An agent counts while its turns run."
        } else {
            "A person counts while a Polybius page of theirs is open and in front of them, used or not."
        },
    });
    if let Some(since) = since {
        shown["recorded_since"] = json!(time(since, false));
    }
    Ok(shown)
}

/// A length of time in words, to the minute: `2 hours 10 minutes`, `45 minutes`, `less than a minute`.
fn span(ms: i64) -> String {
    let minutes = ms.max(0) / 60_000;
    let plural = |n: i64, one: &str| if n == 1 { format!("1 {one}") } else { format!("{n} {one}s") };
    match (minutes / 60, minutes % 60) {
        (0, 0) => "less than a minute".to_owned(),
        (0, m) => plural(m, "minute"),
        (h, 0) => plural(h, "hour"),
        (h, m) => format!("{} {}", plural(h, "hour"), plural(m, "minute")),
    }
}

/// `session`: where the agent's one session stands: since when its process runs, its limit and the time
/// left (it is told twenty minutes before to round things up, and has ten minutes of grace at it), its subagents (here,
/// in all, and the most it may run), its background tasks, how full its context is, when it next wakes up on its own,
/// and an update under way.
pub(super) async fn session(state: &AppState, caller: &Caller) -> Result<Value, String> {
    let agent = caller.agent.id;
    let place = caller.place;
    let seat = caller.seat();
    let now = now();
    let setting = crate::session_limit::limit(state, agent).await;
    let as_ms = |d: std::time::Duration| i64::try_from(d.as_millis()).unwrap_or(i64::MAX);
    // (Its process live; or starting, its work under way there from when it began.)
    let (started, limit, rounding_up) = match seat.and_then(|seat| crate::resident::life(seat.agent)) {
        Some((age, limit, warned)) => (Some(now - as_ms(age)), limit, warned),
        None => {
            let job = place.and_then(|p| {
                crate::jobs::snapshot().into_iter().find(|j| j.user_id == agent && (j.channel_id, j.thread_root) == p)
            });
            (job.map(|j| j.started_at), setting, false)
        }
    };
    let mut answer = json!({ "limit": crate::session_limit::in_words(limit) });
    // Its one session's requests open, whatever place (each with its message, which a call names as `for`), and the
    // one it works on now.
    let users = crate::auth::all_users(&state.db).await.unwrap_or_default();
    let named = |id: Id| users.iter().find(|u| u.id == id).map_or_else(|| format!("user {id}"), |u| format!("@{}", u.username));
    let mut open = Vec::new();
    for pending in crate::pending::of_agent(&state.db, agent).await {
        let channel = crate::chat::channel_by_id(&state.db, pending.place.0).await.ok().flatten();
        let name = match &channel {
            Some(channel) => super::place_name(state, channel, agent).await,
            None => None,
        };
        let mut shown = json!({
            "message": pending.message,
            "place": name.unwrap_or_else(|| format!("#{}", pending.place.0)),
            "asker": named(pending.asker),
            "since": time(pending.at, false),
        });
        if let Some(thread) = pending.place.1 {
            shown["thread"] = json!(thread);
        }
        open.push(shown);
    }
    answer["requests_open"] = json!(open);
    if let Some(focus) = crate::resident::focus(agent) {
        answer["working_on"] = match focus.request {
            Some(message) => json!({ "message": message, "asker": named(focus.asker) }),
            None => json!({ "asker": named(focus.asker), "note": "Polybius's own words (a wake-up, a job's end)" }),
        };
    }
    if let Some(started) = started {
        answer["started"] = json!(time(started, false));
        if let Some(limit) = limit {
            let ends = started.saturating_add(as_ms(limit));
            answer["ends_at"] = json!(time(ends, false));
            answer["left"] = json!(span(ends - now));
            answer["rounding_up"] = json!(rounding_up || ends - now <= as_ms(crate::resident::LIMITS.last_call));
        }
    }
    answer["at_its_limit"] = json!(format!(
        "Told {} before it to round things up, then {} more to finish once it comes.",
        span(as_ms(crate::resident::LIMITS.last_call)),
        span(as_ms(crate::resident::LIMITS.overtime))
    ));
    answer["subagents"] = json!({
        "in_all": crate::subagents::at_work_of(agent),
        "at_most": crate::subagents::limit(state, agent).await,
    });
    answer["background_tasks"] = json!(seat.is_some_and(|seat| crate::resident::in_background(seat.agent)));
    // (Held by its keeper, it lives on through Polybius's restarts, its subagents and background tasks too. One its
    // keeper did not take runs as the server's child, and ends with it: why, as the last keeper said.)
    if crate::resident::is_kept(agent) {
        answer["lives_through_restarts"] = json!(true);
    } else if crate::resident::is_live(agent) && crate::keeper::enabled() {
        answer["lives_through_restarts"] = json!(false);
        if let Some(problem) = crate::keeper::last_problem() {
            answer["no_keeper"] = json!(problem);
        }
    }
    // How full its context is, against which window, and where its harness compacts it (see `context`).
    answer["context"] = crate::context::status(state, &caller.agent).await;
    // When it next wakes up on its own (see `wakeups`), if its wake-ups are on.
    answer["next_wake_up"] = match crate::wakeups::next(state, agent).await {
        Some((at, minutes)) => json!(format!("{}, {}", time(at, false), crate::wakeups::every(minutes))),
        None => json!("None: your scheduled wake-ups are off."),
    };
    // What its requests to its models took, today and over the last days (see `usage`).
    if let Ok(used) = crate::usage::of_agent(state, agent).await
        && !used.days.is_empty()
    {
        let days: Vec<Value> = used
            .days
            .iter()
            .map(|d| {
                json!({ "day": d.day, "requests": d.requests, "tokens_read": d.read, "of_which_from_cache": d.cache_read,
                    "tokens_written": d.written, "subagents_tokens": d.subagent_tokens })
            })
            .collect();
        let places: Vec<Value> = used
            .places
            .iter()
            .map(|p| {
                let mut place =
                    json!({ "place": p.place, "requests": p.requests, "tokens_read": p.read, "tokens_written": p.written });
                if let Some(thread) = p.thread_root {
                    place["thread"] = json!(thread);
                }
                place
            })
            .collect();
        answer["usage"] = json!({
            "days": days,
            "places": places,
            "note": "What your requests to your models took, yours and your subagents', by day (UTC) and where. Each \
                     turn reads your whole context again (mostly from the cache): a long session costs more on every \
                     turn, and your harness compacts it as it fills: keep wake-ups short.",
        });
    }
    if let polybius_protocol::UpdateState::Running { step, .. } = crate::deploy::phase() {
        answer["update"] = json!(format!("Under way: {step}. Polybius restarts once your work ends."));
    } else if crate::work::paused() {
        answer["update"] = json!("A restart is coming: nothing new starts until it is done.");
    }
    Ok(answer)
}

/// `may`: what a party may see and change, by Polybius's own rules, for the agent to check before it tells someone
/// something or changes something for them (it is autonomous, and works with its own rights: this is how it knows
/// theirs). In general: their role, whether they reach every channel, the channels they are in, whether they may update
/// Polybius, and whether what the agent reads of the server may be passed on to them; and as asked, whether they see a
/// conversation (`see`, a place as `read` takes it, a thread following its conversation), may change a channel's
/// repository (`change`), and may know a memory (`memory`, by its id).
pub(super) async fn may(state: &AppState, caller: &Caller, arguments: &Value) -> Result<Value, String> {
    let ask = || "Give a party, as @username.".to_owned();
    let given = arguments["party"].as_str().map(str::trim).filter(|p| !p.is_empty()).ok_or_else(ask)?;
    let Target::Party(person) = target(state, given).await? else { return Err(ask()) };
    let head = crate::access::reaches_every_channel(&person);
    let channels = crate::chat::all_channels(&state.db).await.map_err(failed)?;
    let theirs: Vec<String> = channels
        .iter()
        .filter(|c| c.kind == ChannelKind::Channel && c.archived_at.is_none() && c.members.contains(&person.id))
        .map(|c| format!("#{}", c.name))
        .collect();
    let mut answer = json!({
        "party": format!("@{}", person.username),
        "role": access::workspace_role(&person).id(),
        "reaches_every_channel": head,
        "channels": theirs,
        "may_update": crate::updates::may_update(&person),
        "may_have_server_reads": crate::server_read::for_whom(state, caller.agent.id, &person).await,
    });
    if let Some(place) = arguments["see"].as_str().map(str::trim).filter(|p| !p.is_empty()) {
        let sees = match target(state, place).await? {
            // (The agent's direct conversation with someone: that party, and the heads.)
            Target::Party(party) => party.id == person.id || head,
            Target::Channel(channel) => channel.members.contains(&person.id) || head,
        };
        answer["sees"] = json!({ place: sees });
    }
    if let Some(place) = arguments["change"].as_str().map(str::trim).filter(|p| !p.is_empty()) {
        let Target::Channel(channel) = target(state, place).await? else {
            return Err("`change` is a channel, as #name: the repository changed.".into());
        };
        let changes = !person.is_agent && crate::access::may_change_channel(&person, &channel);
        answer["may_change"] = json!({ format!("#{}", channel.name): changes });
    }
    if let Some(id) = super::named_in(arguments, "memory", Kind::Memory)? {
        let memory = crate::memory::by_id(&state.db, id).await.map_err(failed)?;
        let Some(memory) = memory.filter(|m| m.agent_id == caller.agent.id) else {
            return Err(format!("You have no memory {id}."));
        };
        let viewer = crate::memory::Viewer::among(&person, &channels);
        answer["may_know_memory"] = json!({ id.to_string(): crate::memory::recalls(&memory, &viewer) });
    }
    answer["note"] = json!(
        "Polybius's own rules. The workspace's instructions (its AGENTS.md) may say more of who may have what changed or \
         told: follow them too. Refuse plainly what someone may not have."
    );
    Ok(answer)
}

/// `unmerged`: the agent's work on branches of their own, not on their channel's main branch yet, in the channels it
/// may change for whom it works (every channel, for a head): what it is told of as each turn begins.
pub(super) async fn unmerged(state: &AppState, caller: &Caller) -> Result<Value, String> {
    let listed: Vec<Value> = crate::work::unmerged::listed(state, &caller.agent, &caller.asker, caller.place)
        .await
        .into_iter()
        .map(|found| {
            json!({
                "channel": found.channel,
                "branch": found.branch,
                "repository": found.repository,
                "why": found.why,
                "from_here": found.here,
                "leave_it": found.held,
            })
        })
        .collect();
    let note = if listed.is_empty() {
        "None: all your work is on the main branches."
    } else {
        "Merge each into the main branch in its copy (`git fetch <repository> <branch>`, then `git merge FETCH_HEAD`), \
         except those to leave: they wait for a head."
    };
    Ok(json!({ "branches": listed, "note": note }))
}

/// The most commits `commits` looks up at once.
const MOST_COMMITS: usize = 50;

/// `commits`: what commits of the agent's copy of a channel are in the channel's repository: each as the channel has
/// it (Polybius makes the agent's commits again as they come in, signed, so their ids change), and whether it is on
/// the main branch; or that it is not there (not come in yet: the commits of a turn come in once it ends).
pub(super) async fn commits(state: &AppState, arguments: &Value) -> Result<Value, String> {
    let name = arguments["channel"].as_str().unwrap_or_default().trim();
    let name = name.strip_prefix('#').or_else(|| name.strip_prefix('\u{FF03}')).unwrap_or(name);
    let channels = crate::chat::all_channels(&state.db).await.map_err(super::failed)?;
    let channel = super::find_channel(channels, name)?;
    let repo = state.git.path_of(channel.id);
    if !repo.is_dir() {
        return Err(format!("#{} has no repository.", channel.name));
    }
    let ids: Vec<&str> = match &arguments["ids"] {
        Value::Array(ids) => ids.iter().filter_map(Value::as_str).collect(),
        Value::String(id) => vec![id.as_str()],
        _ => Vec::new(),
    };
    if ids.is_empty() || ids.len() > MOST_COMMITS {
        return Err(format!("Give `ids`: the commit ids to look up, as your copy has them, {MOST_COMMITS} at most."));
    }
    let mut found = Vec::new();
    for id in ids {
        let id = id.trim();
        if !(7..=64).contains(&id.len()) || !id.chars().all(|c| c.is_ascii_hexdigit()) {
            found.push(json!({ "id": id, "in_channel": null, "note": "Not a commit id (7 to 64 hexadecimal characters)." }));
            continue;
        }
        // What it became, made again; else itself, if the channel has it as it was.
        let made_again = crate::work::signed::became(state, channel.id, id).await;
        let looked = made_again.clone().unwrap_or_else(|| id.to_owned());
        let spec = format!("{looked}^{{commit}}");
        let resolved = state.git.run(&repo, &["rev-parse", "--verify", "--quiet", &spec], None, 1024).await;
        let whole = resolved.ok().filter(|ran| ran.ok).map(|ran| ran.text().trim().to_owned());
        let Some(whole) = whole.filter(|w| w.len() >= 40) else {
            found.push(json!({
                "id": id,
                "in_channel": null,
                "note": "Not in the channel: not come in yet (your commits come in once your turn ends), or not a commit \
                         of this channel.",
            }));
            continue;
        };
        let on_main =
            state.git.run(&repo, &["merge-base", "--is-ancestor", &whole, "HEAD"], None, 64).await.is_ok_and(|ran| ran.ok);
        found.push(json!({
            "id": id,
            "in_channel": whole.chars().take(id.len().max(7)).collect::<String>(),
            "made_again": made_again.is_some(),
            "on_main_branch": on_main,
        }));
    }
    Ok(json!({ "channel": format!("#{}", channel.name), "commits": found }))
}

/// `notices`: what Polybius told the agent on its own lately (people's messages' notices, its scheduled wake-ups, what it
/// was told for it alone, the notes of a restart or of its session's limit, and the reminders that came with them),
/// oldest first: the newest `limit`, after a notice (`since` its identifier) or from a time (`since` a time, in UTC), each
/// saying for whom its work was; every one kept, where the agent may still look.
pub(super) async fn notices(state: &AppState, caller: &Caller, arguments: &Value) -> Result<Value, String> {
    let limit = arguments["limit"].as_i64().unwrap_or(NOTICES_DEFAULT).clamp(1, NOTICES_MAX);
    let wrong = "`since` is a notice's id, or a time such as 2026-11-16 22:50 (UTC).";
    let (after, from) = match &arguments["since"] {
        Value::Null => (None, None),
        Value::String(s) if s.trim().is_empty() => (None, None),
        Value::String(s) => match crate::db::parse_utc(s) {
            Some(from) => (None, Some(from)),
            None => (Some(super::named_in(arguments, "since", Kind::Notice)?.ok_or(wrong)?), None),
        },
        Value::Number(_) => (Some(super::named_in(arguments, "since", Kind::Notice)?.ok_or(wrong)?), None),
        _ => return Err(wrong.into()),
    };
    let after = match after {
        Some(id) => {
            let at = crate::told::notice_at(state, caller.agent.id, id).await;
            Some(at.ok_or_else(|| format!("You have no notice {id}."))?)
        }
        None => None,
    };
    let users = crate::auth::all_users(&state.db).await.map_err(failed)?;
    // (Every one kept that is asked for, a few hundred at most: then those it may show, the newest of them.)
    let kept = crate::told::logged(state, caller.agent.id, after, from, crate::told::KEPT).await;
    let mut places: std::collections::HashMap<Id, Option<String>> = std::collections::HashMap::new();
    let mut listed = Vec::new();
    for logged in &kept {
        let said = match places.get(&logged.place.0) {
            Some(said) => said.clone(),
            None => {
                let channel = crate::chat::channel_by_id(&state.db, logged.place.0).await.ok().flatten();
                let said = match channel {
                    Some(channel) => place_for(state, caller, &channel).await.ok(),
                    None => None,
                };
                places.insert(logged.place.0, said.clone());
                said
            }
        };
        let Some(said) = said else { continue };
        let asked = users.iter().find(|u| u.id == logged.asker).map(|u| u.display_name.clone());
        listed.push(json!({
            "id": logged.id,
            "time": time(logged.at, false),
            "in": said,
            "thread": logged.place.1,
            "kind": logged.kind,
            "for": asked,
            "words": logged.words,
        }));
    }
    let left_out = listed.len().saturating_sub(limit as usize);
    listed.drain(..left_out);
    let note = match (listed.is_empty(), left_out) {
        (true, _) => "None in that time.".to_owned(),
        (false, 0) => "Oldest first.".to_owned(),
        (false, n) => format!("Oldest first: {n} older ones left out (`since` a notice's id gives those after it)."),
    };
    Ok(json!({ "notices": listed, "note": note }))
}

/// `requests`: the agent's requests (its proposals for an `AGENTS.md` and its commits held for their authorship; from
/// before agents worked unrestricted, what it asked to do as it works and its reads of a terminal too), newest first,
/// the newest `limit` (only those still waiting, with `open`; or one, `request`): what each asks, where, for whom, how
/// it stands, who decided it and when, and for a terminal's read approved, its snapshot (its secret-looking values
/// hidden: in full for one asked for). Every one, where the agent may still look, each saying for whom its work was.
pub(super) async fn requests(state: &AppState, caller: &Caller, arguments: &Value) -> Result<Value, String> {
    let limit = arguments["limit"].as_i64().unwrap_or(REQUESTS_DEFAULT).clamp(1, REQUESTS_MAX);
    let given = id_in(arguments, "request")?;
    // (Any of its cards names it.)
    let one = match given {
        Some(id) => Some(crate::approvals::request_of(&state.db, id).await.map_err(failed)?.unwrap_or(id)),
        None => None,
    };
    let open = arguments["open"].as_bool().unwrap_or(false);
    let users = crate::auth::all_users(&state.db).await.map_err(failed)?;
    // (A few hundred at most: then those it may show, the newest of them.)
    let kept = crate::approvals::of_agent(&state.db, caller.agent.id, one, 500).await.map_err(failed)?;
    let mut places: std::collections::HashMap<Id, Option<String>> = std::collections::HashMap::new();
    let mut listed = Vec::new();
    for request in &kept {
        if open && request.state != "pending" {
            continue;
        }
        let said = match places.get(&request.asked_in) {
            Some(said) => said.clone(),
            None => {
                let channel = crate::chat::channel_by_id(&state.db, request.asked_in).await.ok().flatten();
                let said = match channel {
                    Some(channel) => place_for(state, caller, &channel).await.ok(),
                    None => None,
                };
                places.insert(request.asked_in, said.clone());
                said
            }
        };
        let Some(said) = said else { continue };
        let name = |id: Option<Id>| users.iter().find(|u| Some(u.id) == id).map(|u| u.display_name.clone());
        let state_now = state_word(&request.state);
        let mut shown = json!({
            "request": request.id,
            "kind": request.kind,
            "what": request.what(),
            "in": said,
            "thread": request.asked_thread,
            "for": name(request.asked_by),
            "made": time(request.made_at, false),
            "state": state_now,
        });
        if let Some(by) = &request.decided_by {
            shown["decided_by"] = json!(by);
        }
        if let Some(at) = request.decided_at.filter(|_| request.state != "pending") {
            shown["decided"] = json!(time(at, false));
        }
        if request.state == "outdated" {
            shown["why"] = json!(request.outdated_reason.as_str());
        }
        if one.is_some() {
            let whole = crate::approvals::whole(&state.db, request, &users).await.map_err(failed)?;
            if let Some(object) = shown.as_object_mut() {
                object.extend(whole);
            }
        }
        if let Some(result) = request.result.as_ref().filter(|_| request.kind != "questions") {
            if one.is_some() {
                shown["snapshot"] = json!(result);
                shown["note"] = json!(
                    "One read-only snapshot, for this request, its secret-looking values hidden. Never \
                                       pass on a secret it shows."
                );
            } else {
                shown["snapshot"] =
                    json!(format!("Kept: ask for this request alone to read it ({{\"request\": {}}}).", request.id));
            }
        }
        listed.push((request.id, shown));
    }
    listed.truncate(limit as usize);
    // (Whom each waits on, or waited on: the people its cards are with.)
    for (id, shown) in &mut listed {
        let targets = crate::approvals::targets(&state.db, *id).await.map_err(failed)?;
        shown["targets"] = json!(targets.into_iter().map(|(_, name)| name).collect::<Vec<_>>());
    }
    let listed: Vec<Value> = listed.into_iter().map(|(_, shown)| shown).collect();
    if let Some(one) = one
        && listed.is_empty()
    {
        return Err(format!("You have no request {one}."));
    }
    let note = if listed.is_empty() { "None." } else { "Newest first." };
    Ok(json!({ "requests": listed, "note": note }))
}

/// A request's state as the agents' tools say it, `read`'s cards and `requests` alike: `waiting`, `approved`, and
/// `answered`, `denied`, `withdrawn`, `outdated` or `replaced` as they are.
pub(super) fn state_word(state: &str) -> &str {
    match state {
        "pending" => "waiting",
        "allowed" => "approved",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use polybius_protocol::NewMessage;

    use super::*;
    use crate::ids::{c, f, m};
    use crate::agent_tools::{
        Calls, call,
        tests::{at, caller, workspace},
    };


    fn say(body: &str, thread_root: Option<Id>, attachments: Vec<Id>) -> NewMessage {
        NewMessage { body: body.into(), thread_root, attachments, anchor: None }
    }

    fn names(listed: &Value) -> Vec<&str> {
        listed.as_array().unwrap().iter().map(|p| p["username"].as_str().unwrap()).collect()
    }

    #[tokio::test]
    async fn seen_says_who_read_up_to_a_message_where_the_agent_is() {
        let (state, data, users) = workspace("seen").await;
        let calls = Calls::default();
        let (ada, bo, cy) = (caller(&users, 0), caller(&users, 1), caller(&users, 2));
        let team = crate::chat::channel_by_id(&state.db, c(3)).await.unwrap().unwrap();
        // Bo's "Lunch?" (1), Cy's answer in its thread (2): Cy has read the thread, so Bo's message too; the agent not.
        crate::reads::mark(&state, users[2].id, &team, Some(m(1)), at(2)).await;
        let got = call(&state, &bo, &calls, "seen", &json!({ "message": 1 })).await.unwrap();
        assert_eq!((got["in"].as_str(), got["author"].as_str()), (Some("#team"), Some("Bo")));
        assert_eq!((names(&got["read"]), names(&got["not_read"])), (vec!["cy"], vec!["claude"]));
        assert_eq!(got["read"][0]["up_to"], json!(m(2)));
        // A reply: read by whoever's thread mark is at or past it.
        let got = call(&state, &bo, &calls, "seen", &json!({ "message": 2 })).await.unwrap();
        assert_eq!((names(&got["read"]), names(&got["not_read"])), (vec![] as Vec<&str>, vec!["bo", "claude"]));
        // A mark in the conversation outside threads does not read a reply; at or past a message there, it does.
        let (later, _) = crate::chat::post_anchored(&state, c(3), &users[1], say("Noon?", None, vec![]), None).await.unwrap();
        crate::reads::mark(&state, users[3].id, &team, None, later.at()).await;
        let got = call(&state, &cy, &calls, "seen", &json!({ "message": later.id })).await.unwrap();
        assert_eq!((names(&got["read"]), names(&got["not_read"])), (vec!["claude"], vec!["cy"]));
        // Anywhere the agent is, whoever asks (it checks what it may tell them); never into others' conversation.
        assert!(call(&state, &ada, &calls, "seen", &json!({ "message": 1 })).await.is_ok());
        let (general, _) = crate::chat::post_anchored(&state, c(1), &users[0], say("Hi.", None, vec![]), None).await.unwrap();
        assert!(call(&state, &cy, &calls, "seen", &json!({ "message": general.id })).await.is_ok());
        let refused = call(&state, &ada, &calls, "seen", &json!({ "message": 3 })).await.unwrap_err();
        assert!(refused.contains("not yours"), "{refused}");
        assert!(call(&state, &bo, &calls, "seen", &json!({})).await.unwrap_err().contains("`message`"));
        assert!(call(&state, &bo, &calls, "seen", &json!({ "message": 999 })).await.unwrap_err().contains(&format!("no message {}", m(999))));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn downloads_says_who_viewed_and_downloaded_a_file_the_agent_sent() {
        use crate::downloads::{Fetch, record};
        let (state, data, users) = workspace("downloads-tool").await;
        let calls = Calls::default();
        let (bo, cy) = (caller(&users, 1), caller(&users, 2));
        // The agent's plot (1) and Bo's own file (2).
        state
            .db
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO attachments (id, uploader_id, name, mime, size, kind, created_at)
                 VALUES ('{}', '{u4}', 'plot.png', 'image/png', 3, 'image', 0),
                        ('{}', '{u2}', 'notes.txt', 'application/octet-stream', 3, 'file', 0);",
                f(1),
                f(2),
                u2 = crate::ids::u(2),
                u4 = crate::ids::u(4),
            ))
            .await
            .unwrap();
        let (sent, _) = crate::chat::post_anchored(&state, c(3), &users[3], say("The plot.", None, vec![f(1)]), None).await.unwrap();
        let (bos, _) = crate::chat::post_anchored(&state, c(3), &users[1], say("Mine.", None, vec![f(2)]), None).await.unwrap();
        let now = crate::db::now();
        record(&state.db, f(1), users[1].id, Fetch::View, now).await.unwrap();
        record(&state.db, f(1), users[1].id, Fetch::Download, now + 1_000).await.unwrap();
        record(&state.db, f(1), users[2].id, Fetch::View, now + 2_000).await.unwrap();
        for asked in [json!({ "message": sent.id }), json!({ "file": 1 }), json!({ "file": f(1) }), json!({ "file": "plot.png" })] {
            let got = call(&state, &bo, &calls, "downloads", &asked).await.unwrap();
            let file = &got["files"][0];
            assert_eq!(
                (file["name"].as_str(), file["message"].as_str(), file["in"].as_str()),
                (Some("plot.png"), Some(sent.id.as_str()), Some("#team"))
            );
            assert_eq!(names(&file["viewed"]), ["bo", "cy"]);
            assert_eq!(names(&file["downloaded"]), ["bo"]);
            assert_eq!(names(&file["not_downloaded"]), ["cy"]);
            assert_eq!(file["downloaded"][0]["times"], 1);
        }
        // Only the agent's own files, as it sent them.
        for asked in [json!({ "file": 2 }), json!({ "message": bos.id })] {
            let refused = call(&state, &bo, &calls, "downloads", &asked).await.unwrap_err();
            assert!(refused.starts_with("You did not send that"), "{refused}");
        }
        assert!(
            call(&state, &bo, &calls, "downloads", &json!({ "file": "nothing.png" }))
                .await
                .unwrap_err()
                .contains("no file called")
        );
        assert!(call(&state, &bo, &calls, "downloads", &json!({ "file": 1, "message": bos.id })).await.is_err());
        assert!(call(&state, &bo, &calls, "downloads", &json!({})).await.is_err());
        let added = "INSERT INTO attachments (id, uploader_id, name, mime, size, kind, created_at)
                     VALUES (?1, ?2, 'b.png', 'image/png', 3, 'image', 0)";
        state.db.conn().await.execute(added, [f(3), crate::ids::u(4)]).await.unwrap();
        let (general, _) =
            crate::chat::post_anchored(&state, c(1), &users[3], say("For Ada.", None, vec![f(3)]), None).await.unwrap();
        assert!(call(&state, &cy, &calls, "downloads", &json!({ "message": general.id })).await.is_ok());
        // A message deleted takes who fetched its files with it.
        crate::chat::remove_message(&state.db, &state.layout.files(), sent.id).await.unwrap();
        assert!(crate::downloads::fetches(&state.db, f(1)).await.unwrap().is_empty());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn presence_shows_the_calls_the_asker_may_see_and_counts_the_others() {
        let (state, data, users) = workspace("presence-calls").await;
        let calls = Calls::default();
        let bo = caller(&users, 1);
        let (b, c) = (users[1].id, users[2].id);
        let got = call(&state, &bo, &calls, "presence", &json!({})).await.unwrap();
        assert_eq!((got.get("calls"), got.get("calls_elsewhere")), (None, None));
        // A call in #team (Bo's), Bo and Cy in it; another in #design (Cy's alone).
        let team = crate::calls::Place { channel_id: crate::ids::c(3), direct: false, members: vec![b, c, users[3].id], people: vec![b, c] };
        let design = crate::calls::Place { channel_id: crate::ids::c(2), direct: false, members: vec![c], people: vec![c] };
        state.live.calls(|calls| {
            calls.start(&team, b, 1, false, 0);
            calls.join(crate::ids::c(3), c, 2, false);
            calls.start(&design, c, 3, false, 0);
        });
        let got = call(&state, &bo, &calls, "presence", &json!({})).await.unwrap();
        assert_eq!(got["calls"], json!([{ "in": "#team", "people": ["@bo", "@cy"], "since": time(0, false) }]));
        assert_eq!(got["calls_elsewhere"], 1);
        let party = |name: &str| got["parties"].as_array().unwrap().iter().find(|p| p["username"] == name).cloned().unwrap();
        assert_eq!((party("bo")["in_call"].as_str(), party("ada").get("in_call")), (Some("#team"), None));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn presence_session_and_unmerged_as_the_agent_is_told_them() {
        let (state, data, users) = workspace("presence").await;
        let calls = Calls::default();
        let bo = caller(&users, 1);
        // Bo, offline; then on a laptop, online.
        let got = call(&state, &bo, &calls, "presence", &json!({ "party": "@bo" })).await.unwrap();
        assert_eq!((got["parties"][0]["presence"].as_str(), got["parties"][0].get("devices")), (Some("offline"), None));
        let now = crate::db::now();
        state.live.track(|tracker| tracker.connect(1, users[1].id, polybius_protocol::Device::Laptop, now));
        let got = call(&state, &bo, &calls, "presence", &json!({ "party": "@bo" })).await.unwrap();
        assert_eq!(got["parties"][0]["presence"], "online");
        assert_eq!(got["parties"][0]["devices"], json!([{ "kind": "laptop", "name": "" }]));
        // Everyone but the agent, without a party; never a channel.
        let got = call(&state, &bo, &calls, "presence", &json!({})).await.unwrap();
        assert_eq!(names(&got["parties"]), ["ada", "bo", "cy"]);
        assert!(call(&state, &bo, &calls, "presence", &json!({ "party": "#team" })).await.is_err());
        // Its session, its process starting: from when its work began, with the admin's limit and its subagents.
        let got = call(&state, &bo, &calls, "session", &json!({})).await.unwrap();
        assert_eq!((got.get("kind"), got["limit"].as_str(), got.get("started")), (None, Some("3 hours"), None));
        let team = crate::chat::channel_by_id(&state.db, c(3)).await.unwrap().unwrap();
        let place = (c(3), None);
        let job = crate::jobs::Job::begin(&state, &team, place, users[3].id, users[1].id);
        let working = crate::agent_tools::Caller { place: Some(place), ..bo.clone() };
        let got = call(&state, &working, &calls, "session", &json!({})).await.unwrap();
        assert!(got["started"].is_string() && got["ends_at"].is_string(), "{got}");
        assert!(["3 hours", "2 hours 59 minutes"].contains(&got["left"].as_str().unwrap()), "{got}");
        assert_eq!((got["rounding_up"].as_bool(), got["subagents"]["in_all"].as_i64()), (Some(false), Some(0)));
        drop(job);
        // Its branches not merged: none here.
        let got = call(&state, &bo, &calls, "unmerged", &json!({})).await.unwrap();
        assert_eq!(got["branches"], json!([]));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn notices_are_looked_up_whoever_asks() {
        let (state, data, users) = workspace("notices").await;
        let calls = Calls::default();
        let (ada, bo) = (caller(&users, 0), caller(&users, 1));
        let agent = users[3].id;
        let (direct, _) = crate::chat::direct_between(&state, agent, users[2].id).await.unwrap();
        crate::told::log(&state, agent, users[1].id, (c(3), None), "message", "Bo wrote to you in #team.").await;
        crate::told::log(&state, agent, users[2].id, (direct.id, None), "told", "Cy came back online.").await;
        crate::told::log(&state, agent, users[1].id, (c(3), Some(m(1))), "note", "Your session reaches its limit.").await;
        // Every one, whoever asks, each saying for whom its work was.
        let got = call(&state, &bo, &calls, "notices", &json!({})).await.unwrap();
        let words: Vec<&str> = got["notices"].as_array().unwrap().iter().map(|n| n["words"].as_str().unwrap()).collect();
        assert_eq!(words, ["Bo wrote to you in #team.", "Cy came back online.", "Your session reaches its limit."]);
        assert_eq!((got["notices"][2]["in"].as_str(), got["notices"][2]["thread"].as_str()), (Some("#team"), Some(m(1).as_str())));
        assert_eq!((got["notices"][0]["for"].as_str(), got["notices"][1]["for"].as_str()), (Some("Bo"), Some("Cy")));
        assert_eq!(got["notices"][1]["in"], "@cy");
        let all = call(&state, &ada, &calls, "notices", &json!({})).await.unwrap();
        assert_eq!(all["notices"].as_array().unwrap().len(), 3);
        // After a notice, or from a time; the newest few.
        let first = all["notices"][0]["id"].as_str().unwrap();
        let got = call(&state, &ada, &calls, "notices", &json!({ "since": first })).await.unwrap();
        assert_eq!(got["notices"].as_array().unwrap().len(), 2);
        let got = call(&state, &ada, &calls, "notices", &json!({ "since": "2999-01-01 00:00" })).await.unwrap();
        assert_eq!((got["notices"].as_array().unwrap().len(), got["note"].as_str()), (0, Some("None in that time.")));
        let got = call(&state, &ada, &calls, "notices", &json!({ "limit": 1 })).await.unwrap();
        assert_eq!(got["notices"][0]["words"], "Your session reaches its limit.");
        assert!(got["note"].as_str().unwrap().contains("2 older ones left out"));
        assert!(call(&state, &ada, &calls, "notices", &json!({ "since": "soon" })).await.is_err());
        // Once the agent is no longer in #team, what was told there is no longer shown.
        let gone = "DELETE FROM members WHERE channel_id = ?1 AND user_id = ?2";
        state.db.conn().await.execute(gone, (c(3), crate::ids::u(4))).await.unwrap();
        let got = call(&state, &bo, &calls, "notices", &json!({})).await.unwrap();
        assert_eq!(got["notices"].as_array().unwrap().len(), 1);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn read_shows_a_card_and_how_it_was_decided() {
        let (state, data, users) = workspace("read-card").await;
        let (asks, _) =
            crate::chat::post_anchored(&state, c(3), &users[3], say("Claude asks to run a command.", None, vec![]), None)
                .await
                .unwrap();
        state
            .db
            .conn()
            .await
            .execute(
                "INSERT INTO agent_requests (message_id, request_id, tool, action, summary, deciders, state, decided_by,
                 created_at, decided_at)
                 VALUES (?1, ?1, 'Bash', 'Run a command', 'cargo test', 'members', 'approved', ?2, 0, 60000)",
                [asks.id, crate::ids::u(2)],
            )
            .await
            .unwrap();
        let got = call(&state, &caller(&users, 1), &Calls::default(), "read", &json!({ "from": "#team", "new": false }))
            .await
            .unwrap();
        let card = &got["messages"].as_array().unwrap().last().unwrap()["card"];
        assert_eq!(
            card,
            &json!({ "asks": "Run a command", "about": "cargo test", "state": "approved", "decided_by": "Bo", "decided_at": "1970-01-01 00:01 UTC" })
        );
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn times_and_spans_read_as_the_tools_write_them() {
        for at in [0, 1_794_867_060_000, 1_794_867_062_000, 951_782_400_000] {
            let written = crate::db::utc(at);
            assert_eq!(crate::db::parse_utc(&written), Some(at), "{written}");
            assert_eq!(crate::db::parse_utc(&format!("{} UTC", &written[..16])), Some(at - at % 60_000));
        }
        assert_eq!(crate::db::parse_utc("2026-11-16"), crate::db::parse_utc("2026-11-16 00:00"));
        assert_eq!(crate::db::parse_utc("2026-11-16T22:51"), crate::db::parse_utc("2026-11-16 22:51"));
        assert!(crate::db::parse_utc("yesterday").is_none() && crate::db::parse_utc("2026-13-01 00:00").is_none());
        assert_eq!(span(0), "less than a minute");
        assert_eq!(span(60_000), "1 minute");
        assert_eq!(span(2 * 3_600_000 + 10 * 60_000), "2 hours 10 minutes");
        assert_eq!(span(3_600_000), "1 hour");
    }

    #[tokio::test]
    async fn a_profile_says_what_the_profile_page_shows_to_anyone() {
        use polybius_protocol::Device;
        let (state, data, users) = workspace("profile").await;
        let calls = Calls::default();
        let (ada, bo) = (&users[0], &users[1]);
        let now = now();
        // Bo: a bio, an iPhone in Sage, two minutes connected on it an hour ago, and Ada's invite.
        state.db.conn().await.execute("UPDATE users SET bio = 'Draws the boards.' WHERE id = ?1", [bo.id]).await.unwrap();
        let phone = crate::devices::Seen::from_opening(
            Some("bo-phone-key"),
            Device::Phone,
            Some("iPhone"),
            Some("sage"),
            Some("dark"),
            true,
        )
        .unwrap();
        crate::devices::seen(&state.accounts, bo.id, &phone, now - 60_000).await.unwrap();
        let invited = "INSERT INTO invites (token_hash, workspace_id, created_by, created_at, expires_at, used_by)
                       VALUES ('bo-invite', ?1, ?2, 1, 9999999999999, ?3)";
        state.accounts.conn().await.execute(invited, (state.workspace.id, ada.id, bo.id)).await.unwrap();
        let hour = now - now % 3_600_000 - 3_600_000;
        let connected =
            "INSERT INTO connected_time (user_id, start, channel_id, device, ms) VALUES (?1, ?2, ?3, 'phone', 120000)";
        state.db.conn().await.execute(connected, (bo.id, hour, crate::ids::c(3))).await.unwrap();

        // Cy asks: Bo's whole profile, #general included though Cy is not in it.
        let got = call(&state, &caller(&users, 2), &calls, "profile", &json!({ "party": "@bo" })).await.unwrap();
        assert_eq!(
            (got["username"].as_str(), got["role"].as_str(), got["agent"].as_bool()),
            (Some("bo"), Some("member"), Some(false))
        );
        assert_eq!((got["bio"].as_str(), got["invited_by"].as_str()), (Some("Draws the boards."), Some("@ada")));
        assert!(got["joined"].as_str().unwrap().ends_with(" UTC"));
        let channels: Vec<&str> = got["channels"].as_array().unwrap().iter().map(|c| c["channel"].as_str().unwrap()).collect();
        assert_eq!(channels, ["#general", "#team"]);
        let device = &got["devices"][0];
        assert_eq!(
            (device["name"].as_str(), device["kind"].as_str(), device["theme"].as_str(), device["shows"].as_str()),
            (Some("iPhone"), Some("phone"), Some("sage"), Some("dark"))
        );
        // No repository here: no commits, said as such.
        assert_eq!(
            (got["commits"]["last_year"].as_u64(), got["commits"]["by_project"].as_array().map(Vec::len)),
            (Some(0), Some(0))
        );
        let week = &got["time_connected"]["last_7_days"];
        assert_eq!((week["total"].as_str(), week["phone"].as_str()), (Some("2 minutes"), Some("2 minutes")));
        assert_eq!(week["computer"], "less than a minute");
        assert_eq!(got["time_connected"]["by_day_last_7_days"].as_array().unwrap().len(), 1);

        // An agent: no devices, no joining, its time from its turns, plus its harness; a channel or nothing is no party.
        let got = call(&state, &caller(&users, 1), &calls, "profile", &json!({ "party": "@claude" })).await.unwrap();
        assert_eq!(got["agent"], true);
        assert!(got["harness"].as_str().is_some(), "agent profile includes harness");
        assert_eq!(got["avatar"], false);
        assert!(got.get("devices").is_none() && got.get("joined").is_none());
        assert!(got["time_connected"]["last_7_days"].get("phone").is_none());
        // Profile pictures are returned as an image block by default, and omitted when `picture: false`.
        let png = base64::Engine::decode(
            &base64::engine::general_purpose::STANDARD,
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==",
        )
        .unwrap();
        std::fs::create_dir_all(state.layout.people_avatars()).unwrap();
        std::fs::write(crate::profile::avatar_path(&state, bo.id), &png).unwrap();
        state.db.conn().await.execute("UPDATE users SET avatar = ?1 WHERE id = ?2", (now, bo.id)).await.unwrap();
        let with_pic = call(&state, &caller(&users, 2), &calls, "profile", &json!({ "party": "@bo" })).await.unwrap();
        assert_eq!(with_pic["avatar"], true);
        assert_eq!(with_pic["image"]["mimeType"], "image/png");
        assert!(with_pic["image"]["data"].as_str().is_some_and(|d| !d.is_empty()));
        let text_only =
            call(&state, &caller(&users, 2), &calls, "profile", &json!({ "party": "@bo", "picture": false })).await.unwrap();
        assert_eq!(text_only["avatar"], true);
        assert!(text_only.get("image").is_none());
        assert!(call(&state, &caller(&users, 1), &calls, "profile", &json!({ "party": "#general" })).await.is_err());
        assert!(call(&state, &caller(&users, 1), &calls, "profile", &json!({})).await.is_err());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
