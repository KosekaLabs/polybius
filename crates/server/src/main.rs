//! The Polybius server: accounts, channels, direct conversations and threads behind an HTTP API, live events through a
//! WebSocket, and the web client's build. The notes, whiteboards, voice and agents grow from here (see the project's
//! `Blueprint.md`).

// (The agents' tools are listed in one `json!`, deeper than the default allows.)
#![recursion_limit = "256"]

mod access;
mod accounts;
mod address;
mod agent_access;
mod agent_jobs;
mod agent_tools;
mod agents;
mod announce;
mod approvals;
mod archive;
mod archiving;
mod auth;
mod backups;
mod bash_gate;
mod browser;
mod broker;
mod builds;
mod call_relay;
mod calls;
mod channel_data;
mod chat;
mod claude_models;
mod cli;
mod comments;
mod conduct;
mod conflicts;
mod context;
mod contributions;
mod db;
mod deploy;
mod devices;
mod due;
mod downloads;
mod drafts;
mod edits;
mod ended;
mod error;
mod faults;
mod files;
mod folders;
mod gateway;
mod handle_history;
mod harness;
mod ids;
mod inbox;
mod install;
mod instructions;
#[cfg(test)]
mod internal_words;
mod jobs;
mod joined;
mod keeper;
mod kept_folder;
mod languages;
mod launcher;
mod layout;
mod limits;
mod live;
mod local_prompt;
mod logbook;
mod manual;
mod memory;
mod mentions;
mod message_edits;
mod migration_rehearsal;
mod mirror;
mod monitor;
mod notes_order;
mod open_folders;
mod note_titles;
mod notices;
mod order;
mod orphans;
mod parties;
mod pending;
mod places;
mod presence;
mod processes;
mod passkeys;
mod profile;
mod profiles;
mod providers;
mod pulls;
mod push;
mod reads;
mod renumber;
mod releases;
mod repos;
mod resident;
mod rollback;
mod running;
mod screentime;
mod search;
mod secrets;
mod selftest;
mod server_read;
mod session_limit;
mod signing;
mod slugs;
mod sockets;
mod space;
mod suggest;
mod tickets;
mod speaking;
mod static_files;
mod subagents;
mod supervisor;
mod terminal;
mod told;
mod tools;
mod transcribe;
mod under_way;
mod updates;
#[cfg(test)]
mod upgrade;
mod usage;
mod user_files;
mod versioning;
mod voice;
mod wake;
mod wakeups;
mod whereabouts;
mod withdraw;
mod work;
mod workspace_moves;
mod workspaces;
mod writing;

use std::{env, path::PathBuf};

use axum::http::{Extensions, HeaderMap, StatusCode, Version, header};
use axum::{
    Json, Router,
    extract::DefaultBodyLimit,
    routing::{delete, get, patch, post, put},
};
use mabe::{Context, Result};
use polybius_protocol::Health;
use tower_http::{compression::CompressionLayer, trace::TraceLayer};
use tracing_subscriber::EnvFilter;

use crate::{db::Db, layout::Layout, live::Live};

/// Where the server listens unless `POLYBIUS_ADDR` says otherwise.
pub(crate) const DEFAULT_ADDR: &str = "127.0.0.1:3500";

/// What every request shares.
#[derive(Clone)]
pub struct AppState {
    pub db: Db,
    /// Where everything the workspace keeps is on disk (see `layout`).
    pub layout: Layout,
    pub live: Live,
    /// Git, and the hosted repositories.
    pub git: std::sync::Arc<repos::Git>,
    /// The key that signs notifications to people's devices (none if it could not be made: notifications are off).
    pub push: Option<std::sync::Arc<push::Keys>>,
    /// Whether the session cookie is marked `Secure` (served over HTTPS); `POLYBIUS_URL` starting with `https://`.
    pub secure_cookies: bool,
    /// The origin people open (`https://host:port`, from `POLYBIUS_URL`), accepted by the same-origin check.
    pub public_origin: String,
    /// Held while a change checks something and then writes (a channel's name is free, a thread still exists, a note
    /// was not changed meanwhile), so two such changes never interleave. Reads never take it.
    pub writes: std::sync::Arc<tokio::sync::Mutex<()>>,
    /// What follows the channels' slugs as they move, taken one batch after another outside `writes` (see `slugs`).
    pub slugs: std::sync::Arc<slugs::Work>,
    /// The installation's accounts (see `accounts`): the people and agents, sessions, invites, devices, the powers
    /// over the server and its settings.
    pub accounts: Db,
    /// Which workspace this is (see `workspaces`).
    pub workspace: std::sync::Arc<workspaces::Here>,
    /// The installation, with every workspace it serves (see `install`).
    pub link: workspaces::InstallLink,
}

impl AppState {
    /// The installation, with every workspace it serves.
    pub fn install(&self) -> std::sync::Arc<workspaces::Installation> {
        self.link.get()
    }
}

/// The origin (`scheme://host[:port]`) of a URL.
pub(crate) fn origin_of(url: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("http", url));
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    format!("{}://{}", scheme.to_ascii_lowercase(), host.to_ascii_lowercase())
}

