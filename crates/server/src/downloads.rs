//! Who fetched the files the agents sent, and telling an agent when someone downloads one. Each time a person fetches
//! a file an agent sent with a message (`GET /api/files/{id}`), Polybius keeps it, by kind: a **download** when they
//! asked for it as one (the page's links to files say `?download=1`), or when it is a file the browser cannot show,
//! which it downloads whatever the link; a **view** otherwise (a picture shown in place or opened in a tab, a voice
//! message played, a preview). Kept small: per person, file and kind, the first time, the latest and how many times
//! (a fetch counts again only a minute after the last, and only from a file's start, so an audio player's pieces, or a
//! page shown again at once, count once). Fetches by the agents, and by whoever sent the file, are not kept, nor
//! anything about people's own files.
//!
//! At a person's first download of a file an agent sent, the agent is told (on until turned off, in the settings,
//! Agents: `agent_downloads_{agent}`), once per person and file, as Polybius tells it something for it alone (see
//! `told`): where the file was sent, with that person's rights, or in its direct conversation with them if they are no
//! longer there. A session of its at work there takes it into its turn; other work under way there goes first (the
//! notice waits for it, ten minutes at most); otherwise it works on it as it does when someone comes back online
//! (`wake`), and may answer only the word quiet, so nothing is posted. Its `downloads` tool looks up the same.

use axum::{
    Json,
    extract::{Path, State},
};
use polybius_protocol::{AgentDownloads, Attachment, Channel, Id, Message, User, access::Act};

use crate::{
    AppState,
    access::Access,
    db::Db,
    error::{ApiError, ApiResult},
};

/// A fetch counts again only this long after the person's last one of that file and kind (a minute).
const AGAIN_AFTER: i64 = 60 * 1000;
/// How long telling the agent waits for other work in the place to end (ten minutes), and how often it looks.
const WAIT_AT_MOST: std::time::Duration = std::time::Duration::from_secs(10 * 60);
const LOOK_EVERY: std::time::Duration = std::time::Duration::from_secs(2);

/// What the agent's instructions say of it, when it is on for the agent.
const TOLD: &str = "\n\nWhen someone downloads a file you sent, Polybius tells you so once (where you sent it, for you \
     alone: no one sees it): act on it only if it matters (they now have what you meant them to get); otherwise answer \
     only the word quiet, and nothing is posted.";

/// How a person fetched a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fetch {
    /// Shown in place, opened in a tab, played, previewed.
    View,
    /// Downloaded.
    Download,
}

impl Fetch {
    fn kept(self) -> &'static str {
        match self {
            Fetch::View => "view",
            Fetch::Download => "download",
        }
    }

    /// How a request fetches a file: a download when its address asks for one (`download=1` or `download=true`), or
    /// when the file is not one the page shows (`shown`), which the browser downloads; a view otherwise.
    pub fn of(query: Option<&str>, shown: bool) -> Fetch {
        let asked = query.unwrap_or_default().split('&').any(|pair| matches!(pair, "download=1" | "download=true"));
        if asked || !shown { Fetch::Download } else { Fetch::View }
    }
}

/// Whether a request is a fetch to count: one of the whole file, or of its start (an audio player asks for a file in
/// pieces; only the first counts).
pub fn counts(range: Option<&str>) -> bool {
    range.is_none_or(|range| {
        let range = range.trim();
        !range.starts_with("bytes=") || range.trim_start_matches("bytes=").trim_start().starts_with("0-")
    })
}

/// A person's fetches of a file, of one kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fetched {
    pub user: Id,
    pub kind: Fetch,
    pub first_at: i64,
    pub last_at: i64,
    pub times: i64,
}

/// `who` fetched `attachment` (sent by `uploader` with the message `message`) as `kind`: kept if an agent sent it and
/// `who` is a person other than whoever sent it, and the agent is told at their first download. In the background: the
/// file is served meanwhile.
pub fn fetched(state: &AppState, who: &User, attachment: &Attachment, uploader: Id, message: Id, kind: Fetch) {
    if who.is_agent || who.id == uploader {
        return;
    }
    let (state, who, attachment) = (state.clone(), who.clone(), attachment.clone());
    tokio::spawn(async move {
        let Ok(Some(agent)) = crate::auth::user_by_id(&state.db, uploader).await else { return };
        if !agent.is_agent {
            return;
        }
        let at = crate::db::now();
        let first = match record(&state.db, attachment.id, who.id, kind, at).await {
            Ok(first) => first,
            Err(e) => {
                tracing::warn!("Could not keep that {} fetched file {}: {e}", who.username, attachment.id);
                return;
            }
        };
        if first && kind == Fetch::Download {
            let Ok(Some(message)) = crate::chat::message_by_id(&state.db, message).await else { return };
            tell(&state, &agent, &who, &attachment, &message, at).await;
        }
    });
}

