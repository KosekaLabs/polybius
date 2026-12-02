//! Polybius's releases: where an installation that updates from its releases (see `updates`) finds them, and how it
//! checks what it downloads before it installs it (see `deploy`). Nothing is built on the server.
//!
//! A release is a GitHub Release of the project's repository (or of the repository an admin names), tagged
//! `vN-phase.i` as Phased Versioning has it; drafts and pre-releases are never installed. Following a version `vN`,
//! Polybius installs the newest release tagged in it (by phase, then revision); following a tag, that release. For each
//! machine a release holds an archive and its signature:
//!
//! - `polybius-<tag>-<target>.tar.gz`, `<target>` the machine's (`x86_64-unknown-linux-musl`,
//!   `aarch64-unknown-linux-musl`: built static, for any Linux), holding one folder, `polybius-<tag>-<target>/`: the
//!   server's binary `polybius`, the web client `web/` (its `index.html` and the rest), the browser test
//!   `tests/e2e/` (which an update runs on the new version, as it does on a build), and `LICENSE`, `NOTICE` and
//!   `README.md`;
//! - `polybius-<tag>-<target>.tar.gz.sig`: an Ed25519 signature (RFC 8032), in base64 on one line, of the statement
//!   below. It binds the archive to its tag and its name, so an older release's archive never passes for a newer one,
//!   nor one machine's for another's:
//!
//!   ```text
//!   polybius release
//!   tag v1-alameda.0
//!   archive polybius-v1-alameda.0-x86_64-unknown-linux-musl.tar.gz
//!   sha256 <the archive's SHA-256, in lowercase hexadecimal>
//!   ```
//!
//!   each line ending with a newline.
//!
//! The public keys that may sign are built into the binary (`release-keys` beside this file: one key a line, its 32
//! bytes in base64); the private key is the release workflow's secret, never in the repository. A build that carries
//! no key installs no release. `tools/release-key.sh` makes a key pair, `tools/release-archive.sh` makes an archive and
//! signs it (with OpenSSL), as the release workflow (`.github/workflows/release.yaml`) does.

use std::path::{Path, PathBuf};

use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};

use crate::{layout::Layout, updates::Follow};

/// The public keys that sign the releases, as built in.
const BUILT_IN: &str = include_str!("release-keys");
/// How large a release's archive may be, and its signature.
const MOST_ARCHIVE: u64 = 1 << 30;
const MOST_SIGNATURE: u64 = 4096;
/// How long reading the releases may take, and downloading an archive.
const LIST_TIME: std::time::Duration = std::time::Duration::from_secs(60);
const DOWNLOAD_TIME: std::time::Duration = std::time::Duration::from_secs(30 * 60);
/// The folder of the caches where a release is downloaded and unpacked.
const FOLDER: &str = "releases";

/// A public key that signs releases: an Ed25519 key's 32 bytes.
pub type Key = [u8; 32];

/// Keys a test adds to the built-in ones, so its stand-in for GitHub can sign with a key of its own.
#[cfg(test)]
pub(crate) static TEST_KEYS: std::sync::Mutex<Vec<Key>> = std::sync::Mutex::new(Vec::new());

/// The keys a release may be signed with.
pub fn keys() -> Vec<Key> {
    #[allow(unused_mut)]
    let mut keys = parse_keys(BUILT_IN);
    #[cfg(test)]
    keys.extend(TEST_KEYS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter().copied());
    keys
}

/// The keys in a list of them: one a line, its 32 bytes in base64; blank lines and those starting with `#` say
/// nothing.
pub fn parse_keys(text: &str) -> Vec<Key> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| STANDARD.decode(l).ok())
        .filter_map(|bytes| Key::try_from(bytes.as_slice()).ok())
        .collect()
}

/// The machine's target, as the releases name their archives: Linux, built static (musl), on x86-64 or ARM64.
pub fn target() -> Result<&'static str, String> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Ok("x86_64-unknown-linux-musl"),
        ("linux", "aarch64") => Ok("aarch64-unknown-linux-musl"),
        (os, arch) => Err(format!("Polybius's releases are built for Linux on x86-64 and ARM64, not for {os} on {arch}")),
    }
}

