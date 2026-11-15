//! Archiving and deleting channels, the admin's alone. An archived channel keeps everything (its messages, its files,
//! its repository), but no one is in it any more, so no one sees it listed: who was in it is kept, with when, and the
//! agent leaves it (its work there stops, and it no longer has a copy of it), and it leaves the channels' order. The
//! admin brings it back from the settings, alone in it at first, inviting back whom they choose, at the end of the
//! order. Deleting a channel removes it for good: its messages and their files, its drafts and read marks, its
//! repository and the agent's copies of it. The backups made before still hold it.

use std::time::Duration;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use polybius_protocol::{ArchivedChannel, Channel, ChannelKind, DeleteChannel, Event, FormerMember, Id, Unarchive, User};

use crate::{
    AppState,
    auth::CurrentUser,
    chat::{audience, channel_by_id},
    db::{Db, now},
    error::{ApiError, ApiResult, to_completion},
};

/// How long a deletion waits for the agent's work in the channel to end, before it removes the channel all the same.
const WORK_ENDS_WITHIN: Duration = Duration::from_secs(30);

/// Refuses anyone but the admin, saying what only the admin does.
fn admin_only(me: &User, what: &str) -> ApiResult<()> {
    if me.is_admin && !me.is_agent { Ok(()) } else { Err(ApiError::Forbidden(format!("Only the admin {what}."))) }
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
        former.push(FormerMember { user_id: row.get(0)?, joined_at: row.get(1)?, archived_at: row.get(2)? });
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
fn tell_gone(state: &AppState, channel: &Channel, admin: Id) {
    for member in &channel.members {
        let told = state.live.drafts(|d| d.left(*member, channel.id));
        crate::drafts::tell(state, told);
    }
    state.live.send(Some(channel.members.clone()), Event::ChannelLeft { channel_id: channel.id });
    state.live.send(Some(vec![admin]), Event::ArchivedChanged);
}

/// Archives the channel `id`, as the admin `me`: everyone in it is taken out (who they were is kept, with when), it is
/// listed for no one, and the agent's work there stops. Everything else stays. Answers it as it was.
pub async fn archive(state: &AppState, me: &User, id: Id) -> ApiResult<Channel> {
    admin_only(me, "archives a channel")?;
    let channel = {
        let _gate = state.writes.lock().await;
        let channel = channel_of(&state.db, id).await?;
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
    tell_gone(state, &channel, me.id);
    // What was asked of the agent there is forgotten now; its work under way stops in the background, coming in onto a
    // branch of the channel's repository as any stopped work does. Nothing is posted there any more: no one is in it.
    crate::pending::forget_channel(&state.db, id).await;
    let (state, who) = (state.clone(), me.display_name.clone());
    tokio::spawn(async move { crate::work::leave_channel(&state, id, &who, WORK_ENDS_WITHIN).await });
    tracing::info!("{} archived the channel {id}", me.username);
    Ok(channel)
}

/// Brings the archived channel `id` back, as the admin `me`: listed again, with the admin in it, and those of its
/// former members `reinvite` names. No one else comes back: the others are invited back by hand, if at all.
pub async fn unarchive(state: &AppState, me: &User, id: Id, reinvite: &[Id]) -> ApiResult<Channel> {
    admin_only(me, "brings an archived channel back")?;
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
                conn.execute(
                    "INSERT OR IGNORE INTO members (channel_id, user_id, joined_at) VALUES (?1, ?2, ?3)",
                    (id, *user_id, at),
                )
                .await?;
            }
            Ok(())
        }
        .await;
        finish(&conn, done).await?;
        drop(conn);
        channel_by_id(&state.db, id).await?.ok_or(ApiError::Internal)?
    };
    // It comes back at the end of the channels' order.
    crate::order::put_last(state, id, &channel.members).await;
    state.live.send(audience(&channel), Event::ChannelUpdated(channel.clone()));
    state.live.send(Some(vec![me.id]), Event::ArchivedChanged);
    tracing::info!("{} brought the channel {id} back", me.username);
    Ok(channel)
}

