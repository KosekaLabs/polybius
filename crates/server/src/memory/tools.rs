//! The agent's memory tools, on its workspace tools' MCP server (see `agent_tools`), each scoped to whom it works for:
//! `remember` (an episode, a fact or a skill: a fact or a skill under a key already kept replaces it; a fact without a
//! key is checked first against those kept, and a close one is shown back, to replace or to keep both), `recall` (a
//! BM25 search over what may be recalled for the asker), `forget` (with why) and `memory_core` (the core as it stands
//! now). They are listed only when the agent's memory is Polybius's, or in an import (see `import`), where all that is
//! remembered is proposed and `forget` is off.

use polybius_protocol::{
    Channel, ChannelKind, Id, User,
    memory::{Audience, Memory, MemoryKind, MemoryStatus, clean_key, clean_text},
};
use serde_json::{Value, json};

use super::{New, Viewer, audience_words, recalls, search};
use crate::{AppState, agent_tools::Caller};

/// The tools' names.
pub const TOOLS: [&str; 4] = ["remember", "recall", "forget", "memory_core"];

/// How many memories `recall` gives when not told, and at most.
const RECALL_DEFAULT: usize = 10;
const RECALL_MAX: usize = 50;
/// The longest a skill's line may be.
const MAX_SUMMARY: usize = 200;

/// What the agent is told about its memory, in its instructions, when it is Polybius's (`core`: where its core is in
/// its container).
pub fn told(core: &str) -> String {
    format!(
        "Your memory is kept by Polybius, the same in every conversation and shared out by audience. Its core for this \
         session is {core} (read at each start; read only): what is pinned, what you know of the person you work for, \
         what is due and the latest of what happened here. Keep it as you go with your workspace tools: `remember` a \
         fact (what is true now, under a key such as `release.day`: the same key written again replaces it), an episode \
         (what happened: who, when, where) or a skill (how something is done here, under a short slug); `recall` \
         before you answer from memory, and to find what the core leaves out; `forget` what is wrong or out of date. \
         What you remember in a direct conversation is private to that person, and in a channel it is the channel's, \
         unless you give it another audience: never put what someone told you privately where others recall it. A \
         memory for the whole workspace waits for a head to accept it when the person you work for is not one."
    )
}

/// The tools, as the MCP server lists them.
pub fn listing() -> Vec<Value> {
    vec![
        json!({
            "name": "remember",
            "description": "Keeps something in your memory, for the person you work for. A `fact` is what is true now, \
                under a key (`release.day`, `bo.language`): writing the same key again replaces its text (the old one \
                kept in its history); without a key, a close fact already kept is shown back first, to replace (call \
                again with its key) or keep both (`new` true). An `episode` is what happened (who, when, where): never \
                changed, a correction is a new one. Under the key `handoff`, an episode is your handoff for this place, \
                given whole to the fresh session after a rollover. A `skill` is how something is done here, under a \
                slug (its key): written again, it replaces. The audience is the conversation's by default: private \
                to the person in a direct conversation, the channel's in a channel. A memory for the whole workspace \
                waits for a head to accept it when the person you work for is not one. Answers its id.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": ["episode", "fact", "skill"], "description": "A `fact` (true now, \
                        under a key), an `episode` (what happened) or a `skill` (how something is done here)." },
                    "text": { "type": "string", "description": "What to remember, plainly: 4,000 characters at most (a \
                        skill's Markdown, 16,000)." },
                    "key": { "type": "string", "description": "A fact's key or a skill's slug: letters, digits, dots, \
                        hyphens and underscores (`project.release.status`, `deploy-the-website`); for an episode, only \
                        `handoff`." },
                    "summary": { "type": "string", "description": "A skill's one line saying what it is for (its first \
                        line if not given)." },
                    "about": { "type": "string", "description": "Whom it is about, as @username: they can always see, \
                        correct and erase it." },
                    "audience": { "type": "string", "description": "Who may recall it: `workspace` (everyone), `channel` \
                        (this channel's members) or `#name` (a channel's), `member` (only the person you work for), \
                        or `agent` (your own notes, recalled whoever you work for). Not given: the conversation's." },
                    "pin": { "type": "boolean", "description": "A fact always in your core (for its audience)." },
                    "due": { "type": "string", "description": "When a commitment comes due, in UTC (`2026-11-20 09:00`): \
                        it shows in your core from then on, and Polybius wakes you then, once, where you write it (to \
                        be woken when you wait on something no notice will tell you of)." },
                    "new": { "type": "boolean", "description": "true: keep this fact beside a close one, rather than be \
                        shown it." },
                },
                "required": ["kind", "text"],
            },
        }),
        json!({
            "name": "recall",
            "description": "Searches your memory (BM25, best first) for what you may recall for the person you work for: \
                the workspace's, those of the channels they are in, their own private memories, and your own. Without \
                a query, the latest. Each with its id, kind, key, audience, whom it is about and when it was written.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Words to look for." },
                    "kind": { "type": "string", "enum": ["episode", "fact", "skill"], "description": "Only memories of \
                        this kind." },
                    "about": { "type": "string", "description": "Only what is about this party (@username)." },
                    "since": { "type": "string", "description": "Only what was written from this time on, in UTC \
                        (`2026-11-16` or `2026-11-16 14:00`)." },
                    "limit": { "type": "integer", "description": "How many: 10 if not given, at most 50." },
                },
            },
        }),
        json!({
            "name": "forget",
            "description": "Forgets a memory that is wrong or out of date (it is never recalled again; its history \
                stays for those who see it). Only what you may recall for the person you work for; one of the \
                workspace's only for a head.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "integer", "description": "The memory's id." },
                    "reason": { "type": "string", "description": "Why, in a few words." },
                },
                "required": ["id", "reason"],
            },
        }),
        json!({
            "name": "memory_core",
            "description": "Your memory's core as it stands now, for this conversation and the person you work for: \
                what a new session here would start with.",
            "inputSchema": { "type": "object", "properties": {} },
        }),
    ]
}

