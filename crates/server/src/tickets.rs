//! The tickets: what people ask to be done, kept as ranked lists, one per channel and one for the workspace (what is tied
//! to no channel). Every request a person makes becomes a ticket, or several, as soon as it is asked; the agents do them
//! in their order, the first (rank 1) first. A list's open tickets are ranked from 1 to its length with no gap: a new one
//! goes last ("stacked", in the order they are asked), unless someone who may set the order places it; only the
//! workspace's heads may set the order, and a channel's leads in that channel's list (`Act::RankTickets`).
//!
//! A ticket is open, under way (an agent started it) or waiting (on a person, a card, another agent: what it waits for is
//! said). It leaves its list done (its work landed) or dropped (no longer wanted), and is kept with how it ended. A
//! ticket may also be patched: a temporary solution landed while its final one is still to come. It then stays in its
//! list, marked patched, until the final solution is done; an agent patches only once someone who may decide on the
//! ticket (whoever asked for it, a head, the channel's lead) agreed to it, in a message of their own (`patch`). An agent
//! closes a ticket as done only once a subagent of its own reviewed the work since the ticket began (its code read, every
//! test an agent can run run: the browser tests, the rehearsal): Polybius checks that one ran to its end since then, in
//! the place the agent closes it from, and was counted for no other ticket (`subagents::review_for`), and the review's
//! findings go into the log with the ticket's end. Through Polybius's own harness, which has no subagents yet, that
//! review is the harness's own (its `Agent` tool: a reviewer with a fresh context and tools that only read, see
//! `harness::native`), counted alike.
//!
//! Who may do what, by Polybius's rules (each workspace's instructions may say more):
//! - see a list: a channel's, those who may see the channel (its members, the heads); the workspace's, everyone;
//! - add to a list: a channel's, those who may have it changed (`access::may_change_channel`); the workspace's,
//!   every person; an agent adds for the person it works for, who is then the one who asked;
//! - set the order (place a new ticket, move one, order the list): `Act::RankTickets`;
//! - edit or drop a ticket: whoever asked for it, or someone who may set the order;
//! - start it, say it waits, close it as done: anyone who may add to its list (the agent doing it, for them).
//!
//! Each ticket is named by its identifier (see `ids`), made as it is added and never changed: never a number, which would
//! read as its rank. It is cited by it as a link that opens the ticket in the app's Tickets (`link`, `/?t=<id>`), always
//! with its rank in its list and its title: in the log, and by the agents' tools.
//!
//! Every change is told to everyone (`Event::TicketsChanged`, naming the list alone), and written in the list's log
//! (the channel's, or the workspace's), kind `ticket`: the history of what was asked and done.
//!
//! People see the lists in the app (a channel's Tickets, and the workspace's view of every list they may see), where they
//! add, edit, order (by dragging) and close tickets as these rules let them; the agents use their `ticket` and `tickets`
//! tools.

use axum::{
    Json,
    extract::{Path, Query, State},
};
use polybius_protocol::{
    Channel, ChannelKind, Event, Id, NewTicket, Ticket, TicketChange, TicketOrder, TicketOutcome, TicketPatch, TicketState, User,
    access::{self, Act, Standing},
    words::words,
};
use serde::Deserialize;

use crate::{
    AppState,
    auth::CurrentUser,
    db::{Db, RowIds, now},
    error::{ApiError, ApiResult},
    logbook::{self, Book, Entry},
};

/// A title's length at most, in characters.
pub const TITLE_MAX: usize = 200;
/// A ticket's text at most, in characters.
pub const TEXT_MAX: usize = 16_000;
/// A word said on a ticket as it ends (what landed, why it was dropped, what the review found), at most.
pub const NOTE_MAX: usize = 8_000;
/// How many closed tickets a list shows at most (the latest).
pub const CLOSED_SHOWN: usize = 50;

/// Each list's lock, by its workspace and its key (see `changing`).
static CHANGING: std::sync::LazyLock<std::sync::Mutex<Locks>> = std::sync::LazyLock::new(Default::default);

type Locks = std::collections::HashMap<(Id, Option<Id>), std::sync::Arc<tokio::sync::Mutex<()>>>;

/// Holds `list` while its ranks change, so two changes of it at once never leave a gap or a rank twice; other lists,
/// those of other workspaces too, change meanwhile.
async fn changing(state: &AppState, list: &List) -> tokio::sync::OwnedMutexGuard<()> {
    let lock = {
        let mut all = CHANGING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        all.retain(|_, lock| std::sync::Arc::strong_count(lock) > 1);
        all.entry((state.workspace.id, list.key())).or_default().clone()
    };
    lock.lock_owned().await
}

/// Runs `statements` (each with its parameters) as one: all of them, or none if one fails, so a list's ranks never
/// keep a gap or a rank twice. Answers how many rows each changed.
async fn at_once(db: &Db, statements: Vec<(String, Vec<turso::Value>)>) -> ApiResult<Vec<u64>> {
    // (Run apart, to its end: a request given up halfway never leaves the one connection inside an open transaction.)
    let db = db.clone();
    tokio::spawn(async move { at_once_here(&db, statements).await }).await.map_err(|_| ApiError::Internal)?
}

async fn at_once_here(db: &Db, statements: Vec<(String, Vec<turso::Value>)>) -> ApiResult<Vec<u64>> {
    let conn = db.conn().await;
    conn.execute("BEGIN", ()).await?;
    let mut changed = Vec::with_capacity(statements.len());
    for (sql, params) in statements {
        match conn.execute(sql.as_str(), params).await {
            Ok(n) => changed.push(n),
            Err(e) => {
                let _ = conn.execute("ROLLBACK", ()).await;
                return Err(e.into());
            }
        }
    }
    if let Err(e) = conn.execute("COMMIT", ()).await {
        let _ = conn.execute("ROLLBACK", ()).await;
        return Err(e.into());
    }
    Ok(changed)
}

/// A list of tickets: the workspace's, or a channel's.
#[derive(Clone, Debug)]
pub enum List {
    Workspace,
    Channel(Box<Channel>),
}

impl List {
    /// The list's key: its channel's identifier, none for the workspace's (empty in the table, see `db::key_of`).
    pub fn key(&self) -> Option<Id> {
        self.channel_id()
    }

    pub fn channel(&self) -> Option<&Channel> {
        match self {
            List::Workspace => None,
            List::Channel(channel) => Some(channel.as_ref()),
        }
    }

    pub fn channel_id(&self) -> Option<Id> {
        self.channel().map(|c| c.id)
    }

    /// How the agents' tools name it: `#name`, or `workspace`.
    pub fn name(&self) -> String {
        match self {
            List::Workspace => "workspace".to_owned(),
            List::Channel(channel) => format!("#{}", channel.name),
        }
    }

    fn book(&self) -> Book {
        match self {
            List::Workspace => Book::Workspace,
            List::Channel(channel) => Book::Channel(channel.as_ref().clone()),
        }
    }
}

/// The list kept under `key` (none: the workspace's), as it is now; a channel that is gone, or no channel's (a direct
/// conversation has none), is not found.
pub async fn list_of(db: &Db, key: Option<Id>) -> ApiResult<List> {
    let Some(key) = key else { return Ok(List::Workspace) };
    let channel = crate::chat::channel_by_id(db, key)
        .await?
        .filter(|c| c.kind == ChannelKind::Channel && c.archived_at.is_none())
        .ok_or_else(|| ApiError::NotFound("This channel does not exist.".into()))?;
    Ok(List::Channel(Box::new(channel)))
}

/// Whether `user` sees `list`.
pub fn may_see(user: &User, list: &List) -> bool {
    match list {
        List::Workspace => true,
        List::Channel(channel) => channel.members.contains(&user.id) || crate::access::reaches_every_channel(user),
    }
}

/// Whether the person `user` may add to `list` (and start, hold and finish its tickets).
pub fn may_add(user: &User, list: &List) -> bool {
    !user.is_agent
        && match list {
            List::Workspace => true,
            List::Channel(channel) => crate::access::may_change_channel(user, channel),
        }
}

/// Whether the person `user` may set `list`'s order.
pub fn may_rank(user: &User, list: &List) -> bool {
    access::may(&Standing::of(user), Act::RankTickets, list.channel())
}

/// Whether the person `user` may edit or drop `ticket` of `list`: they asked for it, or they may set the order.
pub fn may_change(user: &User, ticket: &Ticket, list: &List) -> bool {
    !user.is_agent && (ticket.asked_by == user.id || may_rank(user, list))
}

const COLUMNS: &str = "id, channel_id, rank, title, text, asked_by, added_by, created_at, message_id, state, agent_id, \
                       waiting_on, updated_at, outcome, closed_by, closed_at, note, started_at, patched_at, \
                       patched_by, patch, patch_final, patch_agreed";

fn state_of(kept: &str) -> TicketState {
    match kept {
        "under_way" => TicketState::UnderWay,
        "waiting" => TicketState::Waiting,
        _ => TicketState::Open,
    }
}

fn kept_state(state: TicketState) -> &'static str {
    match state {
        TicketState::Open => "open",
        TicketState::UnderWay => "under_way",
        TicketState::Waiting => "waiting",
    }
}

fn kept_outcome(outcome: TicketOutcome) -> &'static str {
    match outcome {
        TicketOutcome::Done => "done",
        TicketOutcome::Dropped => "dropped",
    }
}

