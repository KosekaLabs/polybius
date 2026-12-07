//! The key broker: how an agent's tools use a key the agent never sees. Each agent with a keyed tool on (Wrangler's
//! Cloudflare token, say: see `tools::KEYED`) is given a proxy of its own, run by Polybius outside its containers, on
//! the loopback, behind a password of its own (`HTTPS_PROXY` in its containers: the address, with that password). For
//! the hosts of the keys an admin gave (`api.cloudflare.com` for Wrangler's), it ends the TLS connection itself, with a
//! certificate Polybius's own authority signed (the authority's key stays in Polybius's keys; only its certificate
//! reaches the containers, through `SSL_CERT_FILE`, `NODE_EXTRA_CA_CERTS`, `REQUESTS_CA_BUNDLE` and
//! `CARGO_HTTP_CAINFO`), swaps the placeholder in the request for the real key (or adds it where a host uses no
//! placeholder), leaving any other credentials (such as a short-lived upload JWT) untouched, and sends it on over a
//! real connection to the host, checked with the system's roots. Every other host is tunnelled untouched. In the
//! containers, the tools see a placeholder (`CLOUDFLARE_API_TOKEN=polybius-brokered`), never the key; each use is
//! logged, without it.
//!
//! An agent's broker keeps its port and password across restarts (kept in the accounts, the password sealed), so the
//! sessions that live through a restart (see `keeper`) find it again once the server is back.

pub mod cert;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
};

use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use polybius_protocol::Id;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::layout::Layout;

/// The user name in the proxy's address (its password is the agent's own).
const USER: &str = "polybius";
/// What the tools see in place of a key.
pub const PLACEHOLDER: &str = "polybius-brokered";
/// The authority's name, in its certificates.
const AUTHORITY: &str = "Polybius key broker";
/// The largest request the broker carries for a keyed host.
const MOST: usize = 256 * 1024 * 1024;

/// A keyed host: where a tool's key goes, and how.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keyed {
    pub tool: &'static str,
    pub host: &'static str,
    /// The header that carries the key, and how its value is written (`{key}` standing for it).
    pub header: &'static str,
    pub value: &'static str,
    /// The variable the tools read the key from, set to the placeholder in the containers.
    pub variable: Option<&'static str>,
}

/// The hosts each keyed tool's key is for.
pub const HOSTS: [Keyed; 2] = [
    Keyed {
        tool: "wrangler",
        host: "api.cloudflare.com",
        header: "authorization",
        value: "Bearer {key}",
        variable: Some("CLOUDFLARE_API_TOKEN"),
    },
    Keyed { tool: "tailscale", host: "api.tailscale.com", header: "authorization", value: "Bearer {key}", variable: None },
];

/// A key given for a host.
#[derive(Clone)]
pub struct Given {
    pub keyed: Keyed,
    pub key: String,
}

/// Polybius's authority, made the first time it is needed: its key (PKCS#8, in the keys, mode 600) and certificate.
pub fn authority(layout: &Layout) -> Result<(Vec<u8>, Vec<u8>), String> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let (key_at, cert_at) = (layout.keys().join("broker-ca.key"), layout.keys().join("broker-ca.der"));
    if let (Ok(key), Ok(cert)) = (std::fs::read(&key_at), std::fs::read(&cert_at)) {
        return Ok((key, cert));
    }
    std::fs::create_dir_all(layout.keys()).map_err(|e| e.to_string())?;
    let _ = std::fs::set_permissions(layout.keys(), std::fs::Permissions::from_mode(0o700));
    let made = cert::authority(AUTHORITY, crate::db::now() / 1000)?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&key_at)
        .map_err(|e| e.to_string())?;
    std::io::Write::write_all(&mut file, &made.key).map_err(|e| e.to_string())?;
    std::fs::write(&cert_at, &made.cert).map_err(|e| e.to_string())?;
    Ok((made.key, made.cert))
}

