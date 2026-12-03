//! The channels' order, which the admin sets for everyone: each person sees their own channels in it, in the admin's
//! relative order. It is kept in the setting `channel_order`, the channels' ids separated by commas. A channel made
//! goes at its end, as does one brought back from the archive; an archived or deleted one leaves it. Until the admin
//! first sets it, and for a channel it misses, the channels follow their names, as they did before there was an order.
//!
//! The admin drags a channel to its new place in the sidebar (or moves it up or down in its settings), and the client
//! sends its own channels in their new order (`PUT /api/channels/order`): they take the places they held among all
//! the channels, in their new order, and the others (those the admin is not in) stay where they were. Each person
//! then hears their own channels in the new order (`Event::ChannelOrder`), as does someone joining a channel, before
//! the channel itself, so it lands in its place.

use std::collections::{HashMap, HashSet};

use axum::{Json, extract::State};
use polybius_protocol::{ChannelOrder, Event, Id, Kind, Named, OldId, User};

use crate::{
    AppState,
    auth::CurrentUser,
    db::{Db, RowIds, set_setting, setting},
    error::{ApiError, ApiResult, to_completion},
};

/// The setting that keeps the order.
const SETTING: &str = "channel_order";

/// Held while the order is read and written again, so two changes (a channel made while the admin drags another)
/// never lose one another.
static CHANGING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The channels a kept order lists, in order, by their identifiers or the numbers they had (anything else in it is
/// skipped).
fn parse(raw: &str) -> Vec<Id> {
    raw.split(',').filter_map(|id| Named::parse(id.trim())).map(|named| named.id(Kind::Channel)).collect()
}

/// An order as it is kept.
fn format(order: &[Id]) -> String {
    order.iter().map(Id::to_string).collect::<Vec<_>>().join(",")
}

/// The order of the channels there are (`by_name`, by their names): those `kept` lists, in its order, then the others,
/// by their names.
fn arrange(kept: &[Id], by_name: &[Id]) -> Vec<Id> {
    let there: HashSet<Id> = by_name.iter().copied().collect();
    let mut seen = HashSet::new();
    let mut order: Vec<Id> = kept.iter().copied().filter(|id| there.contains(id) && seen.insert(*id)).collect();
    order.extend(by_name.iter().copied().filter(|id| !seen.contains(id)));
    order
}

/// Where `moved` (some of the channels of `order`, in a new order) puts them: in the places they held, in their new
/// order; the others stay where they were.
fn merge(order: &[Id], moved: &[Id]) -> Vec<Id> {
    let moving: HashSet<Id> = moved.iter().copied().collect();
    let mut next = moved.iter().copied();
    order.iter().map(|id| if moving.contains(id) { next.next().unwrap_or(*id) } else { *id }).collect()
}

/// The channels there are (not the archived ones), by their names: the order before the admin sets one.
async fn by_name(db: &Db) -> ApiResult<Vec<Id>> {
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            "SELECT id, COALESCE(NULLIF(display_name, ''), name) AS shown FROM channels
             WHERE kind = 'channel' AND archived_at IS NULL ORDER BY lower(shown), id",
            (),
        )
        .await?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next().await? {
        ids.push(row.id(0)?);
    }
    Ok(ids)
}

/// Every channel of the workspace (the archived ones aside), in order.
pub async fn order(db: &Db) -> ApiResult<Vec<Id>> {
    let kept = setting(db, SETTING).await?.map(|raw| parse(&raw)).unwrap_or_default();
    Ok(arrange(&kept, &by_name(db).await?))
}

/// The channels each party is in (direct conversations too: the order skips them).
async fn memberships(db: &Db) -> ApiResult<HashMap<OldId, HashSet<Id>>> {
    let conn = db.conn().await;
    let mut rows = conn.query("SELECT user_id, channel_id FROM members", ()).await?;
    let mut all: HashMap<OldId, HashSet<Id>> = HashMap::new();
    while let Some(row) = rows.next().await? {
        all.entry(row.get(0)?).or_default().insert(row.id(1)?);
    }
    Ok(all)
}

/// The channels `user` is in, in order.
pub async fn order_for(db: &Db, user: OldId) -> ApiResult<Vec<Id>> {
    let mut theirs = memberships(db).await?.remove(&user).unwrap_or_default();
    Ok(order(db).await?.into_iter().filter(|id| theirs.remove(id)).collect())
}

/// Tells each of `users` their own channels in order (before a channel they join, so it lands in its place).
pub async fn tell(state: &AppState, users: impl IntoIterator<Item = OldId>) -> ApiResult<()> {
    let order = order(&state.db).await?;
    let memberships = memberships(&state.db).await?;
    for user in users {
        let theirs = memberships.get(&user);
        let order = order.iter().copied().filter(|id| theirs.is_some_and(|t| t.contains(id))).collect();
        state.live.send(Some(vec![user]), Event::ChannelOrder(ChannelOrder { order }));
    }
    Ok(())
}