async fn select(db: &Db, condition: &str, params: impl turso::IntoParams) -> ApiResult<Vec<Ticket>> {
    let conn = db.conn().await;
    let mut rows = conn.query(&format!("SELECT {COLUMNS} FROM tickets WHERE {condition}"), params).await?;
    let mut found = Vec::new();
    while let Some(row) = rows.next().await? {
        let channel = row.id_if_any(1)?;
        let rank: i64 = row.get(2)?;
        let state: String = row.get(9)?;
        let outcome: Option<String> = row.get(13)?;
        let patched_at: Option<i64> = row.get(18)?;
        let patch = match (patched_at, row.id_if_any(19)?) {
            (Some(at), Some(by)) => Some(TicketPatch {
                at,
                by,
                landed: row.get(20)?,
                final_solution: row.get(21)?,
                agreed_in: row.id_if_any(22)?,
            }),
            _ => None,
        };
        found.push(Ticket {
            id: row.id(0)?,
            channel_id: channel,
            rank: u32::try_from(rank).unwrap_or(0),
            title: row.get(3)?,
            text: row.get(4)?,
            asked_by: row.id(5)?,
            added_by: row.id(6)?,
            created_at: row.get(7)?,
            message_id: row.id_if_any(8)?,
            state: state_of(&state),
            agent_id: row.id_if_any(10)?,
            waiting_on: row.get(11)?,
            updated_at: row.get(12)?,
            outcome: outcome.map(|o| if o == "dropped" { TicketOutcome::Dropped } else { TicketOutcome::Done }),
            closed_by: row.id_if_any(14)?,
            closed_at: row.get(15)?,
            note: row.get(16)?,
            started_at: row.get(17)?,
            patch,
        });
    }
    Ok(found)
}

/// The ticket `id` (its identifier), if there is one.
pub async fn ticket(db: &Db, id: Id) -> ApiResult<Option<Ticket>> {
    Ok(select(db, "id = ?1", [id]).await?.pop())
}

/// A ticket's identifier, as a link that opens it in the app's Tickets (`/?t=<id>`): never said alone, but with its rank
/// in its list and its title (see `cite`), or, in its list's log, with what changed (its rank before and after).
pub fn link(id: Id) -> String {
    format!("[{id}](/?t={id})")
}

/// A ticket as it is cited, to the agents and in the logs: its identifier as a link, its rank in its list (or how it
/// left it: done, dropped) and its title (`[k3j9x0aq2m7b](/?t=k3j9x0aq2m7b), rank 2 in #team: The search`).
pub fn cite(ticket: &Ticket, list: &List) -> String {
    let place = match ticket.outcome {
        None => format!("rank {} in {}", ticket.rank, list.name()),
        Some(TicketOutcome::Done) => format!("done, in {}", list.name()),
        Some(TicketOutcome::Dropped) => format!("dropped, in {}", list.name()),
    };
    format!("{}, {place}: {}", link(ticket.id), ticket.title)
}

/// The identifier that replaced the ticket number `number`, from before tickets had identifiers (see `cite_old_numbers`),
/// if a ticket had it.
pub async fn renumbered(db: &Db, number: i64) -> ApiResult<Option<Id>> {
    let conn = db.conn().await;
    let mut rows = conn.query("SELECT id FROM ticket_numbers WHERE number = ?1", [number]).await?;
    Ok(match rows.next().await? {
        Some(row) => Some(row.id(0)?),
        None => None,
    })
}

/// Writes in each list's log, once, which identifier replaced each of its tickets' numbers from before tickets had
/// identifiers (kept by that migration in `ticket_numbers`, see `db::TASK_IDS`): one entry per list, each number with
/// the ticket cited (see `cite`), so that a number past messages, logs or memories cite can be traced.
/// A list's numbers are marked written once its entry is, so no later start writes them again, and one whose log could
/// not be written is tried again at the next start. An archived channel's wait for it to be live again; a channel that
/// is gone has no log, and its numbers are marked written without one. The numbers stay, for the agents' `ticket` tool
/// to say which identifier replaced one it is given (see `renumbered`).
pub async fn cite_old_numbers(state: &AppState) {
    if let Err(e) = cite_old_numbers_in(state).await {
        tracing::warn!("Could not write the tickets' old numbers in their lists' logs: {e}");
    }
}

async fn cite_old_numbers_in(state: &AppState) -> ApiResult<()> {
    for (citing, cited) in uncited(&state.db).await? {
        let list = match citing {
            Citing::Log(list) => list,
            Citing::Archived(_) => continue,
            Citing::Gone => {
                mark_cited(&state.db, &cited).await?;
                continue;
            }
        };
        let mut lines = Vec::new();
        for (number, id) in &cited {
            if let Some(ticket) = ticket(&state.db, *id).await? {
                lines.push(format!("- ticket {number} is now {}", cite(&ticket, &list)));
            }
        }
        let said = format!(
            "Tickets are named by an ID now, never by a number. The numbers this list's tickets had, which earlier messages, \
             logs and memories cite, and the ID of each:\n{}",
            lines.join("\n")
        );
        let entry = Entry::new(logbook::kind::TICKET, "Polybius", said);
        match logbook::try_write(state, &list.book(), entry).await {
            Ok(()) => mark_cited(&state.db, &cited).await?,
            Err(e) => tracing::warn!("Could not write the tickets' old numbers in {}'s log: {e}", list.book().title()),
        }
    }
    Ok(())
}

/// What a start does with a list's old numbers not written yet (see `cite_old_numbers`).
enum Citing {
    /// Writes them in its log.
    Log(List),
    /// Waits for it to be live again: an archived channel's (named).
    Archived(String),
    /// Marks them written without a log: a channel that is gone, or no channel's.
    Gone,
}

/// Each list's old numbers not written yet in its log, by the list's key, each with the identifier of the ticket that
/// had it, and what a start does with them.
async fn uncited(db: &Db) -> ApiResult<Vec<(Citing, Vec<(i64, Id)>)>> {
    let mut by_list: std::collections::BTreeMap<String, Vec<(i64, Id)>> = std::collections::BTreeMap::new();
    {
        let conn = db.conn().await;
        let mut rows = conn
            .query(
                "SELECT n.number, n.id, t.channel_id FROM ticket_numbers n JOIN tickets t ON t.id = n.id
                 WHERE n.logged = 0 ORDER BY n.number",
                (),
            )
            .await?;
        while let Some(row) = rows.next().await? {
            by_list.entry(row.get(2)?).or_default().push((row.get(0)?, row.id(1)?));
        }
    }
    let mut found = Vec::new();
    for (key, cited) in by_list {
        let citing = match Id::parse(&key) {
            None if key.is_empty() => Citing::Log(List::Workspace),
            None => Citing::Gone,
            Some(key) => match crate::chat::channel_by_id(db, key).await? {
                Some(channel) if channel.kind == ChannelKind::Channel && channel.archived_at.is_none() => {
                    Citing::Log(List::Channel(Box::new(channel)))
                }
                Some(channel) if channel.kind == ChannelKind::Channel => Citing::Archived(format!("#{}", channel.name)),
                _ => Citing::Gone,
            },
        };
        found.push((citing, cited));
    }
    Ok(found)
}

/// What the next start would do with the tickets' old numbers (see `cite_old_numbers`), changing nothing, for the
/// migration's rehearsal: how many it would write in each list's log, and in all; how many wait for an archived
/// channel; how many it would mark written without a log.
pub async fn old_numbers_planned(db: &Db) -> ApiResult<String> {
    let (mut written, mut waiting, mut gone, mut total) = (Vec::new(), Vec::new(), 0, 0);
    for (citing, cited) in uncited(db).await? {
        match citing {
            Citing::Log(list) => {
                total += cited.len();
                let place = match list {
                    List::Workspace => "the workspace's".to_owned(),
                    List::Channel(_) => list.name(),
                };
                written.push(format!("{} in {place}", cited.len()));
            }
            Citing::Archived(name) => waiting.push(format!("{} of archived {name}", cited.len())),
            Citing::Gone => gone += cited.len(),
        }
    }
    let mut said = match total {
        0 => "its start would write no ticket's old number in a list's log".to_owned(),
        _ => format!(
            "its start would write in its lists' logs which ID replaced each ticket's old number: {} ({total} in all)",
            written.join(", ")
        ),
    };
    if !waiting.is_empty() {
        said.push_str(&format!("; {} wait for their channel to be live again", waiting.join(", ")));
    }
    if gone > 0 {
        said.push_str(&format!("; {gone} of channels gone are marked written, with no log to write them in"));
    }
    Ok(said)
}

/// Marks the old numbers `cited` (`cite_old_numbers`) written in their list's log.
async fn mark_cited(db: &Db, cited: &[(i64, Id)]) -> ApiResult<()> {
    let numbers = cited.iter().map(|(number, _)| number.to_string()).collect::<Vec<_>>().join(", ");
    db.conn().await.execute(&format!("UPDATE ticket_numbers SET logged = 1 WHERE number IN ({numbers})"), ()).await?;
    Ok(())
}

/// `list`'s open tickets, in their order.
pub async fn open(db: &Db, list: &List) -> ApiResult<Vec<Ticket>> {
    select(db, "channel_id = ?1 AND outcome IS NULL ORDER BY rank, created_at, id", [crate::db::key_of(list.key())]).await
}

