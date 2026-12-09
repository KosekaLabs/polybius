//! The tools that come with Polybius: what its agents build and run with (Node and npm, Wrangler, uv and Python, Rust with
//! trunk, Playwright and its browsers, Claude Code, Codex, Antigravity), each installed by Polybius itself, as its own user and
//! never as root, from its official source, verified before anything of it is used, into the program's folder:
//! `tools/<tool>/<version>/`, one folder a version, with `tools/<tool>/current` the link to the one in use, replaced in one
//! step (a container is given the version folder itself, never the link, so an update never changes what a running container
//! sees). Two more come from the system's packages and are only told apart (ffmpeg, the Tailscale command line): the system
//! keeps them current, and a container is not shown them when they are off.
//!
//! How each is checked:
//! - Node: the release's `SHASUMS256.txt`, signed by one of Node's releasers (their public keys ship with Polybius,
//!   `tools/node-release-keys.asc`, checked by `gpgv`), then the archive's checksum in it.
//! - uv, trunk and rustup's installer: the checksum published beside each archive, over HTTPS from their own release.
//! - Claude Code: the checksum in the release's manifest; Antigravity: the SHA-512 in its updater's manifest.
//! - Codex: the SHA-256 GitHub's API gives for the release's archive.
//! - Rust's toolchains: rustup checks each component's hashes itself; Python: uv checks the builds it installs.
//! - Wrangler and Playwright: npm, from its registry, checks each package against its published integrity.
//!
//! `polybius tools list|install|update|check` (see `cli`) runs this on the server; the settings (Server → Settings →
//! Tools, the admins') show each tool, turn one off (no container started from then on is given it; one from the
//! system's packages is hidden there), keep a tool's key (sealed, see `secrets`; only its hint is ever shown again, and
//! only the key broker uses it, outside the containers), and update them now.

use std::{
    path::{Path, PathBuf},
    process::Stdio,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::layout::Layout;

/// The tools' folder in the program's.
pub const FOLDER: &str = "tools";
/// The link in a tool's folder to the version in use.
pub const CURRENT: &str = "current";
/// What a version's folder holds once it is whole: what was installed, from where, checked how.
pub(crate) const MARKER: &str = ".polybius-tool.json";
/// Playwright's version: pinned in the source, so an update of Polybius moves it (its browsers go with it). CI's
/// browser tests read it from this very line, so they run the same Playwright as the server.
pub const PLAYWRIGHT: &str = "1.65.1";
/// The browsers Playwright installs: the agents' (Chromium's headless shell), and those the tests run in.
pub const PLAYWRIGHT_BROWSERS: [&str; 4] = ["chromium-headless-shell", "chromium", "firefox", "webkit"];
/// Node's releasers' public keys, which sign its releases' checksums (from github.com/nodejs/release-keys, the
/// keys its `keys.list` names).
const NODE_KEYS: &str = include_str!("tools/node-release-keys.asc");

/// How a tool comes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    /// Downloaded from its official release, checked, unpacked into its version's folder.
    Download(Fetch),
    /// From npm's registry, with Node from the tools, into its version's folder (npm checks each package's integrity).
    Npm(&'static str),
    /// Rust's toolchain by rustup (its installer checked by its published checksum, the toolchains by rustup).
    Rustup,
    /// Python by uv, from the tools (uv checks what it installs).
    Python,
    /// The system's package (apt): kept current by the system, its programs hidden in containers when it is off.
    System(&'static [&'static str]),
}

/// What is downloaded for a tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fetch {
    Node,
    Uv,
    Trunk,
    Claude,
    Codex,
    Antigravity,
}

/// A tool Polybius knows.
#[derive(Clone, Copy, Debug)]
pub struct Tool {
    /// Its name, as commands and settings say it (`node`).
    pub name: &'static str,
    /// What people read (`Node and npm`).
    pub title: &'static str,
    /// Always there, never turned off (Playwright, Claude Code: Polybius itself needs them).
    pub always: bool,
    /// The tools it is installed with (Wrangler with Node).
    pub needs: &'static [&'static str],
    pub how: How,
}

/// Every tool, in the order they are installed (what one needs before it).
pub const TOOLS: [Tool; 12] = [
    Tool { name: "node", title: "Node and npm", always: false, needs: &[], how: How::Download(Fetch::Node) },
    Tool { name: "wrangler", title: "Wrangler", always: false, needs: &["node"], how: How::Npm("wrangler") },
    Tool { name: "uv", title: "uv", always: false, needs: &[], how: How::Download(Fetch::Uv) },
    Tool { name: "python", title: "Python", always: false, needs: &["uv"], how: How::Python },
    Tool { name: "rust", title: "Rust", always: false, needs: &[], how: How::Rustup },
    Tool { name: "trunk", title: "trunk", always: false, needs: &["rust"], how: How::Download(Fetch::Trunk) },
    Tool { name: "playwright", title: "Playwright", always: true, needs: &["node"], how: How::Npm("playwright-core") },
    Tool { name: "claude", title: "Claude Code", always: true, needs: &[], how: How::Download(Fetch::Claude) },
    // (Installed once an agent is set to work through it, see `install_soon`, then kept current.)
    Tool { name: "codex", title: "Codex", always: false, needs: &[], how: How::Download(Fetch::Codex) },
    Tool { name: "antigravity", title: "Antigravity", always: false, needs: &[], how: How::Download(Fetch::Antigravity) },
    Tool {
        name: "ffmpeg",
        title: "ffmpeg",
        always: false,
        needs: &[],
        how: How::System(&["/usr/bin/ffmpeg", "/usr/bin/ffprobe"]),
    },
    Tool { name: "tailscale", title: "Tailscale", always: false, needs: &[], how: How::System(&["/usr/bin/tailscale"]) },
];

/// The tool named `name`, if Polybius knows it.
pub fn tool(name: &str) -> Option<&'static Tool> {
    TOOLS.iter().find(|tool| tool.name == name)
}

/// Where each official source is (other places only in the tests, which serve them on the loopback).
#[derive(Clone, Debug)]
pub struct Sources {
    /// Node's releases (`https://nodejs.org/dist`).
    pub node: String,
    /// GitHub's releases (`https://github.com`) and its API (`https://api.github.com`).
    pub github: String,
    pub github_api: String,
    /// Rust's (`https://static.rust-lang.org`).
    pub rust: String,
    /// Claude Code's releases (`https://downloads.claude.ai/claude-code-releases`).
    pub claude: String,
    /// Antigravity's updater, whose manifests name its latest build.
    pub antigravity: String,
    /// The public keys Node's checksums are signed with (armoured).
    pub node_keys: String,
}

impl Default for Sources {
    fn default() -> Self {
        Sources {
            node: "https://nodejs.org/dist".into(),
            github: "https://github.com".into(),
            github_api: "https://api.github.com".into(),
            rust: "https://static.rust-lang.org".into(),
            claude: "https://downloads.claude.ai/claude-code-releases".into(),
            antigravity: "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app".into(),
            node_keys: NODE_KEYS.into(),
        }
    }
}

/// The machine's names in each source's words, if Polybius has tools for it (Linux on x86-64 or ARM64).
#[derive(Clone, Copy, Debug)]
struct Platform {
    /// Node's and Claude Code's (`linux-x64`).
    short: &'static str,
    /// Rust's, uv's and trunk's (`x86_64-unknown-linux-gnu`).
    triple: &'static str,
}

fn platform() -> Result<Platform, String> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Ok(Platform { short: "linux-x64", triple: "x86_64-unknown-linux-gnu" }),
        ("linux", "aarch64") => Ok(Platform { short: "linux-arm64", triple: "aarch64-unknown-linux-gnu" }),
        (os, arch) => Err(format!("Polybius has no tools for this system ({os} on {arch})")),
    }
}

/// What a version's folder says of itself once whole.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Installed {
    pub tool: String,
    pub version: String,
    /// Where it came from, and how it was checked, in words.
    pub source: String,
    pub checked: String,
    /// When it was installed (Unix milliseconds).
    pub at: i64,
}

/// The tools' folder: `tools/` in the program's.
pub fn folder(layout: &Layout) -> PathBuf {
    layout.home().join(FOLDER)
}

/// Where downloads wait while they are checked, and npm keeps its cache: the caches' `tools/`.
fn downloads(layout: &Layout) -> PathBuf {
    layout.cache().join(FOLDER)
}

/// A tool's version's folder.
pub fn version_folder(layout: &Layout, tool: &str, version: &str) -> PathBuf {
    folder(layout).join(tool).join(version)
}

/// The versions of a tool installed whole, newest first (by the time each was installed).
pub fn versions(layout: &Layout, tool: &str) -> Vec<Installed> {
    let mut found: Vec<Installed> = std::fs::read_dir(folder(layout).join(tool))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| std::fs::read(e.path().join(MARKER)).ok())
        .filter_map(|bytes| serde_json::from_slice(&bytes).ok())
        .collect();
    found.sort_by(|a: &Installed, b| b.at.cmp(&a.at).then_with(|| b.version.cmp(&a.version)));
    found
}

/// The version of a tool in use (its `current` link), with its folder, links resolved: what a container is given.
pub fn current(layout: &Layout, tool: &str) -> Option<(String, PathBuf)> {
    let link = folder(layout).join(tool).join(CURRENT);
    let version = std::fs::read_link(&link).ok()?.to_string_lossy().into_owned();
    if version.contains('/') || version.starts_with('.') {
        return None;
    }
    let real = std::fs::canonicalize(&link).ok()?;
    real.join(MARKER).is_file().then_some((version, real))
}

/// Makes `version` the version of `tool` in use: its `current` link replaced in one step.
pub fn make_current(layout: &Layout, tool: &str, version: &str) -> Result<(), String> {
    let at = folder(layout).join(tool);
    if !at.join(version).join(MARKER).is_file() {
        return Err(format!("{tool} {version} is not installed"));
    }
    let part = at.join(".current.part");
    let _ = std::fs::remove_file(&part);
    std::os::unix::fs::symlink(version, &part).map_err(|e| format!("could not link {}: {e}", part.display()))?;
    std::fs::rename(&part, at.join(CURRENT)).map_err(|e| format!("could not make {tool} {version} current: {e}"))
}

/// Refuses to install as root: the tools are the service's user's, and root never runs what that user can write.
fn not_root() -> Result<(), String> {
    // SAFETY: geteuid has no preconditions and cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        return Err("The tools are installed by Polybius's own user, never by root: run this as that user (sudo -u \
                    <its user> polybius tools …)."
            .into());
    }
    Ok(())
}

/// The tools' lock, held while anything installs or removes one (the command line and the server may both try).
fn lock(layout: &Layout) -> Result<std::fs::File, String> {
    let at = folder(layout);
    std::fs::create_dir_all(&at).map_err(|e| format!("could not make {}: {e}", at.display()))?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(at.join(".lock"))
        .map_err(|e| format!("could not open the tools' lock: {e}"))?;
    file.lock().map_err(|e| format!("could not take the tools' lock: {e}"))?;
    Ok(file)
}