/// Keeps that `user` fetched `attachment` as `kind` at `at`: answers whether it is their first fetch of that kind.
pub(crate) async fn record(db: &Db, attachment: Id, user: Id, kind: Fetch, at: i64) -> ApiResult<bool> {
    // (The connection is held from the read to the write: no other fetch is kept in between.)
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            "SELECT last_at FROM file_fetches WHERE attachment_id = ?1 AND user_id = ?2 AND kind = ?3",
            (attachment, user, kind.kept()),
        )
        .await?;
    let last: Option<i64> = match rows.next().await? {
        Some(row) => Some(row.get(0)?),
        None => None,
    };
    drop(rows);
    match last {
        None => {
            conn.execute(
                "INSERT INTO file_fetches (attachment_id, user_id, kind, first_at, last_at, times) VALUES (?1, ?2, ?3, ?4, ?4, 1)",
                (attachment, user, kind.kept(), at),
            )
            .await?;
            Ok(true)
        }
        Some(last) => {
            let again = i64::from(at.saturating_sub(last) >= AGAIN_AFTER);
            conn.execute(
                "UPDATE file_fetches SET last_at = MAX(last_at, ?4), times = times + ?5
                 WHERE attachment_id = ?1 AND user_id = ?2 AND kind = ?3",
                (attachment, user, kind.kept(), at, again),
            )
            .await?;
            Ok(false)
        }
    }
}

/// Every fetch kept of `attachment`, first ones first.
pub(crate) async fn fetches(db: &Db, attachment: Id) -> ApiResult<Vec<Fetched>> {
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            "SELECT user_id, kind, first_at, last_at, times FROM file_fetches WHERE attachment_id = ?1
             ORDER BY first_at, user_id",
            [attachment],
        )
        .await?;
    let mut found = Vec::new();
    while let Some(row) = rows.next().await? {
        let kind = if row.get::<String>(1)? == "download" { Fetch::Download } else { Fetch::View };
        found.push(Fetched { user: row.get(0)?, kind, first_at: row.get(2)?, last_at: row.get(3)?, times: row.get(4)? });
    }
    Ok(found)
}

fn key(agent: Id) -> String {
    format!("agent_downloads_{agent}")
}

/// Whether `agent` is told when someone downloads a file it sent: on unless turned off (`0`).
pub async fn on(state: &AppState, agent: Id) -> bool {
    let kept = crate::db::setting(&state.db, &key(agent)).await.ok().flatten();
    kept.is_none_or(|kept| kept.trim() != "0")
}

/// What the agent's instructions say of it: a line when it is on for `agent`; nothing when it is off.
pub async fn instructions(state: &AppState, agent: Id) -> &'static str {
    if on(state, agent).await { TOLD } else { "" }
}

/// Where the agent is told that `person` downloaded a file sent in `sent_in`: there (the message's thread, `thread`),
/// if they are in it; else its direct conversation with them (opened if need be).
async fn where_told(
    state: &AppState,
    agent: &User,
    person: &User,
    sent_in: &Channel,
    thread: Option<Id>,
) -> Result<(Channel, Option<Id>), String> {
    if sent_in.members.contains(&person.id) {
        return Ok((sent_in.clone(), thread));
    }
    let said = |e: ApiError| e.to_string();
    let direct = match crate::chat::direct_of(&state.db, agent.id, person.id).await.map_err(said)? {
        Some(direct) => direct,
        None => {
            let _gate = state.writes.lock().await;
            crate::chat::direct_between(state, agent.id, person.id).await.map_err(said)?.0
        }
    };
    Ok((direct, None))
}