/// `list`'s latest closed tickets (at most `limit`), the latest first.
pub async fn closed(db: &Db, list: &List, limit: usize) -> ApiResult<Vec<Ticket>> {
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let condition = "channel_id = ?1 AND outcome IS NOT NULL ORDER BY closed_at DESC, created_at DESC LIMIT ?2";
    select(db, condition, (crate::db::key_of(list.key()), limit)).await
}

/// Every list `user` sees: the workspace's, then each channel's they may see, in the channels' order.
pub async fn lists_for(db: &Db, user: &User) -> ApiResult<Vec<List>> {
    let mut lists = vec![List::Workspace];
    let channels = crate::chat::all_channels(db).await?;
    let order = crate::order::order(db).await?;
    let mut seen: Vec<List> = channels.into_iter().map(|c| List::Channel(Box::new(c))).filter(|l| may_see(user, l)).collect();
    seen.sort_by_key(|l| order.iter().position(|id| Some(*id) == l.channel_id()).unwrap_or(usize::MAX));
    lists.extend(seen);
    Ok(lists)
}

/// What the agent `me` is told of the tickets as each request begins, working for `asker`: to put the request in a list
/// first, the tickets it has taken up (under way or waiting) in the lists `asker` sees, and how many are open in each.
pub async fn told(state: &AppState, me: &User, asker: &User) -> String {
    const SHOWN: usize = 10;
    // (Only people add tickets: another agent's request is in a list already, put there for the person it works for.)
    let mut told = if asker.is_agent {
        "Tickets (your manual, Tickets, binding): work each list in its order; `tickets` shows them.".to_owned()
    } else {
        "Tickets (your manual, Tickets, binding): put this request into its list with `ticket` (`add`) before you start on it, \
         unless it is there already; work the list in its order, and `tickets` shows it."
            .to_owned()
    };
    let Ok(lists) = lists_for(&state.db, asker).await else { return told };
    let mut mine = Vec::new();
    let mut counts = Vec::new();
    for list in &lists {
        let Ok(open) = open(&state.db, list).await else { continue };
        if !open.is_empty() {
            counts.push(format!("{} {}", list.name(), open.len()));
        }
        for ticket in open.into_iter().filter(|t| t.agent_id == Some(me.id) && t.state != TicketState::Open) {
            let waiting = if ticket.state == TicketState::Waiting && !ticket.waiting_on.is_empty() {
                format!(", on {}", ticket.waiting_on)
            } else {
                String::new()
            };
            let patched = if ticket.patch.is_some() { ", patched for now" } else { "" };
            mine.push(format!("{} ({}{waiting}{patched})", cite(&ticket, list), ticket.state.as_str()));
        }
    }
    if !mine.is_empty() {
        let more = mine.len().saturating_sub(SHOWN);
        mine.truncate(SHOWN);
        told += &format!(" Yours taken up: {}.", mine.join("; "));
        if more > 0 {
            told += &format!(" ({more} more: `tickets`.)");
        }
    }
    if !counts.is_empty() {
        told += &format!(" Open, in the lists {} sees: {}.", asker.display_name, counts.join(", "));
    }
    told
}

/// Who did something, as the log says it: a person, or an agent for one.
pub fn who(person: &User, agent: Option<&User>) -> String {
    match agent {
        Some(agent) => format!("{} for {}", agent.display_name, person.display_name),
        None => person.display_name.clone(),
    }
}

/// Tells those who see `list` that it changed (everyone, for the workspace's; a channel's members and the heads, for
/// a channel's), and writes what happened in its log.
async fn changed(state: &AppState, list: &List, who: &str, text: String) {
    let event = Event::TicketsChanged { channel_id: list.channel_id() };
    match list {
        List::Workspace => state.live.send_all(event),
        List::Channel(_) => {
            let users = crate::auth::all_users(&state.db).await.unwrap_or_default();
            let audience = users.iter().filter(|u| may_see(u, list)).map(|u| u.id).collect();
            state.live.send(Some(audience), event);
        }
    }
    logbook::write(state, &list.book(), Entry::new(logbook::kind::TICKET, who, text)).await;
}

/// One line, trimmed, and short enough.
fn title_of(given: &str) -> ApiResult<String> {
    let title = given.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.is_empty() {
        return Err(ApiError::BadRequest("Say what the ticket is, in a few words.".into()));
    }
    if title.chars().count() > TITLE_MAX {
        return Err(ApiError::BadRequest(
            words("A ticket's title is {max} characters at most: say the rest in its text.").with("max", TITLE_MAX),
        ));
    }
    Ok(title)
}

fn text_of(given: &str) -> ApiResult<String> {
    let text = given.trim();
    if text.chars().count() > TEXT_MAX {
        return Err(ApiError::BadRequest(words("A ticket's text is {max} characters at most.").with("max", TEXT_MAX)));
    }
    Ok(text.to_owned())
}

fn note_of(given: &str) -> ApiResult<String> {
    let note = given.trim();
    if note.chars().count() > NOTE_MAX {
        return Err(ApiError::BadRequest(
            words("What is said on a ticket's end is {max} characters at most.").with("max", NOTE_MAX),
        ));
    }
    Ok(note.to_owned())
}

fn refused_rank() -> ApiError {
    ApiError::Forbidden("Only the channel's leads and the workspace's heads can change the tickets' order.".into())
}

/// What a new ticket is.
pub struct Adding<'a> {
    pub list: &'a List,
    pub title: &'a str,
    pub text: &'a str,
    /// Where it goes (1: first); last if none.
    pub rank: Option<u32>,
    /// The message it was asked in.
    pub message: Option<Id>,
}

/// Adds a ticket to its list for the person `person` (who asks for it), by `agent` if an agent puts it there for them.
pub async fn add(state: &AppState, person: &User, agent: Option<&User>, adding: Adding<'_>) -> ApiResult<Ticket> {
    let list = adding.list;
    if !may_add(person, list) {
        return Err(match list {
            List::Channel(_) => {
                ApiError::Forbidden("Only those who may have this channel changed can add to its tickets.".into())
            }
            List::Workspace => ApiError::Forbidden("Only people add tickets.".into()),
        });
    }
    let title = title_of(adding.title)?;
    let text = text_of(adding.text)?;
    // (The message it was asked in: one its asker sees, or none.)
    if let Some(message) = adding.message {
        let found = crate::chat::message_by_id(&state.db, message).await?;
        let seen = match found {
            Some(m) => sees_conversation(state, person, m.channel_id).await?,
            None => false,
        };
        if !seen {
            return Err(ApiError::BadRequest(
                "The message it was asked in is one its asker sees (`message`), in their conversation.".into(),
            ));
        }
    }
    let id = {
        let _changing = changing(state, list).await;
        // (An identifier no ticket has: drawn again in the unlikely case one has it.)
        let id = loop {
            let id = crate::ids::new();
            if ticket(&state.db, id).await?.is_none() {
                break id;
            }
        };
        let length = u32::try_from(open(&state.db, list).await?.len()).unwrap_or(u32::MAX);
        let rank = match adding.rank {
            Some(rank) if rank != length + 1 && !may_rank(person, list) => return Err(refused_rank()),
            Some(rank) => rank.clamp(1, length + 1),
            None => length + 1,
        };
        let at = now();
        use turso::Value as V;
        at_once(
            &state.db,
            vec![
                (
                    "UPDATE tickets SET rank = rank + 1 WHERE channel_id = ?1 AND outcome IS NULL AND rank >= ?2".into(),
                    vec![crate::db::key_of(list.key()), V::Integer(i64::from(rank))],
                ),
                (
                    "INSERT INTO tickets (id, channel_id, rank, title, text, asked_by, added_by, created_at, message_id,
                     updated_at) VALUES (?9, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?7)"
                        .into(),
                    vec![
                        crate::db::key_of(list.key()),
                        V::Integer(i64::from(rank)),
                        V::Text(title.clone()),
                        V::Text(text.clone()),
                        person.id.into(),
                        agent.map_or(person.id, |a| a.id).into(),
                        V::Integer(at),
                        adding.message.into(),
                        id.into(),
                    ],
                ),
            ],
        )
        .await?;
        id
    };
    let ticket = ticket(&state.db, id).await?.ok_or(ApiError::Internal)?;
    let said =
        format!("Ticket {} added, at rank {}, asked by {}: {}", link(ticket.id), ticket.rank, person.display_name, ticket.title);
    changed(state, list, &who(person, agent), said).await;
    Ok(ticket)
}

/// Moves `ticket` (open) of `list` to `rank` (1: first; past the end, last), for `person`, who may set the order.
pub async fn move_to(
    state: &AppState,
    person: &User,
    agent: Option<&User>,
    list: &List,
    ticket: &Ticket,
    rank: u32,
) -> ApiResult<Ticket> {
    if !may_rank(person, list) {
        return Err(refused_rank());
    }
    if ticket.outcome.is_some() {
        return Err(ApiError::Conflict("This ticket has left its list already.".into()));
    }
    let (from, to) = {
        let _changing = changing(state, list).await;
        let mut order: Vec<Id> = open(&state.db, list).await?.into_iter().map(|t| t.id).collect();
        let Some(from) = order.iter().position(|id| *id == ticket.id) else {
            return Err(ApiError::Conflict("This ticket has left its list already.".into()));
        };
        order.remove(from);
        let to = usize::try_from(rank.max(1) - 1).unwrap_or(usize::MAX).min(order.len());
        order.insert(to, ticket.id);
        rank_all(&state.db, &order).await?;
        (from + 1, to + 1)
    };
    let moved = self::ticket(&state.db, ticket.id).await?.ok_or(ApiError::Internal)?;
    if from != to {
        let said = format!("Ticket {} moved from rank {from} to {to}: {}", link(moved.id), moved.title);
        changed(state, list, &who(person, agent), said).await;
    }
    Ok(moved)
}