/// A client for the sources (over HTTPS, the system's roots; the tests' loopback over HTTP).
fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(concat!("polybius/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())
}

/// A text from a source.
async fn text(client: &reqwest::Client, url: &str) -> Result<String, String> {
    let response = client.get(url).send().await.and_then(|r| r.error_for_status()).map_err(|e| format!("{url}: {e}"))?;
    response.text().await.map_err(|e| format!("{url}: {e}"))
}

/// A file from a source, saved at `to`, with its SHA-256.
async fn download(client: &reqwest::Client, url: &str, to: &Path) -> Result<String, String> {
    let mut response =
        client.get(url).send().await.and_then(|r| r.error_for_status()).map_err(|e| format!("{url}: {e}"))?;
    let mut file = tokio::fs::File::create(to).await.map_err(|e| format!("{}: {e}", to.display()))?;
    let mut hash = Sha256::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| format!("{url}: {e}"))? {
        hash.update(&chunk);
        tokio::io::AsyncWriteExt::write_all(&mut file, &chunk).await.map_err(|e| format!("{}: {e}", to.display()))?;
    }
    tokio::io::AsyncWriteExt::flush(&mut file).await.map_err(|e| format!("{}: {e}", to.display()))?;
    Ok(crate::ids::hex(&hash.finalize()))
}

/// The checksum a checksums file gives `name` (`<sha256>  <name>`, or `<sha256> *<name>`; a file for one archive may
/// give its checksum alone).
fn checksum_in(sums: &str, name: &str) -> Option<String> {
    let valid = |hash: &str| hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit());
    for line in sums.lines() {
        let mut parts = line.split_whitespace();
        let (Some(hash), named) = (parts.next(), parts.next()) else { continue };
        let named = named.map(|n| n.trim_start_matches('*'));
        if valid(hash) && (named == Some(name) || (named.is_none() && sums.lines().count() == 1)) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// Checks that `signature` (detached, binary) is a good signature of `signed` by one of `keys` (armoured), with
/// `gpgv` in a keyring of those keys alone (made in `work`, an empty folder of the tool's own).
async fn verify_signature(keys: &str, signed: &Path, signature: &Path, work: &Path) -> Result<(), String> {
    let home = work.join("gnupg");
    std::fs::create_dir_all(&home).map_err(|e| e.to_string())?;
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700));
    }
    let armoured = work.join("keys.asc");
    std::fs::write(&armoured, keys).map_err(|e| e.to_string())?;
    let keyring = work.join("keys.gpg");
    let run = |program: &str| {
        let mut command = tokio::process::Command::new(program);
        command.env_clear().env("GNUPGHOME", &home).env("PATH", "/usr/bin:/bin").stdin(Stdio::null());
        command
    };
    let imported = run("gpg")
        .args(["--batch", "--quiet", "--no-autostart", "--import"])
        .arg(&armoured)
        .output()
        .await
        .map_err(|e| format!("gpg could not run ({e}): Polybius checks Node's releases with it"))?;
    if !imported.status.success() {
        return Err(format!("the releasers' keys could not be read: {}", String::from_utf8_lossy(&imported.stderr).trim()));
    }
    let exported = run("gpg").args(["--batch", "--no-autostart", "--export"]).output().await.map_err(|e| e.to_string())?;
    std::fs::write(&keyring, &exported.stdout).map_err(|e| e.to_string())?;
    let checked = run("gpgv")
        .arg("--keyring")
        .arg(&keyring)
        .arg(signature)
        .arg(signed)
        .output()
        .await
        .map_err(|e| format!("gpgv could not run ({e})"))?;
    if !checked.status.success() {
        return Err(format!(
            "{} is not signed by one of the releasers: {}",
            signed.file_name().unwrap_or_default().to_string_lossy(),
            String::from_utf8_lossy(&checked.stderr).trim()
        ));
    }
    Ok(())
}

/// Unpacks a tar archive (gzip or xz) into `into`, as the user unpacking it (never the owners it names).
pub(crate) async fn untar(archive: &Path, into: &Path) -> Result<(), String> {
    std::fs::create_dir_all(into).map_err(|e| e.to_string())?;
    let out = tokio::process::Command::new("tar")
        .arg("-x")
        .arg("-f")
        .arg(archive)
        .arg("-C")
        .arg(into)
        .args(["--no-same-owner", "--no-same-permissions"])
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|e| format!("tar could not run: {e}"))?;
    if !out.status.success() {
        return Err(format!("the archive could not be unpacked: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(())
}

/// The one folder an archive unpacked to (`node-v22.1.0-linux-x64/`), else the folder it unpacked into.
fn only_folder(unpacked: &Path) -> PathBuf {
    let entries: Vec<_> = std::fs::read_dir(unpacked).into_iter().flatten().flatten().collect();
    match entries.as_slice() {
        [one] if one.file_type().is_ok_and(|t| t.is_dir()) => one.path(),
        _ => unpacked.to_path_buf(),
    }
}

/// The latest version of a tool, from its source (for Playwright, the one pinned).
pub async fn latest(layout: &Layout, sources: &Sources, tool: &Tool) -> Result<String, String> {
    let client = client()?;
    match tool.how {
        How::Download(Fetch::Node) => {
            let index: serde_json::Value = serde_json::from_str(&text(&client, &format!("{}/index.json", sources.node)).await?)
                .map_err(|e| format!("Node's index could not be read: {e}"))?;
            newest_lts(&index).ok_or_else(|| "Node's index names no long-term release".into())
        }
        How::Download(Fetch::Uv) => github_latest(&client, sources, "astral-sh/uv").await,
        How::Download(Fetch::Trunk) => github_latest(&client, sources, "trunk-rs/trunk").await,
        How::Download(Fetch::Claude) => {
            let said = text(&client, &format!("{}/stable", sources.claude)).await?;
            plain_version(said.trim()).ok_or_else(|| "Claude Code's releases name no version".into())
        }
        How::Download(Fetch::Codex) => {
            let said = text(&client, &format!("{}/repos/openai/codex/releases/latest", sources.github_api)).await?;
            let release: serde_json::Value = serde_json::from_str(&said).map_err(|e| format!("Codex's release: {e}"))?;
            codex_version(release["tag_name"].as_str().unwrap_or_default()).ok_or_else(|| "Codex names no release".into())
        }
        How::Download(Fetch::Antigravity) => {
            let manifest = antigravity_manifest(&client, sources).await?;
            manifest["version"].as_str().and_then(plain_version).ok_or_else(|| "Antigravity's manifest names no version".into())
        }
        How::Rustup => {
            let channel = text(&client, &format!("{}/dist/channel-rust-stable.toml", sources.rust)).await?;
            rust_version(&channel).ok_or_else(|| "Rust's stable channel names no version".into())
        }
        How::Npm("playwright-core") => Ok(PLAYWRIGHT.to_owned()),
        How::Npm(package) => {
            let out = npm(layout)?.args(["view", package, "version"]).output().await.map_err(|e| e.to_string())?;
            let said = String::from_utf8_lossy(&out.stdout);
            plain_version(said.trim()).ok_or_else(|| format!("npm names no version of {package}"))
        }
        How::Python => {
            let out = uv(layout)?
                .args(["python", "list", "--only-downloads", "--output-format", "json"])
                .output()
                .await
                .map_err(|e| e.to_string())?;
            let listed: serde_json::Value =
                serde_json::from_slice(&out.stdout).map_err(|e| format!("uv's list could not be read: {e}"))?;
            newest_python(&listed).ok_or_else(|| "uv names no Python to install".into())
        }
        How::System(_) => Err(format!("{} comes from the system's packages", tool.title)),
    }
}

/// A version as Polybius names its folder: digits and dots (and a pre-release after `-`), nothing else.
fn plain_version(said: &str) -> Option<String> {
    let said = said.strip_prefix('v').unwrap_or(said);
    let ok = !said.is_empty()
        && said.len() <= 40
        && said.starts_with(|c: char| c.is_ascii_digit())
        && said.chars().all(|c| c.is_ascii_alphanumeric() || ".-+".contains(c));
    ok.then(|| said.to_owned())
}

/// Codex's version, from its release's tag (`rust-v0.174.0`): its releases of other kinds are not its program's.
fn codex_version(tag: &str) -> Option<String> {
    tag.strip_prefix("rust-v").and_then(plain_version)
}

/// Antigravity's platform, in its updater's words (`linux_amd64`).
fn antigravity_platform() -> Result<&'static str, String> {
    match platform()?.short {
        "linux-x64" => Ok("linux_amd64"),
        "linux-arm64" => Ok("linux_arm64"),
        other => Err(format!("Antigravity has no build for {other}")),
    }
}

/// Antigravity's updater's manifest for this machine: its latest build's version, address and SHA-512.
async fn antigravity_manifest(client: &reqwest::Client, sources: &Sources) -> Result<serde_json::Value, String> {
    let url = format!("{}/manifests/{}.json", sources.antigravity, antigravity_platform()?);
    serde_json::from_str(&text(client, &url).await?).map_err(|e| format!("Antigravity's manifest: {e}"))
}

/// The SHA-512 of a file, in hex.
fn sha512_of(path: &Path) -> Result<String, String> {
    use sha2::Sha512;
    use std::io::Read;
    let mut file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut hash = Sha512::new();
    let mut buffer = vec![0u8; 1 << 16];
    loop {
        let n = file.read(&mut buffer).map_err(|e| format!("{}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(crate::ids::hex(&hash.finalize()))
}

/// The newest long-term release in Node's `index.json` (newest first, `lts` a name for those).
fn newest_lts(index: &serde_json::Value) -> Option<String> {
    index.as_array()?.iter().find(|r| r["lts"].is_string()).and_then(|r| plain_version(r["version"].as_str()?))
}

/// The newest stable CPython in uv's list of downloads.
fn newest_python(listed: &serde_json::Value) -> Option<String> {
    let mut found: Vec<(Vec<u64>, String)> = listed
        .as_array()?
        .iter()
        .filter(|p| p["implementation"] == "cpython" && p["variant"].as_str().is_none_or(|v| v == "default"))
        .filter_map(|p| {
            let version = p["version"].as_str()?;
            let parts: Option<Vec<u64>> = version.split('.').map(|n| n.parse().ok()).collect();
            Some((parts?, version.to_owned()))
        })
        .collect();
    found.sort();
    found.pop().map(|(_, version)| version)
}

/// The version Rust's stable channel gives (`[pkg.rust]`'s `version = "1.91.1 (… date)"`).
fn rust_version(channel: &str) -> Option<String> {
    let at = channel.find("[pkg.rust]")?;
    let line = channel[at..].lines().find(|l| l.trim_start().starts_with("version"))?;
    let quoted = line.split('"').nth(1)?;
    plain_version(quoted.split_whitespace().next()?)
}

/// A GitHub project's latest release's version.
async fn github_latest(client: &reqwest::Client, sources: &Sources, project: &str) -> Result<String, String> {
    let said = text(client, &format!("{}/repos/{project}/releases/latest", sources.github_api)).await?;
    let release: serde_json::Value = serde_json::from_str(&said).map_err(|e| format!("{project}'s release: {e}"))?;
    release["tag_name"].as_str().and_then(plain_version).ok_or_else(|| format!("{project} names no release"))
}

/// What installing a tool came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// That version was installed already.
    Already(String),
    /// Installed now.
    Installed(String),
}

/// Installs a tool's version (its latest when none is given) beside those there, and makes it current. Everything is
/// downloaded and checked aside (in the caches), put together in a folder beside its place, moved there only when
/// whole, and tried (its program run for its version) before it is made current; a failure leaves what was in use as
/// it was.
pub async fn install(layout: &Layout, sources: &Sources, tool: &Tool, version: Option<&str>) -> Result<Outcome, String> {
    let (outcome, _) = put_in_place(layout, sources, tool, version).await?;
    let version = match &outcome {
        Outcome::Already(version) | Outcome::Installed(version) => version,
    };
    make_current(layout, tool.name, version)?;
    Ok(outcome)
}

/// Installs a tool's version beside those there (see `install`), without making it current: what it came to, and its
/// folder.
async fn put_in_place(
    layout: &Layout,
    sources: &Sources,
    tool: &Tool,
    version: Option<&str>,
) -> Result<(Outcome, PathBuf), String> {
    not_root()?;
    if let How::System(_) = tool.how {
        return Err(format!(
            "{} comes from the system's packages: `sudo polybius install` installs it, and the system keeps it current",
            tool.title
        ));
    }
    for need in tool.needs {
        if current(layout, need).is_none() {
            return Err(format!("{} needs {need} first: polybius tools install {need}", tool.title));
        }
    }
    let version = match version {
        Some(given) => plain_version(given).ok_or_else(|| format!("{given} is not a version"))?,
        None => latest(layout, sources, tool).await?,
    };
    let _lock = lock(layout)?;
    let place = version_folder(layout, tool.name, &version);
    if place.join(MARKER).is_file() {
        return Ok((Outcome::Already(version), place));
    }
    let work = downloads(layout).join(format!("{}-{version}", tool.name));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).map_err(|e| format!("could not make {}: {e}", work.display()))?;
    let part = folder(layout).join(tool.name).join(format!(".{version}.part"));
    let _ = std::fs::remove_dir_all(&part);
    std::fs::create_dir_all(part.parent().unwrap_or(&part)).map_err(|e| e.to_string())?;
    let made = put_together(layout, sources, tool, &version, &work, &part).await;
    let _ = std::fs::remove_dir_all(&work);
    let (source, checked) = match made {
        Ok(said) => said,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&part);
            return Err(format!("{} {version} was not installed: {e}", tool.title));
        }
    };
    let installed =
        Installed { tool: tool.name.into(), version: version.clone(), source, checked, at: crate::db::now() };
    let marker = serde_json::to_vec_pretty(&installed).map_err(|e| e.to_string())?;
    std::fs::write(part.join(MARKER), marker).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_dir_all(&place);
    std::fs::rename(&part, &place).map_err(|e| format!("could not put {} in place: {e}", place.display()))?;
    // Tried before it is used: one that does not run is removed, and the version in use stays.
    if let Err(e) = smoke(tool, &version, Some(&place)).await {
        let _ = std::fs::remove_dir_all(&place);
        return Err(format!("{} {version} was not installed: it does not run ({e})", tool.title));
    }
    Ok((Outcome::Installed(version), place))
}

