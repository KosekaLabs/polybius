//! Where people reach Polybius: its port, set from the command line (`polybius port`) or by an admin in the settings.
//!
//! Polybius either listens on the port itself (on the host of `POLYBIUS_ADDR`), or, with `POLYBIUS_FRONT=tailscale`,
//! keeps its own address and has Tailscale serve HTTPS on the port and pass the requests on: Polybius tells Tailscale
//! so itself, which needs the server's user to be Tailscale's operator (`tailscale set --operator=$USER`, once).
//! Either way the address people open (`POLYBIUS_URL`) follows the port.

use polybius_protocol::words::words;
use std::{
    net::SocketAddr,
    sync::{LazyLock, OnceLock},
};

use axum::{Json, extract::State};
use axum_extra::extract::cookie::CookieJar;
use polybius_protocol::{Address, EditAddress};

use crate::{
    AppState,
    auth::CurrentUser,
    db::{Db, set_setting, setting},
    error::{ApiError, ApiResult, to_completion},
};

/// The setting that holds the port once one was chosen: one for each way Polybius is reached, so a port chosen for
/// Tailscale is never one Polybius tries to listen on itself.
pub(crate) fn port_setting() -> &'static str {
    if through_tailscale() { "tailscale_port" } else { "port" }
}

/// Where the serving loop takes the listeners of a new port (set while the server runs, Polybius listening itself).
static LISTENERS: OnceLock<tokio::sync::mpsc::UnboundedSender<tokio::net::TcpListener>> = OnceLock::new();

/// Held while the port changes: one change at a time.
static CHANGING: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(|| tokio::sync::Mutex::new(()));

/// Whether Tailscale serves Polybius (`POLYBIUS_FRONT=tailscale`).
pub fn through_tailscale() -> bool {
    std::env::var("POLYBIUS_FRONT").is_ok_and(|v| v.trim().eq_ignore_ascii_case("tailscale"))
}

/// Polybius's own address (`POLYBIUS_ADDR`): where it listens behind Tailscale, and the host it listens on otherwise.
pub fn own_address() -> mabe::Result<SocketAddr> {
    use mabe::Context;
    std::env::var("POLYBIUS_ADDR")
        .unwrap_or_else(|_| crate::DEFAULT_ADDR.to_string())
        .parse()
        .context("POLYBIUS_ADDR is not a socket address (for example 127.0.0.1:3500).")
}

/// The address people open as `POLYBIUS_URL` gives it, if it does (checked as Polybius opens: `check_configured_url`).
fn configured_url() -> Option<String> {
    std::env::var("POLYBIUS_URL").ok().map(|url| url.trim().to_owned()).filter(|url| !url.is_empty())
}

/// What is wrong with an address given as the one people open, if anything: it is `http://` or `https://`, then a
/// host, and a port from 1 to 65535 if it shows one; never a user name (`user@host`), which no browser sends on.
fn url_problem(url: &str) -> Option<&'static str> {
    let Some((scheme, rest)) = url.split_once("://") else {
        return Some("it has no scheme (http:// or https://)");
    };
    if !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https") {
        return Some("its scheme is neither http:// nor https://");
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') {
        return Some("it names a user (user@host), which Polybius never takes");
    }
    // (An IPv6 host's colons are inside its brackets: the port comes after them.)
    let (host, port) = match authority.rsplit_once(']') {
        Some((host, after)) => (host.trim_start_matches('['), after.strip_prefix(':')),
        None => match authority.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        },
    };
    if host.is_empty() {
        return Some("it has no host");
    }
    if port.is_some_and(|port| !port.parse::<u16>().is_ok_and(|port| port != 0)) {
        return Some("its port is not a number from 1 to 65535");
    }
    None
}

/// Checks `POLYBIUS_URL`, if given, as Polybius opens: an address it cannot read is refused plainly, rather than taken
/// for another (its port, which names the session cookie; its host, which the calls' relay is reached at).
pub fn check_configured_url() -> mabe::Result<()> {
    match configured_url().as_deref().and_then(url_problem) {
        // (The address is not repeated: one naming a user may hold a password.)
        Some(problem) => mabe::bail!(
            "POLYBIUS_URL is not an address people can open: {problem}. Give it whole, as https://polybius.example.net \
             or http://polybius.example.net:3500."
        ),
        None => Ok(()),
    }
}