/// The files the containers trust the authority by, made in the caches' `broker/`: its certificate alone (`ca.pem`,
/// for Node, which adds it to its own) and with the system's roots (`ca-bundle.pem`, for the rest, which replace theirs
/// with it). Answers that folder.
pub fn trust_files(layout: &Layout, cert: &[u8]) -> Result<PathBuf, String> {
    let at = layout.cache().join("broker");
    std::fs::create_dir_all(&at).map_err(|e| e.to_string())?;
    let own = cert::pem(cert);
    let system = ["/etc/ssl/certs/ca-certificates.crt", "/etc/pki/tls/certs/ca-bundle.crt", "/etc/ssl/cert.pem"]
        .iter()
        .find_map(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    std::fs::write(at.join("ca.pem"), &own).map_err(|e| e.to_string())?;
    std::fs::write(at.join("ca-bundle.pem"), format!("{system}\n{own}")).map_err(|e| e.to_string())?;
    Ok(at)
}

/// Where the containers find the trust files.
pub const IN_CONTAINER: &str = "/run/polybius/broker";

/// What a container is given of its agent's broker: its trust files, and the variables that send the tools through it.
pub fn given(port: u16, password: &str, trust: &Path, keys: &[Given]) -> crate::tools::Given {
    let proxy = format!("http://{USER}:{password}@127.0.0.1:{port}");
    let mut env: Vec<(String, String)> = Vec::new();
    for name in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"] {
        env.push((name.into(), proxy.clone()));
    }
    env.push(("NO_PROXY".into(), "localhost,127.0.0.1,::1".into()));
    env.push(("no_proxy".into(), "localhost,127.0.0.1,::1".into()));
    let (one, bundle) = (format!("{IN_CONTAINER}/ca.pem"), format!("{IN_CONTAINER}/ca-bundle.pem"));
    env.push(("NODE_EXTRA_CA_CERTS".into(), one));
    for name in ["SSL_CERT_FILE", "REQUESTS_CA_BUNDLE", "CARGO_HTTP_CAINFO"] {
        env.push((name.into(), bundle.clone()));
    }
    for given in keys {
        if let Some(variable) = given.keyed.variable {
            env.push((variable.into(), PLACEHOLDER.into()));
        }
    }
    crate::tools::Given {
        tool: "broker",
        binds: vec![(trust.to_owned(), PathBuf::from(IN_CONTAINER))],
        path: Vec::new(),
        env,
        masks: Vec::new(),
    }
}

/// A broker running: its port, its password, and its task (which stops with it).
pub struct Running {
    pub port: u16,
    pub password: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The brokers running, by agent.
static RUNNING: LazyLock<Mutex<HashMap<Id, Arc<Running>>>> = LazyLock::new(Default::default);

/// What a broker needs to answer.
struct Setup {
    password: String,
    /// The TLS each keyed host is answered with, and its key.
    hosts: HashMap<String, (Arc<rustls::ServerConfig>, Given)>,
    upstream: reqwest::Client,
}

/// Starts a broker on `port` (0: any free one) behind `password`, for the keys `keys`, sending on with `upstream`.
pub async fn start(
    authority_key: &[u8],
    port: u16,
    password: String,
    keys: Vec<Given>,
    upstream: reqwest::Client,
) -> Result<Running, String> {
    let now = crate::db::now() / 1000;
    let mut hosts = HashMap::new();
    for given in keys {
        let issued = cert::for_host(given.keyed.host, authority_key, AUTHORITY, now)?;
        let key = rustls::pki_types::PrivateKeyDer::Pkcs8(issued.key.into());
        let chain = vec![rustls::pki_types::CertificateDer::from(issued.cert)];
        let config = rustls::ServerConfig::builder().with_no_client_auth().with_single_cert(chain, key).map_err(|e| e.to_string())?;
        hosts.insert(given.keyed.host.to_owned(), (Arc::new(config), given));
    }
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.map_err(|e| format!("the key broker could not listen: {e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let setup = Arc::new(Setup { password: password.clone(), hosts, upstream });
    let task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let setup = setup.clone();
            tokio::spawn(async move {
                if let Err(e) = connection(stream, &setup).await {
                    tracing::debug!("The key broker dropped a connection: {e}");
                }
            });
        }
    });
    Ok(Running { port, password, task })
}

/// Whether two secrets are the same, in a time that does not tell how much of them is.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0_u8, |differ, (x, y)| differ | (x ^ y)) == 0
}

/// The head of a proxy request: its target, and whether its password is the broker's.
fn head(text: &str, password: &str) -> Result<(String, u16), u16> {
    use base64::Engine;
    let mut lines = text.split("\r\n");
    let first = lines.next().unwrap_or_default();
    let mut words = first.split(' ');
    let (method, target) = (words.next().unwrap_or_default(), words.next().unwrap_or_default());
    let expected = base64::engine::general_purpose::STANDARD.encode(format!("{USER}:{password}"));
    let authorized = lines.any(|line| {
        line.split_once(':').is_some_and(|(name, value)| {
            name.trim().eq_ignore_ascii_case("proxy-authorization")
                && value.trim().strip_prefix("Basic ").is_some_and(|given| same(given.trim().as_bytes(), expected.as_bytes()))
        })
    });
    if !authorized {
        return Err(407);
    }
    if method != "CONNECT" {
        return Err(405);
    }
    let (host, port) = target.rsplit_once(':').ok_or(400_u16)?;
    let port: u16 = port.parse().map_err(|_| 400_u16)?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host.is_empty() {
        return Err(400);
    }
    Ok((host.to_ascii_lowercase(), port))
}