/// Puts a tool's version together in `part` (downloads in `work`): where it came from and how it was checked.
async fn put_together(
    layout: &Layout,
    sources: &Sources,
    tool: &Tool,
    version: &str,
    work: &Path,
    part: &Path,
) -> Result<(String, String), String> {
    let client = client()?;
    match tool.how {
        How::Download(fetch) => fetch_archive(&client, sources, fetch, version, work, part).await,
        How::Npm(package) => {
            let wanted = format!("{package}@{version}");
            let mut command = npm(layout)?;
            command.arg("install").arg("--prefix").arg(part).args(["--no-fund", "--no-audit", "--save-exact", &wanted]);
            run(command, "npm").await?;
            if package == "playwright-core" {
                let mut command = node(layout)?;
                command.arg(part.join("node_modules/playwright-core/cli.js")).arg("install").args(PLAYWRIGHT_BROWSERS);
                command.env("PLAYWRIGHT_BROWSERS_PATH", part.join("browsers"));
                run(command, "Playwright").await?;
            }
            Ok((format!("npm's registry, {wanted}"), "npm checked each package's integrity".into()))
        }
        How::Rustup => {
            let platform = platform()?;
            let url = format!("{}/rustup/dist/{}/rustup-init", sources.rust, platform.triple);
            let init = work.join("rustup-init");
            let got = download(&client, &url, &init).await?;
            let sums = text(&client, &format!("{url}.sha256")).await?;
            let want = checksum_in(&sums, "rustup-init")
                .or_else(|| checksum_in(&sums, &format!("target/{}/release/rustup-init", platform.triple)))
                .or_else(|| sums.split_whitespace().next().filter(|h| h.len() == 64).map(str::to_owned))
                .ok_or("rustup's installer has no checksum")?;
            if got != want {
                return Err("rustup's installer does not match its checksum".into());
            }
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&init, std::fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
            }
            let mut command = tokio::process::Command::new(&init);
            command.args(rustup_args(version));
            command.env("RUSTUP_HOME", part.join("rustup")).env("CARGO_HOME", part.join("cargo"));
            command.env("RUSTUP_INIT_SKIP_PATH_CHECK", "yes");
            run(command, "rustup").await?;
            Ok((url, "the installer by its published checksum, the toolchain by rustup".into()))
        }
        How::Python => {
            let mut command = uv(layout)?;
            command.args(["python", "install", version]).env("UV_PYTHON_INSTALL_DIR", part);
            run(command, "uv").await?;
            Ok(("python-build-standalone, through uv".into(), "uv checked the build it installed".into()))
        }
        How::System(_) => Err("from the system".into()),
    }
}

/// What rustup's installer is told: the toolchain pinned, with what Polybius's own builds need, nothing in anyone's
/// profile.
fn rustup_args(version: &str) -> Vec<String> {
    let mut args: Vec<String> = ["-y", "--no-modify-path", "--profile", "minimal", "--default-toolchain"]
        .map(str::to_owned)
        .to_vec();
    args.push(version.to_owned());
    args.extend(["-c", "clippy", "-c", "rustfmt", "-t", "wasm32-unknown-unknown"].map(str::to_owned));
    args
}

/// Downloads, checks and unpacks a tool's archive into `part`.
async fn fetch_archive(
    client: &reqwest::Client,
    sources: &Sources,
    fetch: Fetch,
    version: &str,
    work: &Path,
    part: &Path,
) -> Result<(String, String), String> {
    let platform = platform()?;
    let mismatch = |name: &str| format!("{name} does not match its checksum: it was not used");
    match fetch {
        Fetch::Node => {
            let base = format!("{}/v{version}", sources.node);
            let name = format!("node-v{version}-{}.tar.xz", platform.short);
            let (sums, signature) = (work.join("SHASUMS256.txt"), work.join("SHASUMS256.txt.sig"));
            download(client, &format!("{base}/SHASUMS256.txt"), &sums).await?;
            download(client, &format!("{base}/SHASUMS256.txt.sig"), &signature).await?;
            verify_signature(&sources.node_keys, &sums, &signature, work).await?;
            let sums = std::fs::read_to_string(&sums).map_err(|e| e.to_string())?;
            let want = checksum_in(&sums, &name).ok_or_else(|| format!("Node's checksums do not name {name}"))?;
            let archive = work.join(&name);
            if download(client, &format!("{base}/{name}"), &archive).await? != want {
                return Err(mismatch(&name));
            }
            let unpacked = work.join("unpacked");
            untar(&archive, &unpacked).await?;
            std::fs::rename(only_folder(&unpacked), part).map_err(|e| e.to_string())?;
            Ok((format!("{base}/{name}"), "SHASUMS256.txt signed by a Node releaser, then its checksum".into()))
        }
        Fetch::Uv | Fetch::Trunk => {
            let (project, name, program) = match fetch {
                Fetch::Uv => ("astral-sh/uv", format!("uv-{}.tar.gz", platform.triple), &["uv", "uvx"][..]),
                _ => ("trunk-rs/trunk", format!("trunk-{}.tar.gz", platform.triple), &["trunk"][..]),
            };
            let tag = if fetch == Fetch::Trunk { format!("v{version}") } else { version.to_owned() };
            let url = format!("{}/{project}/releases/download/{tag}/{name}", sources.github);
            let sums = text(client, &format!("{url}.sha256")).await?;
            let want = checksum_in(&sums, &name).ok_or_else(|| format!("{name} has no checksum beside it"))?;
            let archive = work.join(&name);
            if download(client, &url, &archive).await? != want {
                return Err(mismatch(&name));
            }
            let unpacked = work.join("unpacked");
            untar(&archive, &unpacked).await?;
            let from = only_folder(&unpacked);
            let bin = part.join("bin");
            std::fs::create_dir_all(&bin).map_err(|e| e.to_string())?;
            for program in program {
                let found = [from.join(program), unpacked.join(program)].into_iter().find(|p| p.is_file());
                let found = found.ok_or_else(|| format!("{name} holds no {program}"))?;
                std::fs::rename(found, bin.join(program)).map_err(|e| e.to_string())?;
            }
            Ok((url, "its published checksum".into()))
        }
        Fetch::Claude => {
            let base = format!("{}/{version}", sources.claude);
            let manifest = text(client, &format!("{base}/manifest.json")).await?;
            let manifest: serde_json::Value =
                serde_json::from_str(&manifest).map_err(|e| format!("Claude Code's manifest: {e}"))?;
            let want = manifest["platforms"][platform.short]["checksum"]
                .as_str()
                .filter(|h| h.len() == 64)
                .map(str::to_ascii_lowercase)
                .ok_or_else(|| format!("Claude Code's manifest has no checksum for {}", platform.short))?;
            let bin = part.join("bin");
            std::fs::create_dir_all(&bin).map_err(|e| e.to_string())?;
            let url = format!("{base}/{}/claude", platform.short);
            let program = bin.join("claude");
            if download(client, &url, &program).await? != want {
                return Err(mismatch("Claude Code"));
            }
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
            Ok((url, "the checksum in its release's manifest".into()))
        }
        Fetch::Codex => {
            let triple = platform.triple.replace("-gnu", "-musl");
            let name = format!("codex-{triple}.tar.gz");
            let tag = format!("rust-v{version}");
            let release = text(client, &format!("{}/repos/openai/codex/releases/tags/{tag}", sources.github_api)).await?;
            let release: serde_json::Value = serde_json::from_str(&release).map_err(|e| format!("Codex's release: {e}"))?;
            let want = release["assets"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|asset| asset["name"] == name.as_str())
                .and_then(|asset| asset["digest"].as_str())
                .and_then(|digest| digest.strip_prefix("sha256:"))
                .filter(|hash| hash.len() == 64)
                .map(str::to_ascii_lowercase)
                .ok_or_else(|| format!("Codex's release gives no checksum for {name}"))?;
            let url = format!("{}/openai/codex/releases/download/{tag}/{name}", sources.github);
            let archive = work.join(&name);
            if download(client, &url, &archive).await? != want {
                return Err(mismatch(&name));
            }
            let unpacked = work.join("unpacked");
            untar(&archive, &unpacked).await?;
            let found = unpacked.join(format!("codex-{triple}"));
            let found = if found.is_file() { found } else { unpacked.join("codex") };
            if !found.is_file() {
                return Err(format!("{name} holds no codex"));
            }
            place_program(&found, part, "codex")?;
            Ok((url, "the checksum GitHub gives for the release's archive".into()))
        }
        Fetch::Antigravity => {
            let manifest = antigravity_manifest(client, sources).await?;
            if manifest["version"].as_str().and_then(plain_version).as_deref() != Some(version) {
                return Err(format!("Antigravity's updater offers only its latest build, not {version}"));
            }
            // (Only over HTTPS; the tests serve it on the loopback.)
            let url = manifest["url"].as_str().filter(|u| u.starts_with("https://") || (cfg!(test) && u.starts_with("http://127.0.0.1")));
            let url = url.ok_or("Antigravity's manifest names no build to download")?.to_owned();
            let want = manifest["sha512"]
                .as_str()
                .filter(|h| h.len() == 128)
                .map(str::to_ascii_lowercase)
                .ok_or("Antigravity's manifest gives no checksum")?;
            let archive = work.join("antigravity.tar.gz");
            download(client, &url, &archive).await?;
            if sha512_of(&archive)? != want {
                return Err(mismatch("Antigravity"));
            }
            let unpacked = work.join("unpacked");
            untar(&archive, &unpacked).await?;
            let found = [unpacked.join("antigravity"), unpacked.join("agy")].into_iter().find(|p| p.is_file());
            place_program(&found.ok_or("Antigravity's archive holds no program")?, part, "agy")?;
            Ok((url, "the SHA-512 in its updater's manifest".into()))
        }
    }
}

