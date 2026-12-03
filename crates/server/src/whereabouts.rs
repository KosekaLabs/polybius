//! Where each person is, for their time: the time zone their device is set to (said by the app as it opens and when it
//! changes, `PUT /api/me/whereabouts`), and, if they let the app know their location, where their device is, rounded to
//! about a kilometre. The latest a device said is kept, for the person (with the installation's accounts, under
//! `whereabouts:<id>`), so their time is known while they are away too.
//!
//! What it is for: everything Polybius and its agents say of a time, they say in the reader's own time. The agents ask
//! with their tools (`time`, `location`): what time it is now for a person, in their zone (their offset from UTC, and
//! the day, both as summer time has them); and, for the person they work for only, where that person is. Anyone's time
//! zone is theirs to tell (as a workplace chat shows each person's local time); their location is theirs alone.

use axum::{Json, extract::State};
use jiff::tz::TimeZone;
use polybius_protocol::{OldId, Timestamp, Whereabouts};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    AppState,
    auth::CurrentUser,
    db::now,
    error::{ApiError, ApiResult},
};

fn key(user: OldId) -> String {
    format!("whereabouts:{user}")
}

/// What is kept of where a person is.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Kept {
    /// The time zone, by its IANA name (`Europe/Brussels`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_zone: Option<String>,
    /// When a device last said its time zone.
    #[serde(default)]
    pub zone_at: Timestamp,
    /// Where the device was, rounded: latitude and longitude, in degrees, and how sure, in metres.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latitude: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub longitude: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accuracy: Option<f64>,
    #[serde(default)]
    pub place_at: Timestamp,
}

/// What is kept of where `user` is.
pub async fn kept(state: &AppState, user: OldId) -> Kept {
    let text = crate::db::setting(&state.accounts, &key(user)).await.ok().flatten();
    text.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// A time zone by its IANA name, if Polybius knows it.
pub fn zone(name: &str) -> Option<TimeZone> {
    let name = name.trim();
    if name.is_empty() || name.len() > 64 {
        return None;
    }
    TimeZone::get(name).ok()
}

/// A degree rounded to two places (about a kilometre).
fn rounded(degrees: f64) -> f64 {
    (degrees * 100.0).round() / 100.0
}

/// `PUT /api/me/whereabouts`: the app says the time zone its device is set to, and where it is if the person lets it
/// know. What it does not say is kept as it was; a location is forgotten when the app says it may not know it.
pub async fn tell(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Json(said): Json<Whereabouts>,
) -> ApiResult<Json<Whereabouts>> {
    let mut kept = kept(&state, me.id).await;
    let now = now();
    if let Some(name) = said.time_zone.as_deref() {
        let zone = zone(name).ok_or_else(|| ApiError::BadRequest("That time zone is not one Polybius knows.".into()))?;
        kept.time_zone = Some(zone.iana_name().unwrap_or(name.trim()).to_owned());
        kept.zone_at = now;
    }
    match (said.latitude, said.longitude) {
        (Some(lat), Some(lon)) => {
            if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
                return Err(ApiError::BadRequest("That is not a place on Earth.".into()));
            }
            kept.latitude = Some(rounded(lat));
            kept.longitude = Some(rounded(lon));
            // (Never surer than the rounding.)
            kept.accuracy = Some(said.accuracy.filter(|a| a.is_finite() && *a >= 0.0).unwrap_or(0.0).max(1000.0).round());
            kept.place_at = now;
        }
        _ if said.no_location => {
            kept.latitude = None;
            kept.longitude = None;
            kept.accuracy = None;
            kept.place_at = 0;
        }
        _ => {}
    }
    let text = serde_json::to_string(&kept).unwrap_or_default();
    crate::db::set_setting(&state.accounts, &key(me.id), Some(&text)).await?;
    Ok(Json(Whereabouts {
        time_zone: kept.time_zone,
        latitude: kept.latitude,
        longitude: kept.longitude,
        accuracy: kept.accuracy,
        no_location: false,
    }))
}

/// An offset from UTC, in words: `UTC+1`, `UTC-5`, `UTC+5:30`, `UTC`.
pub fn offset_words(seconds: i32) -> String {
    let minutes = seconds / 60;
    if minutes == 0 {
        return "UTC".to_owned();
    }
    let sign = if minutes < 0 { '-' } else { '+' };
    let (h, m) = (minutes.abs() / 60, minutes.abs() % 60);
    if m == 0 { format!("UTC{sign}{h}") } else { format!("UTC{sign}{h}:{m:02}") }
}