/// What the agent is told: who downloaded which file, sent where (`here`: where it is told; else `from`, as its tools
/// name it), and when, in Polybius's words; that it is for it alone; what to answer when there is nothing to do; and how
/// its tool looks it up again. `joined`: it comes into a turn under way.
fn words(person: &User, file: &str, message: Id, here: bool, from: &str, at: i64, joined: bool) -> String {
    let name = &person.display_name;
    let sent = if here { "here".to_owned() } else { format!("in {from}") };
    let said = format!(
        "{name} downloaded {file}, which you sent {sent} (message {message}), at {at}.",
        at = crate::notices::clock(at)
    );
    let lookup = format!("Your `downloads` tool looks it up again: {{\"message\": {message}}}.");
    if joined {
        return format!(
            "Polybius tells you, for you alone (no one sees this): {said} Carry on with your work, and act on it only if \
             it matters to it. If this is all you have to answer, answer only the word quiet, and nothing is posted. \
             {lookup}"
        );
    }
    let here = if here {
        "Polybius tells you so here".to_owned()
    } else {
        format!("Polybius tells you so here, in your direct conversation with {name}")
    };
    format!(
        "{said} {here}, for you alone: no one sees it. If it matters to what you are doing for them (they now have what \
         you meant them to get, say), do what follows from it, here. Your final answer is posted here unless it is only \
         the word quiet: when there is nothing to do, answer only quiet. {lookup}"
    )
}

/// Tells `agent` that `person` downloaded `file`, sent with `message`, at `at`, if it is on for it and it can work:
/// into the turn of its session at work there, or, once no other work is under way there (ten minutes at most), as
/// `told::tell_in` does.
async fn tell(state: &AppState, agent: &User, person: &User, file: &Attachment, message: &Message, at: i64) {
    if !on(state, agent.id).await {
        return;
    }
    let Some(config) = crate::agents::configured_in(&state.db).await else { return };
    if config.username != agent.username {
        return;
    }
    if let Some(problem) = crate::work::unable(state, &config).await {
        tracing::info!("{} is not told that {} downloaded a file: {problem}", agent.username, person.username);
        return;
    }
    let Ok(Some(sent_in)) = crate::chat::channel_by_id(&state.db, message.channel_id).await else { return };
    let from = crate::agent_tools::place_name(state, &sent_in, agent.id).await.unwrap_or_else(|| "a conversation".into());
    let (channel, thread) = match where_told(state, agent, person, &sent_in, message.thread_root).await {
        Ok(told) => told,
        Err(problem) => {
            tracing::warn!("{} could not be told that {} downloaded a file: {problem}", agent.username, person.username);
            return;
        }
    };
    let here = channel.id == sent_in.id;
    let place = (channel.id, thread);
    let say = |joined| words(person, &file.name, message.id, here, &from, at, joined);
    let until = std::time::Instant::now() + WAIT_AT_MOST;
    loop {
        if crate::resident::at_work(place) && crate::work::tell_session(place, &say(true)).await {
            tracing::info!("{} is told in its session that {} downloaded file {}", agent.username, person.username, file.id);
            return;
        }
        let busy = crate::jobs::snapshot().iter().any(|job| (job.channel_id, job.thread_root) == place);
        if !busy {
            break;
        }
        if std::time::Instant::now() >= until {
            tracing::info!("{} is not told that {} downloaded file {}: busy there", agent.username, person.username, file.id);
            return;
        }
        tokio::time::sleep(LOOK_EVERY).await;
    }
    tracing::info!("{} is told that {} downloaded file {}", agent.username, person.username, file.id);
    let told = crate::told::tell_in(state, agent, person, &channel, thread, at, &say(false), async |c, m, job, w| {
        crate::work::work(state, &config, agent, c, m, job, crate::work::Asked::Told(w)).await
    })
    .await;
    if let Err(problem) = told {
        tracing::warn!("{} could not be told that {} downloaded a file: {problem}", agent.username, person.username);
    }
}

/// The agent `id`, for whoever may change the agents' settings: refused to anyone else, not found if it is not an
/// agent.
async fn agent_for(state: &AppState, access: &Access, id: Id) -> ApiResult<User> {
    access.require(Act::ManageAgent)?;
    crate::auth::user_by_id(&state.db, id)
        .await?
        .filter(|u| u.is_agent)
        .ok_or_else(|| ApiError::NotFound("There is no such agent.".into()))
}