/// Gives the tickets `order` (by their identifiers) their ranks, 1 to its length, in its order.
async fn rank_all(db: &Db, order: &[Id]) -> ApiResult<()> {
    use turso::Value as V;
    let at = now();
    let statements = order
        .iter()
        .enumerate()
        .map(|(index, id)| {
            let rank = i64::try_from(index + 1).unwrap_or(i64::MAX);
            (
                "UPDATE tickets SET rank = ?1, updated_at = ?2 WHERE id = ?3 AND rank <> ?1".to_owned(),
                vec![V::Integer(rank), V::Integer(at), V::Text(id.to_string())],
            )
        })
        .collect();
    at_once(db, statements).await?;
    Ok(())
}

/// Orders `list`'s open tickets as `ids` (their identifiers) says (every one of them, each once), for `person`, who may
/// set the order.
pub async fn reorder(state: &AppState, person: &User, list: &List, ids: &[Id]) -> ApiResult<Vec<Ticket>> {
    if !may_rank(person, list) {
        return Err(refused_rank());
    }
    let moved = {
        let _changing = changing(state, list).await;
        let before: Vec<Id> = open(&state.db, list).await?.into_iter().map(|t| t.id).collect();
        let given: std::collections::HashSet<&Id> = ids.iter().collect();
        if given != before.iter().collect() || ids.len() != before.len() {
            return Err(ApiError::Conflict("The list changed meanwhile: look at it again, then order it.".into()));
        }
        rank_all(&state.db, ids).await?;
        before != ids
    };
    let tickets = open(&state.db, list).await?;
    if moved {
        let order =
            tickets.iter().map(|t| format!("{}. {} (ticket {})", t.rank, t.title, link(t.id))).collect::<Vec<_>>().join("\n");
        changed(state, list, &person.display_name, format!("The tickets ordered anew:\n{order}")).await;
    }
    Ok(tickets)
}

/// Gives `ticket` a new title or text, for `person`, who asked for it or may set the order.
pub async fn edit(
    state: &AppState,
    person: &User,
    agent: Option<&User>,
    list: &List,
    ticket: &Ticket,
    title: Option<&str>,
    text: Option<&str>,
) -> ApiResult<Ticket> {
    if !may_change(person, ticket, list) {
        return Err(ApiError::Forbidden(
            "Only whoever asked for this ticket, the channel's leads and the workspace's heads can change it.".into(),
        ));
    }
    let title = match title {
        Some(t) => title_of(t)?,
        None => ticket.title.clone(),
    };
    let text = match text {
        Some(t) => text_of(t)?,
        None => ticket.text.clone(),
    };
    if ticket.outcome.is_some() {
        return Err(ApiError::Conflict("This ticket has left its list already: it is kept as it was.".into()));
    }
    if title == ticket.title && text == ticket.text {
        return Ok(ticket.clone());
    }
    let changed_rows = {
        let _changing = changing(state, list).await;
        state
            .db
            .conn()
            .await
            .execute(
                "UPDATE tickets SET title = ?1, text = ?2, updated_at = ?3 WHERE id = ?4 AND outcome IS NULL",
                (title.as_str(), text.as_str(), now(), ticket.id.as_str()),
            )
            .await?
    };
    if changed_rows == 0 {
        return Err(ApiError::Conflict("This ticket has left its list already: it is kept as it was.".into()));
    }
    let edited = self::ticket(&state.db, ticket.id).await?.ok_or(ApiError::Internal)?;
    let said = if title == ticket.title {
        format!("Ticket {}, at rank {}, edited: {}", link(ticket.id), edited.rank, title)
    } else {
        format!("Ticket {}, at rank {}, edited: {} (was: {})", link(ticket.id), edited.rank, title, ticket.title)
    };
    changed(state, list, &who(person, agent), said).await;
    Ok(edited)
}

/// Says where `ticket` stands: under way (by `agent`), waiting (on `waiting_on`), or open again, for `person`, who may
/// add to its list.
pub async fn set_state(
    state: &AppState,
    person: &User,
    agent: Option<&User>,
    list: &List,
    ticket: &Ticket,
    to: TicketState,
    waiting_on: &str,
) -> ApiResult<Ticket> {
    if !may_add(person, list) {
        return Err(ApiError::Forbidden("Only those who may have this channel changed can work on its tickets.".into()));
    }
    if ticket.outcome.is_some() {
        return Err(ApiError::Conflict("This ticket has left its list already.".into()));
    }
    let waiting_on = waiting_on.split_whitespace().collect::<Vec<_>>().join(" ");
    if to == TicketState::Waiting && waiting_on.is_empty() {
        return Err(ApiError::BadRequest("Say what the ticket waits for.".into()));
    }
    if waiting_on.chars().count() > TITLE_MAX {
        return Err(ApiError::BadRequest(words("What a ticket waits for is {max} characters at most.").with("max", TITLE_MAX)));
    }
    let waiting_on = if to == TicketState::Waiting { waiting_on } else { String::new() };
    let working = match to {
        TicketState::Open => None,
        _ => agent.map(|a| a.id).or(ticket.agent_id),
    };
    // (Taken up anew: a review before it is closed begins from now.)
    let started = match to {
        TicketState::UnderWay if ticket.state != TicketState::UnderWay => Some(now()),
        _ => ticket.started_at,
    };
    let changed_rows = {
        let _changing = changing(state, list).await;
        state
            .db
            .conn()
            .await
            .execute(
                "UPDATE tickets SET state = ?1, waiting_on = ?2, agent_id = ?3, started_at = ?4, updated_at = ?5
                 WHERE id = ?6 AND outcome IS NULL",
                (kept_state(to), waiting_on.as_str(), working, started, now(), ticket.id.as_str()),
            )
            .await?
    };
    if changed_rows == 0 {
        return Err(ApiError::Conflict("This ticket has left its list already.".into()));
    }
    let now_is = self::ticket(&state.db, ticket.id).await?.ok_or(ApiError::Internal)?;
    let (cited, rank) = (link(ticket.id), now_is.rank);
    let said = match to {
        TicketState::UnderWay => format!("Ticket {cited}, at rank {rank}, under way: {}", ticket.title),
        TicketState::Waiting => format!("Ticket {cited}, at rank {rank}, waits on {waiting_on}: {}", ticket.title),
        TicketState::Open => format!("Ticket {cited}, at rank {rank}, open again: {}", ticket.title),
    };
    if ticket.state != to || ticket.waiting_on != now_is.waiting_on {
        changed(state, list, &who(person, agent), said).await;
    }
    Ok(now_is)
}

/// Whether the message `id` is an agreement to patch `ticket`: written by a person who may decide on it (whoever asked
/// for it, a head, or the channel's lead: those who may drop it), themselves (never an agent writing in their name, a
/// notification or Polybius's own words), after the ticket was asked and not as its request, in a conversation `person`
/// sees.
async fn agreed(state: &AppState, person: &User, list: &List, ticket: &Ticket, id: Id) -> ApiResult<bool> {
    let Some(message) = crate::chat::message_by_id(&state.db, id).await? else { return Ok(false) };
    if message.via.is_some() || message.push.is_some() || message.by_polybius {
        return Ok(false);
    }
    if Some(message.id) == ticket.message_id || message.created_at <= ticket.created_at {
        return Ok(false);
    }
    let Some(author) = crate::auth::user_by_id(&state.db, message.author_id).await? else { return Ok(false) };
    if author.is_agent || !may_change(&author, ticket, list) {
        return Ok(false);
    }
    sees_conversation(state, person, message.channel_id).await
}

/// Whether `person` sees the conversation `channel` (a channel or a direct conversation they are in, or any channel
/// for a head).
async fn sees_conversation(state: &AppState, person: &User, channel: Id) -> ApiResult<bool> {
    let Some(found) = crate::chat::channel_by_id(&state.db, channel).await? else { return Ok(false) };
    Ok(found.members.contains(&person.id)
        || (found.kind == ChannelKind::Channel && crate::access::reaches_every_channel(person)))
}

/// A temporary solution of a ticket, landed while its final one is still to come (see `patch`).
pub struct Patching<'a> {
    /// What landed for now: the commits, what it does, what it leaves out.
    pub landed: &'a str,
    /// The final, clean solution still to come.
    pub final_solution: &'a str,
    /// The message in which whoever asked for the ticket agreed to a temporary solution (needed of an agent).
    pub agreed_in: Option<Id>,
}