/// Whether the address people open is Polybius's own guess (its own address: `POLYBIUS_URL` not given), which a proxy
/// in front of it does not show.
pub fn guessed_url() -> bool {
    !through_tailscale() && configured_url().is_none()
}

/// The port in an address (`https://host:4444/` → 4444), or its scheme's (443 for HTTPS, 80 for HTTP).
fn port_of_url(url: &str) -> Option<u16> {
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    // (An IPv6 host's colons are inside its brackets: the port comes after them.)
    let after_host = authority.rsplit_once(']').map_or(authority, |(_, after)| after);
    match after_host.rsplit_once(':') {
        Some((_, port)) => port.parse().ok().filter(|p| *p != 0),
        None => match scheme.to_ascii_lowercase().as_str() {
            "https" => Some(443),
            "http" => Some(80),
            _ => None,
        },
    }
}

/// The port Polybius listens on by default (`DEFAULT_ADDR`'s).
pub fn own_default_port() -> u16 {
    crate::DEFAULT_ADDR.parse::<SocketAddr>().map_or(3500, |addr| addr.port())
}

/// The port an address shows (`https://host:8443/` → 8443), if any: none when it shows the scheme's own (443 for HTTPS,
/// 80 for HTTP), written or not.
pub fn shown_port(url: &str) -> Option<u16> {
    let scheme = url.split_once("://")?.0.to_ascii_lowercase();
    port_of_url(url).filter(|port| !matches!((scheme.as_str(), port), ("https", 443) | ("http", 80)))
}

/// An address with another port (left out when it is the scheme's own).
fn with_port(url: &str, port: u16) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("http", url));
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    let host = match authority.rsplit_once(':') {
        // (An IPv6 host's colons are inside its brackets.)
        Some((host, _)) if !authority.ends_with(']') => host,
        _ => authority,
    };
    let scheme = scheme.to_ascii_lowercase();
    let usual = (scheme == "https" && port == 443) || (scheme == "http" && port == 80);
    if usual { format!("{scheme}://{host}{tail}") } else { format!("{scheme}://{host}:{port}{tail}") }
}

/// Whether something else in front of Polybius (a web server, a tunnel) has the address people open: an address
/// (`POLYBIUS_URL`) on another port than Polybius's own, without Tailscale.
fn proxied(own: SocketAddr) -> bool {
    !through_tailscale() && configured_url().and_then(|u| port_of_url(&u)).is_some_and(|p| p != own.port())
}

/// The port people reach Polybius on: the one chosen, else the address's (behind Tailscale) or Polybius's own. Behind
/// another proxy, Polybius's own (the proxy's is set there).
pub async fn port_in(db: &Db) -> ApiResult<u16> {
    let own = own_address().map_err(|_| ApiError::Internal)?;
    if proxied(own) {
        return Ok(own.port());
    }
    if let Some(port) = setting(db, port_setting()).await?.and_then(|p| p.parse().ok()) {
        return Ok(port);
    }
    Ok(if through_tailscale() {
        configured_url().and_then(|u| port_of_url(&u)).unwrap_or(443)
    } else {
        own.port()
    })
}

/// The address people open: `POLYBIUS_URL` (else Polybius's own address) with the port. Polybius listening itself,
/// an address on another port than its own is a proxy's in front of it (a tunnel, a web server), left as it is.
pub async fn url_in(db: &Db) -> ApiResult<String> {
    let port = port_in(db).await?;
    let own = own_address().map_err(|_| ApiError::Internal)?;
    let url = configured_url().unwrap_or_else(|| format!("http://{own}"));
    let url = url.trim_end_matches('/');
    Ok(if proxied(own) { url.to_owned() } else { with_port(url, port) })
}

