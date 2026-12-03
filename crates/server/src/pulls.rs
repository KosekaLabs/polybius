//! Pull requests: a branch of a channel's hosted repository proposed for another branch (its target). Opening one posts
//! its card in the channel's conversation; that card's thread is its discussion and its review (members approve it or
//! ask for changes, and comment there like anywhere else); it is merged from Polybius, by a merge commit or squashed,
//! the merge being said in the conversation as a push is. A pull request merged by a push from someone's machine is
//! seen as merged.
//!
//! Every member of the channel may push to its repository, so every member may merge; reviews are what the channel
//! agrees on, not a gate. Merges are written without a working tree (`git merge-tree`, `git commit-tree`), under the
//! repository's push lock, and the branch moves only if it is still where the merge was computed from.

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use polybius_protocol::words::words;
use polybius_protocol::{
    Channel, EditPull, Id, MergeMethod, MergePull, Mergeable, Message, NewPull, NewReview, PullRef, PullRequest, PullState,
    PullView, Push, RefUpdate, Review, User, Verdict,
};

use crate::{
    AppState,
    auth::CurrentUser,
    chat::{accessible_channel, announce, insert_record, retell},
    db::{Db, RowIds, now},
    error::{ApiError, ApiResult, to_completion},
    repos::{Identity, Refs, hosted},
};

/// The columns `pull_from` reads, in order.
const PULL_COLUMNS: &str = "id, channel_id, number, message_id, author_id, title, body, source, target, state, merged_by,
     merge_commit, created_at, updated_at";
/// The longest title and description.
const MAX_TITLE: usize = 200;
const MAX_DESCRIPTION: usize = 20_000;

fn state_from(text: &str) -> PullState {
    match text {
        "merged" => PullState::Merged,
        "closed" => PullState::Closed,
        _ => PullState::Open,
    }
}

fn verdict_from(text: &str) -> Verdict {
    if text == "approved" { Verdict::Approved } else { Verdict::ChangesRequested }
}

fn verdict_text(verdict: Verdict) -> &'static str {
    match verdict {
        Verdict::Approved => "approved",
        Verdict::ChangesRequested => "changes_requested",
    }
}

fn pull_from(row: &turso::Row) -> turso::Result<PullRequest> {
    Ok(PullRequest {
        id: row.id(0)?,
        channel_id: row.id(1)?,
        number: row.get(2)?,
        message_id: crate::db::RowIds::id(row, 3)?,
        author_id: row.id(4)?,
        title: row.get(5)?,
        body: row.get(6)?,
        source: row.get(7)?,
        target: row.get(8)?,
        state: state_from(&row.get::<String>(9)?),
        reviews: Vec::new(),
        merged_by: row.id_if_any(10)?,
        merge_commit: row.get(11)?,
        created_at: row.get(12)?,
        updated_at: row.get(13)?,
    })
}

/// Pull requests by a condition on `pull_requests`, with their reviews.
async fn pulls_where(db: &Db, condition: &str, params: Vec<turso::Value>) -> ApiResult<Vec<PullRequest>> {
    let conn = db.conn().await;
    let mut pulls = Vec::new();
    {
        let mut rows = conn
            .query(format!("SELECT {PULL_COLUMNS} FROM pull_requests WHERE {condition}"), turso::params_from_iter(params))
            .await?;
        while let Some(row) = rows.next().await? {
            pulls.push(pull_from(&row)?);
        }
    }
    if pulls.is_empty() {
        return Ok(pulls);
    }
    let ids: Vec<Id> = pulls.iter().map(|p| p.id).collect();
    let placeholders = vec!["?"; ids.len()].join(", ");
    let mut rows = conn
        .query(
            format!(
                "SELECT pull_id, user_id, verdict, commit_id, created_at FROM reviews
                 WHERE pull_id IN ({placeholders}) ORDER BY created_at"
            ),
            turso::params_from_iter(ids),
        )
        .await?;
    while let Some(row) = rows.next().await? {
        let pull_id: Id = row.id(0)?;
        let review = Review {
            user_id: row.id(1)?,
            verdict: verdict_from(&row.get::<String>(2)?),
            commit: row.get(3)?,
            at: row.get(4)?,
        };
        if let Some(pull) = pulls.iter_mut().find(|p| p.id == pull_id) {
            pull.reviews.push(review);
        }
    }
    Ok(pulls)
}