/// Says what went wrong with the order, without failing what changed the channel: the order only places it.
fn logged(done: ApiResult<()>, what: &str) {
    if let Err(e) = done {
        tracing::error!("The channels' order could not {what}: {e:?}");
    }
}

/// Puts the channel `id` at the end of the order (a channel just made, or brought back from the archive), and tells
/// `members` (those in it) their channels in the new order.
pub async fn put_last(state: &AppState, id: Id, members: &[OldId]) {
    let moved = async {
        let _changing = CHANGING.lock().await;
        let mut order = order(&state.db).await?;
        order.retain(|other| *other != id);
        order.push(id);
        set_setting(&state.db, SETTING, Some(&format(&order))).await
    }
    .await;
    logged(moved, "take a channel in");
    logged(tell(state, members.iter().copied()).await, "be told");
}

/// Takes the channel `id` out of the order (archived or deleted): brought back, it goes at the end.
pub async fn take_out(db: &Db, id: Id) {
    let taken = async {
        let _changing = CHANGING.lock().await;
        let Some(raw) = setting(db, SETTING).await? else { return Ok(()) };
        let kept = parse(&raw);
        if !kept.contains(&id) {
            return Ok(());
        }
        let order: Vec<Id> = kept.into_iter().filter(|other| *other != id).collect();
        set_setting(db, SETTING, Some(&format(&order))).await
    }
    .await;
    logged(taken, "let a channel go");
}

/// Moves the channels `moved` (in their new order) into the places they held, as the admin `me`, and tells everyone
/// their channels in the new order. Answers the admin's channels in order.
pub async fn reorder(state: &AppState, me: &User, moved: &[Id]) -> ApiResult<Vec<Id>> {
    crate::access::require_role(me, polybius_protocol::access::Act::OrderChannels)?;
    {
        let _changing = CHANGING.lock().await;
        let order = order(&state.db).await?;
        let mut seen = HashSet::new();
        for id in moved {
            if !order.contains(id) {
                return Err(ApiError::BadRequest("One of these channels does not exist, or is archived.".into()));
            }
            if !seen.insert(*id) {
                return Err(ApiError::BadRequest("A channel comes up twice in the order.".into()));
            }
        }
        set_setting(&state.db, SETTING, Some(&format(&merge(&order, moved)))).await?;
    }
    let everyone: Vec<OldId> = crate::auth::all_users(&state.db).await?.into_iter().map(|u| u.id).collect();
    tell(state, everyone).await?;
    tracing::info!("{} reordered the channels", me.username);
    order_for(&state.db, me.id).await
}

