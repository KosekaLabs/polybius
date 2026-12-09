//! Archiving and deleting channels. A channel's leads, and the heads, archive it; only the heads bring it back or
//! delete it. An archived channel keeps everything (its messages, its files, its repository, its data folder), but no
//! one is in it any more, so no one sees it listed: who was in it is kept, with when, and the agent leaves it (its
//! work there stops, and it no longer has a copy of it), and it leaves the channels' order. A head brings it back from
//! the settings, alone in it at first as its lead, inviting back whom they choose, at the end of the order. Deleting a
//! channel removes it for good: its messages and their files, its drafts and read marks, its repository, its data
//! folder and the agent's copies of it. The backups made before still hold it.
//!
//! The heads may let an agent read archived channels (`agent_archived_{agent}`: none, the default; all; or only those
//! listed): their repositories, read only in its container (never a copy, never a commit), and their messages, through
//! its `read` tool, whoever asks. People never do.

use polybius_protocol::words::words;
use std::time::Duration;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use polybius_protocol::{
    ArchivedAccess, ArchivedChannel, ArchivedReading, Channel, ChannelKind, DeleteChannel, Event, FormerMember, Id, Kind, Named,
    Role, Unarchive, User,
    access::{Act, Standing},
};

use crate::{db::RowIds, 
    AppState,
    auth::CurrentUser,
    chat::{audience, channel_by_id},
    db::{Db, now},
    error::{ApiError, ApiResult, to_completion},
};

/// How long a deletion waits for the agent's work in the channel to end, before it removes the channel all the same (an
/// archive, or an agent taken out of a channel, waits as long in the background).
pub(crate) const WORK_ENDS_WITHIN: Duration = Duration::from_secs(30);

/// Refuses anyone who may not do `act` (an act of the workspace: a head's), saying who may.
fn heads_only(me: &User, act: Act) -> ApiResult<()> {
    crate::access::require_role(me, act)
}

/// Those told the list of archived channels changed: the heads, and `also` (who changed it).
async fn told_archived(state: &AppState, also: Id) -> Vec<Id> {
    let mut told: Vec<Id> = crate::access::heads(&state.db).await.unwrap_or_default().iter().map(|h| h.id).collect();
    if !told.contains(&also) {
        told.push(also);
    }
    told
}

/// The channel `id` (not a direct conversation), archived or not.
async fn channel_of(db: &Db, id: Id) -> ApiResult<Channel> {
    channel_by_id(db, id)
        .await?
        .filter(|c| c.kind == ChannelKind::Channel)
        .ok_or_else(|| ApiError::NotFound("This channel does not exist.".into()))
}

/// Who was in the channel `id` when it was archived at `archived_at`, by when they joined.
pub(crate) async fn former_members(db: &Db, id: Id, archived_at: i64) -> ApiResult<Vec<FormerMember>> {
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            "SELECT user_id, joined_at, archived_at FROM former_members WHERE channel_id = ?1 AND archived_at = ?2
             ORDER BY joined_at, user_id",
            (id, archived_at),
        )
        .await?;
    let mut former = Vec::new();
    while let Some(row) = rows.next().await? {
        former.push(FormerMember { user_id: row.id(0)?, joined_at: row.get(1)?, archived_at: row.get(2)? });
    }
    Ok(former)
}

/// Ends a transaction begun on `conn`: kept if `done` went well, else taken back whole.
async fn finish(conn: &turso::Connection, done: Result<(), turso::Error>) -> ApiResult<()> {
    match done {
        Ok(()) => {
            conn.execute("COMMIT", ()).await?;
            Ok(())
        }
        Err(e) => {
            let _ = conn.execute("ROLLBACK", ()).await;
            Err(e.into())
        }
    }
}

/// Tells the channel's people that it is gone from their sidebars (what they were writing there goes with it), and the
/// admin `admin` that the archived channels changed.
async fn tell_gone(state: &AppState, channel: &Channel, by: Id) {
    for member in &channel.members {
        let told = state.live.drafts(|d| d.left(*member, channel.id));
        crate::drafts::tell(state, told);
    }
    state.live.send(Some(channel.members.clone()), Event::ChannelLeft { channel_id: channel.id });
    state.live.send(Some(told_archived(state, by).await), Event::ArchivedChanged);
}

/// Archives the channel `id`, as `me` (one of its leads, or a head): everyone in it is taken out (who they were is
/// kept, with when), it is listed for no one, and the agent's work there stops. Everything else stays. Answers it as it
/// was.
pub async fn archive(state: &AppState, me: &User, id: Id) -> ApiResult<Channel> {
    let channel = {
        let _gate = state.writes.lock().await;
        let channel = channel_of(&state.db, id).await?;
        let standing = Standing::of(me);
        if !standing.head() && (!channel.members.contains(&me.id) || channel.archived_at.is_some()) {
            return Err(ApiError::NotFound("This channel does not exist.".into()));
        }
        crate::access::require_for(&standing, Act::ArchiveChannel, &channel)?;
        if channel.archived_at.is_some() {
            return Err(ApiError::Conflict("This channel is archived already.".into()));
        }
        let at = now();
        let conn = state.db.conn().await;
        conn.execute("BEGIN", ()).await?;
        let done = async {
            conn.execute(
                "INSERT OR REPLACE INTO former_members (channel_id, user_id, joined_at, archived_at)
                 SELECT channel_id, user_id, joined_at, ?2 FROM members WHERE channel_id = ?1",
                (id, at),
            )
            .await?;
            conn.execute("DELETE FROM members WHERE channel_id = ?1", [id]).await?;
            conn.execute("UPDATE channels SET archived_at = ?2 WHERE id = ?1", (id, at)).await?;
            Ok(())
        }
        .await;
        finish(&conn, done).await?;
        channel
    };
    crate::order::take_out(&state.db, id).await;
    tell_gone(state, &channel, me.id).await;
    // What was asked of the agent there is forgotten now; its work under way stops in the background, coming in onto a
    // branch of the channel's repository as any stopped work does. Nothing is posted there any more: no one is in it.
    crate::pending::forget_channel(&state.db, id).await;
    let (state, who, members) = (state.clone(), me.display_name.clone(), channel.members.clone());
    tokio::spawn(async move {
        // (Its members, as they were: its rows hold none any more.)
        crate::work::leave_channel(&state, id, &members, false, &who, WORK_ENDS_WITHIN).await;
        // (Its rows say it is archived already: a container made anew from now on shows it no more.)
        for member in members {
            crate::work::membership_changed(&state, member).await;
        }
    });
    tracing::info!("{} archived the channel {id}", me.username);
    Ok(channel)
}