/// The origin people open (`url_in` as scheme, host and port): the installation's address as it is now, its port
/// perhaps changed since a workspace opened.
pub async fn origin_in(db: &Db) -> ApiResult<String> {
    Ok(crate::origin_of(&url_in(db).await?))
}

/// Where the server listens: Polybius's own address behind Tailscale; its host and the port otherwise.
pub async fn listen_address(db: &Db) -> ApiResult<SocketAddr> {
    let own = own_address().map_err(|_| ApiError::Internal)?;
    Ok(if through_tailscale() { own } else { SocketAddr::new(own.ip(), port_in(db).await?) })
}

/// Hands the serving loop's inbox to the port's changes (once, when the server starts).
pub fn serve_from(listeners: tokio::sync::mpsc::UnboundedSender<tokio::net::TcpListener>) {
    let _ = LISTENERS.set(listeners);
}

/// What Tailscale serves on a port, if anything: an address it passes HTTPS on to, or `Some("")` for anything else.
async fn tailscale_on(port: u16) -> Result<Option<String>, String> {
    let output = tokio::process::Command::new("tailscale")
        .args(["serve", "status", "--json"])
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| format!("Tailscale could not be asked ({e})."))?;
    if !output.status.success() {
        return Err(format!("Tailscale did not answer: {}", String::from_utf8_lossy(&output.stderr).trim()));
    }
    let status: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_default();
    if status["TCP"].get(port.to_string()).is_none() {
        return Ok(None);
    }
    let proxied = status["Web"].as_object().and_then(|web| {
        web.iter().find(|(host, _)| host.rsplit_once(':').is_some_and(|(_, p)| p == port.to_string())).and_then(|(_, site)| {
            let handlers = site["Handlers"].as_object()?;
            // Only a whole site passed on to one address counts as that address's.
            if handlers.len() == 1 { handlers.get("/")?["Proxy"].as_str().map(str::to_owned) } else { None }
        })
    });
    Ok(Some(proxied.unwrap_or_default()))
}

/// Runs `tailscale serve` with these arguments.
async fn tailscale_serve(args: &[&str]) -> Result<(), String> {
    let output = tokio::process::Command::new("tailscale")
        .arg("serve")
        .args(args)
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| format!("Tailscale could not be asked ({e})."))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!("Tailscale refused: {}", String::from_utf8_lossy(&output.stderr).trim()))
    }
}

/// Has Tailscale serve HTTPS on `port`, passed on to Polybius, unless something else has the port there.
async fn point_tailscale(port: u16, own: SocketAddr) -> Result<(), String> {
    let target = format!("http://{own}");
    match tailscale_on(port).await? {
        Some(proxy) if proxy == target => Ok(()),
        Some(_) => Err(format!("Port {port} is taken by something else on this server.")),
        None => tailscale_serve(&["--bg", &format!("--https={port}"), &target]).await,
    }
}

/// When the server starts behind Tailscale with a chosen port: Tailscale serves it (if it stopped, or the machine
/// changed).
pub async fn ensure_front(db: &Db) {
    if !through_tailscale() || setting(db, port_setting()).await.ok().flatten().is_none() {
        return;
    }
    let (Ok(port), Ok(own)) = (port_in(db).await, own_address()) else { return };
    if let Err(e) = point_tailscale(port, own).await {
        tracing::error!("Tailscale does not serve Polybius on port {port}: {e}");
    }
}

