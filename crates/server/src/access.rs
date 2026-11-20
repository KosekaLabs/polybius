//! Who may do what, on the server: where each party stands (their role, and the powers granted to them), the `Access`
//! extractor that hands it to a handler, and the checks, all through `polybius_protocol::access` (which the web client
//! asks too, so a button shows exactly when its request would be accepted; its table says what every check is). Also
//! how roles and powers change, and what always holds: a workspace keeps one head at least, each channel one lead at
//! least, each lead in it; the server keeps one admin at least.
//!
//! The powers are rows of `grants`: `admin` (access to the server: granted from its command line, or in the app by an
//! admin who types their password again, the other admins told), `update` (granted by an admin), `monitor` (granted by
//! an admin) and `monitor_passed` (passed on by a head who holds `monitor`, or is an admin: it lapses when that head no
//! longer may pass it on). An agent is never an admin.

use std::collections::HashSet;

use axum::{
    Json,
    extract::{FromRef, FromRequestParts, Path, State},
    http::request::Parts,
};
use polybius_protocol::{
    AdminGrant, Channel, ChannelKind, Event, HeadGrant, Id, MonitorHolder, Powers, Role, User,
    access::{self, Act, Standing},
    words::{Notice, words},
};

use crate::{
    AppState,
    auth::{CurrentUser, all_users, user_by_id},
    db::{Db, now},
    error::{ApiError, ApiResult, to_completion},
};

/// The grants' names, as kept.
pub const ADMIN: &str = "admin";
pub const UPDATE: &str = "update";
pub const MONITOR: &str = "monitor";
pub const MONITOR_PASSED: &str = "monitor_passed";

/// A grant, as kept: to whom, what, and who made it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grant {
    pub user_id: Id,
    pub power: String,
    pub granted_by: Option<Id>,
}

/// Every grant.
pub async fn grants(db: &Db) -> ApiResult<Vec<Grant>> {
    let conn = db.conn().await;
    let mut rows = conn.query("SELECT user_id, power, granted_by FROM grants ORDER BY user_id, power", ()).await?;
    let mut grants = Vec::new();
    while let Some(row) = rows.next().await? {
        grants.push(Grant { user_id: row.get(0)?, power: row.get(1)?, granted_by: row.get(2)? });
    }
    Ok(grants)
}

/// Who is who, for working out powers: the heads and the agents.
#[derive(Clone, Debug, Default)]
pub struct Parties {
    pub heads: HashSet<Id>,
    pub agents: HashSet<Id>,
}

impl Parties {
    pub fn of(users: &[User]) -> Self {
        Parties {
            heads: users.iter().filter(|u| access::workspace_role(u) == Role::Head).map(|u| u.id).collect(),
            agents: users.iter().filter(|u| u.is_agent).map(|u| u.id).collect(),
        }
    }
}

/// The powers `user` holds, from the grants and who is who. A passed-on watch stands while whoever passed it on still
/// may; an agent is never an admin.
pub fn powers_from(grants: &[Grant], parties: &Parties, user: Id) -> Powers {
    let has = |user: Id, power: &str| grants.iter().any(|g| g.user_id == user && g.power == power);
    let admin = |user: Id| !parties.agents.contains(&user) && has(user, ADMIN);
    let passes =
        |user: Id| parties.heads.contains(&user) && !parties.agents.contains(&user) && (admin(user) || has(user, MONITOR));
    let passed = grants
        .iter()
        .any(|g| g.user_id == user && g.power == MONITOR_PASSED && g.granted_by.is_some_and(|by| by != user && passes(by)));
    let is_admin = admin(user);
    Powers {
        admin: is_admin,
        may_update: is_admin || has(user, UPDATE),
        may_monitor: is_admin || has(user, MONITOR) || passed,
        delegates_monitor: passes(user),
    }
}

/// The powers `user` holds now.
pub async fn powers(db: &Db, user: &User) -> ApiResult<Powers> {
    let grants = grants(db).await?;
    let parties = Parties::of(&all_users(db).await?);
    Ok(powers_from(&grants, &parties, user.id))
}

/// Where `user` stands now: their role in the workspace and their powers.
pub async fn standing(db: &Db, user: &User) -> ApiResult<Standing> {
    Ok(Standing::new(user, powers(db, user).await?))
}

/// The signed-in person and where they stand, for a handler that checks what they may do. Anyone else gets `401`.
pub struct Access {
    pub me: User,
    pub standing: Standing,
}

impl<S> FromRequestParts<S> for Access
where
    S: Send + Sync,
    AppState: FromRef<S>,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let CurrentUser(me) = CurrentUser::from_request_parts(parts, state).await?;
        let state = AppState::from_ref(state);
        let standing = standing(&state.db, &me).await?;
        Ok(Access { me, standing })
    }
}

impl Access {
    /// They may do `act`, or `403` saying who may.
    pub fn require(&self, act: Act) -> ApiResult<()> {
        require(&self.standing, act)
    }

    /// They may do `act` in `channel`, or `403` saying who may.
    pub fn require_for(&self, act: Act, channel: &Channel) -> ApiResult<()> {
        require_for(&self.standing, act, channel)
    }
}