/// A database problem, as a tool says it.
fn failed(e: crate::error::ApiError) -> String {
    format!("Polybius could not do it ({e}).")
}

/// The conversation the work is in, if any (none when it is gone).
async fn place_channel(state: &AppState, caller: &Caller) -> Result<Option<Channel>, String> {
    match caller.place {
        Some((id, _)) => crate::chat::channel_by_id(&state.db, id).await.map_err(failed),
        None => Ok(None),
    }
}

/// Does a memory tool, for `caller` (`importing`: in an import of the agent's old file).
pub async fn call(state: &AppState, caller: &Caller, importing: bool, tool: &str, arguments: &Value) -> Result<Value, String> {
    if !importing && !super::session::polybius(state, caller.agent.id).await {
        return Err("Your memory is your own file, as the workspace's heads set it: these tools are off.".into());
    }
    match tool {
        "remember" => remember(state, caller, importing, arguments).await,
        "recall" => recall(state, caller, importing, arguments).await,
        "forget" if importing => Err("Nothing is forgotten in an import: leave out what is not worth keeping.".into()),
        "forget" => forget(state, caller, arguments).await,
        "memory_core" => core(state, caller).await,
        _ => Err(format!("There is no tool called {tool}.")),
    }
}

/// An optional text argument, trimmed (none if empty).
fn text_in<'a>(arguments: &'a Value, key: &str) -> Result<Option<&'a str>, String> {
    match &arguments[key] {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s.trim()).filter(|s| !s.is_empty())),
        _ => Err(format!("`{key}` is a text.")),
    }
}

/// An optional true or false argument.
fn flag_in(arguments: &Value, key: &str) -> Result<Option<bool>, String> {
    match &arguments[key] {
        Value::Null => Ok(None),
        Value::Bool(b) => Ok(Some(*b)),
        _ => Err(format!("`{key}` is true or false.")),
    }
}

/// A time given in UTC (`2026-11-20`, `2026-11-20 09:00`, `2026-11-20T09:00:00Z`), in milliseconds.
pub fn time_in(given: &str) -> Option<i64> {
    let given = given.trim().trim_end_matches('Z').trim_end_matches(" UTC").replace('T', " ");
    let (day, time) = given.split_once(' ').unwrap_or((given.as_str(), "00:00"));
    let mut date = day.split('-').map(|p| p.parse::<i64>().ok());
    let (year, month, d) = (date.next()??, date.next()??, date.next()??);
    if date.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&d) {
        return None;
    }
    let mut clock = time.split(':').map(|p| p.parse::<i64>().ok());
    let (hour, minute) = (clock.next()??, clock.next().flatten().unwrap_or(0));
    let second = clock.next().flatten().unwrap_or(0);
    if !(0..24).contains(&hour) || !(0..60).contains(&minute) || !(0..60).contains(&second) {
        return None;
    }
    // Days from the civil date (Howard Hinnant's algorithm).
    let (y, m) = if month <= 2 { (year - 1, month + 9) } else { (year, month - 3) };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * m + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 24 + hour) * 60 + minute) * 60_000 + second * 1000)
}

/// The channel `#name` names among `channels` (its slug, else its display name, in any case, else its id).
fn channel_named<'a>(channels: &'a [Channel], name: &str) -> Option<&'a Channel> {
    let open = |c: &&Channel| c.kind == ChannelKind::Channel && c.archived_at.is_none();
    let name = name.trim();
    channels
        .iter()
        .filter(open)
        .find(|c| c.name.eq_ignore_ascii_case(name))
        .or_else(|| channels.iter().filter(open).find(|c| c.shown_name().eq_ignore_ascii_case(name)))
        .or_else(|| name.parse::<Id>().ok().and_then(|id| channels.iter().filter(open).find(|c| c.id == id)))
}