/// Moves a downloaded program into a version's `bin/`, as `name`, runnable.
fn place_program(found: &Path, part: &Path, name: &str) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let bin = part.join("bin");
    std::fs::create_dir_all(&bin).map_err(|e| e.to_string())?;
    let program = bin.join(name);
    std::fs::rename(found, &program).map_err(|e| e.to_string())?;
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())
}

/// The program a tool of one program has in its version's `bin/` (Antigravity's is `agy`).
pub fn program_name(tool: &str) -> &str {
    match tool {
        "antigravity" => "agy",
        other => other,
    }
}

/// The tools being installed now, by `install_soon`.
static INSTALLING: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<&'static str>>> =
    std::sync::LazyLock::new(Default::default);

/// Installs the tool `name` in the background if it is missing and not being installed already (a harness an agent was
/// just set to work through: Codex, Antigravity), at its latest version. What went wrong is said in the server's log.
pub fn install_soon(layout: &Layout, name: &str) {
    let Some(tool) = tool(name) else { return };
    if current(layout, name).is_some() {
        return;
    }
    if !INSTALLING.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(tool.name) {
        return;
    }
    let layout = layout.clone();
    tokio::spawn(async move {
        match install(&layout, &Sources::default(), tool, None).await {
            Ok(Outcome::Installed(version) | Outcome::Already(version)) => {
                tracing::info!("{} {version} is installed, and in use", tool.title);
            }
            Err(e) => tracing::warn!("{} could not be installed: {e}", tool.title),
        }
        INSTALLING.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(tool.name);
    });
}

/// Runs a step of an install, its output kept for its failure.
async fn run(mut command: tokio::process::Command, what: &str) -> Result<(), String> {
    command.stdin(Stdio::null()).kill_on_drop(true);
    let out = command.output().await.map_err(|e| format!("{what} could not run: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&out.stderr);
    let tail: Vec<&str> = said.lines().rev().take(12).collect();
    Err(format!("{what} failed: {}", tail.into_iter().rev().collect::<Vec<_>>().join("\n")))
}

/// A clean environment for a tool's own program run by an install: the tools' Node first on the `PATH`.
fn tool_command(layout: &Layout, program: PathBuf) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(program);
    let mut path = Vec::new();
    if let Some((_, node)) = current(layout, "node") {
        path.push(node.join("bin"));
    }
    path.extend(["/usr/local/bin", "/usr/bin", "/bin"].map(PathBuf::from));
    command.env_clear().env("PATH", std::env::join_paths(path).unwrap_or_default()).env("LANG", "C.UTF-8");
    command.env("HOME", downloads(layout)).env("npm_config_cache", downloads(layout).join("npm"));
    command.env("npm_config_update_notifier", "false");
    for name in ["HTTPS_PROXY", "HTTP_PROXY", "NO_PROXY", "https_proxy", "http_proxy", "no_proxy", "SSL_CERT_FILE"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
}

/// The tools' npm (Node's), for an install.
fn npm(layout: &Layout) -> Result<tokio::process::Command, String> {
    let (_, node) = current(layout, "node").ok_or("Node is not installed: polybius tools install node")?;
    Ok(tool_command(layout, node.join("bin/npm")))
}

/// The tools' Node, for an install.
fn node(layout: &Layout) -> Result<tokio::process::Command, String> {
    let (_, node) = current(layout, "node").ok_or("Node is not installed: polybius tools install node")?;
    Ok(tool_command(layout, node.join("bin/node")))
}

/// The tools' uv, for an install.
fn uv(layout: &Layout) -> Result<tokio::process::Command, String> {
    let (_, uv) = current(layout, "uv").ok_or("uv is not installed: polybius tools install uv")?;
    let mut command = tool_command(layout, uv.join("bin/uv"));
    command.env("UV_CACHE_DIR", downloads(layout).join("uv"));
    Ok(command)
}

/// The variables Rust's toolchain in `at` (its version `version`) is run with.
fn rust_env(version: &str, at: &Path) -> Vec<(String, String)> {
    vec![
        ("RUSTUP_HOME".into(), at.join("rustup").to_string_lossy().into_owned()),
        ("RUSTUP_TOOLCHAIN".into(), version.to_owned()),
    ]
}

/// Where a container shows the tools: `/opt/polybius/tools/<tool>/<version>`, whatever the program's folder is on the
/// server (the same path, once installed in `/opt/polybius`).
pub const IN_CONTAINER: &str = "/opt/polybius/tools";

/// The setting that lists the tools an admin turned off (JSON, their names): none, until one is.
pub const OFF: &str = "tools_off";

/// What a container is given of a tool's version: its folder bound read only (from the server's, to the container's),
/// the folders put on the `PATH`, and the variables set, in the container's paths.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Given {
    pub tool: &'static str,
    pub binds: Vec<(PathBuf, PathBuf)>,
    /// Programs of the system's a container is not shown (a tool from the system's packages turned off): each
    /// covered by an empty file.
    pub masks: Vec<PathBuf>,
    pub path: Vec<PathBuf>,
    pub env: Vec<(String, String)>,
}

/// What a container is given of `tool`, its version `version` being in `at` on the server (nothing for a tool from the
/// system's packages, which is in `/usr` already).
pub fn given(tool: &Tool, version: &str, at: &Path) -> Given {
    let inside = Path::new(IN_CONTAINER).join(tool.name).join(version);
    let shown = |p: &Path| p.to_string_lossy().into_owned();
    let (path, env): (Vec<PathBuf>, Vec<(String, String)>) = match tool.name {
        "node" | "uv" | "trunk" | "claude" | "codex" | "antigravity" => (vec![inside.join("bin")], Vec::new()),
        "wrangler" => (vec![inside.join("node_modules/.bin")], Vec::new()),
        "python" => (
            Vec::new(),
            vec![("UV_PYTHON_INSTALL_DIR".into(), shown(&inside)), ("UV_PYTHON_DOWNLOADS".into(), "never".into())],
        ),
        "rust" => (vec![inside.join("cargo/bin")], rust_env(version, &inside)),
        "playwright" => (
            vec![inside.join("node_modules/.bin")],
            vec![("PLAYWRIGHT_BROWSERS_PATH".into(), shown(&inside.join("browsers")))],
        ),
        _ => return Given { tool: tool.name, ..Given::default() },
    };
    Given { tool: tool.name, binds: vec![(at.to_owned(), inside)], path, env, masks: Vec::new() }
}

/// The tools an admin turned off (the setting `OFF`; never one that is always on).
pub async fn turned_off(accounts: &crate::db::Db) -> Vec<String> {
    let kept = crate::db::setting(accounts, OFF).await.ok().flatten().unwrap_or_default();
    let names: Vec<String> = serde_json::from_str(&kept).unwrap_or_default();
    names.into_iter().filter(|name| tool(name).is_some_and(|t| !t.always)).collect()
}

/// What every container started now is given of the tools: each one on (not turned off) whose version is installed,
/// that version's folder as it is now (an update later never changes what a running container sees).
pub async fn for_containers(layout: &Layout, accounts: &crate::db::Db) -> Vec<Given> {
    let off = turned_off(accounts).await;
    let mut shown = Vec::new();
    for tool in &TOOLS {
        let is_off = off.iter().any(|name| name == tool.name);
        match tool.how {
            // (One from the system's packages is in `/usr`, which every container has: turned off, it is hidden.)
            How::System(programs) if is_off => shown.push(Given {
                tool: tool.name,
                masks: programs.iter().map(PathBuf::from).filter(|p| p.exists()).collect(),
                ..Given::default()
            }),
            How::System(_) => {}
            _ if is_off => {}
            _ => {
                if let Some((version, at)) = current(layout, tool.name) {
                    shown.push(given(tool, &version, &at));
                }
            }
        }
    }
    shown
}

/// What a tool's version in `at` adds to a program run on the server itself (an update's build): the folders on its
/// `PATH`, and its variables, in the server's paths.
pub fn on_server(tool: &Tool, version: &str, at: &Path) -> (Vec<PathBuf>, Vec<(String, String)>) {
    match tool.name {
        "rust" => (vec![at.join("cargo/bin")], rust_env(version, at)),
        "wrangler" | "playwright" => (vec![at.join("node_modules/.bin")], Vec::new()),
        "python" => (Vec::new(), Vec::new()),
        _ => (vec![at.join("bin")], Vec::new()),
    }
}

/// Claude Code's binary when `POLYBIUS_CLAUDE_BIN` names none: the tools' (the version in use, through its `current`
/// link, which the harness resolves as it starts a session), else `claude` on the `PATH`.
pub fn claude_bin() -> String {
    let installed = crate::layout::program::roots_given()
        .map(|roots| roots.program.join(FOLDER).join("claude").join(CURRENT).join("bin/claude"))
        .filter(|bin| bin.is_file());
    installed.map_or_else(|| "claude".to_owned(), |bin| bin.to_string_lossy().into_owned())
}

/// A tool's check: its program, what it is asked, and the variables it needs.
pub type Check = (PathBuf, Vec<&'static str>, Vec<(String, String)>);

/// How a tool's version is tried, its folder being `at` (on the server, or where a container shows it; none for one
/// from the system): its program, what it is asked (its version), and the variables it needs.
pub fn check_program(tool: &Tool, version: &str, at: Option<&Path>) -> Result<Check, String> {
    let asked = vec!["--version"];
    Ok(match (tool.how, at) {
        (How::System(programs), _) => {
            let asked = if tool.name == "tailscale" { vec!["version"] } else { vec!["-version"] };
            (PathBuf::from(programs[0]), asked, Vec::new())
        }
        (_, None) => return Err(format!("{} is not installed", tool.title)),
        (_, Some(at)) => match tool.name {
            "node" => (at.join("bin/node"), asked, Vec::new()),
            "wrangler" => (at.join("node_modules/.bin/wrangler"), asked, Vec::new()),
            "uv" => (at.join("bin/uv"), asked, Vec::new()),
            "trunk" => (at.join("bin/trunk"), asked, Vec::new()),
            "claude" => (at.join("bin/claude"), asked, vec![("DISABLE_AUTOUPDATER".into(), "1".into())]),
            "codex" | "antigravity" => (at.join("bin").join(program_name(tool.name)), asked, Vec::new()),
            "rust" => (at.join("cargo/bin/rustc"), asked, rust_env(version, at)),
            "playwright" => (at.join("node_modules/.bin/playwright-core"), asked, Vec::new()),
            "python" => {
                let found = std::fs::read_dir(at)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                    .map(|e| e.path().join("bin/python3"))
                    .find(|p| p.exists())
                    .ok_or("no Python in its folder")?;
                (found, asked, Vec::new())
            }
            _ => return Err(format!("{} has no check", tool.title)),
        },
    })
}

/// A tool's version tried on the server: its program run for its version (`at`: its folder; for one from the system,
/// none). Answers what it said.
pub async fn smoke(tool: &Tool, version: &str, at: Option<&Path>) -> Result<String, String> {
    let (program, asked, env) = check_program(tool, version, at)?;
    let mut command = tokio::process::Command::new(&program);
    command.args(&asked).envs(env);
    if let Some(at) = at {
        // (Node's own programs, npm's scripts, find the tools' Node first.)
        let node = at.parent().and_then(Path::parent).map(|tools| tools.join("node").join(CURRENT).join("bin"));
        let path: Vec<PathBuf> = node.into_iter().chain(["/usr/bin", "/bin"].map(PathBuf::from)).collect();
        command.env("PATH", std::env::join_paths(path).unwrap_or_default());
    }
    said_by(command, &program.to_string_lossy()).await
}

/// What a tool's check said: its first line, if it ran well within a minute.
pub async fn said_by(mut command: tokio::process::Command, program: &str) -> Result<String, String> {
    command.stdin(Stdio::null()).kill_on_drop(true);
    let out = tokio::time::timeout(std::time::Duration::from_secs(60), command.output())
        .await
        .map_err(|_| format!("{program} did not answer"))?
        .map_err(|e| format!("{program} could not run: {e}"))?;
    let said = String::from_utf8_lossy(if out.stdout.is_empty() { &out.stderr } else { &out.stdout }).trim().to_owned();
    if !out.status.success() {
        return Err(format!("{program} failed: {said}"));
    }
    Ok(said.lines().next().unwrap_or_default().to_owned())
}

/// A tool as `polybius tools list` shows it.
pub fn listed(layout: &Layout, tool: &Tool) -> String {
    let current = current(layout, tool.name).map(|(v, _)| v);
    let others: Vec<String> =
        versions(layout, tool.name).into_iter().map(|i| i.version).filter(|v| Some(v) != current.as_ref()).collect();
    let state = match (tool.how, &current) {
        (How::System(programs), _) => {
            if programs.iter().all(|p| Path::new(p).is_file()) {
                "from the system".to_owned()
            } else {
                "not on the system (sudo polybius install)".to_owned()
            }
        }
        (_, Some(v)) => format!("{v} in use"),
        (_, None) => "not installed".to_owned(),
    };
    let always = if tool.always { ", always on" } else { "" };
    let more = if others.is_empty() { String::new() } else { format!(" (also {})", others.join(", ")) };
    format!("{:<11} {}: {state}{more}{always}", tool.name, tool.title)
}

// The settings (Server → Settings → Tools, admins only).

/// The tools that take a key, with what it is for: used only by the key broker, outside the containers, never shown
/// again once given (only its hint).
pub const KEYED: [(&str, &str); 4] = [
    ("node", "a private npm registry's token"),
    ("wrangler", "a Cloudflare API token"),
    ("python", "a private Python package index's token"),
    ("tailscale", "a Tailscale OAuth client's secret"),
];

/// The setting that keeps a tool's key, sealed (see `secrets`).
fn key_setting(tool: &str) -> String {
    format!("tools_key_{tool}")
}

/// What a tool's key is sealed for (its associated data).
fn key_purpose(tool: &str) -> String {
    format!("tool:{tool}")
}

/// A tool's key, opened, if an admin gave one (for the key broker alone).
pub async fn key(state: &crate::AppState, tool: &str) -> Option<String> {
    let sealed = crate::db::setting(&state.accounts, &key_setting(tool)).await.ok().flatten().filter(|s| !s.is_empty())?;
    crate::secrets::open(&state.layout, &key_purpose(tool), &sealed).ok()
}

/// What the last check of the tools' versions found, and whether an update of them is under way.
static UPDATES: std::sync::Mutex<Checked> = std::sync::Mutex::new(Checked { at: None, problem: None });
static UPDATING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Clone, Debug)]
struct Checked {
    at: Option<i64>,
    problem: Option<String>,
}