/// `PUT /api/channels/order`: the admin sets the channels' order, for everyone.
pub async fn set(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Json(form): Json<ChannelOrder>,
) -> ApiResult<Json<ChannelOrder>> {
    to_completion(async move { Ok(Json(ChannelOrder { order: reorder(&state, &me, &form.order).await? })) }).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::make_channel;

    #[test]
    fn a_kept_order_places_the_channels_and_the_others_follow_by_name() {
        use crate::ids::c;
        // Nothing kept: by name.
        assert_eq!(arrange(&[], &[c(3), c(1), c(2)]), [c(3), c(1), c(2)]);
        // A channel gone, one twice, one not kept yet.
        assert_eq!(arrange(&[c(2), c(9), c(3), c(2)], &[c(3), c(1), c(2)]), [c(2), c(3), c(1)]);
        // Kept as the numbers they had, or as their identifiers.
        assert_eq!(parse(&format!(" 4,x,{},,6 ", c(5))), [c(4), c(5), c(6)]);
        assert_eq!(format(&[c(4), c(5), c(6)]), format!("{},{},{}", c(4), c(5), c(6)));
    }

    #[test]
    fn channels_moved_take_the_places_they_held() {
        use crate::ids::c;
        assert_eq!(merge(&[c(1), c(2), c(3), c(4)], &[c(3), c(1), c(2), c(4)]), [c(3), c(1), c(2), c(4)]);
        // The admin is not in 2 and 4: they stay where they were.
        assert_eq!(merge(&[c(1), c(2), c(3), c(4), c(5)], &[c(5), c(3), c(1)]), [c(5), c(2), c(3), c(4), c(1)]);
        assert_eq!(merge(&[c(1), c(2), c(3)], &[]), [c(1), c(2), c(3)]);
    }

    /// What each party heard of the order, by whom.
    fn heard(events: &[(Option<Vec<OldId>>, Event)]) -> Vec<(OldId, Vec<Id>)> {
        events
            .iter()
            .filter_map(|(to, e)| match (to.as_deref(), e) {
                (Some([to]), Event::ChannelOrder(order)) => Some((*to, order.order.clone())),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn the_admin_orders_the_channels_for_everyone() {
        let (state, data, users) = crate::deploy::tests::people("channel-order").await;
        let (ada, bo, cy) = (&users[0], &users[1], &users[2]);
        let zed = make_channel(&state, ada, "Zed", "", None, vec![bo.id]).await.unwrap().id;
        let alpha = make_channel(&state, ada, "Alpha", "", None, vec![bo.id, cy.id]).await.unwrap().id;
        // Made one after the other: each goes at the end, not by its name.
        assert_eq!(order(&state.db).await.unwrap(), [zed, alpha]);
        let mid = make_channel(&state, ada, "Mid", "", None, vec![cy.id]).await.unwrap().id;
        assert_eq!(order(&state.db).await.unwrap(), [zed, alpha, mid]);
        assert_eq!(order_for(&state.db, bo.id).await.unwrap(), [zed, alpha]);
        assert_eq!(order_for(&state.db, cy.id).await.unwrap(), [alpha, mid]);

        // Only the admin sets it, with channels there are, each once.
        assert!(matches!(reorder(&state, bo, &[alpha, zed]).await, Err(ApiError::Forbidden(_))));
        assert!(matches!(reorder(&state, ada, &[alpha, crate::ids::c(999)]).await, Err(ApiError::BadRequest(_))));
        assert!(matches!(reorder(&state, ada, &[alpha, alpha]).await, Err(ApiError::BadRequest(_))));
        let mut events = state.live.listen();
        assert_eq!(reorder(&state, ada, &[mid, zed, alpha]).await.unwrap(), [mid, zed, alpha]);
        // Everyone hears their own channels in it, and only theirs.
        let told = heard(&events.drain());
        assert!(told.contains(&(ada.id, vec![mid, zed, alpha])));
        assert!(told.contains(&(bo.id, vec![zed, alpha])));
        assert!(told.contains(&(cy.id, vec![mid, alpha])));
        let Json(workspace) = crate::chat::workspace(State(state.clone()), CurrentUser(cy.clone())).await.unwrap();
        assert_eq!(workspace.channel_order, [mid, alpha]);

        // Joining a channel, one hears the order first, so it lands in its place.
        let channel = crate::chat::channel_by_id(&state.db, zed).await.unwrap().unwrap();
        crate::chat::add_member(&state, channel, cy.id).await.unwrap();
        let events = events.drain();
        let told = events.iter().position(|(to, e)| {
            *to == Some(vec![cy.id]) && *e == Event::ChannelOrder(ChannelOrder { order: vec![mid, zed, alpha] })
        });
        let joined = events.iter().position(|(_, e)| matches!(e, Event::ChannelUpdated(c) if c.id == zed));
        assert!(told.unwrap() < joined.unwrap());

        // Archived, a channel leaves the order; brought back, it comes at the end.
        crate::archive::archive(&state, ada, mid).await.unwrap();
        assert_eq!(order(&state.db).await.unwrap(), [zed, alpha]);
        crate::archive::unarchive(&state, ada, mid, &[]).await.unwrap();
        assert_eq!(order(&state.db).await.unwrap(), [zed, alpha, mid]);
        crate::archive::delete(&state, ada, zed).await.unwrap();
        assert_eq!(order(&state.db).await.unwrap(), [alpha, mid]);
        assert_eq!(setting(&state.db, SETTING).await.unwrap().as_deref(), Some(format(&[alpha, mid]).as_str()));
        drop(state);
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[tokio::test]
    async fn a_workspace_from_before_keeps_its_channels_by_name_until_the_admin_orders_them() {
        let (state, data, users) = crate::deploy::tests::people("channel-order-before").await;
        let ada = &users[0];
        state
            .db
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO channels (id, kind, name, display_name, created_by, created_at)
                 VALUES ('{}', 'channel', 'web', 'Web', 1, 0), ('{}', 'channel', 'apps', 'Apps', 1, 0),
                        ('{}', 'direct', '', '', 1, 0);",
                crate::ids::c(1),
                crate::ids::c(2),
                crate::ids::c(3),
            ))
            .await
            .unwrap();
        let ids = by_name(&state.db).await.unwrap();
        assert_eq!(ids.len(), 2);
        let (apps, web) = (ids[0], ids[1]);
        assert_eq!(order(&state.db).await.unwrap(), [apps, web]);
        // A channel made then goes after them.
        let new = make_channel(&state, ada, "Art", "", None, Vec::new()).await.unwrap().id;
        assert_eq!(order(&state.db).await.unwrap(), [apps, web, new]);
        drop(state);
        std::fs::remove_dir_all(&data).unwrap();
    }
}
