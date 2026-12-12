//! Conversations: channels (projects their members were invited into) and direct conversations, both open to their
//! members only, with their messages and threads. Every change is pushed to the members concerned through `Live`.

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use polybius_protocol::words::words;
use polybius_protocol::{
    AddMember, Attachment, Channel, ChannelKind, EditChannel, EditMessage, Event, Id, Kind, LineAnchor, Message, Named, NewChannel,
    NewDirect, NewMessage, Push, Role, SentFrom, Timestamp, User, Via, Workspace,
    access::{self, Act, Standing},
    words::Notice,
};
use serde::{Deserialize, Serialize};

use crate::{
    AppState,
    auth::{CurrentUser, all_users, user_by_id},
    db::{Db, RowIds, key_of, now},
    error::{ApiError, ApiResult, to_completion},
};

/// The longest message accepted, in characters.
pub const MAX_BODY: usize = 16_000;
/// How many messages a page holds, at most.
const MAX_PAGE: i64 = 200;
/// The icon styles of the Solar set the app ships (`crates/web/public/icons/solar/`).
const ICON_STYLES: &[&str] = &["linear", "bold", "bold-duotone", "line-duotone", "broken", "outline"];

/// The columns `message_from` reads, in order, with the thread's reply count and how many edits are kept.
const MESSAGE_COLUMNS: &str = "m.id, m.channel_id, m.author_id, m.thread_root, m.body, m.created_at, m.edited_at,
     (SELECT COUNT(*) FROM messages r WHERE r.thread_root = m.id), m.push,
     (SELECT COUNT(*) FROM message_edits e WHERE e.message_id = m.id AND e.n > 0), m.sent_from, m.via_agent,
     m.via_asked_in, m.via_asked_thread, m.rewritten_at";

/// What the `push` column of a notice of Polybius's own holds (see `post_notice`) when it keeps no words, instead of a
/// push.
pub(crate) const BY_POLYBIUS: &str = r#"{"by":"polybius"}"#;

/// What the `push` column holds when it is not a push: a notice of Polybius's own (`by` "polybius"), what a notice
/// says, kept so that each reader sees it in their language (`notice`), or both. An update's notice, said as whoever
/// updated, has only its words.
#[derive(Default, Serialize, Deserialize)]
struct Record {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    notice: Option<Notice>,
}

/// The `push` column of a notice of Polybius's own (`by_polybius`), with what it says.
pub(crate) fn notice_record(notice: &Notice) -> String {
    let record = Record { by: Some("polybius".to_owned()), notice: Some(notice.clone()) };
    serde_json::to_string(&record).unwrap_or_else(|_| BY_POLYBIUS.to_owned())
}

/// What a `push` column holds: the push, whether it is a notice of Polybius's own, and what a notice says. Words that
/// cannot be read (written by a later version, say) are left out: the body says them in English.
fn read_record(record: Option<&str>) -> (Option<Push>, bool, Option<Notice>) {
    let Some(json) = record else { return (None, false, None) };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else { return (None, false, None) };
    if value.get("repository").is_some() {
        return (serde_json::from_value(value).ok(), false, None);
    }
    let by_polybius = value.get("by").and_then(|b| b.as_str()) == Some("polybius");
    let notice = value.get("notice").and_then(|n| serde_json::from_value(n.clone()).ok());
    (None, by_polybius, notice)
}

fn message_from(row: &turso::Row) -> turso::Result<Message> {
    let (push, by_polybius, notice) = read_record(row.get::<Option<String>>(8)?.as_deref());
    Ok(Message {
        id: row.id(0)?,
        channel_id: row.id(1)?,
        author_id: row.id(2)?,
        thread_root: row.id_if_any(3)?,
        body: row.get(4)?,
        created_at: row.get(5)?,
        edited_at: row.get(6)?,
        rewritten_at: row.get(14)?,
        edits: row.get(9)?,
        reply_count: row.get(7)?,
        attachments: Vec::new(),
        push,
        pull: None,
        anchor: None,
        permission: None,
        by_polybius,
        notice,
        sent_from: row.get::<Option<String>>(10)?.and_then(|json| serde_json::from_str(&json).ok()),
        via: row.id_if_any(11)?.map(|agent_id| polybius_protocol::Via {
            agent_id,
            asked_in: row.id_if_any(12).ok().flatten(),
            asked_thread: row.id_if_any(13).ok().flatten(),
        }),
    })
}

/// A message's row as it is written (see `insert_message`): where, by whom, what, and what else it keeps.
pub(crate) struct NewRow<'a> {
    pub channel_id: Id,
    pub author_id: Id,
    pub thread_root: Option<Id>,
    pub body: &'a str,
    /// A push, or a notice's record (see `Record`).
    pub push: Option<&'a str>,
    pub sent_from: Option<String>,
    pub via: Option<Via>,
    pub send_key: Option<&'a str>,
}

impl<'a> NewRow<'a> {
    /// A message's row with only its place, author and text, the rest none.
    pub(crate) fn new(channel_id: Id, author_id: Id, body: &'a str) -> Self {
        Self { channel_id, author_id, thread_root: None, body, push: None, sent_from: None, via: None, send_key: None }
    }
}

/// Writes a message's row, the one way every message is written: its identifier drawn, its moment now, or a
/// millisecond after the newest message's if that is not later (its place in the order messages were posted in: no
/// two share one, see `MessageAt`). Answers its identifier.
pub(crate) async fn insert_message(conn: &turso::Connection, row: NewRow<'_>) -> turso::Result<Id> {
    let id = crate::ids::new();
    let (via_agent, asked_in, asked_thread) = row.via.map_or((None, None, None), |v| (Some(v.agent_id), v.asked_in, v.asked_thread));
    conn.execute(
        "INSERT INTO messages (id, channel_id, author_id, thread_root, body, created_at, push, sent_from, via_agent,
                               via_asked_in, via_asked_thread, send_key)
         VALUES (?1, ?2, ?3, ?4, ?5, MAX(?6, COALESCE((SELECT MAX(created_at) FROM messages), 0) + 1), ?7, ?8, ?9, ?10,
                 ?11, ?12)",
        turso::params_from_iter::<Vec<turso::Value>>(vec![
            id.into(),
            row.channel_id.into(),
            row.author_id.into(),
            row.thread_root.into(),
            row.body.into(),
            now().into(),
            row.push.into(),
            row.sent_from.into(),
            via_agent.into(),
            asked_in.into(),
            asked_thread.into(),
            row.send_key.into(),
        ]),
    )
    .await?;
    Ok(id)
}

/// The place before every message's in their order (see `MessageAt`): where a walk through them, in parts after the
/// last it went through, begins. Every message's is after it, a moment since 1970 (see `insert_message`; the step that
/// made moments places put any before it after it).
pub const BEFORE_EVERY: Timestamp = 0;

/// The place of the message `id` in the order messages were posted in (its moment: see `MessageAt`), if it is there.
pub async fn position_of(db: &Db, id: Id) -> ApiResult<Option<Timestamp>> {
    let conn = db.conn().await;
    let mut rows = conn.query("SELECT created_at FROM messages WHERE id = ?1", [id]).await?;
    Ok(match rows.next().await? {
        Some(row) => Some(row.get(0)?),
        None => None,
    })
}

fn kind_from(text: &str) -> ChannelKind {
    if text == "direct" { ChannelKind::Direct } else { ChannelKind::Channel }
}

/// The ids in a list SQLite's `group_concat` made (none for no list).
fn ids(list: Option<String>) -> Vec<Id> {
    list.unwrap_or_default().split(',').filter_map(|id| id.trim().parse().ok()).collect()
}

/// A channel's members in the order they joined it (those who joined together, as when it was made, in a fixed order
/// that means nothing: their identifiers' text), from the
/// `joined_at:user_id` list `group_concat` made: its own order is not to be relied on.
fn members_by_join(list: Option<String>) -> Vec<Id> {
    let mut joined: Vec<(i64, Id)> = list
        .unwrap_or_default()
        .split(',')
        .filter_map(|pair| {
            let (at, id) = pair.trim().split_once(':')?;
            Some((at.parse().ok()?, id.parse().ok()?))
        })
        .collect();
    joined.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| crate::ids::fixed_order(&a.1, &b.1)));
    joined.into_iter().map(|(_, id)| id).collect()
}

/// Reads channels by a condition on `channels` (aliased `c`), with their members (in the order they joined) and
/// leads.
async fn channels_where(db: &Db, condition: &str, params: impl turso::IntoParams) -> ApiResult<Vec<Channel>> {
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            format!(
                "SELECT c.id, c.kind, c.name, c.topic,
                        (SELECT group_concat(joined_at || ':' || user_id) FROM members WHERE channel_id = c.id),
                        c.icon, c.created_by, r.name,
                        COALESCE(NULLIF(c.display_name, ''), c.name) AS shown,
                        (SELECT group_concat(user_id) FROM members WHERE channel_id = c.id AND role = 'lead'),
                        c.picture, c.archived_at, c.versioning
                 FROM channels c LEFT JOIN repositories r ON r.channel_id = c.id
                 WHERE {condition} ORDER BY lower(shown), c.created_at, c.id"
            ),
            params,
        )
        .await?;
    let mut channels = Vec::new();
    while let Some(row) = rows.next().await? {
        let members: Option<String> = row.get(4)?;
        let leads: Option<String> = row.get(9)?;
        channels.push(Channel {
            id: row.id(0)?,
            kind: kind_from(&row.get::<String>(1)?),
            name: row.get(2)?,
            display_name: row.get(8)?,
            topic: row.get(3)?,
            members: members_by_join(members),
            icon: row.get(5)?,
            created_by: row.id(6)?,
            repository: crate::repos::repository_from(row.get(7)?),
            leads: ids(leads),
            picture: row.get(10)?,
            archived_at: row.get(11)?,
            versioning: polybius_protocol::Versioning::from_id(&row.get::<String>(12)?),
        });
    }
    Ok(channels)
}

/// Every channel of the workspace (not the direct conversations), those archived aside: they are listed for no one.
pub async fn all_channels(db: &Db) -> ApiResult<Vec<Channel>> {
    channels_where(db, "c.kind = 'channel' AND c.archived_at IS NULL", ()).await
}

/// The conversations `user` is in, channels (archived ones aside) and direct conversations alike.
pub async fn conversations_of(db: &Db, user: Id) -> ApiResult<Vec<Channel>> {
    channels_where(db, "c.archived_at IS NULL AND c.id IN (SELECT channel_id FROM members WHERE user_id = ?1)", [user]).await
}

/// The channels the admin archived, by name.
pub async fn archived_channels(db: &Db) -> ApiResult<Vec<Channel>> {
    channels_where(db, "c.kind = 'channel' AND c.archived_at IS NOT NULL", ()).await
}

pub async fn channel_by_id(db: &Db, id: Id) -> ApiResult<Option<Channel>> {
    Ok(channels_where(db, "c.id = ?1", [id]).await?.pop())
}

/// The channel `id`, if `user` is in it; one they are not in answers as if it did not exist, as does an archived one
/// (no one is in it).
pub async fn accessible_channel(db: &Db, id: Id, user: &User) -> ApiResult<Channel> {
    channel_by_id(db, id)
        .await?
        .filter(|c| c.members.contains(&user.id) && c.archived_at.is_none())
        .ok_or_else(|| ApiError::NotFound("This conversation does not exist.".into()))
}

/// Who should hear about a change in `channel`: its members.
pub fn audience(channel: &Channel) -> Option<Vec<Id>> {
    Some(channel.members.clone())
}

pub async fn message_by_id(db: &Db, id: Id) -> ApiResult<Option<Message>> {
    let mut message = {
        let conn = db.conn().await;
        let mut rows = conn.query(format!("SELECT {MESSAGE_COLUMNS} FROM messages m WHERE m.id = ?1"), [id]).await?;
        match rows.next().await? {
            Some(row) => vec![message_from(&row)?],
            None => return Ok(None),
        }
    };
    complete(db, &mut message).await?;
    Ok(message.pop())
}

/// The message `id` and its channel, if `user` may access them.
pub async fn accessible_message(db: &Db, id: Id, user: &User) -> ApiResult<(Message, Channel)> {
    let not_found = || ApiError::NotFound("This message does not exist.".into());
    let message = message_by_id(db, id).await?.ok_or_else(not_found)?;
    let channel = channel_by_id(db, message.channel_id)
        .await?
        .filter(|c| c.members.contains(&user.id) && c.archived_at.is_none())
        .ok_or_else(not_found)?;
    Ok((message, channel))
}

/// Puts `user_id` in `channel` if they are not in it yet, and tells its members (the newcomer among them, who hears the
/// channels' order first, so it lands in its place). Returns the channel as it now is. No one joins an archived channel (the agent bringing its work in, say): it answers as gone.
pub async fn add_member(state: &AppState, channel: Channel, user_id: Id) -> ApiResult<Channel> {
    if channel.members.contains(&user_id) && channel.archived_at.is_none() {
        return Ok(channel);
    }
    state
        .db
        .conn()
        .await
        .execute(
            "INSERT OR IGNORE INTO members (channel_id, user_id, joined_at)
             SELECT ?1, ?2, ?3 WHERE EXISTS (SELECT 1 FROM channels WHERE id = ?1 AND archived_at IS NULL)",
            (channel.id, user_id, now()),
        )
        .await?;
    let channel = channel_by_id(&state.db, channel.id)
        .await?
        .filter(|c| c.archived_at.is_none())
        .ok_or_else(|| ApiError::NotFound("This conversation does not exist.".into()))?;
    // The newcomer hears where it goes among their channels first.
    if channel.kind == ChannelKind::Channel
        && let Err(e) = crate::order::tell(state, [user_id]).await
    {
        tracing::error!("The channels' order could not be told: {e:?}");
    }
    state.live.send(audience(&channel), Event::ChannelUpdated(channel.clone()));
    crate::work::membership_changed(state, user_id).await;
    Ok(channel)
}

fn clean_body(body: &str) -> ApiResult<String> {
    let body = body.trim_end();
    if body.trim().is_empty() {
        return Err(ApiError::BadRequest("A message cannot be empty.".into()));
    }
    if body.chars().count() > MAX_BODY {
        return Err(ApiError::BadRequest(words("A message is at most {max} characters.").with("max", MAX_BODY)));
    }
    Ok(body.to_owned())
}

/// A channel's display name, as it is kept (`channel_display_name` says what it may hold). Two channels may share one:
/// their slugs tell them apart.
fn clean_channel_name(raw: &str) -> ApiResult<String> {
    polybius_protocol::channel_display_name(raw).map_err(|problem| ApiError::BadRequest(problem.into()))
}

/// The slug a display name makes: its letters and digits in lowercase, with one hyphen for each run of anything else
/// (`Website redesign` makes `website-redesign`).
pub fn slug_of(display_name: &str) -> String {
    let mut slug = String::new();
    for c in display_name.chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            slug.push(c);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() { "channel".to_owned() } else { slug.to_owned() }
}

/// A new channel's slug: its display name's, with the lowest number after it that is free when another channel has it
/// already (a renamed channel's: `slugs::plan`).
async fn free_slug(conn: &turso::Connection, display_name: &str) -> ApiResult<String> {
    let slug = slug_of(display_name);
    for candidate in std::iter::once(slug.clone()).chain((2..1000).map(|n| format!("{slug}-{n}"))) {
        let mut rows = conn
            .query("SELECT 1 FROM channels WHERE kind = 'channel' AND lower(name) = lower(?1)", [candidate.as_str()])
            .await?;
        if rows.next().await?.is_none() {
            return Ok(candidate);
        }
    }
    Err(ApiError::Conflict(words("Too many channels are called {display_name}.").with("display_name", display_name)))
}

/// A channel's topic: at most 250 characters, on one line.
fn clean_topic(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(250).collect()
}

/// Whether an icon is one of the app's: a Solar icon as `style/name` (`linear/chat-round`).
pub fn valid_icon(raw: &str) -> bool {
    raw.split_once('/').is_some_and(|(style, name)| {
        ICON_STYLES.contains(&style)
            && (1..=64).contains(&name.len())
            && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    })
}