fn checked() -> std::sync::MutexGuard<'static, Checked> {
    UPDATES.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The tools as the settings show them.
pub async fn overview(state: &crate::AppState) -> polybius_protocol::Tools {
    let off = turned_off(&state.accounts).await;
    let mut shown = Vec::new();
    for tool in &TOOLS {
        let system = matches!(tool.how, How::System(_));
        let version = current(&state.layout, tool.name).map(|(v, _)| v);
        let versions = versions(&state.layout, tool.name).into_iter().map(|i| i.version).collect();
        let on_system = match tool.how {
            How::System(programs) => programs.iter().all(|p| Path::new(p).is_file()),
            _ => version.is_some(),
        };
        let takes_key = KEYED.iter().any(|(name, _)| *name == tool.name);
        let key_hint = if takes_key { key(state, tool.name).await.map(|k| crate::secrets::hint(&k)) } else { None };
        shown.push(polybius_protocol::ToolState {
            name: tool.name.into(),
            title: tool.title.into(),
            always: tool.always,
            system,
            on: tool.always || !off.iter().any(|name| name == tool.name),
            installed: on_system,
            version,
            versions,
            takes_key,
            key_hint,
        });
    }
    let checked = checked().clone();
    polybius_protocol::Tools {
        tools: shown,
        checked_at: checked.at,
        updating: UPDATING.try_lock().is_err(),
        problem: checked.problem,
    }
}

async fn admin_only(state: &crate::AppState, me: &polybius_protocol::User) -> crate::error::ApiResult<()> {
    crate::access::require_of(&state.db, me, polybius_protocol::access::Act::SetTools).await
}

/// `GET /api/tools`: the tools, their versions, which are on, and their keys' hints (admins only).
pub async fn view(
    axum::extract::State(state): axum::extract::State<crate::AppState>,
    crate::auth::CurrentUser(me): crate::auth::CurrentUser,
) -> crate::error::ApiResult<axum::Json<polybius_protocol::Tools>> {
    admin_only(&state, &me).await?;
    Ok(axum::Json(overview(&state).await))
}

/// `PUT /api/tools`: turns a tool on or off (never one always on), or gives or removes its key (admins only). A tool
/// turned off is no longer given to the containers started from then on.
pub async fn edit(
    axum::extract::State(state): axum::extract::State<crate::AppState>,
    crate::auth::CurrentUser(me): crate::auth::CurrentUser,
    axum::Json(form): axum::Json<polybius_protocol::EditTool>,
) -> crate::error::ApiResult<axum::Json<polybius_protocol::Tools>> {
    use crate::error::ApiError;
    admin_only(&state, &me).await?;
    let Some(tool) = tool(&form.name) else { return Err(ApiError::BadRequest("Polybius has no such tool.".into())) };
    if let Some(on) = form.on {
        if tool.always && !on {
            return Err(ApiError::BadRequest("This tool is always on: Polybius itself needs it.".into()));
        }
        let mut off = turned_off(&state.accounts).await;
        off.retain(|name| name != tool.name);
        if !on {
            off.push(tool.name.to_owned());
        }
        let kept = serde_json::to_string(&off).map_err(|_| ApiError::Internal)?;
        crate::db::set_setting(&state.accounts, OFF, Some(&kept)).await?;
    }
    if let Some(given) = form.key {
        if !KEYED.iter().any(|(name, _)| *name == tool.name) {
            return Err(ApiError::BadRequest("This tool takes no key.".into()));
        }
        let given = given.trim();
        let sealed = if given.is_empty() {
            String::new()
        } else {
            crate::secrets::seal(&state.layout, &key_purpose(tool.name), given).map_err(|e| {
                tracing::error!("A tool's key could not be sealed: {e}");
                ApiError::Internal
            })?
        };
        crate::db::set_setting(&state.accounts, &key_setting(tool.name), Some(&sealed)).await?;
    }
    Ok(axum::Json(overview(&state).await))
}

/// `POST /api/tools/update`: brings every tool installed (and on) to its latest version now, in the background
/// (admins only). Answers at once, the tools as they are; the card follows the update.
pub async fn update_now(
    axum::extract::State(state): axum::extract::State<crate::AppState>,
    crate::auth::CurrentUser(me): crate::auth::CurrentUser,
) -> crate::error::ApiResult<axum::Json<polybius_protocol::Tools>> {
    admin_only(&state, &me).await?;
    if UPDATING.try_lock().is_err() {
        return Err(crate::error::ApiError::Conflict("The tools are being updated already.".into()));
    }
    let running = state.clone();
    tokio::spawn(async move { update_all(&running).await });
    // (The update takes its lock at once: the card shows it under way.)
    tokio::task::yield_now().await;
    Ok(axum::Json(overview(&state).await))
}

