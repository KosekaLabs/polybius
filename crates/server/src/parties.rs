//! The parties as the heads manage them in the settings: the channels each is in, and the agents' names and pictures.
//! Each member changes their own name and picture, in their profile; only a head changes an agent's.

use axum::{
    Json,
    body::Body,
    extract::{Path, State},
};
use polybius_protocol::{
    ChannelName, EditParty, Id, PartyChannels, User,
    access::{self, Act},
};

use crate::{
    AppState,
    auth::{CurrentUser, user_by_id},
    error::{ApiError, ApiResult, to_completion},
    profile,
};

/// `GET /api/parties`: the channels each party is in, direct conversations aside (a head only).
pub async fn list(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<Vec<PartyChannels>>> {
    crate::access::require_role(&me, Act::SeeParties)?;
    let users = crate::auth::all_users(&state.db).await?;
    let channels = crate::chat::all_channels(&state.db).await?;
    let recoverable = crate::passkeys::recoverable(&state, &me, &users).await?;
    let listed = users
        .iter()
        .map(|user| PartyChannels {
            party: user.id,
            channels: channels
                .iter()
                .filter(|c| c.members.contains(&user.id))
                .map(|c| ChannelName {
                    id: c.id,
                    name: c.shown_name().to_owned(),
                    icon: c.icon.clone(),
                    picture: c.picture,
                    leads: access::leads(c, user.id),
                })
                .collect(),
            may_recover: recoverable.contains(&user.id),
        })
        .collect();
    Ok(Json(listed))
}

/// The agent `id`, if `me` may change its name and picture: only a head may, and only an agent's.
async fn agent_to_change(state: &AppState, me: &User, id: Id) -> ApiResult<User> {
    crate::access::require_role(me, Act::ManageAgent)?;
    let party = user_by_id(&state.db, id).await?.ok_or_else(|| ApiError::NotFound("There is no such party.".into()))?;
    if !party.is_agent {
        return Err(ApiError::BadRequest(
            "Only an agent's name and picture are changed here: members change their own.".into(),
        ));
    }
    Ok(party)
}

/// `PATCH /api/parties/{id}`: changes an agent's name shown and its bio, each only if given (a head only).
pub async fn edit(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Json(form): Json<EditParty>,
) -> ApiResult<Json<User>> {
    to_completion(async move {
        // (A head changes a person's handle here; an agent's, with `agents::rename`.)
        if let Some(raw) = form.username.as_deref() {
            crate::access::require_role(&me, Act::RenameParty)?;
            let person =
                user_by_id(&state.db, id).await?.ok_or_else(|| ApiError::NotFound("There is no such party.".into()))?;
            if person.is_agent || person.removed {
                return Err(ApiError::BadRequest(
                    "Only a person's handle is changed here: an agent's, in its settings.".into(),
                ));
            }
            let username = crate::auth::clean_username(raw)?;
            {
                let _gate = state.writes.lock().await;
                profile::rename(&state, &person, &username).await?;
            }
            tracing::info!("{} renamed @{} @{username}", me.username, person.username);
            return Ok(Json(profile::updated(&state, id).await?));
        }
        let agent = agent_to_change(&state, &me, id).await?;
        let name = form.display_name.as_deref().map(profile::clean_display_name).transpose()?;
        let bio = form.bio.as_deref().map(profile::clean_bio).transpose()?;
        if let Some(bio) = bio {
            crate::accounts::change(&state.accounts, id, crate::accounts::Change { bio: Some(&bio), ..Default::default() })
                .await?;
        }
        if let Some(name) = name {
            let _gate = state.writes.lock().await;
            let change = crate::accounts::Change { display_name: Some(&name), ..Default::default() };
            crate::accounts::change(&state.accounts, id, change).await?;
            // The agent configured keeps it across restarts, and is told it in its instructions.
            if crate::agents::configured().is_some() && crate::agents::first_id(&state.db).await == Some(agent.id) {
                crate::db::set_setting(&state.db, crate::agents::NAME_SETTING, Some(&name)).await?;
            }
        }
        Ok(Json(profile::updated(&state, id).await?))
    })
    .await
}

/// `PUT /api/parties/{id}/avatar`: sets an agent's picture (the admin only; the body: a PNG, JPEG, GIF or WebP image).
pub async fn set_avatar(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    body: Body,
) -> ApiResult<Json<User>> {
    agent_to_change(&state, &me, id).await?;
    profile::put_avatar(state, id, body).await
}

/// `DELETE /api/parties/{id}/avatar`: removes an agent's picture (a head only).
pub async fn remove_avatar(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
) -> ApiResult<Json<User>> {
    agent_to_change(&state, &me, id).await?;
    profile::drop_avatar(state, id).await
}

#[cfg(test)]
mod tests {
    use polybius_protocol::Event;

    use super::*;

    use crate::ids::{c, u};

    /// A party as the server reads them for a request.
    async fn as_now(state: &AppState, user: &User) -> CurrentUser {
        CurrentUser(user_by_id(&state.db, user.id).await.unwrap().unwrap())
    }

    /// The first bytes of a PNG: enough to be taken for one.
    fn picture() -> Body {
        Body::from(vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13])
    }

    fn named(name: &str) -> Json<EditParty> {
        Json(EditParty { display_name: Some(name.into()), ..EditParty::default() })
    }

    #[tokio::test]
    async fn only_the_admin_changes_an_agents_name_and_picture() {
        let (state, data, users) = crate::deploy::tests::people("agent-profile").await;
        let (ada, bo, claude) = (&users[0], &users[1], &users[3]);
        let forbidden = |r: &ApiResult<Json<User>>| matches!(r, Err(ApiError::Forbidden(_)));

        // A member is refused, and nothing changes.
        let s = || State(state.clone());
        assert!(forbidden(&edit(s(), as_now(&state, bo).await, Path(claude.id), named("Iris")).await));
        assert!(forbidden(&set_avatar(s(), as_now(&state, bo).await, Path(claude.id), picture()).await));
        assert!(forbidden(&remove_avatar(s(), as_now(&state, bo).await, Path(claude.id)).await));
        let unchanged = as_now(&state, claude).await.0;
        assert_eq!((unchanged.display_name.as_str(), unchanged.avatar), ("Claude", None));

        // The admin renames the agent, and everyone hears of it.
        let mut heard = state.live.listen();
        let Json(renamed) = edit(s(), as_now(&state, ada).await, Path(claude.id), named("  Iris ")).await.unwrap();
        assert_eq!(renamed.display_name, "Iris");
        assert!(heard.drain().iter().any(|(to, e)| to.is_none() && *e == Event::UserUpdated(renamed.clone())));
        let refused = edit(s(), as_now(&state, ada).await, Path(claude.id), named(" ")).await;
        assert!(matches!(refused, Err(ApiError::BadRequest(_))));

        // Gives it a picture, served like anyone's, and takes it away.
        let Json(pictured) = set_avatar(s(), as_now(&state, ada).await, Path(claude.id), picture()).await.unwrap();
        assert!(pictured.avatar.is_some());
        assert!(profile::avatar(s(), as_now(&state, bo).await, Path(claude.id)).await.is_ok());
        let not_a_picture = set_avatar(s(), as_now(&state, ada).await, Path(claude.id), Body::from("<svg/>")).await;
        assert!(matches!(not_a_picture, Err(ApiError::BadRequest(_))));
        let Json(plain) = remove_avatar(s(), as_now(&state, ada).await, Path(claude.id)).await.unwrap();
        assert_eq!(plain.avatar, None);
        assert!(profile::avatar(s(), as_now(&state, bo).await, Path(claude.id)).await.is_err());

        // Never a member's (each changes their own), nor the admin's own, nor no one's.
        for who in [bo, ada] {
            let refused = edit(s(), as_now(&state, ada).await, Path(who.id), named("Someone")).await;
            assert!(matches!(refused, Err(ApiError::BadRequest(_))));
            let refused = set_avatar(s(), as_now(&state, ada).await, Path(who.id), picture()).await;
            assert!(matches!(refused, Err(ApiError::BadRequest(_))));
        }
        assert!(matches!(edit(s(), as_now(&state, ada).await, Path(u(99)), named("Iris")).await, Err(ApiError::NotFound(_))));

        // The admin writes the agent's bio; a member may not.
        let bio = |text: &str| Json(EditParty { bio: Some(text.into()), ..EditParty::default() });
        assert!(forbidden(&edit(s(), as_now(&state, bo).await, Path(claude.id), bio("Hi")).await));
        let Json(described) =
            edit(s(), as_now(&state, ada).await, Path(claude.id), bio(" Answers when asked. ")).await.unwrap();
        assert_eq!((described.bio.as_str(), described.display_name.as_str()), ("Answers when asked.", "Iris"));
        let too_long = edit(s(), as_now(&state, ada).await, Path(claude.id), bio(&"a".repeat(301))).await;
        assert!(matches!(too_long, Err(ApiError::BadRequest(_))));
        assert_eq!(as_now(&state, bo).await.0.display_name, "Bo");

        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn only_the_admin_sees_who_is_in_which_channel() {
        let (state, data, users) = crate::deploy::tests::people("party-channels").await;
        let (ada, bo, cy, claude) = (&users[0], &users[1], &users[2], &users[3]);
        state
            .db
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO channels (id, kind, name, topic, created_by, created_at)
                 VALUES ('{c501}', 'channel', 'design', '', '{a}', 0), ('{c502}', 'channel', 'build', '', '{a}', 0),
                        ('{c503}', 'direct', '', '', '{b}', 0);
                 INSERT INTO members (channel_id, user_id, joined_at)
                 VALUES ('{c501}', '{a}', 0), ('{c501}', '{b}', 0), ('{c502}', '{b}', 0), ('{c502}', '{c}', 0),
                        ('{c503}', '{b}', 0), ('{c503}', '{c}', 0);",
                a = ada.id,
                b = bo.id,
                c = claude.id, c501 = c(501), c502 = c(502), c503 = c(503)))
            .await
            .unwrap();
        let refused = list(State(state.clone()), as_now(&state, bo).await).await;
        assert!(matches!(refused, Err(ApiError::Forbidden(_))));

        let Json(listed) = list(State(state.clone()), as_now(&state, ada).await).await.unwrap();
        let names = |id: Id| -> Vec<String> {
            listed.iter().find(|p| p.party == id).unwrap().channels.iter().map(|c| c.name.clone()).collect()
        };
        // Every party, with their channels in name order; the direct conversation is not one.
        assert_eq!(listed.len(), users.len());
        assert_eq!(names(bo.id), ["build", "design"]);
        assert_eq!(names(claude.id), ["build"]);
        assert_eq!(names(ada.id), ["design"]);
        assert!(names(cy.id).is_empty());

        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_head_changes_a_person_s_handle_and_the_old_one_is_free_at_once() {
        let (state, data, users) = crate::deploy::tests::people("person-handle").await;
        let (ada, bo, claude) = (&users[0], &users[1], &users[3]);
        let s = || State(state.clone());
        let handle = |h: &str| Json(EditParty { username: Some(h.into()), ..EditParty::default() });
        // A member may not; an agent's handle changes in its own settings; a handle someone has is taken.
        let by_bo = edit(s(), as_now(&state, bo).await, Path(ada.id), handle("queen")).await;
        assert!(matches!(by_bo, Err(ApiError::Forbidden(_))));
        let agent = edit(s(), as_now(&state, ada).await, Path(claude.id), handle("iris")).await;
        assert!(matches!(agent, Err(ApiError::BadRequest(_))));
        let taken = edit(s(), as_now(&state, ada).await, Path(bo.id), handle("cy")).await;
        assert!(matches!(taken, Err(ApiError::Conflict(_))));
        let Json(bob) = edit(s(), as_now(&state, ada).await, Path(bo.id), handle(" Bob ")).await.unwrap();
        assert_eq!((bob.id, bob.username.as_str()), (bo.id, "bob"));
        // @bo is free at once: a mention with it names no one, and anyone may take it.
        assert!(!crate::accounts::username_taken(&state.accounts, "bo", Some(ada.id)).await.unwrap());
        assert_eq!(crate::mentions::keep(&state, "@bo?").await, "@bo?");
        let Json(ada_now) = edit(s(), as_now(&state, ada).await, Path(ada.id), handle("bo")).await.unwrap();
        assert_eq!((ada_now.id, ada_now.username.as_str()), (ada.id, "bo"));
        assert_eq!(crate::mentions::keep(&state, "@bo?").await, format!("<@{}>?", ada.id));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
