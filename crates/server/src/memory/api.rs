//! The app's ways to an agent's memory (see `memory` for who sees and changes what):
//!
//! - `GET /api/agents/{id}/memory`: the heads browse what they may see of it (by kind, audience and state, searched),
//!   with how many private memories each member has (never what they are) and how many proposals wait for them;
//!   `DELETE` erases it whole.
//! - `GET /api/agents/{id}/memory/core`: the core it would be given now, for a place and the person it would work for
//!   (that person's private memories counted, not shown, unless it is oneself).
//! - `GET` and `PUT /api/agents/{id}/memory/source`: Polybius's memory or its own file, with its old file's import.
//! - `POST /api/agents/{id}/memory/import`: imports its old file (see `import`).
//! - `POST /api/agents/{id}/memory/decide`: accepts or rejects proposals, each by whoever may change its audience.
//! - `GET` and `DELETE /api/agents/{id}/memory/mine`: what it knows of oneself (one's private memories, and those about
//!   one), and erasing all of it.
//! - `GET /api/channels/{id}/memory`: a channel's memories, for its members (its leads change them).
//! - `PATCH /api/memories/{id}` (correct, pin), `POST /api/memories/{id}/forget`, `DELETE /api/memories/{id}` (erase,
//!   for whom it is about or whose alone it is), `GET /api/memories/{id}/history`.

use axum::{
    Json,
    extract::{Path, Query, State},
};
use polybius_protocol::words::words;
use polybius_protocol::{
    Id, OldId, User,
    access::Act,
    memory::{
        Audience, DecideMemories, Decided, EditMemory, ForgetMemory, Memory, MemoryCore, MemoryKind, MemoryList,
        MemoryRevision, MemorySource, MemoryStatus, PrivateCount, clean_text,
    },
};
use serde::Deserialize;

use super::{Viewer, edits, erases, for_viewer, reads};
use crate::{
    AppState,
    auth::CurrentUser,
    error::{ApiError, ApiResult},
};

/// The agent `id`, for a head: refused to anyone else, not found if it is not an agent.
async fn agent_for_head(state: &AppState, me: &User, id: OldId) -> ApiResult<User> {
    crate::access::require_role(me, Act::ManageAgent)?;
    agent(state, id).await
}

/// The agent `id`, not found if it is not one.
async fn agent(state: &AppState, id: OldId) -> ApiResult<User> {
    crate::auth::user_by_id(&state.db, id)
        .await?
        .filter(|u| u.is_agent)
        .ok_or_else(|| ApiError::NotFound("There is no such agent.".into()))
}

/// The memory `id`, if `viewer` sees it (else not found, whether it exists or not).
async fn seen(state: &AppState, viewer: &Viewer, id: OldId) -> ApiResult<Memory> {
    super::by_id(&state.db, id)
        .await?
        .filter(|m| reads(m, viewer))
        .ok_or_else(|| ApiError::NotFound("There is no such memory.".into()))
}

use super::decides as edits_audience;

/// What the heads ask to see of an agent's memory.
#[derive(Debug, Default, Deserialize)]
pub struct MemoryQuery {
    pub kind: Option<String>,
    pub audience: Option<String>,
    /// `active` (when not given), `proposed`, `forgotten` or `all`.
    pub status: Option<String>,
    /// Only a channel's (with `audience` `channel`).
    pub channel: Option<Id>,
    /// Words to search for (best first).
    pub q: Option<String>,
}