/// `standing` may do `act`, or `403` saying who may.
pub fn require(standing: &Standing, act: Act) -> ApiResult<()> {
    if access::may(standing, act, None) { Ok(()) } else { Err(ApiError::Forbidden(access::refusal(act))) }
}

/// `standing` may do `act` in `channel`, or `403` saying who may.
pub fn require_for(standing: &Standing, act: Act, channel: &Channel) -> ApiResult<()> {
    if access::may(standing, act, Some(channel)) { Ok(()) } else { Err(ApiError::Forbidden(access::refusal(act))) }
}

/// `user` may do `act` (any act but a channel's: their powers are read now), or `403` saying who may.
pub async fn require_of(db: &Db, user: &User, act: Act) -> ApiResult<()> {
    require(&standing(db, user).await?, act)
}

/// `user` may do `act`, an act of the workspace or of a channel (in none: only a head may), which their role alone
/// decides, or `403` saying who may. (An act of the installation takes their powers: an `Access`, or `standing`.)
pub fn require_role(user: &User, act: Act) -> ApiResult<()> {
    debug_assert_ne!(act.scope(), access::Scope::Installation, "{act:?} takes powers");
    require(&Standing::of(user), act)
}

/// Whether `user` reaches every channel (a head: their requests to the agent, profiles, cards in any conversation).
pub fn reaches_every_channel(user: &User) -> bool {
    access::may(&Standing::of(user), Act::ReachEveryChannel, None)
}

/// Whether `party` may change `channel`'s repository, by Polybius's own rule: a head, or a member of the channel. (An
/// agent's work for a person checks the person; its own work, the agent.) The workspace's instructions may say more,
/// which the agent follows itself.
pub fn may_change_channel(party: &User, channel: &Channel) -> bool {
    reaches_every_channel(party) || channel.members.contains(&party.id)
}

/// The people holding a power (`ADMIN`, say), in the order they joined.
pub async fn holders(db: &Db, power: &str) -> ApiResult<Vec<User>> {
    let grants = grants(db).await?;
    let users = all_users(db).await?;
    let parties = Parties::of(&users);
    Ok(users
        .into_iter()
        .filter(|u| {
            let powers = powers_from(&grants, &parties, u.id);
            match power {
                ADMIN => powers.admin,
                UPDATE => powers.may_update,
                _ => powers.may_monitor,
            }
        })
        .collect())
}

/// The admins, in the order they joined.
pub async fn admins(db: &Db) -> ApiResult<Vec<User>> {
    holders(db, ADMIN).await
}

/// The workspace's heads, in the order they joined.
pub async fn heads(db: &Db) -> ApiResult<Vec<User>> {
    Ok(all_users(db).await?.into_iter().filter(|u| access::workspace_role(u) == Role::Head).collect())
}

/// The first head (the one who has been one longest among those who joined first), as whom the command line acts.
pub async fn first_head(db: &Db) -> ApiResult<Option<User>> {
    Ok(heads(db).await?.into_iter().next())
}

/// Who holds a grant to watch the server, and who made it: the admins' grants, and those passed on that still stand
/// (never the admins, who always may).
pub async fn monitor_holders(db: &Db) -> ApiResult<Vec<MonitorHolder>> {
    let grants = grants(db).await?;
    let parties = Parties::of(&all_users(db).await?);
    let mut holders: Vec<MonitorHolder> = Vec::new();
    for grant in &grants {
        if !matches!(grant.power.as_str(), MONITOR | MONITOR_PASSED) || holders.iter().any(|h| h.user_id == grant.user_id) {
            continue;
        }
        let powers = powers_from(&grants, &parties, grant.user_id);
        if powers.admin || !powers.may_monitor {
            continue;
        }
        // An admin's grant shows before one passed on.
        let made = grants
            .iter()
            .find(|g| g.user_id == grant.user_id && g.power == MONITOR)
            .or_else(|| grants.iter().find(|g| g.user_id == grant.user_id && g.power == MONITOR_PASSED))
            .and_then(|g| g.granted_by);
        holders.push(MonitorHolder { user_id: grant.user_id, granted_by: made });
    }
    Ok(holders)
}

/// Gives `user_id` the grant `power`, made by `by` (none: from the server's command line), or takes it back. A power
/// over the server is the installation's (kept in its accounts, then copied into every workspace); passing watching on
/// is the workspace's own.
pub async fn set_grant(state: &AppState, user_id: Id, power: &str, on: bool, by: Option<Id>) -> ApiResult<()> {
    let server = crate::accounts::SERVER_POWERS.contains(&power);
    {
        let db = if server { &state.accounts } else { &state.db };
        let conn = db.conn().await;
        if on {
            conn.execute(
                "INSERT OR REPLACE INTO grants (user_id, power, granted_by, granted_at) VALUES (?1, ?2, ?3, ?4)",
                (user_id, power, by, now()),
            )
            .await?;
        } else {
            conn.execute("DELETE FROM grants WHERE user_id = ?1 AND power = ?2", (user_id, power)).await?;
        }
    }
    if server {
        state.install.mirror_grants().await?;
    }
    Ok(())
}

