//! The calls' own relay: a STUN and TURN server inside Polybius, so calls need no one else's servers. A call's sound
//! and pictures go straight from page to page whenever they can (WebRTC); the relay only helps them find that way
//! (STUN: each device learns the address the others see it at) and, where there is none (strict firewalls, some
//! mobile networks), carries them through the server (TURN).
//!
//! It listens on UDP port 3478 (`POLYBIUS_TURN_PORT`), on every address of the server, and the pages reach it at the
//! host of the address people open Polybius at (`POLYBIUS_URL`): on an intranet, a VPN or the internet alike, as long as
//! that port reaches the server. What it relays goes out from the address that host has, or `POLYBIUS_TURN_ADDRESS`
//! (behind a router that forwards the port, its public address). `POLYBIUS_TURN=off` turns it off.
//!
//! Each person signed in gets credentials of their own, for a day (TURN's time-limited credentials: the name is when
//! they end and who they are for, the password the name signed with a secret the server keeps in its settings). It
//! relays to the others' devices only: never to the server's own loopback, nor to link-local or multicast addresses.

use std::{
    net::{IpAddr, SocketAddr},
    sync::{Arc, OnceLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use base64::Engine;
use serde_json::json;
use turn::{
    auth::{AuthHandler, generate_auth_key_algorithm},
    relay::{RelayAddressGenerator, relay_static::RelayAddressGeneratorStatic},
    server::{
        Server,
        config::{ConnConfig, ServerConfig},
    },
};
use webrtc_util::{Conn, vnet::net::Net};

use crate::{
    AppState,
    db::{set_setting, setting},
};

/// The port, unless `POLYBIUS_TURN_PORT` says another.
const PORT: u16 = 3478;
/// How long credentials last.
const LASTS: Duration = Duration::from_secs(24 * 60 * 60);
/// The setting that keeps the secret credentials are signed with.
const SECRET: &str = "call_relay_secret";

/// The relay, once it runs: where the pages reach it, and its secret.
struct Running {
    host: String,
    port: u16,
    secret: String,
    _server: Server,
}

static RUNNING: OnceLock<Running> = OnceLock::new();

/// Starts the relay (once, for every workspace), unless it is turned off; a relay that cannot start (its port taken,
/// say) only leaves the calls without it.
pub async fn start(state: &AppState) {
    if std::env::var("POLYBIUS_TURN").is_ok_and(|v| v.trim().eq_ignore_ascii_case("off")) {
        return;
    }
    match run(state).await {
        Ok(running) => {
            tracing::info!("The calls' relay listens on UDP port {}, reached at {}", running.port, running.host);
            let _ = RUNNING.set(running);
        }
        Err(why) => tracing::warn!("The calls' relay does not run: {why}"),
    }
}

async fn run(state: &AppState) -> Result<Running, String> {
    let port = match std::env::var("POLYBIUS_TURN_PORT") {
        Ok(given) => given.trim().parse::<u16>().ok().filter(|p| *p != 0).ok_or("POLYBIUS_TURN_PORT is not a port")?,
        Err(_) => PORT,
    };
    let url = crate::address::url_in(&state.accounts).await.map_err(|e| e.to_string())?;
    let host = host_of(&url).ok_or_else(|| format!("{url} has no host"))?;
    let relay_ip = match std::env::var("POLYBIUS_TURN_ADDRESS").ok().filter(|v| !v.trim().is_empty()) {
        Some(given) => given.trim().parse::<IpAddr>().map_err(|_| "POLYBIUS_TURN_ADDRESS is not an IP address")?,
        None => address_of(&host, port).await.ok_or_else(|| {
            format!("{host} has no address it can relay from: set POLYBIUS_TURN_ADDRESS to the server's address")
        })?,
    };
    let socket = tokio::net::UdpSocket::bind(SocketAddr::new(unspecified(relay_ip), port))
        .await
        .map_err(|e| format!("UDP port {port} could not be opened ({e})"))?;
    let secret = secret(state).await?;
    let relay = RelayAddressGeneratorStatic {
        relay_address: relay_ip,
        address: unspecified(relay_ip).to_string(),
        net: Arc::new(Net::new(None)),
    };
    let server = Server::new(ServerConfig {
        conn_configs: vec![ConnConfig { conn: Arc::new(socket), relay_addr_generator: Box::new(Guarded(relay)) }],
        realm: "polybius".to_owned(),
        auth_handler: Arc::new(Credentials { secret: secret.clone() }),
        channel_bind_timeout: Duration::ZERO,
        alloc_close_notify: None,
    })
    .await
    .map_err(|e| format!("it could not start ({e})"))?;
    Ok(Running { host, port, secret, _server: server })
}

/// The secret credentials are signed with: kept in the settings, made the first time.
async fn secret(state: &AppState) -> Result<String, String> {
    if let Some(kept) = setting(&state.accounts, SECRET).await.map_err(|e| e.to_string())?.filter(|s| s.len() >= 32) {
        return Ok(kept);
    }
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| format!("no randomness for its secret ({e})"))?;
    let made: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    set_setting(&state.accounts, SECRET, Some(&made)).await.map_err(|e| e.to_string())?;
    Ok(made)
}

/// The host of an address (`https://chat.example.com:8443/x` → `chat.example.com`, `http://[::1]:3500` → `::1`).
fn host_of(url: &str) -> Option<String> {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next()?,
        None => authority.split(':').next()?,
    };
    (!host.is_empty()).then(|| host.to_owned())
}