/// `GET /api/agents/{id}/downloads`: whether an agent is told when someone downloads a file it sent.
pub async fn view(State(state): State<AppState>, access: Access, Path(id): Path<Id>) -> ApiResult<Json<AgentDownloads>> {
    let agent = agent_for(&state, &access, id).await?;
    Ok(Json(AgentDownloads { on: on(&state, agent.id).await }))
}

/// `PUT /api/agents/{id}/downloads`: whether an agent is told when someone downloads a file it sent, from the next one.
pub async fn edit(
    State(state): State<AppState>,
    access: Access,
    Path(id): Path<Id>,
    Json(form): Json<AgentDownloads>,
) -> ApiResult<Json<AgentDownloads>> {
    let agent = agent_for(&state, &access, id).await?;
    crate::db::set_setting(&state.db, &key(agent.id), (!form.on).then_some("0")).await?;
    let on = on(&state, agent.id).await;
    let turned = if on { "on" } else { "off" };
    tracing::info!("{} turned {turned} telling {} when someone downloads its files", access.me.username, agent.username);
    Ok(Json(AgentDownloads { on }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_download_is_asked_for_or_a_file_the_page_cannot_show() {
        assert_eq!(Fetch::of(Some("download=1"), true), Fetch::Download);
        assert_eq!(Fetch::of(Some("v=2&download=true"), true), Fetch::Download);
        assert_eq!(Fetch::of(None, false), Fetch::Download);
        assert_eq!(Fetch::of(None, true), Fetch::View);
        assert_eq!(Fetch::of(Some("download=0"), true), Fetch::View);
        assert_eq!(Fetch::of(Some("xdownload=1"), true), Fetch::View);
        // Only the whole file, or its start, counts.
        assert!(counts(None));
        assert!(counts(Some("bytes=0-")) && counts(Some("bytes=0-1023")));
        assert!(!counts(Some("bytes=1024-")) && !counts(Some("bytes=65536-131071")));
    }

    #[test]
    fn the_notice_says_who_what_where_and_when() {
        let ada = User {
            id: 1,
            username: "ada".into(),
            display_name: "Ada".into(),
            role: polybius_protocol::Role::Head,
            is_agent: false,
            avatar: None,
            may_update: false,
            github_login: None,
            github_id: None,
            bio: String::new(),
        };
        let at = crate::db::now();
        let told = words(&ada, "plot.png", 1234, true, "#general", at, false);
        let expected = format!(
            "Ada downloaded plot.png, which you sent here (message 1234), at {}. Polybius tells you so here, for you \
             alone: no one sees it.",
            crate::notices::clock(at)
        );
        assert!(told.starts_with(&expected), "{told}");
        assert!(told.contains("answer only quiet") && told.ends_with("{\"message\": 1234}."), "{told}");
        let elsewhere = words(&ada, "plot.png", 1234, false, "#general", at, false);
        assert!(elsewhere.contains("which you sent in #general") && elsewhere.contains("direct conversation with Ada"));
        let joined = words(&ada, "plot.png", 1234, true, "#general", at, true);
        assert!(joined.starts_with("Polybius tells you, for you alone") && joined.contains("Carry on with your work"));
    }

    #[tokio::test]
    async fn fetches_are_kept_small_and_the_first_download_is_said() {
        let (state, data, users) = crate::agent_tools::tests::workspace("downloads").await;
        let bo = users[1].id;
        let now = crate::db::now();
        // A first view, again at once (counted once), then a minute later (twice).
        assert!(record(&state.db, 7, bo, Fetch::View, now).await.unwrap());
        assert!(!record(&state.db, 7, bo, Fetch::View, now + 1_000).await.unwrap());
        assert!(!record(&state.db, 7, bo, Fetch::View, now + 61_000).await.unwrap());
        // The first download is the first of its kind, whatever views came before.
        assert!(record(&state.db, 7, bo, Fetch::Download, now + 70_000).await.unwrap());
        assert!(!record(&state.db, 7, bo, Fetch::Download, now + 80_000).await.unwrap());
        let got = fetches(&state.db, 7).await.unwrap();
        assert_eq!(
            got,
            [
                Fetched { user: bo, kind: Fetch::View, first_at: now, last_at: now + 61_000, times: 2 },
                Fetched { user: bo, kind: Fetch::Download, first_at: now + 70_000, last_at: now + 80_000, times: 1 },
            ]
        );
        assert!(fetches(&state.db, 8).await.unwrap().is_empty());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn only_people_s_fetches_of_what_an_agent_sent_are_kept() {
        use axum::{body::Body, extract::Request};
        let (state, data, users) = crate::agent_tools::tests::workspace("downloads-serve").await;
        let (bo, cy, agent) = (&users[1], &users[2], &users[3]);
        // The agent's plot (1) and Bo's notes (2), sent in #team, on disk.
        state
            .db
            .conn()
            .await
            .execute_batch(
                "INSERT INTO attachments (uploader_id, name, mime, size, kind, created_at)
                 VALUES (4, 'plot.png', 'image/png', 3, 'image', 0), (2, 'notes.txt', 'application/octet-stream', 3, 'file', 0);",
            )
            .await
            .unwrap();
        std::fs::create_dir_all(state.layout.files()).unwrap();
        for id in [1, 2] {
            std::fs::write(crate::files::file_path(&state.layout.files(), id), "png").unwrap();
        }
        let say =
            |attachments| polybius_protocol::NewMessage { body: "Here.".into(), thread_root: None, attachments, anchor: None };
        crate::chat::post_anchored(&state, 3, agent, say(vec![1]), None).await.unwrap();
        crate::chat::post_anchored(&state, 3, bo, say(vec![2]), None).await.unwrap();
        let fetch = async |who: &User, id: Id, query: &str, range: Option<&str>| {
            let mut request = Request::builder().uri(format!("/api/files/{id}{query}"));
            if let Some(range) = range {
                request = request.header("range", range);
            }
            let request = request.body(Body::empty()).unwrap();
            let response = crate::files::serve(State(state.clone()), crate::auth::CurrentUser(who.clone()), Path(id), request)
                .await
                .unwrap();
            let disposition = response.headers()["content-disposition"].to_str().unwrap().to_owned();
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            disposition
        };
        // Shown in place: a view; asked for as a download: a download, served as one.
        assert!(fetch(bo, 1, "", None).await.starts_with("inline"));
        assert!(fetch(bo, 1, "?download=1", None).await.starts_with("attachment"));
        // An audio player's later pieces, the agent's own fetch, Bo's file: not kept.
        fetch(cy, 1, "", Some("bytes=100-")).await;
        fetch(agent, 1, "?download=1", None).await;
        fetch(cy, 2, "?download=1", None).await;
        let kept: Vec<(Id, Fetch)> = fetches(&state.db, 1).await.unwrap().iter().map(|f| (f.user, f.kind)).collect();
        assert_eq!(kept, [(bo.id, Fetch::View), (bo.id, Fetch::Download)]);
        assert!(fetches(&state.db, 2).await.unwrap().is_empty());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn only_a_head_turns_it_off() {
        let (state, data, users) = crate::agent_tools::tests::workspace("downloads-setting").await;
        let (ada, bo, agent) = (&users[0], &users[1], &users[3]);
        let as_ = async |u: &User| crate::access::tests::as_access(&state, u).await;
        let refused = edit(State(state.clone()), as_(bo).await, Path(agent.id), Json(AgentDownloads { on: false })).await;
        assert!(matches!(refused, Err(ApiError::Forbidden(_))));
        assert!(matches!(view(State(state.clone()), as_(ada).await, Path(bo.id)).await, Err(ApiError::NotFound(_))));
        assert_eq!(view(State(state.clone()), as_(ada).await, Path(agent.id)).await.unwrap().0, AgentDownloads { on: true });
        assert!(instructions(&state, agent.id).await.contains("downloads a file you sent"));
        let Json(off) =
            edit(State(state.clone()), as_(ada).await, Path(agent.id), Json(AgentDownloads { on: false })).await.unwrap();
        assert_eq!((off, on(&state, agent.id).await), (AgentDownloads { on: false }, false));
        assert_eq!(instructions(&state, agent.id).await, "");
        let Json(again) =
            edit(State(state.clone()), as_(ada).await, Path(agent.id), Json(AgentDownloads { on: true })).await.unwrap();
        assert_eq!(again, AgentDownloads { on: true });
        assert_eq!(crate::db::setting(&state.db, &key(agent.id)).await.unwrap(), None);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
