//! Each person's devices, as Polybius knows them. Every browser a person uses keeps an id of its own (random, in its
//! storage) and says, as its live connection opens, that id, its kind (a phone, a laptop or a desktop), a name guessed
//! for it ("iPhone", "Mac") and how it shows Polybius (the theme and the mode chosen there, and whether it shows dark);
//! it says again when that changes. The server keeps a record of each (`devices`): the name and the kind it was first
//! seen with, which only its person changes afterwards (renamed, or said to be a desktop, from the settings), how it
//! shows Polybius, when it was first seen and when it was last used. Anyone signed in sees a person's devices on their
//! profile (`GET /api/parties/{id}/devices`), with whether each is open now; the person renames, sets the kind of, and
//! forgets their own (`PATCH` and `DELETE /api/me/devices/{id}`). A device forgotten comes back if it connects again.
//! Agents have none. Each change is told to everyone (`Event::DevicesChanged`), who read the list again if they show it.

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use polybius_protocol::{Appearance, Device, EditDevice, Event, Id, KnownDevice, Mode, Presence, Theme, Timestamp};

use crate::{
    AppState,
    auth::{CurrentUser, user_by_id},
    db::Db,
    error::{ApiError, ApiResult},
    presence::OpenOn,
};

/// The most devices kept for one person: past it, the one used longest ago is forgotten.
pub const MAX_DEVICES: usize = 50;

/// What a page says of its device as its live connection opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    pub key: String,
    pub kind: Device,
    pub name: String,
    pub appearance: Appearance,
}

/// Whether a device's id, as a browser keeps it, is one: 8 to 64 letters, digits, `-` or `_`.
pub fn valid_key(key: &str) -> bool {
    (8..=64).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

impl Seen {
    /// What a page said as it connected, if it named its device (a page too old to do so names none).
    pub fn from_opening(
        key: Option<&str>,
        kind: Device,
        name: Option<&str>,
        theme: Option<&str>,
        mode: Option<&str>,
        dark: bool,
    ) -> Option<Self> {
        let key = key.filter(|k| valid_key(k))?.to_owned();
        let name = name.and_then(|n| polybius_protocol::clean_device_name(n).ok()).unwrap_or_else(|| kind.label().to_owned());
        let theme = theme.and_then(Theme::of_id).unwrap_or_default();
        let mode = mode.map(Mode::of_id).unwrap_or_default();
        Some(Self { key, kind, name, appearance: Appearance { theme, mode, dark } })
    }
}

/// A device's record as it is kept: its id, whose it is, its key, name and kind, how it shows Polybius, and when it was
/// first seen and last used.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Row {
    id: Id,
    key: String,
    name: String,
    kind: Device,
    appearance: Appearance,
    first_seen: Timestamp,
    last_active: Timestamp,
}

const COLUMNS: &str = "id, key, name, kind, theme, mode, dark, first_seen, last_active";

fn row_of(row: &turso::Row) -> ApiResult<Row> {
    let (theme, mode, kind): (String, String, String) = (row.get(4)?, row.get(5)?, row.get(3)?);
    Ok(Row {
        id: row.get(0)?,
        key: row.get(1)?,
        name: row.get(2)?,
        kind: Device::named(Some(&kind)),
        appearance: Appearance {
            theme: Theme::of_id(&theme).unwrap_or_default(),
            mode: Mode::of_id(&mode),
            dark: row.get::<i64>(6)? != 0,
        },
        first_seen: row.get(7)?,
        last_active: row.get(8)?,
    })
}

/// A person's devices, as kept.
async fn rows(db: &Db, user: Id) -> ApiResult<Vec<Row>> {
    let conn = db.conn().await;
    let mut rows = conn.query(&format!("SELECT {COLUMNS} FROM devices WHERE user_id = ?1"), [user]).await?;
    let mut list = Vec::new();
    while let Some(row) = rows.next().await? {
        list.push(row_of(&row)?);
    }
    Ok(list)
}