/// The server's own time now, as everything put into an agent's context is stamped with it (in the server's time
/// zone, which may not be its people's): `2026-11-20 14:31:05 (Friday), UTC+1`.
pub fn server_now() -> String {
    let now = jiff::Timestamp::now().to_zoned_datetime(TimeZone::system());
    format!("{} ({}), {}", now.strftime("%Y-%m-%d %H:%M:%S"), now.strftime("%A"), offset_words(now.offset().seconds()))
}

/// What Polybius writes into an agent's session, stamped with the server's time (see `server_now`).
pub fn stamped(text: &str) -> String {
    format!("[{}, the server's time]\n{text}", server_now())
}

/// What Polybius writes into an agent's session, as it writes it: stamped (`stamped`), but in the tests, whose fake
/// agents say back exactly what they were given.
pub fn as_written(text: &str) -> String {
    if cfg!(test) { text.to_owned() } else { stamped(text) }
}

/// `polybius tool-time`: the hook Claude Code runs after each tool, in the agent's container (whose clock and time zone
/// are the server's): the server's time, added to the context after the tool's result.
pub fn tool_time() -> mabe::Result<()> {
    // (And the commands of its session that went quiet in the background, see `bash_gate::quiet_note`.)
    let mut input = String::new();
    let _ = std::io::Read::read_to_string(&mut std::io::Read::take(std::io::stdin(), 1024 * 1024), &mut input);
    let hook: serde_json::Value = serde_json::from_str(&input).unwrap_or_default();
    let quiet = crate::bash_gate::quiet_note(&hook).map(|note| format!("\n\n{note}")).unwrap_or_default();
    let said = serde_json::json!({
        "hookSpecificOutput": {
            "hookEventName": "PostToolUse",
            "additionalContext": format!("{}, the server's time{quiet}", server_now()),
        }
    });
    println!("{said}");
    Ok(())
}

/// A moment in a time zone, as the tools say it: `2026-11-19 19:05 (Thursday), UTC+1`.
pub fn in_zone(at: Timestamp, zone: &TimeZone) -> String {
    let Ok(moment) = jiff::Timestamp::from_millisecond(at) else { return String::new() };
    let local = moment.to_zoned_datetime(zone.clone());
    format!("{} ({}), {}", local.strftime("%Y-%m-%d %H:%M"), local.strftime("%A"), offset_words(local.offset().seconds()))
}

/// What time it is for `user` now, as the `time` tool and a profile say it: their time zone, its offset now, and the
/// time there; or, when no device of theirs said its zone, that it is not known (and the time in UTC).
pub async fn time_of(state: &AppState, user: OldId, at: Timestamp) -> Value {
    let kept = kept(state, user).await;
    let utc = in_zone(at, &TimeZone::UTC);
    match kept.time_zone.as_deref().and_then(zone) {
        Some(zone) => json!({
            "time_zone": kept.time_zone,
            "now": in_zone(at, &zone),
            "utc": utc,
            "zone_said": crate::agent_tools::time(kept.zone_at, false),
        }),
        None => json!({
            "time_zone": Value::Null,
            "utc": utc,
            "note": "No device of theirs has said its time zone yet: it is known once they open Polybius again.",
        }),
    }
}

