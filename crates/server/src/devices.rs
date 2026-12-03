//! Each person's devices, as Polybius knows them. Every browser a person uses keeps an id of its own (random, in its
//! storage) and says, as its live connection opens, that id, its kind (a phone, a laptop or a desktop), a name guessed
//! for it ("iPhone", "Mac"), its screen, whether it runs added to the home screen, and how it shows Polybius (the theme
//! and the mode chosen there, and whether it shows dark); it says again when that changes. The server keeps a record of
//! each device (`devices`) and of each browser's id (`device_keys`, several to a device): a browser new to Polybius
//! whose device looks like one of the person's (its signature, see `signature`: Safari and the home-screen app on one
//! iPhone) is taken as that device, else it is a device of its own. A device keeps the name and the kind it was first
//! seen with, which only its person changes afterwards (renamed, or said to be a desktop, from the settings), how it
//! shows Polybius (as its browser used last shows it), when it was first seen and when it was last used. Anyone signed
//! in sees a person's devices on their profile (`GET /api/parties/{id}/devices`), with whether each is open now; the
//! person renames, sets the kind of, and forgets their own (`PATCH` and `DELETE /api/me/devices/{id}`), merges one into
//! another where the signature missed (`POST /api/me/devices/{id}/merge`), or splits a browser off one taken wrongly
//! (`POST /api/me/devices/{id}/split`). A device forgotten comes back if it connects again. Agents have none. Each change
//! is told to everyone (`Event::DevicesChanged`), who read the list again if they show it.

mod signature;

use std::collections::HashMap;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use polybius_protocol::{
    Appearance, Device, DeviceBrowser, EditDevice, Event, Id, KnownDevice, MergeDevice, Mode, Presence, SplitDevice, Theme,
    Timestamp,
};
pub use signature::Hints;
use signature::Signature;

use crate::{
    AppState,
    auth::{CurrentUser, user_by_id},
    db::{Db, RowIds},
    error::{ApiError, ApiResult},
    presence::OpenOn,
};

/// The most devices kept for one person: past it, the one used longest ago is forgotten.
pub const MAX_DEVICES: usize = 50;

/// The most browsers' ids kept for one person: past it, the one seen longest ago is forgotten (its device stays).
pub const MAX_KEYS: usize = 200;

/// What a page says of its device as its live connection opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    pub key: String,
    pub kind: Device,
    pub name: String,
    pub appearance: Appearance,
    /// What its browser says of the device itself (none when the system cannot be told: it is then matched to none).
    pub signature: Option<Signature>,
    /// Which browser it is (see `signature::browser_of`).
    pub browser: &'static str,
}