/// One of a person's devices, as kept, if it is theirs.
async fn row(db: &Db, user: Id, id: Id) -> ApiResult<Option<Row>> {
    let conn = db.conn().await;
    let mut rows = conn.query(&format!("SELECT {COLUMNS} FROM devices WHERE id = ?1 AND user_id = ?2"), (id, user)).await?;
    Ok(match rows.next().await? {
        Some(row) => Some(row_of(&row)?),
        None => None,
    })
}

/// A page of `user`'s opened on the device it describes: its record is made the first time (with the kind and the
/// name it says), else it keeps the name and the kind it has and takes how the page shows Polybius. Returns the device
/// the connection is open on, as its record says. Past `MAX_DEVICES`, the one used longest ago is forgotten.
pub async fn seen(db: &Db, user: Id, seen: &Seen, now: Timestamp) -> ApiResult<OpenOn> {
    let Appearance { theme, mode, dark } = seen.appearance;
    let conn = db.conn().await;
    let mut found =
        conn.query("SELECT id, name, kind FROM devices WHERE user_id = ?1 AND key = ?2", (user, seen.key.as_str())).await?;
    let known = match found.next().await? {
        Some(row) => Some((row.get::<Id>(0)?, row.get::<String>(1)?, row.get::<String>(2)?)),
        None => None,
    };
    drop(found);
    if let Some((id, name, kind)) = known {
        conn.execute(
            "UPDATE devices SET theme = ?2, mode = ?3, dark = ?4, last_active = MAX(last_active, ?5) WHERE id = ?1",
            (id, theme.id(), mode.id(), i64::from(dark), now),
        )
        .await?;
        return Ok(OpenOn { id: Some(id), kind: Device::named(Some(&kind)), name });
    }
    conn.execute(
        "INSERT INTO devices (user_id, key, name, kind, theme, mode, dark, first_seen, last_active)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
        (user, seen.key.as_str(), seen.name.as_str(), seen.kind.as_str(), theme.id(), mode.id(), i64::from(dark), now),
    )
    .await?;
    let id = conn.last_insert_rowid();
    // (Many browsers, or a page making up ids, never grow the list past its bound.)
    let mut extra = conn
        .query(
            "SELECT id FROM devices WHERE user_id = ?1 ORDER BY last_active DESC, id DESC LIMIT -1 OFFSET ?2",
            (user, i64::try_from(MAX_DEVICES).unwrap_or(i64::MAX)),
        )
        .await?;
    let mut old = Vec::new();
    while let Some(row) = extra.next().await? {
        old.push(row.get::<Id>(0)?);
    }
    drop(extra);
    for gone in old {
        conn.execute("DELETE FROM devices WHERE id = ?1", [gone]).await?;
    }
    Ok(OpenOn { id: Some(id), kind: seen.kind, name: seen.name.clone() })
}

/// A device shows Polybius another way (its theme, its mode, or dark or light): says whether its record changed.
pub async fn appearance(db: &Db, user: Id, id: Id, appearance: Appearance) -> ApiResult<bool> {
    let Appearance { theme, mode, dark } = appearance;
    let changed = db
        .conn()
        .await
        .execute(
            "UPDATE devices SET theme = ?3, mode = ?4, dark = ?5
             WHERE id = ?1 AND user_id = ?2 AND (theme <> ?3 OR mode <> ?4 OR dark <> ?5)",
            (id, user, theme.id(), mode.id(), i64::from(dark)),
        )
        .await?;
    Ok(changed > 0)
}

/// Stores when devices were last used (never earlier than what is stored; a device forgotten stays so).
pub async fn used(db: &Db, uses: &[(Id, Timestamp)]) {
    if uses.is_empty() {
        return;
    }
    let conn = db.conn().await;
    for (id, at) in uses {
        let stored = conn.execute("UPDATE devices SET last_active = ?2 WHERE id = ?1 AND last_active < ?2", (*id, *at)).await;
        if let Err(e) = stored {
            tracing::warn!("Could not store when device {id} was last used: {e}");
        }
    }
}