/// Memories as asked: of a kind, an audience and a state, searched (best first) or the newest first.
fn filtered(memories: Vec<Memory>, query: &MemoryQuery, users: &[User]) -> ApiResult<Vec<Memory>> {
    let bad =
        |what: polybius_protocol::words::Words| ApiError::BadRequest(words("There is no such {what}.").with("what", what));
    let kind = query
        .kind
        .as_deref()
        .filter(|k| !k.is_empty())
        .map(|k| MemoryKind::from_id(k).ok_or_else(|| bad(words("kind"))))
        .transpose()?;
    let audience = query
        .audience
        .as_deref()
        .filter(|a| !a.is_empty())
        .map(|a| Audience::from_id(a).ok_or_else(|| bad(words("audience"))))
        .transpose()?;
    let status = match query.status.as_deref().unwrap_or("active") {
        "all" => None,
        status => Some(MemoryStatus::from_id(status).ok_or_else(|| bad(words("state")))?),
    };
    let mut kept: Vec<Memory> = memories
        .into_iter()
        .filter(|m| kind.is_none_or(|k| m.kind == k))
        .filter(|m| audience.is_none_or(|a| m.audience == a))
        .filter(|m| status.is_none_or(|s| m.status == s))
        .filter(|m| query.channel.is_none_or(|c| m.audience == Audience::Channel && m.audience_id == Some(c)))
        .collect();
    let words = query.q.as_deref().unwrap_or_default();
    if super::search::words(words).is_empty() {
        kept.sort_by_key(|m| (-m.updated_at, -m.id));
        return Ok(kept);
    }
    let documents: Vec<(OldId, String)> = kept
        .iter()
        .map(|m| {
            let about = m
                .subject_id
                .and_then(|s| users.iter().find(|u| u.id == s))
                .map(|u| u.display_name.as_str())
                .unwrap_or_default();
            (
                m.id,
                format!(
                    "{} {} {} {about}",
                    m.key.as_deref().unwrap_or_default(),
                    m.summary.as_deref().unwrap_or_default(),
                    m.text
                ),
            )
        })
        .collect();
    let ranked = super::search::rank(words, &documents);
    Ok(ranked.into_iter().filter_map(|(id, _)| kept.iter().find(|m| m.id == id).cloned()).collect())
}

/// `GET /api/agents/{id}/memory`: what a head may see of the agent's memory, as asked (see the module's notes).
pub async fn list(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<OldId>,
    Query(query): Query<MemoryQuery>,
) -> ApiResult<Json<MemoryList>> {
    let agent = agent_for_head(&state, &me, id).await?;
    let viewer = Viewer::of(&state.db, &me).await?;
    let users = crate::auth::all_users(&state.db).await?;
    let memories = super::of_agent(&state.db, agent.id).await?;
    let mut private: Vec<PrivateCount> = Vec::new();
    for memory in memories.iter().filter(|m| m.audience == Audience::Member && m.status != MemoryStatus::Forgotten) {
        let Some(member) = memory.audience_id.filter(|m| *m != crate::ids::person(me.id)) else { continue };
        let Some(member) = users.iter().find(|u| crate::ids::person(u.id) == member).map(|u| u.id) else { continue };
        match private.iter_mut().find(|p| p.member_id == member) {
            Some(count) => count.count += 1,
            None => private.push(PrivateCount { member_id: member, count: 1 }),
        }
    }
    let proposed = memories.iter().filter(|m| m.status == MemoryStatus::Proposed && edits_audience(m, &viewer)).count();
    let visible: Vec<Memory> = memories.into_iter().filter(|m| reads(m, &viewer)).collect();
    let listed = filtered(visible, &query, &users)?.into_iter().map(|m| for_viewer(m, &viewer)).collect();
    Ok(Json(MemoryList { memories: listed, private, proposed: u32::try_from(proposed).unwrap_or(u32::MAX) }))
}

/// `DELETE /api/agents/{id}/memory`: a head erases the agent's whole memory, private memories included. Answers how
/// many memories went.
pub async fn erase_all(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<OldId>,
) -> ApiResult<Json<u32>> {
    let agent = agent_for_head(&state, &me, id).await?;
    let erased = super::erase_all(&state.db, agent.id).await?;
    tracing::info!("{} erased the whole memory of {} ({erased} memories)", me.username, agent.username);
    Ok(Json(u32::try_from(erased).unwrap_or(u32::MAX)))
}

/// Where a core preview is for, and for whom.
#[derive(Debug, Default, Deserialize)]
pub struct CoreQuery {
    pub channel: Option<Id>,
    pub thread: Option<Id>,
    /// The person it would work for (oneself when not given).
    pub asker: Option<OldId>,
}

/// `GET /api/agents/{id}/memory/core`: the core the agent would be given now (a head only), for a place and whom it
/// would work for: their private memories are counted, not shown, unless they are oneself.
pub async fn core(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<OldId>,
    Query(query): Query<CoreQuery>,
) -> ApiResult<Json<MemoryCore>> {
    let agent = agent_for_head(&state, &me, id).await?;
    let asker = match query.asker {
        Some(asker) => crate::auth::user_by_id(&state.db, asker)
            .await?
            .filter(|u| !u.is_agent)
            .ok_or_else(|| ApiError::NotFound("There is no such person.".into()))?,
        None => me.clone(),
    };
    let channel = match query.channel {
        Some(channel) => Some(
            crate::chat::channel_by_id(&state.db, channel)
                .await?
                .ok_or_else(|| ApiError::NotFound("There is no such conversation.".into()))?,
        ),
        None => None,
    };
    let place = channel.as_ref().map(|c| (c, query.thread));
    Ok(Json(super::session::core_for(&state, &agent, &asker, place, asker.id == me.id).await?))
}