/// One connection to the broker.
async fn connection(mut stream: tokio::net::TcpStream, setup: &Setup) -> Result<(), String> {
    let mut read = Vec::new();
    let mut buffer = [0_u8; 4096];
    while !read.windows(4).any(|w| w == b"\r\n\r\n") {
        if read.len() > 16 * 1024 {
            return Err("a head too long".into());
        }
        let n = stream.read(&mut buffer).await.map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("closed".into());
        }
        read.extend_from_slice(&buffer[..n]);
    }
    let text = String::from_utf8_lossy(&read).into_owned();
    let (host, port) = match head(&text, &setup.password) {
        Ok(target) => target,
        Err(407) => {
            let refused = "HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"polybius\"\r\nContent-Length: 0\r\n\r\n";
            stream.write_all(refused.as_bytes()).await.map_err(|e| e.to_string())?;
            return Ok(());
        }
        Err(code) => {
            stream.write_all(format!("HTTP/1.1 {code} Refused\r\nContent-Length: 0\r\n\r\n").as_bytes()).await.map_err(|e| e.to_string())?;
            return Ok(());
        }
    };
    match setup.hosts.get(&host).filter(|_| port == 443) {
        Some((config, given)) => {
            stream.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n").await.map_err(|e| e.to_string())?;
            let tls = tokio_rustls::TlsAcceptor::from(config.clone()).accept(stream).await.map_err(|e| e.to_string())?;
            let given = given.clone();
            let upstream = setup.upstream.clone();
            let service = hyper::service::service_fn(move |request| {
                let (given, upstream) = (given.clone(), upstream.clone());
                async move { Ok::<_, std::convert::Infallible>(carried(request, &given, &upstream).await) }
            });
            hyper::server::conn::http1::Builder::new()
                .serve_connection(hyper_util::rt::TokioIo::new(tls), service)
                .await
                .map_err(|e| e.to_string())
        }
        None => {
            let mut upstream = tokio::net::TcpStream::connect((host.as_str(), port)).await.map_err(|e| e.to_string())?;
            stream.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n").await.map_err(|e| e.to_string())?;
            tokio::io::copy_bidirectional(&mut stream, &mut upstream).await.map_err(|e| e.to_string())?;
            Ok(())
        }
    }
}

/// The headers that belong to one connection, never carried on.
const HOP: [&str; 9] = [
    "connection",
    "keep-alive",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "host",
];

/// Whether an incoming header value carries the broker's placeholder in the form `keyed.value` expects.
/// For `Authorization` schemes (`"Bearer {key}"`), the scheme name is matched case-insensitively (RFC 9110)
/// with optional ASCII horizontal whitespace around it.
fn carries_placeholder(keyed: &Keyed, value: &hyper::header::HeaderValue) -> bool {
    let Ok(text) = value.to_str() else { return false };
    let text = text.trim_matches([' ', '\t']);
    let Some((prefix, suffix)) = keyed.value.split_once("{key}") else { return false };
    let Some(body) = text.strip_suffix(suffix) else { return false };
    if keyed.header.eq_ignore_ascii_case("authorization") && prefix.ends_with(' ') {
        let scheme = prefix.trim_end_matches(' ');
        if scheme.is_empty() || body.len() <= scheme.len() || !body.is_char_boundary(scheme.len()) {
            return false;
        }
        let (head, tail) = body.split_at(scheme.len());
        head.eq_ignore_ascii_case(scheme)
            && tail.starts_with([' ', '\t'])
            && tail.trim_start_matches([' ', '\t']) == PLACEHOLDER
    } else {
        body.strip_prefix(prefix) == Some(PLACEHOLDER)
    }
}