/// The address a host has, as the server resolves it, preferring IPv4; never a loopback or unspecified one.
async fn address_of(host: &str, port: u16) -> Option<IpAddr> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return relayable(ip).then_some(ip);
    }
    let found: Vec<IpAddr> = tokio::net::lookup_host((host, port)).await.ok()?.map(|a| a.ip()).filter(|ip| relayable(*ip)).collect();
    found.iter().find(|ip| ip.is_ipv4()).or_else(|| found.first()).copied()
}

fn relayable(ip: IpAddr) -> bool {
    !ip.is_loopback() && !ip.is_unspecified() && !ip.is_multicast()
}

fn unspecified(like: IpAddr) -> IpAddr {
    match like {
        IpAddr::V4(_) => IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED),
        IpAddr::V6(_) => IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED),
    }
}

/// Whether the relay may send to `to`: another device, never the server's own loopback, a link-local address (a cloud's
/// metadata service among them) or a multicast or broadcast one.
fn may_reach(to: IpAddr) -> bool {
    match to {
        IpAddr::V4(v4) => {
            !(v4.is_loopback() || v4.is_unspecified() || v4.is_link_local() || v4.is_multicast() || v4.is_broadcast())
        }
        IpAddr::V6(v6) => {
            let link_local = (v6.segments()[0] & 0xffc0) == 0xfe80;
            match v6.to_ipv4_mapped() {
                Some(v4) => may_reach(IpAddr::V4(v4)),
                None => !(v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() || link_local),
            }
        }
    }
}

/// The time-limited credentials: `<when they end>:<who>`, and that name signed with the secret.
struct Credentials {
    secret: String,
}

fn password(secret: &str, username: &str) -> String {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, secret.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(ring::hmac::sign(&key, username.as_bytes()).as_ref())
}

fn seconds_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl AuthHandler for Credentials {
    fn password_algorithms(&self) -> Vec<u16> {
        vec![2, 1]
    }

    fn auth_handle_algorithm(&self, username: &str, realm: &str, _from: SocketAddr, algorithm: u16) -> Result<Vec<u8>, turn::Error> {
        let ends: u64 = username.split(':').next().and_then(|e| e.parse().ok()).ok_or_else(|| turn::Error::Other("not ours".into()))?;
        if ends < seconds_now() {
            return Err(turn::Error::Other("expired".into()));
        }
        generate_auth_key_algorithm(username, realm, &password(&self.secret, username), algorithm)
    }

    fn auth_handle(&self, username: &str, realm: &str, from: SocketAddr) -> Result<Vec<u8>, turn::Error> {
        self.auth_handle_algorithm(username, realm, from, 1)
    }
}

/// The relay's addresses, each relaying only where `may_reach` lets it.
struct Guarded(RelayAddressGeneratorStatic);

#[async_trait::async_trait]
impl RelayAddressGenerator for Guarded {
    fn validate(&self) -> Result<(), turn::Error> {
        self.0.validate()
    }

