//! Several workspaces on one server. The installation (`Installation`) holds the accounts (see `accounts`) and every
//! workspace it serves, each with its own state (`AppState`: its database, its folders, its live connections, its
//! agent) and its own router (the API as one workspace has always had it, its handlers unchanged).
//!
//! A request names its workspace in its path, `/api/w/<slug>/…`, and goes to that workspace's router (see `app`).
//! One that names none (`/api/…`: a page that does not know its workspace yet, a link in a notification) goes to the
//! first workspace of the person signed in, else to the installation's first. What belongs to the installation (signing
//! in, one's account, devices, the server's settings) reads the accounts whichever workspace's router answers.
//!
//! A request in one workspace never finds anything of another: everything it reads is in its own database, and only
//! its parties are there (anyone else gets `404`).

use polybius_protocol::words::words;
use std::sync::{Arc, RwLock};

use axum::{
    Json, Router,
    extract::{Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use polybius_protocol::{Event, Id};
use tower::ServiceExt;

use crate::{
    AppState,
    accounts::{self, WorkspaceRow},
    db::{Db, RowIds},
    error::{ApiError, ApiResult},
};

/// Which workspace a state is: its identifier and its slug (which follows its name: see `follow_name`).
#[derive(Clone, Debug)]
pub struct Here {
    pub id: Id,
    /// When it was made (Unix milliseconds): workspaces are listed in that order.
    pub created_at: i64,
    slug: Arc<std::sync::RwLock<String>>,
}

impl Here {
    pub fn of(row: &WorkspaceRow) -> Self {
        Here { id: row.id, created_at: row.created_at, slug: Arc::new(std::sync::RwLock::new(row.slug.clone())) }
    }

    /// Its slug, as its addresses have it now (`/api/w/<slug>/`, `?w=<slug>`).
    pub fn slug(&self) -> String {
        self.slug.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    fn set_slug(&self, slug: &str) {
        *self.slug.write().unwrap_or_else(std::sync::PoisonError::into_inner) = slug.to_owned();
    }
}

impl PartialEq for Here {
    fn eq(&self, other: &Self) -> bool {
        (self.id, self.slug()) == (other.id, other.slug())
    }
}

impl Eq for Here {}

/// A workspace the installation serves: its state, and its router.
#[derive(Clone)]
struct Served {
    state: AppState,
    router: Router,
}

/// How a workspace's state reaches its installation: held from the states handed out (to the server, a request, a
/// test), only known from the installation's own list of the workspaces it serves and their routers. So the two never
/// hold each other: once nothing else holds a workspace's state, the installation goes, and the workspace with it (its
/// databases and files closed).
#[derive(Clone)]
pub struct InstallLink(Link);

#[derive(Clone)]
enum Link {
    Held(Arc<Installation>),
    Known(std::sync::Weak<Installation>),
}

impl InstallLink {
    pub fn new(install: &Arc<Installation>) -> Self {
        InstallLink(Link::Held(install.clone()))
    }

    /// The installation (which outlives every request it serves: the server holds it).
    pub fn get(&self) -> Arc<Installation> {
        match &self.0 {
            Link::Held(install) => install.clone(),
            Link::Known(install) => install.upgrade().expect("the installation outlives the workspaces it serves"),
        }
    }

    /// The same link, only known (for the installation's own list).
    fn known(&self) -> Self {
        match &self.0 {
            Link::Held(install) => InstallLink(Link::Known(Arc::downgrade(install))),
            Link::Known(_) => self.clone(),
        }
    }

    /// The same link, held again (for a state handed out from the list), if the installation is still there.
    fn held(&self) -> Option<Self> {
        match &self.0 {
            Link::Held(_) => Some(self.clone()),
            Link::Known(install) => install.upgrade().map(|i| InstallLink(Link::Held(i))),
        }
    }
}

/// The installation: its accounts, and the workspaces it serves (the first first).
pub struct Installation {
    pub accounts: Db,
    served: RwLock<Vec<Served>>,
    /// The session cookie's name, after the address people open (see `auth::session_cookie_for`): the installation's
    /// own, so that one moved to another port (a test's, say) renames no other.
    session_cookie: RwLock<String>,
    /// What follows the workspaces' moves (see `workspace_moves`).
    pub moves: crate::workspace_moves::Moves,
}

impl Installation {
    /// The installation of `accounts`, people opening it at `url`.
    pub fn new(accounts: Db, url: &str) -> Arc<Self> {
        let session_cookie = RwLock::new(crate::auth::session_cookie_for(url));
        Arc::new(Installation { accounts, served: RwLock::new(Vec::new()), session_cookie, moves: Default::default() })
    }

    /// The session cookie's name now.
    pub fn session_cookie(&self) -> String {
        self.session_cookie.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// Names the session cookie after the address people open now (`url`: its port moved). Whoever was signed in under
    /// the old name signs in again, unless both addresses give it the same.
    pub fn name_session_cookie(&self, url: &str) {
        *self.session_cookie.write().unwrap_or_else(std::sync::PoisonError::into_inner) = crate::auth::session_cookie_for(url);
    }

    /// Serves a workspace (its router made from the API), or serves it anew.
    pub fn register(&self, mut state: AppState) {
        // (Kept knowing the installation, never holding it: see `InstallLink`.)
        state.link = state.link.known();
        // (Its routes as the API has them, below `/api`: the installation's router strips that, and the workspace's path.)
        let router = crate::api().with_state(state.clone());
        let mut served = self.served.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        served.retain(|s| s.state.workspace.id != state.workspace.id);
        served.push(Served { state, router });
        served.sort_by(|a, b| {
            let (a, b) = (&a.state.workspace, &b.state.workspace);
            a.created_at.cmp(&b.created_at).then_with(|| crate::ids::fixed_order(&a.id, &b.id))
        });
    }

    fn served(&self) -> Vec<Served> {
        self.served.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// A workspace's state from the list, handed out holding the installation.
    fn handed(mut state: AppState) -> AppState {
        if let Some(held) = state.link.held() {
            state.link = held;
        }
        state
    }

    /// Every workspace served, the first first.
    pub fn all(&self) -> Vec<AppState> {
        self.served().into_iter().map(|s| Self::handed(s.state)).collect()
    }

    /// The installation's first workspace (the one adopted, or made first).
    pub fn first(&self) -> Option<AppState> {
        self.served().into_iter().next().map(|s| Self::handed(s.state))
    }

    /// A workspace served, by its identifier.
    pub fn by_id(&self, id: Id) -> Option<AppState> {
        self.served().into_iter().find(|s| s.state.workspace.id == id).map(|s| Self::handed(s.state))
    }

    /// A workspace served, by its slug.
    pub fn by_slug(&self, slug: &str) -> Option<AppState> {
        self.served().into_iter().find(|s| s.state.workspace.slug() == slug).map(|s| Self::handed(s.state))
    }

    fn router_of(&self, slug: &str) -> Option<Router> {
        self.served().into_iter().find(|s| s.state.workspace.slug() == slug).map(|s| s.router)
    }

    fn router_by_id(&self, id: Id) -> Option<Router> {
        self.served().into_iter().find(|s| s.state.workspace.id == id).map(|s| s.router)
    }

    /// Writes a party's account into the copy of every workspace served that they are in, and tells each that they
    /// changed.
    pub async fn mirror(&self, user: Id) -> ApiResult<()> {
        let memberships = accounts::memberships(&self.accounts, user).await?;
        for state in self.all() {
            if !memberships.iter().any(|(w, _)| w.id == state.workspace.id) {
                continue;
            }
            accounts::mirror_parties(&self.accounts, &state.db, state.workspace.id, Some(user)).await?;
            if let Some(changed) = crate::auth::user_by_id(&state.db, user).await? {
                state.live.send_all(Event::UserUpdated(changed));
            }
        }
        Ok(())
    }

    /// Writes the powers over the server into every workspace served.
    pub async fn mirror_grants(&self) -> ApiResult<()> {
        for state in self.all() {
            accounts::mirror_grants(&self.accounts, &state.db).await?;
        }
        Ok(())
    }

    /// Sends an event of the installation's (an update's progress, a change to the server's powers) to every
    /// workspace's connections, to `to` alone if given.
    pub fn send_everywhere(&self, to: Option<Vec<Id>>, event: Event) {
        for state in self.all() {
            state.live.send(to.clone(), event.clone());
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Routing.

/// The answer to a request for a workspace that is not there (or not one's own).
fn no_workspace() -> Response {
    ApiError::NotFound("This workspace does not exist.".into()).into_response()
}

/// The installation's router: the API (`/api/…`, see `dispatch`); the caller adds the web client's files and the
/// layers. (A nested service, so that the workspace's router alone reads the path's parameters: a route of this router
/// with parameters of its own would hand them on to every handler.)
pub fn app(install: Arc<Installation>) -> Router {
    let api = tower::service_fn(move |request: Request| {
        let install = install.clone();
        async move { Ok::<_, std::convert::Infallible>(dispatch(&install, request).await) }
    });
    Router::new().nest_service("/api", api)
}

/// A request to the API, as `app` hands it on (`/api` taken off): `/w/{slug}/…` goes to that workspace (`named`),
/// anything else to the default one (`default`).
async fn dispatch(install: &Installation, request: Request) -> Response {
    if request.uri().path().starts_with("/w/") { named(install, request).await } else { default(install, request).await }
}

/// `/w/{slug}/…`: the request goes to that workspace's router, as `/…`.
async fn named(install: &Installation, mut request: Request) -> Response {
    let path = request.uri().path().to_owned();
    let Some(after) = path.strip_prefix("/w/") else { return no_workspace() };
    let (slug, rest) = after.split_once('/').unwrap_or((after, ""));
    let Some(router) = install.router_of(slug) else { return no_workspace() };
    let query = request.uri().query().map(|q| format!("?{q}")).unwrap_or_default();
    let Ok(uri) = format!("/{rest}{query}").parse() else { return no_workspace() };
    *request.uri_mut() = uri;
    router.oneshot(request).await.unwrap_or_else(|never| match never {})
}

/// `/…` naming no workspace: the request goes to the first workspace of the person signed in (by the session its
/// cookie carries), else to the installation's first.
async fn default(install: &Installation, request: Request) -> Response {
    let mut chosen = None;
    if let Some(hash) = crate::auth::session_hash(install, request.headers())
        && let Ok(Some(user)) = accounts::session_user(&install.accounts, &hash).await
        && let Ok(memberships) = accounts::memberships(&install.accounts, user).await
    {
        chosen = memberships.iter().find_map(|(w, _)| install.router_by_id(w.id));
    }
    let Some(router) = chosen.or_else(|| install.served().into_iter().next().map(|s| s.router)) else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(polybius_protocol::Problem::new("unavailable", "No workspace yet.".into())),
        )
            .into_response();
    };
    router.oneshot(request).await.unwrap_or_else(|never| match never {})
}

// ---------------------------------------------------------------------------------------------------------------------
// Opening and starting.

/// Where a workspace of the installation is laid out, beside the first one's (`first`): its own folder in the data
/// folder's `workspaces/` (none if the accounts name no folder for it).
pub fn layout_for(first: &crate::layout::Layout, row: &WorkspaceRow) -> Option<crate::layout::Layout> {
    let agent = crate::layout::default_agent();
    (!row.folder.is_empty()).then(|| first.sibling(&row.folder, &agent))
}

/// Opens every workspace of the installation not served yet (and not archived), beside the first one's layout
/// (`first`). One that cannot be opened is said and left out.
pub async fn open_others(install: &Arc<Installation>, first: &crate::layout::Layout) {
    let rows = match accounts::workspaces(&install.accounts).await {
        Ok(rows) => rows,
        Err(e) => {
            tracing::error!("Could not list the installation's workspaces: {e:?}");
            return;
        }
    };
    for row in rows.iter().filter(|r| r.archived_at.is_none() && install.by_id(r.id).is_none()) {
        let Some(layout) = layout_for(first, row) else {
            tracing::error!("The workspace {} has no folder of its own: it is not served.", row.slug);
            continue;
        };
        // (A workspace whose database is gone is never made anew, empty: it is said, and left out.)
        if !layout.database().is_file() {
            tracing::error!("The workspace {} has no database at {}: it is not served.", row.slug, layout.database().display());
            continue;
        }
        if let Err(e) = open_one(install, layout, row).await {
            tracing::error!("Could not open the workspace {}: {e}", row.slug);
        }
    }
}

/// Opens one workspace of the installation, laid out as `layout`.
async fn open_one(install: &Arc<Installation>, layout: crate::layout::Layout, row: &WorkspaceRow) -> mabe::Result<AppState> {
    let (layout, db) = crate::open_database(layout).await?;
    crate::open_in(install, layout, db, row).await
}

/// What a workspace's data is brought to once, before anything of any workspace starts (see `start_all`): its messages
/// kept with their mentions by id, then their histories (which wait for the messages, see `message_edits::convert`),
/// each only if no start did it already; then the cards of requests still in a channel moved into direct conversations
/// (`approvals::relocate`, which finds nothing to do once done; the agents of the requests it settled are told as the
/// workspace starts, see `start`).
pub async fn convert(state: &AppState) {
    crate::mentions::convert(state).await;
    crate::message_edits::convert(state).await;
    match crate::approvals::relocate::relocate_in(&state.db, &state.layout.files()).await {
        Ok(done) if !done.failed.is_empty() => {
            let count = done.failed.len();
            tracing::error!("{count} card(s) of requests in channels could not be moved into direct conversations");
        }
        Ok(_) => {}
        Err(e) => tracing::error!("The cards of requests in channels could not be moved into direct conversations: {e}"),
    }
}

/// As the server starts: every workspace's data converted first (`convert`), then each workspace's own started
/// (`start`). A workspace's start brings its channels' slugs in line with their names in a round that rewrites the
/// links in every workspace's messages, so none starts before every workspace's messages and histories are as this
/// version keeps them.
pub async fn start_all(install: &Installation) {
    let all = install.all();
    for state in &all {
        convert(state).await;
    }
    for state in &all {
        start(state).await;
    }
}

/// Starts what each workspace runs of its own: its agent (in everyone's sidebar), its channels' slugs in line with
/// their names, the tickets' old numbers in their lists' logs (once), its scheduled wake-ups, who is here, the time spent,
/// the drafts. (The agent's requests still waiting wait on, through restarts, but those about a channel deleted,
/// which are settled.) Its data is converted already (see `start_all`, and `create` for a new one).
pub async fn start(state: &AppState) {
    #[cfg(test)]
    tests::starting(state).await;
    crate::harness::setting::migrate(&state.db).await;
    // (Once: the compaction marks set before they went by harness, let go.)
    crate::context::marks_by_harness(&state.db).await;
    crate::agents::ensure(state).await;
    // (Before any session starts anew, so that it has the channels' copies and data folders under their repositories'
    // names as they follow the slugs. A session its keeper held through the restart keeps its container, and them under
    // the names they had, until it ends.)
    let settled = crate::slugs::settle(state).await;
    if settled > 0 {
        tracing::info!("{settled} channels' slugs were brought in line with their names");
    }
    // (Once, after the tickets were given identifiers: which numbers they replace, in each list's log.)
    crate::tickets::cite_old_numbers(state).await;
    crate::wakeups::start(state);
    crate::due::start(state);
    crate::agent_jobs::start(state);
    crate::told::retry_undelivered(state);
    // (The agents of the requests settled as their cards moved out of channels, told once their sessions may start.)
    crate::approvals::relocate::tell_settled(state).await;
    // (What still waits about a channel deleted before, settled as a deletion now settles it.)
    crate::approvals::settle_about_gone(state).await;
    crate::presence::start(state).await;
    crate::screentime::start(state).await;
    crate::drafts::start(state).await;
    crate::voice::measure_all(state);
}

// ---------------------------------------------------------------------------------------------------------------------
// Making workspaces, and joining them.

/// Makes a workspace of the installation `install`, beside the first workspace's folders: its row
/// in the accounts, its own range of ids, its folder in `workspaces/`, its name, and `by` (if anyone: the command line
/// makes it with no one) its first head. It is served at once, its loops started. Answers its state.
pub async fn create(install: &Arc<Installation>, by: Option<&polybius_protocol::User>, name: &str) -> ApiResult<AppState> {
    // (An agent belongs to one workspace only: it heads no other.)
    if by.is_some_and(|u| u.is_agent) {
        return Err(ApiError::Forbidden("An agent belongs to one workspace only: it cannot join another.".into()));
    }
    let name = polybius_protocol::tidy_name(name);
    let name = name.as_str();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(ApiError::BadRequest("A workspace's name is 1 to 64 characters.".into()));
    }
    let first = install.first().ok_or(ApiError::Internal)?;
    // Its slug, from its name; its folder, an identifier drawn now that never changes (see `layout`).
    let workspaces = first.layout.data().join("workspaces");
    let rows = accounts::workspaces(&install.accounts).await?;
    let slug = free_slug(&rows, name, None)?;
    let folder = loop {
        let folder = crate::ids::random();
        if !rows.iter().any(|w| w.folder == folder) && crate::layout::empty_or_absent(&workspaces.join(&folder)) {
            break folder;
        }
    };
    let row = {
        let (id, created_at) = (crate::ids::new(), crate::db::now());
        install
            .accounts
            .conn()
            .await
            .execute(
                "INSERT INTO workspaces (id, slug, name, folder, created_by, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                (id, slug.as_str(), name, folder.as_str(), by.map(|u| u.id), created_at),
            )
            .await?;
        WorkspaceRow { id, slug: slug.clone(), name: name.to_owned(), folder, created_at, archived_at: None }
    };
    if let Some(by) = by {
        accounts::join(&install.accounts, row.id, by.id, polybius_protocol::Role::Head).await?;
    }
    let layout = layout_for(&first.layout, &row).ok_or(ApiError::Internal)?;
    let opened = async {
        use mabe::Context;
        let (layout, db) = crate::open_database(layout).await?;
        // Its name, before it opens.
        crate::db::set_setting(&db, "space_name", Some(name)).await.context("Could not name the workspace.")?;
        crate::open_in(install, layout, db, &row).await
    }
    .await;
    let state = match opened {
        Ok(state) => state,
        Err(e) => {
            tracing::error!("Could not make the workspace {slug}: {e}");
            return Err(ApiError::Internal);
        }
    };
    // Its instructions for agents begin as Polybius's default rules, for its heads to make their own.
    if let Err(e) = crate::conduct::seed(&state.db, &state.layout).await {
        tracing::warn!("The workspace {slug} has no instructions for agents yet: {e}");
    }
    // (Nothing to convert in a new workspace: it is marked done, before it starts.)
    convert(&state).await;
    start(&state).await;
    tracing::info!("The workspace {slug} ({name}) was made");
    if let Some(by) = by {
        tell_workspaces(install, by.id).await;
    }
    Ok(state)
}

/// The slug a workspace's name makes: its letters (their accents taken off) and digits in lowercase, with one hyphen for
/// each run of anything else, 2 to 32 of them (`Acme Labs` makes `acme-labs`; `workspace` when it makes too few).
pub fn slug_of(name: &str) -> String {
    let mut slug = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        let plain = match c {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' => "a",
            'ç' | 'ć' | 'č' => "c",
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ę' => "e",
            'ì' | 'í' | 'î' | 'ï' | 'ī' => "i",
            'ñ' | 'ń' => "n",
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' => "o",
            'ù' | 'ú' | 'û' | 'ü' | 'ū' => "u",
            'ý' | 'ÿ' => "y",
            'ś' | 'š' => "s",
            'ź' | 'ż' | 'ž' => "z",
            'ł' => "l",
            'œ' => "oe",
            'æ' => "ae",
            'ß' => "ss",
            c if c.is_ascii_alphanumeric() => {
                slug.push(c);
                continue;
            }
            _ => "",
        };
        if plain.is_empty() {
            if !slug.is_empty() && !slug.ends_with('-') {
                slug.push('-');
            }
        } else {
            slug.push_str(plain);
        }
    }
    let slug: String = slug.trim_end_matches('-').chars().take(32).collect();
    let slug = slug.trim_end_matches('-');
    if slug.len() < 2 { "workspace".to_owned() } else { slug.to_owned() }
}

/// A workspace's slug, from its name: the one it makes, else with a number after it, when another workspace (but
/// `except`, the one renamed) goes by it.
fn free_slug(rows: &[WorkspaceRow], name: &str, except: Option<Id>) -> ApiResult<String> {
    let slug = slug_of(name);
    let taken = |candidate: &str| rows.iter().any(|w| Some(w.id) != except && w.slug == candidate);
    for n in 1..1000 {
        let candidate = if n == 1 {
            slug.clone()
        } else {
            let end = format!("-{n}");
            format!("{}{end}", slug.chars().take(32 - end.len()).collect::<String>().trim_end_matches('-'))
        };
        if !taken(&candidate) {
            return Ok(candidate);
        }
    }
    Err(ApiError::Conflict(words("Too many workspaces are called {name}.").with("name", name)))
}

/// The workspace `state` was given the name `name`: its slug follows (its addresses, `/api/w/<slug>/` and `?w=<slug>`;
/// its folder, named by an identifier, never moves), and so do the addresses of its documents and messages written out
/// in every workspace's messages, message boxes and agents' memories, after what the journal holds unfinished, in a
/// round of their own (see `workspace_moves`); its people's apps are told, and go by the new one. Answers its new slug,
/// if it changed.
pub async fn follow_name(state: &AppState, name: &str) -> ApiResult<Option<String>> {
    let install = &state.install();
    let rows = accounts::workspaces(&install.accounts).await?;
    let from = state.workspace.slug();
    let to = free_slug(&rows, name, Some(state.workspace.id))?;
    {
        let conn = install.accounts.conn().await;
        conn.execute("BEGIN", ()).await?;
        let done = async {
            let sql = "UPDATE workspaces SET slug = ?1, name = ?2 WHERE id = ?3";
            conn.execute(sql, (to.as_str(), name, state.workspace.id)).await?;
            if to != from {
                crate::workspace_moves::journal(&conn, state.workspace.id, &from, &to).await?;
            }
            Ok(())
        }
        .await;
        crate::slugs::finish(&conn, done).await?;
    }
    if to == from {
        return Ok(None);
    }
    state.workspace.set_slug(&to);
    tracing::info!("The workspace {from} is {to} now");
    crate::workspace_moves::spawn(install);
    for user in crate::auth::all_users(&state.db).await? {
        tell_workspaces(install, user.id).await;
    }
    Ok(Some(to))
}

/// Puts a person with an account in the workspace `state` with `role` (a member, unless they make it): the workspace's
/// copy takes them in, everyone there is told, its agent opens its conversation with them, and they are told their
/// workspaces.
pub async fn join(state: &AppState, user: Id, role: polybius_protocol::Role) -> ApiResult<polybius_protocol::User> {
    accounts::join(&state.accounts, state.workspace.id, user, role).await?;
    accounts::mirror_parties(&state.accounts, &state.db, state.workspace.id, Some(user)).await?;
    let joined = crate::auth::user_by_id(&state.db, user).await?.ok_or(ApiError::Internal)?;
    state.live.send_all(Event::UserJoined(joined.clone()));
    crate::agents::open_direct_with(state, user).await;
    tell_workspaces(&state.install(), user).await;
    Ok(joined)
}

/// The workspaces `user` is in, as their switcher shows them: each one's name and icon, their role there, and whether
/// anything there is unread for them.
pub async fn entries_for(install: &Installation, user: Id) -> ApiResult<Vec<polybius_protocol::WorkspaceEntry>> {
    let mut entries = Vec::new();
    for (row, role) in accounts::memberships(&install.accounts, user).await? {
        let Some(state) = install.by_id(row.id) else { continue };
        let space = crate::space::space(&state.db).await?;
        let unread = crate::reads::states(&state.db, user).await?.any_unread();
        entries.push(polybius_protocol::WorkspaceEntry {
            id: row.id,
            slug: row.slug,
            name: space.name,
            icon: space.icon,
            role,
            unread,
        });
    }
    Ok(entries)
}

/// Tells `user`, wherever they are connected, their workspaces now.
pub async fn tell_workspaces(install: &Installation, user: Id) {
    match entries_for(install, user).await {
        Ok(entries) => install.send_everywhere(Some(vec![user]), Event::WorkspacesChanged(entries)),
        Err(e) => tracing::warn!("Could not tell party {user} their workspaces: {e:?}"),
    }
}

/// `GET /api/workspaces`: the workspaces one is in.
pub async fn list(
    State(state): State<AppState>,
    crate::auth::CurrentUser(me): crate::auth::CurrentUser,
) -> ApiResult<Json<Vec<polybius_protocol::WorkspaceEntry>>> {
    Ok(Json(entries_for(&state.install(), me.id).await?))
}

/// `POST /api/workspaces`: an admin makes a workspace, as its first head. Answers it as their switcher shows it.
pub async fn make(
    State(state): State<AppState>,
    access: crate::access::Access,
    Json(form): Json<polybius_protocol::NewWorkspace>,
) -> ApiResult<(StatusCode, Json<polybius_protocol::WorkspaceEntry>)> {
    access.require(polybius_protocol::access::Act::CreateWorkspace)?;
    crate::error::to_completion(async move {
        let made = create(&state.install(), Some(&access.me), &form.name).await?;
        let entries = entries_for(&state.install(), access.me.id).await?;
        let entry = entries.into_iter().find(|e| e.id == made.workspace.id).ok_or(ApiError::Internal)?;
        Ok((StatusCode::CREATED, Json(entry)))
    })
    .await
}

/// `GET /api/invites/{token}`: the workspace an invite is to, for anyone holding it (signed in or not).
pub async fn invite_info(
    State(state): State<AppState>,
    axum::extract::Path(token): axum::extract::Path<String>,
) -> ApiResult<Json<polybius_protocol::InviteInfo>> {
    let hash = crate::auth::token_hash(token.trim());
    let workspace = {
        let conn = state.accounts.conn().await;
        let mut rows = conn.query("SELECT workspace_id FROM invites WHERE token_hash = ?1", [hash.as_str()]).await?;
        match rows.next().await? {
            Some(row) => Some(row.id(0)?),
            None => None,
        }
    };
    let workspace = workspace.ok_or_else(|| ApiError::NotFound("This invite is not valid.".into()))?;
    let target = state.install().by_id(workspace).ok_or_else(|| ApiError::NotFound("This invite is not valid.".into()))?;
    let space = crate::space::space(&target.db).await?;
    let valid = accounts::open_invite(&state.accounts, &hash).await?.is_some();
    Ok(Json(polybius_protocol::InviteInfo { slug: target.workspace.slug(), name: space.name, icon: space.icon, valid }))
}

/// `POST /api/invites/accept`: someone signed in joins the workspace an invite is to (spending it). Answers that
/// workspace as their switcher shows it.
pub async fn accept_invite(
    State(state): State<AppState>,
    crate::auth::CurrentUser(me): crate::auth::CurrentUser,
    Json(form): Json<polybius_protocol::AcceptInvite>,
) -> ApiResult<Json<polybius_protocol::WorkspaceEntry>> {
    if me.is_agent {
        return Err(ApiError::Forbidden("An agent belongs to one workspace only: it cannot join another.".into()));
    }
    crate::error::to_completion(async move {
        let hash = crate::auth::token_hash(form.invite.trim());
        let invalid = || ApiError::Forbidden("This invite is not valid: it was used, or it expired.".into());
        let workspace = accounts::open_invite(&state.accounts, &hash).await?.ok_or_else(invalid)?;
        let target = state.install().by_id(workspace).ok_or_else(invalid)?;
        if accounts::memberships(&state.accounts, me.id).await?.iter().any(|(w, _)| w.id == workspace) {
            return Err(ApiError::BadRequest("You are in this workspace already.".into()));
        }
        // (Spent first, under the accounts' lock: an invite makes one member.)
        let spent = state
            .accounts
            .conn()
            .await
            .execute(
                "UPDATE invites SET used_by = ?1 WHERE token_hash = ?2 AND used_by IS NULL AND expires_at > ?3",
                (me.id, hash.as_str(), crate::db::now()),
            )
            .await?;
        if spent == 0 {
            return Err(invalid());
        }
        let first_here = accounts::people_count_in(&state.accounts, workspace).await? == 0;
        let role = if first_here { polybius_protocol::Role::Head } else { polybius_protocol::Role::Member };
        join(&target, me.id, role).await?;
        // (Its agent is told at their first connection there, to welcome them.)
        crate::joined::joined(&target, me.id).await;
        let entries = entries_for(&state.install(), me.id).await?;
        let entry = entries.into_iter().find(|e| e.id == workspace).ok_or(ApiError::Internal)?;
        Ok(Json(entry))
    })
    .await
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::ids::c;
    use axum::body::Body;
    use polybius_protocol::{Role, User};

    /// An installation with two workspaces: `first` (Ada, its head and the admin, and Bo) and `second`
    /// (made by Ada, its head; Cy signed up with an invite to it), with #lab in the second (Ada, Cy) holding a message
    /// and a file. Each person has a session (`token-<username>`).
    pub(crate) struct Two {
        pub root: std::path::PathBuf,
        pub install: Arc<Installation>,
        pub first: AppState,
        pub second: AppState,
        pub ada: User,
        pub bo: User,
        pub cy: User,
        pub lab: polybius_protocol::Id,
        pub file: polybius_protocol::Id,
    }

    impl Drop for Two {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// What each workspace's start found as it began, by its folder: whether every workspace of its installation had
    /// its messages and their histories converted then (see `start_all`).
    static STARTED: std::sync::Mutex<Vec<(std::path::PathBuf, bool)>> = std::sync::Mutex::new(Vec::new());

    pub(super) async fn starting(state: &AppState) {
        let mut converted = true;
        for other in state.install().all() {
            for key in [crate::mentions::CONVERTED, crate::message_edits::CONVERTED] {
                converted &= crate::db::setting(&other.db, key).await.ok().flatten().is_some();
            }
        }
        STARTED.lock().unwrap().push((state.layout.root().to_owned(), converted));
    }

    /// As the server starts, every workspace's messages and histories are converted before any workspace starts: the
    /// round that brings the first one's slugs in line with their names finds the second's as this version keeps them,
    /// and its rewrite of a link there is Polybius's version after its author's, mentions by id.
    #[tokio::test]
    async fn every_workspace_is_converted_before_any_starts() {
        let two = two("start-order").await;
        let (first, second) = (&two.first, &two.second);
        let alpha = crate::chat::make_channel(first, &two.ada, "Fixture new", "", None, Vec::new()).await.unwrap();
        first.db.conn().await.execute("UPDATE channels SET name = 'fixture-old' WHERE id = ?1", [alpha.id]).await.unwrap();
        let fix = crate::message_edits::delta::to_json(&crate::message_edits::delta::between(
            "@cy, see it?",
            "@cy, see /?w=first&c=fixture-old",
        ));
        let id = {
            let conn = second.db.conn().await;
            let id = crate::ids::new();
            let sql = "INSERT INTO messages (id, channel_id, author_id, body, created_at, edited_at)
                       VALUES (?3, ?1, ?2, '@cy, see /?w=first&c=fixture-old', 1, 1000)";
            conn.execute(sql, (two.lab, two.ada.id, id)).await.unwrap();
            let sql = "INSERT INTO message_edits (message_id, n, at, change)
                       VALUES (?1, 0, 0, '@cy, see it?'), (?1, 1, 1000, ?2)";
            conn.execute(sql, (id, fix)).await.unwrap();
            id
        };
        for state in [first, second] {
            for key in [crate::mentions::CONVERTED, crate::message_edits::CONVERTED] {
                crate::db::set_setting(&state.db, key, None).await.unwrap();
            }
        }
        start_all(&two.install).await;
        crate::slugs::idle(first).await;
        let started = STARTED.lock().unwrap().clone();
        for state in [first, second] {
            let found = started.iter().rfind(|(root, _)| root == state.layout.root()).map(|(_, converted)| *converted);
            assert_eq!(found, Some(true), "{}", state.layout.root().display());
        }
        let c = format!("<@{}>", two.cy.id);
        let message = crate::chat::message_by_id(&second.db, id).await.unwrap().unwrap();
        let history = crate::message_edits::history(&second.db, &message).await.unwrap();
        let versions: Vec<(String, bool)> =
            history.versions().unwrap().into_iter().map(|v| (v.text, v.by_polybius)).collect();
        assert_eq!(
            versions,
            [
                (format!("{c}, see it?"), false),
                (format!("{c}, see /?w=first&c=fixture-old"), false),
                (format!("{c}, see /?w=first&c=fixture-new"), true),
            ]
        );
        assert!(crate::message_edits::unreadable(&second.db).await.unwrap().is_empty());
    }

    pub(crate) async fn two(name: &str) -> Two {
        let root = std::env::temp_dir().join(format!("polybius-two-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let layout = crate::layout::Layout::new(root.join("home"), root.join("data"), "first", "claude");
        // (Named First, its slug `first`, before the installation takes it in.)
        let (layout, db) = crate::open_database(layout).await.unwrap();
        crate::db::set_setting(&db, "space_name", Some("First")).await.unwrap();
        drop(db);
        let first = crate::open_workspace(layout).await.unwrap();
        let install = first.install();
        first
            .db
            .conn()
            .await
            .execute_batch(
                &format!("INSERT INTO users (id, username, display_name, role, is_agent, created_at)
                 VALUES ('{u1}', 'ada', 'Ada', 'head', 0, 1), ('{u2}', 'bo', 'Bo', 'member', 0, 2);
                 INSERT INTO grants (user_id, power, granted_at) SELECT id, 'admin', 0 FROM users WHERE role = 'head';
                 INSERT INTO channels (id, kind, name, display_name, created_by, created_at)
                 VALUES ('{c1}', 'channel', 'general', 'General', '{u1}', 0);
                 INSERT INTO members (channel_id, user_id, joined_at, role) VALUES ('{c1}', '{u1}', 0, 'lead'),
                                                                                   ('{c1}', '{u2}', 0, 'member');",
                    c1 = c(1),
                    u1 = crate::ids::u(1),
                    u2 = crate::ids::u(2),
                ),
            )
            .await
            .unwrap();
        crate::accounts::take_in(&first).await.unwrap();
        install.mirror_grants().await.unwrap();
        let users = crate::auth::all_users(&first.db).await.unwrap();
        let (ada, bo) = (users[0].clone(), users[1].clone());
        let second = create(&install, Some(&ada), "Second").await.unwrap();
        // Cy signs up with an invite to the second workspace (through the first's router, as a page that names no
        // workspace does).
        let invite = crate::auth::create_invite(&second, Some(ada.id)).await.unwrap();
        let mut form = polybius_protocol::SignUp {
            invite: invite.token,
            username: "cy".into(),
            display_name: "Cy".into(),
            commit_name: "Cy".into(),
            commit_email: "cy@example.com".into(),
            sign_commits: false,
            agents_commit: true,
            language: String::new(),
            passkey: None,
        };
        crate::passkeys::device::passkey_for(&first, &mut form, &crate::passkeys::device::Device::new(9)).await;
        let jar = axum_extra::extract::cookie::CookieJar::new();
        let (_, Json(cy)) = crate::auth::sign_up(State(first.clone()), jar, Json(form)).await.unwrap();
        let ada = crate::auth::user_by_id(&second.db, ada.id).await.unwrap().unwrap();
        let lab = crate::chat::make_channel(&second, &ada, "Lab", "", None, vec![cy.id]).await.unwrap().id;
        let message = crate::chat::insert_record(&second.db, lab, cy.id, "In the lab.", None).await.unwrap();
        let file = {
            let conn = second.db.conn().await;
            let id = crate::ids::new();
            conn.execute(
                "INSERT INTO attachments (id, message_id, uploader_id, name, mime, size, kind, created_at)
                 VALUES (?3, ?1, ?2, 'plan.txt', 'text/plain', 5, 'file', 0)",
                (message, cy.id, id),
            )
            .await
            .unwrap();
            id
        };
        std::fs::write(crate::files::file_path(&second.layout.files(), file), "plan.").unwrap();
        let far = crate::db::now() + 86_400_000;
        for (person, token) in [(&ada, "token-ada"), (&bo, "token-bo"), (&cy, "token-cy")] {
            first
                .accounts
                .conn()
                .await
                .execute(
                    "INSERT INTO sessions (token_hash, user_id, created_at, expires_at) VALUES (?1, ?2, 0, ?3)",
                    (crate::auth::token_hash(token), person.id, far),
                )
                .await
                .unwrap();
        }
        Two { root, install, first, second, ada, bo, cy, lab, file }
    }

    impl Two {
        /// What the installation answers `person` (by their username) for `method path`, as the server routes it: its
        /// status and its body.
        pub(crate) async fn ask(
            &self,
            person: &str,
            method: &str,
            path: &str,
            body: Option<serde_json::Value>,
        ) -> (u16, String) {
            let app = app(self.install.clone());
            let mut request = axum::http::Request::builder()
                .method(method)
                .uri(path)
                .header("cookie", format!("{}=token-{person}", self.install.session_cookie()))
                .header("x-polybius", "1");
            if body.is_some() {
                request = request.header("content-type", "application/json");
            }
            let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
            let response = app.oneshot(request.body(body).unwrap()).await.unwrap();
            let status = response.status().as_u16();
            let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
            (status, String::from_utf8_lossy(&bytes).into_owned())
        }
    }

    #[tokio::test]
    async fn a_second_workspace_has_its_own_people_ids_and_folders() {
        let two = two("own").await;
        // Its row, after the first's, its identifier drawn, its folder beside the first's.
        let rows = accounts::workspaces(&two.install.accounts).await.unwrap();
        assert_eq!(rows.iter().map(|r| r.slug.as_str()).collect::<Vec<_>>(), ["first", "second"]);
        assert!(rows[0].id == crate::ids::w(1) && rows[1].id != rows[0].id);
        assert!(crate::chat::channel_by_id(&two.first.db, two.lab).await.unwrap().is_none(), "the second's channels are its own");
        // (Its folder named by an identifier, drawn as it was made.)
        let folder = two.second.layout.workspace().to_owned();
        assert!(crate::ids::is_id(&folder) && rows[1].folder == folder);
        assert_eq!(two.second.layout.root(), two.root.join("data/workspaces").join(&folder));
        assert!(two.second.layout.database().is_file());
        assert_eq!(crate::space::space(&two.second.db).await.unwrap().name, "Second");
        // Ada heads both; Bo is in the first only, Cy in the second only.
        let roles = |id| {
            let accounts = two.install.accounts.clone();
            async move {
                accounts::memberships(&accounts, id).await.unwrap().into_iter().map(|(w, r)| (w.slug, r)).collect::<Vec<_>>()
            }
        };
        assert_eq!(roles(two.ada.id).await, [("first".into(), Role::Head), ("second".into(), Role::Head)]);
        assert_eq!(roles(two.bo.id).await, [("first".to_owned(), Role::Member)]);
        assert_eq!(roles(two.cy.id).await, [("second".to_owned(), Role::Member)]);
        let in_second: Vec<String> =
            crate::auth::all_users(&two.second.db).await.unwrap().into_iter().map(|u| u.username).collect();
        assert_eq!(in_second, ["ada", "cy"]);
        // The admin is one on the whole server: in the second workspace's copy too.
        let ada = crate::auth::user_by_id(&two.second.db, two.ada.id).await.unwrap().unwrap();
        assert!(crate::access::powers(&two.second.db, &ada).await.unwrap().admin);
        // Ada's switcher lists both; something in #lab is unread for her.
        let entries = entries_for(&two.install, two.ada.id).await.unwrap();
        assert_eq!(
            entries.iter().map(|e| (e.slug.as_str(), e.name.as_str(), e.unread)).collect::<Vec<_>>(),
            [("first", "First", false), ("second", "Second", true)]
        );
        // A slug is one workspace's: another called the same takes a number after it.
        let again = create(&two.install, Some(&ada), "Second").await.unwrap();
        assert_eq!(again.workspace.slug(), "second-2");
        assert!(matches!(create(&two.install, Some(&ada), "  ").await, Err(ApiError::BadRequest(_))));
    }

    #[tokio::test]
    async fn an_agent_belongs_to_one_workspace_only() {
        let two = two("agent-one").await;
        let (first, second) = (two.first.workspace.id, two.second.workspace.id);
        let aria = accounts::add_agent(&two.install.accounts, first, "aria", "Aria").await.unwrap();
        accounts::mirror_parties(&two.install.accounts, &two.first.db, first, Some(aria)).await.unwrap();
        let refused = |answer: ApiResult<()>| matches!(answer, Err(ApiError::Forbidden(_)));
        // Never put in a second workspace, in any role, by the accounts or by the workspace's own join.
        for role in [Role::Member, Role::Head, Role::Agent] {
            assert!(refused(accounts::join(&two.install.accounts, second, aria, role).await), "{role:?}");
        }
        assert!(matches!(join(&two.second, aria, Role::Member).await, Err(ApiError::Forbidden(_))));
        let roles = accounts::memberships(&two.install.accounts, aria).await.unwrap();
        assert_eq!(roles.into_iter().map(|(w, r)| (w.slug, r)).collect::<Vec<_>>(), [("first".to_owned(), Role::Agent)]);
        assert!(crate::auth::user_by_id(&two.second.db, aria).await.unwrap().is_none());
        // In its own, it stays (its role there may be set again).
        accounts::join(&two.install.accounts, first, aria, Role::Agent).await.unwrap();
        // It makes, and so heads, no other.
        let aria_user = crate::auth::user_by_id(&two.first.db, aria).await.unwrap().unwrap();
        assert!(matches!(create(&two.install, Some(&aria_user), "Third").await, Err(ApiError::Forbidden(_))));
        // Nor does it join one with an invite, through the API.
        let invite = crate::auth::create_invite(&two.second, Some(two.ada.id)).await.unwrap();
        let accepted = accept_invite(
            State(two.first.clone()),
            crate::auth::CurrentUser(aria_user.clone()),
            Json(polybius_protocol::AcceptInvite { invite: invite.token }),
        )
        .await;
        assert!(matches!(accepted, Err(ApiError::Forbidden(_))));
        // Nor through the command line, where it is named as no person.
        let named = crate::access::person_named(&two.second, "aria").await;
        assert!(matches!(named, Err(ApiError::BadRequest(_))));
        // Another workspace's agent of the same handle is another account: its id, its session's sockets, are its own.
        let other = accounts::add_agent(&two.install.accounts, second, "aria", "Aria").await.unwrap();
        assert_ne!(other, aria);
        assert_ne!(two.second.layout.session_sockets(other), two.first.layout.session_sockets(aria));
        // Removed, it is in no workspace, and joins none again.
        accounts::remove_agent(&two.install.accounts, &two.first.db, first, aria).await.unwrap();
        assert!(refused(accounts::join(&two.install.accounts, first, aria, Role::Agent).await));
        assert!(accounts::memberships(&two.install.accounts, aria).await.unwrap().is_empty());
    }

    #[test]
    fn a_workspaces_slug_is_made_from_its_name() {
        assert_eq!(slug_of("Acme Labs"), "acme-labs");
        assert_eq!(slug_of("  Équipe 2 — R&D!  "), "equipe-2-r-d");
        assert_eq!(slug_of("---"), "workspace");
        assert_eq!(slug_of("Q"), "workspace");
        let long = slug_of("A team with a very long name indeed, longer than that");
        assert!(long.len() <= 32 && !long.ends_with('-'), "{long}");
    }

    #[tokio::test]
    async fn a_workspaces_slug_follows_its_name_and_so_do_the_links_to_it() {
        let two = two("renamed").await;
        let lab = two.lab;
        // A link to a document of the second workspace, written out in a message of the first.
        let origin = two.first.public_origin.clone();
        let body = format!("See {origin}/?w=second&c=lab&file=Base.md and ?w=secondary&c=x&file=y");
        let posted = {
            let conn = two.first.db.conn().await;
            let id = crate::ids::new();
            conn.execute(
                &format!("INSERT INTO messages (id, channel_id, author_id, body, created_at) VALUES (?3, '{c1}', ?1, ?2, 1)", c1 = c(1)),
                (two.ada.id, body.as_str(), id),
            )
            .await
            .unwrap();
            id
        };
        {
            let conn = two.first.db.conn().await;
            conn.execute(
                "INSERT INTO memories (id, agent_id, kind, key, text, audience, status, created_at, updated_at)
                 VALUES (?2, ?1, 'fact', 'lab', 'The lab: ?w=second&c=lab', 'agent', 'active', 5, 5)",
                [two.ada.id, crate::ids::new()],
            )
            .await
            .unwrap();
        }
        // Renamed, it goes by its new slug: its router, its people's switchers, the links to it.
        assert_eq!(follow_name(&two.second, "Atlas").await.unwrap().as_deref(), Some("atlas"));
        crate::workspace_moves::idle(&two.install).await;
        assert_eq!(two.second.workspace.slug(), "atlas");
        assert!(two.install.by_slug("second").is_none() && two.install.by_slug("atlas").is_some());
        let entries = entries_for(&two.install, two.ada.id).await.unwrap();
        assert!(entries.iter().any(|e| e.slug == "atlas" && e.id == two.second.workspace.id));
        let message = crate::chat::message_by_id(&two.first.db, posted).await.unwrap().unwrap();
        assert_eq!(message.body, format!("See {origin}/?w=atlas&c=lab&file=Base.md and ?w=secondary&c=x&file=y"));
        // Polybius's edits, kept in the histories: the message's next edit keeps it whole, and the memory stays as old
        // as it was.
        assert_eq!((message.edited_at, message.rewritten_at.is_some(), message.edits), (None, true, 1));
        let edit = "See ?w=atlas&c=lab&file=Base.md";
        let form = polybius_protocol::EditMessage { body: edit.into(), attachments: Vec::new(), remove: Vec::new() };
        let (first, ada) = (axum::extract::State(two.first.clone()), crate::auth::CurrentUser(two.ada.clone()));
        let _ = crate::chat::edit_message(first, ada, axum::extract::Path(polybius_protocol::Named::Id(posted)), axum::Json(form)).await.unwrap();
        let message = crate::chat::message_by_id(&two.first.db, posted).await.unwrap().unwrap();
        let versions = crate::message_edits::history(&two.first.db, &message).await.unwrap().versions().unwrap();
        let kept: Vec<(&str, bool)> = versions.iter().map(|v| (v.text.as_str(), v.by_polybius)).collect();
        let readdressed = body.replace("?w=second&", "?w=atlas&");
        assert_eq!(kept, [(body.as_str(), false), (readdressed.as_str(), true), (edit, false)]);
        let memory: (String, i64, i64, i64) = {
            let conn = two.first.db.conn().await;
            let sql = "SELECT text, updated_at, revision, by_polybius FROM memories WHERE key = 'lab'";
            let mut rows = conn.query(sql, ()).await.unwrap();
            let row = rows.next().await.unwrap().unwrap();
            (row.get(0).unwrap(), row.get(1).unwrap(), row.get(2).unwrap(), row.get(3).unwrap())
        };
        assert_eq!(memory, ("The lab: ?w=atlas&c=lab".to_owned(), 5, 2, 1));
        let (status, _) = two.ask("ada", "GET", &format!("/api/w/atlas/channels/{lab}/messages"), None).await;
        assert_eq!(status, 200);
        assert_eq!(two.ask("ada", "GET", &format!("/api/w/second/channels/{lab}/messages"), None).await.0, 404);
        // Named the same again, nothing changes.
        assert_eq!(follow_name(&two.second, "atlas").await.unwrap(), None);
    }

    #[tokio::test]
    async fn no_one_reaches_a_workspace_they_are_not_in() {
        let two = two("isolation").await;
        let (lab, file, general) = (two.lab, two.file, 1);
        // Bo (the first workspace only): nothing of the second, by its path or by the first's.
        for path in [
            "/api/w/second/workspace".to_owned(),
            "/api/w/second/session".to_owned(),
            format!("/api/w/second/channels/{lab}/messages"),
            format!("/api/w/second/files/{file}"),
            format!("/api/w/second/users/{}/avatar", two.cy.id),
            format!("/api/channels/{lab}/messages"),
            format!("/api/files/{file}"),
            format!("/api/w/first/channels/{lab}/messages"),
            format!("/api/w/first/files/{file}"),
            format!("/api/w/first/channels/{lab}/tree"),
            format!("/api/w/first/channels/{lab}/repository"),
            format!("/api/w/first/channels/{lab}/reads"),
            format!("/api/w/first/parties/{}/profile", two.cy.id),
            format!("/api/w/first/parties/{}/devices", two.cy.id),
            "/api/w/nowhere/workspace".to_owned(),
        ] {
            let (status, _) = two.ask("bo", "GET", &path, None).await;
            assert_eq!(status, 404, "Bo asked {path}");
        }
        let post = serde_json::json!({ "body": "Hello?" });
        assert_eq!(two.ask("bo", "POST", &format!("/api/w/second/channels/{lab}/messages"), Some(post.clone())).await.0, 404);
        assert_eq!(two.ask("bo", "POST", &format!("/api/channels/{lab}/messages"), Some(post.clone())).await.0, 404);
        let invite = serde_json::json!({ "user_id": two.bo.id });
        assert_eq!(two.ask("bo", "POST", &format!("/api/w/second/channels/{lab}/members"), Some(invite)).await.0, 404);
        let direct = serde_json::json!({ "user_id": two.cy.id });
        assert_eq!(two.ask("bo", "POST", "/api/w/first/directs", Some(direct)).await.0, 404);
        // Cy (the second only): their workspace by default and by name; nothing of the first; Bo is no party of theirs.
        let (status, body) = two.ask("cy", "GET", "/api/workspace", None).await;
        assert_eq!(status, 200);
        let workspace: polybius_protocol::Workspace = serde_json::from_str(&body).unwrap();
        assert_eq!(workspace.slug, "second");
        assert!(workspace.users.iter().all(|u| u.id != two.bo.id));
        assert_eq!(workspace.workspaces.iter().map(|w| w.slug.as_str()).collect::<Vec<_>>(), ["second"]);
        assert_eq!(two.ask("cy", "GET", "/api/w/second/workspace", None).await.0, 200);
        assert_eq!(two.ask("cy", "GET", "/api/w/first/workspace", None).await.0, 404);
        assert_eq!(two.ask("cy", "GET", &format!("/api/w/first/channels/{general}/messages"), None).await.0, 404);
        assert_eq!(two.ask("cy", "GET", &format!("/api/w/second/channels/{general}/messages"), None).await.0, 404);
        assert_eq!(two.ask("cy", "GET", &format!("/api/w/second/users/{}/avatar", two.bo.id), None).await.0, 404);
        let (status, body) = two.ask("cy", "GET", &format!("/api/w/second/files/{file}"), None).await;
        assert_eq!((status, body.as_str()), (200, "plan."));
        // Ada (both): each by its path.
        assert_eq!(two.ask("ada", "GET", "/api/w/first/workspace", None).await.0, 200);
        assert_eq!(two.ask("ada", "GET", &format!("/api/w/second/channels/{lab}/messages"), None).await.0, 200);
        assert_eq!(two.ask("ada", "GET", &format!("/api/w/first/channels/{lab}/messages"), None).await.0, 404);
        // No one signed in: nothing.
        assert_eq!(two.ask("nobody", "GET", "/api/w/second/workspace", None).await.0, 401);
    }

    #[tokio::test]
    async fn someone_signed_in_joins_another_workspace_with_an_invite() {
        let two = two("accept").await;
        let invite = crate::auth::create_invite(&two.second, Some(two.ada.id)).await.unwrap();
        // What it is to, for anyone holding it.
        let (status, body) = two.ask("nobody", "GET", &format!("/api/invites/{}", invite.token), None).await;
        assert_eq!(status, 200);
        let info: polybius_protocol::InviteInfo = serde_json::from_str(&body).unwrap();
        assert_eq!((info.slug.as_str(), info.name.as_str(), info.valid), ("second", "Second", true));
        // Bo takes it from the first workspace's page: in the second now, as a member, with its agent's conversation.
        let accept = serde_json::json!({ "invite": invite.token });
        let (status, body) = two.ask("bo", "POST", "/api/invites/accept", Some(accept.clone())).await;
        assert_eq!(status, 200, "{body}");
        let entry: polybius_protocol::WorkspaceEntry = serde_json::from_str(&body).unwrap();
        assert_eq!((entry.slug.as_str(), entry.role), ("second", Role::Member));
        assert_eq!(two.ask("bo", "GET", "/api/w/second/workspace", None).await.0, 200);
        assert!(crate::auth::user_by_id(&two.second.db, two.bo.id).await.unwrap().is_some());
        // Spent: once.
        assert_eq!(two.ask("cy", "POST", "/api/invites/accept", Some(accept)).await.0, 403);
        let (_, body) = two.ask("nobody", "GET", &format!("/api/invites/{}", invite.token), None).await;
        assert!(!serde_json::from_str::<polybius_protocol::InviteInfo>(&body).unwrap().valid);
        // A profile change reaches every workspace's copy.
        let change = serde_json::json!({ "display_name": "Bo B." });
        assert_eq!(two.ask("bo", "PATCH", "/api/w/second/me", Some(change)).await.0, 200);
        for state in [&two.first, &two.second] {
            assert_eq!(crate::auth::user_by_id(&state.db, two.bo.id).await.unwrap().unwrap().display_name, "Bo B.");
        }
    }

    #[tokio::test]
    async fn only_an_admin_makes_a_workspace_and_it_is_theirs_to_head() {
        let two = two("make").await;
        let form = serde_json::json!({ "name": "Third" });
        assert_eq!(two.ask("cy", "POST", "/api/w/second/workspaces", Some(form.clone())).await.0, 403);
        let (status, body) = two.ask("ada", "POST", "/api/w/second/workspaces", Some(form)).await;
        assert_eq!(status, 201, "{body}");
        let entry: polybius_protocol::WorkspaceEntry = serde_json::from_str(&body).unwrap();
        assert_eq!((entry.slug.as_str(), entry.name.as_str(), entry.role), ("third", "Third", Role::Head));
        assert_eq!(two.ask("ada", "GET", "/api/w/third/workspace", None).await.0, 200);
        assert!(two.install.by_slug("third").is_some());
        let (_, body) = two.ask("ada", "GET", "/api/w/first/workspaces", None).await;
        let listed: Vec<polybius_protocol::WorkspaceEntry> = serde_json::from_str(&body).unwrap();
        assert_eq!(listed.iter().map(|w| w.slug.as_str()).collect::<Vec<_>>(), ["first", "second", "third"]);
    }
}