/// Brings the archived channel `id` back, as the head `me`: listed again, with them in it as its lead, and those of its
/// former members `reinvite` names, its slug in line with its name (`slugs::follow`). No one else comes back: the
/// others are invited back by hand, if at all.
pub async fn unarchive(state: &AppState, me: &User, id: Id, reinvite: &[Id]) -> ApiResult<Channel> {
    heads_only(me, Act::UnarchiveChannel)?;
    // (What its slug's move stops at, read before the writes, so that no one posting waits for it: see `slugs::Tips`.)
    let archived = channel_of(&state.db, id).await?;
    let why = crate::slugs::Why::Aligned;
    let tips = match archived.display_name.as_str() {
        "" => None,
        name => crate::slugs::tips_for(state, &archived, name, why).await.unwrap_or_else(|e| {
            tracing::error!("Could not read what the slug of #{} would follow: {e:?}", archived.name);
            None
        }),
    };
    let channel = {
        let _gate = state.writes.lock().await;
        let channel = channel_of(&state.db, id).await?;
        let Some(archived_at) = channel.archived_at else {
            return Err(ApiError::Conflict("This channel is not archived.".into()));
        };
        let former = former_members(&state.db, id, archived_at).await?;
        let mut members = vec![me.id];
        for user_id in reinvite {
            if !former.iter().any(|f| f.user_id == *user_id) {
                return Err(ApiError::BadRequest("Only its former members are invited back with a channel.".into()));
            }
            if !members.contains(user_id) {
                members.push(*user_id);
            }
        }
        let at = now();
        let conn = state.db.conn().await;
        conn.execute("BEGIN", ()).await?;
        let done = async {
            conn.execute("UPDATE channels SET archived_at = NULL WHERE id = ?1", [id]).await?;
            for user_id in &members {
                let role = if *user_id == me.id { Role::Lead } else { Role::Member };
                conn.execute(
                    "INSERT OR IGNORE INTO members (channel_id, user_id, joined_at, role) VALUES (?1, ?2, ?3, ?4)",
                    (id, *user_id, at, role.id()),
                )
                .await?;
            }
            Ok(())
        }
        .await;
        finish(&conn, done).await?;
        drop(conn);
        // Its slug comes in line with its name, as every channel's is: archived, it held its slug, but another may have
        // taken its name meanwhile (see `slugs`). What follows is said in its log; it is back whatever comes of it.
        let restored = channel_by_id(&state.db, id).await?.ok_or(ApiError::Internal)?;
        if !restored.display_name.is_empty()
            && let Err(e) = crate::slugs::follow(state, &restored, &restored.display_name, why, "Polybius", tips).await
        {
            tracing::error!("Could not bring the slug of #{} in line with its name: {e:?}", restored.name);
        }
        channel_by_id(&state.db, id).await?.ok_or(ApiError::Internal)?
    };
    // It comes back at the end of the channels' order.
    crate::order::put_last(state, id, &channel.members).await;
    state.live.send(audience(&channel), Event::ChannelUpdated(channel.clone()));
    state.live.send(Some(told_archived(state, me.id).await), Event::ArchivedChanged);
    // An agent invited back has its channel again.
    for member in &channel.members {
        crate::work::membership_changed(state, *member).await;
    }
    tracing::info!("{} brought the channel {id} back", me.username);
    Ok(channel)
}