/// Records on `ticket` (open) a temporary solution that landed, for `person`, who may add to its list: the ticket stays in
/// its list, marked patched, until its final solution is done. Agents go for the final solution first, and patch only
/// once whoever asked for the ticket agreed, in a message of theirs (`agreed_in`). A later patch replaces the earlier.
pub async fn patch(
    state: &AppState,
    person: &User,
    agent: Option<&User>,
    list: &List,
    ticket: &Ticket,
    patching: Patching<'_>,
) -> ApiResult<Ticket> {
    if !may_add(person, list) {
        return Err(ApiError::Forbidden("Only those who may have this channel changed can work on its tickets.".into()));
    }
    if ticket.outcome.is_some() {
        return Err(ApiError::Conflict("This ticket has left its list already.".into()));
    }
    let landed = note_of(patching.landed)?;
    let final_solution = note_of(patching.final_solution)?;
    if landed.is_empty() {
        return Err(ApiError::BadRequest(
            "Say what landed for now (`note`): the commits, what it does, what it leaves out.".into(),
        ));
    }
    if final_solution.is_empty() {
        return Err(ApiError::BadRequest("Say what the final solution is, still to come (`final`).".into()));
    }
    if agent.is_some() && ticket.state == TicketState::Open {
        return Err(ApiError::Conflict("Start the ticket first (`start`): a patch is work on it.".into()));
    }
    if agent.is_some() {
        let Some(at) = patching.agreed_in else {
            return Err(ApiError::BadRequest(
                "A temporary solution needs the agreement of whoever asked for the ticket: give the message in which they \
                 agreed (`agreed`). Without it, build the final solution."
                    .into(),
            ));
        };
        if !agreed(state, person, list, ticket, at).await? {
            return Err(ApiError::BadRequest(
                "The agreement is a message of whoever asked for the ticket (`agreed`): ask them first, in the conversation."
                    .into(),
            ));
        }
    }
    let changed_rows = {
        let _changing = changing(state, list).await;
        state
            .db
            .conn()
            .await
            .execute(
                "UPDATE tickets SET patched_at = ?1, patched_by = ?2, patch = ?3, patch_final = ?4, patch_agreed = ?5,
                 updated_at = ?1 WHERE id = ?6 AND outcome IS NULL",
                (
                    now(),
                    agent.map_or(person.id, |a| a.id),
                    landed.as_str(),
                    final_solution.as_str(),
                    patching.agreed_in,
                    ticket.id.as_str(),
                ),
            )
            .await?
    };
    if changed_rows == 0 {
        return Err(ApiError::Conflict("This ticket has left its list already.".into()));
    }
    let patched = self::ticket(&state.db, ticket.id).await?.ok_or(ApiError::Internal)?;
    let said = format!(
        "Ticket {}, at rank {}, patched, for now: {}\n\n{landed}\n\nThe final solution, still to come: {final_solution}",
        link(ticket.id),
        patched.rank,
        ticket.title
    );
    changed(state, list, &who(person, agent), said).await;
    Ok(patched)
}

/// How a ticket leaves its list: done or dropped, with what is said on it (`note`: what landed, why it was dropped; for
/// an agent closing it as done, `review` too: what its subagent's review found and ran, and `place`, where it closes
/// it from, where that review ran).
pub struct Closing<'a> {
    pub outcome: TicketOutcome,
    pub note: &'a str,
    pub review: Option<&'a str>,
    pub place: Option<crate::jobs::Place>,
}

/// Takes `ticket` out of its list as `closing` says, for `person`. Done: they may add to its list, and an agent closing
/// it ran a subagent to its end since the ticket began, where it closes it from (that review counted for this ticket
/// alone); dropped: they asked for it, or may set the order.
pub async fn close(
    state: &AppState,
    person: &User,
    agent: Option<&User>,
    list: &List,
    ticket: &Ticket,
    closing: Closing<'_>,
) -> ApiResult<Ticket> {
    let Closing { outcome, note, review, place } = closing;
    match outcome {
        TicketOutcome::Done if !may_add(person, list) => {
            return Err(ApiError::Forbidden("Only those who may have this channel changed can close its tickets.".into()));
        }
        TicketOutcome::Dropped if !may_change(person, ticket, list) => {
            return Err(ApiError::Forbidden(
                "Only whoever asked for this ticket, the channel's leads and the workspace's heads can drop it.".into(),
            ));
        }
        _ => {}
    }
    if ticket.outcome.is_some() {
        return Err(ApiError::Conflict("This ticket has left its list already.".into()));
    }
    let note = note_of(note)?;
    let review = review.map(note_of).transpose()?;
    // An agent's ticket done: its review ran first, where it closes it from, for this ticket.
    let reviewed = match (outcome, agent) {
        (TicketOutcome::Done, Some(agent)) => {
            let Some(review) = review.filter(|r| !r.is_empty()) else {
                return Err(ApiError::BadRequest("Say what the review found and what it ran (`review`).".into()));
            };
            let since = ticket.started_at.unwrap_or(ticket.created_at);
            let seat = place.map(|place| crate::jobs::Seat::new(place, agent.id));
            let Some((seat, finished)) =
                seat.and_then(|seat| Some((seat, crate::subagents::review_for(seat.agent, since, ticket.id)?)))
            else {
                return Err(ApiError::Conflict(
                    "No subagent of yours has reviewed this ticket's work since it began, here, for this ticket alone: \
                     before closing it, run one that reviews the work and runs every test an agent can run (the \
                     browser tests, the rehearsal), fix what it finds, then close it with what it found."
                        .into(),
                ));
            };
            crate::work::reviews_kept(state, seat).await;
            Some((agent.id, seat, finished, review))
        }
        _ => None,
    };
    let taken = take_out(state, person, list, ticket, outcome, &note).await;
    if let (Err(_), Some((agent, seat, ..))) = (&taken, &reviewed) {
        crate::subagents::unreview(*agent, ticket.id);
        crate::work::reviews_kept(state, *seat).await;
    }
    let (closed, taken_from) = taken?;
    // (Its rank as it left the list.)
    let (cited, rank) = (link(ticket.id), taken_from);
    let mut said = match outcome {
        TicketOutcome::Done => format!("Ticket {cited} done, from rank {rank}: {}", ticket.title),
        TicketOutcome::Dropped => format!("Ticket {cited} dropped, from rank {rank}: {}", ticket.title),
    };
    if !note.is_empty() {
        said.push_str(&format!("\n\n{note}"));
    }
    if let Some((_, _, finished, review)) = reviewed {
        let ran = if finished.description.is_empty() { String::new() } else { format!(" ({})", finished.description) };
        said.push_str(&format!("\n\nReviewed by a subagent{ran}: {review}"));
    }
    changed(state, list, &who(person, agent), said).await;
    Ok(closed)
}

/// Takes `ticket` out of `list` as `outcome` says, for `person`, with `note`: its rank given up, those after it moved up.
/// Answers it, and the rank it had.
async fn take_out(
    state: &AppState,
    person: &User,
    list: &List,
    ticket: &Ticket,
    outcome: TicketOutcome,
    note: &str,
) -> ApiResult<(Ticket, u32)> {
    let rank = {
        let _changing = changing(state, list).await;
        // (Its rank as it is now: the list may have moved since it was read.)
        let current = self::ticket(&state.db, ticket.id).await?.ok_or(ApiError::Internal)?;
        if current.outcome.is_some() {
            return Err(ApiError::Conflict("This ticket has left its list already.".into()));
        }
        use turso::Value as V;
        let at = now();
        let rank = i64::from(current.rank);
        at_once(
            &state.db,
            vec![
                (
                    "UPDATE tickets SET outcome = ?1, closed_by = ?2, closed_at = ?3, note = ?4, rank = 0, updated_at = ?3
                     WHERE id = ?5 AND outcome IS NULL"
                        .into(),
                    vec![
                        V::Text(kept_outcome(outcome).to_owned()),
                        person.id.into(),
                        V::Integer(at),
                        V::Text(note.to_owned()),
                        V::Text(ticket.id.to_string()),
                    ],
                ),
                (
                    "UPDATE tickets SET rank = rank - 1 WHERE channel_id = ?1 AND outcome IS NULL AND rank > ?2".into(),
                    vec![crate::db::key_of(list.key()), V::Integer(rank)],
                ),
            ],
        )
        .await?;
        current.rank
    };
    Ok((self::ticket(&state.db, ticket.id).await?.ok_or(ApiError::Internal)?, rank))
}

// What the app asks.

#[derive(Debug, Deserialize)]
pub struct Listing {
    /// The list: a channel's identifier (or the number it had), `workspace` for the workspace's; none for every list
    /// one sees.
    #[serde(default)]
    pub channel: Option<String>,
    /// true: the latest closed ones, rather than the open.
    #[serde(default)]
    pub closed: bool,
}

/// The list a query names (see `Listing::channel`): none for the workspace's.
fn list_key(given: &str) -> ApiResult<Option<Id>> {
    match given {
        "workspace" => Ok(None),
        given => polybius_protocol::Named::parse(given)
            .map(|named| Some(named.id(polybius_protocol::Kind::Channel)))
            .ok_or_else(|| ApiError::NotFound("This channel does not exist.".into())),
    }
}

fn person(me: &User) -> ApiResult<()> {
    if me.is_agent {
        return Err(ApiError::Forbidden("Agents use their own tools for tickets.".into()));
    }
    Ok(())
}

/// A list `me` sees, by its key, or not found.
async fn seen_list(db: &Db, me: &User, key: Option<Id>) -> ApiResult<List> {
    let list = list_of(db, key).await?;
    if !may_see(me, &list) {
        return Err(ApiError::NotFound("This channel does not exist.".into()));
    }
    Ok(list)
}

