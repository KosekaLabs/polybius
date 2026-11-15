//! A party's profile, as anyone in the workspace sees it (`GET /api/parties/{id}/profile?project=`): beyond what everyone
//! knows of them (their picture, names, role, bio and GitHub account), the commits that count as theirs over the last 53
//! weeks (`contributions.rs`) and the time they spent in Polybius over the last 31 days (`screentime.rs`), for all the
//! projects the one asking may see, or for one of them. The server decides what the one asking may see.

use std::collections::HashSet;

use axum::{
    Json,
    extract::{Path, Query, State},
};
use polybius_protocol::{Channel, ChannelName, Id, PartyProfile, RepositoryKind, TimeConnected, Timestamp, User};
use serde::Deserialize;

use crate::{
    AppState,
    auth::{CurrentUser, user_by_id},
    contributions::{self, Whom},
    db::Db,
    error::{ApiError, ApiResult},
    screentime::{self, DAY, MINUTE},
};

/// How far back the calendar's commits go: its 53 weeks, and a day more for time zones.
const COMMITS_DAYS: i64 = 53 * 7 + 1;
/// How far back time connected is told: 30 days, and a day more for time zones.
const TIME_DAYS: i64 = 31;
/// How far back the kinds of device are counted.
const DEVICE_DAYS: i64 = 30;
/// A quarter of an hour: every time zone's offset is a whole number of them.
const QUARTER: i64 = 15 * MINUTE;

/// What a profile is asked for: one project, or none for all of them.
#[derive(Deserialize)]
pub struct ProfileQuery {
    #[serde(default)]
    project: Option<Id>,
}

/// The projects a profile may be filtered by, and that its figures cover, for `viewer` looking at `party`. The rule:
/// only the projects (channels with a repository) that both the viewer and the party are in, so a profile never tells
/// anyone of a project they are not in; the admin, who may read everything, sees every project the party is in.
pub fn shared_projects<'a>(channels: &'a [Channel], viewer: &User, party: Id) -> Vec<&'a Channel> {
    channels
        .iter()
        .filter(|c| c.repository.is_some() && c.members.contains(&party))
        .filter(|c| viewer.is_admin || c.members.contains(&viewer.id))
        .collect()
}

/// The conversations whose time `viewer` may see of `party`: those both are in (channels and direct conversations
/// alike), and time in none (0). The admin sees every one.
async fn shared_places(db: &Db, viewer: &User, party: Id) -> ApiResult<HashSet<Id>> {
    let conn = db.conn().await;
    let mut places = if viewer.is_admin {
        ids(&conn, "SELECT id FROM channels", ()).await?
    } else {
        let theirs = ids(&conn, "SELECT channel_id FROM members WHERE user_id = ?1", [party]).await?;
        let mine = ids(&conn, "SELECT channel_id FROM members WHERE user_id = ?1", [viewer.id]).await?;
        theirs.intersection(&mine).copied().collect()
    };
    places.insert(0);
    Ok(places)
}

/// The ids a query lists, in its first column.
async fn ids(conn: &turso::Connection, sql: &str, params: impl turso::IntoParams) -> ApiResult<HashSet<Id>> {
    let mut rows = conn.query(sql, params).await?;
    let mut ids = HashSet::new();
    while let Some(row) = rows.next().await? {
        ids.insert(row.get::<Id>(0)?);
    }
    Ok(ids)
}