/// Deletes the channel `id` for good, archived or not, as the head `me`: its messages and their files, its pull
/// requests, the agent's records there, the drafts and read marks, the files people pinned or opened there, who was
/// and is in it, its repository with what lies beside it, its picture, its data folder, and the agent's copies of it.
/// The agent's work there is stopped first, and nothing is posted about it. What its agents asked about it and still
/// waits (a proposal for its instructions, commits held in it) is settled as outdated once its rows are gone (see
/// `approvals::settle_about_gone`). The backups made before still hold it. Answers it as it was.
///
/// Should its rows fail to go (all of them go together, or none), the channel stays as it was, files included, and so
/// do what was asked of its agents there and their copies of it (on disk, as they were; their sessions let go of
/// them, nothing of them brought in). What was stopped stays stopped: their pieces of work and jobs there, and what
/// their containers showed of it, until those are made anew showing it again, once they are idle.
pub async fn delete(state: &AppState, me: &User, id: Id) -> ApiResult<Channel> {
    heads_only(me, Act::DeleteChannel)?;
    // Nothing the agent does there lands in what goes. (Who is in it now: an archived channel's were taken out of it
    // as it was archived.)
    let members = crate::chat::channel_by_id(&state.db, id).await.ok().flatten().map(|c| c.members).unwrap_or_default();
    crate::work::leave_channel(state, id, &members, true, &me.display_name, WORK_ENDS_WITHIN).await;
    let deleted: ApiResult<Channel> = async {
        let _gate = state.writes.lock().await;
        // (Read again: deleted meanwhile, it is gone already.)
        let channel = channel_of(&state.db, id).await?;
        // Nothing writes in its repository meanwhile (what is being written there is dropped with it).
        let lock = state.git.push_lock(id);
        let _held = lock.lock().await;
        let conn = state.db.conn().await;
        conn.execute("BEGIN", ()).await?;
        let mut attachments = Vec::new();
        let done = async {
            // (Its files' rows go with the rest; the files themselves once that is in.)
            attachments = crate::files::take_off_channel(&conn, id).await?;
            let in_channel = "SELECT id FROM messages WHERE channel_id = ?1";
            let pulls = "SELECT id FROM pull_requests WHERE channel_id = ?1";
            // (The cards of requests among its messages go as any card does: see `approvals::cards_going`.)
            let cards = crate::approvals::cards_going(in_channel);
            for statement in cards.into_iter().chain([
                format!("DELETE FROM message_edits WHERE message_id IN ({in_channel})"),
                format!("DELETE FROM line_comments WHERE pull_id IN ({pulls})"),
                format!("DELETE FROM line_comments WHERE message_id IN ({in_channel})"),
                format!("DELETE FROM reviews WHERE pull_id IN ({pulls})"),
                "DELETE FROM pull_requests WHERE channel_id = ?1".into(),
                "DELETE FROM messages WHERE channel_id = ?1".into(),
                "DELETE FROM agent_sessions WHERE channel_id = ?1".into(),
                "DELETE FROM agent_posts WHERE channel_id = ?1".into(),
                "DELETE FROM agent_pending WHERE channel_id = ?1".into(),
                "DELETE FROM agent_answered WHERE channel_id = ?1".into(),
                "DELETE FROM agent_branches WHERE channel_id = ?1".into(),
                // (Work asked here that went onto another channel's branch stays listed there, asked nowhere now.)
                "UPDATE agent_branches SET place_channel = '', place_thread = '' WHERE place_channel = ?1".into(),
                "DELETE FROM drafts WHERE channel_id = ?1".into(),
                "DELETE FROM reads WHERE channel_id = ?1".into(),
                "DELETE FROM pinned_files WHERE channel_id = ?1".into(),
                "DELETE FROM recent_files WHERE channel_id = ?1".into(),
                "DELETE FROM members WHERE channel_id = ?1".into(),
                "DELETE FROM former_members WHERE channel_id = ?1".into(),
                "DELETE FROM repositories WHERE channel_id = ?1".into(),
                "DELETE FROM channels WHERE id = ?1".into(),
            ]) {
                conn.execute(&statement, [id]).await?;
            }
            Ok(())
        }
        .await;
        finish(&conn, done).await?;
        drop(conn);
        crate::files::remove_stored(&state.layout.files(), &attachments).await;
        forget_in_access(&state.db, id).await;
        crate::agent_access::forget_channel(state, id).await;
        // (Its messages are no one's words any more, for the suggestions.)
        state.live.words(|w| w.forget_place(id));
        // Its repository, with the drafts and icons kept beside it in its folder; its picture.
        let repository = state.git.path_of(id);
        if repository.exists()
            && let Err(e) = tokio::fs::remove_dir_all(&repository).await
        {
            tracing::error!("The repository of the deleted channel {id} could not be removed: {e}");
        }
        let _ = tokio::fs::remove_file(crate::chat::picture_path(state, id)).await;
        Ok(channel)
    }
    .await;
    let channel = match deleted {
        Ok(channel) => channel,
        Err(e) => {
            // (Still there: what its agents' containers showed of it was taken away, and their copies let go of. Their
            // containers are made anew showing it again once they are idle.)
            tracing::error!("The channel {id} could not be deleted, so its agents have it again: {e}");
            for member in &members {
                crate::work::membership_changed(state, *member).await;
            }
            return Err(e);
        }
    };
    crate::order::take_out(&state.db, id).await;
    // What its agents asked about it, docked in people's conversations, no longer applies: settled, each agent told.
    crate::approvals::settle_about_gone(state).await;
    crate::work::forget_copies(state, &channel).await;
    crate::channel_data::forget(&state.layout, &channel).await;
    // The agents that had it change their channels only now, its rows gone, so no container made anew shows it: those
    // in it, and with an archived one (whose members were let go of), every agent, as one may have been let read it.
    let agents: Vec<Id> = if channel.archived_at.is_some() {
        crate::agents::all(state).await.into_iter().map(|a| a.id).collect()
    } else {
        channel.members.clone()
    };
    for agent in agents {
        crate::work::membership_changed(state, agent).await;
    }
    tell_gone(state, &channel, me.id).await;
    tracing::info!("{} deleted the channel {id} ({})", me.username, channel.name);
    Ok(channel)
}

/// The setting that holds which archived channels the agent `agent` may read.
fn access_key(agent: Id) -> String {
    format!("agent_archived_{agent}")
}

/// Which archived channels the agent `agent` may read, as the admin set it (none until then).
/// (None where it cannot be read: see `stored_access` for what tells that apart.)
pub async fn agent_access(db: &Db, agent: Id) -> ArchivedAccess {
    stored_access(db, agent).await.unwrap_or_default()
}

/// Which archived channels the agent `agent` may read, as the admin set it (none until then), or why that could not be
/// read.
async fn stored_access(db: &Db, agent: Id) -> ApiResult<ArchivedAccess> {
    let stored = crate::db::setting(db, &access_key(agent)).await?.unwrap_or_default();
    Ok(match stored.as_str() {
        "all" => ArchivedAccess { reads: ArchivedReading::All, channels: Vec::new() },
        only if only.starts_with("only:") => ArchivedAccess {
            reads: ArchivedReading::Only,
            channels: only["only:".len()..]
                .split(',')
                .filter_map(|id| Named::parse(id.trim()))
                .map(|named| named.id(Kind::Channel))
                .collect(),
        },
        _ => ArchivedAccess::default(),
    })
}

/// The archived channels the agent `agent` reads: those the admin lets it read. (Whether it may pass on what they hold
/// to whoever asks is its to check.) An error where what it may read, or the archived channels, could not be read: never
/// told as its reading none, which would take them from what it reaches.
pub async fn readable_archived(state: &AppState, agent: Id) -> ApiResult<Vec<Channel>> {
    let access = stored_access(&state.db, agent).await?;
    if access.reads == ArchivedReading::None {
        return Ok(Vec::new());
    }
    let archived = crate::chat::archived_channels(&state.db).await?;
    Ok(archived.into_iter().filter(|c| access.reads == ArchivedReading::All || access.channels.contains(&c.id)).collect())
}

/// Forgets a channel deleted from what each agent may read of the archived ones, so nothing of it stays there.
async fn forget_in_access(db: &Db, id: Id) {
    let keys: Vec<String> = {
        let conn = db.conn().await;
        let Ok(mut rows) = conn.query("SELECT key FROM settings WHERE key LIKE 'agent_archived_%'", ()).await else {
            return;
        };
        let mut keys = Vec::new();
        while let Ok(Some(row)) = rows.next().await {
            if let Ok(key) = row.get::<String>(0) {
                keys.push(key);
            }
        }
        keys
    };
    for key in keys {
        let Some(agent) = key.strip_prefix("agent_archived_").and_then(|a| a.parse::<Id>().ok()) else { continue };
        let mut access = agent_access(db, agent).await;
        if access.channels.contains(&id) {
            access.channels.retain(|c| *c != id);
            if let Err(e) = keep_access(db, agent, &access).await {
                tracing::error!("Could not forget the deleted channel {id} in what agent {agent} reads: {e:?}");
            }
        }
    }
}