/// Brings every tool installed and on to its latest version (Playwright to the version pinned in Polybius), and installs
/// those Polybius always needs (see `wanted`) where they are missing (an installation from before the tools came with
/// Polybius, say), one after the other: each new version put in place beside the one in use, tried in a container as
/// the agents run it, and only then made current (Playwright's only once the system has the libraries its browsers
/// need); then the versions no longer kept go. It holds the build slot meanwhile, as a clean does, so nothing builds
/// with a tool while it changes: it does not run while a build holds it, nor while an update of the tools is under
/// way. Answers whether it ran.
pub async fn update_all(state: &crate::AppState) -> bool {
    let Ok(_one) = UPDATING.try_lock() else { return false };
    let _slot = match crate::builds::take_slot(&state.layout) {
        Ok(Some(slot)) => slot,
        Ok(None) => return false,
        Err(e) => {
            tracing::warn!("The tools were not updated: {e}");
            return false;
        }
    };
    let off = turned_off(&state.accounts).await;
    let sources = Sources::default();
    let mut failed = Vec::new();
    for tool in TOOLS.iter().filter(|t| !matches!(t.how, How::System(_))) {
        if off.iter().any(|name| name == tool.name) || current(&state.layout, tool.name).is_none() && !wanted(tool) {
            continue;
        }
        match refresh(&state.layout, &sources, tool).await {
            Ok(Outcome::Installed(version)) => tracing::info!("{} {version} is installed, and in use", tool.title),
            Ok(Outcome::Already(_)) => {}
            Err(e) => {
                tracing::warn!("{e}");
                failed.push(e);
            }
        }
    }
    let gone = prune(&state.layout);
    if gone > 0 {
        tracing::info!("{gone} versions of the tools no longer kept were removed");
    }
    let mut checked = checked();
    checked.at = Some(crate::db::now());
    checked.problem = (!failed.is_empty()).then(|| failed.join("\n"));
    true
}

/// Whether Polybius installs a tool by itself where it is missing: one it always needs (Playwright for the agents' browser
/// and the update's browser test, Claude Code), or one such a tool needs (Node).
fn wanted(tool: &Tool) -> bool {
    tool.always || TOOLS.iter().any(|t| t.always && t.needs.contains(&tool.name))
}

/// Brings one tool to its latest version, or installs it (see `update_all`).
async fn refresh(layout: &Layout, sources: &Sources, tool: &Tool) -> Result<Outcome, String> {
    let version = latest(layout, sources, tool).await?;
    if current(layout, tool.name).is_some_and(|(v, _)| v == version) {
        return Ok(Outcome::Already(version));
    }
    let (outcome, place) = put_in_place(layout, sources, tool, Some(&version)).await?;
    // Tried as the agents run it: in a container, from where containers show it (with the tools' Node, for those of
    // npm).
    let mut shown = vec![given(tool, &version, &place)];
    if tool.needs.contains(&"node")
        && let (Some(node), Some((node_version, node_at))) = (crate::tools::tool("node"), current(layout, "node"))
    {
        shown.push(given(node, &node_version, &node_at));
    }
    let inside = shown[0].binds.first().map(|(_, inside)| inside.clone());
    if let Some(inside) = inside
        && let Ok(command) = crate::work::tool_check(&shown, tool, &version, &inside)
    {
        let tried = said_by(command, tool.name).await;
        if let Err(e) = tried {
            return Err(format!("{} {version} does not run in a container ({e}): the version in use stays", tool.title));
        }
    }
    if tool.name == "playwright" {
        let missing = missing_libraries(layout, &place).await?;
        if !missing.is_empty() {
            return Err(format!(
                "Playwright {version} needs libraries the system does not have ({}): run `sudo polybius install --tools`; \
                 the version in use stays",
                missing.join(", ")
            ));
        }
    }
    make_current(layout, tool.name, &version)?;
    Ok(outcome)
}

// Keeping them current.

/// How many versions of a tool are kept: the one in use and the one before it.
const KEPT: usize = 2;

/// How often the tools are brought to their latest versions.
const DAILY: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// The setting that says when the tools were last brought up to date, and by which version of Polybius
/// (`<moment> <version>`): a Polybius updated since brings them up to date at its start.
const LAST_UPDATE: &str = "tools_updated";

/// Brings the tools up to date daily, and at the start of a version of Polybius that has not done it yet (an update
/// moves Playwright's pin, say), at a quiet moment: never while the build slot is held (see `update_all`).
pub fn schedule(state: crate::AppState) {
    tokio::spawn(async move {
        // (Not in the first minutes: the agents' sessions come back first.)
        tokio::time::sleep(std::time::Duration::from_secs(10 * 60)).await;
        loop {
            let last = crate::db::setting(&state.accounts, LAST_UPDATE).await.ok().flatten().unwrap_or_default();
            let (at, by) = last.split_once(' ').unwrap_or(("0", ""));
            let at: i64 = at.parse().unwrap_or(0);
            let due = crate::db::now() - at >= DAILY.as_millis() as i64 || by != crate::deploy::version();
            if due && update_all(&state).await {
                let said = format!("{} {}", crate::db::now(), crate::deploy::version());
                let _ = crate::db::set_setting(&state.accounts, LAST_UPDATE, Some(&said)).await;
            }
            tokio::time::sleep(std::time::Duration::from_secs(60 * 60)).await;
        }
    });
}

/// The versions of a tool that may go: beyond the one in use and the one before it, those no running program has
/// bound (a container started with that version keeps it until it ends: its bubblewrap's command line names it).
pub fn removable(layout: &Layout, tool: &str, running: &[String]) -> Vec<PathBuf> {
    let in_use = current(layout, tool).map(|(v, _)| v);
    let all = versions(layout, tool);
    let mut kept = 0;
    let mut gone = Vec::new();
    for installed in all {
        let at = version_folder(layout, tool, &installed.version);
        let current = in_use.as_deref() == Some(installed.version.as_str());
        if current || kept < KEPT - 1 {
            kept += usize::from(!current);
            continue;
        }
        let shown = at.to_string_lossy().into_owned();
        if !running.iter().any(|line| line.contains(&shown)) {
            gone.push(at);
        }
    }
    gone
}

/// The command lines of the programs running on the server (each one line, its arguments joined by spaces).
pub fn running_commands() -> Vec<String> {
    std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().bytes().all(|b| b.is_ascii_digit()))
        .filter_map(|e| std::fs::read(e.path().join("cmdline")).ok())
        .map(|bytes| bytes.split(|b| *b == 0).map(|a| String::from_utf8_lossy(a).into_owned()).collect::<Vec<_>>().join(" "))
        .collect()
}

/// Removes what may go of every tool (see `removable`): answers how many versions went.
pub fn prune(layout: &Layout) -> usize {
    let running = running_commands();
    let mut gone = 0;
    for tool in &TOOLS {
        for at in removable(layout, tool.name, &running) {
            match std::fs::remove_dir_all(&at) {
                Ok(()) => gone += 1,
                Err(e) => tracing::warn!("{} could not be removed: {e}", at.display()),
            }
        }
    }
    gone
}

/// The system's packages Playwright's browsers need that are not installed: what `install-deps --dry-run` would install,
/// less what the system has. Empty: nothing missing (or nothing could be told: a system without apt).
async fn missing_libraries(layout: &Layout, at: &Path) -> Result<Vec<String>, String> {
    let mut command = node(layout)?;
    command.arg(at.join("node_modules/playwright-core/cli.js")).args(["install-deps", "--dry-run"]).args(PLAYWRIGHT_BROWSERS);
    let out = command.output().await.map_err(|e| e.to_string())?;
    let said = String::from_utf8_lossy(&out.stdout);
    let packages = needed_packages(&said);
    let mut missing = Vec::new();
    for package in packages {
        let status = tokio::process::Command::new("dpkg-query")
            .args(["-W", "-f=${Status}", &package])
            .stdin(Stdio::null())
            .output()
            .await;
        match status {
            Ok(out) if String::from_utf8_lossy(&out.stdout).contains("install ok installed") => {}
            Ok(_) => missing.push(package),
            Err(_) => return Ok(Vec::new()),
        }
    }
    Ok(missing)
}

/// The system's packages the Playwright in use needs that the system lacks (what `sudo polybius install --tools`
/// installs).
pub async fn libraries_missing(layout: &Layout) -> Result<Vec<String>, String> {
    let Some((_, at)) = current(layout, "playwright") else { return Ok(Vec::new()) };
    missing_libraries(layout, &at).await
}

/// The packages in what `install-deps --dry-run` prints (its `apt-get install` line).
fn needed_packages(said: &str) -> Vec<String> {
    let Some(line) = said.lines().find(|l| l.contains("apt-get install")) else { return Vec::new() };
    let after = line.split("apt-get install").nth(1).unwrap_or_default();
    let mut packages: Vec<String> = after
        .split_whitespace()
        .filter(|w| !w.starts_with('-') && !w.contains('&') && !w.contains(';'))
        .map(|w| w.trim_matches(|c: char| c == '"' || c == '\'').to_owned())
        .filter(|w| !w.is_empty() && w.chars().all(|c| c.is_ascii_alphanumeric() || "+-.:".contains(c)))
        .collect();
    packages.sort();
    packages.dedup();
    packages
}


/// The Chromium headless shell in a Playwright version's folder (`browsers/chromium_headless_shell-<revision>/…`), the
/// agents' browser.
pub fn headless_shell(at: &Path) -> Option<PathBuf> {
    let browsers = at.join("browsers");
    let mut found: Vec<PathBuf> = std::fs::read_dir(&browsers)
        .ok()?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("chromium_headless_shell-"))
        .map(|e| e.path())
        .collect();
    found.sort();
    let folder = found.pop()?;
    let names = ["chrome-headless-shell", "headless_shell"];
    let direct = names.iter().map(|n| folder.join(n));
    let nested = std::fs::read_dir(&folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .flat_map(|e| names.iter().map(move |n| e.path().join(n)));
    direct.chain(nested).find(|p| p.is_file())
}