/// Time connected as the one asking may see it, from a party's buckets (start, conversation, kind of device,
/// milliseconds): only those of the conversations `seen` keeps, by quarter of an hour over the last 31 days, and by kind
/// of device over the last 30.
pub fn time_connected(
    buckets: &[(Timestamp, Id, String, i64)],
    seen: impl Fn(Id) -> bool,
    now: Timestamp,
    since: Option<Timestamp>,
) -> TimeConnected {
    let mut quarters: std::collections::BTreeMap<Timestamp, i64> = std::collections::BTreeMap::new();
    let (mut phone, mut computer) = (0_i64, 0_i64);
    for (start, channel, device, ms) in buckets {
        if *start < now - TIME_DAYS * DAY || !seen(*channel) {
            continue;
        }
        *quarters.entry(start - start.rem_euclid(QUARTER)).or_default() += ms;
        if *start >= now - DEVICE_DAYS * DAY {
            match device.as_str() {
                "phone" => phone += ms,
                "computer" => computer += ms,
                _ => {}
            }
        }
    }
    let seconds = |ms: i64| u64::try_from(ms / 1000).unwrap_or(0);
    TimeConnected {
        since,
        quarters: quarters
            .into_iter()
            .filter_map(|(at, ms)| u32::try_from(ms / 1000).ok().filter(|s| *s > 0).map(|s| (at, s)))
            .collect(),
        phone: seconds(phone),
        computer: seconds(computer),
    }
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
        .filter(|c| c.repository.as_ref().is_some_and(|r| r.kind == RepositoryKind::Hosted))
        .map(|c| c.id)
        .collect();
    let now = crate::db::now();
    let commits =
        contributions::commits(&state, &Whom::of(&party, &state.public_origin), &hosted, now - COMMITS_DAYS * DAY).await;
    let places = match query.project {
        Some(project) => HashSet::from([project]),
        None => shared_places(&state.db, &me, party.id).await?,
    };
    let buckets = screentime::read(&state.db, party.id, now - TIME_DAYS * DAY).await?;
    let time = time_connected(&buckets, |channel| places.contains(&channel), now, screentime::since(&state.db).await);
    let projects = projects
        .into_iter()
        .map(|c| ChannelName {
            id: c.id,
            name: c.shown_name().to_owned(),
            icon: c.icon.clone(),
            picture: c.picture,
            manages: false,
        })
        .collect();
    Ok(Json(PartyProfile { party: party.id, projects, project: query.project, commits, time }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: Timestamp = 1_800_000_000_000 - 1_800_000_000_000 % (60 * MINUTE);

    #[test]
    fn time_is_told_by_quarter_and_device_for_the_places_seen() {
        let now = T + 40 * DAY;
        let bucket = |start, channel, device: &str, ms| (start, channel, device.to_owned(), ms);
        let buckets = [
            // Two minutes of one quarter, and one of the next.
            bucket(now - DAY, 10, "computer", 60_000),
            bucket(now - DAY + MINUTE, 0, "phone", 30_000),
            bucket(now - DAY + QUARTER, 10, "computer", 15_000),
            // In a conversation the viewer does not share.
            bucket(now - DAY, 11, "phone", 60_000),
            // An hour folded long ago: 30 to 31 days back, told but not in the devices' count.
            bucket(now - 30 * DAY - 2 * 60 * MINUTE, 10, "computer", 600_000),
            // Too old to tell.
            bucket(now - 32 * DAY, 10, "computer", 600_000),
            // An agent's, on no device.
            bucket(now - 2 * DAY, 10, "", 5_000),
        ];
        let time = time_connected(&buckets, |c| c != 11, now, Some(T));
        let quarter = |at: Timestamp| at - at.rem_euclid(QUARTER);
        assert_eq!(time.since, Some(T));
        assert_eq!(
            time.quarters,
            [
                (quarter(now - 30 * DAY - 2 * 60 * MINUTE), 600),
                (quarter(now - 2 * DAY), 5),
                (quarter(now - DAY), 90),
                (quarter(now - DAY + QUARTER), 15)
            ]
        );
        assert_eq!((time.phone, time.computer), (30, 75));
    }

    fn channel(id: Id, members: &[Id], repository: bool) -> Channel {
        Channel {
            id,
            kind: polybius_protocol::ChannelKind::Channel,
            name: format!("c{id}"),
            display_name: String::new(),
            topic: String::new(),
            members: members.to_vec(),
            last_message_id: None,
            icon: None,
            has_folder: false,
            created_by: 1,
            repository: repository.then(|| polybius_protocol::Repository {
                kind: RepositoryKind::Hosted,
                name: format!("c{id}"),
                remote: None,
            }),
            managers: Vec::new(),
            picture: None,
            archived_at: None,
        }
    }

    #[tokio::test]
    async fn a_profile_tells_only_what_both_share() {
        let (state, data, users) = crate::deploy::tests::people("profiles").await;
        let (ada, bo, cy, claude) = (&users[0], &users[1], &users[2], &users[3]);
        let (a, b, c, k) = (ada.id, bo.id, cy.id, claude.id);
        // Projects: 701 (Bo, Cy, Claude), 702 (Bo, Claude), 703 (Ada, Cy); 704 is a channel without a repository; 705
        // a direct conversation between Bo and Cy.
        state
            .db
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO channels (id, kind, name, topic, created_by, created_at)
                 VALUES (701, 'channel', 'one', '', {a}, 0), (702, 'channel', 'two', '', {a}, 0),
                        (703, 'channel', 'three', '', {a}, 0), (704, 'channel', 'chat', '', {a}, 0),
                        (705, 'direct', '', '', {b}, 0);
                 INSERT INTO repositories (channel_id, kind, name, created_by, created_at)
                 VALUES (701, 'hosted', 'one', {a}, 0), (702, 'hosted', 'two', {a}, 0), (703, 'hosted', 'three', {a}, 0);
                 INSERT INTO members (channel_id, user_id, joined_at)
                 VALUES (701, {b}, 0), (701, {c}, 0), (701, {k}, 0), (702, {b}, 0), (702, {k}, 0),
                        (703, {a}, 0), (703, {c}, 0), (704, {b}, 0), (704, {c}, 0), (705, {b}, 0), (705, {c}, 0);"
            ))
            .await
            .unwrap();
        let now = crate::db::now();
        let minute = now - now.rem_euclid(MINUTE) - MINUTE;
        let bucket = |user, channel, device| screentime::Bucket { user, start: minute, channel, device };
        screentime::store(
            &state.db,
            &[
                (bucket(c, 701, "computer"), 60_000),
                (bucket(c, 703, "computer"), 120_000),
                (bucket(c, 704, "phone"), 30_000),
                (bucket(c, 705, "phone"), 240_000),
                (bucket(c, 0, "phone"), 6_000),
            ],
        )
        .await;
        let ask = |viewer: &User, party: Id, project: Option<Id>| {
            let (state, viewer) = (state.clone(), viewer.clone());
            async move {
                profile(State(state), CurrentUser(viewer), Path(party), Query(ProfileQuery { project })).await.map(|j| j.0)
            }
        };
        let seconds = |p: &PartyProfile| p.time.quarters.iter().map(|(_, s)| u64::from(*s)).sum::<u64>();
        let ids = |p: &PartyProfile| p.projects.iter().map(|c| c.id).collect::<Vec<_>>();

        // Bo sees Cy's one shared project, and the time in what they share: 701, 704, their direct conversation, none.
        let seen = ask(bo, c, None).await.unwrap();
        assert_eq!(ids(&seen), [701]);
        assert_eq!(seconds(&seen), 60 + 30 + 240 + 6);
        assert_eq!((seen.time.phone, seen.time.computer), (276, 60));
        // One project: only its time.
        let one = ask(bo, c, Some(701)).await.unwrap();
        assert_eq!((one.project, seconds(&one)), (Some(701), 60));
        // A project not shared, or not a project, is refused.
        for refused in [703, 704, 705, 999] {
            assert!(matches!(ask(bo, c, Some(refused)).await, Err(ApiError::NotFound(_))), "{refused}");
        }
        // The admin sees every project of Cy's and all their time, though in none of Cy's but one.
        let admin = ask(ada, c, None).await.unwrap();
        assert_eq!(ids(&admin), [701, 703]);
        assert_eq!(seconds(&admin), 60 + 120 + 30 + 240 + 6);
        assert!(ask(ada, c, Some(701)).await.is_ok());
        // Cy sees their own; Claude sees what it shares with Bo.
        assert_eq!(ids(&ask(cy, c, None).await.unwrap()), [701, 703]);
        assert_eq!(ids(&ask(claude, b, None).await.unwrap()), [701, 702]);
        // No such party.
        assert!(matches!(ask(bo, 999, None).await, Err(ApiError::NotFound(_))));

        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn projects_need_both_or_the_admin() {
        let channels = [channel(1, &[2, 3], true), channel(2, &[2], true), channel(3, &[2, 3], false)];
        let viewer = |id, is_admin| User {
            id,
            username: String::new(),
            display_name: String::new(),
            is_admin,
            is_agent: false,
            avatar: None,
            may_deploy: false,
            github_login: None,
            github_id: None,
            bio: String::new(),
        };
        let ids = |list: Vec<&Channel>| list.iter().map(|c| c.id).collect::<Vec<_>>();
        assert_eq!(ids(shared_projects(&channels, &viewer(3, false), 2)), [1]);
        assert_eq!(ids(shared_projects(&channels, &viewer(4, false), 2)), Vec::<Id>::new());
        assert_eq!(ids(shared_projects(&channels, &viewer(4, true), 2)), [1, 2]);
    }
}