/// `GET /api/agents/{id}/memory/source`: whether the agent's memory is Polybius's, whether it has an old file to
/// import, and its latest import (a head only).
pub async fn source(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<OldId>,
) -> ApiResult<Json<MemorySource>> {
    let agent = agent_for_head(&state, &me, id).await?;
    Ok(Json(source_of(&state, &agent).await))
}

async fn source_of(state: &AppState, agent: &User) -> MemorySource {
    let polybius = super::session::polybius(state, agent.id).await;
    let config = crate::agents::state_for(state, agent.id).await.layout.claude_config();
    MemorySource {
        polybius,
        old_file: super::session::old_file(&config).is_some(),
        import: super::import::status(state, agent.id).await,
        own_file: if polybius { None } else { super::session::own_file_size(&config) },
    }
}

/// `PUT /api/agents/{id}/memory/source`: a head moves the agent to Polybius's memory, or back to its own file (its
/// sessions starting from then on).
pub async fn set_source(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<OldId>,
    Json(form): Json<MemorySource>,
) -> ApiResult<Json<MemorySource>> {
    let agent = agent_for_head(&state, &me, id).await?;
    super::session::set(&state, &agent, form.polybius, &me).await?;
    Ok(Json(source_of(&state, &agent).await))
}

/// `POST /api/agents/{id}/memory/import`: a head imports the agent's old memory file (see `import`). Answers the
/// import under way.
pub async fn import(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<OldId>,
) -> ApiResult<Json<MemorySource>> {
    let agent = agent_for_head(&state, &me, id).await?;
    super::import::start(&state, &agent, &me, None, false).await.map_err(|e| ApiError::Conflict(e.into()))?;
    Ok(Json(source_of(&state, &agent).await))
}

/// `POST /api/agents/{id}/memory/decide`: accepts or rejects proposals of the agent's, each only by whoever may change
/// its audience (a head, for the workspace's and the agent's own; a lead or a head, for a channel's; the member, for
/// their private ones). A rejected proposal is erased.
pub async fn decide(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<OldId>,
    Json(form): Json<DecideMemories>,
) -> ApiResult<Json<Decided>> {
    let agent = agent(&state, id).await?;
    let viewer = Viewer::of(&state.db, &me).await?;
    let mut decided = Decided::default();
    let mut rejected = Vec::new();
    for id in form.ids {
        let memory = super::by_id(&state.db, id).await?;
        let Some(memory) =
            memory.filter(|m| m.agent_id == agent.id && m.status == MemoryStatus::Proposed && edits_audience(m, &viewer))
        else {
            decided.skipped += 1;
            continue;
        };
        if form.accept {
            super::accept(&state.db, &memory, me.id).await?;
            decided.accepted += 1;
        } else {
            rejected.push(memory.id);
            decided.rejected += 1;
        }
    }
    super::erase(&state.db, &rejected).await?;
    if decided.accepted + decided.rejected > 0 {
        tracing::info!("{} decided proposals of {}'s memory: {decided:?}", me.username, agent.username);
    }
    Ok(Json(decided))
}

/// What the agent `agent` knows of `me`: their private memories and those about them (proposals, and forgotten ones,
/// too).
fn of_me(memories: Vec<Memory>, me: OldId) -> Vec<Memory> {
    memories
        .into_iter()
        .filter(|m| m.subject_id == Some(me) || (m.audience == Audience::Member && m.audience_id == Some(crate::ids::person(me))))
        .collect()
}

/// `GET /api/agents/{id}/memory/mine`: what the agent knows of the one asking (anyone): their private memories and those
/// about them, newest first.
pub async fn mine(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<OldId>,
) -> ApiResult<Json<MemoryList>> {
    let agent = agent(&state, id).await?;
    let viewer = Viewer::of(&state.db, &me).await?;
    let mut memories = of_me(super::of_agent(&state.db, agent.id).await?, me.id);
    memories.sort_by_key(|m| (-m.updated_at, -m.id));
    let proposed = memories.iter().filter(|m| m.status == MemoryStatus::Proposed && edits_audience(m, &viewer)).count();
    let memories = memories.into_iter().map(|m| for_viewer(m, &viewer)).collect();
    Ok(Json(MemoryList { memories, private: Vec::new(), proposed: u32::try_from(proposed).unwrap_or(u32::MAX) }))
}