/// The archive of a release for a target: `polybius-v1-alameda.0-x86_64-unknown-linux-musl.tar.gz`.
pub fn archive_name(tag: &str, target: &str) -> String {
    format!("polybius-{tag}-{target}.tar.gz")
}

/// What a release's signature signs (see the top).
pub fn statement(tag: &str, archive: &str, sha256: &str) -> String {
    format!("polybius release\ntag {tag}\narchive {archive}\nsha256 {sha256}\n")
}

/// Checks that `signature` (base64, as its file holds it) is a signature of `statement` by one of `keys`.
pub fn verify(keys: &[Key], statement: &str, signature: &str) -> Result<(), String> {
    if keys.is_empty() {
        return Err("this build of Polybius carries no key to check a release's signature with, so it installs no \
                    release: update it in developer mode, or install a build that carries the project's key"
            .into());
    }
    let signature = STANDARD.decode(signature.trim()).map_err(|_| "its signature cannot be read".to_owned())?;
    let signed = keys.iter().any(|key| {
        ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, key).verify(statement.as_bytes(), &signature).is_ok()
    });
    if signed { Ok(()) } else { Err("its signature is not made by the project's release key".into()) }
}

/// Where a repository's releases are read: GitHub's API for a repository on GitHub, a GitHub server's own (`/api/v3`)
/// for one elsewhere. Else why not.
pub fn api_of(repository: &str) -> Result<String, String> {
    let repository = crate::updates::checked_repository(repository)?;
    let (scheme, rest) = repository.split_once("://").ok_or("not an address")?;
    let (host, path) = rest.split_once('/').ok_or("not an address")?;
    Ok(if host.eq_ignore_ascii_case("github.com") {
        format!("https://api.github.com/repos/{path}")
    } else {
        format!("{scheme}://{host}/api/v3/repos/{path}")
    })
}

/// A release, as its repository lists it: its tag, the commit it was built from (when the release names one), its
/// name, when it was published, and its files.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Release {
    pub tag: String,
    pub commit: Option<String>,
    pub name: String,
    pub published_at: Option<i64>,
    pub assets: Vec<Asset>,
}

/// A file of a release: its name, where it is downloaded from, and its size.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
}

impl Release {
    /// What it follows, as its tag names it.
    pub fn follow(&self) -> Follow {
        Follow::parse(&self.tag).unwrap_or_else(|| Follow::Branch(self.tag.clone()))
    }

    /// The file named so, if it has it.
    fn asset(&self, name: &str) -> Option<&Asset> {
        self.assets.iter().find(|a| a.name == name)
    }
}

/// A client for the releases (over HTTPS, with the system's roots; a test's loopback over HTTP).
fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(concat!("polybius/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())
}

/// The releases a repository lists (its API at `api`, see `api_of`), the newest first: those tagged `vN-phase.i`,
/// neither drafts nor pre-releases. Else why not.
pub async fn list(api: &str) -> Result<Vec<Release>, String> {
    let url = format!("{api}/releases?per_page=100");
    let asked = client()?.get(&url).header("Accept", "application/vnd.github+json").timeout(LIST_TIME).send().await;
    let response = asked.and_then(|r| r.error_for_status()).map_err(|e| reached(&e))?;
    let said: serde_json::Value = response.json().await.map_err(|e| format!("its answer cannot be read ({e})"))?;
    let listed = said.as_array().ok_or("its answer is not a list of releases")?;
    let mut releases: Vec<Release> = listed.iter().filter_map(release_in).collect();
    releases.sort_by_key(|r| std::cmp::Reverse(r.follow().order()));
    Ok(releases)
}

/// Why a request failed, in words, without the address it asked (the setting says it).
fn reached(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        "it did not answer in time".into()
    } else if let Some(status) = error.status() {
        format!("it answered {status}")
    } else if error.is_connect() {
        "it could not be reached".into()
    } else {
        // (The deepest cause says the most: "connection reset", "invalid certificate".)
        let mut cause: &dyn std::error::Error = error;
        while let Some(deeper) = cause.source() {
            cause = deeper;
        }
        cause.to_string()
    }
}

