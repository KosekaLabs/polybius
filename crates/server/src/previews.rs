//! The web client's previews: other versions of the interface, served beside the official one, so the team tries a new
//! look or a new feature on its own conversations before deciding whether it goes into Polybius.
//!
//! A preview is a branch `design/<name>` of the source Polybius updates from (see `updates`). Someone who may update
//! builds it (Settings → Previews): its web client alone is built, as an update builds it (in a folder of its own beside
//! the updates' build folder, with a Cargo target of its own, at the lowest priority, one build at a time, never during
//! an update), and kept in the program's `previews/<name>/`. The server stays the same: a preview is only another client
//! of it, so a branch that changes the server too cannot be tried this way.
//!
//! Anyone opens one at `/preview/<name>`: a cookie (`polybius-preview`, this device's only) then says which preview it
//! shows, and every page and file of the web client comes from that preview's folder instead of the official one (the
//! API is the same: the conversations are the real ones). `/preview` takes the cookie away, back to the official
//! client; each preview's page carries a small pill at its top that goes there, whatever the preview did to the rest.
//! A preview's pages and unhashed files are never kept by the browser, and the conditions a browser sends with what it
//! kept of the official ones are dropped, so switching never shows one in place of the other. Its client is built
//! without a commit of its own (it reads as `dev`), so it never asks for a reload as if Polybius had been updated.

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path as FsPath, PathBuf},
    sync::{LazyLock, Mutex, PoisonError},
};

use axum::{
    Json,
    extract::{Path as UrlPath, Request, State},
    http::{HeaderValue, header},
    response::{IntoResponse, Redirect, Response},
};
use polybius_protocol::{PREVIEW_COOKIE, Preview, PreviewBuild, PreviewState, Previews, User, access::Act, words::words};
use serde::{Deserialize, Serialize};
use tower::ServiceExt;
use tower_http::services::ServeDir;

use crate::{
    AppState,
    auth::CurrentUser,
    db::now,
    deploy,
    error::{ApiError, ApiResult},
    layout::Layout,
};

/// The branches that are previews start so; the rest of their name is the preview's.
const PREFIX: &str = "design/";
/// What a preview's folder says of its build.
const RECORD: &str = "preview.json";
/// How long a device keeps showing the preview it opened, in days.
const COOKIE_DAYS: i64 = 30;
/// The longest name a preview may have.
const LONGEST: usize = 48;

/// The preview being built, if one is (one at a time), and why each preview's last build failed.
static BUILDING: Mutex<Option<String>> = Mutex::new(None);
static FAILED: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Default::default);
/// Held by a build from its start to its end.
static SLOT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// What a preview's folder records of its build.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Record {
    branch: String,
    commit: String,
    at: i64,
    by: String,
}

/// Whether `name` may name a preview: letters, digits, `-`, `_` and `.` (never first, never two in a row), not too
/// long. A branch whose name is not one is not offered.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= LONGEST
        && !name.starts_with('.')
        && !name.contains("..")
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// The preview a request's cookie names, if it names a valid one.
fn chosen(headers: &axum::http::HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, _)| *name == PREVIEW_COOKIE)
        .map(|(_, value)| value.trim().to_owned())
        .filter(|name| valid_name(name))
}

/// A preview's folder, if it was built.
fn built_folder(previews: &FsPath, name: &str) -> Option<PathBuf> {
    let folder = previews.join(name);
    folder.join("index.html").is_file().then_some(folder)
}

/// What each preview built records, by name.
fn built_all(layout: &Layout) -> BTreeMap<String, Record> {
    let mut found = BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(layout.previews()) else { return found };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !valid_name(&name) {
            continue;
        }
        let record = std::fs::read(entry.path().join(RECORD)).ok().and_then(|b| serde_json::from_slice::<Record>(&b).ok());
        if let Some(record) = record
            && entry.path().join("index.html").is_file()
        {
            found.insert(name, record);
        }
    }
    found
}

// ---------------------------------------------------------------------------------------------------------------------
// Serving.