    fn supports_family(&self, use_ipv4: bool) -> bool {
        self.0.supports_family(use_ipv4)
    }

    async fn allocate_conn(
        &self,
        use_ipv4: bool,
        requested_port: u16,
    ) -> Result<(Arc<dyn Conn + Send + Sync>, SocketAddr), turn::Error> {
        let (conn, address) = self.0.allocate_conn(use_ipv4, requested_port).await?;
        Ok((Arc::new(GuardedConn(conn)), address))
    }
}

struct GuardedConn(Arc<dyn Conn + Send + Sync>);

#[async_trait::async_trait]
impl Conn for GuardedConn {
    async fn connect(&self, addr: SocketAddr) -> webrtc_util::Result<()> {
        if !may_reach(addr.ip()) {
            return Err(webrtc_util::Error::Other(format!("{addr} is not relayed to")));
        }
        self.0.connect(addr).await
    }
    async fn recv(&self, buf: &mut [u8]) -> webrtc_util::Result<usize> {
        self.0.recv(buf).await
    }
    async fn recv_from(&self, buf: &mut [u8]) -> webrtc_util::Result<(usize, SocketAddr)> {
        self.0.recv_from(buf).await
    }
    async fn send(&self, buf: &[u8]) -> webrtc_util::Result<usize> {
        self.0.send(buf).await
    }
    async fn send_to(&self, buf: &[u8], target: SocketAddr) -> webrtc_util::Result<usize> {
        if !may_reach(target.ip()) {
            return Err(webrtc_util::Error::Other(format!("{target} is not relayed to")));
        }
        self.0.send_to(buf, target).await
    }
    fn local_addr(&self) -> webrtc_util::Result<SocketAddr> {
        self.0.local_addr()
    }
    fn remote_addr(&self) -> Option<SocketAddr> {
        self.0.remote_addr()
    }
    async fn close(&self) -> webrtc_util::Result<()> {
        self.0.close().await
    }
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

/// The relay as a page's `RTCPeerConnection` takes it, with credentials for `who` (none when it does not run).
pub fn ice_servers(who: polybius_protocol::Id) -> Vec<serde_json::Value> {
    let Some(running) = RUNNING.get() else { return Vec::new() };
    let host = if running.host.contains(':') { format!("[{}]", running.host) } else { running.host.clone() };
    let username = format!("{}:{who}", seconds_now() + LASTS.as_secs());
    vec![
        json!({ "urls": format!("stun:{host}:{}", running.port) }),
        json!({
            "urls": format!("turn:{host}:{}?transport=udp", running.port),
            "username": username,
            "credential": password(&running.secret, &username),
        }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_host_is_the_addresss() {
        assert_eq!(host_of("https://chat.example.com:8443/x").as_deref(), Some("chat.example.com"));
        assert_eq!(host_of("http://[::1]:3500").as_deref(), Some("::1"));
        assert_eq!(host_of("http://10.0.0.2").as_deref(), Some("10.0.0.2"));
        assert_eq!(host_of("http://"), None);
    }

    #[test]
    fn it_relays_to_devices_only() {
        for no in ["127.0.0.1", "0.0.0.0", "169.254.169.254", "224.0.0.1", "255.255.255.255", "::1", "fe80::1", "::ffff:127.0.0.1"] {
            assert!(!may_reach(no.parse().unwrap()), "{no}");
        }
        for yes in ["192.168.1.20", "10.1.2.3", "100.101.102.103", "203.0.113.5", "2001:db8::5"] {
            assert!(may_reach(yes.parse().unwrap()), "{yes}");
        }
    }

    #[test]
    fn credentials_are_checked_and_expire() {
        let credentials = Credentials { secret: "s".repeat(64) };
        let from: SocketAddr = "192.168.1.20:5000".parse().unwrap();
        let name = format!("{}:7", seconds_now() + 60);
        let key = credentials.auth_handle(&name, "polybius", from).unwrap();
        assert_eq!(key, generate_auth_key_algorithm(&name, "polybius", &password(&credentials.secret, &name), 1).unwrap());
        assert!(credentials.auth_handle(&format!("{}:7", seconds_now() - 1), "polybius", from).is_err());
        assert!(credentials.auth_handle("ada", "polybius", from).is_err());
    }
}