/// The policy for the app's own pages: no frames and no plugins, and images and media only from Polybius itself (and
/// the data and blob URLs the app makes), so neither a whiteboard nor a message can load anything from another host.
async fn page_policy(request: axum::extract::Request, next: axum::middleware::Next) -> axum::response::Response {
    let api = request.uri().path().starts_with("/api/");
    let hashed = hashed_name(request.uri().path());
    let font = request.uri().path().starts_with("/fonts/");
    let mut response = next.run(request).await;
    if !api {
        let ok = response.status() == StatusCode::OK;
        let headers = response.headers_mut();
        // The fonts (Geist, open-licensed) are given to any page, so a channel's page, shown in a sandboxed frame of
        // its own origin, writes in them too.
        if font {
            headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, axum::http::HeaderValue::from_static("*"));
        }
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            axum::http::HeaderValue::from_static(
                "frame-src 'none'; object-src 'none'; img-src 'self' data: blob:; media-src 'self' data: blob:",
            ),
        );
        // A reload after an update must bring the new web client: its page, and every file without a hash in its name,
        // are asked again each time (an unchanged one answers 304); those named by their hash never change.
        if !headers.contains_key(header::CACHE_CONTROL) {
            let policy = if hashed && ok { "public, max-age=31536000, immutable" } else { "no-cache" };
            headers.insert(header::CACHE_CONTROL, axum::http::HeaderValue::from_static(policy));
        }
    }
    response
}