/// Deletes the channel `id` for good, archived or not, as the admin `me`: its messages and their files, its pull
/// requests, the agent's records there, the drafts and read marks, who was and is in it, its repository with what
/// lies beside it, its picture, and the agent's copies of it. The agent's work there is stopped first, and nothing is
/// posted about it. The backups made before still hold it. Answers it as it was.
pub async fn delete(state: &AppState, me: &User, id: Id) -> ApiResult<Channel> {
    admin_only(me, "deletes a channel")?;
    channel_of(&state.db, id).await?;
    // Nothing the agent does there lands in what goes.
    crate::work::leave_channel(state, id, &me.display_name, WORK_ENDS_WITHIN).await;
    let channel = {
        let _gate = state.writes.lock().await;
        // (Read again: deleted meanwhile, it is gone already.)
        let channel = channel_of(&state.db, id).await?;
        // Nothing writes in its repository meanwhile (what is being written there is dropped with it).
        let lock = state.git.push_lock(id);
        let _held = lock.lock().await;
        let messages: Vec<Id> = {
            let conn = state.db.conn().await;
            let mut rows = conn.query("SELECT id FROM messages WHERE channel_id = ?1", [id]).await?;
            let mut messages = Vec::new();
            while let Some(row) = rows.next().await? {
                messages.push(row.get(0)?);
            }
            messages
        };
        crate::files::delete_for(&state.db, &state.files, &messages).await?;
        crate::comments::forget(&state.db, &messages).await?;
        let conn = state.db.conn().await;
        conn.execute("BEGIN", ()).await?;
        let done = async {
            let in_channel = "SELECT id FROM messages WHERE channel_id = ?1";
            let pulls = "SELECT id FROM pull_requests WHERE channel_id = ?1";
            for statement in [
                format!(
                    "DELETE FROM instructions_proposals
                     WHERE request_id IN (SELECT request_id FROM agent_requests WHERE message_id IN ({in_channel}))"
                ),
                format!("DELETE FROM agent_requests WHERE message_id IN ({in_channel})"),
                format!("DELETE FROM line_comments WHERE pull_id IN ({pulls})"),
                format!("DELETE FROM reviews WHERE pull_id IN ({pulls})"),
                "DELETE FROM pull_requests WHERE channel_id = ?1".into(),
                "DELETE FROM messages WHERE channel_id = ?1".into(),
                "DELETE FROM agent_sessions WHERE channel_id = ?1".into(),
                "DELETE FROM agent_posts WHERE channel_id = ?1".into(),
                "DELETE FROM agent_pending WHERE channel_id = ?1".into(),
                "DELETE FROM agent_branches WHERE channel_id = ?1".into(),
                // (Work asked here that went onto another channel's branch stays listed there, asked nowhere now.)
                "UPDATE agent_branches SET place_channel = 0, place_thread = 0 WHERE place_channel = ?1".into(),
                "DELETE FROM drafts WHERE channel_id = ?1".into(),
                "DELETE FROM reads WHERE channel_id = ?1".into(),
                "DELETE FROM members WHERE channel_id = ?1".into(),
                "DELETE FROM former_members WHERE channel_id = ?1".into(),
                "DELETE FROM repositories WHERE channel_id = ?1".into(),
                "DELETE FROM settings WHERE key IN ('agent_schedule_look_' || ?1, 'agent_schedule_thread_' || ?1)
                    OR (key IN ('home_channel', 'deploy_channel') AND value = CAST(?1 AS TEXT))"
                    .into(),
                "DELETE FROM channels WHERE id = ?1".into(),
            ] {
                conn.execute(&statement, [id]).await?;
            }
            Ok(())
        }
        .await;
        finish(&conn, done).await?;
        drop(conn);
        // Its repository, with the drafts and icons kept beside it in its folder; its picture; a folder from before
        // repositories, if one is left.
        let repository = state.git.path_of(id);
        if repository.exists()
            && let Err(e) = tokio::fs::remove_dir_all(&repository).await
        {
            tracing::error!("The repository of the deleted channel {id} could not be removed: {e}");
        }
        let _ = tokio::fs::remove_file(crate::chat::picture_path(state, id)).await;
        let _ = tokio::fs::remove_dir_all(state.folders.join(id.to_string())).await;
        channel
    };
    crate::order::take_out(&state.db, id).await;
    crate::work::forget_copies(state, &channel).await;
    tell_gone(state, &channel, me.id);
    tracing::info!("{} deleted the channel {id} ({})", me.username, channel.name);
    Ok(channel)
}