/// A request to a keyed host, carried on with its key where the request asks for it: what the host answered.
/// When the host exposes a placeholder environment variable (`variable.is_some()`), only headers carrying the
/// placeholder are replaced with the real key; any other credential (such as a short-lived upload JWT) or absent
/// header is forwarded untouched. When no placeholder variable exists (`variable.is_none()`), the key is added if
/// the header is absent or carries the placeholder, still leaving any other credential untouched.
async fn carried(
    request: hyper::Request<hyper::body::Incoming>,
    given: &Given,
    upstream: &reqwest::Client,
) -> hyper::Response<Full<Bytes>> {
    let answer = |status: u16, text: &str| {
        let mut response = hyper::Response::new(Full::new(Bytes::from(text.to_owned())));
        *response.status_mut() = hyper::StatusCode::from_u16(status).unwrap_or(hyper::StatusCode::BAD_GATEWAY);
        response
    };
    let (parts, body) = request.into_parts();
    let path = parts.uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let Ok(body) = http_body_util::Limited::new(body, MOST).collect().await.map(|b| b.to_bytes()) else {
        return answer(413, "The request is too large for the key broker.");
    };
    let url = format!("https://{}{path}", given.keyed.host);
    let Ok(method) = reqwest::Method::from_bytes(parts.method.as_str().as_bytes()) else { return answer(405, "") };
    let key_headers = parts.headers.iter().filter(|(name, _)| name.as_str().eq_ignore_ascii_case(given.keyed.header)).count();
    if key_headers > 1 {
        return answer(400, &format!("The key broker received more than one {} header.", given.keyed.header));
    }
    let has_body = !body.is_empty()
        || parts.headers.contains_key("content-length")
        || parts.headers.contains_key("transfer-encoding")
        || matches!(method, reqwest::Method::POST | reqwest::Method::PUT | reqwest::Method::PATCH);
    let mut outgoing = upstream.request(method.clone(), &url);
    let mut saw_key_header = false;
    let mut added_key = false;
    let replacement = given.keyed.value.replace("{key}", &given.key);
    for (name, value) in &parts.headers {
        let name = name.as_str();
        if HOP.contains(&name) || name == "content-length" {
            continue;
        }
        if name.eq_ignore_ascii_case(given.keyed.header) {
            saw_key_header = true;
            if carries_placeholder(&given.keyed, value) {
                outgoing = outgoing.header(given.keyed.header, replacement.as_str());
                added_key = true;
            } else {
                outgoing = outgoing.header(name, value.as_bytes());
            }
            continue;
        }
        outgoing = outgoing.header(name, value.as_bytes());
    }
    if !saw_key_header && given.keyed.variable.is_none() {
        outgoing = outgoing.header(given.keyed.header, replacement.as_str());
        added_key = true;
    }
    if added_key {
        tracing::info!("The key broker added {}'s key to {method} https://{}{}", given.keyed.tool, given.keyed.host, parts.uri.path());
    } else {
        tracing::debug!(
            "The key broker passed {method} https://{}{} through without adding {}'s key",
            given.keyed.host,
            parts.uri.path(),
            given.keyed.tool
        );
    }
    if has_body {
        outgoing = outgoing.header("content-length", body.len().to_string()).body(body);
    }
    let response = match outgoing.send().await {
        Ok(response) => response,
        Err(e) => return answer(502, &format!("The key broker could not reach {}: {e}", given.keyed.host)),
    };
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let bytes = response.bytes().await.unwrap_or_default();
    let mut back = answer(status, "");
    *back.body_mut() = Full::new(bytes);
    for (name, value) in &headers {
        if HOP.contains(&name.as_str()) || name.as_str() == "content-length" {
            continue;
        }
        if let (Ok(name), Ok(value)) =
            (hyper::header::HeaderName::from_bytes(name.as_str().as_bytes()), hyper::header::HeaderValue::from_bytes(value.as_bytes()))
        {
            back.headers_mut().append(name, value);
        }
    }
    back
}

/// The setting that keeps an agent's broker's port and password (sealed).
fn setting(agent: Id) -> String {
    format!("broker_{agent}")
}

/// What an agent's containers are given of its broker, started (or found running) for it: none when no keyed tool that
/// is on has a key.
pub async fn for_agent(state: &crate::AppState, agent: Id) -> Option<crate::tools::Given> {
    let off = crate::tools::turned_off(&state.accounts).await;
    let mut keys = Vec::new();
    for keyed in HOSTS.iter().filter(|k| !off.iter().any(|name| name == k.tool)) {
        if let Some(key) = crate::tools::key(state, keyed.tool).await {
            keys.push(Given { keyed: keyed.clone(), key });
        }
    }
    if keys.is_empty() {
        return None;
    }
    match running_for(state, agent, keys.clone()).await {
        Ok((running, trust)) => Some(given(running.port, &running.password, &trust, &keys)),
        Err(e) => {
            tracing::error!("The key broker could not start: {e}");
            None
        }
    }
}

