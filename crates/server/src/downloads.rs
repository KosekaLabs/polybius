//! Who fetched the files the agents sent, and telling an agent when someone downloads one. Each time a person fetches
//! a file an agent sent with a message (`GET /api/files/{id}`), Polybius keeps it, by kind: a **download** when they
//! asked for it as one (the page's links to files say `?download=1`), or when it is a file the browser cannot show,
//! which it downloads whatever the link; a **view** otherwise (a picture shown in place or opened in a tab, a voice
//! message played, a preview). Kept small: per person, file and kind, the first time, the latest and how many times
//! (a fetch counts again only a minute after the last, and only from a file's start, so an audio player's pieces, or a
//! page shown again at once, count once). Fetches by the agents, and by whoever sent the file, are not kept, nor
//! anything about people's own files.
//!
//! At a person's first download of a file an agent sent, the agent is told, once per person and file, as Polybius
//! tells it something for it alone (see `told`): where the file was sent, with that person's rights, or in its direct
//! conversation with them if they are no longer there. It is how Polybius works: no setting turns it off. A session of
//! its at work there takes it into its turn; other work under way there goes first (the notice waits for it, ten
//! minutes at most); otherwise it works on it as it does when someone comes back online (`wake`), and may send nothing
//! (only what it sends with its tools is ever posted). Its `downloads` tool looks up the same.

use polybius_protocol::{Attachment, Channel, Id, Message, User};

use crate::{db::RowIds, 
    AppState,
    db::Db,
    error::{ApiError, ApiResult},
};

/// A fetch counts again only this long after the person's last one of that file and kind (a minute).
const AGAIN_AFTER: i64 = 60 * 1000;

/// What the agent's instructions say of it.
pub const TOLD: &str = "\n\nWhen someone downloads a file you sent while a turn of yours runs where you sent it, \
     Polybius tells you so once, for you alone (no one sees it): act on it only if it matters (they now have what you \
     meant them to get). Your `downloads` tool looks it up whenever you need it.";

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
        found.push(Fetched { user: row.id(0)?, kind, first_at: row.get(2)?, last_at: row.get(3)?, times: row.get(4)? });
    }
    Ok(found)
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
    let lookup = format!("Your `downloads` tool looks it up again: {{\"message\": \"{message}\"}}.");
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
         you meant them to get, say), do what follows from it, here, with your tools: nothing you write outside a tool \
         call reaches anyone. When there is nothing to do, send nothing, and answer only quiet. {lookup}"
    )
}