/// The web client, as each device asks for it: the official one (`web`), or the preview its cookie names, if that one
/// was built (from `previews`).
pub fn site(
    web: PathBuf,
    previews: PathBuf,
) -> impl tower::Service<Request, Response = Response, Error = std::convert::Infallible, Future: Send> + Clone + Send {
    let official = ServeDir::new(web).append_index_html_on_directories(true);
    tower::service_fn(move |mut request: Request| {
        let (official, previews) = (official.clone(), previews.clone());
        async move {
            let Some(folder) = chosen(request.headers()).and_then(|name| built_folder(&previews, &name)) else {
                let Ok(served) = official.oneshot(request).await;
                return Ok(served.map(axum::body::Body::new));
            };
            // (What the browser kept of the official client says nothing of the preview's.)
            for condition in [header::IF_NONE_MATCH, header::IF_MODIFIED_SINCE, header::IF_MATCH, header::IF_UNMODIFIED_SINCE] {
                request.headers_mut().remove(condition);
            }
            let hashed = crate::hashed_name(request.uri().path());
            let served = ServeDir::new(folder).append_index_html_on_directories(true).oneshot(request).await;
            let Ok(served) = served;
            let mut response = served.map(axum::body::Body::new);
            if !hashed {
                let headers = response.headers_mut();
                headers.remove(header::ETAG);
                headers.remove(header::LAST_MODIFIED);
                headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            }
            Ok(response)
        }
    })
}

/// `GET /preview/{name}`: this device shows that preview from now on (if it was built), from the app's start.
pub async fn open(State(state): State<AppState>, UrlPath(name): UrlPath<String>) -> Response {
    if !valid_name(&name) || built_folder(&state.layout.previews(), &name).is_none() {
        return leave(State(state)).await;
    }
    let cookie = cookie(&name, COOKIE_DAYS * 24 * 60 * 60, state.secure_cookies);
    ([(header::SET_COOKIE, cookie)], Redirect::to("/")).into_response()
}

/// `GET /preview`: this device shows the official web client again.
pub async fn leave(State(state): State<AppState>) -> Response {
    let cookie = cookie("", 0, state.secure_cookies);
    ([(header::SET_COOKIE, cookie)], Redirect::to("/")).into_response()
}

/// The preview's cookie: for the whole site, read by the page too (it says which preview it is in), for `seconds`.
fn cookie(name: &str, seconds: i64, secure: bool) -> String {
    let secure = if secure { "; Secure" } else { "" };
    format!("{PREVIEW_COOKIE}={name}; Path=/; Max-Age={seconds}; SameSite=Lax{secure}")
}