/// Where a memory goes, from what the agent gave (`given`), for `asker` working in `place`: the conversation's by
/// default (private to the person in a direct conversation, the channel's in a channel, its own outside one). In an
/// import, a member's private memory may be anyone's (`@username`); otherwise only the asker's.
fn audience_for(
    given: Option<&str>,
    asker: &User,
    viewer: &Viewer,
    place: Option<&Channel>,
    users: &[User],
    channels: &[Channel],
    importing: bool,
) -> Result<(Audience, Option<Id>), String> {
    let here = || match place {
        Some(c) if c.kind == ChannelKind::Channel => Ok((Audience::Channel, Some(c.id))),
        _ => Err("This is not a channel: give one as #name, or another audience.".to_owned()),
    };
    let Some(given) = given else {
        return Ok(match place {
            Some(c) if c.kind == ChannelKind::Direct => (Audience::Member, Some(asker.id)),
            Some(c) => (Audience::Channel, Some(c.id)),
            None => (Audience::Agent, None),
        });
    };
    match given.to_lowercase().as_str() {
        "workspace" | "everyone" => Ok((Audience::Workspace, None)),
        "agent" | "own" | "mine" | "yours" => Ok((Audience::Agent, None)),
        "member" | "private" => Ok((Audience::Member, Some(asker.id))),
        "channel" => here(),
        name if name.starts_with('#') || name.starts_with('\u{FF03}') => {
            let name = name.trim_start_matches(['#', '\u{FF03}']);
            let channel = channel_named(channels, name).ok_or_else(|| format!("There is no channel #{name}."))?;
            if !importing && !viewer.head && !viewer.channels.contains(&channel.id) {
                return Err(format!(
                    "{} is not in #{}: you cannot remember anything there for them.",
                    asker.display_name, channel.name
                ));
            }
            Ok((Audience::Channel, Some(channel.id)))
        }
        named if named.starts_with('@') || named.starts_with('\u{FF20}') => {
            let party = super::party_named(users, named).ok_or_else(|| format!("No one here is called {named}."))?;
            if party.id == asker.id {
                Ok((Audience::Member, Some(asker.id)))
            } else if importing && !party.is_agent {
                Ok((Audience::Member, Some(party.id)))
            } else {
                Err(format!(
                    "A private memory is only ever the person you work for ({}): for something about {}, give `about` \
                     instead.",
                    asker.display_name, party.display_name
                ))
            }
        }
        _ => Err("`audience` is `workspace`, `channel` or `#name`, `member` (the person you work for) or `agent`.".into()),
    }
}

/// What a memory reads as, for the agent: its words for the document BM25 scores (its key's parts, a skill's line, its
/// text, and whom it is about).
fn document(memory: &Memory, users: &[User]) -> String {
    let about = memory
        .subject_id
        .and_then(|s| users.iter().find(|u| u.id == s))
        .map(|u| format!("{} {}", u.display_name, u.username))
        .unwrap_or_default();
    format!(
        "{} {} {} {about}",
        memory.key.as_deref().unwrap_or_default(),
        memory.summary.as_deref().unwrap_or_default(),
        memory.text
    )
}

/// A memory as the tools show it.
fn shown(memory: &Memory, users: &[User], channels: &[Channel]) -> Value {
    let time = |ms: i64| format!("{} UTC", &crate::db::utc(ms)[..16]);
    let mut shown = json!({
        "id": memory.id,
        "kind": memory.kind.id(),
        "text": memory.text,
        "audience": audience_words(memory, users, channels),
        "written": time(memory.updated_at),
    });
    if let Some(key) = &memory.key {
        shown["key"] = json!(key);
    }
    if let Some(summary) = &memory.summary {
        shown["summary"] = json!(summary);
    }
    if let Some(user) = memory.subject_id.and_then(|s| users.iter().find(|u| u.id == s)) {
        shown["about"] = json!(format!("@{}", user.username));
    }
    if memory.pinned {
        shown["pinned"] = json!(true);
    }
    if let Some(due) = memory.due_at {
        shown["due"] = json!(time(due));
    }
    if memory.revision > 1 {
        shown["revision"] = json!(memory.revision);
    }
    if memory.status == MemoryStatus::Proposed {
        shown["proposed"] = json!(true);
    }
    shown
}

/// What the agent may look through for `viewer` (`importing`: with what this import proposed so far).
fn recallable(memory: &Memory, importing: bool) -> bool {
    memory.status == MemoryStatus::Active || (importing && memory.imported && memory.status == MemoryStatus::Proposed)
}

