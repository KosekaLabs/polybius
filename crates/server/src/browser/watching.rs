//! People watching an agent's browser tabs: the list of an agent's tabs (`GET /api/browser/tabs?agent=ID`), and one tab
//! live (`GET /api/browser/tabs/{id}/live`, a WebSocket: the tab and its latest actions, a picture of its page, then each
//! picture as the browser draws it and each action as the agent does it). The heads watch every agent's tabs; anyone
//! else, the tabs an agent opened for them (working on their request). The right is checked again while one watches.

use std::time::Duration;

use axum::{
    Json, Router,
    extract::{
        Path, Query, State, WebSocketUpgrade,
        ws::{Message as WsMessage, WebSocket, rejection::WebSocketUpgradeRejection},
    },
    http::HeaderMap,
    response::{IntoResponse, Response},
    routing::get,
};
use futures_util::{SinkExt, StreamExt};
use polybius_protocol::{BrowserTab, BrowserWatch, Event, Id, Role, User, access};
use serde::Deserialize;
use tokio::sync::broadcast;

use super::Tab;
use crate::{
    AppState,
    auth::CurrentUser,
    error::{ApiError, ApiResult},
};

/// How often a watcher's right is checked again.
const CHECK_EVERY: Duration = Duration::from_secs(10);

/// Whether a person may watch a tab: a head, or the one it was opened for.
pub fn may_watch(user: &User, tab: &Tab) -> bool {
    !user.is_agent && (access::workspace_role(user) == Role::Head || tab.opened_for == Some(user.id))
}

/// Who is told an agent's tabs changed: the heads, and the one the agent works for.
pub async fn tell_changed(state: &AppState, agent: Id, asker: Id) {
    let Ok(users) = crate::auth::all_users(&state.db).await else { return };
    let mut told: Vec<Id> =
        users.iter().filter(|u| !u.is_agent && access::workspace_role(u) == Role::Head).map(|u| u.id).collect();
    if !told.contains(&asker) {
        told.push(asker);
    }
    state.live.send(Some(told), Event::BrowserTabsChanged { agent });
}

#[derive(Deserialize)]
pub struct Whose {
    agent: Option<Id>,
}

/// `GET /api/browser/tabs?agent=ID`: an agent's tabs (every agent's without it) the person may watch, most recently
/// used first.
pub async fn list(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Query(whose): Query<Whose>,
) -> ApiResult<Json<Vec<BrowserTab>>> {
    let tabs = super::all_tabs(&state.layout, whose.agent).await;
    Ok(Json(tabs.iter().filter(|t| may_watch(&me, t)).map(Tab::shown).collect()))
}

/// `GET /api/browser/tabs/{id}/live`: one tab, live, on a WebSocket (who may watch it).
pub async fn live(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<u32>,
    headers: HeaderMap,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    match super::tab(&state.layout, id).await {
        Some(tab) if may_watch(&me, &tab) => {}
        Some(_) => return ApiError::Forbidden("You may not watch this tab.".into()).into_response(),
        None => return ApiError::NotFound("This tab is closed.".into()).into_response(),
    }
    let upgrade = match upgrade {
        Ok(upgrade) => upgrade,
        Err(refused) => return refused.into_response(),
    };
    let session = crate::auth::session_hash(&state.install(), &headers).unwrap_or_default();
    upgrade.on_upgrade(move |socket| watch(socket, state, session, id))
}

/// The routes.
pub fn routes() -> Router<AppState> {
    Router::new().route("/browser/tabs", get(list)).route("/browser/tabs/{id}/live", get(live))
}

/// Whether the session (by its token's hash) is still open, and its person may still watch the tab (still open).
async fn still_watching(state: &AppState, session: &str, id: u32) -> bool {
    match (crate::auth::session_person(state, session).await, super::tab(&state.layout, id).await) {
        (Ok(Some(user)), Some(tab)) => may_watch(&user, &tab),
        _ => false,
    }
}

/// Shows a tab to one watcher until they leave, it closes, or they may no longer watch it.
async fn watch(socket: WebSocket, state: AppState, session: String, id: u32) {
    let (mut outgoing, mut incoming) = socket.split();
    let closed = || serde_json::to_string(&BrowserWatch::Closed).unwrap_or_default();
    let mut watching = match super::watch(&state.layout, id).await {
        Ok(watching) => watching,
        Err(problem) => {
            tracing::info!("A tab could not be watched: {problem}");
            let _ = outgoing.send(WsMessage::Text(closed().into())).await;
            let _ = outgoing.close().await;
            return;
        }
    };
    for said in std::mem::take(&mut watching.opening) {
        let Ok(text) = serde_json::to_string(&said) else { continue };
        if outgoing.send(WsMessage::Text(text.into())).await.is_err() {
            return;
        }
    }
    let mut check = tokio::time::interval(CHECK_EVERY);
    check.tick().await;
    loop {
        tokio::select! {
            _ = check.tick() => {
                if !still_watching(&state, &session, id).await {
                    let _ = outgoing.send(WsMessage::Text(closed().into())).await;
                    break;
                }
            },
            said = watching.said.recv() => match said {
                Ok(text) => {
                    let ends = text.contains("\"type\":\"closed\"");
                    if outgoing.send(WsMessage::Text(text.to_string().into())).await.is_err() || ends {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => {
                    let _ = outgoing.send(WsMessage::Text(closed().into())).await;
                    break;
                }
            },
            message = incoming.next() => match message {
                Some(Ok(WsMessage::Close(_)) | Err(_)) | None => break,
                Some(Ok(_)) => {}
            },
        }
    }
    let _ = outgoing.close().await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::u;

    #[test]
    fn the_heads_and_the_one_it_was_opened_for_watch_a_tab() {
        let person = |id: Id, role: Role| User {
            id,
            username: format!("p{id}"),
            display_name: String::new(),
            role,
            is_agent: false,
            avatar: None,
            may_update: false,
            github_login: None,
            github_id: None,
            bio: String::new(),
            removed: false,
        };
        let tab = Tab { opened_for: Some(u(2)), ..Tab::bare(1, u(9), "") };
        assert!(may_watch(&person(u(1), Role::Head), &tab));
        assert!(may_watch(&person(u(2), Role::Member), &tab));
        assert!(!may_watch(&person(u(3), Role::Member), &tab));
        let mut agent = person(u(4), Role::Member);
        agent.is_agent = true;
        assert!(!may_watch(&agent, &tab));
    }
}