/// Whether a file of the web client is named by the hash of its content, as Trunk names the scripts, the WebAssembly
/// and the stylesheets it builds (`polybius-web-1a2b3c4d5e6f7a8b_bg.wasm`, `styles-1a2b3c4d5e6f7a8b.css`).
fn hashed_name(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or_default();
    let Some((stem, kind)) = name.rsplit_once('.') else { return false };
    if !matches!(kind, "js" | "wasm" | "css") {
        return false;
    }
    let stem = stem.strip_suffix("_bg").unwrap_or(stem);
    let Some((before, hash)) = stem.rsplit_once('-') else { return false };
    !before.is_empty()
        && (8..=16).contains(&hash.len())
        && hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Refuses requests that change something, and live connections, made by another site's page. The session cookie is
/// `SameSite=Lax`, but other apps on the same host (another port) are the same site to a browser, so the `Origin`
/// header a browser sends must name this app: its own host, or the address in `POLYBIUS_URL`.
async fn same_origin(
    axum::extract::State(state): axum::extract::State<AppState>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let changes = !matches!(*request.method(), axum::http::Method::GET | axum::http::Method::HEAD);
    let upgrade = request.headers().contains_key(header::UPGRADE);
    // A change to the API comes from Polybius's own page, which says so in a header no form can send (a PDF's form, run
    // by the browser's viewer on our origin, included).
    if changes && request.uri().path().starts_with("/api/") && request.headers().get("x-polybius").is_none_or(|v| v != "1") {
        let problem = polybius_protocol::Problem::new("forbidden", "Polybius was updated: reload the page.".into());
        return (StatusCode::FORBIDDEN, Json(problem)).into_response();
    }
    if (changes || upgrade)
        && let Some(origin) = request.headers().get(header::ORIGIN)
    {
        let origin = origin.to_str().unwrap_or_default().trim_end_matches('/').to_ascii_lowercase();
        let host = request.headers().get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or_default().to_ascii_lowercase();
        let own = origin.split_once("://").is_some_and(|(_, rest)| !host.is_empty() && rest == host);
        if !own && origin != state.public_origin {
            let problem =
                polybius_protocol::Problem::new("forbidden", "This request did not come from Polybius itself.".into());
            return (StatusCode::FORBIDDEN, Json(problem)).into_response();
        }
    }
    next.run(request).await
}

/// Whether a response is worth compressing: text, scripts, styles, WebAssembly, JSON and SVG, and only whole
/// responses (a byte range must stay a byte range; audio, images and fonts are compressed already).
fn worth_compressing(status: StatusCode, _: Version, headers: &HeaderMap, _: &Extensions) -> bool {
    if status != StatusCode::OK {
        return false;
    }
    let Some(kind) = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let kind = kind.split(';').next().unwrap_or_default().trim();
    kind.starts_with("text/")
        || matches!(kind, "application/javascript" | "application/wasm" | "application/json" | "image/svg+xml")
}

async fn health() -> Json<Health> {
    Json(Health { version: env!("CARGO_PKG_VERSION").to_string() })
}

fn api() -> Router<AppState> {
    Router::new()
        .route("/health", get(health))
        .route("/version", get(deploy::current))
        .route("/session", get(auth::me).delete(auth::sign_out))
        .route("/sessions", delete(auth::sign_out_everywhere))
        .route("/users", post(auth::sign_up))
        .route("/users/{id}/recovery", post(passkeys::make_recovery))
        .route("/passkeys/sign-in/start", post(passkeys::sign_in_start))
        .route("/passkeys/sign-in/finish", post(passkeys::sign_in_finish))
        .route("/passkeys/sign-up/start", post(passkeys::sign_up_start))
        .route("/passkeys/recover/start", post(passkeys::recover_start))
        .route("/passkeys/recover/finish", post(passkeys::recover_finish))
        .route("/passkeys/recover/{token}", get(passkeys::recovery_info))
        .route("/me/passkeys", get(passkeys::list))
        .route("/me/passkeys/start", post(passkeys::add_start))
        .route("/me/passkeys/finish", post(passkeys::add_finish))
        .route("/me/passkeys/{id}", delete(passkeys::remove))
        .route("/users/{id}/avatar", get(profile::avatar))
        .route("/me", patch(profile::edit))
        .route("/me/github", put(profile::link_github).delete(profile::unlink_github))
        .route("/me/commits", get(signing::get).patch(signing::edit))
        .route("/me/commits/key", post(signing::rotate))
        .route("/me/devices/{id}", patch(devices::edit).delete(devices::forget))
        .route("/me/whereabouts", put(whereabouts::tell))
        .route("/me/open-folders", get(open_folders::view))
        .route("/me/open-folders/{conversation}", put(open_folders::keep))
        .route("/me/files", get(user_files::view))
        .route("/me/files/pinned", put(user_files::pin).delete(user_files::unpin))
        .route("/me/files/recent", post(user_files::record_recent))
        .route("/me/devices/{id}/merge", post(devices::merge))
        .route("/me/devices/{id}/split", post(devices::split))
        .route(
            "/me/avatar",
            put(profile::set_avatar).delete(profile::remove_avatar).layer(DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
        .route("/invites", post(auth::invite))
        .route("/invites/accept", post(workspaces::accept_invite))
        .route("/invites/{token}", get(workspaces::invite_info))
        .route("/workspaces", get(workspaces::list).post(workspaces::make))
        .route("/parties", get(parties::list))
        .route("/parties/{id}", patch(parties::edit))
        .route("/parties/{id}/head", put(access::edit_head))
        .route("/admins", get(access::list_admins))
        .route("/parties/{id}/profile", get(profiles::profile))
        .route("/parties/{id}/time", get(profiles::time))
        .route("/parties/{id}/devices", get(devices::list))
        .route(
            "/parties/{id}/avatar",
            put(parties::set_avatar).delete(parties::remove_avatar).layer(DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
        .route("/push", get(push::key))
        .route("/push/subscriptions", post(push::subscribe).delete(push::unsubscribe))
        .route("/push/test", post(push::test))
        .route("/workspace", get(chat::workspace))
        .route("/space", patch(space::edit))
        .route("/space/instructions", get(instructions::get).put(instructions::put))
        .route(
            "/space/icon",
            get(space::icon).put(space::set_icon).delete(space::remove_icon).layer(DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
        .route("/channels", post(chat::create_channel))
        .route("/channels/archived", get(archive::list))
        .route("/channels/order", put(order::set))
        .route("/channels/{id}", patch(chat::edit_channel).delete(archive::delete_channel))
        .route("/channels/{id}/archive", post(archive::archive_channel))
        .route("/channels/{id}/unarchive", post(archive::unarchive_channel))
        .route("/channels/{id}/members", post(chat::invite_member))
        .route("/channels/{id}/members/{user_id}", delete(chat::remove_member))
        .route("/channels/{id}/leads/{user_id}", put(access::grant_lead).delete(access::revoke_lead))
        .route(
            "/channels/{id}/picture",
            get(chat::picture)
                .put(chat::set_picture)
                .delete(chat::remove_picture)
                .layer(DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
        .route("/channels/{id}/data", get(channel_data::view))
        .route("/channels/{id}/data/list", get(channel_data::list))
        .route("/channels/{id}/data/file", get(channel_data::file))
        .route("/channels/{id}/mirror", get(mirror::view).patch(mirror::edit))
        .route("/channels/{id}/mirror/key", post(mirror::new_key))
        .route("/channels/{id}/mirror/dry-run", post(mirror::dry_run_now))
        .route("/channels/{id}/mirror/publish", post(mirror::publish_by_hand))
        .route("/mirror", get(mirror::base_view).patch(mirror::edit_base))
        .route("/mirror/key", post(mirror::new_base_key))
        .route("/mirror/check", post(mirror::check_base))
        .route("/channels/{id}/repository", get(repos::view))
        .route("/channels/{id}/repository/import", post(repos::import))
        .route("/search", get(search::search))
        .route("/search/history", get(search::history).post(search::keep).delete(search::clear))
        .route("/search/history/{id}", delete(search::forget))
        .route("/channels/{id}/repository/tree", get(repos::tree))
        .route("/channels/{id}/repository/blob", get(repos::blob))
        .route(
            "/channels/{id}/repository/commits",
            get(repos::commits).post(edits::commit).layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route("/channels/{id}/repository/blobs", post(edits::upload).layer(DefaultBodyLimit::max(repos::MAX_BLOB)))
        .route("/channels/{id}/repository/commits/{rev}", get(repos::commit))
        .route("/channels/{id}/repository/compare", get(repos::compare))
        .route("/channels/{id}/pulls", get(pulls::list).post(pulls::create))
        .route("/pulls/{id}", get(pulls::view).patch(pulls::edit))
        .route("/pulls/{id}/reviews", post(pulls::review))
        .route("/backups", get(backups::view).put(backups::edit).post(backups::backup_now))
        .route("/archive-folder", get(archiving::view).put(archiving::edit))
        .route("/tools", get(tools::view).put(tools::edit))
        .route("/tools/update", post(tools::update_now))
        .route("/transcription", get(transcribe::view).put(transcribe::edit))
        .route("/transcription/corrections", put(transcribe::edit_corrections))
        .route("/transcription/hints", put(transcribe::edit_hints))
        .route("/builds", get(builds::view).put(builds::edit).post(builds::clean_now))
        .route("/agents/at-once", get(places::view).put(places::edit))
        .route("/address", get(address::view).put(address::edit))
        .route("/updates", get(updates::view).put(updates::edit))
        .route("/updates/check", post(updates::check_now))
        .route("/updates/grants/{id}", put(updates::set_grant))
        .route("/suggestions", get(suggest::view).put(suggest::edit))
        .route("/agent/jobs", get(jobs::list))
        .route("/agent/stop", post(jobs::stop))
        .route("/agent/requests/{id}", post(approvals::decide))
        .route("/agent/requests/{id}/picked", put(approvals::questions::pick))
        .route("/agent/requests/{id}/answer", post(approvals::questions::answer))
        .route("/tickets", get(tickets::view).post(tickets::create))
        .route("/tickets/order", put(tickets::order))
        .route("/tickets/{id}", get(tickets::one).patch(tickets::change))
        .route("/agents", post(agents::create_route))
        .route("/agents/work", get(jobs::work))
        .route("/agents/{id}", patch(agents::rename_route))
        .route("/agents/{id}/remove", post(agents::remove_route))
        .route("/agents/{id}/setup", get(agents::view_agent).put(agents::edit_setup))
        .route("/agents/{id}/models", get(agents::models))
        .route("/agents/{id}/sign-in", post(agents::sign_in_agent).delete(agents::cancel_agent_sign_in))
        .route("/agents/{id}/sign-in/code", post(agents::sign_in_agent_code))
        .route("/agents/{id}/sign-out", post(agents::sign_out_agent))
        .route("/agents/{id}/stop", post(jobs::stop_agent))
        .route("/agents/{id}/running", get(running::view))
        .route("/agents/{id}/running/stop", post(running::stop))
        .route("/agents/{id}/wake-ups", get(wakeups::view).put(wakeups::edit))
        .route("/agents/{id}/local-prompt", get(local_prompt::view).put(local_prompt::edit))
        .route("/agents/{id}/usage", get(usage::view))
        .route("/agents/{id}/limits", get(limits::view))
        .route("/agents/{id}/subagents", get(subagents::view).put(subagents::edit))
        .route("/agents/{id}/bash-ceiling", get(bash_gate::view).put(bash_gate::edit))
        .route("/agents/{id}/session-limit", get(session_limit::view).put(session_limit::edit))
        .route("/agents/{id}/context-window", get(context::view).put(context::edit))
        .route("/agents/{id}/idle-compact", get(context::view_mark).put(context::edit_mark))
        .route("/agents/{id}/session/new", post(context::new_session))
        .route("/agents/{id}/archived", get(archive::view_access).put(archive::edit_access))
        .route("/agents/{id}/folders", get(agent_access::view_folders).put(agent_access::edit_folders))
        .route("/agents/{id}/gpu", get(agent_access::view_gpu).put(agent_access::edit_gpu))
        .route("/agents/{id}/archiving", get(archiving::view_agent).put(archiving::edit_agent))
        .route("/agents/{id}/server", get(server_read::view).put(server_read::edit))
        .route("/agents/{id}/memory", get(memory::api::list).delete(memory::api::erase_all))
        .route("/agents/{id}/memory/core", get(memory::api::core))
        .route("/agents/{id}/memory/source", get(memory::api::source).put(memory::api::set_source))
        .route("/agents/{id}/memory/import", post(memory::api::import))
        .route("/agents/{id}/memory/decide", post(memory::api::decide))
        .route("/agents/{id}/memory/mine", get(memory::api::mine).delete(memory::api::erase_mine))
        .route("/channels/{id}/memory", get(memory::api::of_channel))
        .route("/memories/{id}", patch(memory::api::edit).delete(memory::api::erase))
        .route("/memories/{id}/forget", post(memory::api::forget))
        .route("/memories/{id}/history", get(memory::api::history))
        .route("/pulls/{id}/merge", post(pulls::merge))
        .route("/pulls/{id}/comments", get(comments::list))
        .route("/pulls/{id}/conflicts", get(conflicts::list))
        .route("/pulls/{id}/resolve", post(conflicts::resolve).layer(DefaultBodyLimit::max(32 * 1024 * 1024)))
        .route("/channels/{id}/messages", get(chat::list_messages).post(chat::post_message))
        .route("/channels/{id}/requests", get(approvals::waiting))
        .route("/channels/{id}/suggest", post(suggest::suggest))
        .route("/channels/{id}/reads", get(reads::list).post(reads::read))
        .route("/reads", get(reads::mine))
        .route("/channels/{id}/voice-positions", get(voice::positions))
        .route("/directs", post(chat::open_direct))
        .route("/messages/{id}", get(chat::get_message).patch(chat::edit_message).delete(chat::delete_message))
        .route("/messages/{id}/edits", get(message_edits::versions))
        .route("/uploads", post(files::upload).layer(DefaultBodyLimit::max(files::MAX_UPLOAD)))
        .route(
            "/voice/live/{key}/{seq}",
            put(transcribe::live::piece).layer(DefaultBodyLimit::max(transcribe::live::MOST_PIECE)),
        )
        .route("/voice/live/{key}", get(transcribe::live::heard).delete(transcribe::live::discard))
        .route("/faults", get(faults::showing))
        .route("/faults/{id}", delete(faults::close))
        .route("/errors", get(faults::day))
        .route("/files/{id}", get(files::serve))
        .route("/files/{id}/page", get(files::page))
        .route("/attachments/{id}", get(files::attachment).patch(files::edit_transcript))
        .route("/attachments/{id}/position", put(voice::set_position))
        .route("/channels/{id}/tree", get(folders::tree))
        .route(
            "/channels/{id}/note",
            get(folders::read_note).put(folders::save_note).layer(DefaultBodyLimit::max(64 * 1024 * 1024)),
        )
        .route("/channels/{id}/folders", post(folders::create_folder))
        .route("/channels/{id}/move", post(folders::move_entry))
        .route("/channels/{id}/icon", put(folders::set_icon))
        .route("/channels/{id}/entry", delete(folders::delete_entry))
        .route("/channels/{id}/entry/archive", post(folders::archive_entry))
        .route(
            "/channels/{id}/raw",
            get(folders::raw).post(folders::upload_raw).layer(DefaultBodyLimit::max(files::MAX_UPLOAD)),
        )
        .route("/channels/{id}/archive", get(folders::archive))
        .route("/live", get(live::connect))
        .route("/calls/ice", get(calls::ice))
        .merge(terminal::routes(terminal::shared()))
        .merge(monitor::routes())
        .merge(browser::watching::routes())
}

/// Held while a process uses a workspace (an exclusive lock on its lock file): never two at once, the server and a
/// command alike.
pub struct WorkspaceLock(#[allow(dead_code)] std::fs::File);

/// Takes the workspace's lock, or says who holds it.
pub fn lock_workspace(layout: &Layout) -> Result<WorkspaceLock> {
    use std::os::fd::AsRawFd;
    let file = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(layout.lock())
        .context("Could not open the workspace's lock.")?;
    // SAFETY: flock only reads the descriptor, which `file` keeps open for as long as the lock is held.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        mabe::bail!(
            "Another Polybius is using the workspace in {} (the server, or a command): stop it first.",
            layout.root().display()
        );
    }
    Ok(WorkspaceLock(file))
}

/// Opens the workspace laid out as `layout` says: its folders made, its database migrated, the installation's accounts
/// opened beside it (the workspace their first, at their first start: see `accounts`), git found. What the server
/// and the command line share; the caller holds the workspace's lock.
pub async fn open_workspace(layout: Layout) -> Result<AppState> {
    address::check_configured_url()?;
    let (layout, db) = open_database(layout).await?;
    let (accounts, row) = accounts::open(&layout, &db).await?;
    // (The session cookie is named after the address people open, before any request: see `auth::session_cookie_for`.)
    let url = address::url_in(&accounts).await.context("Could not read the address people open.")?;
    let install = workspaces::Installation::new(accounts, &url);
    open_in(&install, layout, db, &row).await
}

/// A workspace's folders made and its database opened and migrated, as laid out by `layout` (made absolute).
pub async fn open_database(layout: Layout) -> Result<(Layout, Db)> {
    address::own_address()?;
    // Absolute, so the paths handed to other programs (the transcription command) work wherever they run.
    let layout = layout.resolved().context(format!("Could not resolve the data folder {}.", layout.root().display()))?;
    layout.establish().context(format!("Could not make the workspace's folders in {}.", layout.data().display()))?;
    // A workspace whose folder says it is there and whose database is not is never made anew, empty.
    if let Err(problem) = crate::layout::guard(&layout) {
        mabe::bail!("{problem}");
    }
    let (files, avatars, people) = (layout.files(), layout.avatars(), layout.people_avatars());
    for dir in [&files, &avatars, &people] {
        std::fs::create_dir_all(dir).context(format!("Could not create the data folder {}.", dir.display()))?;
    }
    // The data folder ignores itself, so a workspace's data can never be committed by mistake when it lives inside a
    // checkout of the repository (the default, `data`, does).
    let ignore = layout.ignore_file();
    if !ignore.exists() {
        std::fs::write(&ignore, "# Polybius's data: never committed.\n*\n")
            .context("Could not write the data folder's .gitignore.")?;
    }
    for dir in [&files, &avatars] {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                if entry.file_name().to_string_lossy().ends_with(".part") {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
    }
    let db_path = layout.database().to_string_lossy().into_owned();
    let db = Db::open(&db_path).await?;
    // (Its files named as their attachments are, once its database names them so.)
    crate::files::name_files_by_identifier(&files);
    crate::layout::name_copies_by_identifier(&layout.channels());
    crate::layout::name_channel_files_by_identifier(&layout);
    crate::layout::name_people_files_by_identifier(&layout);
    crate::layout::note_established(&layout).context("Could not note the workspace in the data folder.")?;
    Ok((layout, db))
}

/// Opens a workspace of the installation `install`, laid out as `layout`, its database `db` open, as the accounts know
/// it (`row`): its copy of its parties written from the accounts, what always holds of its roles settled, its
/// repositories ready; then served by the installation.
pub async fn open_in(
    install: &std::sync::Arc<workspaces::Installation>,
    layout: Layout,
    db: Db,
    row: &accounts::WorkspaceRow,
) -> Result<AppState> {
    let accounts = install.accounts.clone();
    // Its copy of its parties and of the server's powers, as the accounts keep them.
    accounts::mirror_parties(&accounts, &db, row.id, None).await.context("Could not copy the workspace's parties.")?;
    accounts::mirror_grants(&accounts, &db).await.context("Could not copy the server's powers.")?;
    // The address people open, with the port chosen (the origin checked against keeps the port the server started
    // with; a page from another port passes as the server's own host).
    let url = address::url_in(&accounts).await.context("Could not read the workspace's address.")?;
    let push = match push::load_guarded(&accounts, &layout).await {
        Ok(keys) => Some(std::sync::Arc::new(keys)),
        Err(e) => {
            tracing::error!("Notifications are off: {e}");
            None
        }
    };
    let git =
        repos::Git::start(PathBuf::from(env::var("POLYBIUS_GIT").unwrap_or_else(|_| "git".to_string())), layout.clone()).await;
    // Where each channel's repository is, known from the start.
    if let Err(e) = repos::place_all(&db, &git).await {
        tracing::error!("Could not tell where the channels' repositories are: {e:?}");
    }
    git.clear_leftovers();
    let state = AppState {
        db,
        layout,
        git: std::sync::Arc::new(git),
        live: Live::new(),
        push,
        secure_cookies: url.starts_with("https://"),
        public_origin: origin_of(&url),
        writes: std::sync::Arc::default(),
        slugs: std::sync::Arc::default(),
        accounts,
        workspace: std::sync::Arc::new(workspaces::Here::of(row)),
        link: workspaces::InstallLink::new(install),
    };
    // What always holds of roles and powers: a head, a lead in each channel.
    access::settle(&state).await.context("Could not settle the workspace's roles.")?;
    // Every channel has its repository on disk.
    repos::establish_all(&state).await.context("Could not make the channels' repositories.")?;
    // Drafts the server left when it stopped are committed now.
    folders::flush_all_drafts(&state).await;
    // The workspace's log says Polybius started.
    let version = deploy::COMMIT.map_or_else(|| "a build of its own".to_owned(), |c| c.chars().take(8).collect());
    let started = logbook::Entry::new(logbook::kind::SERVER, "Polybius", format!("Started ({version})."));
    logbook::write_workspace(&state, started).await;
    install.register(state.clone());
    Ok(state)
}

/// Whether the server runs inert (`polybius serve --inert`, see `serve`): it touches nothing beyond answering.
static INERT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the server runs inert: no notification leaves it, no channel's code is published.
pub fn inert() -> bool {
    INERT.load(std::sync::atomic::Ordering::Relaxed)
}

/// Runs the server on the workspace laid out as `layout` says: the API, the web client, the agents, the day's backups,
/// and the command line's socket. It keeps serving when the port changes: the new port's listener comes in, and the
/// old one stops taking connections (those open finish).
///
/// Inert (`inert`: the port on the loopback it serves on), for a rehearsal on a copy of the data: it opens the
/// workspaces and answers on the loopback alone, and does nothing else that touches the world or the live
/// installation: no agent, no session or job taken back, no request run again, no backup, build clean, terminal,
/// update, tools' update, call relay, command socket, Tailscale serve, transcription, notification or publication,
/// and no rollback of a version that failed to start.
pub async fn serve(layout: Layout, inert: Option<u16>) -> Result<()> {
    let data = layout.data();
    layout.establish().context(format!("Could not create the data folder {}.", data.display()))?;
    let _lock = lock_workspace(&layout)?;
    // (What the version before started, should this process have restarted in place, is waited for as it ends.)
    let inherited = orphans::adopt_inherited();
    if inherited > 0 {
        tracing::info!("{inherited} processes started before the restart are waited for as they end");
    }
    if let Some(port) = inert {
        INERT.store(true, std::sync::atomic::Ordering::Relaxed);
        return serve_inert(layout, port).await;
    }
    // (No container the server starts sees its own folders, should one lie in a tree of the system they show.)
    work::hide_from_containers(&layout);
    // (A rollback stopped in the middle is finished or undone, and a version just installed that already failed to
    // start is rolled back, here, before anything opens the workspace.)
    if let Err(problem) = deploy::recover(&layout) {
        mabe::bail!("Polybius does not start: {problem}");
    }
    // The installation's first workspace (the one its accounts adopted), then every other it has.
    let state = open_workspace(layout.clone()).await?;
    let install = state.install();
    workspaces::open_others(&install, &state.layout).await;
    // (A change of a workspace's instructions the server stopped in the middle of is finished first.)
    for workspace in install.all() {
        instructions::recover(&workspace.layout);
    }
    // (Each workspace's instructions that follow Polybius's default rules get this version's: see `conduct`.)
    conduct::settle(&install).await;
    // (Each model provider is one agent's own: those of before are given to the agents that named them, once, and those
    // of agents removed go.)
    let providers::Settled { given, removed, failed } = providers::settle(&install).await;
    if given > 0 || removed > 0 {
        tracing::info!("{given} agents were given their own model provider, and {removed} providers were removed");
    }
    if failed > 0 {
        tracing::warn!("The model providers of {failed} workspaces could not all be settled (the next start tries again)");
    }
    // (Which handle each party held when: what this version did not write itself, before anything changes a handle.)
    handle_history::settle(&install).await;
    // (Each publication rule naming someone by a username, kept before rules named them by their id: whoever has it
    // now, before anyone is renamed.)
    mirror::settle(&install).await;
    // (The signers' list as the history and every workspace's parties are now: what a version before wrote, or the
    // history just brought up to date, would leave it behind.)
    signing::write_allowed_signers(&state).await;
    // The invite printed at the last start is withdrawn, and a new one printed while there is no account (those made
    // with `polybius invite` stay).
    auth::forget_startup_invite(&state.accounts).await.context("Could not withdraw the earlier invite.")?;
    if auth::is_empty(&state.accounts).await.context("Could not count the accounts.")? {
        let invite = auth::startup_invite(&state).await.context("Could not create the first invite.")?;
        let url = address::url_in(&state.accounts).await.context("Could not read the workspace's address.")?;
        tracing::info!("No account yet. Create the first one (the workspace's admin) at {url}/?invite={}", invite.token);
    }
    let addr = address::listen_address(&state.accounts).await.context("Could not read the workspace's port.")?;
    let web = state.layout.web();
    // (The web client's files are compressed once, from now, rather than for each browser: see `static_files`.)
    static_files::warm(web.clone());
    // How many agents may be at work at once, as the admin set it, before any of them starts.
    places::start(&state).await;
    // Each workspace's own: its data converted once, every workspace's before any starts; then its agent, its looks,
    // who is here, the time spent, the drafts.
    workspaces::start_all(&install).await;
    for workspace in install.all() {
        // (The agents' key brokers, on the ports the sessions that lived through the restart know.)
        broker::restart_kept(&workspace).await;
    }
    // (The addresses of a workspace renamed before the stop that have not all followed yet follow, in a round of their
    // own.)
    workspace_moves::spawn(&install);
    // (Each repository a channel publishes to, looked at now and then for what Polybius did not push there.)
    mirror::watch(&install);
    // The installation's own, run once: backups, builds, the server's resources, the terminals, updates, the command
    // line, the address.
    backups::schedule(state.clone());
    tools::schedule(state.clone());
    builds::start(&state);
    // What the previews of the interface, removed since, left in the program's folder (see `deploy::tidy_previews`).
    let layout = state.layout.clone();
    tokio::task::spawn_blocking(move || deploy::tidy_previews(&layout));
    monitor::start(&state);
    terminal::start(&state);
    transcribe::start(&state);
    // The gateway the agents' harnesses reach their model providers through, on the loopback (see `gateway`).
    if let Err(e) = gateway::start().await {
        tracing::error!("Agents cannot work through Polybius's own harness: {e}");
    }
    updates::start(&state).await;
    call_relay::start(&state).await;
    cli::listen(state.clone());
    address::ensure_front(&state.accounts).await;
    // (Named after the port of the address people open, see `auth::session_cookie_for`; a guessed address, behind a
    // proxy, gives the port Polybius listens on, which another server on the host may give too.)
    tracing::info!("Sessions are kept in the cookie {}.", install.session_cookie());
    if address::guessed_url() {
        tracing::info!(
            "POLYBIUS_URL is not set: the session cookie is named after the port Polybius listens on. Behind a proxy, set \
             it to the address people open, so that two servers on one host keep their sign-ins apart."
        );
    }

    let app = workspaces::app(install.clone())
        .fallback_service(static_files::site(web.clone()))
        .layer(axum::middleware::from_fn_with_state(state.clone(), same_origin))
        .layer(axum::middleware::from_fn(page_policy))
        .layer(CompressionLayer::new().compress_when(worth_compressing))
        .layer(TraceLayer::new_for_http());

    let first = tokio::net::TcpListener::bind(addr).await.context(format!("Could not listen on {addr}."))?;
    // The sessions their keepers held through the restart are taken back first, before anything runs again (see
    // `keeper`).
    let said = deploy::restart_said(&state).await;
    for workspace in install.all() {
        let adopted = work::adopt_all(&workspace, &said).await;
        if !adopted.is_empty() {
            tracing::info!("{} of the agents' sessions were taken back after the restart", adopted.len());
        }
    }
    // (Those sessions are told when the workspace's instructions or Polybius's manual changed as the server started.)
    let told = conduct::tell_sessions(&install).await;
    if told > 0 {
        tracing::info!("{told} of the agents' sessions were told that the workspace's instructions changed");
    }
    let told = manual::tell_sessions(&install).await;
    if told > 0 {
        tracing::info!("{told} of the agents' sessions were told that Polybius's manual changed");
    }
    // (The keepers holding none of the sessions taken back end, with what they hold: no one would ever reach them.)
    for workspace in install.all() {
        let ended = work::sweep_keepers(&workspace).await;
        if ended > 0 {
            tracing::info!("{ended} keepers that held none of the server's sessions were ended");
        }
    }
    deploy::started(&state);
    // What was asked of each agent and not answered when the server stopped runs again.
    for workspace in install.all() {
        pending::resume(&workspace);
    }
    tracing::info!("Polybius serving the web client from {}, data in {}", web.display(), state.layout.data().display());
    let (stop, stopped) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        stop_signal().await;
        let _ = stop.send(true);
    });
    let (listeners, mut incoming) = tokio::sync::mpsc::unbounded_channel();
    address::serve_from(listeners);
    let mut serving = Vec::new();
    let mut retire: Option<tokio::sync::watch::Sender<bool>> = None;
    let mut next = Some(first);
    let mut until_stopped = stopped.clone();
    loop {
        if let Some(listener) = next.take() {
            if let Some(old) = retire.take() {
                let _ = old.send(true);
            }
            let (retiring, mut retired) = tokio::sync::watch::channel(false);
            retire = Some(retiring);
            if let Ok(at) = listener.local_addr() {
                tracing::info!("Polybius listening on http://{at}");
            }
            #[cfg(debug_assertions)]
            if work::uncontained::on() {
                tracing::warn!("Agents run uncontained (POLYBIUS_AGENTS_UNCONTAINED): for a test's stand-in, never a real agent");
            }
            let mut stopped = stopped.clone();
            let app = app.clone();
            serving.push(tokio::spawn(async move {
                axum::serve(listener, app)
                    .with_graceful_shutdown(async move {
                        tokio::select! {
                            _ = stopped.wait_for(|s| *s) => {}
                            _ = retired.wait_for(|r| *r) => {}
                        }
                    })
                    .await
            }));
        }
        tokio::select! {
            Some(listener) = incoming.recv() => next = Some(listener),
            _ = until_stopped.wait_for(|s| *s) => break,
        }
    }
    // The messages being written are kept at once, should the connections be slow to close and the system stop the
    // server outright; and again once they are closed. So are the terminals, whose shells end with the server: the next
    // start keeps them, ended.
    for workspace in install.all() {
        drafts::flush(&workspace).await;
    }
    terminal::save();
    for task in serving {
        if let Ok(Err(e)) = task.await {
            tracing::error!("The server stopped with an error: {e}");
        }
    }
    // What is being written is committed before the server goes, and the messages being written are kept.
    for workspace in install.all() {
        folders::flush_all_drafts(&workspace).await;
        drafts::flush(&workspace).await;
    }
    terminal::save();
    cli::forget_socket(&state);
    Ok(())
}

/// The server inert (see `serve`): the workspaces opened, the API and the web client on the loopback's `port`, nothing
/// else, until it is stopped.
async fn serve_inert(layout: Layout, port: u16) -> Result<()> {
    let state = open_workspace(layout).await?;
    let install = state.install();
    workspaces::open_others(&install, &state.layout).await;
    let web = state.layout.web();
    let app = workspaces::app(install.clone())
        .fallback_service(static_files::site(web.clone()))
        .layer(axum::middleware::from_fn_with_state(state.clone(), same_origin))
        .layer(axum::middleware::from_fn(page_policy))
        .layer(TraceLayer::new_for_http());
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let listener = tokio::net::TcpListener::bind(addr).await.context(format!("Could not listen on {addr}."))?;
    tracing::info!("Polybius inert on {addr}: data in {}, nothing run but the answers", state.layout.data().display());
    axum::serve(listener, app).with_graceful_shutdown(stop_signal()).await.context("The server stopped.")?;
    Ok(())
}

/// Waits until the server is told to stop: from a terminal (Ctrl-C) or by the system (systemd sends SIGTERM).
async fn stop_signal() {
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
    let terminated = async {
        match terminate.as_mut() {
            Some(signal) => {
                signal.recv().await;
            }
            None => std::future::pending::<()>().await,
        }
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        () = terminated => {}
    }
}

// Mabe's entry point is synchronous, so the async runtime is built here rather than with `#[tokio::main]`.
#[mabe::main]
fn main() -> Result<()> {
    // The command line's launcher, root's copy for everyone on the server: it hands everything to the installed
    // program, as the service's user (see `launcher`).
    launcher::launch_if_launcher();
    let args: Vec<String> = std::env::args().skip(1).collect();
    // The MCP server Claude Code runs in the agent's container (its workspace tools), its hooks, and Polybius's own
    // harness: nothing else of the server runs there.
    match args.first().map(String::as_str) {
        Some("mcp-workspace") => return agent_tools::relay(args.get(1), args.get(2..).unwrap_or_default()),
        // The hook Claude Code runs before each subagent, which asks the server whether it may start.
        Some("subagent-gate") => return subagents::gate(args.get(1)),
        // The hook Claude Code runs before each shell command, which sends what would block the agent to the background.
        Some("bash-gate") => return bash_gate::gate(args.get(1)),
        // The hook Claude Code runs after each tool: the server's time, stamped on what the tool gave.
        Some("tool-time") => return whereabouts::tool_time(),
        // The hook Claude Code runs as a compaction ends, which gives the session back the requests open for it.
        Some("session-context") => return context::session_context(args.get(1)),
        // What keeps a resident session apart from the server, through its restarts (see `keeper`).
        Some("session-keeper") => return keeper::main(args.get(1)),
        // What runs a resident session's harness in its container (see `supervisor`).
        Some("session-run") => return supervisor::main(args.get(1..).unwrap_or_default()),
        // Polybius's own harness, in the agent's container (see `harness::native`).
        Some("agent") if harness::native::runs(&args) => return harness::native::run::main(args.get(2)),
        // The bridge to Codex's and Antigravity's own programs, in the agent's container (see `harness::bridge`).
        Some("agent") if harness::bridge::runs(&args) => return harness::bridge::run::main(args.get(2)),
        // The speech-to-text model in a process of its own, one voice message at a time (see `transcribe`).
        Some(transcribe::WORKER) => return transcribe::worker(args.get(1..).unwrap_or_default()),
        _ => {}
    }
    // The program's environment file, for what the environment does not set (a command typed in a terminal).
    layout::program::load_env();
    // The server says what it does; a command only what went wrong (it prints its own answer).
    let serving = cli::serves(&args);
    let quiet = if serving { "info,tower_http=info" } else { "warn" };
    let logs = tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(quiet)))
        .with_writer(std::io::stderr);
    if serving {
        logs.init();
    } else {
        logs.without_time().with_target(false).init();
    }
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("Could not start the async runtime.")?
        .block_on(cli::run(args))
}

#[cfg(test)]
mod tests {
    #[test]
    fn hashed_names_are_told_apart() {
        for path in [
            "/polybius-web-1a2b3c4d5e6f7a8b_bg.wasm",
            "/polybius-web-1a2b3c4d5e6f7a8b.js",
            "/styles-0123456789abcdef.css",
            "/themes-89abcdef.css",
        ] {
            assert!(super::hashed_name(path), "{path} is named by its hash");
        }
        for path in [
            "/",
            "/index.html",
            "/sw.js",
            "/ui/blur.js",
            "/prompt/prompt.js",
            "/prompt/prompt.css",
            "/manifest.webmanifest",
            "/vendor/xterm/addon-fit.js",
            "/whiteboard/assets/index-BXhu7Gkt.js",
            "/-1a2b3c4d5e6f7a8b.js",
            "/icons/icon-192.png",
        ] {
            assert!(!super::hashed_name(path), "{path} is not named by its hash");
        }
    }
}