/// A channel's icon: a Solar icon as `style/name` (`linear/chat-round`), or none (empty).
fn clean_icon(raw: &str) -> ApiResult<Option<String>> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    if !valid_icon(raw) {
        return Err(ApiError::BadRequest("This icon is not one of the app's.".into()));
    }
    Ok(Some(raw.to_owned()))
}

/// `GET /api/workspace`: who you are, who else is here, the conversations you are in (and your channels' order), and the
/// space.
pub async fn workspace(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<Workspace>> {
    let users = all_users(&state.db).await?;
    let channels = channels_where(
        &state.db,
        "c.id IN (SELECT channel_id FROM members WHERE user_id = ?1) AND c.archived_at IS NULL",
        [me.id],
    )
    .await?;
    let channel_order = crate::order::order_for(&state.db, me.id).await?;
    let space = crate::space::shown(&state).await?;
    let powers = crate::access::powers(&state.db, &me).await?;
    let terminal = crate::terminal::offered(&Standing::new(&me, powers));
    let now = crate::db::now();
    // (Each party's status as `me` sees it: to whom they write, in their terms.)
    let (statuses, activities) = state
        .live
        .track(|tracker| (users.iter().map(|u| tracker.status(u.id, me.id, now)).collect(), tracker.activities_for(me.id)));
    let places: std::collections::HashSet<Id> = channels.iter().map(|c| c.id).collect();
    let drafts = state.live.drafts(|d| d.seen_by(me.id, &places));
    let live_drafts = crate::drafts::shares(&state.db, me.id).await;
    let version = crate::deploy::running(&state.layout);
    let update_available = crate::updates::mark_for(&me);
    let read_state = crate::reads::states(&state.db, me.id).await?;
    let language = crate::db::setting(&state.accounts, &crate::profile::language_key(me.id)).await?;
    let clock = crate::db::setting(&state.accounts, &crate::profile::clock_key(me.id)).await?;
    let workspaces = crate::workspaces::entries_for(&state.install(), me.id).await?;
    Ok(Json(Workspace {
        me,
        users,
        channels,
        channel_order,
        space,
        terminal,
        powers,
        statuses,
        activities,
        drafts,
        live_drafts,
        version,
        update_available,
        read_state,
        language,
        clock,
        slug: state.workspace.slug(),
        workspaces,
    }))
}

/// `POST /api/channels`: a head makes a channel, and leads it.
pub async fn create_channel(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Json(form): Json<NewChannel>,
) -> ApiResult<(StatusCode, Json<Channel>)> {
    to_completion(async move {
        crate::access::require_role(&me, Act::CreateChannel)?;
        let mut channel =
            make_channel(&state, &me, &form.display_name, &form.topic, form.icon.as_deref(), form.members).await?;
        if form.versioning != channel.versioning {
            set_versioning(&state, channel.id, form.versioning).await?;
            channel = channel_by_id(&state.db, channel.id).await?.ok_or(ApiError::Internal)?;
            state.live.send(audience(&channel), Event::ChannelUpdated(channel.clone()));
        }
        Ok((StatusCode::CREATED, Json(channel)))
    })
    .await
}

/// Makes a channel called `display_name`, by `me` (a head, or the command line as the first one), with `members` and
/// `me` in it (its lead), its slug made from its name, and its repository with it. It goes at the end of the channels'
/// order.
pub async fn make_channel(
    state: &AppState,
    me: &User,
    display_name: &str,
    topic: &str,
    icon: Option<&str>,
    mut members: Vec<Id>,
) -> ApiResult<Channel> {
    let display_name = clean_channel_name(display_name)?;
    let topic = clean_topic(topic);
    let icon = clean_icon(icon.unwrap_or_default())?;
    members.insert(0, me.id);
    crate::ids::each_once(&mut members);
    if members.len() > 500 {
        return Err(ApiError::BadRequest("A channel starts with at most 500 people.".into()));
    }
    for id in &members {
        if user_by_id(&state.db, *id).await?.is_none() {
            return Err(ApiError::NotFound("Someone invited is not in the workspace.".into()));
        }
    }
    let id = {
        let conn = state.db.conn().await;
        let created = now();
        conn.execute("BEGIN", ()).await?;
        let slug = match free_slug(&conn, &display_name).await {
            Ok(slug) => slug,
            Err(e) => {
                let _ = conn.execute("ROLLBACK", ()).await;
                return Err(e);
            }
        };
        let inserted = async {
            let id = crate::ids::new();
            conn.execute(
                "INSERT INTO channels (id, kind, name, display_name, topic, icon, created_by, created_at)
                 VALUES (?1, 'channel', ?2, ?3, ?4, ?5, ?6, ?7)",
                (id, slug.as_str(), display_name.as_str(), topic.as_str(), icon.as_deref(), me.id, created),
            )
            .await?;
            for user_id in &members {
                // Whoever makes it leads it.
                let role = if *user_id == me.id { Role::Lead } else { Role::Member };
                conn.execute(
                    "INSERT INTO members (channel_id, user_id, joined_at, role) VALUES (?1, ?2, ?3, ?4)",
                    (id, *user_id, created, role.id()),
                )
                .await?;
            }
            Ok::<_, turso::Error>(id)
        }
        .await;
        match inserted {
            Ok(id) => {
                conn.execute("COMMIT", ()).await?;
                id
            }
            Err(e) => {
                let _ = conn.execute("ROLLBACK", ()).await;
                return Err(e.into());
            }
        }
    };
    // Every channel is a repository, made with it.
    if let Err(e) = crate::repos::establish(state, id).await {
        tracing::error!("The channel {id} has no repository: {e:?}");
    }
    let channel = channel_by_id(&state.db, id).await?.ok_or(ApiError::Internal)?;
    let text = format!("Made #{} ({}).", channel.name, channel.shown_name());
    crate::logbook::write_in(
        state,
        &channel,
        None,
        crate::logbook::Entry::new(crate::logbook::kind::PEOPLE, &me.display_name, text),
    )
    .await;
    // It goes at the end of the channels' order.
    crate::order::put_last(state, id, &channel.members).await;
    state.live.send(audience(&channel), Event::ChannelUpdated(channel.clone()));
    // An agent made a member has one more channel.
    for member in &channel.members {
        crate::work::membership_changed(state, *member).await;
    }
    Ok(channel)
}

/// Sets how the channel `id`'s repository is versioned.
async fn set_versioning(state: &AppState, id: Id, versioning: polybius_protocol::Versioning) -> ApiResult<()> {
    state.db.conn().await.execute("UPDATE channels SET versioning = ?1 WHERE id = ?2", (versioning.id(), id)).await?;
    Ok(())
}

/// The channel `id` for a change to the channel itself: `me` must be in it, and it must be a channel (a direct
/// conversation has no name, icon or members to change).
async fn channel_to_change(db: &Db, id: Id, me: &User) -> ApiResult<Channel> {
    let channel = accessible_channel(db, id, me).await?;
    if channel.kind == ChannelKind::Direct {
        return Err(ApiError::BadRequest("A direct conversation has no name, icon or members to change.".into()));
    }
    Ok(channel)
}

/// The channel `id` for a change only those who run it make (`act`: its name, icon or topic, who is in it): one of its
/// leads, or a head, even one not in it. To anyone else not in it, it answers as if it did not exist.
async fn channel_to_manage(db: &Db, id: Id, me: &User, act: Act) -> ApiResult<Channel> {
    let standing = Standing::of(me);
    let channel = channel_by_id(db, id)
        .await?
        .filter(|c| c.archived_at.is_none() && (c.members.contains(&me.id) || standing.head()))
        .ok_or_else(|| ApiError::NotFound("This conversation does not exist.".into()))?;
    if channel.kind == ChannelKind::Direct {
        return Err(ApiError::BadRequest("A direct conversation has no name, icon or members to change.".into()));
    }
    crate::access::require_for(&standing, act, &channel)?;
    Ok(channel)
}

/// The channel `id` for running it (who leads it, who is in it): a channel, not archived, that `access`'s person is in,
/// or any for a head (from the settings, even one they are not in). Any other answers as if it did not exist.
pub async fn channel_to_run(db: &Db, id: Id, access: &crate::access::Access) -> ApiResult<Channel> {
    channel_by_id(db, id)
        .await?
        .filter(|c| c.kind == ChannelKind::Channel && c.archived_at.is_none())
        .filter(|c| c.members.contains(&access.me.id) || access.standing.head())
        .ok_or_else(|| ApiError::NotFound("This channel does not exist.".into()))
}

/// `PATCH /api/channels/{id}`: whoever manages the channel changes its display name, topic or icon. Its slug follows
/// its name, and everything that goes by it (see `slugs`).
pub async fn edit_channel(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
    Json(form): Json<EditChannel>,
) -> ApiResult<Json<Channel>> {
    let id = id.id(polybius_protocol::Kind::Channel);
    to_completion(async move {
        let name = form.display_name.as_deref().map(clean_channel_name).transpose()?;
        let topic = form.topic.as_deref().map(clean_topic);
        let icon = form.icon.as_deref().map(clean_icon).transpose()?;
        // (What the move's notes stop at, read before the writes, so that no one posting waits for it: see `slugs::Tips`.)
        let tips = match &name {
            Some(name) => {
                let channel = channel_to_manage(&state.db, id, &me, Act::EditChannel).await?;
                crate::slugs::tips_for(&state, &channel, name, crate::slugs::Why::Renamed).await?
            }
            None => None,
        };
        let _gate = state.writes.lock().await;
        let before = channel_to_manage(&state.db, id, &me, Act::EditChannel).await?;
        if let Some(name) = &name {
            crate::slugs::follow(&state, &before, name, crate::slugs::Why::Renamed, &me.display_name, tips).await?;
        }
        {
            let conn = state.db.conn().await;
            if let Some(name) = &name {
                conn.execute("UPDATE channels SET display_name = ?1 WHERE id = ?2", (name.as_str(), id)).await?;
            }
            if let Some(topic) = &topic {
                conn.execute("UPDATE channels SET topic = ?1 WHERE id = ?2", (topic.as_str(), id)).await?;
            }
            if let Some(icon) = &icon {
                conn.execute("UPDATE channels SET icon = ?1 WHERE id = ?2", (icon.as_deref(), id)).await?;
            }
            if let Some(versioning) = form.versioning {
                conn.execute("UPDATE channels SET versioning = ?1 WHERE id = ?2", (versioning.id(), id)).await?;
            }
        }
        // An icon chosen takes the place of the picture.
        if icon.as_ref().is_some_and(Option::is_some) {
            drop_picture(&state, id).await?;
        }
        let channel = channel_by_id(&state.db, id).await?.ok_or(ApiError::Internal)?;
        state.live.send(audience(&channel), Event::ChannelUpdated(channel.clone()));
        Ok(Json(channel))
    })
    .await
}

/// Where a channel's picture lives, beside the profile pictures.
pub(crate) fn picture_path(state: &AppState, id: Id) -> std::path::PathBuf {
    state.layout.avatars().join(format!("channel-{id}"))
}

/// Removes a channel's picture, if it has one (its icon, or its hash, shows again).
async fn drop_picture(state: &AppState, id: Id) -> ApiResult<()> {
    state.db.conn().await.execute("UPDATE channels SET picture = NULL WHERE id = ?1", [id]).await?;
    let _ = tokio::fs::remove_file(picture_path(state, id)).await;
    Ok(())
}

/// `PUT /api/channels/{id}/picture`: whoever manages the channel sets its picture (the body: a PNG, JPEG, GIF or WebP
/// image, made square by the app), shown in place of its icon.
pub async fn set_picture(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
    body: axum::body::Body,
) -> ApiResult<Json<Channel>> {
    let id = id.id(polybius_protocol::Kind::Channel);
    channel_to_manage(&state.db, id, &me, Act::EditChannel).await?;
    let temporary =
        crate::profile::received_picture(&state, body, polybius_protocol::words::words("A channel's picture")).await?;
    to_completion(async move {
        let _gate = state.writes.lock().await;
        temporary.persist(&picture_path(&state, id)).await.map_err(|e| {
            tracing::error!("Could not keep the picture of channel {id}: {e}");
            ApiError::Internal
        })?;
        state.db.conn().await.execute("UPDATE channels SET picture = ?1 WHERE id = ?2", (now(), id)).await?;
        let channel = channel_by_id(&state.db, id).await?.ok_or(ApiError::Internal)?;
        state.live.send(audience(&channel), Event::ChannelUpdated(channel.clone()));
        Ok(Json(channel))
    })
    .await
}

/// `DELETE /api/channels/{id}/picture`: whoever manages the channel removes its picture.
pub async fn remove_picture(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
) -> ApiResult<Json<Channel>> {
    let id = id.id(polybius_protocol::Kind::Channel);
    to_completion(async move {
        let _gate = state.writes.lock().await;
        channel_to_manage(&state.db, id, &me, Act::EditChannel).await?;
        drop_picture(&state, id).await?;
        let channel = channel_by_id(&state.db, id).await?.ok_or(ApiError::Internal)?;
        state.live.send(audience(&channel), Event::ChannelUpdated(channel.clone()));
        Ok(Json(channel))
    })
    .await
}

/// `GET /api/channels/{id}/picture?v=`: a channel's picture, for its members. Its address carries its version, so it is
/// cached for good.
pub async fn picture(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
) -> ApiResult<axum::response::Response> {
    let id = id.id(polybius_protocol::Kind::Channel);
    let not_found = || ApiError::NotFound("This channel has no picture.".into());
    accessible_channel(&state.db, id, &me).await?.picture.ok_or_else(not_found)?;
    crate::profile::picture_response(&picture_path(&state, id), not_found).await
}

/// `POST /api/channels/{id}/members`: whoever manages the channel invites someone into it.
pub async fn invite_member(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
    Json(form): Json<AddMember>,
) -> ApiResult<Json<Channel>> {
    let id = id.id(polybius_protocol::Kind::Channel);
    to_completion(async move {
        let _gate = state.writes.lock().await;
        let channel = channel_to_manage(&state.db, id, &me, Act::ManageChannelMembers).await?;
        if user_by_id(&state.db, form.user_id).await?.is_none() {
            return Err(ApiError::NotFound("This person is not in the workspace.".into()));
        }
        Ok(Json(add_member(&state, channel, form.user_id).await?))
    })
    .await
}

/// `DELETE /api/channels/{id}/members/{user_id}`: someone leaves the channel, or whoever runs it (its leads, the heads)
/// removes them. The last person in a channel cannot leave it (it would be lost to everyone), nor its last lead (who
/// makes someone else its lead first, or archives it); only a head takes a head out.
pub async fn remove_member(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path((id, user_id)): Path<(polybius_protocol::Named, Id)>,
) -> ApiResult<StatusCode> {
    let id = id.id(polybius_protocol::Kind::Channel);
    to_completion(async move {
        let _gate = state.writes.lock().await;
        // Leaving takes being in it; taking someone else out, running it.
        let channel = if user_id == me.id {
            channel_to_change(&state.db, id, &me).await?
        } else {
            channel_to_manage(&state.db, id, &me, Act::ManageChannelMembers).await?
        };
        if !channel.members.contains(&user_id) {
            return Err(ApiError::NotFound("This person is not in the channel.".into()));
        }
        let users = all_users(&state.db).await?;
        // Only a head takes a head out (heads run every channel); and a channel keeps a lead.
        let head = |id: Id| users.iter().any(|u| u.id == id && polybius_protocol::access::workspace_role(u) == Role::Head);
        if user_id != me.id && head(user_id) && !head(me.id) {
            return Err(ApiError::Forbidden("Only a head takes a head out of a channel.".into()));
        }
        crate::access::may_leave(&channel, user_id)?;
        let people_left =
            channel.members.iter().filter(|m| **m != user_id && users.iter().any(|u| u.id == **m && !u.is_agent)).count();
        if people_left == 0 {
            return Err(ApiError::BadRequest("The last person in a channel cannot leave it.".into()));
        }
        state.db.conn().await.execute("DELETE FROM members WHERE channel_id = ?1 AND user_id = ?2", (id, user_id)).await?;
        crate::user_files::left(&state, id, user_id).await?;
        let channel = channel_by_id(&state.db, id).await?.ok_or(ApiError::Internal)?;
        state.live.send(audience(&channel), Event::ChannelUpdated(channel.clone()));
        state.live.send(Some(vec![user_id]), Event::ChannelLeft { channel_id: id });
        // What they were writing there goes with them.
        let told = state.live.drafts(|d| d.left(user_id, id));
        crate::drafts::tell(&state, told);
        // An agent taken out lets go of the channel at once, as when it is archived: what was asked of it there is
        // forgotten, its work there stops, and what its copy holds comes in onto a branch of its own; its tools refuse
        // the channel from now on.
        if users.iter().any(|u| u.id == user_id && u.is_agent) {
            let (state, who) = (state.clone(), me.display_name.clone());
            tokio::spawn(async move {
                crate::work::agent_left_channel(&state, user_id, id, &who, crate::archive::WORK_ENDS_WITHIN).await;
            });
        } else {
            crate::work::membership_changed(&state, user_id).await;
        }
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

/// The direct conversation between `me` and `other` (`me` alone for notes to self), created the first time. Returns it
/// and whether it was just created.
pub async fn direct_between(state: &AppState, me: Id, other: Id) -> ApiResult<(Channel, bool)> {
    let (channel, made) = direct_made(&state.db, me, other).await?;
    if made {
        state.live.send(audience(&channel), Event::ChannelUpdated(channel.clone()));
    }
    Ok((channel, made))
}

/// `direct_between` in the database `db` alone, telling no one: what a start does before anyone is there to hear it
/// (see `approvals::relocate`).
pub(crate) async fn direct_made(db: &Db, me: Id, other: Id) -> ApiResult<(Channel, bool)> {
    if let Some(existing) = direct_of(db, me, other).await? {
        return Ok((existing, false));
    }
    let mut wanted = vec![me, other];
    crate::ids::each_once(&mut wanted);
    let id = {
        let conn = db.conn().await;
        let created = now();
        let id = crate::ids::new();
        conn.execute(
            "INSERT INTO channels (id, kind, name, topic, created_by, created_at) VALUES (?1, 'direct', '', '', ?2, ?3)",
            (id, me, created),
        )
        .await?;
        for user_id in &wanted {
            conn.execute("INSERT INTO members (channel_id, user_id, joined_at) VALUES (?1, ?2, ?3)", (id, *user_id, created))
                .await?;
        }
        id
    };
    let channel = channel_by_id(db, id).await?.ok_or(ApiError::Internal)?;
    Ok((channel, true))
}

/// The direct conversation between `me` and `other` (`me` alone for notes to self), if there is one.
pub async fn direct_of(db: &Db, me: Id, other: Id) -> ApiResult<Option<Channel>> {
    let wanted: std::collections::HashSet<Id> = [me, other].into();
    let mine =
        channels_where(db, "c.kind = 'direct' AND c.id IN (SELECT channel_id FROM members WHERE user_id = ?1)", [me]).await?;
    Ok(mine.into_iter().find(|c| c.members.len() == wanted.len() && c.members.iter().all(|m| wanted.contains(m))))
}

/// `POST /api/directs`: the direct conversation with someone (yourself included, for notes to self), created the first
/// time.
pub async fn open_direct(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Json(form): Json<NewDirect>,
) -> ApiResult<Json<Channel>> {
    to_completion(async move {
        let _gate = state.writes.lock().await;
        if user_by_id(&state.db, form.user_id).await?.is_none() {
            return Err(ApiError::NotFound("This person is not in the workspace.".into()));
        }
        Ok(Json(direct_between(&state, me.id, form.user_id).await?.0))
    })
    .await
}

#[derive(Default, Deserialize)]
pub struct Page {
    /// The thread to read (its first message, or a reply in it); none: the conversation outside threads.
    thread: Option<Id>,
    /// Only messages posted before this moment (a message's `created_at`, its place in the order: see `MessageAt`).
    before: Option<Timestamp>,
    /// Only messages posted after this moment: the oldest of them (reading on towards the latest).
    after: Option<Timestamp>,
    /// The messages around this one (a link to it followed): as many before it as after it, it among them.
    around: Option<Id>,
    limit: Option<i64>,
}

/// `GET /api/channels/{id}/messages?thread=&before=&after=&around=&limit=`: a page of a place's messages, oldest
/// first, its latest unless `before` asks for older ones (posted before a moment), `after` for the next ones after a
/// moment, or `around` for those around a message (a link to it followed, however far back): the conversation's
/// outside threads (not the replies in threads), or with `thread`, that thread's (its first message and its replies).
pub async fn list_messages(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
    Query(page): Query<Page>,
) -> ApiResult<Json<Vec<Message>>> {
    let id = id.id(polybius_protocol::Kind::Channel);
    accessible_channel(&state.db, id, &me).await?;
    let thread_root = match page.thread {
        Some(thread) => {
            let message = message_by_id(&state.db, thread).await?.filter(|m| m.channel_id == id);
            let message = message.ok_or_else(|| ApiError::NotFound("This thread does not exist.".into()))?;
            Some(message.thread_root.unwrap_or(message.id))
        }
        None => None,
    };
    let limit = page.limit.unwrap_or(50);
    let mut messages = if let Some(at) = page.around {
        let at = position_of(&state.db, at).await?.ok_or_else(|| ApiError::NotFound("This message does not exist.".into()))?;
        messages_around(&state.db, id, thread_root, at, limit).await?
    } else if let Some(after) = page.after {
        oldest_after(&state.db, id, thread_root, after, limit).await?
    } else {
        messages_before(&state.db, id, thread_root, page.before.unwrap_or(Timestamp::MAX), limit).await?
    };
    // (Each card says whether the one reading it may decide it.)
    crate::approvals::for_viewer(&state.db, &mut messages, &me).await?;
    Ok(Json(messages))
}

/// The messages of a place around the message posted at `at` (its place in the order: see `MessageAt`), oldest first:
/// up to half of `limit` before it, it (when it is there), and up to half after it, so that a page shows it in the
/// middle of what came before and after.
pub async fn messages_around(db: &Db, channel_id: Id, thread_root: Option<Id>, at: Timestamp, limit: i64) -> ApiResult<Vec<Message>> {
    let half = (limit.clamp(2, MAX_PAGE) / 2).max(1);
    let mut messages = newest_before(db, channel_id, thread_root, at.saturating_add(1), Some(half + 1)).await?;
    messages.extend(oldest_after(db, channel_id, thread_root, at, half).await?);
    Ok(messages)
}

/// The messages of a place posted after the moment `after`, oldest first: the first `limit` of them (never more than a
/// page holds), to read on from there towards the latest.
pub async fn oldest_after(db: &Db, channel_id: Id, thread_root: Option<Id>, after: Timestamp, limit: i64) -> ApiResult<Vec<Message>> {
    let limit = limit.clamp(1, MAX_PAGE);
    let mut messages = {
        let conn = db.conn().await;
        let here = in_place(thread_root);
        let sql = format!("SELECT {MESSAGE_COLUMNS} FROM messages m WHERE {here} AND m.created_at > ?3 ORDER BY m.created_at LIMIT ?4");
        let mut rows = conn.query(sql, (channel_id, key_of(thread_root), after, limit)).await?;
        let mut messages = Vec::new();
        while let Some(row) = rows.next().await? {
            messages.push(message_from(&row)?);
        }
        messages
    };
    complete(db, &mut messages).await?;
    Ok(messages)
}

/// `GET /api/messages/{id}`: a message, for who may read its conversation (a link to it followed: where it is, its
/// conversation and its thread, to show it there). A link to a request's card that is no longer there (moved from its
/// channel) or is someone else's copy opens the viewer's own copy, if they have one.
pub async fn get_message(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Named>,
) -> ApiResult<Json<Message>> {
    let id = id.id(Kind::Message);
    let gone = || ApiError::NotFound("This message does not exist, or is not in a conversation of yours.".into());
    let found = match message_by_id(&state.db, id).await? {
        Some(message) if accessible_channel(&state.db, message.channel_id, &me).await.is_ok() => Some(message),
        _ => None,
    };
    // (A card moved from its channel, or someone else's copy of a request: the viewer's own copy, if they have one.)
    let mut message = match found {
        Some(message) => message,
        None => {
            let copy = crate::approvals::own_copy(&state.db, id, &me).await?.ok_or_else(gone)?;
            let message = message_by_id(&state.db, copy).await?.ok_or_else(gone)?;
            accessible_channel(&state.db, message.channel_id, &me).await.map_err(|_| gone())?;
            message
        }
    };
    crate::approvals::for_viewer(&state.db, std::slice::from_mut(&mut message), &me).await?;
    Ok(Json(message))
}

/// The condition on `messages m` of a place, given as the conversation `?1` and the thread `?2` (`''` for none, see
/// `db::key_of`): the conversation outside threads, or the thread (its first message and its replies). Every reading
/// of a place's messages goes by it; it is said so that each kind of place is read through its index.
fn in_place(thread_root: Option<Id>) -> &'static str {
    match thread_root {
        None => "m.channel_id = ?1 AND ?2 = '' AND m.thread_root IS NULL",
        Some(_) => "m.channel_id = ?1 AND (m.id = ?2 OR m.thread_root = ?2)",
    }
}

/// A page of a place's messages (outside threads, or a thread: its first message and its replies) posted before the
/// moment `before`, oldest first. At most `limit` of them (and never more than a page holds).
pub async fn messages_before(
    db: &Db,
    channel_id: Id,
    thread_root: Option<Id>,
    before: Timestamp,
    limit: i64,
) -> ApiResult<Vec<Message>> {
    newest_before(db, channel_id, thread_root, before, Some(limit.clamp(1, MAX_PAGE))).await
}

/// A place's messages, oldest first: its newest `limit`, or with none, all of them (a thread read whole).
pub async fn messages_in(db: &Db, channel_id: Id, thread_root: Option<Id>, limit: Option<i64>) -> ApiResult<Vec<Message>> {
    newest_before(db, channel_id, thread_root, Timestamp::MAX, limit).await
}

/// A place's messages posted before the moment `before`, oldest first: the newest `limit` of them, or all.
async fn newest_before(
    db: &Db,
    channel_id: Id,
    thread_root: Option<Id>,
    before: Timestamp,
    limit: Option<i64>,
) -> ApiResult<Vec<Message>> {
    let mut messages = {
        let conn = db.conn().await;
        let here = in_place(thread_root);
        let all = format!("SELECT {MESSAGE_COLUMNS} FROM messages m WHERE {here} AND m.created_at < ?3 ORDER BY m.created_at DESC");
        let place = key_of(thread_root);
        let mut rows = match limit {
            Some(limit) => conn.query(format!("{all} LIMIT ?4"), (channel_id, place, before, limit)).await?,
            None => conn.query(all, (channel_id, place, before)).await?,
        };
        let mut messages = Vec::new();
        while let Some(row) = rows.next().await? {
            messages.push(message_from(&row)?);
        }
        messages
    };
    messages.reverse();
    complete(db, &mut messages).await?;
    Ok(messages)
}

/// The messages of a place (outside threads, or a thread) posted after the moment `after`, oldest first: the newest
/// `limit` of them (never more than a page holds).
pub async fn messages_after(
    db: &Db,
    channel_id: Id,
    thread_root: Option<Id>,
    after: Timestamp,
    limit: i64,
) -> ApiResult<Vec<Message>> {
    let limit = limit.clamp(1, MAX_PAGE);
    let mut messages = {
        let conn = db.conn().await;
        let here = in_place(thread_root);
        let sql =
            format!("SELECT {MESSAGE_COLUMNS} FROM messages m WHERE {here} AND m.created_at > ?3 ORDER BY m.created_at DESC LIMIT ?4");
        let mut rows = conn.query(sql, (channel_id, key_of(thread_root), after, limit)).await?;
        let mut messages = Vec::new();
        while let Some(row) = rows.next().await? {
            messages.push(message_from(&row)?);
        }
        messages
    };
    messages.reverse();
    complete(db, &mut messages).await?;
    Ok(messages)
}

/// The messages of a place posted up to the moment `up_to` that were edited after the time `since`, oldest first (a
/// page at most).
pub async fn edited_after(db: &Db, channel_id: Id, thread_root: Option<Id>, up_to: Timestamp, since: i64) -> ApiResult<Vec<Message>> {
    let mut messages = {
        let conn = db.conn().await;
        let here = in_place(thread_root);
        let sql = format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages m
             WHERE {here} AND m.created_at <= ?3 AND m.edited_at > ?4 ORDER BY m.created_at LIMIT ?5"
        );
        let mut rows = conn.query(sql, (channel_id, key_of(thread_root), up_to, since, MAX_PAGE)).await?;
        let mut messages = Vec::new();
        while let Some(row) = rows.next().await? {
            messages.push(message_from(&row)?);
        }
        messages
    };
    complete(db, &mut messages).await?;
    Ok(messages)
}

/// Who wrote each message of a place posted after the moment `after`, oldest first: its id, its author, when, and
/// whether it is a commit notice (Polybius's words, posted as from its commits' author).
pub async fn senders_after(
    db: &Db,
    channel_id: Id,
    thread_root: Option<Id>,
    after: Timestamp,
) -> ApiResult<Vec<(Id, Id, i64, bool)>> {
    let conn = db.conn().await;
    let here = in_place(thread_root);
    let sql = format!(
        "SELECT m.id, m.author_id, m.created_at, m.push IS NOT NULL FROM messages m
         WHERE {here} AND m.created_at > ?3 ORDER BY m.created_at"
    );
    let mut rows = conn.query(sql, (channel_id, key_of(thread_root), after)).await?;
    let mut senders = Vec::new();
    while let Some(row) = rows.next().await? {
        senders.push((row.id(0)?, row.id(1)?, row.get(2)?, row.get::<i64>(3)? != 0));
    }
    Ok(senders)
}

/// `POST /api/channels/{id}/messages`: posts a message, or a reply in a thread.
pub async fn post_message(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
    headers: axum::http::HeaderMap,
    Json(form): Json<NewMessage>,
) -> ApiResult<(StatusCode, Json<Message>)> {
    let id = id.id(polybius_protocol::Kind::Channel);
    // The device it is sent from, as the page names it.
    let key = headers.get(polybius_protocol::DEVICE_HEADER).and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
    // Its sending key, if the page gave one: the same message sent again is not posted twice.
    let send_key = headers.get(polybius_protocol::SEND_KEY_HEADER).and_then(|v| v.to_str().ok()).map(str::to_owned);
    if let Some(send_key) = &send_key
        && !valid_send_key(send_key)
    {
        return Err(ApiError::BadRequest("This message's sending key is not one.".into()));
    }
    to_completion(async move {
        let sent_from = crate::devices::sent_from(&state.accounts, me.id, &key).await;
        let Sent { message, channel, again } = post_keyed(&state, id, &me, form, sent_from, send_key).await?;
        // (Sent already: the message it was, as it is now, told to no one again.)
        if again {
            return Ok((StatusCode::OK, Json(message)));
        }
        crate::agents::consider(&state, &channel, &message, &me);
        Ok((StatusCode::CREATED, Json(message)))
    })
    .await
}

/// Whether a sending key is one (`SEND_KEY_HEADER`).
fn valid_send_key(key: &str) -> bool {
    (1..=64).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The message `author` sent with the sending key `key`, if any.
async fn sent_with(db: &Db, author: Id, key: &str) -> ApiResult<Option<Message>> {
    let id: Option<Id> = {
        let conn = db.conn().await;
        let mut rows = conn.query("SELECT id FROM messages WHERE author_id = ?1 AND send_key = ?2", (author, key)).await?;
        match rows.next().await? {
            Some(row) => Some(row.id(0)?),
            None => None,
        }
    };
    match id {
        Some(id) => message_by_id(db, id).await,
        None => Ok(None),
    }
}

/// A message posted with a sending key, or found already sent with it (`again`).
struct Sent {
    message: Message,
    channel: Channel,
    again: bool,
}

/// As `post_as_from`, keeping its sending key with it, so that it is never posted twice (`SEND_KEY_HEADER`): sent
/// again with the same key, the message it was (as it is now) comes back, posted and told to no one again.
async fn post_keyed(
    state: &AppState,
    id: Id,
    me: &User,
    form: NewMessage,
    sent_from: Option<SentFrom>,
    send_key: Option<String>,
) -> ApiResult<Sent> {
    let again = async |key: &str| -> ApiResult<Option<Sent>> {
        let Some(message) = sent_with(&state.db, me.id, key).await? else { return Ok(None) };
        let channel = accessible_channel(&state.db, message.channel_id, me).await?;
        Ok(Some(Sent { message, channel, again: true }))
    };
    if let Some(key) = &send_key
        && let Some(sent) = again(key).await?
    {
        return Ok(sent);
    }
    // The key is written with the message, in one statement, which the database holds unique per author: the same
    // message sent twice at once is posted once, and the other finds it (a restart can come between nothing).
    match post_as_from(state, id, me, form, sent_from, send_key.as_deref()).await {
        Ok((message, channel)) => Ok(Sent { message, channel, again: false }),
        Err(e) => match &send_key {
            Some(key) => again(key).await?.ok_or(e),
            None => Err(e),
        },
    }
}

/// Posts a message as `me` (a person, or an agent) in the conversation `id`, and tells everyone concerned.
#[cfg(test)]
pub async fn post_as(state: &AppState, id: Id, me: &User, form: NewMessage) -> ApiResult<(Message, Channel)> {
    post_as_from(state, id, me, form, None, None).await
}

/// As `post_as`, sent from the device `sent_from`.
async fn post_as_from(
    state: &AppState,
    id: Id,
    me: &User,
    form: NewMessage,
    sent_from: Option<SentFrom>,
    send_key: Option<&str>,
) -> ApiResult<(Message, Channel)> {
    let anchor = match &form.anchor {
        Some(new) => {
            // What costs nothing is checked before the repository is read.
            clean_form(&form)?;
            // The line it comments on is read from the repository first, while nothing is held.
            Some(crate::comments::resolve(state, id, me, form.thread_root, new).await?)
        }
        None => None,
    };
    post_anchored_from(state, id, me, form, anchor, sent_from, None, send_key).await
}

/// A message's attachments (each once, at most 20) and its text (none, if it is only its attachments).
fn clean_form(form: &NewMessage) -> ApiResult<(Vec<Id>, String)> {
    let mut attachments = form.attachments.clone();
    crate::ids::each_once(&mut attachments);
    if attachments.len() > 20 {
        return Err(ApiError::BadRequest("A message carries at most 20 attachments.".into()));
    }
    // A message may be only its attachments (a voice message, a picture).
    let body = if attachments.is_empty() || !form.body.trim().is_empty() { clean_body(&form.body)? } else { String::new() };
    Ok((attachments, body))
}

/// A message's text with only the marks of its own files, each once (`marks`): the files about to be sent with it, `attachments`, which are `uploader`'s own and unsent.
async fn place_files(db: &Db, uploader: Id, attachments: &[Id], body: String) -> ApiResult<String> {
    if !polybius_protocol::marks::has_marks(&body) {
        return Ok(body);
    }
    let files = crate::files::unsent_of(db, uploader, attachments).await?;
    kept_marks(&body, &files, attachments.is_empty())
}

/// A text with only the marks of `files` (a voice message's too: it sits where it was recorded), each once; empty, it is
/// refused when the message would carry nothing else (`bare`).
fn kept_marks(body: &str, files: &[Attachment], bare: bool) -> ApiResult<String> {
    let placeable = |id: Id| files.iter().any(|a| a.id == id);
    let kept = polybius_protocol::marks::clean(body, placeable);
    let kept = kept.trim_end();
    if kept.trim().is_empty() {
        if bare {
            return Err(ApiError::BadRequest("A message cannot be empty.".into()));
        }
        return Ok(String::new());
    }
    Ok(kept.to_owned())
}

/// Posts a message, commenting on the line `anchor` of a pull request's changes if given (in its thread).
pub async fn post_anchored(
    state: &AppState,
    id: Id,
    me: &User,
    form: NewMessage,
    anchor: Option<LineAnchor>,
) -> ApiResult<(Message, Channel)> {
    post_anchored_from(state, id, me, form, anchor, None, None, None).await
}

/// Posts a message in the conversation `id` in the name of `person`, written by the agent `via.agent_id` at their
/// request: theirs (their name, in a place they may write, their notifications), shown as written through the agent.
/// Their read mark and their draft there stay as they are: they did not write it then, and see it arrive. Whether
/// they let the agents write for them, and whether the agent works for them, is the caller's to check.
pub async fn post_via(state: &AppState, id: Id, person: &User, form: NewMessage, via: Via) -> ApiResult<(Message, Channel)> {
    if person.is_agent {
        return Err(ApiError::Forbidden("An agent writes only in a person's name.".into()));
    }
    if !form.attachments.is_empty() || form.anchor.is_some() {
        return Err(ApiError::BadRequest("A message in someone's name holds only words.".into()));
    }
    post_anchored_from(state, id, person, form, None, None, Some(via), None).await
}

/// As `post_anchored`, sent from the device `sent_from` (kept with the message), or written in `me`'s name by an
/// agent (`via`).
#[allow(clippy::too_many_arguments)]
async fn post_anchored_from(
    state: &AppState,
    id: Id,
    me: &User,
    form: NewMessage,
    anchor: Option<LineAnchor>,
    sent_from: Option<SentFrom>,
    via: Option<Via>,
    send_key: Option<&str>,
) -> ApiResult<(Message, Channel)> {
    let (attachments, body) = clean_form(&form)?;
    let elsewhere = || ApiError::BadRequest("A line is commented on in its pull request's thread.".into());
    if anchor.is_some() && form.thread_root.is_none() {
        return Err(elsewhere());
    }
    // From here to the insert, nothing else changes: the thread checked below cannot be deleted meanwhile.
    let _gate = state.writes.lock().await;
    let channel = accessible_channel(&state.db, id, me).await?;
    // A reply to a reply goes into the same thread.
    let thread_root = match form.thread_root {
        Some(root_id) => {
            let root = message_by_id(&state.db, root_id)
                .await?
                .filter(|m| m.channel_id == id)
                .ok_or_else(|| ApiError::NotFound("This thread does not exist.".into()))?;
            let root = match root.thread_root {
                Some(first) => message_by_id(&state.db, first).await?.ok_or(ApiError::Internal)?,
                None => root,
            };
            // A comment on a line goes only into the thread of the pull request it comments on.
            if let Some(anchor) = &anchor
                && root.pull.as_ref().is_none_or(|pull| pull.id != anchor.pull_id)
            {
                return Err(elsewhere());
            }
            Some(root.id)
        }
        None => None,
    };
    crate::files::check_unsent(&state.db, me.id, &attachments).await?;
    let body = place_files(&state.db, me.id, &attachments, body).await?;
    // (Its mentions kept by id: see `mentions`.)
    let body = crate::mentions::keep(state, &body).await;
    let message_id = {
        let conn = state.db.conn().await;
        let sent_from = sent_from.and_then(|d| serde_json::to_string(&d).ok());
        let row = NewRow { thread_root, sent_from, via, send_key, ..NewRow::new(id, me.id, &body) };
        insert_message(&conn, row).await?
    };
    let linked = match &anchor {
        Some(anchor) => crate::comments::record(&state.db, message_id, anchor).await,
        None => Ok(()),
    };
    let linked = match linked {
        Ok(()) => crate::files::link(&state.db, message_id, me.id, &attachments).await,
        Err(e) => Err(e),
    };
    if let Err(e) = linked {
        // Taken back whole: the message goes even if its anchor cannot be forgotten.
        if let Err(problem) = crate::comments::forget(&state.db, &[message_id]).await {
            tracing::error!("Could not forget the anchor of message {message_id}: {problem}");
        }
        state.db.conn().await.execute("DELETE FROM messages WHERE id = ?1", [message_id]).await?;
        return Err(e);
    }
    let message = message_by_id(&state.db, message_id).await?.ok_or(ApiError::Internal)?;
    let root = match thread_root {
        Some(root_id) => message_by_id(&state.db, root_id).await?,
        None => None,
    };
    state.live.send(audience(&channel), Event::MessagePosted { message: message.clone(), root });
    // Its writer has read the place up to it (an agent, only if it had read what came before: see `reads::wrote`), and
    // the draft it was written in is gone, for everyone: it is this message now. (Not so for a message an agent wrote
    // in their name: they did not read or write there then.)
    if via.is_none() {
        crate::reads::wrote(state, me, &channel, thread_root, message.at()).await;
        crate::drafts::posted(state, me.id, id, &[form.thread_root, thread_root], message.id).await;
    }
    // An agent writing in a place answered there again: the error bar its work left there goes (see `faults`).
    if me.is_agent {
        crate::faults::clear(state, &channel, thread_root, Some(me.id));
    }
    crate::push::notify(state, &channel, &message, me);
    Ok((message, channel))
}

/// Says something of Polybius's own in a conversation, about the agent `about` (its work stopped, failed or was cut
/// short, where its changes went): a notice, shown as Polybius's and read by the agents as Polybius's, never as the
/// agent's words. Its words are kept, for each reader to see it in their language, with its English as its body. It
/// goes into the thread `thread_root` if given (outside threads if that thread is gone). Its members are notified as
/// of any message, as from Polybius; nobody's read mark moves, and no agent answers it.
pub async fn post_notice(
    state: &AppState,
    channel_id: Id,
    about: &User,
    thread_root: Option<Id>,
    notice: &Notice,
) -> ApiResult<Message> {
    notice_in(state, channel_id, about, thread_root, notice, true).await
}

/// `post_notice`, notifying nobody: for a word whoever it concerns is waiting for there (an agent waiting for a place).
pub async fn post_quiet_notice(
    state: &AppState,
    channel_id: Id,
    about: &User,
    thread_root: Option<Id>,
    notice: &Notice,
) -> ApiResult<Message> {
    notice_in(state, channel_id, about, thread_root, notice, false).await
}

/// `post_notice` and `post_quiet_notice`: the notice, and its members notified if `notify`.
async fn notice_in(
    state: &AppState,
    channel_id: Id,
    about: &User,
    thread_root: Option<Id>,
    notice: &Notice,
    notify: bool,
) -> ApiResult<Message> {
    let body: String = notice.english().trim().chars().take(MAX_BODY).collect();
    let record = notice_record(notice);
    let (channel, message_id, thread_root) = {
        // From here to the insert, nothing else changes: the thread checked below cannot be deleted meanwhile.
        let _gate = state.writes.lock().await;
        let channel = accessible_channel(&state.db, channel_id, about).await?;
        let thread_root = match thread_root {
            Some(root) => match message_by_id(&state.db, root).await?.filter(|m| m.channel_id == channel_id) {
                Some(m) => Some(m.thread_root.unwrap_or(m.id)),
                None => None,
            },
            None => None,
        };
        let conn = state.db.conn().await;
        let row = NewRow { thread_root, push: Some(&record), ..NewRow::new(channel.id, about.id, &body) };
        let message_id = insert_message(&conn, row).await?;
        (channel, message_id, thread_root)
    };
    let message = message_by_id(&state.db, message_id).await?.ok_or(ApiError::Internal)?;
    let root = match thread_root {
        Some(root_id) => message_by_id(&state.db, root_id).await?,
        None => None,
    };
    state.live.send(audience(&channel), Event::MessagePosted { message: message.clone(), root });
    if notify {
        let polybius = User { display_name: "Polybius".to_owned(), ..about.clone() };
        crate::push::notify(state, &channel, &message, &polybius);
    }
    Ok(message)
}

/// Says something of Polybius's own in a channel about a change no agent's work is behind (its notes following other
/// channels' new slugs, see `slugs`): a notice shown as Polybius's, as `post_notice`'s are, its words kept for each
/// reader's language, standing as from `about` (who the change is for, else the channel's creator: someone always).
/// Takes the workspace's writes while it writes it (so never call it with them held). Nobody is notified of it, and no
/// agent answers it.
pub async fn post_own_notice(state: &AppState, channel: &Channel, about: Id, notice: &Notice) -> ApiResult<Message> {
    let body: String = notice.english().trim().chars().take(MAX_BODY).collect();
    let record = notice_record(notice);
    let message_id = {
        let _gate = state.writes.lock().await;
        let conn = state.db.conn().await;
        insert_message(&conn, NewRow { push: Some(&record), ..NewRow::new(channel.id, about, &body) })
            .await?
    };
    announce(state, channel, message_id).await
}

/// Says a push in its channel, as whoever pushed: the conversation's members see it among the messages. Neither the
/// agents nor notifications answer it (a commit's message mentioning someone is not said to them).
pub async fn post_push(state: &AppState, channel_id: Id, me: &User, body: &str, push: &Push) -> ApiResult<Message> {
    let channel = accessible_channel(&state.db, channel_id, me).await?;
    let message_id = insert_record(&state.db, channel.id, me.id, body, Some(push)).await?;
    announce(state, &channel, message_id).await
}

/// Writes a record in a conversation (a push, a pull request's card), not yet told to anyone: what the record is
/// attached to may still need writing (`announce` tells it).
pub async fn insert_record(db: &Db, channel_id: Id, author_id: Id, body: &str, push: Option<&Push>) -> ApiResult<Id> {
    let json = push.map(serde_json::to_string).transpose().map_err(|_| ApiError::Internal)?;
    let body: String = body.chars().take(MAX_BODY).collect();
    let conn = db.conn().await;
    let row = NewRow { push: json.as_deref(), ..NewRow::new(channel_id, author_id, &body) };
    Ok(insert_message(&conn, row).await?)
}

/// Tells the conversation's members about a message just written.
pub async fn announce(state: &AppState, channel: &Channel, message_id: Id) -> ApiResult<Message> {
    let message = message_by_id(&state.db, message_id).await?.ok_or(ApiError::Internal)?;
    state.live.send(audience(channel), Event::MessagePosted { message: message.clone(), root: None });
    Ok(message)
}

/// Tells the conversation's members that a message changed (a pull request's card, as its pull request changes).
pub async fn retell(state: &AppState, message_id: Id) -> ApiResult<()> {
    if let Some(message) = message_by_id(&state.db, message_id).await?
        && let Some(channel) = channel_by_id(&state.db, message.channel_id).await?
    {
        state.live.send(audience(&channel), Event::MessageEdited(message));
    }
    Ok(())
}

/// What a message carries besides its row: its attachments, the pull request it is the card of, the line of a pull
/// request's changes it comments on, and the agent's request it is the card of.
async fn complete(db: &Db, messages: &mut [Message]) -> ApiResult<()> {
    crate::mentions::show(db, messages).await;
    crate::files::attach(db, messages).await?;
    crate::pulls::attach(db, messages).await?;
    crate::comments::attach(db, messages).await?;
    crate::approvals::attach(db, messages).await
}

/// `PATCH /api/messages/{id}`: its author edits a message, and may add files they uploaded to it (a voice recording
/// added to a note), and take files off it (deleted for good); a message is never left with no text and no file.
pub async fn edit_message(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Named>,
    Json(form): Json<EditMessage>,
) -> ApiResult<Json<Message>> {
    let id = id.id(Kind::Message);
    to_completion(async move {
        let (message, channel) = accessible_message(&state.db, id, &me).await?;
        if message.author_id != me.id {
            return Err(ApiError::Forbidden("Only its author can edit a message.".into()));
        }
        crate::approvals::unedited_while_waiting(&message)?;
        if message.push.is_some() {
            return Err(ApiError::BadRequest("A push cannot be edited.".into()));
        }
        if message.speaks_for_polybius() && message.permission.is_some() {
            return Err(ApiError::BadRequest("A card of Polybius's cannot be edited.".into()));
        }
        if message.speaks_for_polybius() {
            return Err(ApiError::BadRequest("A notice of Polybius's cannot be edited.".into()));
        }
        if message.pull.is_some() {
            return Err(ApiError::BadRequest("A pull request is edited in the repository, not here.".into()));
        }
        // The files taken off: each once, and each this message's own.
        let mut removed = form.remove.clone();
        crate::ids::each_once(&mut removed);
        let not_its_own = || ApiError::BadRequest("A file to take off is not one of this message's.".into());
        if !removed.iter().all(|r| message.attachments.iter().any(|a| a.id == *r)) {
            return Err(not_its_own());
        }
        // The files added: each once, the author's own and not sent yet, and never more than a message carries.
        let mut added = form.attachments.clone();
        crate::ids::each_once(&mut added);
        added.retain(|a| !message.attachments.iter().any(|kept| kept.id == *a));
        if message.attachments.len() - removed.len() + added.len() > 20 {
            return Err(ApiError::BadRequest("A message carries at most 20 attachments.".into()));
        }
        crate::files::check_unsent(&state.db, me.id, &added).await?;
        let mut files: Vec<Attachment> = message.attachments.iter().filter(|a| !removed.contains(&a.id)).cloned().collect();
        files.extend(crate::files::unsent_of(&state.db, me.id, &added).await?);
        // Its other files stay with it: their marks are kept where the edit leaves them (a file whose mark goes shows
        // after the text; the marks of those taken off go), and with files, the text may go. Without text or files, it
        // would be empty: its author deletes it instead.
        let bare = files.is_empty();
        if bare && !removed.is_empty() && polybius_protocol::marks::clean(&form.body, |_| false).trim().is_empty() {
            return Err(ApiError::BadRequest(
                "Without its text and its files, the message would be empty: delete it instead.".into(),
            ));
        }
        let body = if bare || !form.body.trim().is_empty() { clean_body(&form.body)? } else { String::new() };
        let body = kept_marks(&body, &files, bare)?;
        // The text it had and the edit are kept (see `message_edits`), with the new text, the files added and those
        // taken off, as one change, read and written under the gate so no other edit comes between. An edit that
        // changes nothing is none.
        let kept = crate::mentions::keep(&state, &body).await;
        let (before, changed) = {
            let _gate = state.writes.lock().await;
            let gone = || ApiError::NotFound("This message does not exist.".into());
            let current = message_by_id(&state.db, id).await?.ok_or_else(gone)?;
            if current.body == body && added.is_empty() && removed.is_empty() {
                return Ok(Json(current));
            }
            // (A file taken off by another edit meanwhile.)
            if !removed.iter().all(|r| current.attachments.iter().any(|a| a.id == *r)) {
                return Err(not_its_own());
            }
            let at = now();
            let conn = state.db.conn().await;
            conn.execute("BEGIN", ()).await?;
            let files = !added.is_empty() || !removed.is_empty();
            let done = async {
                // (Only files added or taken off: the text's history begins all the same, if it had not, so it still says
                // it was posted so.)
                let changed = crate::message_edits::edit(&conn, id, &kept, at, files).await?;
                for file in &added {
                    let taken = conn
                        .execute(
                            "UPDATE attachments SET message_id = ?1 WHERE id = ?2 AND uploader_id = ?3 AND message_id IS NULL",
                            (id, *file, me.id),
                        )
                        .await?;
                    if taken == 0 {
                        return Ok(Err(ApiError::BadRequest("An attachment was already sent, or is not yours.".into())));
                    }
                }
                if !crate::files::take_off(&conn, id, &removed).await? {
                    return Ok(Err(not_its_own()));
                }
                Ok::<Result<bool, ApiError>, turso::Error>(Ok(changed))
            }
            .await;
            match done {
                // (The text as kept is the same, typed otherwise, and no file changed: nothing did.)
                Ok(Ok(false)) if !files => {
                    let _ = conn.execute("ROLLBACK", ()).await;
                    return Ok(Json(current));
                }
                Ok(Ok(changed)) => {
                    conn.execute("COMMIT", ()).await?;
                    (current.body, changed)
                }
                // (A file sent with another message meanwhile, or taken off.)
                Ok(Err(refused)) => {
                    let _ = conn.execute("ROLLBACK", ()).await;
                    return Err(refused);
                }
                Err(e) => {
                    let _ = conn.execute("ROLLBACK", ()).await;
                    return Err(e.into());
                }
            }
        };
        // The files taken off go from the disk once the change is in.
        crate::files::remove_stored(&state.layout.files(), &removed).await;
        let message = message_by_id(&state.db, id).await?.ok_or(ApiError::Internal)?;
        state.live.send(audience(&channel), Event::MessageEdited(message.clone()));
        // An edit that newly mentions the agent asks it, as a new message would; an edit of a message addressed to it
        // that it had read is told to it (once for edits close together). Files added or taken off alone change
        // neither, nor does a text typed otherwise that is kept the same.
        if changed {
            crate::agents::consider_edit(&state, &channel, &before, &message, &me);
            crate::message_edits::notice::edited(&state, &channel, &message, &before, &me);
        }
        Ok(Json(message))
    })
    .await
}

/// `DELETE /api/messages/{id}`: its author, the channel's leads or the workspace's heads delete a message (what Polybius
/// says, only those who moderate where it is; a card still waiting is withdrawn); deleting a thread's first message
/// deletes its replies too.
pub async fn delete_message(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Named>,
) -> ApiResult<StatusCode> {
    let id = id.id(Kind::Message);
    to_completion(async move { delete_as(&state, &me, id, false).await.map(|_| StatusCode::NO_CONTENT) }).await
}

/// What deleting a message did (see `delete_as`).
pub(crate) enum Deleted {
    /// It is gone, with the thread it began.
    Message,
    /// It was the card of a request still waiting, which is withdrawn; `stays`: someone replied to this copy in its
    /// thread, so it stays, saying so.
    Withdrawn { stays: bool },
}

/// `delete_message`, by `me`. With `spare_replies`, a message others replied to in its thread is refused rather than
/// deleted with their replies (an agent's `delete`), as read under the gate: a card that waited, decided meanwhile, is
/// never deleted with them.
pub(crate) async fn delete_as(state: &AppState, me: &User, id: Id, spare_replies: bool) -> ApiResult<Deleted> {
    // A card is a message: one still waiting, deleted, withdraws its request, and its copies go but those replied to
    // (see `approvals::withdraw`, which takes what deciding takes before this gate). Settled meanwhile, it is deleted
    // below as any message (Polybius's own, still only by those who moderate where it is).
    {
        let (message, channel) = accessible_message(&state.db, id, me).await?;
        if message.waits() {
            let moderates = may_delete(&message, &channel, me)?;
            polybius_own(&message, moderates)?;
            // (Settled meanwhile, by someone deleting another copy: this one perhaps gone with it already, its
            // request then not found by it.)
            match crate::approvals::withdraw(state, me, id).await {
                Ok(true) => return Ok(Deleted::Withdrawn { stays: message_by_id(&state.db, id).await?.is_some() }),
                Ok(false) | Err(ApiError::NotFound(_)) => {}
                Err(e) => return Err(e),
            }
            if message_by_id(&state.db, id).await?.is_none() {
                return Ok(Deleted::Message);
            }
        }
    }
    let _gate = state.writes.lock().await;
    let (message, channel) = accessible_message(&state.db, id, me).await?;
    let moderates = may_delete(&message, &channel, me)?;
    polybius_own(&message, moderates)?;
    // A push is the channel's record of what happened to its code: only its leads, or a head, remove it.
    if message.push.is_some() && !moderates {
        return Err(ApiError::Forbidden(
            "Only the channel's leads and the workspace's heads can delete a push from the conversation.".into(),
        ));
    }
    // A pull request's card holds its discussion: it is closed, not deleted.
    if message.pull.is_some() {
        return Err(ApiError::BadRequest("A pull request is closed in the repository, not deleted.".into()));
    }
    if spare_replies {
        let others = {
            let conn = state.db.conn().await;
            let mut rows = conn
                .query("SELECT COUNT(*) FROM messages WHERE thread_root = ?1 AND author_id != ?2", (id, me.id))
                .await?;
            match rows.next().await? {
                Some(row) => row.get::<i64>(0)?,
                None => 0,
            }
        };
        if others > 0 {
            return Err(ApiError::Conflict(
                words("Others replied in its thread ({count}): deleting it would delete their replies too. Edit it instead.")
                    .with("count", others),
            ));
        }
    }
    crate::approvals::kept_while_waiting_in(&state.db, id).await?;
    remove_message(&state.db, &state.layout.files(), id).await?;
    let root = match message.thread_root {
        Some(root_id) => message_by_id(&state.db, root_id).await?,
        None => None,
    };
    state.live.send(audience(&channel), Event::MessageDeleted { channel_id: channel.id, id, root });
    Ok(Deleted::Message)
}

/// Refuses to delete what Polybius says (`Message::speaks_for_polybius`: a card of commits held, a notice, an update's
/// notice) to whoever does not moderate where it is, its agent included, whether it still waits or not: it is the
/// heads' (and a channel's leads').
fn polybius_own(message: &Message, moderates: bool) -> ApiResult<()> {
    if !message.speaks_for_polybius() || moderates {
        return Ok(());
    }
    if message.permission.is_some() {
        return Err(ApiError::Forbidden("Only the workspace's heads can delete a card of Polybius's.".into()));
    }
    Err(ApiError::Forbidden("Only the channel's leads and the workspace's heads can delete a notice of Polybius's.".into()))
}

/// Whether `me` may delete `message` (in `channel`): its author, the channel's leads and the workspace's heads. Answers
/// whether `me` moderates there (more is theirs to delete: a push).
fn may_delete(message: &Message, channel: &Channel, me: &User) -> ApiResult<bool> {
    let moderates = access::may(&Standing::of(me), Act::Moderate, Some(channel));
    if message.author_id != me.id && !moderates {
        return Err(ApiError::Forbidden(
            "Only its author, the channel's leads and the workspace's heads can delete a message.".into(),
        ));
    }
    Ok(moderates)
}

/// Removes the message `id` from the database `db` (the files of `files` holding its attachments), with the replies of
/// the thread it begins: their attachments, line comments, histories, and the cards of requests they were (a settled
/// request's record stays once its last card goes), then the messages themselves. Tells no one: the caller does (see
/// `delete_message`). Answers the messages removed.
pub(crate) async fn remove_message(db: &Db, files: &std::path::Path, id: Id) -> ApiResult<Vec<Id>> {
    let (doomed, stored) = take_off_message(db, id).await?;
    crate::files::remove_stored(files, &stored).await;
    Ok(doomed)
}

/// `remove_message`, in the database only: answers the messages removed and the attachments whose files are left for
/// the caller to delete once the change is in (see `files::remove_stored`), so a caller inside a transaction keeps
/// them if it is rolled back.
pub(crate) async fn take_off_message(db: &Db, id: Id) -> ApiResult<(Vec<Id>, Vec<Id>)> {
    let mut doomed = vec![id];
    {
        let conn = db.conn().await;
        let mut rows = conn.query("SELECT id FROM messages WHERE thread_root = ?1", [id]).await?;
        while let Some(row) = rows.next().await? {
            doomed.push(row.id(0)?);
        }
    }
    let stored = crate::files::take_off_of(db, &doomed).await?;
    crate::comments::forget(db, &doomed).await?;
    crate::message_edits::forget(db, &doomed).await?;
    let placeholders = vec!["?"; doomed.len()].join(", ");
    {
        let conn = db.conn().await;
        // (A request's cards among them go as `approvals::cards_going` says: a settled request keeps its record.)
        for statement in crate::approvals::cards_going(&placeholders) {
            conn.execute(statement, turso::params_from_iter([doomed.as_slice(), doomed.as_slice()].concat())).await?;
        }
        conn.execute("DELETE FROM messages WHERE thread_root = ?1", [id]).await?;
        conn.execute("DELETE FROM messages WHERE id = ?1", [id]).await?;
    }
    Ok((doomed, stored))
}

/// The messages `ids` that are still there, oldest first.
pub async fn messages_by_ids(db: &Db, ids: &[Id]) -> ApiResult<Vec<Message>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = vec!["?"; ids.len()].join(", ");
    let mut messages = {
        let conn = db.conn().await;
        let mut rows = conn
            .query(
                format!("SELECT {MESSAGE_COLUMNS} FROM messages m WHERE m.id IN ({placeholders}) ORDER BY m.created_at"),
                turso::params_from_iter(ids.iter().copied()),
            )
            .await?;
        let mut messages = Vec::new();
        while let Some(row) = rows.next().await? {
            messages.push(message_from(&row)?);
        }
        messages
    };
    complete(db, &mut messages).await?;
    Ok(messages)
}

/// The messages of the conversations `channels` holding every one of `words` (in their text, or a voice message's
/// transcript; letters' case aside), posted before the moment `before` (a message's position, see `position_of`; none:
/// any): their ids, newest first, `limit` at most.
pub async fn search_ids(
    state: &AppState,
    channels: &[Id],
    words: &[String],
    before: Option<Timestamp>,
    limit: i64,
) -> ApiResult<Vec<Id>> {
    if channels.is_empty() || words.is_empty() {
        return Ok(Vec::new());
    }
    let db = &state.db;
    let mut params: Vec<turso::Value> = channels.iter().map(|id| turso::Value::from(*id)).collect();
    let places: Vec<String> = (1..=channels.len()).map(|n| format!("?{n}")).collect();
    let places = places.join(", ");
    let mut found = String::new();
    // (A party's handle also finds the messages that mention it: they keep its id, see `mentions`.)
    for (word, reference) in crate::mentions::searched(state, words).await {
        params.push(turso::Value::Text(word.to_lowercase()));
        let n = params.len();
        let mentioned = match reference {
            Some(reference) => {
                params.push(turso::Value::Text(reference));
                format!(" OR instr(m.body, ?{}) > 0", params.len())
            }
            None => String::new(),
        };
        found.push_str(&format!(
            " AND (instr(lower(m.body), ?{n}) > 0{mentioned} OR EXISTS (SELECT 1 FROM attachments a WHERE \
             a.message_id = m.id AND instr(lower(coalesce(a.transcript, '')), ?{n}) > 0))"
        ));
    }
    params.push(turso::Value::Integer(before.unwrap_or(Timestamp::MAX)));
    let before_at = params.len();
    params.push(turso::Value::Integer(limit.clamp(1, MAX_PAGE)));
    let limit_at = params.len();
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            format!(
                "SELECT m.id FROM messages m WHERE m.channel_id IN ({places}){found} AND m.created_at < ?{before_at}
                 ORDER BY m.created_at DESC LIMIT ?{limit_at}"
            ),
            turso::params_from_iter(params),
        )
        .await?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next().await? {
        ids.push(row.id(0)?);
    }
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{c, u};

    #[test]
    fn display_names_hold_letters_digits_spaces_and_three_marks() {
        for (given, kept) in [
            ("Website redesign", "Website redesign"),
            ("  design  ", "design"),
            ("v1.2_notes-draft", "v1.2_notes-draft"),
            ("Café 2", "Café 2"),
            ("日本 チーム", "日本 チーム"),
            ("a", "a"),
            ("7", "7"),
            ("a  b", "a b"),
            ("\tWeb \t  site\n", "Web site"),
            ("tab\there", "tab here"),
            ("line\nbreak", "line break"),
        ] {
            assert_eq!(clean_channel_name(given).unwrap(), kept, "{given}");
        }
        assert_eq!(clean_channel_name(&"é".repeat(64)).unwrap().chars().count(), 64);
        for refused in [
            "",
            "   ",
            "-design",
            "design.",
            "_x_",
            ". .",
            "a/b",
            "a#b",
            "hey!",
            "emoji 🙂",
            &"a".repeat(65),
        ] {
            assert!(clean_channel_name(refused).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn slugs_are_made_from_display_names() {
        assert_eq!(slug_of("Website redesign"), "website-redesign");
        assert_eq!(slug_of("v1.2_notes - draft"), "v1-2-notes-draft");
        assert_eq!(slug_of("Café"), "café");
        assert_eq!(slug_of("General"), "general");
        assert_eq!(slug_of("--"), "channel");
    }

    #[tokio::test]
    async fn a_channels_slug_follows_its_name_and_everything_follows_its_slug() {
        let (state, data, users) = crate::deploy::tests::people("channel-slug").await;
        let ada = &users[0];
        let first = make_channel(&state, ada, "  Fixture alpha ", "", None, Vec::new()).await.unwrap();
        assert_eq!((first.name.as_str(), first.display_name.as_str()), ("fixture-alpha", "Fixture alpha"));
        // Another channel called the same gets a slug of its own.
        let second = make_channel(&state, ada, "fixture Alpha", "", None, Vec::new()).await.unwrap();
        assert_eq!(second.name, "fixture-alpha-2");
        // The first has a data folder with a file in it; the second links to its documents, in a message, in its notes,
        // and in an agent's memory.
        let kept = crate::channel_data::ready(&state.layout, &first).unwrap().join("run.log");
        std::fs::write(&kept, "kept").unwrap();
        // (An address at another site is not one of the app's: it stays.)
        let origin = &state.public_origin;
        let body = format!(
            "Read [[#fixture-alpha/Base.md]] and {origin}/?c=fixture-alpha&file=Plan.md, not [[#fixture-alpha-2/Base.md]] \
             nor https://x.example/?c=fixture-alpha"
        );
        let form = NewMessage { body, thread_root: None, attachments: Vec::new(), anchor: None };
        let (linking, _) = post_as(&state, second.id, ada, form).await.unwrap();
        let repo = state.git.path_of(second.id);
        let tip = state.git.run(&repo, &["rev-parse", "refs/heads/dev"], None, 100).await.unwrap().text().trim().to_owned();
        let note = "# Plan\n\nSee [[#fixture-alpha/Base.md]], not `[[#fixture-alpha/Base.md]]`.\n";
        let ignored = format!("{}\n# See [[#fixture-alpha/Base.md]]\n", crate::repos::DEFAULT_GITIGNORE);
        let identity = crate::repos::Identity::of(ada, "https://x.example");
        let files = [(".polybius/Plan.md".to_owned(), note.to_owned()), (".gitignore".to_owned(), ignored.clone())];
        crate::edits::commit_texts(&state.git, &repo, "dev", &tip, &files, "docs: a link", &identity).await.unwrap();
        state
            .db
            .conn()
            .await
            .execute(
                "INSERT INTO memories (id, agent_id, kind, key, text, audience, status, created_at, updated_at)
                 VALUES (?2, ?1, 'fact', 'fixture', 'The site is in #fixture-alpha (not #fixture-alpha-2).', 'agent', 'active',
                         1, 1)",
                [ada.id, crate::ids::new()],
            )
            .await
            .unwrap();

        // Renamed, it takes the slug its new name makes, and everything follows.
        let rename = |name: &str| EditChannel { display_name: Some(name.into()), ..EditChannel::default() };
        let old_folder = state.layout.channel(&first).unwrap();
        let edit =
            |id: Id, name: &str| {
                edit_channel(State(state.clone()), CurrentUser(ada.clone()), Path(polybius_protocol::Named::Id(id)), Json(rename(name)))
            };
        let renamed = edit(first.id, "Fixture beta").await.unwrap().0;
        assert_eq!((renamed.name.as_str(), renamed.display_name.as_str()), ("fixture-beta", "Fixture beta"));
        // (Its folder, named by its identifier, never moves.)
        assert_eq!(state.layout.channel(&renamed).unwrap(), old_folder);
        assert_eq!(std::fs::read_to_string(old_folder.join("data/run.log")).unwrap(), "kept");
        assert_eq!(state.git.path_of(first.id), old_folder.join("repository.git"));
        assert!(state.git.refs(&state.git.path_of(first.id)).await.is_ok());
        // (What follows the slug follows it in a round of its own, posting never waiting for it.)
        crate::slugs::idle(&state).await;
        let linked = message_by_id(&state.db, linking.id).await.unwrap().unwrap();
        assert_eq!(
            linked.body,
            format!(
                "Read [[#fixture-beta/Base.md]] and {origin}/?c=fixture-beta&file=Plan.md, not [[#fixture-alpha-2/Base.md]] \
                 nor https://x.example/?c=fixture-alpha"
            )
        );
        // Its notes follow, outside code; nothing else in the repository does.
        let shown = |path: &str| {
            let (state, repo) = (state.clone(), repo.clone());
            let path = format!("dev:{path}");
            async move { state.git.run(&repo, &["show", &path], None, 1 << 20).await.unwrap().text() }
        };
        let plan = "# Plan\n\nSee [[#fixture-beta/Base.md]], not `[[#fixture-alpha/Base.md]]`.\n";
        assert_eq!(shown(".polybius/Plan.md").await, plan);
        assert_eq!(shown(".gitignore").await, ignored);
        let memory: String = {
            let conn = state.db.conn().await;
            let mut rows = conn.query("SELECT text FROM memories WHERE key = 'fixture'", ()).await.unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        assert_eq!(memory, "The site is in #fixture-beta (not #fixture-alpha-2).");

        // Called as another is, it takes a number after it; called the same again, nothing moves.
        let two = edit(second.id, "FIXTURE BETA").await.unwrap().0;
        assert_eq!(two.name, "fixture-beta-2");
        let again = edit(first.id, "fixture beta").await.unwrap().0;
        assert_eq!((again.name.as_str(), again.display_name.as_str()), ("fixture-beta", "fixture beta"));
        assert!(old_folder.join("data/run.log").exists());
        // A name it may not have changes nothing.
        let refused = edit(first.id, "-Fixture beta").await;
        assert!(matches!(refused, Err(ApiError::BadRequest(_))));
        assert_eq!(channel_by_id(&state.db, first.id).await.unwrap().unwrap().name, "fixture-beta");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn heads_and_leads_run_a_channel() {
        let (state, data, users) = crate::deploy::tests::people("channel-leads").await;
        let (ada, bo, cy, claude) = (&users[0], &users[1], &users[2], &users[3]);
        // Ada, a head, makes it, and leads it.
        let channel = make_channel(&state, ada, "Design", "", None, vec![bo.id, cy.id, claude.id]).await.unwrap();
        assert_eq!(channel.leads, [ada.id]);
        let id = channel.id;
        let me = |who: &User| CurrentUser(who.clone());
        let rename = |name: &str| Json(EditChannel { display_name: Some(name.into()), ..EditChannel::default() });
        let edit = |who: &User, name: &str| edit_channel(State(state.clone()), me(who), Path(polybius_protocol::Named::Id(id)), rename(name));
        let shown = || async { channel_by_id(&state.db, id).await.unwrap().unwrap().display_name };
        let lead = |who: User, user: Id, on: bool| {
            let state = state.clone();
            async move {
                let access = crate::access::tests::as_access(&state, &who).await;
                if on {
                    crate::access::grant_lead(State(state.clone()), access, Path((polybius_protocol::Named::Id(id), user))).await
                } else {
                    crate::access::revoke_lead(State(state.clone()), access, Path((polybius_protocol::Named::Id(id), user))).await
                }
            }
        };

        // A lead runs it; a member, not yet, nor the agent.
        assert!(edit(ada, "Design team").await.is_ok());
        assert!(matches!(edit(bo, "Bo room").await, Err(ApiError::Forbidden(_))));
        assert!(matches!(edit(claude, "Claude room").await, Err(ApiError::Forbidden(_))));
        assert_eq!(shown().await, "Design team");

        // Its leads and the heads make someone a lead, only a person in it.
        assert!(matches!(lead(bo.clone(), bo.id, true).await, Err(ApiError::Forbidden(_))));
        assert!(matches!(lead(ada.clone(), claude.id, true).await, Err(ApiError::BadRequest(_))));
        assert!(matches!(lead(ada.clone(), ada.id, true).await, Err(ApiError::BadRequest(_))));
        assert_eq!(lead(ada.clone(), bo.id, true).await.unwrap().0.leads, [ada.id, bo.id]);

        // Then Bo runs it (its name, who is in it), and Cy still does not.
        assert!(edit(bo, "Design").await.is_ok());
        assert_eq!(shown().await, "Design");
        assert!(matches!(edit(cy, "Cy room").await, Err(ApiError::Forbidden(_))));
        let removed = remove_member(State(state.clone()), me(bo), Path((polybius_protocol::Named::Id(id), cy.id))).await;
        assert!(removed.is_ok());
        let invite =
            |who: &User, user: Id| {
                let channel = Path(polybius_protocol::Named::Id(id));
                invite_member(State(state.clone()), me(who), channel, Json(AddMember { user_id: user }))
            };
        assert!(invite(bo, cy.id).await.is_ok());
        assert!(matches!(invite(cy, cy.id).await, Err(ApiError::Forbidden(_))));
        assert!(matches!(remove_member(State(state.clone()), me(cy), Path((polybius_protocol::Named::Id(id), bo.id))).await, Err(ApiError::Forbidden(_))));
        // A lead makes others leads in their channel too.
        assert_eq!(lead(bo.clone(), cy.id, true).await.unwrap().0.leads, [ada.id, bo.id, cy.id]);
        assert_eq!(lead(bo.clone(), cy.id, false).await.unwrap().0.leads, [ada.id, bo.id]);

        // No longer a lead, Bo no longer runs it; and the last lead stays one.
        assert_eq!(lead(ada.clone(), bo.id, false).await.unwrap().0.leads, [ada.id]);
        assert!(matches!(edit(bo, "Bo room").await, Err(ApiError::Forbidden(_))));
        assert!(matches!(lead(ada.clone(), ada.id, false).await, Err(ApiError::BadRequest(_))));
        // A lead who leaves and comes back starts without it.
        let _ = lead(ada.clone(), bo.id, true).await.unwrap();
        remove_member(State(state.clone()), me(bo), Path((polybius_protocol::Named::Id(id), bo.id))).await.unwrap();
        let _ = invite(ada, bo.id).await.unwrap();
        assert_eq!(channel_by_id(&state.db, id).await.unwrap().unwrap().leads, [ada.id]);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn members_are_listed_in_the_order_they_joined() {
        let (state, data, users) = crate::deploy::tests::people("members-order").await;
        let (ada, bo, cy, claude) = (&users[0], &users[1], &users[2], &users[3]);
        // Those who join together, as when it is made, by id.
        let channel = make_channel(&state, ada, "Design", "", None, vec![cy.id, bo.id]).await.unwrap();
        assert_eq!(channel.members, [ada.id, bo.id, cy.id]);
        // Then as they joined: Cy before Claude, and Bo, back last.
        let conn = state.db.conn().await;
        conn.execute("INSERT INTO members (channel_id, user_id, joined_at) VALUES (?1, ?2, 0)", (channel.id, claude.id))
            .await
            .unwrap();
        for (user, at) in [(ada.id, 100), (cy.id, 200), (claude.id, 300), (bo.id, 400)] {
            conn.execute("UPDATE members SET joined_at = ?3 WHERE channel_id = ?1 AND user_id = ?2", (channel.id, user, at))
                .await
                .unwrap();
        }
        drop(conn);
        let listed = channel_by_id(&state.db, channel.id).await.unwrap().unwrap();
        assert_eq!(listed.members, [ada.id, cy.id, claude.id, bo.id]);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_mention_never_makes_a_member_and_a_partys_mentions_outlast_its_membership() {
        let (state, data, users) = crate::deploy::tests::people("mention-members").await;
        let (ada, bo, claude) = (&users[0], &users[1], &users[3]);
        let channel = make_channel(&state, ada, "Design", "", None, vec![bo.id]).await.unwrap();
        let say = async |who: &User, body: &str| {
            let form = NewMessage { body: body.into(), thread_root: None, attachments: Vec::new(), anchor: None };
            post_as(&state, channel.id, who, form).await.unwrap().0
        };
        let members = async || channel_by_id(&state.db, channel.id).await.unwrap().unwrap().members;
        let added = |user: Id| {
            let state = state.clone();
            let ada = ada.clone();
            async move {
                let form = Json(AddMember { user_id: user });
                invite_member(State(state), CurrentUser(ada), Path(polybius_protocol::Named::Id(channel.id)), form).await.unwrap().0
            }
        };
        let removed = |user: Id| {
            let state = state.clone();
            let ada = ada.clone();
            async move { remove_member(State(state), CurrentUser(ada), Path((polybius_protocol::Named::Id(channel.id), user))).await.unwrap() }
        };
        let raw = async |id: Id| -> String {
            let conn = state.db.conn().await;
            let mut rows = conn.query("SELECT body FROM messages WHERE id = ?1", [id]).await.unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        let shown = async |id: Id| messages_in(&state.db, channel.id, None, None).await.unwrap().into_iter().find(|m| m.id == id);

        // A head mentions the agent, which is not in the channel: it is not made a member, and is not asked.
        let asking = say(ada, "@claude can you look at it?").await;
        assert_eq!(members().await, [ada.id, bo.id]);
        let now = channel_by_id(&state.db, channel.id).await.unwrap().unwrap();
        assert!(!crate::agents::addressed(&asking.body, &now, claude.id, &claude.username));
        // Its mention is kept as the party all the same, and shows as its handle.
        assert_eq!(shown(asking.id).await.unwrap().body, "@claude can you look at it?");

        // Added in the channel's settings, a mention asks it.
        added(claude.id).await;
        let now = channel_by_id(&state.db, channel.id).await.unwrap().unwrap();
        assert!(crate::agents::addressed(&asking.body, &now, claude.id, &claude.username));

        // Taken out, a person and an agent keep their mentions exactly as they were; added back, nothing changed.
        let thanks = say(ada, "Thanks @bo and @claude.").await;
        let kept = raw(thanks.id).await;
        assert_eq!(kept, format!("Thanks <@{}> and <@{}>.", bo.id, claude.id));
        for user in [bo.id, claude.id] {
            removed(user).await;
        }
        assert_eq!(members().await, [ada.id]);
        assert_eq!(shown(thanks.id).await.unwrap().body, "Thanks @bo and @claude.");
        assert_eq!(raw(thanks.id).await, kept);
        let now = channel_by_id(&state.db, channel.id).await.unwrap().unwrap();
        assert!(!crate::agents::addressed(&asking.body, &now, claude.id, &claude.username));
        for user in [bo.id, claude.id] {
            added(user).await;
        }
        assert_eq!(shown(thanks.id).await.unwrap().body, "Thanks @bo and @claude.");
        assert_eq!(raw(thanks.id).await, kept);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn a_broken_member_list_keeps_what_it_can() {
        assert_eq!(members_by_join(None), Vec::<Id>::new());
        // (Those who joined together in their identifiers' order: u(1)'s text comes before u(3)'s.)
        let list = format!("5:{},2:{},x:{},5:{},{}", u(3), u(9), u(4), u(1), u(7));
        assert_eq!(members_by_join(Some(list)), [u(9), u(1), u(3)]);
    }

    #[tokio::test]
    async fn whoever_manages_a_channel_sets_its_picture() {
        let (state, data, users) = crate::deploy::tests::people("channel-picture").await;
        let (ada, bo, cy) = (&users[0], &users[1], &users[2]);
        let channel = make_channel(&state, ada, "Design", "", Some("linear/pen"), vec![bo.id]).await.unwrap();
        let id = channel.id;
        let me = |who: &User| CurrentUser(who.clone());
        let png = || axum::body::Body::from(vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13]);
        // A member who does not manage it may not; the admin may.
        let refused = set_picture(State(state.clone()), me(bo), Path(polybius_protocol::Named::Id(id)), png()).await;
        assert!(matches!(refused, Err(ApiError::Forbidden(_))));
        let set = set_picture(State(state.clone()), me(ada), Path(polybius_protocol::Named::Id(id)), png()).await.unwrap().0;
        assert!(set.picture.is_some());
        assert_eq!(set.icon.as_deref(), Some("linear/pen"), "the icon stays under the picture");
        // Its members see it; someone outside it does not.
        assert!(picture(State(state.clone()), me(bo), Path(polybius_protocol::Named::Id(id))).await.is_ok());
        assert!(matches!(picture(State(state.clone()), me(cy), Path(polybius_protocol::Named::Id(id))).await, Err(ApiError::NotFound(_))));
        // An icon chosen takes its place.
        let form = Json(EditChannel { icon: Some("linear/star".into()), ..EditChannel::default() });
        let changed = edit_channel(State(state.clone()), me(ada), Path(polybius_protocol::Named::Id(id)), form).await.unwrap().0;
        assert_eq!((changed.picture, changed.icon.as_deref()), (None, Some("linear/star")));
        assert!(!picture_path(&state, id).exists());
        // A lead may set it, and remove it.
        let access = crate::access::tests::as_access(&state, ada).await;
        let _ = crate::access::grant_lead(State(state.clone()), access, Path((polybius_protocol::Named::Id(id), bo.id))).await.unwrap();
        assert!(set_picture(State(state.clone()), me(bo), Path(polybius_protocol::Named::Id(id)), png()).await.unwrap().0.picture.is_some());
        assert_eq!(remove_picture(State(state.clone()), me(bo), Path(polybius_protocol::Named::Id(id))).await.unwrap().0.picture, None);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn files_placed_in_the_text_keep_their_marks() {
        use polybius_protocol::marks::mark;
        use crate::ids::f;
        let (state, data, users) = crate::deploy::tests::people("placed-files").await;
        let (ada, bo) = (&users[0], &users[1]);
        let channel = make_channel(&state, ada, "Design", "", None, vec![bo.id]).await.unwrap();
        // Ada's picture (1), file (2) and voice message (3), and a picture of Bo's (4).
        state
            .db
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO attachments (id, uploader_id, name, mime, size, kind, created_at)
                 VALUES ('{}', '{u1}', 'plan.png', 'image/png', 3, 'image', 0),
                        ('{}', '{u1}', 'notes.pdf', 'application/pdf', 3, 'file', 0),
                        ('{}', '{u1}', 'voice.webm', 'audio/webm', 3, 'voice', 0),
                        ('{}', '{u2}', 'bo.png', 'image/png', 3, 'image', 0);",
                f(1),
                f(2),
                f(3),
                f(4),
                u1 = crate::ids::u(1),
                u2 = crate::ids::u(2),
            ))
            .await
            .unwrap();
        let post = |body: String, attachments: Vec<Id>| {
            post_as(&state, channel.id, ada, NewMessage { body, thread_root: None, attachments, anchor: None })
        };

        // Each of its files placed once, a voice message too (where it was recorded); a file it does not carry and a
        // stray character go.
        let body = format!("Look at {} and {}, {} {} {}\u{FFFC}", mark(f(1)), mark(f(2)), mark(f(1)), mark(f(3)), mark(f(4)));
        let (message, _) = post(body, vec![f(1), f(2), f(3)]).await.unwrap();
        assert_eq!(message.body, format!("Look at {} and {},  {}", mark(f(1)), mark(f(2)), mark(f(3))));
        assert_eq!(message.attachments.len(), 3);

        // Marks alone, of nothing it carries, leave nothing to send.
        assert!(matches!(post(mark(f(4)), Vec::new()).await, Err(ApiError::BadRequest(_))));

        // An edit keeps the marks of its files where they are moved to, and drops others.
        let edit = |body: String| {
            edit_message(
                State(state.clone()),
                CurrentUser(ada.clone()),
                Path(polybius_protocol::Named::Id(message.id)),
                Json(EditMessage { body, attachments: Vec::new(), remove: Vec::new() }),
            )
        };
        let edited = edit(format!("{} first, then {} {}", mark(f(2)), mark(f(1)), mark(f(4)))).await.unwrap().0;
        assert_eq!(edited.body, format!("{} first, then {}", mark(f(2)), mark(f(1))));
        // With files, its text may go.
        assert_eq!(edit(String::new()).await.unwrap().0.body, "");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn an_edit_adds_files_to_ones_own_message() {
        use polybius_protocol::marks::mark;
        use crate::ids::f;
        let (state, data, users) = crate::deploy::tests::people("edit-adds-files").await;
        let (ada, bo) = (&users[0], &users[1]);
        let channel = make_channel(&state, ada, "Design", "", None, vec![bo.id]).await.unwrap();
        // Ada's voice recording (1) and picture (2), a picture of Bo's (3), and a file of Ada's she sends elsewhere (4).
        state
            .db
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO attachments (id, uploader_id, name, mime, size, kind, created_at)
                 VALUES ('{}', '{u1}', 'voice.webm', 'audio/webm', 3, 'voice', 0),
                        ('{}', '{u1}', 'plan.png', 'image/png', 3, 'image', 0),
                        ('{}', '{u2}', 'bo.png', 'image/png', 3, 'image', 0),
                        ('{}', '{u1}', 'notes.pdf', 'application/pdf', 3, 'file', 0);",
                f(1),
                f(2),
                f(3),
                f(4),
                u1 = crate::ids::u(1),
                u2 = crate::ids::u(2),
            ))
            .await
            .unwrap();
        let post = |body: &str, attachments: Vec<Id>| {
            post_as(&state, channel.id, ada, NewMessage { body: body.into(), thread_root: None, attachments, anchor: None })
        };
        let (note, _) = post("# Groceries", Vec::new()).await.unwrap();
        let edit = |who: &User, body: String, attachments: Vec<Id>| {
            edit_message(
                State(state.clone()),
                CurrentUser(who.clone()),
                Path(polybius_protocol::Named::Id(note.id)),
                Json(EditMessage { body, attachments, remove: Vec::new() }),
            )
        };

        // A voice recording added, the text unchanged: the message carries it, dated anew, its text's history kept.
        let edited = edit(ada, "# Groceries".into(), vec![f(1)]).await.unwrap().0;
        assert_eq!(edited.attachments.iter().map(|a| a.id).collect::<Vec<_>>(), [f(1)]);
        assert_eq!(edited.body, "# Groceries");
        assert!(edited.edited_at.is_some());
        let history = crate::message_edits::history(&state.db, &edited).await.unwrap();
        assert!(history.as_posted() && history.edits.is_empty(), "no edit of its text, and still as posted");

        // A picture placed in a new text, with the one already there sent again (taken once).
        let edited = edit(ada, format!("# Groceries\n\nThis {}", mark(f(2))), vec![f(1), f(2), f(2)]).await.unwrap().0;
        assert_eq!(edited.attachments.iter().map(|a| a.id).collect::<Vec<_>>(), [f(1), f(2)]);
        assert_eq!(edited.body, format!("# Groceries\n\nThis {}", mark(f(2))));
        let history = crate::message_edits::history(&state.db, &edited).await.unwrap();
        assert_eq!(history.versions().unwrap().len(), 2);

        // Sending the same again changes nothing.
        let again = edit(ada, edited.body.clone(), vec![f(2)]).await.unwrap().0;
        assert_eq!(again.edited_at, edited.edited_at);

        // Never someone else's file, one already sent elsewhere, or a file to someone else's message.
        assert!(matches!(edit(ada, edited.body.clone(), vec![f(3)]).await, Err(ApiError::BadRequest(_))));
        let _ = post("Elsewhere", vec![f(4)]).await.unwrap();
        assert!(matches!(edit(ada, edited.body.clone(), vec![f(4)]).await, Err(ApiError::BadRequest(_))));
        assert!(matches!(edit(bo, edited.body.clone(), Vec::new()).await, Err(ApiError::Forbidden(_))));
        let unchanged = message_by_id(&state.db, note.id).await.unwrap().unwrap();
        assert_eq!(unchanged.attachments.len(), 2);

        // A message of no text yet gets its first words and a file in one edit; with files, its text may go.
        let (empty, _) = post("Draft", Vec::new()).await.unwrap();
        state
            .db
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO attachments (id, uploader_id, name, mime, size, kind, created_at)
                 VALUES ('{}', '{u1}', 'later.webm', 'audio/webm', 3, 'voice', 0);",
                f(5),
                u1 = crate::ids::u(1),
            ))
            .await
            .unwrap();
        let form = EditMessage { body: String::new(), attachments: vec![f(5)], remove: Vec::new() };
        let cleared = edit_message(State(state.clone()), CurrentUser(ada.clone()), Path(polybius_protocol::Named::Id(empty.id)), Json(form)).await.unwrap().0;
        assert_eq!((cleared.body.as_str(), cleared.attachments.len()), ("", 1));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn an_edit_takes_a_voice_recording_off_ones_own_message() {
        use polybius_protocol::marks::mark;
        use crate::ids::f;
        let (state, data, users) = crate::deploy::tests::people("edit-takes-files-off").await;
        let (ada, bo) = (&users[0], &users[1]);
        let channel = make_channel(&state, ada, "Design", "", None, vec![bo.id]).await.unwrap();
        // Ada's voice recording (1) and picture (2), and a voice recording of hers she adds later (3), each stored.
        state
            .db
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO attachments (id, uploader_id, name, mime, size, kind, created_at)
                 VALUES ('{}', '{u1}', 'voice.webm', 'audio/webm', 3, 'voice', 0),
                        ('{}', '{u1}', 'plan.png', 'image/png', 3, 'image', 0),
                        ('{}', '{u1}', 'later.webm', 'audio/webm', 3, 'voice', 0);",
                f(1),
                f(2),
                f(3),
                u1 = crate::ids::u(1),
            ))
            .await
            .unwrap();
        let files = state.layout.files();
        std::fs::create_dir_all(&files).unwrap();
        for id in 1..=3 {
            std::fs::write(crate::files::file_path(&files, f(id)), "bytes").unwrap();
        }
        let body = format!("# Groceries\n\nThis {}", mark(f(2)));
        let form = NewMessage { body: body.clone(), thread_root: None, attachments: vec![f(1), f(2)], anchor: None };
        let (note, _) = post_as(&state, channel.id, ada, form).await.unwrap();
        // Where Bo stopped in the recording, and that he fetched it.
        state
            .db
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO voice_positions (user_id, attachment_id, position_ms, updated_at)
                 VALUES ('{bo}', '{one}', 1500, 0);
                 INSERT INTO file_fetches (attachment_id, user_id, kind, first_at, last_at, times)
                 VALUES ('{one}', '{bo}', 'play', 0, 0, 1);",
                one = f(1),
                bo = crate::ids::u(2),
            ))
            .await
            .unwrap();
        let edit = |who: &User, body: String, attachments: Vec<Id>, remove: Vec<Id>| {
            let form = EditMessage { body, attachments, remove };
            edit_message(State(state.clone()), CurrentUser(who.clone()), Path(polybius_protocol::Named::Id(note.id)), Json(form))
        };
        let kept_of = |table: &'static str| {
            let state = state.clone();
            async move {
                let conn = state.db.conn().await;
                let mut rows = conn.query(format!("SELECT COUNT(*) FROM {table} WHERE attachment_id = ?1"), [f(1)]).await.unwrap();
                rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap()
            }
        };

        // Only someone else's: refused, nothing taken off.
        assert!(matches!(edit(bo, body.clone(), Vec::new(), vec![f(1)]).await, Err(ApiError::Forbidden(_))));

        // The recording taken off, the text unchanged: it goes, its file, where people stopped in it and who fetched it
        // with it; the message is dated anew, its text's history still as posted, and its members hear of it.
        let mut heard = state.live.listen();
        let edited = edit(ada, body.clone(), Vec::new(), vec![f(1), f(1)]).await.unwrap().0;
        assert_eq!(edited.attachments.iter().map(|a| a.id).collect::<Vec<_>>(), [f(2)]);
        assert_eq!(edited.body, body);
        assert!(edited.edited_at.is_some());
        assert!(!crate::files::file_path(&files, f(1)).exists());
        assert!(crate::files::file_path(&files, f(2)).exists());
        assert_eq!((kept_of("voice_positions").await, kept_of("file_fetches").await), (0, 0));
        let history = crate::message_edits::history(&state.db, &edited).await.unwrap();
        assert!(history.as_posted() && history.edits.is_empty(), "no edit of its text, and still as posted");
        assert!(heard.drain().iter().any(|(_, e)| *e == Event::MessageEdited(edited.clone())));

        // Taking it off again: it is no longer the message's.
        assert!(matches!(edit(ada, body.clone(), Vec::new(), vec![f(1)]).await, Err(ApiError::BadRequest(_))));

        // A recording added and the picture taken off in one edit: its mark goes from the text with it.
        let edited = edit(ada, body.clone(), vec![f(3)], vec![f(2)]).await.unwrap().0;
        assert_eq!(edited.attachments.iter().map(|a| a.id).collect::<Vec<_>>(), [f(3)]);
        assert_eq!(edited.body, "# Groceries\n\nThis");
        assert!(!crate::files::file_path(&files, f(2)).exists());
        let history = crate::message_edits::history(&state.db, &edited).await.unwrap();
        assert_eq!(history.versions().unwrap().len(), 2);

        // Never left with no text and no file: its author deletes it instead.
        let refused = edit(ada, String::new(), Vec::new(), vec![f(3)]).await.err();
        assert!(matches!(&refused, Some(ApiError::BadRequest(_))));
        assert!(refused.unwrap().to_string().contains("delete it instead"));
        let unchanged = message_by_id(&state.db, note.id).await.unwrap().unwrap();
        assert_eq!((unchanged.body.as_str(), unchanged.attachments.len()), ("# Groceries\n\nThis", 1));
        assert!(crate::files::file_path(&files, f(3)).exists());
        // With words left, its last file may go.
        let edited = edit(ada, "# Groceries".into(), Vec::new(), vec![f(3)]).await.unwrap().0;
        assert_eq!((edited.body.as_str(), edited.attachments.len()), ("# Groceries", 0));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_message_sent_again_with_its_key_is_posted_once() {
        let (state, data, users) = crate::deploy::tests::people("send-key").await;
        let (ada, bo) = (&users[0], &users[1]);
        let channel = make_channel(&state, ada, "Design", "", None, vec![bo.id]).await.unwrap();
        let form = |body: &str| NewMessage { body: body.into(), thread_root: None, attachments: Vec::new(), anchor: None };
        let first = post_keyed(&state, channel.id, ada, form("Lunch?"), None, Some("k-1".into())).await.unwrap();
        assert!(!first.again);
        // Its answer lost, the page sends it again: the same message comes back, not a second one.
        let again = post_keyed(&state, channel.id, ada, form("Lunch?"), None, Some("k-1".into())).await.unwrap();
        assert!(again.again);
        assert_eq!(again.message.id, first.message.id);
        // Another key, or another author with the same key, is another message.
        let other = post_keyed(&state, channel.id, ada, form("Lunch?"), None, Some("k-2".into())).await.unwrap();
        assert!(!other.again && other.message.id != first.message.id);
        let bos = post_keyed(&state, channel.id, bo, form("Yes."), None, Some("k-1".into())).await.unwrap();
        assert!(!bos.again && bos.message.id != first.message.id);
        // Sent twice at once (a retry crossing the first), it is posted once, and both get it.
        let (one, two) = tokio::join!(
            post_keyed(&state, channel.id, ada, form("Now?"), None, Some("k-3".into())),
            post_keyed(&state, channel.id, ada, form("Now?"), None, Some("k-3".into())),
        );
        let (one, two) = (one.unwrap(), two.unwrap());
        assert_eq!(one.message.id, two.message.id);
        assert!(one.again != two.again, "one posted it, the other found it");
        let kept = message_by_id(&state.db, one.message.id).await.unwrap().unwrap();
        assert_eq!(kept.body, "Now?");
        // Without a key, every send is a message.
        let plain = post_keyed(&state, channel.id, ada, form("Lunch?"), None, None).await.unwrap();
        assert!(!plain.again);
        assert!(valid_send_key("a-Z_09") && !valid_send_key("") && !valid_send_key("a b") && !valid_send_key(&"x".repeat(65)));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_message_keeps_the_device_it_was_sent_from() {
        let (state, data, users) = crate::deploy::tests::people("sent-from").await;
        let (ada, bo) = (&users[0], &users[1]);
        let channel = make_channel(&state, ada, "Design", "", None, vec![bo.id]).await.unwrap();
        let form = |body: &str| NewMessage { body: body.into(), thread_root: None, attachments: Vec::new(), anchor: None };
        let phone = SentFrom { kind: polybius_protocol::Device::Phone, name: "iPhone".into() };
        let (sent, _) = post_as_from(&state, channel.id, ada, form("From my phone."), Some(phone.clone()), None).await.unwrap();
        assert_eq!(sent.sent_from.as_ref(), Some(&phone));
        assert_eq!(message_by_id(&state.db, sent.id).await.unwrap().unwrap().sent_from, Some(phone));
        // None known (an agent's, a page that names none).
        let (plain, _) = post_as(&state, channel.id, bo, form("Hi.")).await.unwrap();
        assert_eq!(plain.sent_from, None);
        // A browser's id the person never connected with names no device.
        assert_eq!(crate::devices::sent_from(&state.accounts, ada.id, "unknown-browser-key").await, None);
        assert_eq!(crate::devices::sent_from(&state.accounts, ada.id, "").await, None);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_place_is_read_the_same_way_outside_threads_and_in_a_thread() {
        let (state, data, users) = crate::deploy::tests::people("place-pages").await;
        let (ada, bo) = (&users[0], &users[1]);
        let channel = make_channel(&state, ada, "Design", "", None, vec![bo.id]).await.unwrap();
        let say = async |who: &User, body: &str, thread_root: Option<Id>| {
            let form = NewMessage { body: body.into(), thread_root, attachments: Vec::new(), anchor: None };
            post_as(&state, channel.id, who, form).await.unwrap().0
        };
        // Three messages outside threads, the second with three replies; another conversation's is never read.
        let first = say(ada, "One.", None).await;
        let asked = say(ada, "Two?", None).await;
        let replies = [say(bo, "Yes.", Some(asked.id)).await, say(ada, "Sure?", Some(asked.id)).await];
        let third = say(bo, "Three.", None).await;
        let last = say(bo, "Sure.", Some(asked.id)).await;
        // (Each by its id, and where it stands in the order: its moment.)
        let at = |m: &Message| m.created_at;
        let (first, asked, third, last, replies, at_of) = (
            first.id,
            asked.id,
            third.id,
            last.id,
            [replies[0].id, replies[1].id],
            [(first.id, at(&first)), (asked.id, at(&asked)), (third.id, at(&third)), (last.id, at(&last)),
             (replies[0].id, at(&replies[0])), (replies[1].id, at(&replies[1]))],
        );
        let at = |id: Id| at_of.iter().find(|(m, _)| *m == id).unwrap().1;
        let other = make_channel(&state, ada, "Plans", "", None, Vec::new()).await.unwrap();
        let elsewhere = NewMessage { body: "Elsewhere.".into(), thread_root: None, attachments: Vec::new(), anchor: None };
        post_as(&state, other.id, ada, elsewhere).await.unwrap();
        let ids = |messages: Vec<Message>| messages.iter().map(|m| m.id).collect::<Vec<_>>();
        let (main, replied) = (None, Some(asked));

        // A place whole, oldest first: outside threads, no reply; a thread, its first message and its replies.
        assert_eq!(ids(messages_in(&state.db, channel.id, main, None).await.unwrap()), [first, asked, third]);
        let whole = [asked, replies[0], replies[1], last];
        assert_eq!(ids(messages_in(&state.db, channel.id, replied, None).await.unwrap()), whole);
        // Its newest ones, and a page of those before a message: the same in both.
        assert_eq!(ids(messages_in(&state.db, channel.id, main, Some(2)).await.unwrap()), [asked, third]);
        assert_eq!(ids(messages_in(&state.db, channel.id, replied, Some(2)).await.unwrap()), [replies[1], last]);
        assert_eq!(ids(messages_before(&state.db, channel.id, main, at(third), 1).await.unwrap()), [asked]);
        assert_eq!(ids(messages_before(&state.db, channel.id, replied, at(last), 2).await.unwrap()), [replies[0], replies[1]]);
        assert_eq!(ids(messages_before(&state.db, channel.id, replied, at(replies[0]), 9).await.unwrap()), [asked]);
        // What came after one, and who wrote it.
        assert_eq!(ids(messages_after(&state.db, channel.id, main, at(first), 9).await.unwrap()), [asked, third]);
        assert_eq!(ids(messages_after(&state.db, channel.id, replied, at(replies[0]), 9).await.unwrap()), [replies[1], last]);
        let senders = senders_after(&state.db, channel.id, replied, at(asked)).await.unwrap();
        let wrote: Vec<(Id, Id)> = senders.iter().map(|s| (s.0, s.1)).collect();
        assert_eq!(wrote, [(replies[0], bo.id), (replies[1], ada.id), (last, bo.id)]);
        // A thread of another conversation is not one here.
        assert!(messages_in(&state.db, other.id, replied, None).await.unwrap().is_empty());
        // As the pages ask for them: the conversation's latest outside threads; a thread (named by its first message
        // or by a reply in it), its latest too; and the page before a message.
        let page = async |who: &User, of: Id, page: Page| {
            list_messages(State(state.clone()), CurrentUser(who.clone()), Path(polybius_protocol::Named::Id(of)), Query(page)).await.map(|Json(m)| ids(m))
        };
        assert_eq!(page(bo, channel.id, Page::default()).await.unwrap(), [first, asked, third]);
        assert_eq!(page(bo, channel.id, Page { thread: Some(asked), ..Page::default() }).await.unwrap(), whole);
        let newest = Page { thread: Some(last), limit: Some(2), ..Page::default() };
        assert_eq!(page(bo, channel.id, newest).await.unwrap(), [replies[1], last]);
        let older = Page { thread: Some(asked), before: Some(at(replies[1])), limit: Some(2), ..Page::default() };
        assert_eq!(page(bo, channel.id, older).await.unwrap(), [asked, replies[0]]);
        // Reading on after a message: the next ones, oldest first; around a message: it in the middle.
        let next = Page { after: Some(at(first)), limit: Some(1), ..Page::default() };
        assert_eq!(page(bo, channel.id, next).await.unwrap(), [asked]);
        let around = Page { around: Some(asked), limit: Some(2), ..Page::default() };
        assert_eq!(page(bo, channel.id, around).await.unwrap(), [first, asked, third]);
        let around = Page { thread: Some(asked), around: Some(replies[0]), limit: Some(2), ..Page::default() };
        assert_eq!(page(bo, channel.id, around).await.unwrap(), [asked, replies[0], replies[1]]);
        // A message, for who is in its conversation only.
        let got = get_message(State(state.clone()), CurrentUser(bo.clone()), Path(polybius_protocol::Named::Id(replies[1]))).await.unwrap().0;
        assert_eq!((got.channel_id, got.thread_root), (channel.id, Some(asked)));
        let outside = make_channel(&state, ada, "Secret", "", None, Vec::new()).await.unwrap();
        let hidden = NewMessage { body: "Hidden.".into(), thread_root: None, attachments: Vec::new(), anchor: None };
        let hidden = post_as(&state, outside.id, ada, hidden).await.unwrap().0.id;
        let refused = get_message(State(state.clone()), CurrentUser(bo.clone()), Path(polybius_protocol::Named::Id(hidden))).await;
        assert!(matches!(refused, Err(ApiError::NotFound(_))));
        // A thread of another conversation is not one there, and a conversation is read only by who is in it.
        let elsewhere = page(ada, other.id, Page { thread: Some(asked), ..Page::default() }).await;
        assert!(matches!(elsewhere, Err(ApiError::NotFound(_))));
        assert!(matches!(page(bo, other.id, Page::default()).await, Err(ApiError::NotFound(_))));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn an_edit_never_takes_off_another_messages_file() {
        use crate::ids::f;
        let (state, data, users) = crate::deploy::tests::people("edit-takes-others-off").await;
        let (ada, bo) = (&users[0], &users[1]);
        let channel = make_channel(&state, ada, "Design", "", None, vec![bo.id]).await.unwrap();
        // Ada's recording (1) on one message of hers, Bo's picture (2) on his, and a file of Ada's not sent yet (3).
        state
            .db
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO attachments (id, uploader_id, name, mime, size, kind, created_at)
                 VALUES ('{}', '{u1}', 'voice.webm', 'audio/webm', 3, 'voice', 0),
                        ('{}', '{u2}', 'bo.png', 'image/png', 3, 'image', 0),
                        ('{}', '{u1}', 'notes.pdf', 'application/pdf', 3, 'file', 0);",
                f(1),
                f(2),
                f(3),
                u1 = crate::ids::u(1),
                u2 = crate::ids::u(2),
            ))
            .await
            .unwrap();
        let form =
            |body: &str, attachments: Vec<Id>| NewMessage { body: body.into(), thread_root: None, attachments, anchor: None };
        let (first, _) = post_as(&state, channel.id, ada, form("First", vec![f(1)])).await.unwrap();
        let _ = post_as(&state, channel.id, bo, form("Mine", vec![f(2)])).await.unwrap();
        let (second, _) = post_as(&state, channel.id, ada, form("Second", Vec::new())).await.unwrap();
        for remove in [vec![f(1)], vec![f(2)], vec![f(3)], vec![f(99)]] {
            let form = EditMessage { body: "Second, edited".into(), attachments: Vec::new(), remove };
            let refused = edit_message(State(state.clone()), CurrentUser(ada.clone()), Path(polybius_protocol::Named::Id(second.id)), Json(form)).await;
            assert!(matches!(refused, Err(ApiError::BadRequest(_))));
        }
        // Nothing changed: neither the message edited nor the others' files.
        let unchanged = message_by_id(&state.db, second.id).await.unwrap().unwrap();
        assert_eq!((unchanged.body.as_str(), unchanged.edited_at), ("Second", None));
        assert_eq!(message_by_id(&state.db, first.id).await.unwrap().unwrap().attachments.len(), 1);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn channels_from_before_show_their_name() {
        // A workspace from before display names, with a channel.
        let folder = std::env::temp_dir().join(format!("polybius-display-names-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("workspace.db").to_string_lossy().into_owned();
        {
            let db = Db::open_before(&path, 23).await.unwrap();
            db.conn()
                .await
                .execute_batch(
                    "INSERT INTO users (username, display_name, password_hash, is_admin, created_at)
                     VALUES ('ada', 'Ada', '!', 1, 0);
                     INSERT INTO channels (kind, name, created_by, created_at) VALUES ('channel', 'polybius', 1, 0);
                     INSERT INTO channels (kind, name, created_by, created_at) VALUES ('direct', '', 1, 0);",
                )
                .await
                .unwrap();
        }
        // Its slug stays, and its display name starts as the same.
        let db = Db::open(&path).await.unwrap();
        let channel = channel_by_id(&db, crate::ids::c(1)).await.unwrap().unwrap();
        assert_eq!((channel.name.as_str(), channel.display_name.as_str()), ("polybius", "polybius"));
        let direct = channel_by_id(&db, crate::ids::c(2)).await.unwrap().unwrap();
        assert_eq!((direct.name.as_str(), direct.display_name.as_str()), ("", ""));
        drop(db);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[tokio::test]
    async fn a_settled_request_keeps_its_record_when_its_cards_are_deleted() {
        let (state, data, users) = crate::agent_tools::tests::workspace("cards-deleted").await;
        let (ada, agent) = (&users[0], &users[3]);
        let (first, copy) = (crate::ids::m(20), crate::ids::m(21));
        let (proposal, its_copy) = (crate::ids::m(22), crate::ids::m(23));
        // A question the agent asked of two people, a card in each of their conversations with it, answered by Ada
        // (what she answered kept with the request, the picks gone with the answer); and a proposal for #team's
        // instructions, denied, its two cards elsewhere than #team.
        state
            .db
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO messages (id, channel_id, author_id, body, created_at) VALUES
                     ('{first}', '{c4}', '{k}', 'Which one?', 900001), ('{copy}', '{c1}', '{k}', 'Which one?', 900002),
                     ('{proposal}', '{c4}', '{k}', 'May I?', 900003), ('{its_copy}', '{c1}', '{k}', 'May I?', 900004);
                 INSERT INTO agent_requests (message_id, request_id, kind, tool, action, summary, deciders, state,
                                             decided_by, decided_at, created_at, agent_id, asked_by, asked_in, result,
                                             channel_id)
                 VALUES ('{first}', '{first}', 'questions', 'ask', 'Ask', '', 'people', 'answered', '{ada}', 5, 1, '{k}',
                         '{ada}', '{c1}', '[[1]]', NULL),
                        ('{copy}', '{first}', 'questions', 'ask', 'Ask', '', 'people', 'answered', '{ada}', 5, 1, '{k}',
                         '{ada}', '{c1}', '[[1]]', NULL),
                        ('{proposal}', '{proposal}', 'channel-instructions', 'AGENTS.md', 'Change #team''s AGENTS.md',
                         '', 'leads', 'denied', '{ada}', 6, 2, '{k}', '{ada}', '{c1}', NULL, '{c3}'),
                        ('{its_copy}', '{proposal}', 'channel-instructions', 'AGENTS.md', 'Change #team''s AGENTS.md',
                         '', 'leads', 'denied', '{ada}', 6, 2, '{k}', '{ada}', '{c1}', NULL, '{c3}');",
                c1 = c(1),
                c3 = c(3),
                c4 = c(4),
                k = agent.id,
                ada = ada.id,
            ))
            .await
            .unwrap();
        let count = async |sql: &str| -> i64 {
            let conn = state.db.conn().await;
            let mut rows = conn.query(sql, ()).await.unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        let kept = async |id: Id| crate::approvals::of_agent(&state.db, agent.id, Some(id), 10).await.unwrap();
        // One copy deleted: the other still shows the request, and its row is the one read.
        remove_message(&state.db, &state.layout.files(), first).await.unwrap();
        assert_eq!(count(&format!("SELECT COUNT(*) FROM agent_requests WHERE request_id = '{first}'")).await, 1);
        let read = kept(first).await;
        assert_eq!(read.len(), 1);
        assert_eq!((read[0].id, read[0].state.as_str()), (first, "answered"));
        // The last one deleted: the request's record stays, who answered it, when, and what.
        remove_message(&state.db, &state.layout.files(), copy).await.unwrap();
        assert_eq!(count("SELECT COUNT(*) FROM messages WHERE id IN (SELECT message_id FROM agent_requests)").await, 2);
        assert_eq!(count(&format!("SELECT COUNT(*) FROM agent_requests WHERE request_id = '{first}'")).await, 1);
        let read = kept(first).await;
        assert_eq!(read.len(), 1);
        let answered = (read[0].id, read[0].state.as_str(), read[0].decided_by.as_deref(), read[0].decided_at);
        assert_eq!(answered, (first, "answered", Some("Ada"), Some(5)));
        assert_eq!((read[0].asked_in, read[0].result.as_deref()), (c(1), Some("[[1]]")));
        // A proposal whose cards are all gone still says which channel it was for.
        for card in [proposal, its_copy] {
            remove_message(&state.db, &state.layout.files(), card).await.unwrap();
        }
        let read = kept(proposal).await;
        assert_eq!((read.len(), read[0].state.as_str()), (1, "denied"));
        let whole = crate::approvals::whole(&state.db, &read[0], &users).await.unwrap();
        assert_eq!(whole.get("channel"), Some(&serde_json::Value::from("#team")));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_thread_holding_a_card_still_waiting_is_kept_whole() {
        let (state, data, users) = crate::agent_tools::tests::workspace("card-in-thread").await;
        let (ada, agent) = (&users[0], &users[3]);
        let (root, card) = (crate::ids::m(30), crate::ids::m(31));
        // A thread in #general whose reply is a card from before cards moved into direct conversations, still waiting.
        state
            .db
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO messages (id, channel_id, author_id, thread_root, body, created_at) VALUES
                     ('{root}', '{c1}', '{ada}', NULL, 'Can you?', 900001),
                     ('{card}', '{c1}', '{k}', '{root}', 'May I?', 900002);
                 INSERT INTO agent_requests (message_id, request_id, kind, tool, action, summary, deciders, state,
                                             created_at, agent_id, asked_by, asked_in)
                 VALUES ('{card}', '{card}', 'instructions', 'AGENTS.md', 'Change AGENTS.md', '', 'heads', 'pending', 1,
                         '{k}', '{ada}', '{c1}');
                 INSERT INTO instructions_proposals (request_id, base, content) VALUES ('{card}', NULL, 'Be kind.');",
                c1 = c(1),
                k = agent.id,
                ada = ada.id,
            ))
            .await
            .unwrap();
        // The thread it is in cannot be deleted, by a head either (the card itself can: that withdraws it, see the
        // questions' tests).
        let delete = async |id: Id| delete_message(State(state.clone()), CurrentUser(ada.clone()), Path(Named::Id(id))).await;
        assert!(matches!(delete(root).await, Err(ApiError::Conflict(_))));
        assert!(message_by_id(&state.db, root).await.unwrap().is_some());
        // Taken off below those checks all the same, it leaves no request waiting with no card to decide it on, nor
        // its proposal.
        take_off_message(&state.db, root).await.unwrap();
        let conn = state.db.conn().await;
        for table in ["agent_requests", "instructions_proposals"] {
            let mut rows = conn.query(format!("SELECT COUNT(*) FROM {table}"), ()).await.unwrap();
            assert_eq!(rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap(), 0, "{table}");
        }
        drop(conn);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