/// A release, from its entry in the API's list, if it is one Polybius installs.
fn release_in(entry: &serde_json::Value) -> Option<Release> {
    if entry["draft"].as_bool().unwrap_or(true) || entry["prerelease"].as_bool().unwrap_or(true) {
        return None;
    }
    let tag = entry["tag_name"].as_str()?;
    if !matches!(Follow::parse(tag), Some(Follow::Tag { .. })) {
        return None;
    }
    let commit = entry["target_commitish"].as_str().filter(|c| crate::repos::is_object_id(c)).map(str::to_owned);
    let published_at = entry["published_at"].as_str().and_then(|at| at.parse::<jiff::Timestamp>().ok());
    let assets = entry["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| {
            Some(Asset {
                name: a["name"].as_str()?.to_owned(),
                url: a["browser_download_url"].as_str()?.to_owned(),
                size: a["size"].as_u64().unwrap_or_default(),
            })
        })
        .collect();
    Some(Release {
        tag: tag.to_owned(),
        commit,
        name: entry["name"].as_str().filter(|n| !n.trim().is_empty()).unwrap_or(tag).to_owned(),
        published_at: published_at.map(|at| at.as_millisecond()),
        assets,
    })
}

/// The release to install for what is followed, among `releases` (the newest first): a version's newest, or the tag.
pub fn newest<'a>(releases: &'a [Release], follow: &Follow) -> Option<&'a Release> {
    releases.iter().find(|release| match (follow, release.follow()) {
        (Follow::Version(wanted), Follow::Tag { generation, .. }) => *wanted == generation,
        (Follow::Tag { .. }, tag) => tag == *follow,
        _ => false,
    })
}

/// A release downloaded and checked, unpacked: its folder (removed with `Fetched::remove`), the server's binary, the
/// web client, and the browser test (if the release has one).
#[derive(Debug)]
pub struct Fetched {
    pub folder: PathBuf,
    pub binary: PathBuf,
    pub web: PathBuf,
    pub test: Option<PathBuf>,
}

impl Fetched {
    /// Removes what was downloaded and unpacked.
    pub fn remove(&self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

/// Where releases are downloaded: `releases/` of the caches.
fn downloads(layout: &Layout) -> PathBuf {
    layout.cache().join(FOLDER)
}

/// Removes what a release's download left (an update installed it, and restarted into it).
pub fn clear(layout: &Layout) {
    let _ = std::fs::remove_dir_all(downloads(layout));
}

/// Downloads a release's archive for this machine and its signature into the caches (what an earlier one left there
/// goes first), checks the signature against `keys`, and unpacks the archive: what it holds, or why not (and nothing
/// is left).
pub async fn fetch(layout: &Layout, release: &Release, keys: &[Key], note: impl Fn(&str)) -> Result<Fetched, String> {
    let target = target()?;
    let name = archive_name(&release.tag, target);
    let archive = release.asset(&name).ok_or_else(|| format!("the release {} has no archive for this machine ({name})", release.tag))?;
    let signature = release
        .asset(&format!("{name}.sig"))
        .ok_or_else(|| format!("the release {} has no signature for its archive {name}", release.tag))?;
    if archive.size > MOST_ARCHIVE {
        return Err(format!("its archive is too large ({} bytes)", archive.size));
    }
    let folder = downloads(layout);
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).map_err(|e| format!("{} could not be made ({e})", folder.display()))?;
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700));
    }
    let fetched = async {
        let client = client()?;
        let signed = download(&client, &signature.url, &folder.join(format!("{name}.sig")), MOST_SIGNATURE)
            .await
            .map_err(|e| format!("its signature could not be downloaded ({e})"))?;
        let signature_text = std::fs::read_to_string(&signed.0).map_err(|e| format!("its signature cannot be read ({e})"))?;
        note(&format!("Downloading {name} from {}", archive.url));
        let (path, sha256) = download(&client, &archive.url, &folder.join(&name), MOST_ARCHIVE)
            .await
            .map_err(|e| format!("its archive could not be downloaded ({e})"))?;
        verify(keys, &statement(&release.tag, &name, &sha256), &signature_text)
            .map_err(|e| format!("{name} is refused: {e}"))?;
        note(&format!("{name} is signed by the project's release key (SHA-256 {sha256})."));
        let unpacked = folder.join("unpacked");
        crate::tools::untar(&path, &unpacked).await?;
        let _ = std::fs::remove_file(&path);
        let root = unpacked.join(name.trim_end_matches(".tar.gz"));
        let binary = root.join("polybius");
        let web = root.join("web");
        if !binary.is_file() || !web.join("index.html").is_file() {
            return Err(format!("{name} does not hold a server and its web client (polybius, web/index.html)"));
        }
        let test = Some(root.join("tests/e2e/app.test.mjs")).filter(|t| t.is_file());
        Ok(Fetched { folder: folder.clone(), binary, web, test })
    };
    let fetched = fetched.await;
    if fetched.is_err() {
        let _ = std::fs::remove_dir_all(&folder);
    }
    fetched
}