/// `DELETE /api/agents/{id}/memory/mine`: the one asking has the agent forget everything it knows of them: their private
/// memories and those about them are erased. Answers how many.
pub async fn erase_mine(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<OldId>,
) -> ApiResult<Json<u32>> {
    let agent = agent(&state, id).await?;
    let ids: Vec<OldId> = of_me(super::of_agent(&state.db, agent.id).await?, me.id).iter().map(|m| m.id).collect();
    super::erase(&state.db, &ids).await?;
    tracing::info!("{} had {} forget all it knew of them ({} memories)", me.username, agent.username, ids.len());
    Ok(Json(u32::try_from(ids.len()).unwrap_or(u32::MAX)))
}

/// `GET /api/channels/{id}/memory`: a channel's memories, every agent's, newest first: for its members and the heads (its
/// leads and the heads may change them).
pub async fn of_channel(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
    Query(query): Query<MemoryQuery>,
) -> ApiResult<Json<MemoryList>> {
    let id = id.id(polybius_protocol::Kind::Channel);
    let channel = crate::chat::channel_by_id(&state.db, id).await?;
    let viewer = Viewer::of(&state.db, &me).await?;
    let Some(channel) = channel.filter(|c| viewer.head || c.members.contains(&me.id)) else {
        return Err(ApiError::NotFound("This channel does not exist.".into()));
    };
    let users = crate::auth::all_users(&state.db).await?;
    let memories: Vec<Memory> = super::every(&state.db)
        .await?
        .into_iter()
        .filter(|m| m.audience == Audience::Channel && m.audience_id == Some(channel.id) && reads(m, &viewer))
        .collect();
    let proposed = memories.iter().filter(|m| m.status == MemoryStatus::Proposed && edits_audience(m, &viewer)).count();
    let query = MemoryQuery { status: query.status.or(Some("all".into())), ..query };
    let listed = filtered(memories, &query, &users)?.into_iter().map(|m| for_viewer(m, &viewer)).collect();
    Ok(Json(MemoryList { memories: listed, private: Vec::new(), proposed: u32::try_from(proposed).unwrap_or(u32::MAX) }))
}

/// `PATCH /api/memories/{id}`: corrects a fact's or a skill's text (its text before goes into its history), a skill's
/// line, or pins a fact or no longer: by whoever may change it (pinning, only whoever may change its audience).
pub async fn edit(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<OldId>,
    Json(form): Json<EditMemory>,
) -> ApiResult<Json<Memory>> {
    let viewer = Viewer::of(&state.db, &me).await?;
    let memory = seen(&state, &viewer, id).await?;
    if !edits(&memory, &viewer) {
        return Err(ApiError::Forbidden("You may not change this memory.".into()));
    }
    if memory.status == MemoryStatus::Forgotten {
        return Err(ApiError::Conflict("This memory is forgotten.".into()));
    }
    let mut memory = memory;
    if form.text.is_some() || form.summary.is_some() {
        if memory.kind == MemoryKind::Episode {
            return Err(ApiError::BadRequest("An episode is never changed: forget it, or erase it.".into()));
        }
        let text = match &form.text {
            Some(text) => clean_text(memory.kind, text).map_err(|e| ApiError::BadRequest(e.into()))?,
            None => memory.text.clone(),
        };
        let summary = match (&form.summary, memory.kind) {
            (Some(_), MemoryKind::Fact) => return Err(ApiError::BadRequest("Only a skill has a line of its own.".into())),
            (Some(line), _) => Some(line.trim().chars().take(200).collect::<String>()),
            (None, _) => None,
        };
        if text != memory.text || summary.as_ref().is_some_and(|s| Some(s) != memory.summary.as_ref()) {
            let seen = Some(memory.revision);
            memory = super::rewrite(&state.db, &memory, &text, summary.as_deref(), Some(me.id), Some("corrected"), seen).await?;
            tracing::info!("{} corrected memory {}", me.username, memory.id);
        }
    }
    if let Some(pinned) = form.pinned {
        if memory.kind != MemoryKind::Fact {
            return Err(ApiError::BadRequest("Only facts are pinned.".into()));
        }
        if !edits_audience(&memory, &viewer) {
            return Err(ApiError::Forbidden("Only whoever may change its audience pins it.".into()));
        }
        super::set_pinned(&state.db, memory.id, pinned).await?;
    }
    let memory = super::by_id(&state.db, id).await?.ok_or(ApiError::Internal)?;
    Ok(Json(for_viewer(memory, &viewer)))
}