/// `GET /api/channels/archived`: the archived channels, the latest archived first, each with who was in it (the admin
/// only).
pub async fn list(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<Vec<ArchivedChannel>>> {
    admin_only(&me, "sees the archived channels")?;
    let mut listed = Vec::new();
    for channel in crate::chat::archived_channels(&state.db).await? {
        let former_members = former_members(&state.db, channel.id, channel.archived_at.unwrap_or_default()).await?;
        listed.push(ArchivedChannel { channel, former_members });
    }
    listed.sort_by_key(|a| std::cmp::Reverse(a.channel.archived_at));
    Ok(Json(listed))
}

/// `POST /api/channels/{id}/archive`: the admin archives a channel.
pub async fn archive_channel(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
) -> ApiResult<StatusCode> {
    to_completion(async move { archive(&state, &me, id).await.map(|_| StatusCode::NO_CONTENT) }).await
}

/// `POST /api/channels/{id}/unarchive`: the admin brings an archived channel back, inviting back the former members
/// chosen.
pub async fn unarchive_channel(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Json(form): Json<Unarchive>,
) -> ApiResult<Json<Channel>> {
    to_completion(async move { unarchive(&state, &me, id, &form.reinvite).await.map(Json) }).await
}

/// `DELETE /api/channels/{id}`: the admin deletes a channel, having typed its display name to confirm.
pub async fn delete_channel(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Json(form): Json<DeleteChannel>,
) -> ApiResult<StatusCode> {
    admin_only(&me, "deletes a channel")?;
    let channel = channel_of(&state.db, id).await?;
    if form.confirm.trim() != channel.shown_name() {
        return Err(ApiError::BadRequest(format!("Type the channel's name, {}, to delete it.", channel.shown_name())));
    }
    to_completion(async move { delete(&state, &me, id).await.map(|_| StatusCode::NO_CONTENT) }).await
}

#[cfg(test)]
mod tests {
    use polybius_protocol::{EditChannel, NewMessage};

    use super::*;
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

    async fn post(state: &AppState, who: &User, id: Id, body: &str) -> Id {
        let form = NewMessage { body: body.into(), thread_root: None, attachments: Vec::new(), anchor: None };
        crate::chat::post_as(state, id, who, form).await.unwrap().0.id
    }

    #[tokio::test]
    async fn only_the_admin_archives_brings_back_and_deletes() {
        let (state, data, users) = crate::deploy::tests::people("archive-admin").await;
        let (ada, bo, claude) = (&users[0], &users[1], &users[3]);
        let channel = make_channel(&state, ada, "Design", "", None, vec![bo.id, claude.id]).await.unwrap();
        let id = channel.id;
        // Bo manages it, and still may not.
        let _ = crate::chat::grant_manager(State(state.clone()), me(ada), Path((id, bo.id))).await.unwrap();
        for who in [bo, claude] {
            assert!(matches!(archive(&state, who, id).await, Err(ApiError::Forbidden(_))));
            let refused =
                delete_channel(State(state.clone()), me(who), Path(id), Json(DeleteChannel { confirm: "Design".into() }));
            assert!(matches!(refused.await, Err(ApiError::Forbidden(_))));
            assert!(matches!(list(State(state.clone()), me(who)).await, Err(ApiError::Forbidden(_))));
        }
        assert!(all_channels(&state.db).await.unwrap().iter().any(|c| c.id == id));
        archive(&state, ada, id).await.unwrap();
        assert!(matches!(archive(&state, ada, id).await, Err(ApiError::Conflict(_))));
        assert!(matches!(unarchive(&state, bo, id, &[]).await, Err(ApiError::Forbidden(_))));
        let refused = unarchive_channel(State(state.clone()), me(claude), Path(id), Json(Unarchive::default())).await;
        assert!(matches!(refused, Err(ApiError::Forbidden(_))));
        assert!(channel_of(&state.db, id).await.unwrap().archived_at.is_some());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn the_admin_never_leaves_a_channel() {
        let (state, data, users) = crate::deploy::tests::people("archive-leave").await;
        let (ada, bo, cy) = (&users[0], &users[1], &users[2]);
        let channel = make_channel(&state, ada, "Design", "", None, vec![bo.id, cy.id]).await.unwrap();
        let id = channel.id;
        let remove = |who: &User, user: Id| crate::chat::remove_member(State(state.clone()), me(who), Path((id, user)));
        // Not by leaving, nor removed by someone who manages the channel.
        assert!(matches!(remove(ada, ada.id).await, Err(ApiError::BadRequest(_))));
        let _ = crate::chat::grant_manager(State(state.clone()), me(ada), Path((id, bo.id))).await.unwrap();
        assert!(matches!(remove(bo, ada.id).await, Err(ApiError::BadRequest(_))));
        assert!(channel_by_id(&state.db, id).await.unwrap().unwrap().members.contains(&ada.id));
        // The others still leave, as before.
        assert!(remove(cy, cy.id).await.is_ok());
        assert!(remove(bo, bo.id).await.is_ok());
        assert_eq!(channel_by_id(&state.db, id).await.unwrap().unwrap().members, [ada.id]);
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
        let said = post(&state, bo, id, "Hello").await;
        crate::pending::accept(&state.db, said, (id, Some(said)), bo.id).await;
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
        let mut told = left.and_then(|(to, _)| to.clone()).unwrap();
        told.sort_unstable();
        assert_eq!(told, [ada.id, bo.id, claude.id]);
        assert!(events.iter().any(|(to, e)| *to == Some(vec![ada.id]) && *e == Event::ArchivedChanged));
        // No one posts there, nor joins it (the agent bringing its work in, say), nor is it managed.
        let form = NewMessage { body: "Still here?".into(), thread_root: None, attachments: Vec::new(), anchor: None };
        assert!(crate::chat::post_as(&state, id, bo, form).await.is_err());
        assert!(crate::chat::add_member(&state, archived.clone(), claude.id).await.is_err());
        let rename = Json(EditChannel { display_name: Some("Old".into()), ..EditChannel::default() });
        assert!(crate::chat::edit_channel(State(state.clone()), me(ada), Path(id), rename).await.is_err());
        assert!(crate::chat::grant_manager(State(state.clone()), me(ada), Path((id, bo.id))).await.is_err());
        assert_eq!(count(&state, "members", id).await, 0);

        // Its messages and repository stay; who was in it is kept; what was asked of the agent there is forgotten.
        assert_eq!(count(&state, "messages", id).await, 1);
        assert!(state.git.path_of(id).is_dir());
        assert_eq!(count(&state, "agent_pending", id).await, 0);
        let Json(shown) = list(State(state.clone()), me(ada)).await.unwrap();
        let [entry] = shown.as_slice() else { panic!("{shown:?}") };
        assert_eq!(entry.channel.id, id);
        let mut former: Vec<Id> = entry.former_members.iter().map(|f| f.user_id).collect();
        former.sort_unstable();
        assert_eq!(former, [ada.id, bo.id, claude.id]);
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
        let Json(back) = unarchive_channel(State(state.clone()), me(ada), Path(id), Json(Unarchive { reinvite: vec![cy.id] }))
            .await
            .unwrap();
        let mut members = back.members.clone();
        members.sort_unstable();
        assert_eq!(members, [ada.id, cy.id]);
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
            crate::pending::accept(&state.db, said, (channel, Some(said)), bo.id).await;
            state
                .db
                .conn()
                .await
                .execute(
                    "INSERT INTO drafts (user_id, channel_id, thread_root, body, started_at, updated_at)
                     VALUES (?1, ?2, 0, 'hm', 0, 0)",
                    (bo.id, channel),
                )
                .await
                .unwrap();
        }
        crate::db::set_setting(&state.db, "home_channel", Some(&id.to_string())).await.unwrap();
        crate::db::set_setting(&state.db, &format!("agent_schedule_thread_{id}"), Some("1")).await.unwrap();
        // The agent's copies of it, beside those of the other channel (and of one named much like it).
        let copy = |root: &str| data.join(root);
        let gone = [
            "agent/work/design".to_owned(),
            "agent/work/design-kept-12".to_owned(),
            "agent-sessions-work/9-0/design".to_owned(),
            "agent-sessions-work/aside/9-0-design-kept-12".to_owned(),
            "agent-targets/design".to_owned(),
            format!("agent-inbox/{id}-0"),
            format!("agent-sessions/{id}-{id}"),
        ];
        let stays = [
            "agent/work/general",
            "agent/work/my-design-kept-12",
            "agent-sessions-work/9-0/general",
            "agent-sessions-work/aside/9-0-my-design-kept-12",
            "agent-targets/general",
        ];
        for folder in gone.iter().map(String::as_str).chain(stays) {
            std::fs::create_dir_all(copy(folder)).unwrap();
        }

        // Its name is typed to confirm, as it is shown.
        let typed = |name: &str| Json(DeleteChannel { confirm: name.into() });
        let refused = delete_channel(State(state.clone()), me(ada), Path(id), typed("design")).await;
        assert!(matches!(refused, Err(ApiError::BadRequest(_))));
        assert!(channel_by_id(&state.db, id).await.unwrap().is_some());
        let mut heard = state.live.listen();
        delete_channel(State(state.clone()), me(ada), Path(id), typed(" Design ")).await.unwrap();

        // Its rows, its repository and the agent's copies of it are gone.
        assert!(channel_by_id(&state.db, id).await.unwrap().is_none());
        for table in ["messages", "members", "reads", "drafts", "agent_pending", "repositories"] {
            assert_eq!(count(&state, table, id).await, 0, "{table}");
        }
        assert!(!state.git.path_of(id).exists());
        assert_eq!(crate::db::setting(&state.db, "home_channel").await.unwrap(), None);
        assert_eq!(crate::db::setting(&state.db, &format!("agent_schedule_thread_{id}")).await.unwrap(), None);
        for folder in &gone {
            assert!(!copy(folder).exists(), "{folder}");
        }
        assert!(heard.drain().iter().any(|(to, e)| *to == Some(vec![ada.id]) && *e == Event::ArchivedChanged));
        // The other channel keeps all it had.
        for table in ["messages", "members", "reads", "drafts", "agent_pending", "repositories"] {
            let rows = if matches!(table, "members" | "reads") { 2 } else { 1 };
            assert_eq!(count(&state, table, kept.id).await, rows, "{table}");
        }
        assert!(state.git.path_of(kept.id).is_dir());
        for folder in stays {
            assert!(copy(folder).exists(), "{folder}");
        }
        assert_eq!(listed(&state, bo).await, [kept.id]);
        // Gone, it answers as gone; and the next channel never takes its number.
        assert!(matches!(delete(&state, ada, id).await, Err(ApiError::NotFound(_))));
        assert!(matches!(archive(&state, ada, id).await, Err(ApiError::NotFound(_))));
        let next = make_channel(&state, ada, "Design", "", None, Vec::new()).await.unwrap();
        assert!(next.id > id && next.id > kept.id);
        assert_eq!(next.name, "design");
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
        let path = folder.join("polybius.db").to_string_lossy().into_owned();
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
        let channel = channel_by_id(&db, 1).await.unwrap().unwrap();
        assert_eq!(
            (channel.name.as_str(), channel.display_name.as_str(), channel.topic.as_str(), channel.icon.as_deref()),
            ("polybius", "Polybius", "The app", Some("linear/code"))
        );
        assert_eq!((channel.has_folder, channel.picture, channel.created_by, channel.archived_at), (true, Some(7), 1, None));
        let mut members = channel.members.clone();
        members.sort_unstable();
        assert_eq!((members, channel.managers), (vec![1, 2], vec![2]));
        assert_eq!(channel.repository.map(|r| r.name), Some("polybius".to_owned()));
        assert_eq!(channel_by_id(&db, 2).await.unwrap().unwrap().kind, ChannelKind::Direct);
        drop(db);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[tokio::test]
    async fn the_agent_has_no_copy_of_an_archived_channel() {
        let (state, data, users) = crate::deploy::tests::people("archive-copies").await;
        let (ada, bo) = (&users[0], &users[1]);
        let archived = make_channel(&state, ada, "Design", "", None, vec![bo.id]).await.unwrap();
        let open = make_channel(&state, ada, "General", "", None, vec![bo.id]).await.unwrap();
        archive(&state, ada, archived.id).await.unwrap();
        // Not for its former members, nor for the admin, whose requests reach every channel.
        for asker in [ada, bo] {
            let copies = crate::work::copied_channels(&state, asker).await.unwrap();
            let ids: Vec<(Id, bool)> = copies.iter().map(|(c, writable)| (c.id, *writable)).collect();
            assert_eq!(ids, [(open.id, true)]);
        }
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