pub(crate) async fn pull_by_id(db: &Db, id: Id) -> ApiResult<Option<PullRequest>> {
    Ok(pulls_where(db, "id = ?", vec![id.into()]).await?.pop())
}

/// Fills in the pull requests `messages` are the cards of.
pub async fn attach(db: &Db, messages: &mut [Message]) -> ApiResult<()> {
    if messages.is_empty() {
        return Ok(());
    }
    let ids: Vec<turso::Value> = messages.iter().map(|m| m.id.into()).collect();
    let placeholders = vec!["?"; ids.len()].join(", ");
    for pull in pulls_where(db, &format!("message_id IN ({placeholders})"), ids).await? {
        if let Some(message) = messages.iter_mut().find(|m| m.id == pull.message_id) {
            message.pull = Some(pull);
        }
    }
    Ok(())
}

/// The pull request `id` and its channel, if `me` is in the channel.
pub async fn accessible_pull(state: &AppState, id: Id, me: &User) -> ApiResult<(PullRequest, Channel)> {
    let not_found = || ApiError::NotFound("This pull request does not exist.".into());
    let pull = pull_by_id(&state.db, id).await?.ok_or_else(not_found)?;
    let channel = accessible_channel(&state.db, pull.channel_id, me).await.map_err(|_| not_found())?;
    Ok((pull, channel))
}

fn clean_title(raw: &str) -> ApiResult<String> {
    let title = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.is_empty() || title.chars().count() > MAX_TITLE {
        return Err(ApiError::BadRequest(words("A pull request's title is 1 to {max} characters.").with("max", MAX_TITLE)));
    }
    Ok(title)
}

fn clean_description(raw: &str) -> ApiResult<String> {
    let body = raw.trim().to_owned();
    if body.chars().count() > MAX_DESCRIPTION {
        return Err(ApiError::BadRequest(
            words("A pull request's description is at most {max} characters.").with("max", MAX_DESCRIPTION),
        ));
    }
    Ok(body)
}

/// Its card's text: what the agents read of it.
fn card_text(number: i64, title: &str, source: &str, target: &str, body: &str) -> String {
    let mut text = format!("Opened pull request #{number}: {title} ({source} into {target}).");
    if !body.is_empty() {
        text.push_str("\n\n");
        text.push_str(body);
    }
    text
}

/// `GET /api/channels/{id}/pulls`: the channel's pull requests, newest first.
pub async fn list(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
) -> ApiResult<Json<Vec<PullRequest>>> {
    let id = id.id(polybius_protocol::Kind::Channel);
    accessible_channel(&state.db, id, &me).await?;
    Ok(Json(pulls_where(&state.db, "channel_id = ? ORDER BY number DESC LIMIT 300", vec![id.into()]).await?))
}