/// A device as it is told: open or not now (from who is here), when it was last used (now, while in use), and its key
/// only to its own person.
fn told(state: &AppState, row: Row, mine: bool, now: Timestamp) -> KnownDevice {
    let open = state.live.track(|tracker| tracker.device(row.id, now));
    let (presence, last_active) = match open {
        Some((presence, used_at)) => (presence, row.last_active.max(used_at)),
        None => (Presence::Offline, row.last_active),
    };
    KnownDevice {
        id: row.id,
        name: row.name,
        kind: row.kind,
        appearance: row.appearance,
        first_seen: row.first_seen,
        last_active,
        presence,
        key: mine.then_some(row.key),
    }
}

/// Tells everyone that a person's devices changed.
pub fn tell_changed(state: &AppState, user_id: Id) {
    state.live.send_all(Event::DevicesChanged { user_id });
}

/// `GET /api/parties/{id}/devices`: a person's devices, for anyone signed in (as their profile is), the one used last
/// first. None for an agent.
pub async fn list(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
) -> ApiResult<Json<Vec<KnownDevice>>> {
    let party = user_by_id(&state.db, id).await?.ok_or_else(|| ApiError::NotFound("There is no such party.".into()))?;
    if party.is_agent {
        return Ok(Json(Vec::new()));
    }
    let now = crate::db::now();
    let mut list: Vec<KnownDevice> =
        rows(&state.accounts, party.id).await?.into_iter().map(|row| told(&state, row, me.id == party.id, now)).collect();
    list.sort_by(|a, b| b.last_active.cmp(&a.last_active).then(b.id.cmp(&a.id)));
    Ok(Json(list))
}

/// `PATCH /api/me/devices/{id}`: renames one's device, or sets its kind. The pages open on it say so at once.
pub async fn edit(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Json(form): Json<EditDevice>,
) -> ApiResult<Json<KnownDevice>> {
    let mut device =
        row(&state.accounts, me.id, id).await?.ok_or_else(|| ApiError::NotFound("There is no such device of yours.".into()))?;
    if let Some(name) = form.name {
        device.name = polybius_protocol::clean_device_name(&name).map_err(|e| ApiError::BadRequest(e.into()))?;
    }
    if let Some(kind) = form.kind {
        device.kind = kind;
    }
    state
        .accounts
        .conn()
        .await
        .execute(
            "UPDATE devices SET name = ?3, kind = ?4 WHERE id = ?1 AND user_id = ?2",
            (id, me.id, device.name.as_str(), device.kind.as_str()),
        )
        .await?;
    let now = crate::db::now();
    let (open, changes) = state.live.track(|tracker| tracker.relabel(id, device.kind, &device.name, now));
    state.live.screens(|screens| {
        for connection in open {
            screens.kind(connection, device.kind);
        }
    });
    crate::presence::tell(&state, changes).await;
    tell_changed(&state, me.id);
    Ok(Json(told(&state, device, true, now)))
}