/// Moves Polybius to another port: the new one works before the setting changes, and the old one stops after.
/// Answers the new address. (From the command line with the server stopped, Polybius listening itself, the port is
/// only stored: the server takes it when it starts.)
pub async fn change(state: &AppState, port: u16) -> ApiResult<String> {
    let _changing = CHANGING.lock().await;
    if port == 0 {
        return Err(ApiError::BadRequest("A port is a number from 1 to 65535.".into()));
    }
    let old = port_in(&state.accounts).await?;
    let own = own_address().map_err(|_| ApiError::Internal)?;
    if through_tailscale() {
        if port == own.port() && !own.ip().is_loopback() {
            return Err(ApiError::BadRequest(words("Port {port} is Polybius's own: choose another.").with("port", port)));
        }
        point_tailscale(port, own).await.map_err(|e| ApiError::Conflict(e.into()))?;
        set_setting(&state.accounts, port_setting(), Some(&port.to_string())).await?;
        // The old port is let go only if it passed on to Polybius (never someone else's).
        if old != port
            && tailscale_on(old).await.ok().flatten().is_some_and(|proxy| proxy == format!("http://{own}"))
            && let Err(e) = tailscale_serve(&[&format!("--https={old}"), "off"]).await
        {
            tracing::warn!("Tailscale still serves Polybius on port {old}: {e}");
        }
    } else if proxied(own) {
        // Something in front of Polybius (a web server, a tunnel) has the address people open: its port is set there.
        return Err(ApiError::Conflict(
            format!(
                "People reach Polybius through {}, which passes them on to it: change the port there.",
                url_in(&state.accounts).await?
            )
            .into(),
        ));
    } else if let Some(listeners) = LISTENERS.get() {
        if port != old {
            let at = SocketAddr::new(own.ip(), port);
            let listener = tokio::net::TcpListener::bind(at).await.map_err(|e| {
                ApiError::Conflict(
                    words("Polybius cannot listen on port {port}: {e}.").with("port", port).with("e", e.to_string()),
                )
            })?;
            set_setting(&state.accounts, port_setting(), Some(&port.to_string())).await?;
            let _ = listeners.send(listener);
        }
    } else {
        set_setting(&state.accounts, port_setting(), Some(&port.to_string())).await?;
    }
    if port != old {
        tracing::info!("Polybius moved from port {old} to port {port}.");
    }
    let url = url_in(&state.accounts).await?;
    state.install().name_session_cookie(&url);
    Ok(url)
}

/// What an admin sees of the address.
async fn overview(db: &Db) -> ApiResult<Address> {
    Ok(Address { url: url_in(db).await?, port: port_in(db).await?, through_tailscale: through_tailscale() })
}