/// `POST /api/channels/{id}/pulls`: opens a pull request, and posts its card in the conversation.
pub async fn create(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
    Json(form): Json<NewPull>,
) -> ApiResult<(StatusCode, Json<PullRequest>)> {
    let id = id.id(polybius_protocol::Kind::Channel);
    to_completion(async move {
        let title = clean_title(&form.title)?;
        let body = clean_description(&form.body)?;
        let (channel, _, repo) = hosted(&state, id, &me).await?;
        if form.source == form.target {
            return Err(ApiError::BadRequest("A branch is proposed for another branch.".into()));
        }
        let target = state.git.branch(&repo, &form.target).await?;
        let source = state.git.branch(&repo, &form.source).await?;
        let authors = crate::contributions::Authors::load(&state).await;
        let compared = state.git.compare(&repo, &target, &source, &authors).await?;
        if compared.mergeable == Mergeable::Nothing {
            return Err(ApiError::BadRequest(
                words("{source} has nothing that {target} lacks.").with("source", &form.source).with("target", &form.target),
            ));
        }
        let _gate = state.writes.lock().await;
        let open = pulls_where(
            &state.db,
            "channel_id = ? AND source = ? AND target = ? AND state = 'open'",
            vec![id.into(), form.source.as_str().into(), form.target.as_str().into()],
        )
        .await?;
        if let Some(existing) = open.first() {
            return Err(ApiError::Conflict(
                words("#{number} already proposes {source} for {target}.")
                    .with("number", existing.number)
                    .with("source", &form.source)
                    .with("target", &form.target),
            ));
        }
        let number: i64 = {
            let conn = state.db.conn().await;
            let mut rows =
                conn.query("SELECT COALESCE(MAX(number), 0) + 1 FROM pull_requests WHERE channel_id = ?1", [id]).await?;
            match rows.next().await? {
                Some(row) => row.get(0)?,
                None => 1,
            }
        };
        let text = card_text(number, &title, &form.source, &form.target, &body);
        let message_id = insert_record(&state.db, id, me.id, &text, None).await?;
        let created = now();
        let pull_id = {
            let pull_id = crate::ids::new();
            let conn = state.db.conn().await;
            conn.execute(
                "INSERT INTO pull_requests (id, channel_id, number, message_id, author_id, title, body, source, target, state,
                                            created_at, updated_at)
                 VALUES (?10, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'open', ?9, ?9)",
                (
                    id,
                    number,
                    message_id,
                    me.id,
                    title.as_str(),
                    body.as_str(),
                    form.source.as_str(),
                    form.target.as_str(),
                    created,
                    pull_id,
                ),
            )
            .await?;
            pull_id
        };
        let message = announce(&state, &channel, message_id).await?;
        // Those its description mentions hear of it.
        crate::push::notify(&state, &channel, &message, &me);
        let pull = pull_by_id(&state.db, pull_id).await?.ok_or(ApiError::Internal)?;
        Ok((StatusCode::CREATED, Json(pull)))
    })
    .await
}

/// `GET /api/pulls/{id}`: a pull request and what it brings: compared live while it is open, and as it was when it was
/// merged or closed.
pub async fn view(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
) -> ApiResult<Json<PullView>> {
    let (pull, _) = accessible_pull(&state, id, &me).await?;
    let compare = match hosted(&state, pull.channel_id, &me).await {
        Err(_) => None,
        Ok((_, _, repo)) => match pull.state {
            PullState::Open => {
                let (target, source) =
                    (state.git.branch(&repo, &pull.target).await, state.git.branch(&repo, &pull.source).await);
                match (target, source) {
                    (Ok(target), Ok(source)) => {
                        let authors = crate::contributions::Authors::load(&state).await;
                        state.git.compare(&repo, &target, &source, &authors).await.ok()
                    }
                    _ => None,
                }
            }
            PullState::Merged | PullState::Closed => {
                let (base, head) = recorded(&state.db, id).await?;
                match (base, head) {
                    (Some(base), Some(head)) => compare_recorded(&state, &repo, &base, &head).await.ok(),
                    _ => None,
                }
            }
        },
    };
    Ok(Json(PullView { pull, compare }))
}

/// Where a merged or closed pull request's branches stood when it was: where they parted, and its tip.
pub async fn recorded(db: &Db, id: Id) -> ApiResult<(Option<String>, Option<String>)> {
    let conn = db.conn().await;
    let mut rows = conn.query("SELECT base, head FROM pull_requests WHERE id = ?1", [id]).await?;
    Ok(match rows.next().await? {
        Some(row) => (row.get(0)?, row.get(1)?),
        None => (None, None),
    })
}

/// What a pull request brought, as recorded: its commits from `base` to `head`, and their changes.
async fn compare_recorded(
    state: &AppState,
    repo: &std::path::Path,
    base: &str,
    head: &str,
) -> ApiResult<polybius_protocol::Compare> {
    let authors = crate::contributions::Authors::load(state).await;
    let mut compared = state.git.compare(repo, base, head, &authors).await?;
    compared.mergeable = Mergeable::Nothing;
    Ok(compared)
}

/// Where a pull request's branches stand: where they part, and its tip (none if one of them is gone), recorded as it is
/// merged or closed to show what it brought afterwards.
async fn standing(state: &AppState, repo: &std::path::Path, pull: &PullRequest) -> ApiResult<Option<(Option<String>, String)>> {
    let (Ok(target), Ok(source)) = (state.git.branch(repo, &pull.target).await, state.git.branch(repo, &pull.source).await)
    else {
        return Ok(None);
    };
    Ok(Some((state.git.merge_base(repo, &target, &source).await?, source)))
}