/// `POST /api/memories/{id}/forget`: forgets a memory, with why: by whoever may change it.
pub async fn forget(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<OldId>,
    Json(form): Json<ForgetMemory>,
) -> ApiResult<Json<Memory>> {
    let viewer = Viewer::of(&state.db, &me).await?;
    let memory = seen(&state, &viewer, id).await?;
    if !edits(&memory, &viewer) {
        return Err(ApiError::Forbidden("You may not change this memory.".into()));
    }
    let reason = form.reason.trim();
    let reason = if reason.is_empty() { format!("forgotten by {}", me.display_name) } else { reason.to_owned() };
    super::forget(&state.db, memory.id, &reason).await?;
    tracing::info!("{} had memory {} forgotten", me.username, memory.id);
    let memory = super::by_id(&state.db, id).await?.ok_or(ApiError::Internal)?;
    Ok(Json(for_viewer(memory, &viewer)))
}

/// `DELETE /api/memories/{id}`: erases a memory for good, with its history: by whom it is about, or whose alone it is.
pub async fn erase(State(state): State<AppState>, CurrentUser(me): CurrentUser, Path(id): Path<OldId>) -> ApiResult<()> {
    let viewer = Viewer::of(&state.db, &me).await?;
    let memory = seen(&state, &viewer, id).await?;
    if !erases(&memory, &viewer) {
        return Err(ApiError::Forbidden("Only whom a memory is about, or whose alone it is, erases it.".into()));
    }
    super::erase(&state.db, &[memory.id]).await?;
    tracing::info!("{} erased memory {}", me.username, memory.id);
    Ok(())
}