/// `DELETE /api/me/devices/{id}`: forgets one's device (it comes back if it connects again).
pub async fn forget(State(state): State<AppState>, CurrentUser(me): CurrentUser, Path(id): Path<Id>) -> ApiResult<StatusCode> {
    let gone = state.accounts.conn().await.execute("DELETE FROM devices WHERE id = ?1 AND user_id = ?2", (id, me.id)).await?;
    if gone == 0 {
        return Err(ApiError::NotFound("There is no such device of yours.".into()));
    }
    tell_changed(&state, me.id);
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(key: &str, kind: Device, name: &str) -> Seen {
        Seen::from_opening(Some(key), kind, Some(name), Some("clay"), Some("system"), true).unwrap()
    }

    #[test]
    fn what_a_page_says_of_its_device() {
        // No id, or one that is not one: no device of record.
        assert_eq!(Seen::from_opening(None, Device::Phone, Some("iPhone"), None, None, false), None);
        for bad in ["short", "has space in it", "ünïcödé-ünïcödé", &"x".repeat(65)] {
            assert_eq!(Seen::from_opening(Some(bad), Device::Phone, None, None, None, false), None, "{bad}");
        }
        let seen = page("abcd-1234_EFGH", Device::Phone, "  iPhone  ");
        assert_eq!(seen.name, "iPhone");
        assert_eq!(seen.appearance, Appearance { theme: Theme::Clay, mode: Mode::System, dark: true });
        // A name that is none, or too long, is the kind's; an unknown theme is the default.
        let seen = Seen::from_opening(Some("abcdefgh"), Device::Desktop, Some(" "), Some("neon"), Some("dim"), false).unwrap();
        assert_eq!((seen.name.as_str(), seen.appearance.theme, seen.appearance.mode), ("Desktop", Theme::Mono, Mode::System));
        let long = "n".repeat(41);
        assert_eq!(
            Seen::from_opening(Some("abcdefgh"), Device::Laptop, Some(&long), None, None, false).unwrap().name,
            "Laptop"
        );
    }

    #[test]
    fn the_appearance_is_told_apart_from_other_signals() {
        use polybius_protocol::{ActivitySignal, AppearanceSignal, DraftSignal, ViewingSignal};
        let text = r#"{"appearance":{"theme":"clay","mode":"dark","dark":true}}"#;
        let appearance = Appearance { theme: Theme::Clay, mode: Mode::Dark, dark: true };
        assert_eq!(serde_json::from_str::<AppearanceSignal>(text).ok(), Some(AppearanceSignal { appearance }));
        assert!(serde_json::from_str::<ActivitySignal>(text).is_err());
        assert!(serde_json::from_str::<DraftSignal>(text).is_err());
        assert!(serde_json::from_str::<ViewingSignal>(text).is_err());
        assert!(serde_json::from_str::<AppearanceSignal>(r#"{"viewing":12}"#).is_err());
    }

    #[tokio::test]
    async fn devices_are_kept_named_and_forgotten() {
        let (state, data, users) = crate::deploy::tests::people("devices").await;
        let (ada, bo, claude) = (&users[0], &users[1], &users[3]);
        let ask = |viewer: &polybius_protocol::User, party: Id| {
            let (state, viewer) = (state.clone(), viewer.clone());
            async move { list(State(state), CurrentUser(viewer), Path(party)).await.map(|j| j.0) }
        };

        // Bo's phone, first seen: kept with what it says.
        let phone = seen(&state.accounts, bo.id, &page("phone-key-1", Device::Phone, "iPhone"), 1_000).await.unwrap();
        assert_eq!((phone.kind, phone.name.as_str()), (Device::Phone, "iPhone"));
        let phone_id = phone.id.unwrap();
        // Seen again saying another kind and name: it keeps its own, and takes the theme.
        let mut again = page("phone-key-1", Device::Laptop, "Something");
        again.appearance.theme = Theme::Sage;
        let same = seen(&state.accounts, bo.id, &again, 2_000).await.unwrap();
        assert_eq!(same, phone);
        // The same key from another person is another device.
        let adas = seen(&state.accounts, ada.id, &page("phone-key-1", Device::Phone, "iPhone"), 2_000).await.unwrap();
        assert_ne!(adas.id, phone.id);
        let laptop = seen(&state.accounts, bo.id, &page("laptop-key-1", Device::Laptop, "Mac"), 3_000).await.unwrap();

        // Ada sees Bo's devices, the one used last first, without their keys; Bo sees his keys.
        let seen_by_ada = ask(ada, bo.id).await.unwrap();
        assert_eq!(seen_by_ada.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(), ["Mac", "iPhone"]);
        assert!(seen_by_ada.iter().all(|d| d.key.is_none() && d.presence == Presence::Offline));
        assert_eq!(seen_by_ada[1].appearance.theme, Theme::Sage);
        assert_eq!((seen_by_ada[1].first_seen, seen_by_ada[1].last_active), (1_000, 2_000));
        let own = ask(bo, bo.id).await.unwrap();
        assert_eq!(own[1].key.as_deref(), Some("phone-key-1"));
        // An agent has none; no such party.
        assert!(ask(ada, claude.id).await.unwrap().is_empty());
        assert!(matches!(ask(ada, 999).await, Err(ApiError::NotFound(_))));

        // Open on a page, used just now: online, last active now.
        let now = crate::db::now();
        state.live.track(|tracker| tracker.connect(1, bo.id, phone.clone(), now));
        let open = ask(ada, bo.id).await.unwrap();
        let open_phone = open.iter().find(|d| d.id == phone_id).unwrap();
        assert_eq!((open_phone.presence, open_phone.last_active), (Presence::Online, now));
        // Its appearance changes, once.
        let dark = Appearance { theme: Theme::Rose, mode: Mode::Dark, dark: true };
        assert!(appearance(&state.accounts, bo.id, phone_id, dark).await.unwrap());
        assert!(!appearance(&state.accounts, bo.id, phone_id, dark).await.unwrap());
        assert!(!appearance(&state.accounts, ada.id, phone_id, Appearance::default()).await.unwrap());

        // Bo renames it and calls it a desktop: everyone hears, and its page says so.
        let mut heard = state.live.listen();
        let form = EditDevice { name: Some(" Studio ".into()), kind: Some(Device::Desktop) };
        let Json(edited) = edit(State(state.clone()), CurrentUser(bo.clone()), Path(phone_id), Json(form)).await.unwrap();
        assert_eq!((edited.name.as_str(), edited.kind, edited.appearance), ("Studio", Device::Desktop, dark));
        let events = heard.drain();
        assert!(events.iter().any(|(to, e)| to.is_none() && *e == Event::DevicesChanged { user_id: bo.id }));
        let status = state.live.track(|tracker| tracker.status(bo.id, ada.id, crate::db::now()));
        assert_eq!(status.on, [polybius_protocol::OnDevice { kind: Device::Desktop, name: "Studio".into() }]);
        // Not a name; not one's own device.
        let bad = EditDevice { name: Some("  ".into()), kind: None };
        assert!(matches!(
            edit(State(state.clone()), CurrentUser(bo.clone()), Path(phone_id), Json(bad)).await,
            Err(ApiError::BadRequest(_))
        ));
        let theirs = EditDevice { name: Some("Mine".into()), kind: None };
        assert!(matches!(
            edit(State(state.clone()), CurrentUser(ada.clone()), Path(phone_id), Json(theirs)).await,
            Err(ApiError::NotFound(_))
        ));

        // Used later: stored, never earlier.
        used(&state.accounts, &[(laptop.id.unwrap(), 9_000), (laptop.id.unwrap(), 4_000)]).await;
        let stored = rows(&state.accounts, bo.id).await.unwrap();
        assert_eq!(stored.iter().find(|r| Some(r.id) == laptop.id).unwrap().last_active, 9_000);

        // Forgotten: gone (only by its own person), and back as new if it connects again.
        assert!(matches!(
            forget(State(state.clone()), CurrentUser(ada.clone()), Path(phone_id)).await,
            Err(ApiError::NotFound(_))
        ));
        forget(State(state.clone()), CurrentUser(bo.clone()), Path(phone_id)).await.unwrap();
        assert_eq!(rows(&state.accounts, bo.id).await.unwrap().len(), 1);
        let back = seen(&state.accounts, bo.id, &page("phone-key-1", Device::Phone, "iPhone"), 10_000).await.unwrap();
        assert_ne!(back.id, Some(phone_id));
        let _ = std::fs::remove_dir_all(data);
    }

    #[tokio::test]
    async fn the_list_stays_bounded() {
        let (state, data, users) = crate::deploy::tests::people("devices-bound").await;
        let bo = &users[1];
        for i in 0..=MAX_DEVICES {
            let key = format!("device-key-{i:03}");
            seen(&state.accounts, bo.id, &page(&key, Device::Laptop, "PC"), i64::try_from(i).unwrap()).await.unwrap();
        }
        let kept = rows(&state.accounts, bo.id).await.unwrap();
        assert_eq!(kept.len(), MAX_DEVICES);
        // The one used longest ago went.
        assert!(!kept.iter().any(|r| r.key == "device-key-000"));
        let _ = std::fs::remove_dir_all(data);
    }
}