/// When the channel's current repository was added (a pull request older than it belonged to one since removed).
async fn repository_since(db: &Db, channel_id: Id) -> ApiResult<Option<i64>> {
    let conn = db.conn().await;
    let mut rows = conn.query("SELECT created_at FROM repositories WHERE channel_id = ?1", [channel_id]).await?;
    Ok(match rows.next().await? {
        Some(row) => Some(row.get(0)?),
        None => None,
    })
}

/// `PATCH /api/pulls/{id}`: its author (or one of the channel's leads, or a head) retitles it or rewrites its description; any member closes it, or
/// opens it again (if its branches still bring something, and no other pull request proposes them).
pub async fn edit(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Json(form): Json<EditPull>,
) -> ApiResult<Json<PullRequest>> {
    to_completion(async move {
        let title = form.title.as_deref().map(clean_title).transpose()?;
        let body = form.body.as_deref().map(clean_description).transpose()?;
        let (pull, channel) = accessible_pull(&state, id, &me).await?;
        let moderates = polybius_protocol::access::may(
            &polybius_protocol::access::Standing::of(&me),
            polybius_protocol::access::Act::Moderate,
            Some(&channel),
        );
        if (title.is_some() || body.is_some()) && pull.author_id != me.id && !moderates {
            return Err(ApiError::Forbidden(
                "Only its author, the channel's leads and the workspace's heads can rewrite a pull request.".into(),
            ));
        }
        // What git says is read first, while nothing else is held.
        let wanted = form.state.filter(|wanted| *wanted != pull.state);
        let mut stood = None;
        match (wanted, pull.state) {
            (None, _) => {}
            (Some(PullState::Merged), _) => {
                return Err(ApiError::BadRequest("A pull request is merged with its Merge button.".into()));
            }
            (Some(_), PullState::Merged) => return Err(ApiError::BadRequest("A merged pull request stays merged.".into())),
            (Some(PullState::Closed), _) => {
                if let Ok((_, _, repo)) = hosted(&state, pull.channel_id, &me).await {
                    stood = standing(&state, &repo, &pull).await?;
                }
            }
            (Some(PullState::Open), _) => {
                let (_, _, repo) = hosted(&state, pull.channel_id, &me).await?;
                if repository_since(&state.db, pull.channel_id).await?.is_some_and(|since| since > pull.created_at) {
                    return Err(ApiError::BadRequest("It belongs to a repository since removed from the channel.".into()));
                }
                let target = state.git.branch(&repo, &pull.target).await?;
                let source = state.git.branch(&repo, &pull.source).await?;
                if state.git.new_commits(&repo, &source, std::slice::from_ref(&target)).await.1 == 0 {
                    return Err(ApiError::BadRequest(
                        words("{source} has nothing left that {target} lacks.")
                            .with("source", &pull.source)
                            .with("target", &pull.target),
                    ));
                }
            }
        }
        let _gate = state.writes.lock().await;
        let current = pull_by_id(&state.db, id).await?.ok_or(ApiError::Internal)?;
        if wanted.is_some() && current.state != pull.state {
            return Err(ApiError::Conflict("It changed meanwhile: look at it again.".into()));
        }
        match wanted {
            Some(PullState::Closed) => {
                let (base, head) = stood.map_or((None, None), |(base, head)| (base, Some(head)));
                let closed = state
                    .db
                    .conn()
                    .await
                    .execute(
                        "UPDATE pull_requests SET state = 'closed', base = ?1, head = ?2 WHERE id = ?3 AND state = 'open'",
                        (base.as_deref(), head.as_deref(), id),
                    )
                    .await?;
                if closed == 0 {
                    return Err(ApiError::Conflict("It changed meanwhile: look at it again.".into()));
                }
            }
            Some(PullState::Open) => {
                let others = pulls_where(
                    &state.db,
                    "channel_id = ? AND source = ? AND target = ? AND state = 'open'",
                    vec![pull.channel_id.into(), pull.source.as_str().into(), pull.target.as_str().into()],
                )
                .await?;
                if let Some(other) = others.first() {
                    return Err(ApiError::Conflict(
                        words("#{number} proposes {source} for {target} already.")
                            .with("number", other.number)
                            .with("source", &pull.source)
                            .with("target", &pull.target),
                    ));
                }
                let reopened = state
                    .db
                    .conn()
                    .await
                    .execute("UPDATE pull_requests SET state = 'open' WHERE id = ?1 AND state = 'closed'", [id])
                    .await?;
                if reopened == 0 {
                    return Err(ApiError::Conflict("It changed meanwhile: look at it again.".into()));
                }
            }
            _ => {}
        }
        {
            let conn = state.db.conn().await;
            if let Some(title) = &title {
                conn.execute("UPDATE pull_requests SET title = ?1 WHERE id = ?2", (title.as_str(), id)).await?;
            }
            if let Some(body) = &body {
                conn.execute("UPDATE pull_requests SET body = ?1 WHERE id = ?2", (body.as_str(), id)).await?;
            }
            conn.execute("UPDATE pull_requests SET updated_at = ?1 WHERE id = ?2", (now(), id)).await?;
        }
        let pull = pull_by_id(&state.db, id).await?.ok_or(ApiError::Internal)?;
        if title.is_some() || body.is_some() {
            let text: String = card_text(pull.number, &pull.title, &pull.source, &pull.target, &pull.body)
                .chars()
                .take(crate::chat::MAX_BODY)
                .collect();
            state
                .db
                .conn()
                .await
                .execute("UPDATE messages SET body = ?1 WHERE id = ?2", (text.as_str(), pull.message_id))
                .await?;
        }
        retell(&state, pull.message_id).await?;
        Ok(Json(pull))
    })
    .await
}