/// Keeps which archived channels the agent `agent` may read.
async fn keep_access(db: &Db, agent: Id, access: &ArchivedAccess) -> ApiResult<()> {
    let value = match access.reads {
        ArchivedReading::None => None,
        ArchivedReading::All => Some("all".to_owned()),
        ArchivedReading::Only => {
            Some(format!("only:{}", access.channels.iter().map(Id::to_string).collect::<Vec<_>>().join(",")))
        }
    };
    crate::db::set_setting(db, &access_key(agent), value.as_deref()).await
}

/// The agent `id`, for a head: refused to anyone else, not found if it is not an agent.
async fn agent_for(state: &AppState, me: &User, id: Id) -> ApiResult<User> {
    heads_only(me, Act::ManageAgent)?;
    crate::auth::user_by_id(&state.db, id)
        .await?
        .filter(|u| u.is_agent)
        .ok_or_else(|| ApiError::NotFound("There is no such agent.".into()))
}

/// `GET /api/agents/{id}/archived`: which archived channels an agent may read (the admin only).
pub async fn view_access(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
) -> ApiResult<Json<ArchivedAccess>> {
    let agent = agent_for(&state, &me, id).await?;
    Ok(Json(agent_access(&state.db, agent.id).await))
}

/// `PUT /api/agents/{id}/archived`: the admin chooses which archived channels an agent may read: none, all, or only
/// those listed (each an archived channel). It applies from the agent's next piece of work.
pub async fn edit_access(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Json(form): Json<ArchivedAccess>,
) -> ApiResult<Json<ArchivedAccess>> {
    let agent = agent_for(&state, &me, id).await?;
    let mut access = ArchivedAccess { reads: form.reads, channels: Vec::new() };
    if form.reads == ArchivedReading::Only {
        let archived = crate::chat::archived_channels(&state.db).await?;
        for channel in form.channels {
            if !archived.iter().any(|c| c.id == channel) {
                return Err(ApiError::BadRequest(
                    words("Channel {channel} is not an archived channel.").with("channel", channel),
                ));
            }
            if !access.channels.contains(&channel) {
                access.channels.push(channel);
            }
        }
    }
    keep_access(&state.db, agent.id, &access).await?;
    Ok(Json(agent_access(&state.db, agent.id).await))
}