/// `GET /api/tickets`: a list's open tickets in order (or its latest closed ones), or those of every list one sees.
pub async fn view(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Query(listing): Query<Listing>,
) -> ApiResult<Json<Vec<Ticket>>> {
    person(&me)?;
    let lists = match listing.channel {
        Some(key) => vec![seen_list(&state.db, &me, list_key(&key)?).await?],
        None => lists_for(&state.db, &me).await?,
    };
    let mut all = Vec::new();
    for list in &lists {
        if listing.closed {
            all.extend(closed(&state.db, list, CLOSED_SHOWN).await?);
        } else {
            all.extend(open(&state.db, list).await?);
        }
    }
    Ok(Json(all))
}

/// `POST /api/tickets`: a person adds a ticket, which they ask for.
pub async fn create(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Json(form): Json<NewTicket>,
) -> ApiResult<Json<Ticket>> {
    person(&me)?;
    let list = seen_list(&state.db, &me, form.channel_id).await?;
    let adding = Adding { list: &list, title: &form.title, text: &form.text, rank: form.rank, message: None };
    Ok(Json(add(&state, &me, None, adding).await?))
}

/// The ticket `id` and its list, if `me` sees it; else not found, as one that does not exist (its list gone, or not
/// one `me` may see). Anything else that fails (the database) fails as it is.
async fn seen_ticket(db: &Db, me: &User, id: &str) -> ApiResult<(Ticket, List)> {
    let gone = || ApiError::NotFound("This ticket does not exist.".into());
    let found = match Id::parse(id) {
        Some(id) => ticket(db, id).await?,
        None => None,
    };
    let found = found.ok_or_else(gone)?;
    let list = seen_list(db, me, found.channel_id).await.map_err(|e| match e {
        ApiError::NotFound(_) | ApiError::Forbidden(_) => gone(),
        e => e,
    })?;
    Ok((found, list))
}

/// `GET /api/tickets/{id}`: one ticket, open or closed (a link to it followed, see `link`).
pub async fn one(State(state): State<AppState>, CurrentUser(me): CurrentUser, Path(id): Path<String>) -> ApiResult<Json<Ticket>> {
    person(&me)?;
    Ok(Json(seen_ticket(&state.db, &me, &id).await?.0))
}

/// `PATCH /api/tickets/{id}`: a person edits a ticket, moves it, or closes it.
pub async fn change(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<String>,
    Json(form): Json<TicketChange>,
) -> ApiResult<Json<Ticket>> {
    person(&me)?;
    let (found, list) = seen_ticket(&state.db, &me, &id).await?;
    let mut now_is = found;
    if form.title.is_some() || form.text.is_some() {
        now_is = edit(&state, &me, None, &list, &now_is, form.title.as_deref(), form.text.as_deref()).await?;
    }
    if let Some(rank) = form.rank {
        now_is = move_to(&state, &me, None, &list, &now_is, rank).await?;
    }
    if let Some(outcome) = form.close {
        let closing = Closing { outcome, note: form.note.as_deref().unwrap_or_default(), review: None, place: None };
        now_is = close(&state, &me, None, &list, &now_is, closing).await?;
    }
    Ok(Json(now_is))
}

/// `PUT /api/tickets/order`: a head (or a channel's lead) orders a list's open tickets.
pub async fn order(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Json(form): Json<TicketOrder>,
) -> ApiResult<Json<Vec<Ticket>>> {
    person(&me)?;
    let list = seen_list(&state.db, &me, form.channel_id).await?;
    Ok(Json(reorder(&state, &me, &list, &form.ids).await?))
}

#[cfg(test)]
mod tests {
    use polybius_protocol::{Event, TicketOutcome, TicketState};
    use serde_json::{Value, json};

    use super::*;

    use crate::ids::c;
    use crate::agent_tools::{
        Calls, call,
        tests::{caller, workspace},
    };

    /// Ada heads the workspace; Bo leads #team (Bo, Cy and Claude in it); Cy is a member of #team and #design.
    async fn team(name: &str) -> (AppState, std::path::PathBuf, Vec<User>, List) {
        let (state, data, users) = workspace(name).await;
        state
            .db
            .conn()
            .await
            .execute("UPDATE members SET role = 'lead' WHERE channel_id = ?1 AND user_id = ?2", (c(3), crate::ids::u(2)))
            .await
            .unwrap();
        let team = list_of(&state.db, Some(c(3))).await.unwrap();
        (state, data, users, team)
    }

    fn titles(tickets: &[Ticket]) -> Vec<(u32, &str)> {
        tickets.iter().map(|t| (t.rank, t.title.as_str())).collect()
    }

    fn adding<'a>(list: &'a List, title: &'a str, rank: Option<u32>) -> Adding<'a> {
        Adding { list, title, text: "", rank, message: None }
    }