/// Tells someone's devices about their pull request (when Polybius is not open in front of them, and they are still in
/// its channel).
fn tell_author(state: &AppState, pull: &PullRequest, channel: &Channel, me: &User, what: polybius_protocol::words::Words) {
    if pull.author_id == me.id || !channel.members.contains(&pull.author_id) {
        return;
    }
    let (title, body) = (what.with("name", &me.display_name), format!("#{} {}", pull.number, pull.title));
    let (channel_id, thread) = (channel.id, pull.message_id);
    crate::push::tell(state, vec![pull.author_id], move |language| {
        serde_json::json!({
            "title": title.render(language),
            "body": body,
            "channel": channel_id,
            "thread": thread,
            "tag": format!("t{thread}"),
        })
    });
}

/// `POST /api/pulls/{id}/reviews`: a member (not its author) approves an open pull request, or asks for changes; a
/// later review of theirs replaces the earlier one.
pub async fn review(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Json(form): Json<NewReview>,
) -> ApiResult<Json<PullRequest>> {
    to_completion(async move {
        let (pull, channel) = accessible_pull(&state, id, &me).await?;
        if pull.author_id == me.id {
            return Err(ApiError::BadRequest("Someone else reviews your pull request.".into()));
        }
        let (_, _, repo) = hosted(&state, pull.channel_id, &me).await?;
        let head = state.git.branch(&repo, &pull.source).await?;
        let _gate = state.writes.lock().await;
        if pull_by_id(&state.db, id).await?.is_none_or(|p| p.state != PullState::Open) {
            return Err(ApiError::BadRequest("Only an open pull request is reviewed.".into()));
        }
        state
            .db
            .conn()
            .await
            .execute(
                "INSERT OR REPLACE INTO reviews (pull_id, user_id, verdict, commit_id, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                (id, me.id, verdict_text(form.verdict), head.as_str(), now()),
            )
            .await?;
        let pull = pull_by_id(&state.db, id).await?.ok_or(ApiError::Internal)?;
        retell(&state, pull.message_id).await?;
        let what = match form.verdict {
            Verdict::Approved => polybius_protocol::words::words("{name} approved your pull request"),
            Verdict::ChangesRequested => polybius_protocol::words::words("{name} asked for changes to your pull request"),
        };
        tell_author(&state, &pull, &channel, &me, what);
        Ok(Json(pull))
    })
    .await
}