/// `GET /api/address`: where people reach Polybius (admins only).
pub async fn view(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<Address>> {
    crate::access::require_of(&state.db, &me, polybius_protocol::access::Act::SetAddress).await?;
    Ok(Json(overview(&state.accounts).await?))
}

/// `PUT /api/address`: an admin moves Polybius to another port. When the session cookie's name follows the port and so
/// changes, the answer gives the admin's session under the new name too: the page that follows to the new address stays
/// signed in (everyone else signs in again there).
pub async fn edit(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    jar: CookieJar,
    Json(form): Json<EditAddress>,
) -> ApiResult<(CookieJar, Json<Address>)> {
    crate::access::require_of(&state.db, &me, polybius_protocol::access::Act::SetAddress).await?;
    let before = state.install().session_cookie();
    let token = jar.get(&before).map(|cookie| cookie.value().to_owned());
    to_completion(async move {
        change(&state, form.port).await?;
        let jar = match token {
            Some(token) if state.install().session_cookie() != before => {
                jar.add(crate::auth::session_cookie_now(&state, &token))
            }
            _ => jar,
        };
        Ok((jar, Json(overview(&state.accounts).await?)))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ports_in_addresses() {
        assert_eq!(port_of_url("https://host.example.net:4443"), Some(4443));
        assert_eq!(port_of_url("https://host.example.net/"), Some(443));
        assert_eq!(port_of_url("http://127.0.0.1:3500"), Some(3500));
        assert_eq!(port_of_url("http://[::1]:8080/x"), Some(8080));
        assert_eq!(port_of_url("http://[::1]/"), Some(80));
        assert_eq!(with_port("https://host.example.net:4443", 4444), "https://host.example.net:4444");
        assert_eq!(with_port("https://host.example.net:4443", 443), "https://host.example.net");
        assert_eq!(with_port("http://[::1]:8080/x", 9000), "http://[::1]:9000/x");
        assert_eq!(with_port("http://polybius.test", 3500), "http://polybius.test:3500");
        assert_eq!(shown_port("https://host.example.net:8443/"), Some(8443));
        assert_eq!(shown_port("https://host.example.net:443"), None);
        assert_eq!(shown_port("HTTPS://host.example.net"), None);
        assert_eq!(shown_port("http://127.0.0.1:3500"), Some(3500));
        assert_eq!(shown_port("http://[::1]:80/"), None);
    }

    /// An address people open is read whole, or refused plainly: never one without its scheme (its port and host would
    /// be guessed wrong), nor one naming a user.
    #[test]
    fn the_address_people_open_is_whole() {
        for good in ["https://polybius.example.net", "HTTP://127.0.0.1:3500/", "http://[::1]:8080/x", "https://[::1]"] {
            assert_eq!(url_problem(good), None, "{good}");
        }
        assert!(url_problem("polybius.example.net:8443").is_some_and(|p| p.contains("no scheme")));
        assert!(url_problem("ftp://polybius.example.net").is_some_and(|p| p.contains("scheme")));
        assert!(url_problem("https://ada@polybius.example.net").is_some_and(|p| p.contains("user")));
        assert!(url_problem("https://ada:secret@polybius.example.net:8443/").is_some_and(|p| p.contains("user")));
        assert!(url_problem("https://:8443").is_some_and(|p| p.contains("no host")));
        assert!(url_problem("https://polybius.example.net:0").is_some_and(|p| p.contains("port")));
        assert!(url_problem("https://polybius.example.net:99999").is_some_and(|p| p.contains("port")));
        assert!(url_problem("https://polybius.example.net:https").is_some_and(|p| p.contains("port")));
    }

    /// The admin who moves Polybius to another port stays signed in at the new address: the answer gives their session
    /// under the cookie's new name. (Polybius listening itself, on its default address, and not running: the port is
    /// only stored.)
    #[tokio::test]
    async fn the_admin_who_moves_the_port_stays_signed_in() {
        use crate::auth::{create_account, create_invite, open_session, session_open, token_hash};
        if configured_url().is_some() || through_tailscale() || std::env::var("POLYBIUS_ADDR").is_ok() {
            return;
        }
        let folder = std::env::temp_dir().join(format!("polybius-move-port-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let state = crate::open_workspace(crate::layout::Layout::within(&folder)).await.unwrap();
        let invite = create_invite(&state, None).await.unwrap();
        let ada = create_account(&state, "ada", "Ada", None, &token_hash(&invite.token)).await.unwrap();
        let session = open_session(&state, ada.id).await.unwrap();
        assert_eq!(session.name(), "polybius_session");
        let moved = |port: u16, cookie: axum_extra::extract::cookie::Cookie<'static>| {
            let state = state.clone();
            let ada = ada.clone();
            async move {
                // (As a request carries it: only what the answer sets is in its delta.)
                let mut headers = axum::http::HeaderMap::new();
                headers.insert(axum::http::header::COOKIE, format!("{}={}", cookie.name(), cookie.value()).parse().unwrap());
                let jar = CookieJar::from_headers(&headers);
                edit(State(state), CurrentUser(ada), jar, Json(EditAddress { port })).await.unwrap()
            }
        };
        let (jar, Json(address)) = moved(3577, session.clone()).await;
        assert_eq!(address.url, "http://127.0.0.1:3577");
        assert_eq!(state.install().session_cookie(), "polybius_session_3577");
        let carried = jar.get("polybius_session_3577").expect("the session under the new name");
        assert_eq!(carried.value(), session.value());
        assert!(carried.http_only().unwrap_or(false));
        assert!(session_open(&state.accounts, &token_hash(carried.value())).await);
        // Back to the default port: the plain name again. The same port again: nothing more is set.
        let (jar, _) = moved(3500, carried.clone()).await;
        assert_eq!(jar.get("polybius_session").map(|c| c.value().to_owned()), Some(session.value().to_owned()));
        let (jar, _) = moved(3500, session.clone()).await;
        use axum::response::IntoResponse;
        assert!(jar.into_response().headers().get(axum::http::header::SET_COOKIE).is_none());
        drop(state);
        let _ = std::fs::remove_dir_all(&folder);
    }
}
