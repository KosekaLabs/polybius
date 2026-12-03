//! A party's profile, as anyone in the workspace sees it (`GET /api/parties/{id}/profile?project=`): beyond what everyone
//! knows of them (their picture, names, role, bio and GitHub account), the commits that count as theirs over the last 53
//! weeks (`contributions.rs`), for all the projects the one asking may see, or for one of them; and apart, the time they
//! spent in Polybius over a period (`GET /api/parties/{id}/time?from=&to=`, `screentime.rs`), which projects do not
//! filter. The server decides what the one asking may see.

use std::collections::HashSet;

use axum::{
    Json,
    extract::{Path, Query, State},
};
use polybius_protocol::{Channel, ChannelName, Id, PartyProfile, TimeConnected, Timestamp, User};
use serde::Deserialize;

use crate::{
    AppState,
    auth::{CurrentUser, user_by_id},
    contributions::{self, Whom},
    db::{Db, RowIds},
    error::{ApiError, ApiResult},
    screentime::{self, DAY, HOUR, MINUTE},
};

/// How far back the calendar's commits go: its 53 weeks, and a day more for time zones.
const COMMITS_DAYS: i64 = 53 * 7 + 1;
/// A quarter of an hour: every time zone's offset is a whole number of them.
const QUARTER: i64 = 15 * MINUTE;
/// The longest period told by quarter of an hour; a longer one is told by the hour (as what is older than 30 days is
/// kept).
const QUARTERS_UP_TO: i64 = 35 * DAY;

/// What a profile is asked for: one project, or none for all of them.
#[derive(Deserialize)]
pub struct ProfileQuery {
    #[serde(default)]
    project: Option<Id>,
}

/// The projects a profile may be filtered by, and that its figures cover, for `viewer` looking at `party`. The rule:
/// only the projects (channels with a repository) that both the viewer and the party are in, so a profile never tells
/// anyone of a project they are not in; a head, who reaches every channel, sees every project the party is in.
pub fn shared_projects<'a>(channels: &'a [Channel], viewer: &User, party: Id) -> Vec<&'a Channel> {
    let every = crate::access::reaches_every_channel(viewer);
    channels
        .iter()
        .filter(|c| c.repository.is_some() && c.members.contains(&party))
        .filter(|c| every || c.members.contains(&viewer.id))
        .collect()
}

/// The conversations whose time `viewer` may see of `party`: those both are in (channels and direct conversations
/// alike), and time in none (`None`). A head sees every one.
async fn shared_places(db: &Db, viewer: &User, party: Id) -> ApiResult<HashSet<Option<Id>>> {
    let conn = db.conn().await;
    let places = if crate::access::reaches_every_channel(viewer) {
        ids(&conn, "SELECT id FROM channels", ()).await?
    } else {
        let theirs = ids(&conn, "SELECT channel_id FROM members WHERE user_id = ?1", [party]).await?;
        let mine = ids(&conn, "SELECT channel_id FROM members WHERE user_id = ?1", [viewer.id]).await?;
        theirs.intersection(&mine).copied().collect()
    };
    let mut places: HashSet<Option<Id>> = places.into_iter().map(Some).collect();
    places.insert(None);
    Ok(places)
}

/// The ids a query lists, in its first column.
async fn ids(conn: &turso::Connection, sql: &str, params: impl turso::IntoParams) -> ApiResult<HashSet<Id>> {
    let mut rows = conn.query(sql, params).await?;
    let mut ids = HashSet::new();
    while let Some(row) = rows.next().await? {
        ids.insert(row.id(0)?);
    }
    Ok(ids)
}

/// Time connected over the period `from`..`to` as the one asking may see it, from a party's buckets (start,
/// conversation, kind of device, milliseconds): only those of the conversations `seen` keeps, by quarter of an hour (by
/// the hour, for a period over 35 days), and by kind of device.
pub fn time_connected(
    buckets: &[(Timestamp, Option<Id>, String, i64)],
    seen: impl Fn(Option<Id>) -> bool,
    (from, to): (Timestamp, Timestamp),
    since: Option<Timestamp>,
    first: Option<Timestamp>,
) -> TimeConnected {
    let step = if to - from > QUARTERS_UP_TO { HOUR } else { QUARTER };
    let mut steps: std::collections::BTreeMap<Timestamp, i64> = std::collections::BTreeMap::new();
    let (mut phone, mut laptop, mut desktop) = (0_i64, 0_i64, 0_i64);
    for (start, channel, device, ms) in buckets {
        if *start < from || *start >= to || !seen(*channel) {
            continue;
        }
        *steps.entry(start - start.rem_euclid(step)).or_default() += ms;
        match device.as_str() {
            "phone" => phone += ms,
            "laptop" => laptop += ms,
            "desktop" => desktop += ms,
            _ => {}
        }
    }
    let seconds = |ms: i64| u64::try_from(ms / 1000).unwrap_or(0);
    TimeConnected {
        since,
        first,
        from,
        to,
        step,
        buckets: steps
            .into_iter()
            .filter_map(|(at, ms)| u32::try_from(ms / 1000).ok().filter(|s| *s > 0).map(|s| (at, s)))
            .collect(),
        phone: seconds(phone),
        laptop: seconds(laptop),
        desktop: seconds(desktop),
    }
}