/// `POST /api/pulls/{id}/merge`: a member merges an open pull request that merges cleanly: by a merge commit, or its
/// commits squashed into one. The merge is said in the conversation as a push by whoever merged.
pub async fn merge(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Json(form): Json<MergePull>,
) -> ApiResult<Json<PullRequest>> {
    to_completion(async move {
        let (_, channel) = accessible_pull(&state, id, &me).await?;
        let (_, _, repo) = hosted(&state, channel.id, &me).await?;
        // No push, and no other merge, moves the branches meanwhile.
        let lock = state.git.push_lock(channel.id);
        let Ok(_push) = tokio::time::timeout(std::time::Duration::from_secs(30), lock.lock()).await else {
            return Err(ApiError::Conflict("A push to this repository is under way: try again in a moment.".into()));
        };
        // What is being written in the Files pane is committed first.
        crate::folders::flush_drafts(&state, channel.id, &repo).await?;
        // Read again under the lock: someone may have merged or closed it while this waited.
        let pull = pull_by_id(&state.db, id).await?.ok_or(ApiError::Internal)?;
        if pull.state != PullState::Open {
            return Err(ApiError::BadRequest("Only an open pull request is merged.".into()));
        }
        let target = state.git.branch(&repo, &pull.target).await?;
        let source = state.git.branch(&repo, &pull.source).await?;
        let (commits, total) = state.git.new_commits(&repo, &source, std::slice::from_ref(&target)).await;
        if total == 0 {
            return Err(ApiError::BadRequest(
                words("{source} has nothing that {target} lacks.").with("source", &pull.source).with("target", &pull.target),
            ));
        }
        let tree = match state.git.merge_tree(&repo, &target, &source).await? {
            Ok(tree) => tree,
            Err(files) => {
                let shown = files.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
                let said = if shown.is_empty() {
                    words("It does not merge without resolving conflicts: resolve them here, or merge {target} into {source} on your machine, then push.")
                } else {
                    words("It does not merge without resolving conflicts in {files}: resolve them here, or merge {target} into {source} on your machine, then push.")
                        .with("files", shown)
                };
                return Err(ApiError::Conflict(said.with("target", &pull.target).with("source", &pull.source)));
            }
        };
        // Its changes are in the target already (squashed there before, say): nothing is left to merge.
        if state.git.tree_of(&repo, &target).await.is_some_and(|t| t == tree) {
            return Err(ApiError::BadRequest(words("{target} has these changes already.").with("target", &pull.target)));
        }
        let base = state.git.merge_base(&repo, &target, &source).await?;
        let identity = Identity::of(&me, &state.public_origin);
        let (message, parents): (String, Vec<&str>) = match form.method {
            MergeMethod::Merge => (
                format!("Merge pull request #{}: {}\n\nMerges {} into {}.", pull.number, pull.title, pull.source, pull.target),
                vec![target.as_str(), source.as_str()],
            ),
            MergeMethod::Squash => {
                let mut message = format!("{} (#{})\n", pull.title, pull.number);
                if !commits.is_empty() {
                    message.push('\n');
                    for commit in commits.iter().rev() {
                        message.push_str(&format!("* {}\n", commit.commit.summary));
                    }
                }
                (message, vec![target.as_str()])
            }
        };
        let mut args = vec!["commit-tree", tree.as_str()];
        for parent in &parents {
            args.extend(["-p", parent]);
        }
        let made = state.git.run_as(&repo, &args, Some(message.into_bytes()), 1024, Some(&identity)).await?;
        let commit = made.text().trim().to_owned();
        if !made.ok || commit.len() < 40 {
            tracing::error!("git commit-tree failed: {}", made.stderr);
            return Err(ApiError::Internal);
        }
        let before = state.git.refs(&repo).await?;
        // The branch moves only if it is still where the merge was computed from.
        let branch = format!("refs/heads/{}", pull.target);
        let reason = format!("merge pull request #{}", pull.number);
        let moved = state
            .git
            .run_as(&repo, &["update-ref", "-m", &reason, &branch, &commit, &target], None, 1024, Some(&identity))
            .await?;
        if !moved.ok {
            return Err(ApiError::Conflict(words("{branch} moved meanwhile: try again.").with("branch", &pull.target)));
        }
        // Merged it is, even if someone closed it in the meantime; never merged twice.
        state
            .db
            .conn()
            .await
            .execute(
                "UPDATE pull_requests SET state = 'merged', merged_by = ?1, merge_commit = ?2, base = ?3, head = ?4,
                                          updated_at = ?5
                 WHERE id = ?6 AND state != 'merged'",
                (me.id, commit.as_str(), base.as_deref(), source.as_str(), now(), id),
            )
            .await?;
        let pull = pull_by_id(&state.db, id).await?.ok_or(ApiError::Internal)?;
        // Said as a push: the target branch moved.
        let (listed, total) = match form.method {
            MergeMethod::Merge => (commits, total),
            MergeMethod::Squash => {
                let squashed = state.git.new_commits(&repo, &commit, std::slice::from_ref(&target)).await;
                (squashed.0, 1)
            }
        };
        let listed = crate::contributions::Authors::load(&state).await.name(listed);
        let push = Push {
            repository: channel.shown_name().to_owned(),
            refs: vec![RefUpdate {
                name: pull.target.clone(),
                tag: false,
                before: Some(target.clone()),
                after: Some(commit.clone()),
                forced: false,
                commits: listed,
                total,
            }],
            more: 0,
            merged: Some(PullRef { id: pull.id, number: pull.number, title: pull.title.clone() }),
            made_by: Some(me.id),
        };
        // Each author's commits in a notice of their own, as for any change.
        crate::announce::post(&state, channel.id, &me, push).await;
        retell(&state, pull.message_id).await?;
        tell_author(&state, &pull, &channel, &me, polybius_protocol::words::words("{name} merged your pull request"));
        // A pull request this merge brought along (one whose branch the merged one was built on) is merged too.
        if let Ok(after) = state.git.refs(&repo).await {
            settle_after_push(&state, &me, channel.id, &repo, &before, &after).await;
        }
        // An agent's branch this merge brought onto the main branch: its agent is told.
        crate::work::unmerged::after_change(&state, channel.id, &me).await;
        Ok(Json(pull))
    })
    .await
}