/// Downloads a file to `to`, `most` bytes at most: where, with its SHA-256 (lowercase hexadecimal).
async fn download(client: &reqwest::Client, url: &str, to: &Path, most: u64) -> Result<(PathBuf, String), String> {
    let asked = client.get(url).timeout(DOWNLOAD_TIME).send().await;
    let mut response = asked.and_then(|r| r.error_for_status()).map_err(|e| reached(&e))?;
    let mut file = tokio::fs::File::create(to).await.map_err(|e| format!("{}: {e}", to.display()))?;
    let (mut hash, mut size) = (Sha256::new(), 0u64);
    while let Some(chunk) = response.chunk().await.map_err(|e| reached(&e))? {
        size += chunk.len() as u64;
        if size > most {
            return Err(format!("it is larger than {most} bytes"));
        }
        hash.update(&chunk);
        tokio::io::AsyncWriteExt::write_all(&mut file, &chunk).await.map_err(|e| format!("{}: {e}", to.display()))?;
    }
    tokio::io::AsyncWriteExt::flush(&mut file).await.map_err(|e| format!("{}: {e}", to.display()))?;
    let hex: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok((to.to_owned(), hex))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A test's release key (Ada's): signs statements as the release workflow would.
    pub(crate) struct Signer(ring::signature::Ed25519KeyPair);

    impl Signer {
        pub(crate) fn new() -> Signer {
            let made = ring::signature::Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
            Signer(ring::signature::Ed25519KeyPair::from_pkcs8(made.as_ref()).unwrap())
        }

        pub(crate) fn key(&self) -> Key {
            use ring::signature::KeyPair;
            Key::try_from(self.0.public_key().as_ref()).unwrap()
        }

        /// The signature file of an archive's bytes, for the release `tag`, named `archive`.
        pub(crate) fn sign(&self, tag: &str, archive: &str, bytes: &[u8]) -> Vec<u8> {
            let sha: String = Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect();
            format!("{}\n", STANDARD.encode(self.0.sign(statement(tag, archive, &sha).as_bytes()))).into_bytes()
        }
    }

    /// The archive of a release for this machine, made in `at`: a server that says it was built from `commit` for
    /// `tag`, its web client and its browser test.
    pub(crate) fn archive(at: &Path, tag: &str, commit: &str) -> (String, Vec<u8>) {
        use std::os::unix::fs::PermissionsExt;
        let name = archive_name(tag, target().unwrap());
        let folder = name.trim_end_matches(".tar.gz").to_owned();
        let root = at.join(format!("src-{tag}")).join(&folder);
        std::fs::create_dir_all(root.join("web")).unwrap();
        std::fs::create_dir_all(root.join("tests/e2e")).unwrap();
        std::fs::write(root.join("polybius"), format!("#!/bin/sh\necho 'polybius 0.0.0 (commit {commit}) from {tag}'\n")).unwrap();
        std::fs::set_permissions(root.join("polybius"), std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(root.join("web/index.html"), "<!doctype html>").unwrap();
        std::fs::write(root.join("tests/e2e/app.test.mjs"), "").unwrap();
        let out = at.join(&name);
        let made = std::process::Command::new("tar")
            .arg("-czf")
            .arg(&out)
            .arg("-C")
            .arg(root.parent().unwrap())
            .arg(&folder)
            .status()
            .unwrap();
        assert!(made.success());
        (name, std::fs::read(&out).unwrap())
    }

    /// A stand-in for GitHub on the loopback: a repository `ada/polybius` whose API lists `listed` (its download
    /// addresses `{base}` replaced with the stand-in's own), and the files at `/download/<name>`. Answers the
    /// repository's address.
    pub(crate) async fn stand_in(listed: serde_json::Value, files: Vec<(String, Vec<u8>)>) -> String {
        use axum::{extract::Path as Asked, http::StatusCode, routing::get};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let listed = listed.to_string().replace("{base}", &base);
        let files = std::sync::Arc::new(files);
        let app = axum::Router::new()
            .route("/api/v3/repos/ada/polybius/releases", get(move || async move { listed.clone() }))
            .route(
                "/download/{name}",
                get(move |Asked(name): Asked<String>| {
                    let files = files.clone();
                    async move { files.iter().find(|(n, _)| *n == name).map(|(_, b)| b.clone()).ok_or(StatusCode::NOT_FOUND) }
                }),
            );
        tokio::spawn(async move { axum::serve(listener, app).await });
        format!("{base}/ada/polybius")
    }

    /// A release as the API lists it, with each of `files` as an asset.
    pub(crate) fn listed(tag: &str, commit: &str, files: &[&str]) -> serde_json::Value {
        let assets: Vec<serde_json::Value> = files
            .iter()
            .map(|name| serde_json::json!({ "name": name, "browser_download_url": format!("{{base}}/download/{name}"), "size": 1 }))
            .collect();
        serde_json::json!({
            "tag_name": tag, "name": format!("Polybius {tag}"), "target_commitish": commit, "draft": false,
            "prerelease": false, "published_at": "2026-11-30T12:00:00Z", "assets": assets,
        })
    }

    #[test]
    fn signatures_bind_the_archive_to_its_tag_and_name() {
        let ada = Signer::new();
        let (tag, archive) = ("v1-alameda.0", "polybius-v1-alameda.0-x86_64-unknown-linux-musl.tar.gz");
        let signature = String::from_utf8(ada.sign(tag, archive, b"the archive")).unwrap();
        let sha: String = Sha256::digest(b"the archive").iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            statement(tag, archive, &sha),
            format!("polybius release\ntag {tag}\narchive {archive}\nsha256 {sha}\n")
        );
        assert_eq!(verify(&[ada.key()], &statement(tag, archive, &sha), &signature), Ok(()));
        // Another key, another tag, other bytes: refused; no key at all: said.
        assert!(verify(&[Signer::new().key()], &statement(tag, archive, &sha), &signature).is_err());
        assert!(verify(&[ada.key()], &statement("v1-alameda.1", archive, &sha), &signature).is_err());
        assert!(verify(&[ada.key()], &statement(tag, archive, &"0".repeat(64)), &signature).is_err());
        assert!(verify(&[ada.key()], &statement(tag, archive, &sha), "not base64!").is_err());
        assert!(verify(&[], &statement(tag, archive, &sha), &signature).unwrap_err().contains("no key"));
        // The keys built in, as their file lists them.
        let text = format!("# Ada's\n\n{}\nnot a key\n", STANDARD.encode(ada.key()));
        assert_eq!(parse_keys(&text), vec![ada.key()]);
        // (Every key built in reads as one.)
        let lines = BUILT_IN.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).count();
        assert_eq!(parse_keys(BUILT_IN).len(), lines);
    }

    #[test]
    fn releases_are_read_from_githubs_api() {
        assert_eq!(api_of("https://github.com/KosekaLabs/polybius").unwrap(), "https://api.github.com/repos/KosekaLabs/polybius");
        assert_eq!(api_of("https://git.example.com/ada/polybius.git").unwrap(), "https://git.example.com/api/v3/repos/ada/polybius");
        assert_eq!(api_of("http://127.0.0.1:9/ada/polybius").unwrap(), "http://127.0.0.1:9/api/v3/repos/ada/polybius");
        assert!(api_of("http://example.com/ada/polybius").is_err());
        let names = |r: &[Release]| r.iter().map(|r| r.tag.clone()).collect::<Vec<_>>();
        let entries = [
            listed("v1-alameda.0", &"a".repeat(40), &[]),
            listed("v2-alameda.0", "dev", &[]),
            listed("v1-bravo.2", &"b".repeat(40), &[]),
            listed("v1-bravo.10", &"c".repeat(40), &[]),
            listed("nightly", &"d".repeat(40), &[]),
        ];
        let mut draft = listed("v1-cyrus.0", &"e".repeat(40), &[]);
        draft["draft"] = true.into();
        let mut early = listed("v1-cyrus.1", &"e".repeat(40), &[]);
        early["prerelease"] = true.into();
        let mut releases: Vec<Release> = entries.iter().chain([&draft, &early]).filter_map(release_in).collect();
        releases.sort_by_key(|r| std::cmp::Reverse(r.follow().order()));
        assert_eq!(names(&releases), ["v2-alameda.0", "v1-bravo.10", "v1-bravo.2", "v1-alameda.0"]);
        // (A release that names a branch, not a commit: its commit is not known.)
        assert_eq!(releases[0].commit, None);
        assert_eq!(releases[1].commit.as_deref(), Some("c".repeat(40).as_str()));
        assert_eq!(releases[1].published_at, Some(1_796_040_000_000));
        // Following v1: its newest, never v2's; following v2, or a tag: that.
        let tag = |follow: &str| newest(&releases, &Follow::parse(follow).unwrap()).map(|r| r.tag.clone());
        assert_eq!(tag("v1").as_deref(), Some("v1-bravo.10"));
        assert_eq!(tag("v2").as_deref(), Some("v2-alameda.0"));
        assert_eq!(tag("v1-bravo.2").as_deref(), Some("v1-bravo.2"));
        assert_eq!(tag("v3"), None);
        assert_eq!(tag("dev"), None);
    }

    #[tokio::test]
    async fn a_release_is_unpacked_only_once_its_signature_vouches_for_it() {
        let root = std::env::temp_dir().join(format!("polybius-releases-fetch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let layout = Layout::within(root.join("data"));
        let (ada, eve) = (Signer::new(), Signer::new());
        let commit = "c".repeat(40);
        let (name, bytes) = archive(&root, "v1-bravo.2", &commit);
        let (old_name, old_bytes) = archive(&root, "v1-alameda.0", &commit);
        let sig = format!("{name}.sig");
        // Each case: what the stand-in serves as the archive and its signature.
        let cases: [(&str, Vec<u8>, Vec<u8>); 4] = [
            ("good", bytes.clone(), ada.sign("v1-bravo.2", &name, &bytes)),
            ("another key", bytes.clone(), eve.sign("v1-bravo.2", &name, &bytes)),
            // An older release's archive, signed for what it is, served as the newer one's.
            ("an older release", old_bytes.clone(), ada.sign("v1-alameda.0", &old_name, &old_bytes)),
            ("changed bytes", [bytes.as_slice(), b"\0"].concat(), ada.sign("v1-bravo.2", &name, &bytes)),
        ];
        for (case, served, signature) in cases {
            let repository =
                stand_in(serde_json::json!([listed("v1-bravo.2", &commit, &[&name, &sig])]), vec![(name.clone(), served), (sig.clone(), signature)])
                    .await;
            let releases = list(&api_of(&repository).unwrap()).await.unwrap();
            let fetched = fetch(&layout, &releases[0], &[ada.key()], |_| {}).await;
            if case == "good" {
                let fetched = fetched.unwrap();
                assert!(fetched.binary.is_file() && fetched.web.join("index.html").is_file(), "{fetched:?}");
                assert_eq!(fetched.test.as_ref().map(|t| t.ends_with("tests/e2e/app.test.mjs")), Some(true));
                assert!(!fetched.folder.join(&name).exists(), "the archive goes once unpacked");
                fetched.remove();
            } else {
                let refused = fetched.unwrap_err();
                assert!(refused.contains("is refused"), "{case}: {refused}");
            }
            assert!(!downloads(&layout).exists(), "{case}: nothing is left");
        }
        // A release without this machine's archive, or without its signature.
        let repository = stand_in(serde_json::json!([listed("v1-bravo.2", &commit, &[&name])]), vec![(name.clone(), bytes.clone())]).await;
        let releases = list(&api_of(&repository).unwrap()).await.unwrap();
        assert!(fetch(&layout, &releases[0], &[ada.key()], |_| {}).await.unwrap_err().contains("no signature"));
        let repository = stand_in(serde_json::json!([listed("v1-bravo.2", &commit, &[])]), Vec::new()).await;
        let releases = list(&api_of(&repository).unwrap()).await.unwrap();
        assert!(fetch(&layout, &releases[0], &[ada.key()], |_| {}).await.unwrap_err().contains("no archive for this machine"));
        // Files listed but not there.
        let repository = stand_in(serde_json::json!([listed("v1-bravo.2", &commit, &[&name, &sig])]), Vec::new()).await;
        let releases = list(&api_of(&repository).unwrap()).await.unwrap();
        assert!(fetch(&layout, &releases[0], &[ada.key()], |_| {}).await.unwrap_err().contains("could not be downloaded"));
        assert!(!downloads(&layout).exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn a_repository_that_cannot_be_reached_says_so() {
        // Nothing listens there.
        let closed = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap()
        };
        let unreached = list(&format!("http://{closed}/api/v3/repos/ada/polybius")).await.unwrap_err();
        assert_eq!(unreached, "it could not be reached");
        // A repository the stand-in does not have.
        let repository = stand_in(serde_json::json!([]), Vec::new()).await;
        let missing = list(&api_of(&repository.replace("/ada/", "/bo/")).unwrap()).await.unwrap_err();
        assert!(missing.starts_with("it answered 404"), "{missing}");
        assert_eq!(list(&api_of(&repository).unwrap()).await.unwrap(), Vec::new());
    }

    /// The archive `tools/release-archive.sh` makes, signed with a key `tools/release-key.sh` made (both with
    /// OpenSSL, as the release workflow does), is one an installation installs. (Without OpenSSL, not checked.)
    #[tokio::test]
    async fn the_release_scripts_make_what_an_installation_installs() {
        if std::process::Command::new("openssl").arg("version").output().is_err() {
            eprintln!("no OpenSSL: the release scripts are not checked");
            return;
        }
        let root = std::env::temp_dir().join(format!("polybius-releases-scripts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("web")).unwrap();
        let tools = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools");
        let key = root.join("release.pem");
        let made = std::process::Command::new(tools.join("release-key.sh")).arg(&key).output().unwrap();
        assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
        let public = parse_keys(&String::from_utf8_lossy(&made.stdout));
        assert_eq!(public.len(), 1);
        // (A key is never written over.)
        assert!(!std::process::Command::new(tools.join("release-key.sh")).arg(&key).status().unwrap().success());
        let commit = "e".repeat(40);
        let server = root.join("server");
        std::fs::write(&server, format!("#!/bin/sh\necho 'polybius 0.0.0 (commit {commit}) from v1-cyrus.4'\n")).unwrap();
        std::fs::write(root.join("web/index.html"), "<!doctype html>").unwrap();
        let target = target().unwrap();
        let packed = std::process::Command::new(tools.join("release-archive.sh"))
            .args(["v1-cyrus.4", "--target", target, "--server"])
            .arg(&server)
            .arg("--web")
            .arg(root.join("web"))
            .arg("--key")
            .arg(&key)
            .arg("--out")
            .arg(root.join("out"))
            .output()
            .unwrap();
        assert!(packed.status.success(), "{}", String::from_utf8_lossy(&packed.stderr));
        let name = archive_name("v1-cyrus.4", target);
        let bytes = std::fs::read(root.join("out").join(&name)).unwrap();
        let signature = std::fs::read(root.join("out").join(format!("{name}.sig"))).unwrap();
        let sig = format!("{name}.sig");
        let repository = stand_in(
            serde_json::json!([listed("v1-cyrus.4", &commit, &[&name, &sig])]),
            vec![(name.clone(), bytes), (sig.clone(), signature)],
        )
        .await;
        let releases = list(&api_of(&repository).unwrap()).await.unwrap();
        let layout = Layout::within(root.join("data"));
        let fetched = fetch(&layout, &releases[0], &public, |_| {}).await.unwrap();
        let said = std::process::Command::new(&fetched.binary).output().unwrap();
        assert!(String::from_utf8_lossy(&said.stdout).contains(&commit));
        assert!(fetched.test.is_some() && fetched.folder.join("unpacked").join(name.trim_end_matches(".tar.gz")).join("LICENSE").is_file());
        // Another key than the one it was signed with: refused.
        assert!(fetch(&layout, &releases[0], &[Signer::new().key()], |_| {}).await.unwrap_err().contains("is refused"));
        // A tag that is not a release's: no archive.
        let wrong = std::process::Command::new(tools.join("release-archive.sh")).args(["dev", "--server"]).arg(&server).output().unwrap();
        assert!(!wrong.status.success());
        let _ = std::fs::remove_dir_all(&root);
    }
}