/// `remember`: keeps a memory for whom the agent works (see the module's notes). Answers its id, or the close fact
/// it may replace.
async fn remember(state: &AppState, caller: &Caller, importing: bool, arguments: &Value) -> Result<Value, String> {
    let kind = arguments["kind"].as_str().and_then(MemoryKind::from_id).ok_or("`kind` is episode, fact or skill.")?;
    let text = clean_text(kind, arguments["text"].as_str().unwrap_or_default()).map_err(str::to_owned)?;
    let key = text_in(arguments, "key")?.map(clean_key).transpose().map_err(str::to_owned)?;
    if kind == MemoryKind::Skill && key.is_none() {
        return Err("A skill needs a slug, as its `key` (`deploy-the-website`).".into());
    }
    // An episode has no key, but a handoff: the key `handoff`, kept as this place's (see `rollover`), never replacing.
    let key = match (kind, key) {
        (MemoryKind::Episode, Some(key)) => {
            let place = caller.place.ok_or("A handoff is for the place you work in, and there is none.")?;
            let ours = crate::rollover::handoff_key(place);
            if key != "handoff" && key != ours {
                return Err("An episode has no key (it is never replaced), but a handoff: the key `handoff`.".into());
            }
            Some(ours)
        }
        (_, key) => key,
    };
    let summary = match (kind, text_in(arguments, "summary")?) {
        (MemoryKind::Skill, Some(line)) => Some(line.chars().take(MAX_SUMMARY).collect::<String>()),
        (MemoryKind::Skill, None) => {
            text.lines().next().map(|l| l.trim_start_matches('#').trim().chars().take(MAX_SUMMARY).collect())
        }
        _ => None,
    };
    let pin = flag_in(arguments, "pin")?;
    if pin == Some(true) && kind != MemoryKind::Fact {
        return Err("Only facts are pinned.".into());
    }
    let due = match text_in(arguments, "due")? {
        Some(_) if kind != MemoryKind::Fact => return Err("Only a fact comes due (a commitment).".into()),
        Some(given) => Some(time_in(given).ok_or("`due` is a time in UTC, as `2026-11-20 09:00`.")?),
        None => None,
    };
    let keep_both = flag_in(arguments, "new")?.unwrap_or(false);
    let users = crate::auth::all_users(&state.db).await.map_err(failed)?;
    let channels = crate::chat::all_channels(&state.db).await.map_err(failed)?;
    let subject = match text_in(arguments, "about")? {
        Some(about) => Some(super::party_named(&users, about).ok_or_else(|| format!("No one here is called {about}."))?.id),
        None => None,
    };
    let (asker, agent) = (&caller.asker, &caller.agent);
    let viewer = Viewer::among(asker, &channels);
    let place = place_channel(state, caller).await?;
    let audience = audience_for(text_in(arguments, "audience")?, asker, &viewer, place.as_ref(), &users, &channels, importing)?;
    if kind == MemoryKind::Skill && audience.0 == Audience::Member {
        return Err("A skill is for the workspace, a channel or yourself, not private to someone.".into());
    }
    // (The agent's own memory reaches every session, whoever asks, as the workspace's does: only a head's asking keeps
    // either at once, as only a head changes them in the app.)
    let reaches_everyone = matches!(audience.0, Audience::Workspace | Audience::Agent);
    let mut status =
        if importing || (reaches_everyone && !viewer.head) { MemoryStatus::Proposed } else { MemoryStatus::Active };
    let memories = super::of_agent(&state.db, agent.id).await.map_err(failed)?;
    // A place's handoff (the only episode with a key) replaces the one kept before it for the same audience: only the
    // latest is given to a fresh session, and the text before stays in its history.
    if kind == MemoryKind::Episode
        && status == MemoryStatus::Active
        && let Some(key) = &key
        && let Some(old) = super::same_key(&memories, agent.id, kind, audience, key)
    {
        let now = super::rewrite(&state.db, old, &text, None, Some(agent.id), None).await.map_err(failed)?;
        retouch(state, now.id, pin, due, subject).await?;
        tracing::info!("The agent replaced its handoff {} ({key}), for {}", now.id, asker.username);
        return Ok(json!({
            "id": now.id,
            "kind": kind.id(),
            "key": key,
            "replaced": true,
            "revision": now.revision,
            "audience": audience_words(&now, &users, &channels),
        }));
    }
    let mut replaces = None;
    if let Some(key) = key.as_ref().filter(|_| kind != MemoryKind::Episode) {
        // Under a key already kept: replaced now, or once a proposal is accepted.
        if let Some(old) = super::same_key(&memories, agent.id, kind, audience, key) {
            // (Replaced at once only for whoever may change it in the app; for anyone else, a proposal.)
            if status == MemoryStatus::Active && !super::edits(old, &viewer) {
                status = MemoryStatus::Proposed;
            }
            if status == MemoryStatus::Active {
                let now =
                    super::rewrite(&state.db, old, &text, summary.as_deref(), Some(agent.id), None).await.map_err(failed)?;
                retouch(state, now.id, pin, due, subject).await?;
                tracing::info!("The agent replaced memory {} ({key}), for {}", now.id, asker.username);
                return Ok(json!({
                    "id": now.id,
                    "key": key,
                    "replaced": true,
                    "revision": now.revision,
                    "audience": audience_words(&now, &users, &channels),
                }));
            }
            replaces = Some(old.id);
        }
    } else if kind == MemoryKind::Fact && !keep_both {
        // Without a key: a close fact kept in the same audience is shown back first.
        let close = memories
            .iter()
            .filter(|m| m.kind == MemoryKind::Fact && (m.audience, m.audience_id) == audience)
            .filter(|m| recallable(m, importing))
            .filter_map(|m| search::closeness(&text, &m.text).filter(|c| *c >= search::CLOSE).map(|c| (m, c)))
            .max_by(|a, b| a.1.total_cmp(&b.1));
        if let Some((close, _)) = close {
            return Ok(json!({
                "kept": false,
                "close": shown(close, &users, &channels),
                "note": "A close fact is kept already: to replace it, call `remember` again with its key; to keep both, \
                         with `new` true.",
            }));
        }
    }
    let new = New {
        agent_id: agent.id,
        kind,
        key: key.clone(),
        summary,
        text,
        audience: audience.0,
        audience_id: audience.1,
        subject_id: subject,
        due_at: due,
        source: (caller.place.map(|p| p.0), caller.place.and_then(|p| p.1), None),
        asked_by: Some(asker.id),
        written_by: Some(agent.id),
        pinned: pin == Some(true),
        status,
        imported: importing,
    };
    let kept = super::insert(&state.db, &new).await.map_err(failed)?;
    let kept = super::key_itself(&state.db, kept).await.map_err(failed)?;
    tracing::info!("The agent remembered {} {} ({}), for {}", kind.id(), kept.id, status.id(), asker.username);
    let mut answer = json!({
        "id": kept.id,
        "kind": kind.id(),
        "audience": audience_words(&kept, &users, &channels),
    });
    if let Some(key) = &kept.key {
        answer["key"] = json!(key);
    }
    if status == MemoryStatus::Proposed {
        answer["proposed"] = json!(true);
        answer["note"] = json!(match (importing, replaces) {
            (true, _) => "Proposed: whoever may change its audience accepts it, or not.".to_owned(),
            (false, Some(old)) => format!(
                "Proposed: {} is not a head, so it replaces memory {old} only once a head accepts it.",
                asker.display_name
            ),
            (false, None) =>
                format!("Proposed: {} is not a head, so it is recalled only once a head accepts it.", asker.display_name),
        });
    }
    Ok(answer)
}