/// A preview's page with its way back to the official client: a small pill at its top, over everything (in French
/// where the browser speaks it), which the preview's own code knows nothing of.
fn with_way_back(html: &str, name: &str) -> String {
    let pill = format!(
        r#"<a id="polybius-preview-leave" href="/preview" style="position:fixed;z-index:2147483647;top:calc(env(safe-area-inset-top,0px) + 4px);left:50%;transform:translateX(-50%);padding:2px 10px;border-radius:999px;background:rgba(18,18,18,.74);color:#fff;font:600 11px/18px system-ui,sans-serif;text-decoration:none;white-space:nowrap;-webkit-backdrop-filter:blur(8px);backdrop-filter:blur(8px);box-shadow:0 0 0 1px rgba(255,255,255,.2)">Preview {name} · Leave</a><script>(()=>{{const a=document.getElementById("polybius-preview-leave");if(a&&/^fr\b/i.test(navigator.language||""))a.textContent="Aperçu {name} · Quitter"}})()</script>"#
    );
    match html.rfind("</body>") {
        Some(at) => format!("{}{pill}{}", &html[..at], &html[at..]),
        None => format!("{html}{pill}"),
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// The list, the builds, the removals.

/// `GET /api/previews`.
pub async fn view(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<Previews>> {
    Ok(Json(overview(&state, &me).await))
}

/// The previews: those built and the source's `design/` branches, by name.
async fn overview(state: &AppState, me: &User) -> Previews {
    let built = built_all(&state.layout);
    let (branches, problem) = match branches(state).await {
        Ok(branches) => (branches, None),
        Err(problem) => (BTreeMap::new(), Some(problem)),
    };
    let building = BUILDING.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let failed = FAILED.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let mut names: Vec<&String> = built.keys().chain(branches.keys()).collect();
    names.sort();
    names.dedup();
    let previews = names
        .into_iter()
        .map(|name| {
            let record = built.get(name);
            let state = if building.as_deref() == Some(name.as_str()) {
                PreviewState::Building
            } else if let Some(problem) = failed.get(name) {
                PreviewState::Failed { problem: problem.clone() }
            } else {
                PreviewState::Idle
            };
            Preview {
                name: name.clone(),
                branch: record.map_or_else(|| format!("{PREFIX}{name}"), |r| r.branch.clone()),
                built: record.map(|r| PreviewBuild { commit: r.commit.clone(), at: r.at, by: r.by.clone() }),
                tip: branches.get(name).cloned(),
                state,
                link: None,
            }
        })
        .collect();
    Previews { previews, may_build: crate::updates::may_update(me), problem, app: true, recipe: false }
}

/// The source's `design/` branches with a valid name, by preview name, with the commit each is at.
async fn branches(state: &AppState) -> Result<BTreeMap<String, String>, String> {
    let source = crate::updates::source(state).await.map_err(|e| e.to_string())?;
    let refs = crate::updates::look(state, &source).await?;
    Ok(refs
        .into_iter()
        .filter_map(|(reference, commit)| {
            let name = reference.strip_prefix("refs/heads/")?.strip_prefix(PREFIX)?;
            valid_name(name).then(|| (name.to_owned(), commit))
        })
        .collect())
}

/// `POST /api/previews/{name}`: builds the preview from its branch as it is now (those who may update).
pub async fn build_now(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    UrlPath(name): UrlPath<String>,
) -> ApiResult<Json<Previews>> {
    crate::access::require_of(&state.db, &me, Act::Update).await?;
    if !valid_name(&name) {
        return Err(ApiError::BadRequest(words("There is no such preview.")));
    }
    if deploy::under_way() {
        return Err(ApiError::Conflict(words("An update is under way: build the preview once it is done.")));
    }
    let branches = branches(&state).await.map_err(|problem| {
        ApiError::BadRequest(words("The source's branches could not be read: {problem}").with("problem", problem))
    })?;
    let Some(commit) = branches.get(&name).cloned() else {
        return Err(ApiError::NotFound(
            words("There is no branch {branch} in the source.").with("branch", format!("{PREFIX}{name}")),
        ));
    };
    let Ok(slot) = SLOT.try_lock() else {
        return Err(ApiError::Conflict(words("A preview is being built already: wait until it is done.")));
    };
    *BUILDING.lock().unwrap_or_else(PoisonError::into_inner) = Some(name.clone());
    FAILED.lock().unwrap_or_else(PoisonError::into_inner).remove(&name);
    let (task_state, by) = (state.clone(), me.username.clone());
    tokio::spawn(async move {
        let built = build(&task_state, &name, &commit, &by).await;
        if let Err(problem) = built {
            tracing::warn!("The preview {name} could not be built: {problem}");
            FAILED.lock().unwrap_or_else(PoisonError::into_inner).insert(name, problem);
        }
        *BUILDING.lock().unwrap_or_else(PoisonError::into_inner) = None;
        drop(slot);
    });
    Ok(Json(overview(&state, &me).await))
}

/// `DELETE /api/previews/{name}`: removes what was built of the preview (those who may update); its branch stays.
pub async fn remove(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    UrlPath(name): UrlPath<String>,
) -> ApiResult<Json<Previews>> {
    crate::access::require_of(&state.db, &me, Act::Update).await?;
    if !valid_name(&name) {
        return Err(ApiError::BadRequest(words("There is no such preview.")));
    }
    if BUILDING.lock().unwrap_or_else(PoisonError::into_inner).as_deref() == Some(name.as_str()) {
        return Err(ApiError::Conflict(words("This preview is being built: remove it once it is done.")));
    }
    let previews = state.layout.previews();
    let folder = previews.join(&name);
    if folder.exists() {
        let gone = previews.join(format!(".{name}.gone"));
        let removed = tokio::task::spawn_blocking(move || {
            let _ = std::fs::remove_dir_all(&gone);
            std::fs::rename(&folder, &gone)?;
            std::fs::remove_dir_all(&gone)
        })
        .await;
        if !matches!(removed, Ok(Ok(()))) {
            return Err(ApiError::Internal);
        }
    }
    FAILED.lock().unwrap_or_else(PoisonError::into_inner).remove(&name);
    Ok(Json(overview(&state, &me).await))
}

/// Builds the preview `name` from `commit` of its branch, and puts it in place of what was built of it before.
async fn build(state: &AppState, name: &str, commit: &str, by: &str) -> Result<(), String> {
    let updates = deploy::usable_build_folder(&state.layout)?;
    let folder = deploy::usable_as_build(&state.layout, deploy::beside(&updates, "-previews"))?;
    let path = deploy::build_path();
    if !std::env::split_paths(&path).any(|dir| dir.join("trunk").is_file()) {
        return Err("Trunk is not installed on the server (looked in ~/.cargo/bin, ~/.local/node/bin and the PATH).".into());
    }
    let log = state.layout.preview_log();
    if let Some(logs) = log.parent() {
        std::fs::create_dir_all(logs).map_err(|e| format!("its log could not be written ({e})"))?;
    }
    let branch = format!("{PREFIX}{name}");
    std::fs::write(
        &log,
        format!("Building the preview {name}, {branch} at {commit}, asked by {by}, in {}.\n", folder.display()),
    )
    .map_err(|e| format!("its log could not be written ({e})"))?;
    // The branch, fetched from the source and checked out (what git ignores, the build's own files, stays).
    let source = crate::updates::source(state).await.map_err(|e| e.to_string())?;
    deploy::prepare_build_folder(state, &folder, Some(&log)).await?;
    let spec = format!("+refs/heads/{branch}:refs/remotes/source/{branch}");
    let mut fetch = state.git.command();
    fetch.arg("-C").arg(&folder).args(["fetch", "--quiet", "--no-tags", "--force", &source, &spec]);
    crate::updates::remote_env(&mut fetch);
    deploy::logged(&mut fetch, &log)?;
    deploy::finish(fetch, deploy::SOURCE_TIME, "git fetch").await?;
    deploy::git(state, &folder, &["checkout", "--quiet", "--force", "--detach", commit], &log).await?;
    deploy::git(state, &folder, &["clean", "-ffdq"], &log).await?;
    // Built as an update builds its web client, without a commit of its own, but in the previews' own Cargo target:
    // in the updates' one, Cargo took this checkout's crates for theirs, and judged them by their files' times, so a
    // crate the branch left as it was (the protocol) came from the last update, newer, and the build failed.
    let _no_clean = crate::builds::hold().await;
    let web = folder.join("crates/web");
    let dist = web.join("dist-preview");
    let _ = std::fs::remove_dir_all(&dist);
    let args = ["trunk", "build", "--release", "--dist", "dist-preview"];
    deploy::note(&log, &format!("\n$ {}", args.join(" ")));
    let mut command = deploy::build_command(&path, &web, &args);
    command.env("CARGO_TARGET_DIR", folder.join("target"));
    deploy::logged(&mut command, &log)?;
    deploy::finish(command, deploy::BUILD_TIME, "trunk").await?;
    let page = std::fs::read_to_string(dist.join("index.html")).map_err(|_| "the build has no index.html".to_owned())?;
    // In place: a copy beside it first, then the old one replaced by renames.
    let previews = state.layout.previews();
    let record = Record { branch, commit: commit.to_owned(), at: now(), by: by.to_owned() };
    let name = name.to_owned();
    let staged = tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        std::fs::create_dir_all(&previews)?;
        let (part, old, place) =
            (previews.join(format!(".{name}.part")), previews.join(format!(".{name}.old")), previews.join(&name));
        let _ = std::fs::remove_dir_all(&part);
        crate::backups::copy_plain(&dist, &part)?;
        std::fs::write(part.join("index.html"), with_way_back(&page, &name))?;
        std::fs::write(part.join(RECORD), serde_json::to_vec_pretty(&record).map_err(std::io::Error::other)?)?;
        let _ = std::fs::remove_dir_all(&old);
        if place.exists() {
            std::fs::rename(&place, &old)?;
        }
        std::fs::rename(&part, &place)?;
        let _ = std::fs::remove_dir_all(&old);
        Ok(())
    })
    .await
    .map_err(|_| "it could not be put in place".to_owned())?;
    staged.map_err(|e| format!("it could not be put in place ({e})"))?;
    deploy::note(&log, "Built and in place.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use axum::http::StatusCode;

    use super::*;

    #[test]
    fn only_plain_names_are_previews() {
        for name in ["sidebar", "floating-sidebar", "v2_look", "a.b", "X1"] {
            assert!(valid_name(name), "{name}");
        }
        for name in ["", ".hidden", "a..b", "a/b", "a b", "é", "x\"", &"a".repeat(LONGEST + 1)] {
            assert!(!valid_name(name), "{name}");
        }
    }

    #[test]
    fn the_cookie_names_the_preview_shown() {
        let mut headers = axum::http::HeaderMap::new();
        assert_eq!(chosen(&headers), None);
        headers.insert(header::COOKIE, HeaderValue::from_static("polybius_session=abc; polybius-preview=sidebar"));
        assert_eq!(chosen(&headers).as_deref(), Some("sidebar"));
        headers.insert(header::COOKIE, HeaderValue::from_static("polybius-preview=../web"));
        assert_eq!(chosen(&headers), None);
        headers.insert(header::COOKIE, HeaderValue::from_static("polybius-preview="));
        assert_eq!(chosen(&headers), None);
    }

    #[test]
    fn a_preview_page_has_its_way_back() {
        let page = with_way_back("<html><body><div id=app></div></body></html>", "sidebar");
        assert!(page.contains(r#"href="/preview""#));
        assert!(page.contains("Preview sidebar · Leave"));
        assert!(page.ends_with("</body></html>"));
        assert_eq!(cookie("sidebar", 60, true), "polybius-preview=sidebar; Path=/; Max-Age=60; SameSite=Lax; Secure");
    }

    #[tokio::test]
    async fn a_device_gets_the_preview_its_cookie_names() {
        let root = std::env::temp_dir().join(format!("polybius-previews-test-{}", std::process::id()));
        let (web, previews) = (root.join("web"), root.join("previews"));
        std::fs::create_dir_all(&web).unwrap();
        std::fs::create_dir_all(previews.join("sidebar")).unwrap();
        std::fs::write(web.join("index.html"), "official").unwrap();
        std::fs::write(previews.join("sidebar").join("index.html"), "preview").unwrap();
        let site = site(web, previews);
        let text = |response: Response| async move {
            let bytes = axum::body::to_bytes(response.into_body(), 1024).await.unwrap();
            String::from_utf8(bytes.to_vec()).unwrap()
        };
        let asked = |cookie: Option<&'static str>, kept: Option<HeaderValue>| {
            let mut request = Request::builder().uri("/");
            if let Some(cookie) = cookie {
                request = request.header(header::COOKIE, cookie);
            }
            // (What a browser that kept the official page asks with it.)
            if let Some(kept) = kept {
                request = request.header(header::IF_MODIFIED_SINCE, kept);
            }
            request.body(axum::body::Body::empty()).unwrap()
        };
        let official = site.clone().oneshot(asked(None, None)).await.unwrap();
        let kept = official.headers().get(header::LAST_MODIFIED).cloned();
        assert!(kept.is_some());
        assert_eq!(text(official).await, "official");
        assert_eq!(site.clone().oneshot(asked(None, kept.clone())).await.unwrap().status(), StatusCode::NOT_MODIFIED);
        // The preview's, never "not modified" for what was kept of the official one, and never kept itself.
        let response = site.clone().oneshot(asked(Some("polybius-preview=sidebar"), kept)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers().get(header::CACHE_CONTROL).unwrap(), "no-store");
        assert_eq!(text(response).await, "preview");
        // (One not built, or gone: the official one.)
        assert_eq!(text(site.clone().oneshot(asked(Some("polybius-preview=other"), None)).await.unwrap()).await, "official");
        let _ = std::fs::remove_dir_all(&root);
    }
}