/// Tells each party of every workspace whose powers may have changed what they hold now (`Event::PowersChanged`, to them
/// alone), and those who may grant watching the server who holds it (the powers over the server reach every workspace).
pub async fn tell_powers(state: &AppState) {
    for workspace in state.install.all() {
        tell_powers_in(&workspace).await;
    }
    // (A state the installation does not serve: a test's, or the command line's.)
    if state.install.by_id(state.workspace.id).is_none() {
        tell_powers_in(state).await;
    }
}

/// `tell_powers`, in one workspace.
async fn tell_powers_in(state: &AppState) {
    let (Ok(grants), Ok(users)) = (grants(&state.db).await, all_users(&state.db).await) else { return };
    let parties = Parties::of(&users);
    for user in &users {
        state.live.send(Some(vec![user.id]), Event::PowersChanged(powers_from(&grants, &parties, user.id)));
    }
    if let Ok(holders) = monitor_holders(&state.db).await {
        state.live.send_all(Event::MonitorHolders(holders));
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Admins.

/// The person `username` (an `@` before it is fine), not an agent: as the workspace `state` knows them, else as the
/// installation does (someone in another workspace, for the server's powers).
pub async fn person_named(state: &AppState, username: &str) -> ApiResult<User> {
    let username = username.trim().trim_start_matches('@').to_lowercase();
    let found = crate::auth::user_where(&state.db, "username = ?1 AND is_agent = 0", username.as_str()).await?;
    let is_agent = crate::auth::user_where(&state.db, "username = ?1 AND is_agent = 1", username.as_str()).await?.is_some();
    match found {
        Some((user, _)) => Ok(user),
        None if is_agent => {
            Err(ApiError::BadRequest(words("@{username} is an agent: only a person can be that.").with("username", username)))
        }
        None => match crate::accounts::person_by_username(&state.accounts, &username).await? {
            Some((id, _)) => {
                crate::accounts::user(&state.accounts, Some(state.workspace.id), id).await?.ok_or(ApiError::Internal)
            }
            None => Err(ApiError::NotFound(words("No one on this server is called @{username}.").with("username", username))),
        },
    }
}

/// Makes `user` an admin, or no longer (`by`: the admin deciding, none from the server's command line). The last admin
/// stays one: there is always someone with the server's settings. Answers the admins now, and tells them, and whoever is
/// no longer one.
pub async fn set_admin(state: &AppState, user: &User, on: bool, by: Option<Id>) -> ApiResult<Vec<User>> {
    if user.is_agent {
        return Err(ApiError::BadRequest("An agent is never an admin.".into()));
    }
    let admins = {
        let _writing = state.writes.lock().await;
        let admins = admins(&state.db).await?;
        let holds = admins.iter().any(|a| a.id == user.id);
        if holds == on {
            let already = if on { words("{name} is an admin already.") } else { words("{name} is not an admin.") };
            return Err(ApiError::BadRequest(already.with("name", &user.display_name)));
        }
        if !on && admins.len() <= 1 {
            return Err(ApiError::BadRequest(
                words("{name} is the last admin: make someone else an admin first.").with("name", &user.display_name),
            ));
        }
        set_grant(state, user.id, ADMIN, on, by).await?;
        crate::access::admins(&state.db).await?
    };
    tracing::info!("@{} {} an admin", user.username, if on { "is now" } else { "is no longer" });
    let mut told: Vec<Id> = admins.iter().map(|a| a.id).collect();
    if !on {
        told.push(user.id);
    }
    state.live.send(Some(told), Event::AdminsChanged(admins.iter().map(|a| a.id).collect()));
    tell_powers(state).await;
    Ok(admins)
}

/// `GET /api/admins`: who is an admin (the admins only).
pub async fn list_admins(State(state): State<AppState>, access: Access) -> ApiResult<Json<Vec<Id>>> {
    access.require(Act::GrantAdmin)?;
    Ok(Json(admins(&state.db).await?.iter().map(|a| a.id).collect()))
}

/// `PUT /api/admins/{user_id}`: an admin makes someone an admin, or no longer, typing their own password again; the
/// other admins are told, in their conversation with the agent. Answers the admins now.
pub async fn edit_admin(
    State(state): State<AppState>,
    access: Access,
    Path(user_id): Path<Id>,
    Json(form): Json<AdminGrant>,
) -> ApiResult<Json<Vec<Id>>> {
    access.require(Act::GrantAdmin)?;
    to_completion(async move {
        if let Some(answer) = &form.passkey {
            if !crate::passkeys::confirmed(&state, access.me.id, answer).await? {
                return Err(ApiError::Forbidden("This passkey was not accepted. Try again.".into()));
            }
        } else {
            if form.password.chars().count() > crate::auth::MAX_PASSWORD {
                return Err(ApiError::Forbidden("That password is wrong.".into()));
            }
            let hash = crate::accounts::password_hash(&state.accounts, access.me.id).await?;
            if !crate::auth::verify_password(form.password, hash).await {
                return Err(ApiError::Forbidden("That password is wrong.".into()));
            }
        }
        let user = user_by_id(&state.db, user_id)
            .await?
            .ok_or_else(|| ApiError::NotFound("This person is not in the workspace.".into()))?;
        let admins = set_admin(&state, &user, form.admin, Some(access.me.id)).await?;
        let said = if form.admin {
            words("{who} made {whom} an admin of this server.")
        } else {
            words("{who} took admin of this server from {whom}.")
        };
        let said = said.with("who", &access.me.display_name).with("whom", &user.display_name).into();
        let others: Vec<Id> = admins.iter().map(|a| a.id).chain([user.id]).filter(|id| *id != access.me.id).collect();
        tell_people(&state, &others, &said).await;
        Ok(Json(admins.iter().map(|a| a.id).collect()))
    })
    .await
}

/// Tells some people something of Polybius's own, each in their conversation with the workspace's agent (if it has
/// one), as Polybius's notice.
pub(crate) async fn tell_people(state: &AppState, people: &[Id], said: &Notice) {
    let Ok(users) = all_users(&state.db).await else { return };
    let Some(agent) = users.iter().find(|u| u.is_agent) else { return };
    for id in people {
        let direct = {
            let _gate = state.writes.lock().await;
            crate::chat::direct_between(state, *id, agent.id).await
        };
        match direct {
            Ok((channel, _)) => {
                if let Err(e) = crate::chat::post_notice(state, channel.id, agent, None, said).await {
                    tracing::error!("Could not tell party {id} that the admins changed: {e:?}");
                }
            }
            Err(e) => tracing::error!("Could not tell party {id} that the admins changed: {e:?}"),
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Heads.

/// Makes `user` a head of the workspace, or no longer. An agent is never one, and the last head stays one. Answers them
/// as they are now, and tells everyone (their badge changes).
pub async fn set_head(state: &AppState, user: &User, on: bool) -> ApiResult<User> {
    if user.is_agent {
        return Err(ApiError::BadRequest("An agent is never a head.".into()));
    }
    {
        let _writing = state.writes.lock().await;
        let heads = heads(&state.db).await?;
        let is = heads.iter().any(|h| h.id == user.id);
        if is == on {
            let already = if on { words("{name} is a head already.") } else { words("{name} is not a head.") };
            return Err(ApiError::BadRequest(already.with("name", &user.display_name)));
        }
        if !on && heads.len() <= 1 {
            return Err(ApiError::BadRequest(
                words("{name} is the workspace's last head: make someone else a head first.").with("name", &user.display_name),
            ));
        }
        let role = if on { Role::Head } else { Role::Member };
        crate::accounts::join(&state.accounts, state.workspace.id, user.id, role).await?;
        crate::accounts::mirror_parties(&state.accounts, &state.db, state.workspace.id, Some(user.id)).await?;
    }
    let user = user_by_id(&state.db, user.id).await?.ok_or(ApiError::Internal)?;
    tracing::info!("@{} {} a head", user.username, if on { "is now" } else { "is no longer" });
    state.live.send_all(Event::UserUpdated(user.clone()));
    // (Passing watching on goes with being a head.)
    tell_powers(state).await;
    Ok(user)
}

/// `PUT /api/parties/{user_id}/head`: a head makes someone a head of the workspace, or no longer.
pub async fn edit_head(
    State(state): State<AppState>,
    access: Access,
    Path(user_id): Path<Id>,
    Json(form): Json<HeadGrant>,
) -> ApiResult<Json<User>> {
    access.require(Act::MakeHead)?;
    to_completion(async move {
        let user = user_by_id(&state.db, user_id)
            .await?
            .ok_or_else(|| ApiError::NotFound("This person is not in the workspace.".into()))?;
        Ok(Json(set_head(&state, &user, form.head).await?))
    })
    .await
}

// ---------------------------------------------------------------------------------------------------------------------
// Leads.

/// Makes `user_id` a lead of `channel`, or no longer. A lead is a person in it, and a channel keeps one lead at least.
/// The caller holds `state.writes`. Answers the channel as it is now, and tells its members.
pub async fn set_lead(state: &AppState, channel: &Channel, user_id: Id, on: bool) -> ApiResult<Channel> {
    if channel.kind != ChannelKind::Channel || channel.archived_at.is_some() {
        return Err(ApiError::NotFound("This channel does not exist.".into()));
    }
    let user = user_by_id(&state.db, user_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("This person is not in the workspace.".into()))?;
    if user.is_agent {
        return Err(ApiError::BadRequest("An agent never leads a channel.".into()));
    }
    if !channel.members.contains(&user_id) {
        return Err(ApiError::BadRequest(words("{name} is not in this channel.").with("name", &user.display_name)));
    }
    let leads = access::leads(channel, user_id);
    if leads == on {
        let already =
            if on { words("{name} leads this channel already.") } else { words("{name} does not lead this channel.") };
        return Err(ApiError::BadRequest(already.with("name", &user.display_name)));
    }
    if !on && channel.leads.iter().filter(|l| channel.members.contains(l)).count() <= 1 {
        return Err(ApiError::BadRequest(
            words("{name} is the channel's last lead: make someone else its lead first.").with("name", &user.display_name),
        ));
    }
    let role = if on { Role::Lead } else { Role::Member };
    state
        .db
        .conn()
        .await
        .execute("UPDATE members SET role = ?1 WHERE channel_id = ?2 AND user_id = ?3", (role.id(), channel.id, user_id))
        .await?;
    let channel = crate::chat::channel_by_id(&state.db, channel.id).await?.ok_or(ApiError::Internal)?;
    state.live.send(crate::chat::audience(&channel), Event::ChannelUpdated(channel.clone()));
    Ok(channel)
}

/// Whether `user_id` may leave `channel`, or be taken out of it: never its last lead.
pub fn may_leave(channel: &Channel, user_id: Id) -> ApiResult<()> {
    let leads: Vec<&Id> = channel.leads.iter().filter(|l| channel.members.contains(l)).collect();
    if leads == [&user_id] {
        return Err(ApiError::BadRequest(
            "The channel's last lead cannot leave it: make someone else its lead first, or archive it.".into(),
        ));
    }
    Ok(())
}

/// `PUT /api/channels/{id}/leads/{user_id}` and `DELETE …` (also at `…/managers/…`, as the release before had it): a
/// head, or one of the channel's leads, makes a member of it a lead, or no longer.
pub async fn grant_lead(
    State(state): State<AppState>,
    access: Access,
    Path((id, user_id)): Path<(Id, Id)>,
) -> ApiResult<Json<Channel>> {
    change_lead(state, access, id, user_id, true).await
}

/// (See `grant_lead`.)
pub async fn revoke_lead(
    State(state): State<AppState>,
    access: Access,
    Path((id, user_id)): Path<(Id, Id)>,
) -> ApiResult<Json<Channel>> {
    change_lead(state, access, id, user_id, false).await
}

async fn change_lead(state: AppState, access: Access, id: Id, user_id: Id, on: bool) -> ApiResult<Json<Channel>> {
    to_completion(async move {
        let _gate = state.writes.lock().await;
        let channel = crate::chat::channel_to_run(&state.db, id, &access).await?;
        access.require_for(Act::GrantLead, &channel)?;
        Ok(Json(set_lead(&state, &channel, user_id, on).await?))
    })
    .await
}

// ---------------------------------------------------------------------------------------------------------------------
// What always holds.

/// Brings the workspace to what always holds, at each start: a head if it has people but none (its first admin, else
/// its first person), and a lead in each channel left without one (its creator if they are in it, else the person in
/// it longest); and the watchers granted before grants were kept become grants, by its first admin.
pub async fn settle(state: &AppState) -> ApiResult<()> {
    let db = &state.db;
    let users = all_users(db).await?;
    let grants = grants(db).await?;
    let parties = Parties::of(&users);
    let first_admin = users.iter().find(|u| powers_from(&grants, &parties, u.id).admin).map(|u| u.id);
    if parties.heads.is_empty()
        && let Some(head) = first_admin.or_else(|| users.iter().find(|u| !u.is_agent).map(|u| u.id))
    {
        crate::accounts::join(&state.accounts, state.workspace.id, head, Role::Head).await?;
        crate::accounts::mirror_parties(&state.accounts, db, state.workspace.id, Some(head)).await?;
        tracing::info!("The workspace had no head: party {head} is one now.");
    }
    let people: HashSet<Id> = users.iter().filter(|u| !u.is_agent).map(|u| u.id).collect();
    for channel in crate::chat::all_channels(db).await? {
        if channel.leads.iter().any(|l| channel.members.contains(l) && people.contains(l)) {
            continue;
        }
        let in_it: Vec<Id> = channel.members.iter().copied().filter(|m| people.contains(m)).collect();
        let Some(lead) = in_it.iter().copied().find(|m| *m == channel.created_by).or_else(|| in_it.first().copied()) else {
            continue;
        };
        db.conn()
            .await
            .execute("UPDATE members SET role = 'lead' WHERE channel_id = ?1 AND user_id = ?2", (channel.id, lead))
            .await?;
        tracing::info!("The channel {} had no lead: party {lead} leads it now.", channel.id);
    }
    if let Some(kept) = crate::db::setting(db, crate::monitor::GRANTS_KEY).await? {
        let known: HashSet<Id> = users.iter().map(|u| u.id).collect();
        for id in kept.split(',').filter_map(|s| s.trim().parse::<Id>().ok()).filter(|id| known.contains(id)) {
            state
                .accounts
                .conn()
                .await
                .execute(
                    "INSERT OR IGNORE INTO grants (user_id, power, granted_by, granted_at) VALUES (?1, 'monitor', ?2, ?3)",
                    (id, first_admin, now()),
                )
                .await?;
        }
        crate::accounts::mirror_grants(&state.accounts, db).await?;
        crate::db::set_setting(db, crate::monitor::GRANTS_KEY, None).await?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn grant(user_id: Id, power: &str, granted_by: Option<Id>) -> Grant {
        Grant { user_id, power: power.into(), granted_by }
    }

    #[test]
    fn a_passed_on_watch_lapses_with_whoever_passed_it() {
        // 1 an admin and a head, 2 a head watching by an admin's grant, 3 a member, 4 an agent, 5 a member.
        let parties = Parties { heads: [1, 2].into(), agents: [4].into() };
        let mut grants = vec![
            grant(1, ADMIN, None),
            grant(2, MONITOR, Some(1)),
            grant(3, MONITOR_PASSED, Some(2)),
            grant(4, MONITOR_PASSED, Some(1)),
            grant(4, ADMIN, None),
            grant(5, MONITOR_PASSED, Some(3)),
        ];
        let powers = |grants: &[Grant], parties: &Parties, id| powers_from(grants, parties, id);
        assert_eq!(
            powers(&grants, &parties, 1),
            Powers { admin: true, may_update: true, may_monitor: true, delegates_monitor: true }
        );
        assert_eq!(powers(&grants, &parties, 2), Powers { may_monitor: true, delegates_monitor: true, ..Powers::default() });
        assert!(powers(&grants, &parties, 3).may_monitor && !powers(&grants, &parties, 3).delegates_monitor);
        // An agent is never an admin; one level only: what a member passes on counts for nothing.
        assert_eq!(powers(&grants, &parties, 4), Powers { may_monitor: true, ..Powers::default() });
        assert!(!powers(&grants, &parties, 5).may_monitor);
        // The head no longer a head: what they passed on lapses (what an admin granted them stays).
        let demoted = Parties { heads: [1].into(), agents: [4].into() };
        assert!(!powers(&grants, &demoted, 3).may_monitor && powers(&grants, &demoted, 2).may_monitor);
        // Their own grant taken back: the same.
        grants.retain(|g| !(g.user_id == 2 && g.power == MONITOR));
        assert!(!powers(&grants, &parties, 3).may_monitor);
    }

    #[tokio::test]
    async fn a_workspace_from_before_gets_its_heads_leads_and_grants() {
        let folder = std::env::temp_dir().join(format!("polybius-roles-migration-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("polybius.db").to_string_lossy().into_owned();
        {
            // One admin (Ada), Bo who may deploy and manages #design (which Ada left), Cy who made #plans (no manager),
            // an archived channel, a direct conversation, and the watchers kept in a setting.
            let db = Db::open_before(&path, 31).await.unwrap();
            db.conn()
                .await
                .execute_batch(
                    "INSERT INTO users (username, display_name, password_hash, is_admin, is_agent, may_deploy, created_at)
                     VALUES ('ada', 'Ada', '!', 1, 0, 0, 1), ('bo', 'Bo', '!', 0, 0, 1, 2), ('cy', 'Cy', '!', 0, 0, 0, 3),
                            ('claude', 'Claude', '!', 0, 1, 1, 4);
                     INSERT INTO channels (kind, name, display_name, created_by, created_at)
                     VALUES ('channel', 'design', 'Design', 2, 10), ('channel', 'plans', 'Plans', 3, 11),
                            ('channel', 'old', 'Old', 1, 12), ('direct', '', '', 1, 13);
                     UPDATE channels SET archived_at = 50 WHERE id = 3;
                     INSERT INTO members (channel_id, user_id, joined_at, may_manage)
                     VALUES (1, 2, 10, 1), (1, 3, 11, 0), (1, 4, 12, 0), (2, 1, 11, 0), (2, 3, 12, 0), (4, 1, 13, 0),
                            (4, 4, 13, 0);
                     INSERT INTO settings (key, value) VALUES ('monitor_parties', '3,4,99');",
                )
                .await
                .unwrap();
        }
        // (Opened as the server opens it: migrated, adopted into the installation's accounts, settled.)
        let state = crate::open_workspace(crate::layout::Layout::legacy(&folder)).await.unwrap();
        let db = state.db.clone();
        let users = all_users(&db).await.unwrap();
        let roles: Vec<Role> = users.iter().map(|u| u.role).collect();
        assert_eq!(roles, [Role::Head, Role::Member, Role::Member, Role::Agent]);
        let grants = grants(&db).await.unwrap();
        let parties = Parties::of(&users);
        let powers = |id| powers_from(&grants, &parties, id);
        assert_eq!(powers(1), Powers { admin: true, may_update: true, may_monitor: true, delegates_monitor: true });
        assert_eq!(powers(2), Powers { may_update: true, ..Powers::default() });
        assert_eq!(powers(3), Powers { may_monitor: true, ..Powers::default() });
        assert_eq!(powers(4), Powers { may_update: true, may_monitor: true, ..Powers::default() });
        assert!(grants.iter().filter(|g| g.power == MONITOR).all(|g| g.granted_by == Some(1)));
        assert_eq!(crate::db::setting(&db, crate::monitor::GRANTS_KEY).await.unwrap(), None);
        // The admin leads every channel, back in those they had left; who managed one leads it too.
        let channel = |id| {
            let db = db.clone();
            async move { crate::chat::channel_by_id(&db, id).await.unwrap().unwrap() }
        };
        let design = channel(1).await;
        let mut leads = design.leads.clone();
        leads.sort_unstable();
        assert_eq!((design.members, leads), (vec![1, 2, 3, 4], vec![1, 2]));
        assert_eq!(channel(2).await.leads, [1]);
        let (old, direct) = (channel(3).await, channel(4).await);
        assert!(old.members.is_empty() && old.leads.is_empty() && direct.leads.is_empty());
        assert_eq!(direct.members, [1, 4]);
        assert_eq!(admins(&db).await.unwrap().iter().map(|u| u.id).collect::<Vec<_>>(), [1]);

        // A channel left without a lead gets one at the next start: its creator, if in it, else whoever has been in it
        // longest; a workspace with people but no head, its first admin.
        db.conn().await.execute_batch("UPDATE members SET role = 'member' WHERE channel_id = 2;").await.unwrap();
        settle(&state).await.unwrap();
        assert_eq!(channel(2).await.leads, [3]);
        db.conn()
            .await
            .execute_batch(
                "DELETE FROM members WHERE channel_id = 2 AND user_id = 3; UPDATE members SET role = 'member';
                 UPDATE users SET role = 'member' WHERE id = 1;",
            )
            .await
            .unwrap();
        settle(&state).await.unwrap();
        assert_eq!(channel(2).await.leads, [1]);
        assert_eq!(heads(&db).await.unwrap().iter().map(|u| u.id).collect::<Vec<_>>(), [1]);
        let mut leads = channel(1).await.leads;
        leads.sort_unstable();
        assert_eq!(leads, [2], "Bo made #design");
        drop((db, state));
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[tokio::test]
    async fn the_last_head_and_the_last_admin_stay_ones() {
        let (state, data, users) = crate::deploy::tests::people("access-last").await;
        let (ada, bo, claude) = (&users[0], &users[1], &users[3]);
        let ids = |people: Vec<User>| people.iter().map(|u| u.id).collect::<Vec<_>>();
        // Heads: never an agent, and the last one stays.
        assert!(matches!(set_head(&state, ada, false).await, Err(ApiError::BadRequest(_))));
        assert!(matches!(set_head(&state, claude, true).await, Err(ApiError::BadRequest(_))));
        let mut heard = state.live.listen();
        assert_eq!(set_head(&state, bo, true).await.unwrap().role, Role::Head);
        assert!(heard.drain().iter().any(|(to, e)| to.is_none() && matches!(e, Event::UserUpdated(u) if u.id == bo.id)));
        assert!(matches!(set_head(&state, bo, true).await, Err(ApiError::BadRequest(_))));
        assert_eq!(ids(heads(&state.db).await.unwrap()), [ada.id, bo.id]);
        assert_eq!(set_head(&state, ada, false).await.unwrap().role, Role::Member);
        assert!(matches!(set_head(&state, bo, false).await, Err(ApiError::BadRequest(_))));
        // Admins: never an agent, and the last one stays; there may be several.
        assert!(matches!(set_admin(&state, ada, false, None).await, Err(ApiError::BadRequest(_))));
        assert!(matches!(set_admin(&state, claude, true, None).await, Err(ApiError::BadRequest(_))));
        let mut heard = state.live.listen();
        assert_eq!(ids(set_admin(&state, bo, true, Some(ada.id)).await.unwrap()), [ada.id, bo.id]);
        let told = heard.drain();
        assert!(told.iter().any(|(to, e)| *to == Some(vec![ada.id, bo.id]) && *e == Event::AdminsChanged(vec![ada.id, bo.id])));
        assert!(told.iter().any(|(to, e)| *to == Some(vec![bo.id]) && matches!(e, Event::PowersChanged(p) if p.admin)));
        assert_eq!(ids(set_admin(&state, ada, false, None).await.unwrap()), [bo.id]);
        assert!(!powers(&state.db, ada).await.unwrap().admin && powers(&state.db, bo).await.unwrap().admin);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn heads_and_admins_only_through_their_endpoints() {
        let (state, data, users) = crate::deploy::tests::people("access-endpoints").await;
        let (ada, bo, cy) = (&users[0], &users[1], &users[2]);
        let hash = crate::auth::hash_password("correct horse battery".into()).await.unwrap();
        state.accounts.conn().await.execute("UPDATE users SET password_hash = ?1 WHERE id = ?2", (hash, ada.id)).await.unwrap();
        // A member makes no one a head, sees no admins and makes no one an admin.
        let head = |by: User, id: Id, on: bool| {
            let state = state.clone();
            async move {
                let access = as_access(&state, &by).await;
                edit_head(State(state.clone()), access, Path(id), Json(HeadGrant { head: on })).await.map(|j| j.0)
            }
        };
        let admin = |by: User, id: Id, password: &str| {
            let (state, password) = (state.clone(), password.to_owned());
            async move {
                let access = as_access(&state, &by).await;
                let form = Json(AdminGrant { admin: true, password, passkey: None });
                edit_admin(State(state.clone()), access, Path(id), form).await.map(|j| j.0)
            }
        };
        assert!(matches!(head(bo.clone(), bo.id, true).await, Err(ApiError::Forbidden(_))));
        assert!(matches!(list_admins(State(state.clone()), as_access(&state, bo).await).await, Err(ApiError::Forbidden(_))));
        assert!(matches!(admin(bo.clone(), bo.id, "correct horse battery").await, Err(ApiError::Forbidden(_))));
        // A head makes a head; an admin makes an admin, with their password typed again.
        assert_eq!(head(ada.clone(), bo.id, true).await.unwrap().role, Role::Head);
        assert!(matches!(admin(bo.clone(), cy.id, "correct horse battery").await, Err(ApiError::Forbidden(_))));
        assert!(matches!(admin(ada.clone(), cy.id, "wrong horse battery").await, Err(ApiError::Forbidden(_))));
        assert_eq!(admin(ada.clone(), cy.id, "correct horse battery").await.unwrap(), [ada.id, cy.id]);
        assert_eq!(list_admins(State(state.clone()), as_access(&state, cy).await).await.unwrap().0, [ada.id, cy.id]);
        // (A head is no admin, an admin no head: Cy, an admin, makes no head.)
        assert!(matches!(head(cy.clone(), cy.id, true).await, Err(ApiError::Forbidden(_))));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn no_one_reaches_beyond_their_role() {
        let (state, data, users) = crate::deploy::tests::people("access-isolation").await;
        let (ada, bo, cy) = (&users[0], &users[1], &users[2]);
        let make = |name: &'static str, members: Vec<Id>| crate::chat::make_channel(&state, ada, name, "", None, members);
        let design = make("Design", vec![bo.id, cy.id]).await.unwrap();
        let plans = make("Plans", vec![bo.id]).await.unwrap();
        let secret = make("Secret", Vec::new()).await.unwrap();
        set_lead(&state, &design, bo.id, true).await.unwrap();
        let lead = |by: User, id: Id, user: Id| {
            let state = state.clone();
            async move { grant_lead(State(state.clone()), as_access(&state, &by).await, Path((id, user))).await }
        };
        let rename = |by: &User, id: Id| {
            let form = Json(polybius_protocol::EditChannel { display_name: Some("Mine".into()), ..Default::default() });
            crate::chat::edit_channel(State(state.clone()), CurrentUser(by.clone()), Path(id), form)
        };
        // A lead runs their own channel only: one they are in but do not lead, nothing; one they are not in, not found.
        assert!(lead(bo.clone(), design.id, cy.id).await.is_ok());
        assert!(matches!(lead(bo.clone(), plans.id, bo.id).await, Err(ApiError::Forbidden(_))));
        assert!(matches!(lead(bo.clone(), secret.id, bo.id).await, Err(ApiError::NotFound(_))));
        assert!(matches!(rename(bo, plans.id).await, Err(ApiError::Forbidden(_))));
        assert!(matches!(rename(bo, secret.id).await, Err(ApiError::NotFound(_))));
        // A member uses none of a head's endpoints.
        let form = Json(polybius_protocol::NewChannel {
            display_name: "Cy's".into(),
            topic: String::new(),
            icon: None,
            members: Vec::new(),
        });
        let made = crate::chat::create_channel(State(state.clone()), CurrentUser(cy.clone()), form).await;
        assert!(matches!(made, Err(ApiError::Forbidden(_))));
        let invited = crate::auth::invite(State(state.clone()), CurrentUser(cy.clone())).await;
        assert!(matches!(invited, Err(ApiError::Forbidden(_))));
        assert!(matches!(
            crate::parties::list(State(state.clone()), CurrentUser(cy.clone())).await,
            Err(ApiError::Forbidden(_))
        ));
        assert!(matches!(crate::order::reorder(&state, cy, &[design.id]).await, Err(ApiError::Forbidden(_))));
        // A head who is no admin runs every channel, even one they are not in, but has no terminal, and changes neither
        // where updates come from, the backups nor the address.
        set_head(&state, bo, true).await.unwrap();
        let bo = &crate::auth::user_by_id(&state.db, bo.id).await.unwrap().unwrap();
        assert!(rename(bo, secret.id).await.is_ok());
        let standing = standing(&state.db, bo).await.unwrap();
        assert!(!access::may(&standing, Act::UseTerminal, None) && !crate::terminal::offered(&standing));
        let source = polybius_protocol::EditUpdates { source: Some("https://example.com/x.git".into()), ..Default::default() };
        assert!(matches!(crate::updates::choose(&state, Some(bo), &source).await, Err(ApiError::Forbidden(_))));
        let backups = crate::backups::view(State(state.clone()), CurrentUser(bo.clone())).await;
        assert!(matches!(backups, Err(ApiError::Forbidden(_))));
        let address = crate::address::view(State(state.clone()), CurrentUser(bo.clone())).await;
        assert!(matches!(address, Err(ApiError::Forbidden(_))));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// A party as the server reads them for a request that checks what they may do.
    pub(crate) async fn as_access(state: &AppState, user: &User) -> Access {
        let me = crate::auth::user_by_id(&state.db, user.id).await.unwrap().unwrap();
        let standing = standing(&state.db, &me).await.unwrap();
        Access { me, standing }
    }
}