/// `GET /api/memories/{id}/history`: a memory's earlier texts, newest first, for whoever sees it.
pub async fn history(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<OldId>,
) -> ApiResult<Json<Vec<MemoryRevision>>> {
    let viewer = Viewer::of(&state.db, &me).await?;
    let memory = seen(&state, &viewer, id).await?;
    Ok(Json(super::history(&state.db, memory.id).await?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::c;
    use crate::agent_tools::tests::workspace;
    use crate::memory::{New, insert};

    fn new(agent: OldId, audience: Audience, audience_id: Option<Id>, text: &str) -> New {
        New {
            agent_id: agent,
            kind: MemoryKind::Fact,
            key: None,
            summary: None,
            text: text.into(),
            audience,
            audience_id,
            subject_id: None,
            due_at: None,
            source: (None, None, None),
            asked_by: None,
            written_by: Some(agent),
            pinned: false,
            status: MemoryStatus::Active,
            imported: false,
        }
    }

    #[tokio::test]
    async fn heads_browse_without_reading_private_memories_and_people_see_what_is_theirs() {
        let (state, _data, users) = workspace("memory-api").await;
        let (ada, bo, cy, agent) = (&users[0], &users[1], &users[2], &users[3]);
        let db = &state.db;
        let bo_private = insert(db, &new(agent.id, Audience::Member, Some(crate::ids::person(bo.id)), "Bo is moving house.")).await.unwrap();
        let about_cy =
            insert(db, &New { subject_id: Some(cy.id), ..new(agent.id, Audience::Workspace, None, "Cy draws the icons.") })
                .await
                .unwrap();
        let team = insert(db, &new(agent.id, Audience::Channel, Some(c(3)), "The team ships on Monday.")).await.unwrap();
        let proposal = insert(
            db,
            &New { status: MemoryStatus::Proposed, ..new(agent.id, Audience::Workspace, None, "We moved to Fridays.") },
        )
        .await
        .unwrap();
        let listed = |who: &User| {
            let who = who.clone();
            let state = state.clone();
            async move {
                list(
                    State(state),
                    CurrentUser(who),
                    Path(agent.id),
                    Query(MemoryQuery { status: Some("all".into()), ..Default::default() }),
                )
                .await
            }
        };
        // A head: the workspace's, the channels', proposals; Bo's private one only counted.
        let seen_by_ada = listed(ada).await.unwrap().0;
        let ids: Vec<OldId> = seen_by_ada.memories.iter().map(|m| m.id).collect();
        assert!(ids.contains(&about_cy.id) && ids.contains(&team.id) && ids.contains(&proposal.id));
        assert!(!ids.contains(&bo_private.id));
        assert_eq!(seen_by_ada.private, [PrivateCount { member_id: bo.id, count: 1 }]);
        assert_eq!(seen_by_ada.proposed, 1);
        // A member does not browse.
        assert!(matches!(listed(bo).await, Err(ApiError::Forbidden(_))));
        // What it knows of Cy: what is about them, which they may correct and erase, not pin for everyone.
        let cys = mine(State(state.clone()), CurrentUser(cy.clone()), Path(agent.id)).await.unwrap().0;
        assert_eq!(cys.memories.iter().map(|m| m.id).collect::<Vec<_>>(), [about_cy.id]);
        assert!(cys.memories[0].may_edit && cys.memories[0].may_erase);
        let pin = edit(
            State(state.clone()),
            CurrentUser(cy.clone()),
            Path(about_cy.id),
            Json(EditMemory { pinned: Some(true), ..Default::default() }),
        )
        .await;
        assert!(matches!(pin, Err(ApiError::Forbidden(_))));
        let corrected = edit(
            State(state.clone()),
            CurrentUser(cy.clone()),
            Path(about_cy.id),
            Json(EditMemory { text: Some("Cy draws the icons and the marks.".into()), ..Default::default() }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!((corrected.revision, corrected.written_by), (2, Some(cy.id)));
        // Bo erases all it knows of him; Ada cannot erase Bo's (not hers), nor see it.
        let gone = erase(State(state.clone()), CurrentUser(ada.clone()), Path(bo_private.id)).await;
        assert!(matches!(gone, Err(ApiError::NotFound(_))));
        let erased = erase_mine(State(state.clone()), CurrentUser(bo.clone()), Path(agent.id)).await.unwrap().0;
        assert_eq!(erased, 1);
        assert!(crate::memory::by_id(db, bo_private.id).await.unwrap().is_none());
        // The channel's memories: its members read them, not a member of another; its lead changes them.
        let of_team =
            |who: &User| of_channel(State(state.clone()), CurrentUser(who.clone()), Path(polybius_protocol::Named::Id(c(3))), Query(MemoryQuery::default()));
        let cy_sees = of_team(cy).await.unwrap().0;
        assert_eq!(cy_sees.memories.len(), 1);
        assert!(!cy_sees.memories[0].may_edit, "a member reads it, a lead changes it");
        let design = of_channel(State(state.clone()), CurrentUser(bo.clone()), Path(polybius_protocol::Named::Id(c(2))), Query(MemoryQuery::default())).await;
        assert!(matches!(design, Err(ApiError::NotFound(_))));
        // Proposals: a member cannot accept the workspace's; a head can.
        let by_bo = decide(
            State(state.clone()),
            CurrentUser(bo.clone()),
            Path(agent.id),
            Json(DecideMemories { ids: vec![proposal.id], accept: true }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(by_bo.skipped, 1);
        let by_ada = decide(
            State(state.clone()),
            CurrentUser(ada.clone()),
            Path(agent.id),
            Json(DecideMemories { ids: vec![proposal.id], accept: true }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(by_ada.accepted, 1);
        assert_eq!(crate::memory::by_id(db, proposal.id).await.unwrap().unwrap().status, MemoryStatus::Active);
    }

    #[tokio::test]
    async fn a_heads_preview_of_someone_elses_core_hides_their_private_memories() {
        let (state, _data, users) = workspace("memory-core-preview").await;
        let (ada, bo, agent) = (&users[0], &users[1], &users[3]);
        insert(&state.db, &new(agent.id, Audience::Member, Some(crate::ids::person(bo.id)), "Bo is moving house.")).await.unwrap();
        let preview = |asker: OldId| {
            core(
                State(state.clone()),
                CurrentUser(ada.clone()),
                Path(agent.id),
                Query(CoreQuery { channel: None, thread: None, asker: Some(asker) }),
            )
        };
        let for_bo = preview(bo.id).await.unwrap().0;
        assert!(!for_bo.text.contains("moving") && for_bo.hidden == 1);
        let refused = core(State(state.clone()), CurrentUser(bo.clone()), Path(agent.id), Query(CoreQuery::default())).await;
        assert!(matches!(refused, Err(ApiError::Forbidden(_))));
    }
}