/// After a push (or a merge made here), the open pull requests that this change merged into their target are marked
/// merged, by whoever made it: their target moved, and now holds their branch, which it did not hold before; and
/// their branch was not rewound by the same push (a branch started over from its target merges nothing).
pub async fn settle_after_push(
    state: &AppState,
    pusher: &User,
    channel_id: Id,
    repo: &std::path::Path,
    before: &Refs,
    after: &Refs,
) {
    let Ok(open) = pulls_where(&state.db, "channel_id = ? AND state = 'open'", vec![channel_id.into()]).await else {
        return;
    };
    let tip = |refs: &Refs, branch: &str| refs.get(&format!("refs/heads/{branch}")).map(|(_, commit)| commit.clone());
    for pull in open {
        let (Some(target), Some(source)) = (tip(after, &pull.target), tip(after, &pull.source)) else { continue };
        let old_target = tip(before, &pull.target);
        if old_target.as_deref() == Some(target.as_str()) {
            continue;
        }
        if let Some(old_source) = tip(before, &pull.source)
            && old_source != source
            && state.git.contains(repo, &old_source, &source).await != Some(true)
        {
            continue;
        }
        if state.git.contains(repo, &source, &target).await != Some(true) {
            continue;
        }
        if let Some(old_target) = &old_target
            && state.git.contains(repo, &source, old_target).await != Some(false)
        {
            continue;
        }
        let base = match &old_target {
            Some(old_target) => state.git.merge_base(repo, old_target, &source).await.ok().flatten(),
            None => None,
        };
        let merged = state
            .db
            .conn()
            .await
            .execute(
                "UPDATE pull_requests SET state = 'merged', merged_by = ?1, merge_commit = ?2, base = ?3, head = ?4,
                                          updated_at = ?5
                 WHERE id = ?6 AND state = 'open'",
                (pusher.id, target.as_str(), base.as_deref(), source.as_str(), now(), pull.id),
            )
            .await;
        if matches!(merged, Ok(1)) {
            let _ = retell(state, pull.message_id).await;
        }
    }
}