/// The agent's broker, running: the one there, else started on the port and with the password kept for it (made the
/// first time).
async fn running_for(state: &crate::AppState, agent: Id, keys: Vec<Given>) -> Result<(Arc<Running>, PathBuf), String> {
    let (authority_key, authority_cert) = authority(&state.layout)?;
    let trust = trust_files(&state.layout, &authority_cert)?;
    if let Some(running) = RUNNING.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&agent).cloned() {
        return Ok((running, trust));
    }
    let kept = crate::db::setting(&state.accounts, &setting(agent)).await.ok().flatten().unwrap_or_default();
    let (port, password) = kept
        .split_once(' ')
        .and_then(|(port, sealed)| Some((port.parse::<u16>().ok()?, crate::secrets::open(&state.layout, "broker", sealed).ok()?)))
        .unwrap_or_else(|| (0, new_password()));
    let upstream = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| e.to_string())?;
    let running = Arc::new(start(&authority_key, port, password.clone(), keys, upstream).await?);
    let sealed = crate::secrets::seal(&state.layout, "broker", &password)?;
    let _ = crate::db::set_setting(&state.accounts, &setting(agent), Some(&format!("{} {sealed}", running.port))).await;
    RUNNING.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(agent, running.clone());
    Ok((running, trust))
}

/// Starts again, at the server's start, the broker of each agent that had one (on the port and with the password kept
/// for it), so the sessions that lived through the restart reach it again.
pub async fn restart_kept(state: &crate::AppState) {
    let agents = crate::auth::all_users(&state.db).await.unwrap_or_default().into_iter().filter(|u| u.is_agent);
    for agent in agents {
        if crate::db::setting(&state.accounts, &setting(agent.id)).await.ok().flatten().is_none_or(|s| s.is_empty()) {
            continue;
        }
        let _ = for_agent(state, agent.id).await;
    }
}