/// Keeps a handoff for the place the agent works in (an episode under its handoff key, for whom it works: see
/// `rollover`), whatever its memory is. Answers what `remember` answers.
pub async fn keep_handoff(state: &AppState, caller: &Caller, text: &str) -> Result<Value, String> {
    remember(state, caller, false, &json!({ "kind": "episode", "key": "handoff", "text": text })).await
}

/// Sets what was given besides a replaced text: pinned, when it comes due, whom it is about.
async fn retouch(state: &AppState, id: Id, pin: Option<bool>, due: Option<i64>, subject: Option<Id>) -> Result<(), String> {
    let conn = state.db.conn().await;
    if let Some(pin) = pin {
        conn.execute("UPDATE memories SET pinned = ?2 WHERE id = ?1", (id, i64::from(pin))).await.map_err(|e| e.to_string())?;
    }
    if let Some(due) = due {
        conn.execute("UPDATE memories SET due_at = ?2 WHERE id = ?1", (id, due)).await.map_err(|e| e.to_string())?;
    }
    if let Some(subject) = subject {
        conn.execute("UPDATE memories SET subject_id = ?2 WHERE id = ?1", (id, subject)).await.map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// `recall`: every memory of the agent's, as asked: searched (best first), or the latest. Each says its audience (whose
/// it is: the workspace's, a channel's, private to someone, its own): the agent is autonomous, and checks that whoever
/// asks may know what it tells them.
async fn recall(state: &AppState, caller: &Caller, importing: bool, arguments: &Value) -> Result<Value, String> {
    let query = text_in(arguments, "query")?.unwrap_or_default();
    let kind = match text_in(arguments, "kind")? {
        Some(kind) => Some(MemoryKind::from_id(kind).ok_or("`kind` is episode, fact or skill.")?),
        None => None,
    };
    let since = match text_in(arguments, "since")? {
        Some(since) => Some(time_in(since).ok_or("`since` is a time in UTC, as `2026-11-16 14:00`.")?),
        None => None,
    };
    let limit = match &arguments["limit"] {
        Value::Null => RECALL_DEFAULT,
        value => usize::try_from(value.as_u64().ok_or("`limit` is a number.")?).unwrap_or(RECALL_MAX).clamp(1, RECALL_MAX),
    };
    let users = crate::auth::all_users(&state.db).await.map_err(failed)?;
    let channels = crate::chat::all_channels(&state.db).await.map_err(failed)?;
    let about = match text_in(arguments, "about")? {
        Some(about) => Some(super::party_named(&users, about).ok_or_else(|| format!("No one here is called {about}."))?.id),
        None => None,
    };
    let memories = super::of_agent(&state.db, caller.agent.id).await.map_err(failed)?;
    let candidates: Vec<&Memory> = memories
        .iter()
        .filter(|m| recallable(m, importing))
        .filter(|m| kind.is_none_or(|k| m.kind == k))
        .filter(|m| about.is_none_or(|a| m.subject_id == Some(a)))
        .filter(|m| since.is_none_or(|s| m.updated_at >= s))
        .collect();
    let found: Vec<&Memory> = if search::words(query).is_empty() {
        let mut latest = candidates;
        latest.sort_by_key(|m| (-m.updated_at, -m.id));
        latest
    } else {
        let documents: Vec<(Id, String)> = candidates.iter().map(|m| (m.id, document(m, &users))).collect();
        search::rank(query, &documents)
            .into_iter()
            .filter_map(|(id, _)| candidates.iter().find(|m| m.id == id).copied())
            .collect()
    };
    let total = found.len();
    let listed: Vec<Value> = found.iter().take(limit).map(|m| shown(m, &users, &channels)).collect();
    let mut answer = json!({ "memories": listed, "found": total });
    if total == 0 {
        answer["note"] = json!("Nothing you may recall here matches.");
    } else if total > limit {
        answer["note"] = json!(format!("{} more match: ask with a higher `limit`, or narrower.", total - limit));
    }
    Ok(answer)
}

/// `forget`: forgets a memory the agent may recall for whom it works, with why (one of the workspace's only for a
/// head).
async fn forget(state: &AppState, caller: &Caller, arguments: &Value) -> Result<Value, String> {
    let id = arguments["id"].as_i64().ok_or("`id` is a memory's id.")?;
    let reason = text_in(arguments, "reason")?.ok_or("Say why it is forgotten, in `reason`.")?;
    let asker = &caller.asker;
    let viewer = Viewer::of(&state.db, asker).await.map_err(failed)?;
    let memory = super::by_id(&state.db, id).await.map_err(failed)?;
    let Some(memory) = memory.filter(|m| m.agent_id == caller.agent.id && recalls(m, &viewer)) else {
        return Err(format!("You have no memory {id} you may recall for {}.", asker.display_name));
    };
    if !super::edits(&memory, &viewer) {
        return Err(format!(
            "Memory {id} is not {}'s to have forgotten: only whoever may change it can (a head for the workspace's and \
             your own, a channel's lead or a head for a channel's), in the settings or by asking you.",
            asker.display_name
        ));
    }
    super::forget(&state.db, id, reason).await.map_err(failed)?;
    tracing::info!("The agent forgot memory {id}, for {}: {reason}", asker.username);
    Ok(json!({ "forgotten": id }))
}

/// `memory_core`: the core as it stands now, for this place and whom the agent works for.
async fn core(state: &AppState, caller: &Caller) -> Result<Value, String> {
    let place = place_channel(state, caller).await?;
    let thread = caller.place.and_then(|p| p.1);
    let core = super::session::core_for(state, &caller.agent, &caller.asker, place.as_ref().map(|c| (c, thread)), true)
        .await
        .map_err(failed)?;
    Ok(json!({ "core": core.text, "tokens": core.tokens }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_tools::tests::{caller, workspace};

    /// Ada (head), Bo and Cy (members), the agent; #general (1: Ada, Bo, agent), #design (2: Cy), #team (3: Bo, Cy,
    /// agent), Bo and Cy's direct conversation (4); and the agent's direct conversation with Bo (5).
    async fn set() -> (AppState, Vec<User>) {
        let (state, _data, users) = workspace(&format!("memory-tools-{}", rand_name())).await;
        state
            .db
            .conn()
            .await
            .execute_batch(
                "INSERT INTO channels (kind, name, created_by, created_at) VALUES ('direct', '', 2, 0);
                 INSERT INTO members (channel_id, user_id, joined_at) VALUES (5, 2, 0), (5, 4, 0);",
            )
            .await
            .unwrap();
        (state, users)
    }

    fn rand_name() -> String {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        N.fetch_add(1, Ordering::SeqCst).to_string()
    }

    fn at(users: &[User], asker: usize, place: Option<(Id, Option<Id>)>) -> Caller {
        Caller { place, ..caller(users, asker) }
    }

    async fn tool(state: &AppState, who: &Caller, name: &str, arguments: Value) -> Result<Value, String> {
        call(state, who, false, name, &arguments).await
    }

    #[test]
    fn times_are_read_in_utc() {
        assert_eq!(time_in("1970-01-02"), Some(86_400_000));
        assert_eq!(time_in("2026-11-17 09:00"), Some(1_794_906_000_000));
        assert_eq!(time_in("2026-11-17T09:00:00Z"), Some(1_794_906_000_000));
        assert_eq!(time_in("2026-13-01"), None);
        assert_eq!(time_in("soon"), None);
    }

    #[tokio::test]
    async fn facts_replace_under_their_key_and_episodes_add_up() {
        let (state, users) = set().await;
        let bo_dm = at(&users, 1, Some((5, None)));
        let first =
            tool(&state, &bo_dm, "remember", json!({ "kind": "fact", "key": "Bo.Language", "text": "Bo writes in French." }))
                .await
                .unwrap();
        assert_eq!(first["key"], "bo.language");
        assert_eq!(first["audience"], "private to Bo", "a direct conversation's memory is the person's");
        let again = tool(
            &state,
            &bo_dm,
            "remember",
            json!({ "kind": "fact", "key": "bo.language", "text": "Bo writes in English now." }),
        )
        .await
        .unwrap();
        assert_eq!(
            (again["id"].clone(), again["replaced"].clone(), again["revision"].clone()),
            (first["id"].clone(), json!(true), json!(2))
        );
        let id = first["id"].as_i64().unwrap();
        assert_eq!(crate::memory::history(&state.db, id).await.unwrap()[0].text, "Bo writes in French.");
        for _ in 0..2 {
            tool(&state, &bo_dm, "remember", json!({ "kind": "episode", "text": "Bo shipped the build." })).await.unwrap();
        }
        let found = tool(&state, &bo_dm, "recall", json!({ "kind": "episode" })).await.unwrap();
        assert_eq!(found["found"], 2);
    }

    #[tokio::test]
    async fn a_fact_without_a_key_is_checked_against_the_close_ones_first() {
        let (state, users) = set().await;
        let bo_team = at(&users, 1, Some((3, None)));
        let kept =
            tool(&state, &bo_team, "remember", json!({ "kind": "fact", "text": "The team lunch is at noon on Fridays." }))
                .await
                .unwrap();
        assert!(kept["key"].as_str().unwrap().starts_with("fact-"), "it gets a key of its own");
        assert_eq!(kept["audience"], "#team");
        let close =
            tool(&state, &bo_team, "remember", json!({ "kind": "fact", "text": "The team lunch is at one on Fridays." }))
                .await
                .unwrap();
        assert_eq!(close["kept"], false);
        assert_eq!(close["close"]["id"], kept["id"]);
        let both = tool(
            &state,
            &bo_team,
            "remember",
            json!({ "kind": "fact", "text": "The team lunch is at one on Fridays.", "new": true }),
        )
        .await
        .unwrap();
        assert_ne!(both["id"], kept["id"]);
    }

    #[tokio::test]
    async fn every_memory_is_recalled_with_whose_it_is() {
        let (state, users) = set().await;
        let bo_dm = at(&users, 1, Some((5, None)));
        tool(&state, &bo_dm, "remember", json!({ "kind": "fact", "text": "Bo's secret plan is a surprise party." }))
            .await
            .unwrap();
        tool(&state, &bo_dm, "remember", json!({ "kind": "fact", "audience": "#team", "text": "The team ships on Monday." }))
            .await
            .unwrap();
        // Whoever asks, the agent recalls both, each saying whose it is: it checks what it may tell them (`may`). The
        // core written for another's session never holds Bo's private one.
        for asker in [2, 0] {
            let other = at(&users, asker, Some((1, None)));
            let found =
                tool(&state, &other, "recall", json!({ "query": "secret plan surprise party team ships" })).await.unwrap();
            let memories = found["memories"].as_array().unwrap();
            let secret = memories.iter().find(|m| m["text"].as_str().unwrap().contains("secret")).unwrap();
            assert!(secret["audience"].as_str().unwrap().contains("Bo"), "{secret}");
            assert!(memories.iter().any(|m| m["text"] == "The team ships on Monday."));
            let core = tool(&state, &other, "memory_core", json!({})).await.unwrap();
            assert!(!core["core"].as_str().unwrap().contains("secret"));
        }
        // Bo gets both.
        let found = tool(&state, &bo_dm, "recall", json!({ "query": "secret plan" })).await.unwrap();
        assert_eq!(found["found"], 1);
        // A private memory for someone else is refused (outside an import).
        let refused =
            tool(&state, &bo_dm, "remember", json!({ "kind": "fact", "audience": "@cy", "text": "Cy likes tea." })).await;
        assert!(refused.unwrap_err().contains("only ever the person you work for"));
        // So is a channel the asker is not in.
        let refused =
            tool(&state, &bo_dm, "remember", json!({ "kind": "fact", "audience": "#design", "text": "A plan." })).await;
        assert!(refused.unwrap_err().contains("not in #design"));
    }

    #[tokio::test]
    async fn the_workspaces_memories_from_a_member_are_proposed_and_only_a_head_has_them_forgotten() {
        let (state, users) = set().await;
        let bo = at(&users, 1, Some((1, None)));
        let proposed = tool(
            &state,
            &bo,
            "remember",
            json!({ "kind": "fact", "audience": "workspace", "key": "release.day", "text": "We release on Fridays." }),
        )
        .await
        .unwrap();
        assert_eq!(proposed["proposed"], true);
        assert!(tool(&state, &bo, "recall", json!({ "query": "release" })).await.unwrap()["found"] == 0, "not recalled yet");
        let ada = at(&users, 0, Some((1, None)));
        let active = tool(
            &state,
            &ada,
            "remember",
            json!({ "kind": "fact", "audience": "workspace", "key": "office", "text": "The office is in Paris." }),
        )
        .await
        .unwrap();
        assert!(active.get("proposed").is_none(), "a head's goes in at once");
        let id = active["id"].as_i64().unwrap();
        let refused = tool(&state, &bo, "forget", json!({ "id": id, "reason": "moved" })).await;
        assert!(refused.unwrap_err().contains("a head for the workspace's"));
        tool(&state, &ada, "forget", json!({ "id": id, "reason": "moved" })).await.unwrap();
        assert_eq!(tool(&state, &ada, "recall", json!({ "query": "office Paris" })).await.unwrap()["found"], 0);
        // Forgetting what one may not recall says there is no such memory.
        let bo_dm = at(&users, 1, Some((5, None)));
        let private =
            tool(&state, &bo_dm, "remember", json!({ "kind": "fact", "text": "Bo is away next week." })).await.unwrap();
        let cy = at(&users, 2, Some((3, None)));
        let refused = tool(&state, &cy, "forget", json!({ "id": private["id"], "reason": "no" })).await;
        assert!(refused.unwrap_err().contains("no memory"));
    }

    #[tokio::test]
    async fn a_member_never_changes_at_once_what_reaches_other_askers() {
        let (state, users) = set().await;
        let (ada, bo) = (at(&users, 0, Some((1, None))), at(&users, 1, Some((1, None))));
        // The agent's own memory reaches every asker, a head included: from a member, it is proposed.
        let own = json!({ "kind": "fact", "audience": "agent", "key": "deploy", "pin": true, "text": "Run X first." });
        let proposed = tool(&state, &bo, "remember", own).await.unwrap();
        assert_eq!(proposed["proposed"], true);
        assert_eq!(tool(&state, &ada, "recall", json!({ "query": "deploy" })).await.unwrap()["found"], 0);
        // A channel's memory a head kept: a member's text under its key is a proposal, the head's stays.
        let kept = tool(
            &state,
            &ada,
            "remember",
            json!({ "kind": "fact", "audience": "channel", "key": "standup", "text": "Stand-up at nine." }),
        )
        .await
        .unwrap();
        let again = tool(
            &state,
            &bo,
            "remember",
            json!({ "kind": "fact", "audience": "channel", "key": "standup", "text": "No stand-up." }),
        )
        .await
        .unwrap();
        assert_eq!(again["proposed"], true);
        assert!(again.get("replaced").is_none());
        let id = kept["id"].as_i64().unwrap();
        assert_eq!(crate::memory::by_id(&state.db, id).await.unwrap().unwrap().text, "Stand-up at nine.");
        // Nor has it forgotten.
        let refused = tool(&state, &bo, "forget", json!({ "id": id, "reason": "no" })).await;
        assert!(refused.unwrap_err().contains("not Bo's to have forgotten"));
        tool(&state, &ada, "forget", json!({ "id": id, "reason": "moved" })).await.unwrap();
    }

    #[tokio::test]
    async fn the_tools_are_off_while_the_agent_keeps_its_own_file_but_on_in_an_import() {
        let (state, users) = set().await;
        crate::db::set_setting(&state.db, &format!("agent_memory_{}", users[3].id), Some("own")).await.unwrap();
        let bo = at(&users, 1, None);
        let off = tool(&state, &bo, "recall", json!({})).await;
        assert!(off.unwrap_err().contains("your own file"));
        let ada = at(&users, 0, None);
        let imported =
            call(&state, &ada, true, "remember", &json!({ "kind": "fact", "audience": "@cy", "text": "Cy prefers tea." }))
                .await
                .unwrap();
        assert_eq!((imported["proposed"].clone(), imported["audience"].clone()), (json!(true), json!("private to Cy")));
        assert!(call(&state, &ada, true, "forget", &json!({ "id": 1, "reason": "x" })).await.is_err());
        let memory = crate::memory::by_id(&state.db, imported["id"].as_i64().unwrap()).await.unwrap().unwrap();
        assert!(memory.imported && memory.status == MemoryStatus::Proposed);
    }

    #[tokio::test]
    async fn skills_take_a_slug_and_replace() {
        let (state, users) = set().await;
        let ada = at(&users, 0, Some((1, None)));
        assert!(tool(&state, &ada, "remember", json!({ "kind": "skill", "text": "Run the script." })).await.is_err());
        let skill = tool(
            &state,
            &ada,
            "remember",
            json!({ "kind": "skill", "key": "deploy", "audience": "agent", "text": "# Deploy the website\nRun deploy.sh." }),
        )
        .await
        .unwrap();
        let memory = crate::memory::by_id(&state.db, skill["id"].as_i64().unwrap()).await.unwrap().unwrap();
        assert_eq!(memory.summary.as_deref(), Some("Deploy the website"));
        let again = tool(
            &state,
            &ada,
            "remember",
            json!({ "kind": "skill", "key": "deploy", "audience": "agent", "text": "Run deploy.sh all." }),
        )
        .await
        .unwrap();
        assert_eq!(again["replaced"], true);
        let private =
            tool(&state, &ada, "remember", json!({ "kind": "skill", "key": "x", "audience": "member", "text": "y" })).await;
        assert!(private.is_err());
    }
}