/// Where `user` is, as the `location` tool says it: their device's place, rounded, and when it said it; or that it is
/// not known.
pub async fn place_of(state: &AppState, user: OldId) -> Value {
    let kept = kept(state, user).await;
    match (kept.latitude, kept.longitude) {
        (Some(latitude), Some(longitude)) => json!({
            "latitude": latitude,
            "longitude": longitude,
            "within_metres": kept.accuracy,
            "time_zone": kept.time_zone,
            "said": crate::agent_tools::time(kept.place_at, false),
        }),
        _ => json!({
            "location": Value::Null,
            "time_zone": kept.time_zone,
            "note": "Their device has not said where it is (they have not let Polybius know their location).",
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_reaches_an_agent_is_stamped_with_the_servers_time() {
        let stamped = stamped("Ada wrote to you.");
        let (stamp, text) = stamped.split_once('\n').unwrap();
        assert_eq!(text, "Ada wrote to you.");
        // `[2026-11-20 14:31:05 (Friday), UTC+1, the server's time]`
        assert!(stamp.starts_with("[20") && stamp.ends_with(", the server's time]"), "{stamp}");
        assert_eq!(stamp.as_bytes()[11], b' ');
        assert!(stamp.contains("day), UTC"), "{stamp}");
    }

    #[test]
    fn a_moment_is_said_in_its_zone() {
        // 2026-11-19 17:00 UTC.
        let at = 1_795_107_600_000;
        assert_eq!(crate::db::utc(at)[..16], *"2026-11-19 17:00");
        let brussels = zone("Europe/Brussels").unwrap();
        assert_eq!(in_zone(at, &brussels), "2026-11-19 18:00 (Thursday), UTC+1");
        assert_eq!(in_zone(at, &zone("Asia/Shanghai").unwrap()), "2026-11-20 01:00 (Friday), UTC+8");
        assert_eq!(in_zone(at, &zone("Asia/Kolkata").unwrap()), "2026-11-19 22:30 (Thursday), UTC+5:30");
        assert_eq!(in_zone(at, &TimeZone::UTC), "2026-11-19 17:00 (Thursday), UTC");
        // Summer time: 2026-07-01 17:00 UTC.
        assert_eq!(in_zone(1_782_925_200_000, &brussels), "2026-07-01 19:00 (Wednesday), UTC+2");
        assert!(zone("Nowhere/Atlantis").is_none());
        assert!(zone("").is_none());
    }

    #[test]
    fn offsets_have_their_words() {
        assert_eq!(offset_words(3600), "UTC+1");
        assert_eq!(offset_words(-18_000), "UTC-5");
        assert_eq!(offset_words(19_800), "UTC+5:30");
        assert_eq!(offset_words(0), "UTC");
    }

    #[tokio::test]
    async fn a_person_says_where_they_are_and_the_agents_ask() {
        use crate::agent_tools::{Calls, call, tests::caller};
        let (state, data, users) = crate::agent_tools::tests::workspace("whereabouts").await;
        let (ada, bo) = (&users[0], &users[1]);
        let calls = Calls::default();
        let ask = |who: usize, tool: &'static str, arguments: Value| {
            let (state, calls, asker) = (state.clone(), &calls, caller(&users, who));
            async move { call(&state, &asker, calls, tool, &arguments).await }
        };
        // Nothing said yet: the time in UTC, and that the zone is not known.
        let unknown = ask(0, "time", json!({})).await.unwrap();
        assert!(unknown["time_zone"].is_null() && unknown["utc"].as_str().unwrap().ends_with(", UTC"), "{unknown}");
        let tell_as =
            |who: &polybius_protocol::User, said: Whereabouts| tell(State(state.clone()), CurrentUser(who.clone()), Json(said));
        let bad = Whereabouts { time_zone: Some("Nowhere/Atlantis".into()), ..Default::default() };
        assert!(matches!(tell_as(ada, bad).await, Err(ApiError::BadRequest(_))));
        let off_earth = Whereabouts { latitude: Some(95.0), longitude: Some(0.0), ..Default::default() };
        assert!(matches!(tell_as(ada, off_earth).await, Err(ApiError::BadRequest(_))));
        let said = Whereabouts {
            time_zone: Some("Europe/Brussels".into()),
            latitude: Some(50.846_77),
            longitude: Some(4.352_47),
            accuracy: Some(20.0),
            ..Default::default()
        };
        let kept = tell_as(ada, said).await.unwrap().0;
        assert_eq!((kept.latitude, kept.longitude, kept.accuracy), (Some(50.85), Some(4.35), Some(1000.0)));
        let _ = tell_as(bo, Whereabouts { time_zone: Some("Asia/Shanghai".into()), ..Default::default() }).await.unwrap();
        // Each one's time, for anyone; an agent has none.
        let ada_time = ask(1, "time", json!({ "party": "@ada" })).await.unwrap();
        assert_eq!(ada_time["time_zone"], "Europe/Brussels");
        assert!(ada_time["now"].as_str().unwrap().ends_with("UTC+1") || ada_time["now"].as_str().unwrap().ends_with("UTC+2"));
        let own = ask(1, "time", json!({})).await.unwrap();
        assert!(own["now"].as_str().unwrap().ends_with("UTC+8"), "{own}");
        assert!(ask(0, "time", json!({ "party": "@claude" })).await.is_err());
        // The location: the asker's own only.
        let place = ask(0, "location", json!({})).await.unwrap();
        assert_eq!((place["latitude"].as_f64(), place["longitude"].as_f64()), (Some(50.85), Some(4.35)));
        let none = ask(1, "location", json!({})).await.unwrap();
        assert!(none["location"].is_null() && none["time_zone"] == "Asia/Shanghai", "{none}");
        // Told it may not know it: forgotten; the zone stays.
        let _ = tell_as(ada, Whereabouts { no_location: true, ..Default::default() }).await.unwrap();
        let gone = ask(0, "location", json!({})).await.unwrap();
        assert!(gone["location"].is_null() && gone["time_zone"] == "Europe/Brussels", "{gone}");
        // A profile says the time too.
        let profile = ask(1, "profile", json!({ "party": "@ada" })).await.unwrap();
        assert_eq!(profile["time"]["time_zone"], "Europe/Brussels");
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn a_place_is_rounded() {
        assert!((rounded(50.846_77) - 50.85).abs() < 1e-9);
        assert!((rounded(4.352_47) - 4.35).abs() < 1e-9);
    }
}