/// What time connected is asked for: a period, from its start to its end (excluded), in milliseconds.
#[derive(Deserialize)]
pub struct TimeQuery {
    from: Timestamp,
    to: Timestamp,
}

/// `GET /api/parties/{id}/time?from=&to=`: a party's time connected over a period, for anyone signed in, within the
/// conversations they share with the party (`shared_places`). A period reaching further back than what is kept starts
/// where it does.
pub async fn time(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Query(query): Query<TimeQuery>,
) -> ApiResult<Json<TimeConnected>> {
    let party = user_by_id(&state.db, id).await?.ok_or_else(|| ApiError::NotFound("There is no such party.".into()))?;
    let now = crate::db::now();
    let from = query.from.max(now - screentime::KEPT - DAY);
    if query.to <= from {
        return Err(ApiError::BadRequest("A period ends after it starts, within the last 400 days.".into()));
    }
    let places = shared_places(&state.db, &me, party.id).await?;
    let first = screentime::firsts(&state.db, party.id)
        .await?
        .into_iter()
        .filter(|(channel, _)| places.contains(channel))
        .map(|(_, at)| at)
        .min();
    let buckets = screentime::read(&state.db, party.id, from, query.to).await?;
    let since = screentime::since(&state.db).await;
    Ok(Json(time_connected(&buckets, |channel| places.contains(&channel), (from, query.to), since, first)))
}

/// `GET /api/parties/{id}/profile?project=`: a party's profile, for anyone signed in, within what they share with the
/// party (`shared_projects`, `shared_places`).
pub async fn profile(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Query(query): Query<ProfileQuery>,
) -> ApiResult<Json<PartyProfile>> {
    let party = user_by_id(&state.db, id).await?.ok_or_else(|| ApiError::NotFound("There is no such party.".into()))?;
    let channels = crate::chat::all_channels(&state.db).await?;
    let projects = shared_projects(&channels, &me, party.id);
    if let Some(project) = query.project
        && !projects.iter().any(|c| c.id == project)
    {
        return Err(ApiError::NotFound("This is not a project you share with them.".into()));
    }
    let chosen: Vec<&Channel> = projects.iter().copied().filter(|c| query.project.is_none_or(|p| p == c.id)).collect();
    let hosted: Vec<Id> = chosen
        .iter()
        .filter(|c| c.repository.is_some())
        .map(|c| c.id)
        .collect();
    let now = crate::db::now();
    let whom = Whom::load(&state, &party).await;
    let commits = contributions::commits(&state, &whom, &hosted, now - COMMITS_DAYS * DAY).await;
    let projects = projects
        .into_iter()
        .map(|c| ChannelName {
            id: c.id,
            name: c.shown_name().to_owned(),
            icon: c.icon.clone(),
            picture: c.picture,
            leads: false,
        })
        .collect();
    let workspaces = shared_workspaces(&state, &me, party.id).await?;
    Ok(Json(PartyProfile { party: party.id, projects, project: query.project, commits, workspaces }))
}