/// Whether a device's id, as a browser keeps it, is one: 8 to 64 letters, digits, `-` or `_`.
pub fn valid_key(key: &str) -> bool {
    (8..=64).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

impl Seen {
    /// What a page said as it connected, if it named its device.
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
        Some(Self { key, kind, name, appearance: Appearance { theme, mode, dark }, signature: None, browser: "" })
    }

    /// With what the connection's request says of its browser and its device: its user agent and client hints, the
    /// screen the page measured, and whether it runs added to the home screen.
    pub fn looked_at(mut self, agent: &str, hints: &Hints, screen: Option<&str>, app: bool) -> Self {
        self.signature = Signature::read(self.kind, agent, hints, &self.name, screen);
        self.browser = signature::browser_of(agent, app);
        self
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
        id: row.id(0)?,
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

/// The device a browser's id (`key`) is of, if it is known: by its id among the browsers, or as a device's own id
/// (kept from before browsers were), which is then noted among its browsers.
async fn device_of_key(conn: &turso::Connection, user: Id, key: &str, now: Timestamp) -> ApiResult<Option<Id>> {
    let mut found = conn.query("SELECT device_id FROM device_keys WHERE user_id = ?1 AND key = ?2", (user, key)).await?;
    let noted = match found.next().await? {
        Some(row) => Some(row.id(0)?),
        None => None,
    };
    drop(found);
    if let Some(id) = noted {
        let mut kept = conn.query("SELECT 1 FROM devices WHERE id = ?1 AND user_id = ?2", (id, user)).await?;
        if kept.next().await?.is_some() {
            return Ok(Some(id));
        }
        drop(kept);
        // (Its device gone, the browser is new again.)
        conn.execute("DELETE FROM device_keys WHERE user_id = ?1 AND key = ?2", (user, key)).await?;
    }
    let mut found = conn.query("SELECT id, first_seen FROM devices WHERE user_id = ?1 AND key = ?2", (user, key)).await?;
    let Some(row) = found.next().await? else { return Ok(None) };
    let (id, first_seen): (Id, Timestamp) = (row.id(0)?, row.get(1)?);
    drop(found);
    conn.execute(
        "INSERT OR IGNORE INTO device_keys (user_id, key, device_id, first_seen, last_seen) VALUES (?1, ?2, ?3, ?4, ?5)",
        (user, key, id, first_seen, now),
    )
    .await?;
    Ok(Some(id))
}

/// The person's device a new browser is on, by its signature: the one used last of those whose browsers (or, for a
/// device none of whose browsers said it yet, its kind and the name its page guessed) give the same device.
async fn twin_of(conn: &turso::Connection, user: Id, signature: &Signature) -> ApiResult<Option<Id>> {
    // (Each device with when it was last used and what it says of itself: its browsers' signatures, else its record's.)
    let mut known: Vec<(Id, Timestamp, Vec<Signature>, Device, String)> = Vec::new();
    let mut rows = conn.query("SELECT id, last_active, kind, name FROM devices WHERE user_id = ?1", [user]).await?;
    while let Some(row) = rows.next().await? {
        let kind: String = row.get(2)?;
        known.push((row.id(0)?, row.get(1)?, Vec::new(), Device::named(Some(&kind)), row.get(3)?));
    }
    drop(rows);
    let mut rows = conn.query("SELECT device_id, signature FROM device_keys WHERE user_id = ?1", [user]).await?;
    while let Some(row) = rows.next().await? {
        let (device, text): (Id, String) = (row.id(0)?, row.get(1)?);
        if let (Some(entry), Some(said)) = (known.iter_mut().find(|k| k.0 == device), Signature::parse(&text)) {
            entry.2.push(said);
        }
    }
    drop(rows);
    let twin = known
        .into_iter()
        .filter(|(_, _, said, kind, name)| {
            if said.is_empty() {
                Signature::of_record(*kind, name).is_some_and(|record| record.same_device(signature))
            } else {
                said.iter().any(|said| said.same_device(signature))
            }
        })
        .max_by(|(a, a_active, ..), (b, b_active, ..)| a_active.cmp(b_active).then_with(|| crate::ids::fixed_order(a, b)));
    Ok(twin.map(|(id, ..)| id))
}

/// The device `user`'s browser `key` is on, as its record says now (none for a key not known, or none given).
pub async fn sent_from(db: &Db, user: Id, key: &str) -> Option<polybius_protocol::SentFrom> {
    if !valid_key(key) {
        return None;
    }
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            "SELECT d.kind, d.name FROM device_keys k JOIN devices d ON d.id = k.device_id WHERE k.user_id = ?1 AND k.key = ?2",
            (user, key),
        )
        .await
        .ok()?;
    let row = rows.next().await.ok()??;
    let kind: String = row.get(0).ok()?;
    Some(polybius_protocol::SentFrom { kind: Device::named(Some(&kind)), name: row.get(1).ok()? })
}

/// A page of `user`'s opened on the device it describes: a browser already known is on its device; a new one whose
/// device looks like one of the person's (see `signature`) is noted as one of its browsers; else a record is made for
/// it (with the kind and the name it says). A device keeps the name and the kind it has, and takes how the page shows
/// Polybius. Returns the device the connection is open on, as its record says. Past `MAX_DEVICES`, the one used longest
/// ago is forgotten; past `MAX_KEYS`, the browser seen longest ago.
pub async fn seen(db: &Db, user: Id, seen: &Seen, now: Timestamp) -> ApiResult<OpenOn> {
    let Appearance { theme, mode, dark } = seen.appearance;
    let key = seen.key.as_str();
    let said = seen.signature.as_ref().map(Signature::text).unwrap_or_default();
    let conn = db.conn().await;
    let (known, new_browser) = match device_of_key(&conn, user, key, now).await? {
        Some(id) => {
            // (What it says of itself now is kept, unless it says nothing.)
            conn.execute(
                "UPDATE device_keys SET last_seen = MAX(last_seen, ?3),
                 browser = CASE WHEN ?4 = '' THEN browser ELSE ?4 END, signature = CASE WHEN ?5 = '' THEN signature ELSE ?5 END
                 WHERE user_id = ?1 AND key = ?2",
                (user, key, now, seen.browser, said.as_str()),
            )
            .await?;
            (Some(id), false)
        }
        None => match seen.signature.as_ref() {
            Some(signature) => (twin_of(&conn, user, signature).await?, true),
            None => (None, true),
        },
    };
    if let Some(id) = known {
        if new_browser {
            conn.execute(
                "INSERT OR REPLACE INTO device_keys (user_id, key, device_id, browser, signature, first_seen, last_seen)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                (user, key, id, seen.browser, said.as_str(), now),
            )
            .await?;
        }
        conn.execute(
            "UPDATE devices SET theme = ?2, mode = ?3, dark = ?4, last_active = MAX(last_active, ?5) WHERE id = ?1",
            (id, theme.id(), mode.id(), i64::from(dark), now),
        )
        .await?;
        let mut found = conn.query("SELECT name, kind FROM devices WHERE id = ?1", [id]).await?;
        let row = found.next().await?.ok_or_else(|| ApiError::NotFound("There is no such device of yours.".into()))?;
        let (name, kind): (String, String) = (row.get(0)?, row.get(1)?);
        drop(found);
        bound_keys(&conn, user).await?;
        return Ok(OpenOn { id: Some(id), kind: Device::named(Some(&kind)), name, key: Some(seen.key.clone()) });
    }
    let id = crate::ids::new();
    conn.execute(
        "INSERT INTO devices (id, user_id, key, name, kind, theme, mode, dark, first_seen, last_active)
         VALUES (?9, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
        (user, key, seen.name.as_str(), seen.kind.as_str(), theme.id(), mode.id(), i64::from(dark), now, id),
    )
    .await?;
    conn.execute(
        "INSERT OR REPLACE INTO device_keys (user_id, key, device_id, browser, signature, first_seen, last_seen)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
        (user, key, id, seen.browser, said.as_str(), now),
    )
    .await?;
    // (Many browsers, or a page making up ids, never grow the list past its bound.)
    let mut extra = conn
        .query(
            "SELECT id FROM devices WHERE user_id = ?1 ORDER BY last_active DESC, id DESC LIMIT -1 OFFSET ?2",
            (user, i64::try_from(MAX_DEVICES).unwrap_or(i64::MAX)),
        )
        .await?;
    let mut old = Vec::new();
    while let Some(row) = extra.next().await? {
        old.push(row.id(0)?);
    }
    drop(extra);
    for gone in old {
        conn.execute("DELETE FROM devices WHERE id = ?1", [gone]).await?;
        conn.execute("DELETE FROM device_keys WHERE device_id = ?1", [gone]).await?;
    }
    bound_keys(&conn, user).await?;
    Ok(OpenOn { id: Some(id), kind: seen.kind, name: seen.name.clone(), key: Some(seen.key.clone()) })
}

/// Forgets a person's browsers past `MAX_KEYS`, those seen longest ago first.
async fn bound_keys(conn: &turso::Connection, user: Id) -> ApiResult<()> {
    conn.execute(
        "DELETE FROM device_keys WHERE user_id = ?1 AND key IN (SELECT key FROM device_keys WHERE user_id = ?1
         ORDER BY last_seen DESC, key DESC LIMIT -1 OFFSET ?2)",
        (user, i64::try_from(MAX_KEYS).unwrap_or(i64::MAX)),
    )
    .await?;
    Ok(())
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

/// A person's browsers, by device, each device's the one seen last first; a device none of whose browsers is noted has
/// its own id as its one browser.
async fn browsers(db: &Db, user: Id, devices: &[Row]) -> ApiResult<HashMap<Id, Vec<DeviceBrowser>>> {
    let conn = db.conn().await;
    let mut rows =
        conn.query("SELECT device_id, key, browser, first_seen, last_seen FROM device_keys WHERE user_id = ?1", [user]).await?;
    let mut by_device: HashMap<Id, Vec<DeviceBrowser>> = HashMap::new();
    while let Some(row) = rows.next().await? {
        let browser = DeviceBrowser { key: row.get(1)?, browser: row.get(2)?, first_seen: row.get(3)?, last_seen: row.get(4)? };
        by_device.entry(row.id(0)?).or_default().push(browser);
    }
    for device in devices {
        let own = || DeviceBrowser {
            key: device.key.clone(),
            browser: String::new(),
            first_seen: device.first_seen,
            last_seen: device.last_active,
        };
        by_device.entry(device.id).or_insert_with(|| vec![own()]);
    }
    for list in by_device.values_mut() {
        list.sort_by(|a, b| b.last_seen.cmp(&a.last_seen).then_with(|| a.key.cmp(&b.key)));
    }
    Ok(by_device)
}

/// A device as it is told: open or not now (from who is here), when it was last used (now, while in use), and its key
/// and browsers only to its own person (`browsers`, given only then).
fn told(state: &AppState, row: Row, browsers: Option<Vec<DeviceBrowser>>, now: Timestamp) -> KnownDevice {
    let open = state.live.track(|tracker| tracker.device(row.id, now));
    let (presence, last_active) = match open {
        Some((presence, used_at)) => (presence, row.last_active.max(used_at)),
        None => (Presence::Offline, row.last_active),
    };
    let mine = browsers.is_some();
    KnownDevice {
        id: row.id,
        name: row.name,
        kind: row.kind,
        appearance: row.appearance,
        first_seen: row.first_seen,
        last_active,
        presence,
        key: mine.then_some(row.key),
        browsers: browsers.unwrap_or_default(),
    }
}

/// One of one's devices as it is told to oneself, with its browsers.
async fn told_own(state: &AppState, user: Id, id: Id) -> ApiResult<KnownDevice> {
    let device =
        row(&state.accounts, user, id).await?.ok_or_else(|| ApiError::NotFound("There is no such device of yours.".into()))?;
    let mut all = browsers(&state.accounts, user, std::slice::from_ref(&device)).await?;
    let own = all.remove(&id).unwrap_or_default();
    Ok(told(state, device, Some(own), crate::db::now()))
}

/// Tells everyone that a person's devices changed.
pub fn tell_changed(state: &AppState, user_id: Id) {
    state.live.send_all(Event::DevicesChanged { user_id });
}

/// The pages open on device `from` (only those of the browser `key`, when given) are open on device `to` now, of its
/// kind and name: they and everyone hear so.
async fn move_pages(state: &AppState, from: Id, key: Option<&str>, to: &Row) {
    let now = crate::db::now();
    let (open, changes) = state.live.track(|tracker| tracker.repoint(from, key, to.id, to.kind, &to.name, now));
    state.live.screens(|screens| {
        for connection in open {
            screens.kind(connection, to.kind);
        }
    });
    crate::presence::tell(state, changes).await;
}

/// A person's devices as anyone sees them on their profile (no keys, no browsers), the one used last first: for the
/// agent's `profile` tool.
pub async fn of_party(state: &AppState, user: Id) -> ApiResult<Vec<KnownDevice>> {
    let now = crate::db::now();
    let mut list: Vec<KnownDevice> =
        rows(&state.accounts, user).await?.into_iter().map(|row| told(state, row, None, now)).collect();
    list.sort_by(|a, b| b.last_active.cmp(&a.last_active).then(crate::ids::fixed_order(&b.id, &a.id)));
    Ok(list)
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
    let devices = rows(&state.accounts, party.id).await?;
    let mut own = if me.id == party.id { Some(browsers(&state.accounts, party.id, &devices).await?) } else { None };
    let mut list: Vec<KnownDevice> = devices
        .into_iter()
        .map(|row| {
            let browsers = own.as_mut().map(|all| all.remove(&row.id).unwrap_or_default());
            told(&state, row, browsers, now)
        })
        .collect();
    list.sort_by(|a, b| b.last_active.cmp(&a.last_active).then(crate::ids::fixed_order(&b.id, &a.id)));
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
    Ok(Json(told_own(&state, me.id, id).await?))
}

/// `DELETE /api/me/devices/{id}`: forgets one's device, and its browsers (it comes back if it connects again).
pub async fn forget(State(state): State<AppState>, CurrentUser(me): CurrentUser, Path(id): Path<Id>) -> ApiResult<StatusCode> {
    let conn = state.accounts.conn().await;
    let gone = conn.execute("DELETE FROM devices WHERE id = ?1 AND user_id = ?2", (id, me.id)).await?;
    if gone == 0 {
        return Err(ApiError::NotFound("There is no such device of yours.".into()));
    }
    conn.execute("DELETE FROM device_keys WHERE device_id = ?1 AND user_id = ?2", (id, me.id)).await?;
    drop(conn);
    tell_changed(&state, me.id);
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/me/devices/{id}/merge`: makes one of two of one's devices that are one (where the signature missed): the
/// device it goes into keeps its name and kind and takes its browsers, the first time either was seen, the last time
/// either was used, and how the one used last shows Polybius; this one goes. The pages open on it are on the other now.
/// (The time connected is kept by kind of device, so it stays as it is.)
pub async fn merge(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Json(form): Json<MergeDevice>,
) -> ApiResult<Json<KnownDevice>> {
    if form.into == id {
        return Err(ApiError::BadRequest("A device is not merged into itself.".into()));
    }
    let missing = || ApiError::NotFound("There is no such device of yours.".into());
    let gone = row(&state.accounts, me.id, id).await?.ok_or_else(missing)?;
    let kept = row(&state.accounts, me.id, form.into).await?.ok_or_else(missing)?;
    let Appearance { theme, mode, dark } =
        if gone.last_active.cmp(&kept.last_active).then(crate::ids::fixed_order(&gone.id, &kept.id)).is_gt() {
            gone.appearance
        } else {
            kept.appearance
        };
    let conn = state.accounts.conn().await;
    for device in [&gone, &kept] {
        conn.execute(
            "INSERT OR IGNORE INTO device_keys (user_id, key, device_id, first_seen, last_seen) VALUES (?1, ?2, ?3, ?4, ?5)",
            (me.id, device.key.as_str(), device.id, device.first_seen, device.last_active),
        )
        .await?;
    }
    conn.execute("UPDATE device_keys SET device_id = ?3 WHERE user_id = ?1 AND device_id = ?2", (me.id, gone.id, kept.id))
        .await?;
    conn.execute(
        "UPDATE devices SET first_seen = ?2, last_active = ?3, theme = ?4, mode = ?5, dark = ?6 WHERE id = ?1",
        (
            kept.id,
            gone.first_seen.min(kept.first_seen),
            gone.last_active.max(kept.last_active),
            theme.id(),
            mode.id(),
            i64::from(dark),
        ),
    )
    .await?;
    conn.execute("DELETE FROM devices WHERE id = ?1", [gone.id]).await?;
    drop(conn);
    move_pages(&state, gone.id, None, &kept).await;
    tell_changed(&state, me.id);
    Ok(Json(told_own(&state, me.id, kept.id).await?))
}

/// `POST /api/me/devices/{id}/split`: one of the browsers of one's device (taken for it wrongly) becomes a device of its
/// own again, with the device's name, kind and theme to start with, and when that browser was first and last seen; the
/// device keeps its other browsers. Its pages open now are on the new device. A device with one browser has none to
/// split off.
pub async fn split(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Json(form): Json<SplitDevice>,
) -> ApiResult<Json<KnownDevice>> {
    let device =
        row(&state.accounts, me.id, id).await?.ok_or_else(|| ApiError::NotFound("There is no such device of yours.".into()))?;
    let mut all = browsers(&state.accounts, me.id, std::slice::from_ref(&device)).await?;
    let theirs = all.remove(&id).unwrap_or_default();
    let browser = theirs
        .iter()
        .find(|b| b.key == form.key)
        .cloned()
        .ok_or_else(|| ApiError::NotFound("That browser is not one of this device's.".into()))?;
    if theirs.len() < 2 {
        return Err(ApiError::BadRequest("A device with one browser has none to split off.".into()));
    }
    let Appearance { theme, mode, dark } = device.appearance;
    let conn = state.accounts.conn().await;
    // (The device's own id goes with the browser split off: it takes another of its browsers' as its own.)
    if device.key == browser.key
        && let Some(other) = theirs.iter().find(|b| b.key != browser.key)
    {
        conn.execute("UPDATE devices SET key = ?2 WHERE id = ?1", (id, other.key.as_str())).await?;
    }
    for b in &theirs {
        conn.execute(
            "INSERT OR IGNORE INTO device_keys (user_id, key, device_id, first_seen, last_seen) VALUES (?1, ?2, ?3, ?4, ?5)",
            (me.id, b.key.as_str(), id, b.first_seen, b.last_seen),
        )
        .await?;
    }
    let new_id = crate::ids::new();
    conn.execute(
        "INSERT INTO devices (id, user_id, key, name, kind, theme, mode, dark, first_seen, last_active)
         VALUES (?10, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        (
            me.id,
            browser.key.as_str(),
            device.name.as_str(),
            device.kind.as_str(),
            theme.id(),
            mode.id(),
            i64::from(dark),
            browser.first_seen,
            browser.last_seen,
            new_id,
        ),
    )
    .await?;
    conn.execute(
        "UPDATE device_keys SET device_id = ?3 WHERE user_id = ?1 AND key = ?2",
        (me.id, browser.key.as_str(), new_id),
    )
    .await?;
    drop(conn);
    let new = row(&state.accounts, me.id, new_id)
        .await?
        .ok_or_else(|| ApiError::NotFound("There is no such device of yours.".into()))?;
    move_pages(&state, id, Some(&browser.key), &new).await;
    tell_changed(&state, me.id);
    Ok(Json(told_own(&state, me.id, new_id).await?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{device, u};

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
        assert!(matches!(ask(ada, u(999)).await, Err(ApiError::NotFound(_))));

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

    const SAFARI: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) \
                          Version/18.1 Mobile/15E148 Safari/604.1";
    const IPAD: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 \
                        Safari/605.1.15";
    const CHROME_MAC: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) \
                              Chrome/131.0.0.0 Safari/537.36";

    /// A page of a browser that says its user agent (and its screen, for a computer; `app`: added to the home screen).
    fn browser(key: &str, kind: Device, name: &str, agent: &str, screen: Option<&str>, app: bool) -> Seen {
        page(key, kind, name).looked_at(agent, &Hints::default(), screen, app)
    }

    /// One's own devices as listed: each one's name with its browsers (which, and their ids).
    async fn own_list(state: &AppState, user: &polybius_protocol::User) -> Vec<(String, Vec<(String, String)>)> {
        let Json(list) = list(State(state.clone()), CurrentUser(user.clone()), Path(user.id)).await.unwrap();
        list.into_iter().map(|d| (d.name, d.browsers.into_iter().map(|b| (b.browser, b.key)).collect())).collect()
    }

    #[tokio::test]
    async fn a_new_browser_on_a_known_device_is_that_device() {
        let (state, data, users) = crate::deploy::tests::people("devices-twins").await;
        let (ada, bo, cy) = (&users[0], &users[1], &users[2]);
        let db = &state.accounts;
        let phone = |key: &str, app: bool| browser(key, Device::Phone, "iPhone", SAFARI, None, app);
        // Bo's iPhone in Safari; then Polybius added to its home screen, then removed and added again: one device.
        let safari = seen(db, bo.id, &phone("bo-safari-01", false), 1_000).await.unwrap();
        let mut app = phone("bo-app-0001", true);
        app.appearance.theme = Theme::Sage;
        let first_app = seen(db, bo.id, &app, 2_000).await.unwrap();
        let again = seen(db, bo.id, &phone("bo-app-0002", true), 3_000).await.unwrap();
        assert_eq!((first_app.id, again.id), (safari.id, safari.id));
        assert_eq!((again.key.as_deref(), again.name.as_str()), (Some("bo-app-0002"), "iPhone"));
        let listed = own_list(&state, bo).await;
        assert_eq!(listed.len(), 1);
        assert_eq!(
            listed[0].1,
            [
                ("app".into(), "bo-app-0002".into()),
                ("app".into(), "bo-app-0001".into()),
                ("safari".into(), "bo-safari-01".into())
            ]
        );
        // Safari seen again: still that device, which shows Polybius as its browser used last does.
        assert_eq!(seen(db, bo.id, &phone("bo-safari-01", false), 4_000).await.unwrap().id, safari.id);
        assert_eq!(rows(db, bo.id).await.unwrap()[0].last_active, 4_000);
        // An iPad (its page tells it from a Mac) is another device; so is Ada's iPhone, being hers.
        let ipad = seen(db, bo.id, &browser("bo-ipad-001", Device::Phone, "iPad", IPAD, None, false), 5_000).await.unwrap();
        assert_ne!(ipad.id, safari.id);
        assert_ne!(seen(db, ada.id, &phone("ada-safari-1", false), 5_000).await.unwrap().id, safari.id);

        // Computers: one Mac's browsers are one device only with the same screen; another screen is another Mac, and a
        // page that says no screen is never taken for one.
        let mac = |key: &str, agent: &str, screen: Option<&str>| browser(key, Device::Laptop, "Mac", agent, screen, false);
        let air = seen(db, bo.id, &mac("bo-mac-safari", IPAD, Some("1470x956@2")), 6_000).await.unwrap();
        assert_eq!(seen(db, bo.id, &mac("bo-mac-chrome", CHROME_MAC, Some("1470x956@2")), 6_100).await.unwrap().id, air.id);
        let pro = seen(db, bo.id, &mac("bo-pro-chrome", CHROME_MAC, Some("1512x982@2")), 6_200).await.unwrap();
        assert_ne!(pro.id, air.id);
        let unsaid = seen(db, bo.id, &mac("bo-old-chrome", CHROME_MAC, None), 6_300).await.unwrap();
        assert!(unsaid.id != air.id && unsaid.id != pro.id);
        assert_eq!(rows(db, bo.id).await.unwrap().len(), 5);

        // A phone kept from before browsers said what they are on: known by the name its page guessed, unless renamed.
        let old = seen(db, cy.id, &page("cy-old-phone", Device::Phone, "iPhone"), 7_000).await.unwrap();
        assert_eq!(seen(db, cy.id, &phone("cy-new-app-1", true), 7_100).await.unwrap().id, old.id);
        let renamed = seen(db, cy.id, &page("cy-old-ipad", Device::Phone, "iPad"), 7_200).await.unwrap();
        let form = EditDevice { name: Some("Studio tablet".into()), kind: None };
        let _ = edit(State(state.clone()), CurrentUser(cy.clone()), Path(renamed.id.unwrap()), Json(form)).await.unwrap();
        let ipad_now = seen(db, cy.id, &browser("cy-new-ipad", Device::Phone, "iPad", IPAD, None, false), 7_300).await.unwrap();
        assert!(ipad_now.id != renamed.id && ipad_now.id != old.id);
        // A device forgotten takes its browsers with it: one coming back is new (taken for a twin, if one is left).
        forget(State(state.clone()), CurrentUser(cy.clone()), Path(ipad_now.id.unwrap())).await.unwrap();
        let back = seen(db, cy.id, &browser("cy-new-ipad", Device::Phone, "iPad", IPAD, None, false), 7_400).await.unwrap();
        assert_ne!(back.id, ipad_now.id);
        let _ = std::fs::remove_dir_all(data);
    }

    #[tokio::test]
    async fn devices_are_merged_and_split_by_their_person() {
        let (state, data, users) = crate::deploy::tests::people("devices-merge").await;
        let (ada, bo) = (&users[0], &users[1]);
        let db = &state.accounts;
        // Two records of one Mac (its browsers said different screens) and a phone.
        let mac = |key: &str, screen: &str| browser(key, Device::Laptop, "Mac", CHROME_MAC, Some(screen), false);
        let first = seen(db, bo.id, &mac("bo-mac-first", "1470x956@2"), 1_000).await.unwrap();
        let mut second_page = mac("bo-mac-second", "1470x956@1");
        second_page.appearance.theme = Theme::Rose;
        let second = seen(db, bo.id, &second_page, 3_000).await.unwrap();
        let phone =
            seen(db, bo.id, &browser("bo-phone-key", Device::Phone, "iPhone", SAFARI, None, false), 2_000).await.unwrap();
        let (first_id, second_id) = (first.id.unwrap(), second.id.unwrap());
        assert_ne!(first_id, second_id);
        // The second open on a page.
        let now = crate::db::now();
        state.live.track(|tracker| tracker.connect(7, bo.id, second.clone(), now));
        let merge_into = |user: &polybius_protocol::User, id: Id, into: Id| {
            let (state, user) = (state.clone(), user.clone());
            async move { merge(State(state), CurrentUser(user), Path(id), Json(MergeDevice { into })).await.map(|j| j.0) }
        };
        // Not into itself, nor another's.
        assert!(matches!(merge_into(bo, second_id, second_id).await, Err(ApiError::BadRequest(_))));
        assert!(matches!(merge_into(ada, second_id, first_id).await, Err(ApiError::NotFound(_))));
        // Merged into the first: its name and when it was first seen, the last use and the theme of the second.
        let merged = merge_into(bo, second_id, first_id).await.unwrap();
        assert_eq!((merged.id, merged.name.as_str(), merged.first_seen), (first_id, "Mac", 1_000));
        assert_eq!(merged.appearance.theme, Theme::Rose);
        assert_eq!(merged.browsers.iter().map(|b| b.key.as_str()).collect::<Vec<_>>(), ["bo-mac-second", "bo-mac-first"]);
        // Its page is on the first now, open and in use; the second is gone, and its browser is the first's.
        assert_eq!(merged.presence, Presence::Online);
        assert_eq!(state.live.track(|tracker| tracker.device(second_id, now)), None);
        assert_eq!(rows(db, bo.id).await.unwrap().len(), 2);
        assert_eq!(seen(db, bo.id, &mac("bo-mac-second", "1470x956@1"), 4_000).await.unwrap().id, Some(first_id));

        let split_off = |user: &polybius_protocol::User, id: Id, key: &str| {
            let (state, user, key) = (state.clone(), user.clone(), key.to_owned());
            async move { split(State(state), CurrentUser(user), Path(id), Json(SplitDevice { key })).await.map(|j| j.0) }
        };
        // A device with one browser has none to split off; a browser not its own is none of it; not another's device.
        assert!(matches!(split_off(bo, phone.id.unwrap(), "bo-phone-key").await, Err(ApiError::BadRequest(_))));
        assert!(matches!(split_off(bo, first_id, "bo-phone-key").await, Err(ApiError::NotFound(_))));
        assert!(matches!(split_off(ada, first_id, "bo-mac-second").await, Err(ApiError::NotFound(_))));
        // Split off again (the device's own id, even): a device of its own, with its page, and it stays apart.
        let apart = split_off(bo, first_id, "bo-mac-first").await.unwrap();
        assert!(apart.id != first_id && apart.name == "Mac" && apart.first_seen == 1_000);
        assert_eq!(apart.browsers.iter().map(|b| b.key.as_str()).collect::<Vec<_>>(), ["bo-mac-first"]);
        assert_eq!(apart.presence, Presence::Offline);
        let stays = rows(db, bo.id).await.unwrap();
        assert_eq!(stays.iter().find(|r| r.id == first_id).unwrap().key, "bo-mac-second");
        assert_eq!(seen(db, bo.id, &mac("bo-mac-first", "1470x956@2"), 5_000).await.unwrap().id, Some(apart.id));
        assert_eq!(seen(db, bo.id, &mac("bo-mac-second", "1470x956@1"), 5_000).await.unwrap().id, Some(first_id));
        assert_eq!(state.live.track(|tracker| tracker.device(first_id, now)).map(|d| d.0), Some(Presence::Online));
        let _ = std::fs::remove_dir_all(data);
    }

    #[tokio::test]
    async fn phones_kept_twice_before_are_made_one() {
        use crate::accounts::ACCOUNT_MIGRATIONS;
        let folder = std::env::temp_dir().join(format!("polybius-device-twins-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("accounts.db").to_string_lossy().into_owned();
        // Before: Bo's iPhone three times (Safari, the home-screen app twice), his iPad, two Macs; Ada's iPhone.
        let before = Db::open_with_before(&path, ACCOUNT_MIGRATIONS, 3).await.unwrap();
        before
            .conn()
            .await
            .execute_batch(
                "INSERT INTO devices (id, user_id, key, name, kind, theme, mode, dark, first_seen, last_active)
                 VALUES (1, 2, 'bo-safari-01', 'iPhone', 'phone', 'clay', 'system', 1, 100, 500),
                        (2, 2, 'bo-app-0001', 'iPhone', 'phone', 'sage', 'dark', 1, 200, 900),
                        (3, 2, 'bo-app-0002', 'iPhone', 'phone', 'rose', 'light', 0, 300, 400),
                        (4, 2, 'bo-ipad-001', 'iPad', 'phone', 'mono', 'system', 0, 150, 600),
                        (5, 2, 'bo-mac-0001', 'Mac', 'laptop', 'mono', 'system', 0, 50, 700),
                        (6, 2, 'bo-mac-0002', 'Mac', 'laptop', 'mono', 'system', 0, 60, 800),
                        (7, 1, 'ada-safari-1', 'iPhone', 'phone', 'mono', 'system', 0, 10, 20);",
            )
            .await
            .unwrap();
        drop(before);
        let db = Db::open_with(&path, ACCOUNT_MIGRATIONS).await.unwrap();
        // One iPhone for Bo, the oldest record, used last at 900, as the one used last showed Polybius; the rest stays.
        let bos = rows(&db, u(2)).await.unwrap();
        let ids: std::collections::HashSet<Id> = bos.iter().map(|r| r.id).collect();
        assert_eq!(ids, [1, 4, 5, 6].map(crate::ids::device).into());
        let iphone = bos.iter().find(|r| r.id == device(1)).unwrap();
        assert_eq!(
            (iphone.name.as_str(), iphone.kind, iphone.first_seen, iphone.last_active),
            ("iPhone", Device::Phone, 100, 900)
        );
        assert_eq!(iphone.appearance, Appearance { theme: Theme::Sage, mode: Mode::Dark, dark: true });
        assert_eq!(rows(&db, u(1)).await.unwrap().len(), 1);
        // Each browser of the three is the iPhone's, and is known so when it connects.
        for key in ["bo-safari-01", "bo-app-0001", "bo-app-0002"] {
            assert_eq!(seen(&db, u(2), &page(key, Device::Phone, "iPhone"), 1_000).await.unwrap().id, Some(device(1)), "{key}");
        }
        assert_eq!(seen(&db, u(2), &page("bo-mac-0002", Device::Laptop, "Mac"), 1_000).await.unwrap().id, Some(device(6)));
        drop(db);
        let _ = std::fs::remove_dir_all(&folder);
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