/// A new password: 32 random characters.
fn new_password() -> String {
    let mut bytes = [0_u8; 24];
    let _ = getrandom::fill(&mut bytes);
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_password_opens_the_broker() {
        use base64::Engine;
        let auth = |pw: &str| base64::engine::general_purpose::STANDARD.encode(format!("polybius:{pw}"));
        let good = format!("CONNECT api.cloudflare.com:443 HTTP/1.1\r\nProxy-Authorization: Basic {}\r\n\r\n", auth("s3cret"));
        assert_eq!(head(&good, "s3cret"), Ok(("api.cloudflare.com".into(), 443)));
        assert_eq!(head(&good, "other"), Err(407));
        assert_eq!(head("CONNECT a:443 HTTP/1.1\r\n\r\n", "s3cret"), Err(407));
        let get = format!("GET http://a/ HTTP/1.1\r\nProxy-Authorization: Basic {}\r\n\r\n", auth("s3cret"));
        assert_eq!(head(&get, "s3cret"), Err(405));
    }

    #[test]
    fn a_container_sees_the_placeholder_and_the_trust_files_never_the_key() {
        let keys = vec![
            Given { keyed: HOSTS[0].clone(), key: "cf-real-key-123".into() },
            Given { keyed: HOSTS[1].clone(), key: "ts-real-secret-456".into() },
        ];
        let given = given(41234, "pw", Path::new("/cache/broker"), &keys);
        let all = format!("{:?}", given);
        assert!(!all.contains("cf-real-key-123"), "{all}");
        assert!(!all.contains("ts-real-secret-456"), "{all}");
        assert!(given.env.contains(&("CLOUDFLARE_API_TOKEN".into(), PLACEHOLDER.into())));
        assert_eq!(given.env.iter().filter(|(_, v)| v == PLACEHOLDER).count(), 1, "{all}");
        assert!(given.env.contains(&("HTTPS_PROXY".into(), "http://polybius:pw@127.0.0.1:41234".into())));
        assert!(given.env.contains(&("NODE_EXTRA_CA_CERTS".into(), "/run/polybius/broker/ca.pem".into())));
        assert_eq!(given.binds, vec![(PathBuf::from("/cache/broker"), PathBuf::from("/run/polybius/broker"))]);
    }

    /// A TLS server on the loopback standing for a keyed host: it answers each request with its line, headers and body.
    async fn upstream_fixture(host: &str) -> (u16, Vec<u8>) {
        let authority = cert::authority("Fixture", crate::db::now() / 1000).unwrap();
        let leaf = cert::for_host(host, &authority.key, "Fixture", crate::db::now() / 1000).unwrap();
        let config = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![leaf.cert.into()], rustls::pki_types::PrivateKeyDer::Pkcs8(leaf.key.into()))
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let Ok(tls) = acceptor.accept(stream).await else { return };
                    let service = hyper::service::service_fn(|request: hyper::Request<hyper::body::Incoming>| async move {
                        let (parts, body) = request.into_parts();
                        let bytes = body.collect().await.map(|b| b.to_bytes()).unwrap_or_default();
                        let mut said = vec![format!("{} {}", parts.method, parts.uri)];
                        said.extend(parts.headers.iter().map(|(k, v)| format!("{k}: {}", v.to_str().unwrap_or(""))));
                        if !bytes.is_empty() {
                            said.push(format!("body: {}", String::from_utf8_lossy(&bytes)));
                        }
                        Ok::<_, std::convert::Infallible>(hyper::Response::new(Full::new(Bytes::from(said.join("\n")))))
                    });
                    let _ = hyper::server::conn::http1::Builder::new().serve_connection(hyper_util::rt::TokioIo::new(tls), service).await;
                });
            }
        });
        (port, authority.cert)
    }

    fn auth_lines(said: &str) -> Vec<&str> {
        said.lines().filter(|l| l.starts_with("authorization:")).collect()
    }

    #[test]
    fn placeholder_matching_handles_schemes_whitespace_and_custom_headers() {
        let hv = |s: &str| hyper::header::HeaderValue::from_str(s).unwrap();
        let cf = &HOSTS[0];
        assert!(carries_placeholder(cf, &hv("Bearer polybius-brokered")));
        assert!(carries_placeholder(cf, &hv("bearer polybius-brokered")));
        assert!(carries_placeholder(cf, &hv("BEARER\tpolybius-brokered")));
        assert!(carries_placeholder(cf, &hv("  Bearer   polybius-brokered  ")));
        assert!(!carries_placeholder(cf, &hv("Bearer POLYBIUS-BROKERED")));
        assert!(!carries_placeholder(cf, &hv("Bearer eyJhbGciOiJIUzI1NiJ9.upload-jwt.sig")));
        assert!(!carries_placeholder(cf, &hv("Bearer polybius-brokered-extra")));
        assert!(!carries_placeholder(cf, &hv("Bearer polybius-brokered extra")));
        assert!(!carries_placeholder(cf, &hv("Bearerpolybius-brokered")));
        assert!(!carries_placeholder(cf, &hv("Basic cG9seWJpdXM6cHc=")));
        assert!(!carries_placeholder(cf, &hv("Bearer ")));
        assert!(!carries_placeholder(cf, &hv("Bearer")));
        assert!(!carries_placeholder(cf, &hv("Bea")));
        assert!(!carries_placeholder(cf, &hv("")));
        assert!(!carries_placeholder(cf, &hyper::header::HeaderValue::from_bytes(b"Bearer \xff").unwrap()));
        assert!(!carries_placeholder(cf, &hyper::header::HeaderValue::from_bytes("Bearer polybius-brokeredé".as_bytes()).unwrap()));

        let custom = Keyed {
            tool: "example",
            host: "api.example.com",
            header: "x-api-key",
            value: "{key}",
            variable: Some("EXAMPLE_API_KEY"),
        };
        assert!(carries_placeholder(&custom, &hv("polybius-brokered")));
        assert!(carries_placeholder(&custom, &hv(" polybius-brokered ")));
        assert!(!carries_placeholder(&custom, &hv("other-key")));

        let prefixed = Keyed {
            tool: "example",
            host: "api.example.com",
            header: "x-api-key",
            value: "Key {key}",
            variable: Some("EXAMPLE_API_KEY"),
        };
        assert!(carries_placeholder(&prefixed, &hv("Key polybius-brokered")));
        assert!(!carries_placeholder(&prefixed, &hv("Key other-key")));

        let suffixed = Keyed {
            tool: "example",
            host: "api.example.com",
            header: "authorization",
            value: "Bearer {key};v=1",
            variable: Some("EXAMPLE_API_KEY"),
        };
        assert!(carries_placeholder(&suffixed, &hv("Bearer polybius-brokered;v=1")));
        assert!(!carries_placeholder(&suffixed, &hv("Bearer other;v=1")));

        let bad_template = Keyed {
            tool: "example",
            host: "api.example.com",
            header: "authorization",
            value: "Bearer static",
            variable: Some("EXAMPLE_API_KEY"),
        };
        assert!(!carries_placeholder(&bad_template, &hv("Bearer polybius-brokered")));
    }

    #[tokio::test]
    async fn a_keyed_host_gets_the_key_and_the_container_never_does() {
        let (port, fixture_ca) = upstream_fixture("api.cloudflare.com").await;
        // (The broker reaches the fixture as it would the host, trusting the fixture's authority and ignoring any outer proxy.)
        let upstream = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .add_root_certificate(reqwest::Certificate::from_der(&fixture_ca).unwrap())
            .resolve("api.cloudflare.com", std::net::SocketAddr::from(([127, 0, 0, 1], port)))
            .build()
            .unwrap();
        let ours = cert::authority(AUTHORITY, crate::db::now() / 1000).unwrap();
        let keys = vec![Given { keyed: HOSTS[0].clone(), key: "cf-real-key-123".into() }];
        let running = start(&ours.key, 0, "pw".into(), keys, upstream).await.unwrap();
        // A tool in a container: through the proxy, trusting Polybius's authority, its own token the placeholder.
        let proxy = reqwest::Proxy::https(format!("http://127.0.0.1:{}", running.port)).unwrap().basic_auth("polybius", "pw");
        let tool = reqwest::Client::builder()
            .proxy(proxy)
            .add_root_certificate(reqwest::Certificate::from_der(&ours.cert).unwrap())
            .build()
            .unwrap();
        let said = tool
            .get("https://api.cloudflare.com/client/v4/user/tokens/verify")
            .bearer_auth(PLACEHOLDER)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(auth_lines(&said), vec!["authorization: Bearer cf-real-key-123"], "{said}");
        assert!(!said.contains(PLACEHOLDER), "the placeholder went on: {said}");
        assert!(!said.contains("content-length:"), "unexpected content-length on GET: {said}");

        // Lowercase scheme with the placeholder is also replaced.
        let lower = tool
            .get("https://api.cloudflare.com/client/v4/user/tokens/verify")
            .header("Authorization", format!("bearer {PLACEHOLDER}"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(auth_lines(&lower), vec!["authorization: Bearer cf-real-key-123"], "{lower}");

        // A different Bearer token (like Cloudflare Workers Static Assets' short-lived upload JWT) passes untouched
        // along with its multipart Content-Type boundary and body.
        let upload_jwt = "eyJhbGciOiJIUzI1NiJ9.assets-upload-session.sig";
        let multipart_body = "--pbx\r\nContent-Disposition: form-data; name=\"hash\"\r\n\r\nYWJj\r\n--pbx--\r\n";
        let uploaded = tool
            .post("https://api.cloudflare.com/client/v4/accounts/acct123/workers/assets/upload?base64=true")
            .bearer_auth(upload_jwt)
            .header("Content-Type", "multipart/form-data; boundary=pbx")
            .body(multipart_body)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(uploaded.contains("POST /client/v4/accounts/acct123/workers/assets/upload?base64=true"), "{uploaded}");
        assert_eq!(auth_lines(&uploaded), vec![format!("authorization: Bearer {upload_jwt}")], "{uploaded}");
        assert!(!uploaded.contains("cf-real-key-123"), "the broker clobbered the upload JWT: {uploaded}");
        assert!(uploaded.contains("content-type: multipart/form-data; boundary=pbx"), "{uploaded}");
        assert_eq!(
            uploaded.lines().filter(|l| l.starts_with("content-length:")).collect::<Vec<_>>(),
            vec![format!("content-length: {}", multipart_body.len())],
            "{uploaded}"
        );
        assert!(uploaded.contains(&format!("body: {multipart_body}")), "{uploaded}");

        // Empty POST keeps a single content-length: 0.
        let empty_post = tool
            .post("https://api.cloudflare.com/client/v4/accounts/acct123/workers/scripts/app/assets-upload-session")
            .bearer_auth(PLACEHOLDER)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(auth_lines(&empty_post), vec!["authorization: Bearer cf-real-key-123"], "{empty_post}");
        assert_eq!(
            empty_post.lines().filter(|l| l.starts_with("content-length:")).collect::<Vec<_>>(),
            vec!["content-length: 0"],
            "{empty_post}"
        );

        // Non-Bearer Authorization (Basic) passes untouched without adding the key.
        let basic = tool
            .get("https://api.cloudflare.com/client/v4/user/tokens/verify")
            .header("Authorization", "Basic cG9seWJpdXM6cHc=")
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(auth_lines(&basic), vec!["authorization: Basic cG9seWJpdXM6cHc="], "{basic}");
        assert!(!basic.contains("cf-real-key-123"), "{basic}");

        // Multiple Authorization headers (duplicate placeholder or mixed) are refused with 400.
        let mut dup_headers = reqwest::header::HeaderMap::new();
        dup_headers.append(reqwest::header::AUTHORIZATION, format!("Bearer {PLACEHOLDER}").parse().unwrap());
        dup_headers.append(reqwest::header::AUTHORIZATION, format!("Bearer {upload_jwt}").parse().unwrap());
        let dup = tool
            .get("https://api.cloudflare.com/client/v4/user/tokens/verify")
            .headers(dup_headers)
            .send()
            .await
            .unwrap();
        assert_eq!(dup.status(), reqwest::StatusCode::BAD_REQUEST);

        // For a host with a placeholder variable, a request without Authorization gets none added.
        let unauthed = tool
            .get("https://api.cloudflare.com/client/v4/ips")
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(auth_lines(&unauthed).is_empty(), "unexpected authorization added: {unauthed}");
        assert!(!unauthed.contains("cf-real-key-123"), "{unauthed}");

        // A wrong password: refused.
        let wrong = reqwest::Proxy::https(format!("http://127.0.0.1:{}", running.port)).unwrap().basic_auth("polybius", "no");
        let refused = reqwest::Client::builder()
            .proxy(wrong)
            .add_root_certificate(reqwest::Certificate::from_der(&ours.cert).unwrap())
            .build()
            .unwrap()
            .get("https://api.cloudflare.com/")
            .send()
            .await;
        assert!(refused.is_err(), "a wrong password let through");
    }

    #[tokio::test]
    async fn a_host_without_a_placeholder_variable_adds_its_key_only_when_absent_or_placeholder() {
        let (port, fixture_ca) = upstream_fixture("api.tailscale.com").await;
        let upstream = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .add_root_certificate(reqwest::Certificate::from_der(&fixture_ca).unwrap())
            .resolve("api.tailscale.com", std::net::SocketAddr::from(([127, 0, 0, 1], port)))
            .build()
            .unwrap();
        let ours = cert::authority(AUTHORITY, crate::db::now() / 1000).unwrap();
        let keys = vec![Given { keyed: HOSTS[1].clone(), key: "ts-real-secret-456".into() }];
        let running = start(&ours.key, 0, "pw".into(), keys, upstream).await.unwrap();
        let proxy = reqwest::Proxy::https(format!("http://127.0.0.1:{}", running.port)).unwrap().basic_auth("polybius", "pw");
        let tool = reqwest::Client::builder()
            .proxy(proxy)
            .add_root_certificate(reqwest::Certificate::from_der(&ours.cert).unwrap())
            .build()
            .unwrap();

        // No Authorization header: broker adds the Tailscale key.
        let absent = tool
            .get("https://api.tailscale.com/api/v2/tailnet/-/devices")
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(auth_lines(&absent), vec!["authorization: Bearer ts-real-secret-456"], "{absent}");

        // Placeholder Authorization header: replaced with the Tailscale key.
        let with_placeholder = tool
            .get("https://api.tailscale.com/api/v2/tailnet/-/devices")
            .bearer_auth(PLACEHOLDER)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(auth_lines(&with_placeholder), vec!["authorization: Bearer ts-real-secret-456"], "{with_placeholder}");

        // An explicit other Bearer token (e.g. a short-lived OAuth access token): left untouched.
        let own = tool
            .get("https://api.tailscale.com/api/v2/tailnet/-/devices")
            .bearer_auth("tskey-short-lived-oauth")
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(auth_lines(&own), vec!["authorization: Bearer tskey-short-lived-oauth"], "{own}");
        assert!(!own.contains("ts-real-secret-456"), "the broker clobbered an explicit token: {own}");

        // Non-Bearer Authorization (Basic): left untouched.
        let basic = tool
            .get("https://api.tailscale.com/api/v2/tailnet/-/devices")
            .header("Authorization", "Basic cG9seWJpdXM6cHc=")
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(auth_lines(&basic), vec!["authorization: Basic cG9seWJpdXM6cHc="], "{basic}");
        assert!(!basic.contains("ts-real-secret-456"), "{basic}");
    }
}