/// Tells the agent that sent `file` (`agent`) that `person` downloaded it, with `message`, at `at`, if it can work:
/// as `told::deliver` does, waiting ten minutes at most for other work there.
async fn tell(state: &AppState, agent: &User, person: &User, file: &Attachment, message: &Message, at: i64) {
    let what = format!("that {} downloaded file {}", person.username, file.id);
    let Some((own, _)) = crate::told::as_agent(state, agent, &what).await else { return };
    let state = &own;
    let Ok(Some(sent_in)) = crate::chat::channel_by_id(&state.db, message.channel_id).await else { return };
    let from = crate::agent_tools::place_name(state, &sent_in, agent.id).await.unwrap_or_else(|| "a conversation".into());
    let (channel, thread) = match where_told(state, agent, person, &sent_in, message.thread_root).await {
        Ok(told) => told,
        Err(problem) => {
            tracing::warn!("{} could not be told {what}: {problem}", agent.username);
            return;
        }
    };
    let here = channel.id == sent_in.id;
    // (Only into a turn of its under way there: a turn of its own would read its whole context again for a notice it can
    // look up itself, with `downloads`, whenever it matters.)
    if crate::work::tell_turn((channel.id, thread), agent.id, &words(person, &file.name, message.id, here, &from, at, true))
        .await
    {
        tracing::info!("{} is told in its turn {what}", agent.username);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{c, f, m, u};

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
            id: u(1),
            username: "ada".into(),
            display_name: "Ada".into(),
            role: polybius_protocol::Role::Head,
            is_agent: false,
            avatar: None,
            may_update: false,
            github_login: None,
            github_id: None,
            bio: String::new(),
            removed: false,
        };
        let at = crate::db::now();
        let sent = m(1234);
        let told = words(&ada, "plot.png", sent, true, "#general", at, false);
        let expected = format!(
            "Ada downloaded plot.png, which you sent here (message {sent}), at {}. Polybius tells you so here, for you \
             alone: no one sees it.",
            crate::notices::clock(at)
        );
        assert!(told.starts_with(&expected), "{told}");
        assert!(told.contains("answer only quiet") && told.ends_with(&format!("{{\"message\": \"{sent}\"}}.")), "{told}");
        let elsewhere = words(&ada, "plot.png", sent, false, "#general", at, false);
        assert!(elsewhere.contains("which you sent in #general") && elsewhere.contains("direct conversation with Ada"));
        let joined = words(&ada, "plot.png", sent, true, "#general", at, true);
        assert!(joined.starts_with("Polybius tells you, for you alone") && joined.contains("Carry on with your work"));
        assert!(TOLD.contains("downloads a file you sent"));
    }

    #[tokio::test]
    async fn fetches_are_kept_small_and_the_first_download_is_said() {
        let (state, data, users) = crate::agent_tools::tests::workspace("downloads").await;
        let bo = users[1].id;
        let now = crate::db::now();
        // A first view, again at once (counted once), then a minute later (twice).
        assert!(record(&state.db, f(7), bo, Fetch::View, now).await.unwrap());
        assert!(!record(&state.db, f(7), bo, Fetch::View, now + 1_000).await.unwrap());
        assert!(!record(&state.db, f(7), bo, Fetch::View, now + 61_000).await.unwrap());
        // The first download is the first of its kind, whatever views came before.
        assert!(record(&state.db, f(7), bo, Fetch::Download, now + 70_000).await.unwrap());
        assert!(!record(&state.db, f(7), bo, Fetch::Download, now + 80_000).await.unwrap());
        let got = fetches(&state.db, f(7)).await.unwrap();
        assert_eq!(
            got,
            [
                Fetched { user: bo, kind: Fetch::View, first_at: now, last_at: now + 61_000, times: 2 },
                Fetched { user: bo, kind: Fetch::Download, first_at: now + 70_000, last_at: now + 80_000, times: 1 },
            ]
        );
        assert!(fetches(&state.db, f(8)).await.unwrap().is_empty());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn only_people_s_fetches_of_what_an_agent_sent_are_kept() {
        use axum::{
            body::Body,
            extract::{Path, Request, State},
        };
        let (state, data, users) = crate::agent_tools::tests::workspace("downloads-serve").await;
        let (bo, cy, agent) = (&users[1], &users[2], &users[3]);
        // The agent's plot (1) and Bo's notes (2), sent in #team, on disk.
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
        std::fs::create_dir_all(state.layout.files()).unwrap();
        for id in [f(1), f(2)] {
            std::fs::write(crate::files::file_path(&state.layout.files(), id), "png").unwrap();
        }
        let say =
            |attachments| polybius_protocol::NewMessage { body: "Here.".into(), thread_root: None, attachments, anchor: None };
        crate::chat::post_anchored(&state, c(3), agent, say(vec![f(1)]), None).await.unwrap();
        crate::chat::post_anchored(&state, c(3), bo, say(vec![f(2)]), None).await.unwrap();
        let fetch = async |who: &User, id: Id, query: &str, range: Option<&str>| {
            let mut request = Request::builder().uri(format!("/api/files/{id}{query}"));
            if let Some(range) = range {
                request = request.header("range", range);
            }
            let request = request.body(Body::empty()).unwrap();
            let response = crate::files::serve(State(state.clone()), crate::auth::CurrentUser(who.clone()), Path(polybius_protocol::Named::Id(id)), request)
                .await
                .unwrap();
            let disposition = response.headers()["content-disposition"].to_str().unwrap().to_owned();
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            disposition
        };
        // Shown in place: a view; asked for as a download: a download, served as one.
        assert!(fetch(bo, f(1), "", None).await.starts_with("inline"));
        assert!(fetch(bo, f(1), "?download=1", None).await.starts_with("attachment"));
        // An audio player's later pieces, the agent's own fetch, Bo's file: not kept.
        fetch(cy, f(1), "", Some("bytes=100-")).await;
        fetch(agent, f(1), "?download=1", None).await;
        fetch(cy, f(2), "?download=1", None).await;
        let kept: Vec<(Id, Fetch)> = fetches(&state.db, f(1)).await.unwrap().iter().map(|f| (f.user, f.kind)).collect();
        assert_eq!(kept, [(bo.id, Fetch::View), (bo.id, Fetch::Download)]);
        assert!(fetches(&state.db, f(2)).await.unwrap().is_empty());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