/// The workspaces `me` and `party` are both in (the first first), the party's role in each, and the channels they lead
/// there that `me` sees (those `me` is in; every one for a head there).
async fn shared_workspaces(state: &AppState, me: &User, party: Id) -> ApiResult<Vec<polybius_protocol::SharedWorkspace>> {
    let mine = crate::accounts::memberships(&state.accounts, me.id).await?;
    let mut shared = Vec::new();
    for (row, role) in crate::accounts::memberships(&state.accounts, party).await? {
        let Some((_, my_role)) = mine.iter().find(|(w, _)| w.id == row.id) else { continue };
        let Some(workspace) = state.install().by_id(row.id) else { continue };
        let name = crate::space::space(&workspace.db).await?.name;
        let head = *my_role == polybius_protocol::Role::Head;
        let leads = crate::chat::all_channels(&workspace.db)
            .await?
            .into_iter()
            .filter(|c| polybius_protocol::access::leads(c, party) && (head || c.members.contains(&me.id)))
            .map(|c| c.shown_name().to_owned())
            .collect();
        shared.push(polybius_protocol::SharedWorkspace { slug: row.slug, name, role, leads });
    }
    Ok(shared)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{c, u};

    const T: Timestamp = 1_800_000_000_000 - 1_800_000_000_000 % (60 * MINUTE);

    #[test]
    fn time_is_told_by_quarter_and_device_for_the_places_seen() {
        let now = T + 40 * DAY;
        let bucket = |start, channel, device: &str, ms| (start, channel, device.to_owned(), ms);
        let buckets = [
            // Two minutes of one quarter, and one of the next.
            bucket(now - DAY, Some(c(10)), "laptop", 60_000),
            bucket(now - DAY + MINUTE, None, "phone", 30_000),
            bucket(now - DAY + QUARTER, Some(c(10)), "desktop", 15_000),
            // In a conversation the viewer does not share.
            bucket(now - DAY, Some(c(11)), "phone", 60_000),
            // An hour folded long ago.
            bucket(now - 30 * DAY - 2 * HOUR, Some(c(10)), "laptop", 600_000),
            // Before the period.
            bucket(now - 32 * DAY, Some(c(10)), "laptop", 600_000),
            // An agent's, on no device.
            bucket(now - 2 * DAY, Some(c(10)), "", 5_000),
        ];
        let week = (now - 7 * DAY, now);
        let time = time_connected(&buckets, |shown| shown != Some(c(11)), week, Some(T), Some(T + DAY));
        let quarter = |at: Timestamp| at - at.rem_euclid(QUARTER);
        assert_eq!((time.since, time.first, time.from, time.to, time.step), (Some(T), Some(T + DAY), week.0, now, QUARTER));
        assert_eq!(time.buckets, [(quarter(now - 2 * DAY), 5), (quarter(now - DAY), 90), (quarter(now - DAY + QUARTER), 15)]);
        assert_eq!((time.phone, time.laptop, time.desktop), (30, 60, 15));
        // A longer period, by the hour: the folded hour is in it, what came before is not.
        let long = time_connected(&buckets, |shown| shown != Some(c(11)), (now - 31 * DAY, now + 5 * DAY), None, None);
        let hour = |at: Timestamp| at - at.rem_euclid(HOUR);
        assert_eq!(long.step, HOUR);
        assert_eq!(long.buckets, [(hour(now - 30 * DAY - 2 * HOUR), 600), (hour(now - 2 * DAY), 5), (hour(now - DAY), 105)]);
        assert_eq!((long.phone, long.laptop, long.desktop), (30, 660, 15));
    }

    fn channel(id: Id, members: &[Id], repository: bool) -> Channel {
        Channel {
            id,
            kind: polybius_protocol::ChannelKind::Channel,
            name: format!("c{id}"),
            display_name: String::new(),
            topic: String::new(),
            members: members.to_vec(),
            icon: None,
            created_by: u(1),
            repository: repository.then(|| polybius_protocol::Repository { name: format!("c{id}") }),
            leads: Vec::new(),
            picture: None,
            archived_at: None,
            versioning: Default::default(),
        }
    }

    #[tokio::test]
    async fn a_profile_tells_only_what_both_share() {
        let (state, data, users) = crate::deploy::tests::people("profiles").await;
        let (ada, bo, cy, claude) = (&users[0], &users[1], &users[2], &users[3]);
        let (a, b, c, k) = (ada.id, bo.id, cy.id, claude.id);
        let p = crate::ids::c;
        // Projects: 701 (Bo, Cy, Claude), 702 (Bo, Claude), 703 (Ada, Cy); 704 is a channel without a repository; 705
        // a direct conversation between Bo and Cy.
        state
            .db
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO channels (id, kind, name, topic, created_by, created_at)
                 VALUES ('{p1}', 'channel', 'one', '', '{a}', 0), ('{p2}', 'channel', 'two', '', '{a}', 0),
                        ('{p3}', 'channel', 'three', '', '{a}', 0), ('{p4}', 'channel', 'chat', '', '{a}', 0),
                        ('{p5}', 'direct', '', '', '{b}', 0);
                 INSERT INTO repositories (channel_id, name, created_by, created_at)
                 VALUES ('{p1}', 'one', '{a}', 0), ('{p2}', 'two', '{a}', 0), ('{p3}', 'three', '{a}', 0);
                 INSERT INTO members (channel_id, user_id, joined_at)
                 VALUES ('{p1}', '{b}', 0), ('{p1}', '{c}', 0), ('{p1}', '{k}', 0), ('{p2}', '{b}', 0), ('{p2}', '{k}', 0),
                        ('{p3}', '{a}', 0), ('{p3}', '{c}', 0), ('{p4}', '{b}', 0), ('{p4}', '{c}', 0), ('{p5}', '{b}', 0),
                        ('{p5}', '{c}', 0);",
                p1 = p(701),
                p2 = p(702),
                p3 = p(703),
                p4 = p(704),
                p5 = p(705),
            ))
            .await
            .unwrap();
        let now = crate::db::now();
        let minute = now - now.rem_euclid(MINUTE) - MINUTE;
        let bucket = |user, channel, device| screentime::Bucket { user, start: minute, channel, device };
        screentime::store(
            &state.db,
            &[
                (bucket(c, Some(p(701)), "desktop"), 60_000),
                (bucket(c, Some(p(703)), "laptop"), 120_000),
                (bucket(c, Some(p(704)), "phone"), 30_000),
                (bucket(c, Some(p(705)), "phone"), 240_000),
                (bucket(c, None, "phone"), 6_000),
            ],
        )
        .await;
        let ask = |viewer: &User, party: Id, project: Option<Id>| {
            let (state, viewer) = (state.clone(), viewer.clone());
            async move {
                profile(State(state), CurrentUser(viewer), Path(party), Query(ProfileQuery { project })).await.map(|j| j.0)
            }
        };
        let ids = |p: &PartyProfile| p.projects.iter().map(|c| c.id).collect::<Vec<_>>();
        let time_of = |viewer: &User, party: Id, from: Timestamp, to: Timestamp| {
            let (state, viewer) = (state.clone(), viewer.clone());
            async move { time(State(state), CurrentUser(viewer), Path(party), Query(TimeQuery { from, to })).await.map(|j| j.0) }
        };
        let seconds = |t: &TimeConnected| t.buckets.iter().map(|(_, s)| u64::from(*s)).sum::<u64>();
        let day = (now - DAY, now + MINUTE);

        // Bo sees Cy's one shared project, and the time in what they share: 701, 704, their direct conversation, none.
        let seen = ask(bo, c, None).await.unwrap();
        assert_eq!(ids(&seen), [p(701)]);
        let time_seen = time_of(bo, c, day.0, day.1).await.unwrap();
        assert_eq!(seconds(&time_seen), 60 + 30 + 240 + 6);
        assert_eq!((time_seen.phone, time_seen.laptop, time_seen.desktop), (276, 0, 60));
        assert_eq!(time_seen.first, Some(minute));
        // A period without it, or an empty one.
        assert_eq!(seconds(&time_of(bo, c, now - 3 * DAY, now - 2 * DAY).await.unwrap()), 0);
        assert!(matches!(time_of(bo, c, now, now).await, Err(ApiError::BadRequest(_))));
        // One project: only its commits; time is not about projects.
        let one = ask(bo, c, Some(p(701))).await.unwrap();
        assert_eq!(one.project, Some(p(701)));
        // A project not shared, or not a project, is refused.
        for refused in [p(703), p(704), p(705), p(999)] {
            assert!(matches!(ask(bo, c, Some(refused)).await, Err(ApiError::NotFound(_))), "{refused}");
        }
        // The admin sees every project of Cy's and all their time, though in none of Cy's but one.
        let admin = ask(ada, c, None).await.unwrap();
        assert_eq!(ids(&admin), [p(701), p(703)]);
        assert_eq!(seconds(&time_of(ada, c, day.0, day.1).await.unwrap()), 60 + 120 + 30 + 240 + 6);
        // Claude shares with Cy only 701.
        assert_eq!(seconds(&time_of(claude, c, day.0, day.1).await.unwrap()), 60 + 6);
        assert!(ask(ada, c, Some(p(701))).await.is_ok());
        // Cy sees their own; Claude sees what it shares with Bo.
        assert_eq!(ids(&ask(cy, c, None).await.unwrap()), [p(701), p(703)]);
        assert_eq!(ids(&ask(claude, b, None).await.unwrap()), [p(701), p(702)]);
        // No such party.
        assert!(matches!(ask(bo, u(999), None).await, Err(ApiError::NotFound(_))));

        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn projects_need_both_or_a_head() {
        let channels = [channel(c(1), &[u(2), u(3)], true), channel(c(2), &[u(2)], true), channel(c(3), &[u(2), u(3)], false)];
        let viewer = |id, head| User {
            id,
            username: String::new(),
            display_name: String::new(),
            role: if head { polybius_protocol::Role::Head } else { polybius_protocol::Role::Member },
            is_agent: false,
            avatar: None,
            may_update: false,
            github_login: None,
            github_id: None,
            bio: String::new(),
            removed: false,
        };
        let ids = |list: Vec<&Channel>| list.iter().map(|c| c.id).collect::<Vec<_>>();
        assert_eq!(ids(shared_projects(&channels, &viewer(u(3), false), u(2))), [c(1)]);
        assert_eq!(ids(shared_projects(&channels, &viewer(u(4), false), u(2))), Vec::<Id>::new());
        assert_eq!(ids(shared_projects(&channels, &viewer(u(4), true), u(2))), [c(1), c(2)]);
    }
}