    #[tokio::test]
    async fn a_list_changing_holds_only_itself() {
        let (state, data, _users, team) = team("tickets-locks").await;
        let soon = std::time::Duration::from_millis(200);
        let held = changing(&state, &team).await;
        // Another list changes meanwhile: the workspace's, another channel's.
        let design = list_of(&state.db, Some(c(2))).await.unwrap();
        assert!(tokio::time::timeout(soon, changing(&state, &List::Workspace)).await.is_ok());
        assert!(tokio::time::timeout(soon, changing(&state, &design)).await.is_ok());
        // The same list waits for it.
        assert!(tokio::time::timeout(soon, changing(&state, &team)).await.is_err());
        drop(held);
        assert!(tokio::time::timeout(soon, changing(&state, &team)).await.is_ok());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn tickets_stack_in_order_and_only_heads_and_leads_rank_them() {
        let (state, data, users, team) = team("tickets-rank").await;
        let (ada, bo, cy) = (&users[0], &users[1], &users[2]);
        let mut heard = state.live.listen();
        // Cy asks twice, Bo once: stacked in the order given.
        let first = add(&state, cy, None, adding(&team, "  The header,\n  redone ", None)).await.unwrap();
        assert_eq!((first.rank, first.title.as_str(), first.asked_by), (1, "The header, redone", cy.id));
        add(&state, cy, None, adding(&team, "The footer", None)).await.unwrap();
        let third = add(&state, bo, None, adding(&team, "The search", None)).await.unwrap();
        assert_eq!(
            titles(&open(&state.db, &team).await.unwrap()),
            [(1, "The header, redone"), (2, "The footer"), (3, "The search")]
        );
        // (Told to those who see #team's list: its members and the heads, never the workspace at large.)
        let told: Vec<_> =
            heard.drain().into_iter().filter(|(_, e)| *e == Event::TicketsChanged { channel_id: Some(c(3)) }).collect();
        assert!(!told.is_empty());
        assert!(told.iter().all(|(to, _)| to.as_ref().is_some_and(|to| to.contains(&cy.id) && to.contains(&ada.id))));
        // Cy may not place one, nor move one; asking for the last place is no ranking.
        let refused = add(&state, cy, None, adding(&team, "First!", Some(1))).await.unwrap_err();
        assert!(refused.to_string().contains("Only the channel's leads and the workspace's heads"));
        add(&state, cy, None, adding(&team, "Last", Some(4))).await.unwrap();
        assert!(move_to(&state, cy, None, &team, &third, 1).await.is_err());
        // Bo leads #team: moves the search first; Ada, a head, places one second.
        move_to(&state, bo, None, &team, &third, 1).await.unwrap();
        add(&state, ada, None, adding(&team, "Urgent", Some(2))).await.unwrap();
        let now = open(&state.db, &team).await.unwrap();
        assert_eq!(titles(&now), [(1, "The search"), (2, "Urgent"), (3, "The header, redone"), (4, "The footer"), (5, "Last")]);
        // Ordered whole, by a lead: every open ticket, each once.
        let mut ids: Vec<Id> = now.iter().map(|t| t.id).rev().collect();
        let ordered = reorder(&state, bo, &team, &ids).await.unwrap();
        assert_eq!(titles(&ordered)[0], (1, "Last"));
        assert!(reorder(&state, cy, &team, &ids).await.is_err());
        ids.pop();
        assert!(reorder(&state, bo, &team, &ids).await.unwrap_err().to_string().contains("changed meanwhile"));
        // Bo is no lead of the workspace's list: only a head orders it.
        let workspace = List::Workspace;
        let w = add(&state, bo, None, adding(&workspace, "A team lunch", None)).await.unwrap();
        add(&state, cy, None, adding(&workspace, "New laptops", None)).await.unwrap();
        assert!(move_to(&state, bo, None, &workspace, &w, 2).await.is_err());
        move_to(&state, ada, None, &workspace, &w, 2).await.unwrap();
        assert_eq!(titles(&open(&state.db, &workspace).await.unwrap()), [(1, "New laptops"), (2, "A team lunch")]);
        // The log says what happened, each ticket cited by its identifier, as a link.
        let span = crate::logbook::Span { from: 0, to: crate::db::now() + 1000, kinds: &["ticket".to_owned()], last: 100 };
        let logged = crate::logbook::read(&state, &team.book(), &span, |_| true).await;
        let moved = format!("Ticket [{0}](/?t={0}) moved from rank 3 to 1: The search", third.id);
        assert!(logged.iter().any(|e| e.text.contains(&moved)), "{logged:?}");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_ticket_is_named_by_an_identifier_made_as_it_is_added_that_never_changes() {
        let (state, data, users, team) = team("tickets-ids").await;
        let (bo, cy) = (&users[1], &users[2]);
        let first = add(&state, cy, None, adding(&team, "The header", None)).await.unwrap();
        let second = add(&state, cy, None, adding(&team, "The footer", None)).await.unwrap();
        // Letters and digits, never a number that would read as a rank; each ticket its own.
        assert!(crate::ids::is_id(first.id.as_str()) && crate::ids::is_id(second.id.as_str()));
        assert!(first.id.as_str().parse::<i64>().is_err() && first.id != second.id);
        // Moved, edited, under way, done: still the same.
        let moved = move_to(&state, bo, None, &team, &second, 1).await.unwrap();
        let edited = edit(&state, cy, None, &team, &first, Some("The header, redone"), None).await.unwrap();
        let started = set_state(&state, cy, None, &team, &edited, TicketState::UnderWay, "").await.unwrap();
        let closing = Closing { outcome: TicketOutcome::Done, note: "In 1a2b3c4.", review: None, place: None };
        let done = close(&state, cy, None, &team, &started, closing).await.unwrap();
        assert_eq!((moved.id, done.id), (second.id, first.id));
        assert_eq!(ticket(&state.db, first.id).await.unwrap().map(|t| t.rank), Some(0));
        assert_eq!(closed(&state.db, &team, 10).await.unwrap()[0].id, first.id);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn only_who_may_add_and_only_their_asker_or_a_lead_edits_or_drops() {
        let (state, data, users, _) = team("tickets-rights").await;
        let (ada, bo, cy, claude) = (&users[0], &users[1], &users[2], &users[3]);
        let design = list_of(&state.db, Some(c(2))).await.unwrap();
        // Bo is not in #design: neither sees nor adds to its list. Ada, a head, does; an agent never adds as itself.
        assert!(!may_see(bo, &design) && may_see(ada, &design));
        assert!(add(&state, bo, None, adding(&design, "Colours", None)).await.is_err());
        assert!(add(&state, claude, None, adding(&design, "Colours", None)).await.is_err());
        let ticket = add(&state, cy, None, adding(&design, "Colours", None)).await.unwrap();
        assert!(
            add(&state, cy, None, adding(&design, "   ", None)).await.unwrap_err().to_string().contains("Say what the ticket is")
        );
        let long = "x".repeat(TITLE_MAX + 1);
        assert!(add(&state, cy, None, adding(&design, &long, None)).await.is_err());
        // Cy asked for it: edits it; so does Ada; a member who did not ask cannot (Bo, not even in it).
        let edited = edit(&state, cy, None, &design, &ticket, Some("Colours, darker"), Some("As in the mock-up.")).await.unwrap();
        assert_eq!((edited.title.as_str(), edited.text.as_str()), ("Colours, darker", "As in the mock-up."));
        assert!(edit(&state, bo, None, &design, &edited, Some("Mine"), None).await.is_err());
        // Under way, waiting (on something said), open again.
        let started = set_state(&state, cy, Some(claude), &design, &edited, TicketState::UnderWay, "").await.unwrap();
        assert_eq!((started.state, started.agent_id), (TicketState::UnderWay, Some(claude.id)));
        assert!(set_state(&state, cy, Some(claude), &design, &started, TicketState::Waiting, " ").await.is_err());
        let held = set_state(&state, cy, Some(claude), &design, &started, TicketState::Waiting, "Cy's mock-up").await.unwrap();
        assert_eq!((held.state, held.waiting_on.as_str()), (TicketState::Waiting, "Cy's mock-up"));
        // Dropped by its asker, with why; then it has left the list, and the list closes up.
        let other = add(&state, cy, None, adding(&design, "Fonts", None)).await.unwrap();
        let dropped = close(
            &state,
            cy,
            None,
            &design,
            &held,
            Closing { outcome: TicketOutcome::Dropped, note: "Not needed after all.", review: None, place: None },
        )
        .await
        .unwrap();
        assert_eq!((dropped.outcome, dropped.rank, dropped.closed_by), (Some(TicketOutcome::Dropped), 0, Some(cy.id)));
        assert_eq!(titles(&open(&state.db, &design).await.unwrap()), [(1, "Fonts")]);
        assert!(
            close(&state, cy, None, &design, &dropped, Closing { outcome: TicketOutcome::Done, note: "", review: None, place: None })
                .await
                .is_err()
        );
        assert_eq!(closed(&state.db, &design, 10).await.unwrap()[0].note, "Not needed after all.");
        // (A ticket that left its list stays as it was.)
        let refused = edit(&state, cy, None, &design, &dropped, Some("Colours again"), None).await.unwrap_err();
        assert!(refused.to_string().contains("left its list"));
        let _ = other;
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn an_agent_closes_a_ticket_as_done_only_after_a_subagent_reviewed_it() {
        let (state, data, users, team) = team("tickets-review").await;
        let calls = Calls::default();
        // Claude works for Bo, in #team.
        let in_team = crate::agent_tools::Caller { place: Some((c(3), None)), ..caller(&users, 1) };
        let ticket = async |arguments: Value| call(&state, &in_team, &calls, "ticket", &arguments).await;
        let tickets = async |arguments: Value| call(&state, &in_team, &calls, "tickets", &arguments).await;
        let added =
            ticket(json!({ "action": "add", "list": "#team", "title": "The search", "text": "In the header.", "message": 2 }))
                .await
                .unwrap();
        assert_eq!(added["ticket"]["asked_by"], "@bo");
        assert_eq!(added["ticket"]["added_by"], "@claude");
        assert_eq!(added["first"]["title"], "The search");
        let id = added["ticket"]["ticket"].as_str().unwrap().to_owned();
        // Cited by its ID, as a link, with its rank and its title.
        assert_eq!(added["ticket"]["cite"], format!("[{id}](/?t={id}), rank 1 in #team: The search"));
        // Bo leads #team, so a rank may be given for Bo; to a list of a direct conversation, none.
        ticket(json!({ "action": "add", "list": "#team", "title": "Before all", "rank": 1 })).await.unwrap();
        assert!(ticket(json!({ "action": "add", "list": "@cy", "title": "X" })).await.unwrap_err().contains("A list of tickets"));
        let listed = tickets(json!({ "list": "#team" })).await.unwrap();
        assert_eq!(listed["lists"][0]["may_rank"], true);
        let shown: Vec<&str> =
            listed["lists"][0]["tickets"].as_array().unwrap().iter().map(|t| t["title"].as_str().unwrap()).collect();
        assert_eq!(shown, ["Before all", "The search"]);
        ticket(json!({ "action": "start", "ticket": id })).await.unwrap();
        // Each request then tells Claude to put it in a list, names the ticket it took up, and counts what is open.
        let said = told(&state, &users[3], &users[1]).await;
        assert!(said.contains("put this request into its list with `ticket`"));
        assert!(said.contains(&format!("Yours taken up: [{id}](/?t={id}), rank 2 in #team: The search (under way).")));
        assert!(said.contains("Open, in the lists Bo sees: #team 2."));
        // A temporary solution: only with Bo's agreement, in a message of Bo's; the ticket stays in its list.
        let patch = json!({ "action": "patch", "ticket": id, "note": "The box, without suggestions.", "final": "Suggestions as one types." });
        assert!(ticket(patch.clone()).await.unwrap_err().contains("agreement"));
        let mut by_cy = patch.clone();
        by_cy["agreed"] = json!(2);
        assert!(ticket(by_cy).await.unwrap_err().contains("ask them first"));
        // (Nor the request itself, nor an old message of Bo's: a word of Bo's since the ticket was asked.)
        let mut the_request = patch.clone();
        the_request["agreed"] = json!(1);
        assert!(ticket(the_request).await.unwrap_err().contains("ask them first"));
        let conn = state.db.conn().await;
        let okay = crate::ids::new();
        conn.execute(
            "INSERT INTO messages (id, channel_id, author_id, thread_root, body, created_at)
             VALUES (?2, ?3, ?4, NULL, 'OK for now.', ?1)",
            (crate::db::now() + 1, okay, c(3), crate::ids::u(2)),
        )
        .await
        .unwrap();
        drop(conn);
        let mut agreed = patch;
        agreed["agreed"] = json!(okay);
        let patched = ticket(agreed).await.unwrap();
        assert_eq!(patched["ticket"]["patch"]["final"], "Suggestions as one types.");
        assert_eq!((patched["ticket"]["state"].as_str(), patched["open_in_list"].as_i64()), (Some("under way"), Some(2)));
        assert!(told(&state, &users[3], &users[1]).await.contains("rank 2 in #team: The search (under way, patched for now)"));
        // Done needs a note, then a subagent's review since it began, then what the review found.
        let done = json!({ "action": "done", "ticket": id, "note": "In 1a2b3c4.", "review": "All tests pass." });
        assert!(ticket(json!({ "action": "done", "ticket": id })).await.unwrap_err().contains("Say what landed"));
        assert!(ticket(done.clone()).await.unwrap_err().contains("No subagent of yours has reviewed"));
        // (A review from before the ticket began does not count.)
        let here = users[3].id;
        crate::subagents::finished(here, 0, "an old review");
        assert!(ticket(done.clone()).await.unwrap_err().contains("No subagent of yours has reviewed"));
        crate::subagents::finished(here, crate::db::now(), "review the search");
        assert!(ticket(json!({ "action": "done", "ticket": id, "note": "In 1a2b3c4." })).await.unwrap_err().contains("`review`"));
        let closed = ticket(done).await.unwrap();
        assert_eq!(closed["ticket"]["outcome"], "done");
        assert_eq!(closed["ticket"]["cite"], format!("[{id}](/?t={id}), done, in #team: The search"));
        assert_eq!(closed["open_in_list"], 1);
        let span = crate::logbook::Span { from: 0, to: crate::db::now() + 1000, kinds: &["ticket".to_owned()], last: 100 };
        let logged = crate::logbook::read(&state, &team.book(), &span, |_| true).await;
        assert!(logged.iter().any(|e| e.text.contains("Reviewed by a subagent (review the search): All tests pass.")));
        assert!(logged.iter().any(|e| e.who == "Claude for Bo"));
        let latest = tickets(json!({ "list": "#team", "closed": true })).await.unwrap();
        assert_eq!(latest["lists"][0]["tickets"][0]["note"], "In 1a2b3c4.");
        // One ticket, whole; one Bo cannot see is refused.
        assert_eq!(tickets(json!({ "ticket": id })).await.unwrap()["ticket"]["text"], "In the header.");
        let design =
            add(&state, &users[2], None, adding(&list_of(&state.db, Some(c(2))).await.unwrap(), "Colours", None)).await.unwrap();
        // (As one there is not: nothing says it exists.)
        assert_eq!(tickets(json!({ "ticket": design.id })).await.unwrap_err(), format!("There is no ticket {}.", design.id));
        assert!(ticket(json!({ "action": "fly", "ticket": id })).await.unwrap_err().contains("There is no action fly"));
        // A ticket is never named by a number: not even its rank. Its ID, though, is taken in any case, or as its link.
        assert!(tickets(json!({ "ticket": 1 })).await.unwrap_err().contains("never its rank"));
        let cited = format!("[{id}](/?t={id}), rank 1 in #team: The search");
        for given in [id.to_uppercase(), cited, format!("https://polybius.example/?w=team&t={}", id.to_uppercase())] {
            assert_eq!(tickets(json!({ "ticket": given })).await.unwrap()["ticket"]["ticket"], id.as_str(), "{given}");
        }
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn one_ticket_is_read_by_its_identifier_by_a_person_who_sees_its_list() {
        use axum::{http::StatusCode, response::IntoResponse};
        let (state, data, users, _) = team("tickets-one").await;
        let (ada, bo, cy, claude) = (&users[0], &users[1], &users[2], &users[3]);
        let design = list_of(&state.db, Some(c(2))).await.unwrap();
        let colours = add(&state, cy, None, adding(&design, "Colours", None)).await.unwrap();
        let read = async |who: &User, id: &str| {
            let read = one(State(state.clone()), CurrentUser(who.clone()), Path(id.to_owned())).await;
            read.map(|Json(ticket)| ticket.title).map_err(|e| e.into_response().status())
        };
        // In #design: Cy reads it, and Ada, a head, who reaches every channel.
        assert_eq!(read(cy, colours.id.as_str()).await, Ok("Colours".to_owned()));
        assert_eq!(read(ada, colours.id.as_str()).await, Ok("Colours".to_owned()));
        // Bo, outside #design, is told it does not exist, as for a ticket there is not; an agent uses its own tools.
        assert_eq!(read(bo, colours.id.as_str()).await, Err(StatusCode::NOT_FOUND));
        assert_eq!(read(cy, "k3j9x0aq2m7b").await, Err(StatusCode::NOT_FOUND));
        assert_eq!(read(claude, colours.id.as_str()).await, Err(StatusCode::FORBIDDEN));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn the_numbers_tickets_had_are_written_in_their_lists_logs_once_and_kept_for_the_tools() {
        let (state, data, users, team) = team("tickets-numbers").await;
        let lunch = add(&state, &users[0], None, adding(&List::Workspace, "A team lunch", None)).await.unwrap();
        let search = add(&state, &users[1], None, adding(&team, "The search", None)).await.unwrap();
        let design = list_of(&state.db, Some(c(2))).await.unwrap();
        let colours = add(&state, &users[2], None, adding(&design, "Colours", None)).await.unwrap();
        // As the migration that gave the tickets their IDs left them: the number each had (see `db::TASK_IDS`).
        let numbers = format!(
            "INSERT INTO ticket_numbers (number, id) VALUES (12, '{}'), (31, '{}'), (40, '{}')",
            lunch.id, search.id, colours.id
        );
        state.db.conn().await.execute_batch(&numbers).await.unwrap();
        cite_old_numbers(&state).await;
        let span = crate::logbook::Span { from: 0, to: crate::db::now() + 1000, kinds: &["ticket".to_owned()], last: 100 };
        let by_polybius = async |book: &Book| {
            let read = crate::logbook::read(&state, book, &span, |_| true).await;
            read.into_iter().filter(|e| e.who == "Polybius").map(|e| e.text).collect::<Vec<_>>()
        };
        // One entry in each list's log, for its own tickets: each old number, and the ticket cited as the tools cite it.
        let in_team = by_polybius(&team.book()).await;
        assert_eq!(in_team.len(), 1, "{in_team:?}");
        let cited = format!("- ticket 31 is now [{0}](/?t={0}), rank 1 in #team: The search", search.id);
        assert!(in_team[0].contains(&cited), "{in_team:?}");
        assert!(!in_team[0].contains("ticket 12") && !in_team[0].contains("ticket 40"));
        let in_workspace = by_polybius(&Book::Workspace).await;
        assert!(in_workspace.len() == 1 && in_workspace[0].contains(&format!("- ticket 12 is now [{0}](/?t={0})", lunch.id)));
        assert_eq!(by_polybius(&design.book()).await.len(), 1);
        // Written once: a later start writes nothing again.
        cite_old_numbers(&state).await;
        assert_eq!((by_polybius(&team.book()).await.len(), by_polybius(&Book::Workspace).await.len()), (1, 1));
        // The agents' tools, given an old number, say which ID replaced it, to whoever sees its list.
        let calls = Calls::default();
        let for_bo = crate::agent_tools::Caller { place: Some((c(3), None)), ..caller(&users, 1) };
        for given in [json!(31), json!("31"), json!("#31")] {
            let starting = json!({ "action": "start", "ticket": given });
            let refused = call(&state, &for_bo, &calls, "ticket", &starting).await.unwrap_err();
            // Cited whole (its rank, list and title), and plainly not a rank: an agent told "take ticket 2" sees it is not.
            let cited = format!("Ticket 31 is now [{0}](/?t={0}), rank 1 in #team: The search.", search.id);
            assert!(refused.starts_with(&cited) && refused.contains("a number is never a rank"), "{refused}");
        }
        // Bo does not see #design: its old number says nothing of it.
        let refused = call(&state, &for_bo, &calls, "tickets", &json!({ "ticket": 40 })).await.unwrap_err();
        assert!(refused.contains("never its rank") && !refused.contains(colours.id.as_str()), "{refused}");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn the_numbers_a_log_could_not_take_are_written_at_a_later_start() {
        let (state, data, users, team) = team("tickets-numbers-later").await;
        let lunch = add(&state, &users[0], None, adding(&List::Workspace, "A team lunch", None)).await.unwrap();
        let search = add(&state, &users[1], None, adding(&team, "The search", None)).await.unwrap();
        let design = list_of(&state.db, Some(c(2))).await.unwrap();
        let colours = add(&state, &users[2], None, adding(&design, "Colours", None)).await.unwrap();
        let fonts = add(&state, &users[2], None, adding(&design, "Fonts", None)).await.unwrap();
        let numbers = format!(
            "INSERT INTO ticket_numbers (number, id) VALUES (12, '{}'), (31, '{}'), (40, '{}'), (41, '{}');
             UPDATE tickets SET channel_id = '{}' WHERE id = '{}';
             UPDATE channels SET archived_at = 1 WHERE id = '{}';",
            lunch.id, search.id, colours.id, fonts.id, c(77), fonts.id, c(2)
        );
        state.db.conn().await.execute_batch(&numbers).await.unwrap();
        // #team's log cannot be written: a file stands where its folder would.
        let folder = team.book().folder(&state).unwrap();
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::write(&folder, "").unwrap();
        let logged = async || {
            let conn = state.db.conn().await;
            let mut rows = conn.query("SELECT number, logged FROM ticket_numbers ORDER BY number", ()).await.unwrap();
            let mut found = Vec::new();
            while let Some(row) = rows.next().await.unwrap() {
                found.push((row.get::<i64>(0).unwrap(), row.get::<i64>(1).unwrap() == 1));
            }
            found
        };
        cite_old_numbers(&state).await;
        // The workspace's is written; #team's waits for its log, archived #design's for it to be live again; the ticket
        // of a channel that is gone has no log to wait for.
        assert_eq!(logged().await, [(12, true), (31, false), (40, false), (41, true)]);
        std::fs::remove_file(&folder).unwrap();
        state.db.conn().await.execute("UPDATE channels SET archived_at = NULL WHERE id = ?1", [c(2)]).await.unwrap();
        cite_old_numbers(&state).await;
        assert_eq!(logged().await, [(12, true), (31, true), (40, true), (41, true)]);
        let span = crate::logbook::Span { from: 0, to: crate::db::now() + 1000, kinds: &["ticket".to_owned()], last: 100 };
        for (book, number) in [(team.book(), 31), (design.book(), 40)] {
            let read = crate::logbook::read(&state, &book, &span, |_| true).await;
            let cited = read.iter().filter(|e| e.who == "Polybius").map(|e| e.text.as_str()).collect::<Vec<_>>();
            assert!(cited.len() == 1 && cited[0].contains(&format!("- ticket {number} is now")), "{cited:?}");
        }
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