/// Reads all of a small file (for the tests' fixture).
#[cfg(test)]
fn read_all(path: &Path) -> Vec<u8> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path).unwrap().read_to_end(&mut bytes).unwrap();
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_polybius_always_needs_is_installed_where_it_is_missing() {
        let wanted: Vec<_> = TOOLS.iter().filter(|t| wanted(t)).map(|t| t.name).collect();
        assert_eq!(wanted, ["node", "playwright", "claude"]);
    }

    #[test]
    fn checksums_and_versions_are_read_as_their_sources_write_them() {
        let hash = "a".repeat(64);
        let sums = format!("{hash}  node-v22.1.0-linux-x64.tar.xz\n{}  other.tar.gz\n", "b".repeat(64));
        assert_eq!(checksum_in(&sums, "node-v22.1.0-linux-x64.tar.xz"), Some(hash.clone()));
        assert_eq!(checksum_in(&sums, "missing"), None);
        assert_eq!(checksum_in(&format!("{hash} *uv.tar.gz"), "uv.tar.gz"), Some(hash.clone()));
        assert_eq!(checksum_in(&hash, "anything"), Some(hash.clone()), "a file for one archive");
        assert_eq!(checksum_in("not a hash  x", "x"), None);
        let index = serde_json::json!([
            {"version": "v25.2.0", "lts": false},
            {"version": "v24.11.1", "lts": "Krypton"},
            {"version": "v22.21.0", "lts": "Jod"},
        ]);
        assert_eq!(newest_lts(&index), Some("24.11.1".into()));
        let channel = "[pkg.cargo]\nversion = \"0.92.0 (x)\"\n[pkg.rust]\nversion = \"1.91.1 (ed61e7d7e 2025-11-07)\"\n";
        assert_eq!(rust_version(channel), Some("1.91.1".into()));
        let pythons = serde_json::json!([
            {"implementation": "cpython", "version": "3.14.0", "variant": "default"},
            {"implementation": "cpython", "version": "3.14.0", "variant": "freethreaded"},
            {"implementation": "cpython", "version": "3.9.25", "variant": "default"},
            {"implementation": "pypy", "version": "3.11.13", "variant": "default"},
            {"implementation": "cpython", "version": "3.15.0a1", "variant": "default"},
        ]);
        assert_eq!(newest_python(&pythons), Some("3.14.0".into()));
        for bad in ["", "../1", "1/2", "latest", "1.0 && rm", &"9".repeat(41)] {
            assert_eq!(plain_version(bad), None, "{bad}");
        }
        assert_eq!(plain_version("v0.22.2"), Some("0.22.2".into()));
        assert_eq!(rustup_args("1.91.1").join(" "), "-y --no-modify-path --profile minimal --default-toolchain 1.91.1 \
             -c clippy -c rustfmt -t wasm32-unknown-unknown");
    }

    #[test]
    fn the_version_in_use_and_the_one_before_are_kept_and_one_still_bound() {
        let root = std::env::temp_dir().join(format!("polybius-tools-kept-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let layout = Layout::within(root.join("data"));
        for (at, version) in [(1, "1.0.0"), (2, "1.1.0"), (3, "1.2.0"), (4, "1.3.0")] {
            let folder = version_folder(&layout, "uv", version);
            std::fs::create_dir_all(&folder).unwrap();
            let installed = Installed { tool: "uv".into(), version: version.into(), source: String::new(), checked: String::new(), at };
            std::fs::write(folder.join(MARKER), serde_json::to_vec(&installed).unwrap()).unwrap();
        }
        make_current(&layout, "uv", "1.3.0").unwrap();
        let old = |v: &str| version_folder(&layout, "uv", v);
        // The one in use (1.3.0) and the one before (1.2.0) stay; 1.1.0 is still bound by a running container.
        let running = vec![format!("bwrap --ro-bind {} /opt/polybius/tools/uv/1.1.0", old("1.1.0").display())];
        assert_eq!(removable(&layout, "uv", &running), vec![old("1.0.0")]);
        assert_eq!(removable(&layout, "uv", &[]), vec![old("1.1.0"), old("1.0.0")]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_libraries_playwright_needs_are_read_from_its_dry_run() {
        let said = "sudo -- sh -c \"apt-get update&& apt-get install -y --no-install-recommends libnss3 libgtk-4-1 libx11-6 libnss3\"\n";
        assert_eq!(needed_packages(said), vec!["libgtk-4-1", "libnss3", "libx11-6"]);
        assert!(needed_packages("nothing to install").is_empty());
    }

    #[test]
    fn the_agents_browser_is_found_in_playwrights_folder() {
        let root = std::env::temp_dir().join(format!("polybius-tools-shell-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(headless_shell(&root), None);
        let shell = root.join("browsers/chromium_headless_shell-1200/chrome-headless-shell-linux64/chrome-headless-shell");
        std::fs::create_dir_all(shell.parent().unwrap()).unwrap();
        std::fs::create_dir_all(root.join("browsers/chromium-1200")).unwrap();
        std::fs::write(&shell, b"").unwrap();
        assert_eq!(headless_shell(&root), Some(shell));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn every_tool_needs_only_tools_before_it() {
        for (at, tool) in TOOLS.iter().enumerate() {
            for need in tool.needs {
                let before = TOOLS[..at].iter().any(|t| t.name == *need);
                assert!(before, "{} needs {need}, which comes after it", tool.name);
            }
        }
        assert!(tool("playwright").unwrap().always && tool("claude").unwrap().always);
        assert!(TOOLS.iter().filter(|t| t.always).all(|t| !matches!(t.how, How::System(_))));
    }

    #[test]
    fn a_container_is_given_each_tools_version_folder_and_its_variables() {
        let at = Path::new("/home/ada/.polybius/tools/rust/1.91.1");
        let rust = given(tool("rust").unwrap(), "1.91.1", at);
        let inside = Path::new("/opt/polybius/tools/rust/1.91.1");
        assert_eq!(rust.binds, vec![(at.to_owned(), inside.to_owned())]);
        assert_eq!(rust.path, vec![inside.join("cargo/bin")]);
        assert!(rust.env.contains(&("RUSTUP_TOOLCHAIN".into(), "1.91.1".into())));
        assert!(rust.env.contains(&("RUSTUP_HOME".into(), "/opt/polybius/tools/rust/1.91.1/rustup".into())));
        let python = given(tool("python").unwrap(), "3.14.0", Path::new("/t/python/3.14.0"));
        assert!(python.path.is_empty() && python.env.contains(&("UV_PYTHON_DOWNLOADS".into(), "never".into())));
        let playwright = given(tool("playwright").unwrap(), PLAYWRIGHT, Path::new("/t/playwright/1"));
        let browsers = format!("/opt/polybius/tools/playwright/{PLAYWRIGHT}/browsers");
        assert_eq!(playwright.env, vec![("PLAYWRIGHT_BROWSERS_PATH".into(), browsers)]);
        assert!(given(tool("ffmpeg").unwrap(), "", Path::new("/x")).binds.is_empty());
    }

    /// A source on the loopback: each path's bytes, served over HTTP until the test ends.
    async fn serve(files: Vec<(String, Vec<u8>)>) -> String {
        use axum::{extract::Path as Asked, http::StatusCode, routing::get};
        let files = std::sync::Arc::new(files);
        let app = axum::Router::new().route(
            "/{*path}",
            get(move |Asked(path): Asked<String>| {
                let files = files.clone();
                async move {
                    let found = files.iter().find(|(p, _)| *p == format!("/{path}")).map(|(_, b)| b.clone());
                    found.ok_or(StatusCode::NOT_FOUND)
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        format!("http://{at}")
    }

    /// A test key (Ada's) that signs a file, as a releaser's would: its public half armoured, and a signer.
    struct Signer {
        home: PathBuf,
    }

    impl Signer {
        fn new(at: &Path) -> Option<Signer> {
            let home = at.join("signer");
            std::fs::create_dir_all(&home).unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
            let made = std::process::Command::new("gpg")
                .env("GNUPGHOME", &home)
                .args(["--batch", "--pinentry-mode", "loopback", "--passphrase", "", "--quick-gen-key", "Ada <ada@example.com>"])
                .args(["ed25519", "sign", "never"])
                .output()
                .ok()?;
            made.status.success().then_some(Signer { home })
        }

        fn public(&self) -> String {
            let out = std::process::Command::new("gpg")
                .env("GNUPGHOME", &self.home)
                .args(["--batch", "--no-autostart", "--armor", "--export"])
                .output()
                .unwrap();
            String::from_utf8(out.stdout).unwrap()
        }

        fn sign(&self, file: &Path) -> Vec<u8> {
            let signature = file.with_extension("sig");
            let out = std::process::Command::new("gpg")
                .env("GNUPGHOME", &self.home)
                .args(["--batch", "--pinentry-mode", "loopback", "--passphrase", "", "--yes", "--detach-sign", "--output"])
                .arg(&signature)
                .arg(file)
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            read_all(&signature)
        }
    }

    impl Drop for Signer {
        fn drop(&mut self) {
            let _ = std::process::Command::new("gpgconf").env("GNUPGHOME", &self.home).args(["--kill", "gpg-agent"]).status();
        }
    }

    /// A tar archive (`.tar.xz` or `.tar.gz`, by `name`) of `folder` in `at`, holding `files` (path, text, executable).
    fn archive(at: &Path, name: &str, folder: &str, files: &[(&str, &str)]) -> Vec<u8> {
        use std::os::unix::fs::PermissionsExt;
        let src = at.join(format!("src-{name}"));
        for (path, text) in files {
            let file = src.join(folder).join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, text).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let flag = if name.ends_with(".xz") { "-cJf" } else { "-czf" };
        let out = at.join(name);
        let made = std::process::Command::new("tar").arg(flag).arg(&out).arg("-C").arg(&src).arg(folder).status().unwrap();
        assert!(made.success());
        read_all(&out)
    }

    fn sha(bytes: &[u8]) -> String {
        crate::ids::sha256_hex(bytes)
    }

    #[tokio::test]
    async fn node_is_installed_only_once_its_signed_checksums_vouch_for_it() {
        let Ok(platform) = platform() else { return };
        let root = std::env::temp_dir().join(format!("polybius-tools-node-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let Some(signer) = Signer::new(&root) else { return };
        let layout = Layout::within(root.join("data"));
        let name = format!("node-v24.11.1-{}.tar.xz", platform.short);
        let folder = name.trim_end_matches(".tar.xz").to_owned();
        let tarball = archive(&root, &name, &folder, &[("bin/node", "#!/bin/sh\necho v24.11.1\n"), ("lib/x", "")]);
        let sums_path = root.join("SHASUMS256.txt");
        std::fs::write(&sums_path, format!("{}  {name}\n", sha(&tarball))).unwrap();
        let signature = signer.sign(&sums_path);
        let index = br#"[{"version":"v25.0.0","lts":false},{"version":"v24.11.1","lts":"Krypton"}]"#.to_vec();
        let files = vec![
            ("/dist/index.json".to_owned(), index.clone()),
            ("/dist/v24.11.1/SHASUMS256.txt".to_owned(), read_all(&sums_path)),
            ("/dist/v24.11.1/SHASUMS256.txt.sig".to_owned(), signature.clone()),
            (format!("/dist/v24.11.1/{name}"), tarball.clone()),
        ];
        let base = serve(files).await;
        let sources = Sources { node: format!("{base}/dist"), node_keys: signer.public(), ..Sources::default() };
        let node = tool("node").unwrap();
        assert_eq!(latest(&layout, &sources, node).await.unwrap(), "24.11.1");
        assert_eq!(install(&layout, &sources, node, None).await.unwrap(), Outcome::Installed("24.11.1".into()));
        let (version, at) = current(&layout, "node").unwrap();
        assert_eq!((version.as_str(), at.clone()), ("24.11.1", version_folder(&layout, "node", "24.11.1")));
        assert!(at.join("bin/node").is_file() && at.join("lib/x").is_file());
        assert_eq!(smoke(node, &version, Some(&at)).await.unwrap(), "v24.11.1");
        assert_eq!(versions(&layout, "node")[0].version, "24.11.1");
        assert!(listed(&layout, node).contains("24.11.1 in use"));
        // Again: nothing downloaded, already there.
        assert_eq!(install(&layout, &sources, node, None).await.unwrap(), Outcome::Already("24.11.1".into()));

        // A tampered archive, checksums signed by someone else, or none: refused, and the version in use stays.
        let other = Signer::new(&root.join("other")).unwrap();
        let tampered = archive(&root, &name.replace("24.11.1", "24.12.0"), &folder.replace("24.11.1", "24.12.0"), &[
            ("bin/node", "#!/bin/sh\necho evil\n"),
        ]);
        let name2 = name.replace("24.11.1", "24.12.0");
        let honest = root.join("SHASUMS-honest.txt");
        std::fs::write(&honest, format!("{}  {name2}\n", "0".repeat(64))).unwrap();
        let foreign = root.join("SHASUMS-foreign.txt");
        std::fs::write(&foreign, format!("{}  {name2}\n", sha(&tampered))).unwrap();
        for (sums, signature, why) in [
            (read_all(&honest), signer.sign(&honest), "does not match its checksum"),
            (read_all(&foreign), other.sign(&foreign), "is not signed by one of the releasers"),
            (read_all(&foreign), Vec::new(), "is not signed by one of the releasers"),
        ] {
            let base = serve(vec![
                ("/dist/v24.12.0/SHASUMS256.txt".to_owned(), sums),
                ("/dist/v24.12.0/SHASUMS256.txt.sig".to_owned(), signature),
                (format!("/dist/v24.12.0/{name2}"), tampered.clone()),
            ])
            .await;
            let sources = Sources { node: format!("{base}/dist"), node_keys: signer.public(), ..Sources::default() };
            let refused = install(&layout, &sources, node, Some("24.12.0")).await.unwrap_err();
            assert!(refused.contains(why), "{refused}");
            assert_eq!(current(&layout, "node").unwrap().0, "24.11.1", "the version in use stays");
            assert!(!version_folder(&layout, "node", "24.12.0").exists());
        }
        // A tool that needs Node is refused until Node is there; one from the system is never installed here.
        let empty = Layout::within(root.join("empty"));
        let refused = install(&empty, &sources, tool("wrangler").unwrap(), Some("4.0.0")).await.unwrap_err();
        assert!(refused.contains("needs node first"), "{refused}");
        let refused = install(&layout, &sources, tool("ffmpeg").unwrap(), None).await.unwrap_err();
        assert!(refused.contains("system's packages"), "{refused}");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[tokio::test]
    async fn uv_trunk_and_claude_code_are_checked_against_their_published_checksums() {
        let Ok(platform) = platform() else { return };
        let root = std::env::temp_dir().join(format!("polybius-tools-dl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let layout = Layout::within(root.join("data"));
        let uv_name = format!("uv-{}.tar.gz", platform.triple);
        let uv = archive(&root, &uv_name, uv_name.trim_end_matches(".tar.gz"), &[
            ("uv", "#!/bin/sh\necho uv 0.13.10\n"),
            ("uvx", "#!/bin/sh\n"),
        ]);
        let trunk_name = format!("trunk-{}.tar.gz", platform.triple);
        let trunk = archive(&root, &trunk_name, ".", &[("trunk", "#!/bin/sh\necho trunk 0.22.2\n")]);
        let claude = b"#!/bin/sh\necho '2.1.400 (Claude Code)'\n".to_vec();
        let manifest = serde_json::json!({"platforms": {platform.short: {"checksum": sha(&claude)}}}).to_string();
        let base = serve(vec![
            ("/api/repos/astral-sh/uv/releases/latest".into(), br#"{"tag_name":"0.13.10"}"#.to_vec()),
            (format!("/gh/astral-sh/uv/releases/download/0.13.10/{uv_name}"), uv.clone()),
            (format!("/gh/astral-sh/uv/releases/download/0.13.10/{uv_name}.sha256"), format!("{}  {uv_name}\n", sha(&uv)).into()),
            ("/api/repos/trunk-rs/trunk/releases/latest".into(), br#"{"tag_name":"v0.22.2"}"#.to_vec()),
            (format!("/gh/trunk-rs/trunk/releases/download/v0.22.2/{trunk_name}"), trunk.clone()),
            (format!("/gh/trunk-rs/trunk/releases/download/v0.22.2/{trunk_name}.sha256"), sha(&trunk).into()),
            ("/claude/stable".into(), b"2.1.400\n".to_vec()),
            ("/claude/2.1.400/manifest.json".into(), manifest.into()),
            (format!("/claude/2.1.400/{}/claude", platform.short), claude),
            ("/claude/2.1.401/manifest.json".into(), serde_json::json!({"platforms": {platform.short: {"checksum": "0".repeat(64)}}}).to_string().into()),
            (format!("/claude/2.1.401/{}/claude", platform.short), b"evil".to_vec()),
        ])
        .await;
        let sources = Sources {
            github: format!("{base}/gh"),
            github_api: format!("{base}/api"),
            claude: format!("{base}/claude"),
            ..Sources::default()
        };
        // (trunk is installed with Rust: here, as if Rust were.)
        let rust = version_folder(&layout, "rust", "1.91.1");
        std::fs::create_dir_all(&rust).unwrap();
        std::fs::write(rust.join(MARKER), b"{}").unwrap();
        make_current(&layout, "rust", "1.91.1").unwrap();
        for (name, version, said) in
            [("uv", "0.13.10", "uv 0.13.10"), ("trunk", "0.22.2", "trunk 0.22.2"), ("claude", "2.1.400", "2.1.400 (Claude Code)")]
        {
            let tool = tool(name).unwrap();
            assert_eq!(install(&layout, &sources, tool, None).await.unwrap(), Outcome::Installed(version.into()), "{name}");
            let (_, at) = current(&layout, name).unwrap();
            assert_eq!(smoke(tool, version, Some(&at)).await.unwrap(), said);
        }
        assert!(current(&layout, "uv").unwrap().1.join("bin/uvx").is_file());
        let refused = install(&layout, &sources, tool("claude").unwrap(), Some("2.1.401")).await.unwrap_err();
        assert!(refused.contains("does not match its checksum"), "{refused}");
        assert_eq!(current(&layout, "claude").unwrap().0, "2.1.400");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[tokio::test]
    async fn codex_and_antigravity_are_checked_against_their_published_checksums() {
        let Ok(platform) = platform() else { return };
        let root = std::env::temp_dir().join(format!("polybius-tools-harnesses-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let layout = Layout::within(root.join("data"));
        let triple = platform.triple.replace("-gnu", "-musl");
        let codex_name = format!("codex-{triple}.tar.gz");
        let codex = archive(&root, &codex_name, ".", &[(&format!("codex-{triple}"), "#!/bin/sh\necho codex-cli 0.174.0\n")]);
        let agy = archive(&root, "agy.tar.gz", ".", &[("antigravity", "#!/bin/sh\necho 1.5.25\n")]);
        let agy_sha512 = {
            use sha2::Sha512;
            crate::ids::hex(&Sha512::digest(&agy))
        };
        let release = |digest: &str| {
            serde_json::json!({ "tag_name": "rust-v0.174.0", "assets": [
                { "name": "codex-app-server-x.tar.gz", "digest": format!("sha256:{}", "1".repeat(64)) },
                { "name": codex_name, "digest": format!("sha256:{digest}") },
            ] })
            .to_string()
        };
        let base = serve(vec![
            ("/api/repos/openai/codex/releases/latest".into(), release(&sha(&codex)).into()),
            ("/api/repos/openai/codex/releases/tags/rust-v0.174.0".into(), release(&sha(&codex)).into()),
            ("/api/repos/openai/codex/releases/tags/rust-v0.175.0".into(), release(&"0".repeat(64)).into()),
            (format!("/gh/openai/codex/releases/download/rust-v0.174.0/{codex_name}"), codex.clone()),
            (format!("/gh/openai/codex/releases/download/rust-v0.175.0/{codex_name}"), codex.clone()),
            ("/builds/antigravity.tar.gz".into(), agy),
        ])
        .await;
        // (Antigravity's updater names a build elsewhere, by its address.)
        let manifest = serde_json::json!({ "version": "1.5.25", "url": format!("{base}/builds/antigravity.tar.gz"), "sha512": agy_sha512 });
        let agy_base =
            serve(vec![(format!("/manifests/{}.json", antigravity_platform().unwrap()), manifest.to_string().into())]).await;
        let sources =
            Sources { github: format!("{base}/gh"), github_api: format!("{base}/api"), antigravity: agy_base, ..Sources::default() };
        assert_eq!(latest(&layout, &sources, tool("codex").unwrap()).await.unwrap(), "0.174.0");
        assert_eq!(latest(&layout, &sources, tool("antigravity").unwrap()).await.unwrap(), "1.5.25");
        for (name, version, said, program) in
            [("codex", "0.174.0", "codex-cli 0.174.0", "codex"), ("antigravity", "1.5.25", "1.5.25", "agy")]
        {
            let tool = tool(name).unwrap();
            assert_eq!(install(&layout, &sources, tool, None).await.unwrap(), Outcome::Installed(version.into()), "{name}");
            let (_, at) = current(&layout, name).unwrap();
            assert!(at.join("bin").join(program).is_file());
            assert_eq!(program_name(name), program);
            assert_eq!(smoke(tool, version, Some(&at)).await.unwrap(), said);
        }
        // A checksum that does not match, or a build the updater does not offer, is refused.
        let refused = install(&layout, &sources, tool("codex").unwrap(), Some("0.175.0")).await.unwrap_err();
        assert!(refused.contains("does not match its checksum"), "{refused}");
        let refused = install(&layout, &sources, tool("antigravity").unwrap(), Some("1.5.20")).await.unwrap_err();
        assert!(refused.contains("only its latest build"), "{refused}");
        assert_eq!(codex_version("rust-v0.174.0").as_deref(), Some("0.174.0"));
        assert_eq!(codex_version("0.174.0"), None);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