/// `GET /api/channels/archived`: the archived channels, the latest archived first, each with who was in it (the admin
/// only).
pub async fn list(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<Vec<ArchivedChannel>>> {
    heads_only(&me, Act::SeeArchived)?;
    let mut listed = Vec::new();
    for channel in crate::chat::archived_channels(&state.db).await? {
        let former_members = former_members(&state.db, channel.id, channel.archived_at.unwrap_or_default()).await?;
        listed.push(ArchivedChannel { channel, former_members });
    }
    listed.sort_by_key(|a| std::cmp::Reverse(a.channel.archived_at));
    Ok(Json(listed))
}

/// `POST /api/channels/{id}/archive`: one of its leads, or a head, archives a channel.
pub async fn archive_channel(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
) -> ApiResult<StatusCode> {
    let id = id.id(polybius_protocol::Kind::Channel);
    to_completion(async move { archive(&state, &me, id).await.map(|_| StatusCode::NO_CONTENT) }).await
}

/// `POST /api/channels/{id}/unarchive`: a head brings an archived channel back, inviting back the former members
/// chosen.
pub async fn unarchive_channel(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
    Json(form): Json<Unarchive>,
) -> ApiResult<Json<Channel>> {
    let id = id.id(polybius_protocol::Kind::Channel);
    to_completion(async move { unarchive(&state, &me, id, &form.reinvite).await.map(Json) }).await
}

/// `DELETE /api/channels/{id}`: a head deletes a channel, having typed its display name to confirm.
pub async fn delete_channel(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
    Json(form): Json<DeleteChannel>,
) -> ApiResult<StatusCode> {
    let id = id.id(polybius_protocol::Kind::Channel);
    heads_only(&me, Act::DeleteChannel)?;
    let channel = channel_of(&state.db, id).await?;
    if form.confirm.trim() != channel.shown_name() {
        return Err(ApiError::BadRequest(
            words("Type the channel's name, {name}, to delete it.").with("name", channel.shown_name()),
        ));
    }
    to_completion(async move { delete(&state, &me, id).await.map(|_| StatusCode::NO_CONTENT) }).await
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use polybius_protocol::{EditChannel, NewMessage};

    use super::*;

    use crate::ids::{c, m, u};
    use crate::chat::{accessible_channel, all_channels, make_channel};

    fn me(who: &User) -> CurrentUser {
        CurrentUser(who.clone())
    }

    /// What one table holds for a channel.
    async fn count(state: &AppState, table: &str, id: Id) -> i64 {
        let conn = state.db.conn().await;
        let mut rows = conn.query(format!("SELECT COUNT(*) FROM {table} WHERE channel_id = ?1"), [id]).await.unwrap();
        rows.next().await.unwrap().unwrap().get(0).unwrap()
    }

    /// The channels a party sees listed.
    async fn listed(state: &AppState, who: &User) -> Vec<Id> {
        let Json(workspace) = crate::chat::workspace(State(state.clone()), me(who)).await.unwrap();
        workspace.channels.iter().map(|c| c.id).collect()
    }

    /// `by` makes `user` a lead of the channel `id`.
    async fn make_lead(state: &AppState, by: &User, id: Id, user: Id) -> ApiResult<Json<polybius_protocol::Channel>> {
        let access = crate::access::tests::as_access(state, by).await;
        crate::access::grant_lead(State(state.clone()), access, Path((polybius_protocol::Named::Id(id), user))).await
    }

    async fn post(state: &AppState, who: &User, id: Id, body: &str) -> polybius_protocol::MessageAt {
        let form = NewMessage { body: body.into(), thread_root: None, attachments: Vec::new(), anchor: None };
        crate::chat::post_as(state, id, who, form).await.unwrap().0.at()
    }

    #[tokio::test]
    async fn leads_archive_and_only_heads_bring_back_and_delete() {
        let (state, data, users) = crate::deploy::tests::people("archive-roles").await;
        let (ada, bo, cy, claude) = (&users[0], &users[1], &users[2], &users[3]);
        let channel = make_channel(&state, ada, "Design", "", None, vec![bo.id, cy.id, claude.id]).await.unwrap();
        let other = make_channel(&state, ada, "Plans", "", None, vec![bo.id]).await.unwrap();
        let id = channel.id;
        let _ = make_lead(&state, ada, id, bo.id).await.unwrap();
        // A member and the agent do not archive it; someone outside a channel does not even find it.
        for who in [cy, claude] {
            assert!(matches!(archive(&state, who, id).await, Err(ApiError::Forbidden(_))));
        }
        assert!(matches!(archive(&state, cy, other.id).await, Err(ApiError::NotFound(_))));
        // Nor do they, or a lead, delete one or see the archived ones.
        for who in [bo, cy, claude] {
            let refused =
                delete_channel(State(state.clone()), me(who), Path(polybius_protocol::Named::Id(id)), Json(DeleteChannel { confirm: "Design".into() }));
            assert!(matches!(refused.await, Err(ApiError::Forbidden(_))));
            assert!(matches!(list(State(state.clone()), me(who)).await, Err(ApiError::Forbidden(_))));
        }
        // Bo, one of its leads, archives it; the heads are told the archived channels changed.
        let mut heard = state.live.listen();
        archive(&state, bo, id).await.unwrap();
        let told = heard.drain();
        let archived = told.iter().find(|(_, e)| *e == Event::ArchivedChanged).and_then(|(to, _)| to.clone());
        assert_eq!(archived, Some(vec![ada.id, bo.id]));
        assert!(matches!(archive(&state, ada, id).await, Err(ApiError::Conflict(_))));
        // Only a head brings it back, alone in it as its lead.
        assert!(matches!(unarchive(&state, bo, id, &[]).await, Err(ApiError::Forbidden(_))));
        let refused = unarchive_channel(State(state.clone()), me(claude), Path(polybius_protocol::Named::Id(id)), Json(Unarchive::default())).await;
        assert!(matches!(refused, Err(ApiError::Forbidden(_))));
        assert!(channel_of(&state.db, id).await.unwrap().archived_at.is_some());
        let back = unarchive(&state, ada, id, &[]).await.unwrap();
        assert_eq!((back.members, back.leads), (vec![ada.id], vec![ada.id]));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_channels_last_lead_never_leaves_it_and_only_a_head_takes_a_head_out() {
        let (state, data, users) = crate::deploy::tests::people("archive-leave").await;
        let (ada, bo, cy) = (&users[0], &users[1], &users[2]);
        let channel = make_channel(&state, ada, "Design", "", None, vec![bo.id, cy.id]).await.unwrap();
        let id = channel.id;
        let remove =
            |who: &User, user: Id| crate::chat::remove_member(State(state.clone()), me(who), Path((Named::Id(id), user)));
        // Ada, its last lead, does not leave it; Bo, a lead but no head, does not take her out.
        assert!(matches!(remove(ada, ada.id).await, Err(ApiError::BadRequest(_))));
        let _ = make_lead(&state, ada, id, bo.id).await.unwrap();
        assert!(matches!(remove(bo, ada.id).await, Err(ApiError::Forbidden(_))));
        assert!(channel_by_id(&state.db, id).await.unwrap().unwrap().members.contains(&ada.id));
        // With another lead, Ada leaves; Bo is its last lead then, and stays.
        assert!(remove(ada, ada.id).await.is_ok());
        assert!(matches!(remove(bo, bo.id).await, Err(ApiError::BadRequest(_))));
        // A head out of it still takes someone out (from the settings); the others still leave, as before.
        assert!(remove(ada, cy.id).await.is_ok());
        assert_eq!(channel_by_id(&state.db, id).await.unwrap().unwrap().members, [bo.id]);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn an_archived_channel_keeps_everything_but_its_people() {
        let (state, data, users) = crate::deploy::tests::people("archive-keeps").await;
        let (ada, bo, cy, claude) = (&users[0], &users[1], &users[2], &users[3]);
        let channel = make_channel(&state, ada, "Design", "", None, vec![bo.id, claude.id]).await.unwrap();
        let other = make_channel(&state, ada, "General", "", None, vec![bo.id, cy.id]).await.unwrap();
        let id = channel.id;
        let said = post(&state, bo, id, "Hello").await.id;
        crate::pending::accept(&state.db, said, (id, Some(said)), bo.id, u(0)).await;
        let mut heard = state.live.listen();
        archive(&state, ada, id).await.unwrap();

        // No one is in it, no one sees it listed or reaches it, and it is told to those who were in it.
        let archived = channel_of(&state.db, id).await.unwrap();
        assert!(archived.members.is_empty() && archived.archived_at.is_some());
        for who in [ada, bo, claude] {
            assert!(!listed(&state, who).await.contains(&id));
            assert!(accessible_channel(&state.db, id, who).await.is_err());
        }
        assert_eq!(listed(&state, bo).await, [other.id]);
        assert!(!all_channels(&state.db).await.unwrap().iter().any(|c| c.id == id));
        let events = heard.drain();
        let left = events.iter().find(|(_, e)| *e == Event::ChannelLeft { channel_id: id });
        let told: HashSet<Id> = left.and_then(|(to, _)| to.clone()).unwrap().into_iter().collect();
        assert_eq!(told, [ada.id, bo.id, claude.id].into());
        assert!(events.iter().any(|(to, e)| *to == Some(vec![ada.id]) && *e == Event::ArchivedChanged));
        // No one posts there, nor joins it (the agent bringing its work in, say), nor is it managed.
        let form = NewMessage { body: "Still here?".into(), thread_root: None, attachments: Vec::new(), anchor: None };
        assert!(crate::chat::post_as(&state, id, bo, form).await.is_err());
        assert!(crate::chat::add_member(&state, archived.clone(), claude.id).await.is_err());
        let rename = Json(EditChannel { display_name: Some("Old".into()), ..EditChannel::default() });
        assert!(crate::chat::edit_channel(State(state.clone()), me(ada), Path(polybius_protocol::Named::Id(id)), rename).await.is_err());
        assert!(make_lead(&state, ada, id, bo.id).await.is_err());
        assert_eq!(count(&state, "members", id).await, 0);

        // Its messages and repository stay; who was in it is kept; what was asked of the agent there is forgotten.
        assert_eq!(count(&state, "messages", id).await, 1);
        assert!(state.git.path_of(id).is_dir());
        assert_eq!(count(&state, "agent_pending", id).await, 0);
        let Json(shown) = list(State(state.clone()), me(ada)).await.unwrap();
        let [entry] = shown.as_slice() else { panic!("{shown:?}") };
        assert_eq!(entry.channel.id, id);
        let former: HashSet<Id> = entry.former_members.iter().map(|f| f.user_id).collect();
        assert_eq!(former, [ada.id, bo.id, claude.id].into());
        assert!(entry.former_members.iter().all(|f| Some(f.archived_at) == archived.archived_at));
        // The other channel is as it was.
        assert_eq!(channel_of(&state.db, other.id).await.unwrap().members.len(), 3);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_channel_brought_back_has_the_admin_and_those_invited_back() {
        let (state, data, users) = crate::deploy::tests::people("archive-back").await;
        let (ada, bo, cy, claude) = (&users[0], &users[1], &users[2], &users[3]);
        let channel = make_channel(&state, ada, "Design", "", None, vec![bo.id, cy.id]).await.unwrap();
        let id = channel.id;
        archive(&state, ada, id).await.unwrap();

        // Only its former members come back with it, and only those chosen.
        assert!(matches!(unarchive(&state, ada, id, &[claude.id]).await, Err(ApiError::BadRequest(_))));
        assert!(channel_of(&state.db, id).await.unwrap().archived_at.is_some());
        let Json(back) = unarchive_channel(State(state.clone()), me(ada), Path(polybius_protocol::Named::Id(id)), Json(Unarchive { reinvite: vec![cy.id] }))
            .await
            .unwrap();
        let members: HashSet<Id> = back.members.iter().copied().collect();
        assert_eq!(members, [ada.id, cy.id].into());
        assert!(listed(&state, cy).await.contains(&id));
        assert!(!listed(&state, bo).await.contains(&id));

        // Archived again and brought back with no one chosen, it is listed again, with the admin alone in it.
        archive(&state, ada, id).await.unwrap();
        let mut heard = state.live.listen();
        let back = unarchive(&state, ada, id, &[]).await.unwrap();
        assert_eq!((back.members.as_slice(), back.archived_at), ([ada.id].as_slice(), None));
        assert!(listed(&state, ada).await.contains(&id));
        assert!(!listed(&state, cy).await.contains(&id));
        assert!(all_channels(&state.db).await.unwrap().iter().any(|c| c.id == id));
        let events = heard.drain();
        assert!(events.iter().any(|(to, e)| *to == Some(vec![ada.id]) && *e == Event::ChannelUpdated(back.clone())));
        assert!(events.iter().any(|(to, e)| *to == Some(vec![ada.id]) && *e == Event::ArchivedChanged));
        assert!(matches!(unarchive(&state, ada, id, &[]).await, Err(ApiError::Conflict(_))));
        assert!(list(State(state.clone()), me(ada)).await.unwrap().0.is_empty());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_deleted_channel_is_gone_and_the_others_stay() {
        let (state, data, users) = crate::deploy::tests::people("archive-delete").await;
        let (ada, bo) = (&users[0], &users[1]);
        let doomed = make_channel(&state, ada, "Design", "", None, vec![bo.id]).await.unwrap();
        let kept = make_channel(&state, ada, "General", "", None, vec![bo.id]).await.unwrap();
        let id = doomed.id;
        for channel in [id, kept.id] {
            let said = post(&state, bo, channel, "Hello").await;
            crate::reads::mark(&state, ada.id, &channel_by_id(&state.db, channel).await.unwrap().unwrap(), None, said).await;
            crate::pending::accept(&state.db, said.id, (channel, Some(said.id)), bo.id, u(0)).await;
            state
                .db
                .conn()
                .await
                .execute(
                    "INSERT INTO drafts (user_id, channel_id, thread_root, body, started_at, updated_at)
                     VALUES (?1, ?2, '', 'hm', 0, 0)",
                    (bo.id, channel),
                )
                .await
                .unwrap();
        }
        // The agents' copies of it, beside those of the other channel.
        let root = state.layout.root().to_owned();
        let copy = |inside: &str| root.join(inside);
        let (design, general) = (crate::layout::channel_folder(id), crate::layout::channel_folder(kept.id));
        let gone = [
            format!("channels/{design}/copies/claude"),
            format!("channels/{design}/copies/claude@kept-12"),
            format!("channels/{design}/copies/claude@9-0"),
            format!("channels/{design}/copies/claude@cache"),
            format!("channels/{design}/copies/aria"),
        ];
        let stays = [
            format!("channels/{general}/copies/claude"),
            format!("channels/{general}/copies/claude@kept-12"),
            format!("channels/{general}/copies/claude@9-0"),
            format!("channels/{general}/copies/claude@cache"),
        ];
        for folder in gone.iter().chain(&stays) {
            std::fs::create_dir_all(copy(folder)).unwrap();
        }
        // Work asked in it that went onto the other channel's branch, held there for a card.
        use crate::work::unmerged::{Unmerged, held, record};
        let asked_here = Unmerged {
            channel: kept.id,
            branch: "claude/authorship-1".into(),
            why: crate::work::authorship::HELD.into(),
            files: Vec::new(),
            place: Some((id, None)),
        };
        record(&state, &asked_here).await;
        // Cards from before cards lived in direct conversations, in it: a request decided with a copy in the other
        // channel, one decided with no other copy, and one still waiting with no other copy, each a proposal.
        let (copied, its_copy, alone, waiting) = (m(70), m(71), m(72), m(73));
        state
            .db
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO messages (id, channel_id, author_id, body, created_at) VALUES
                     ('{copied}', '{id}', '{bo}', 'May I?', 9001), ('{its_copy}', '{kept}', '{bo}', 'May I?', 9002),
                     ('{alone}', '{id}', '{bo}', 'May I?', 9003), ('{waiting}', '{id}', '{bo}', 'May I?', 9004);
                 INSERT INTO agent_requests (message_id, request_id, kind, tool, action, summary, deciders, state, created_at)
                 VALUES ('{copied}', '{copied}', 'instructions', 'AGENTS.md', 'Change', '', 'heads', 'denied', 1),
                        ('{its_copy}', '{copied}', 'instructions', 'AGENTS.md', 'Change', '', 'heads', 'denied', 1),
                        ('{alone}', '{alone}', 'instructions', 'AGENTS.md', 'Change', '', 'heads', 'denied', 2),
                        ('{waiting}', '{waiting}', 'instructions', 'AGENTS.md', 'Change', '', 'heads', 'pending', 3);
                 INSERT INTO instructions_proposals (request_id, base, content)
                 VALUES ('{copied}', NULL, 'a'), ('{alone}', NULL, 'b'), ('{waiting}', NULL, 'c');",
                kept = kept.id,
                bo = bo.id,
            ))
            .await
            .unwrap();

        // Its name is typed to confirm, as it is shown.
        let typed = |name: &str| Json(DeleteChannel { confirm: name.into() });
        let refused = delete_channel(State(state.clone()), me(ada), Path(polybius_protocol::Named::Id(id)), typed("design")).await;
        assert!(matches!(refused, Err(ApiError::BadRequest(_))));
        assert!(channel_by_id(&state.db, id).await.unwrap().is_some());
        let mut heard = state.live.listen();
        delete_channel(State(state.clone()), me(ada), Path(polybius_protocol::Named::Id(id)), typed(" Design ")).await.unwrap();

        // Its rows, its repository and the agent's copies of it are gone.
        assert!(channel_by_id(&state.db, id).await.unwrap().is_none());
        for table in ["messages", "members", "reads", "drafts", "agent_pending", "repositories"] {
            assert_eq!(count(&state, table, id).await, 0, "{table}");
        }
        assert!(!state.git.path_of(id).exists());
        for folder in &gone {
            assert!(!copy(folder).exists(), "{folder}");
        }
        assert!(heard.drain().iter().any(|(to, e)| *to == Some(vec![ada.id]) && *e == Event::ArchivedChanged));
        // The other channel keeps all it had (among its messages, the copy of a card).
        for table in ["messages", "members", "reads", "drafts", "agent_pending", "repositories"] {
            let rows = if matches!(table, "messages" | "members" | "reads") { 2 } else { 1 };
            assert_eq!(count(&state, table, kept.id).await, rows, "{table}");
        }
        assert!(state.git.path_of(kept.id).is_dir());
        for folder in &stays {
            assert!(copy(folder).exists(), "{folder}");
        }
        assert_eq!(listed(&state, bo).await, [kept.id]);
        // The work asked in it is still listed where it waits, asked nowhere now.
        assert_eq!(held(&state, kept.id).await, [Unmerged { place: None, ..asked_here }]);
        // Its cards went as any card goes (see `approvals::cards_going`): the request with a copy elsewhere keeps that
        // copy and its proposal, the one decided keeps its record, and the one waiting went whole.
        let rows = async |sql: String| {
            let conn = state.db.conn().await;
            let mut rows = conn.query(sql, ()).await.unwrap();
            rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap()
        };
        for (request, cards, proposals) in [(copied, 1, 1), (alone, 1, 1), (waiting, 0, 0)] {
            let cards_now = rows(format!("SELECT COUNT(*) FROM agent_requests WHERE request_id = '{request}'")).await;
            let proposals_now = rows(format!("SELECT COUNT(*) FROM instructions_proposals WHERE request_id = '{request}'")).await;
            assert_eq!((cards_now, proposals_now), (cards, proposals), "{request}");
        }
        assert_eq!(rows(format!("SELECT COUNT(*) FROM agent_requests WHERE message_id = '{its_copy}'")).await, 1);
        // Gone, it answers as gone; and the next channel never takes its identifier.
        assert!(matches!(delete(&state, ada, id).await, Err(ApiError::NotFound(_))));
        assert!(matches!(archive(&state, ada, id).await, Err(ApiError::NotFound(_))));
        let next = make_channel(&state, ada, "Design", "", None, Vec::new()).await.unwrap();
        assert!(next.id != id && next.id != kept.id);
        assert_eq!(next.name, "design");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// Archived or deleted, a channel is taken away from the containers of the agents who were in it, by its folder:
    /// those of its agents alone, as they were before its rows lost them, and nothing of another channel.
    #[tokio::test]
    async fn a_channel_archived_or_deleted_is_taken_away_from_its_agents_containers() {
        let (state, data, users) = crate::deploy::tests::people("archive-withdraw").await;
        let (ada, bo, claude) = (&users[0], &users[1], &users[3]);
        let design = make_channel(&state, ada, "Design", "", None, vec![bo.id, claude.id]).await.unwrap();
        let garden = make_channel(&state, ada, "Garden", "", None, vec![claude.id]).await.unwrap();
        let other = make_channel(&state, ada, "Other", "", None, vec![claude.id]).await.unwrap();
        let of = |channel: &Channel| crate::withdraw::of_channel(&state.layout, channel);
        let (design_folders, garden_folders) = (of(&design), of(&garden));
        assert!(design_folders[0].ends_with(crate::layout::channel_folder(design.id)));
        // Archived: in the background, once its rows say so.
        archive(&state, ada, design.id).await.unwrap();
        let mut taken = Vec::new();
        for _ in 0..100 {
            taken = crate::work::withdrawn::of(&state);
            if !taken.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(taken, [(claude.id, design.id, design_folders)]);
        // Deleted: before it goes.
        delete(&state, ada, garden.id).await.unwrap();
        assert_eq!(crate::work::withdrawn::of(&state)[1..], [(claude.id, garden.id, garden_folders)]);
        // Deleted once archived: no one is in it any more, and nothing is taken again.
        delete(&state, ada, design.id).await.unwrap();
        assert_eq!(crate::work::withdrawn::of(&state).len(), 2);
        assert!(crate::work::withdrawn::of(&state).iter().all(|(_, channel, _)| *channel != other.id));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn an_archived_channel_can_be_deleted() {
        let (state, data, users) = crate::deploy::tests::people("archive-then-delete").await;
        let ada = &users[0];
        let channel = make_channel(&state, ada, "Old", "", None, Vec::new()).await.unwrap();
        archive(&state, ada, channel.id).await.unwrap();
        delete(&state, ada, channel.id).await.unwrap();
        assert_eq!(count(&state, "former_members", channel.id).await, 0);
        assert!(list(State(state.clone()), me(ada)).await.unwrap().0.is_empty());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn channels_from_before_keep_all_they_had() {
        // A workspace from before archives, with a channel, its people and its repository.
        let folder = std::env::temp_dir().join(format!("polybius-archive-migration-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("workspace.db").to_string_lossy().into_owned();
        {
            let db = Db::open_before(&path, 27).await.unwrap();
            db.conn()
                .await
                .execute_batch(
                    "INSERT INTO users (username, display_name, password_hash, is_admin, created_at)
                     VALUES ('ada', 'Ada', '!', 1, 0), ('bo', 'Bo', '!', 0, 0);
                     INSERT INTO channels (kind, name, display_name, topic, icon, has_folder, picture, created_by, created_at)
                     VALUES ('channel', 'polybius', 'Polybius', 'The app', 'linear/code', 1, 7, 1, 5);
                     INSERT INTO channels (kind, name, created_by, created_at) VALUES ('direct', '', 1, 6);
                     INSERT INTO members (channel_id, user_id, joined_at, may_manage) VALUES (1, 1, 5, 0), (1, 2, 6, 1);
                     INSERT INTO repositories (channel_id, kind, name, created_by, created_at)
                     VALUES (1, 'hosted', 'polybius', 1, 5);",
                )
                .await
                .unwrap();
        }
        let db = Db::open(&path).await.unwrap();
        let channel = channel_by_id(&db, c(1)).await.unwrap().unwrap();
        assert_eq!(
            (channel.name.as_str(), channel.display_name.as_str(), channel.topic.as_str(), channel.icon.as_deref()),
            ("polybius", "Polybius", "The app", Some("linear/code"))
        );
        assert_eq!((channel.picture, channel.created_by, channel.archived_at), (Some(7), u(1), None));
        let (members, leads): (HashSet<Id>, HashSet<Id>) =
            (channel.members.iter().copied().collect(), channel.leads.iter().copied().collect());
        // (The admin then, and who managed it, lead it now.)
        let both: HashSet<Id> = [1, 2].map(crate::ids::u).into();
        assert_eq!((members, leads), (both.clone(), both));
        assert_eq!(channel.repository.map(|r| r.name), Some("polybius".to_owned()));
        assert_eq!(channel_by_id(&db, c(2)).await.unwrap().unwrap().kind, ChannelKind::Direct);
        drop(db);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[tokio::test]
    async fn the_agent_has_no_copy_of_an_archived_channel() {
        let (state, data, users) = crate::deploy::tests::people("archive-copies").await;
        let (ada, bo, claude) = (&users[0], &users[1], &users[3]);
        let archived = make_channel(&state, ada, "Design", "", None, vec![bo.id, claude.id]).await.unwrap();
        let open = make_channel(&state, ada, "General", "", None, vec![bo.id, claude.id]).await.unwrap();
        archive(&state, ada, archived.id).await.unwrap();
        // Not for the agent, though it was a member: only the open channels it is in.
        let copies = crate::work::copied_channels(&state, claude).await.unwrap();
        let ids: Vec<(Id, bool)> = copies.iter().map(|(c, writable)| (c.id, *writable)).collect();
        assert!(ids.contains(&(open.id, true)) && !ids.iter().any(|(id, _)| *id == archived.id), "{ids:?}");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn the_admin_chooses_which_archived_channels_an_agent_reads() {
        let (state, data, users) = crate::deploy::tests::people("archive-reading").await;
        let (ada, bo, claude) = (&users[0], &users[1], &users[3]);
        let design = make_channel(&state, ada, "Design", "", None, vec![bo.id]).await.unwrap();
        let engine = make_channel(&state, ada, "Engine", "", None, vec![bo.id]).await.unwrap();
        let open = make_channel(&state, ada, "General", "", None, vec![bo.id]).await.unwrap();
        archive(&state, ada, design.id).await.unwrap();
        archive(&state, ada, engine.id).await.unwrap();
        let read = |_asker: &User| {
            let state = state.clone();
            async move { readable_archived(&state, claude.id).await.unwrap().iter().map(|c| c.id).collect::<Vec<_>>() }
        };
        let set = |me: &User, reads, channels: Vec<Id>| {
            let (state, me) = (state.clone(), me.clone());
            async move {
                let form = Json(ArchivedAccess { reads, channels });
                edit_access(State(state), CurrentUser(me), Path(claude.id), form).await.map(|Json(saved)| saved)
            }
        };
        // None until the admin says so.
        assert_eq!(agent_access(&state.db, claude.id).await, ArchivedAccess::default());
        assert!(read(ada).await.is_empty());
        // Only the admin chooses, and only among archived channels.
        assert!(set(bo, ArchivedReading::All, Vec::new()).await.is_err());
        assert!(set(ada, ArchivedReading::Only, vec![open.id]).await.is_err());
        let saved = set(ada, ArchivedReading::Only, vec![design.id, design.id]).await.unwrap();
        assert_eq!(saved, ArchivedAccess { reads: ArchivedReading::Only, channels: vec![design.id] });
        // The agent reads them, whoever asks (it checks what it may pass on to them).
        assert_eq!(read(ada).await, [design.id]);
        assert_eq!(read(bo).await, [design.id]);
        assert_eq!(set(ada, ArchivedReading::All, Vec::new()).await.unwrap().reads, ArchivedReading::All);
        assert_eq!(read(bo).await, [design.id, engine.id]);
        // A channel brought back is no longer one of them; one deleted is forgotten in the lists.
        assert_eq!(set(ada, ArchivedReading::Only, vec![design.id, engine.id]).await.unwrap().channels.len(), 2);
        unarchive(&state, ada, engine.id, &[]).await.unwrap();
        assert_eq!(read(bo).await, [design.id]);
        delete(&state, ada, design.id).await.unwrap();
        assert_eq!(agent_access(&state.db, claude.id).await.channels, [engine.id]);
        assert!(read(bo).await.is_empty());
        assert_eq!(set(ada, ArchivedReading::None, Vec::new()).await.unwrap(), ArchivedAccess::default());
        assert_eq!(crate::db::setting(&state.db, &format!("agent_archived_{}", claude.id)).await.unwrap(), None);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
