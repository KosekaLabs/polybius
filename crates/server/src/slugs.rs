//! A channel's slug follows its name: renamed, a channel takes the slug its new name makes (`Website` makes `website`;
//! a number after it when another channel has it), and everything that names it by its slug follows, so that no one is
//! left with a name that no longer says what the channel is:
//!
//! - the links to its documents (`[[#slug/path]]`, and their addresses written out, `?c=slug&…`) in every message and
//!   message box of the workspace, and in every channel's notes (a commit in each repository that has one, by whoever
//!   renamed it);
//! - the agents' memories and the workspace's instructions for agents, which name it (`#slug`) as the agents address it;
//! - its repository's name.
//!
//! As the server starts, every channel whose slug is not the one its name makes takes it the same way (`settle`).
//!
//! Nothing on disk moves: its folder is named by an identifier that never changes (`layout::channel_folder`). The agents'
//! sessions under way keep their copy of it under its former slug in their containers until they end: the next ones
//! have it under the new.

use std::path::PathBuf;

use polybius_protocol::{Channel, ChannelKind, Event, Id, Role, User};

use crate::{AppState, error::ApiResult};

/// Whether a character may stand in a slug, as a link names one (see the app's `doc_links::is_slug`).
fn slug_char(c: char) -> bool {
    c.is_alphanumeric() || c == '-' || c == '_'
}

/// How the app writes a slug in an address (`markdown::encode`): letters, digits and `-_.~` as they are, the rest
/// percent-encoded.
fn encoded(slug: &str) -> String {
    let mut out = String::new();
    for byte in slug.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// What a rename changes in texts: the channel's slug `from` that becomes `to`, in the workspace `workspace` (its slug).
pub struct Rename<'a> {
    pub from: &'a str,
    pub to: &'a str,
    pub workspace: &'a str,
}

impl Rename<'_> {
    /// A text with its links to the channel's documents following its new slug, if it had any: `[[#from/…]]`, and the
    /// documents' addresses written out (`?w=<workspace>&c=from&…`; `?c=from&…` too when the text is in the channel's
    /// own workspace, `here`).
    pub fn relinked(&self, text: &str, here: bool) -> Option<String> {
        let (from, to) = (encoded(self.from), encoded(self.to));
        let mut pairs =
            vec![(format!("?w={}&c={from}&", encoded(self.workspace)), format!("?w={}&c={to}&", encoded(self.workspace)))];
        if here {
            pairs.push((format!("[[#{}/", self.from), format!("[[#{}/", self.to)));
            pairs.push((format!("?c={from}&"), format!("?c={to}&")));
        }
        let mut out = text.to_owned();
        for (old, new) in &pairs {
            if out.contains(old.as_str()) {
                out = out.replace(old.as_str(), new);
            }
        }
        (out != text).then_some(out)
    }

    /// A text naming the channel as agents address it (`#from`, a whole name: not the start of a longer one, nor a
    /// heading of a page's address) with its new slug, and its links following it (see `relinked`), if it had any.
    pub fn renamed(&self, text: &str) -> Option<String> {
        let linked = self.relinked(text, true);
        let source = linked.as_deref().unwrap_or(text);
        let needle = format!("#{}", self.from);
        let mut out = String::with_capacity(source.len());
        let mut rest = source;
        let mut changed = false;
        while let Some(at) = rest.find(&needle) {
            let before = if at > 0 { rest[..at].chars().last() } else { out.chars().last() };
            let after = rest[at + needle.len()..].chars().next();
            let whole = !before.is_some_and(|c| c.is_alphanumeric() || c == '&' || c == '/' || c == '#')
                && !after.is_some_and(slug_char);
            out.push_str(&rest[..at]);
            if whole {
                out.push('#');
                out.push_str(self.to);
                changed = true;
            } else {
                out.push_str(&needle);
            }
            rest = &rest[at + needle.len()..];
        }
        out.push_str(rest);
        if changed { Some(out) } else { linked }
    }
}

/// What a rename moved, for the channel's log.
#[derive(Debug, Default)]
pub struct Moved {
    /// Messages and message boxes whose links followed.
    pub messages: usize,
    /// Repositories whose notes' links followed (a commit in each).
    pub repositories: usize,
    /// Agents' memories that followed.
    pub memories: usize,
}

impl Moved {
    /// What moved, as a channel's log says it.
    pub fn said(&self) -> String {
        format!(
            "the links to its documents followed in {} messages, {} repositories' notes and {} agents' memories",
            self.messages, self.repositories, self.memories
        )
    }
}

/// The channel `before` was given the display name `name` by `who`: it takes the slug that name makes, and everything
/// that goes by its slug follows (see the module's notes). Called with the workspace's writes held, before its new
/// display name is kept. Answers its new slug, if it changed, with what moved.
pub async fn follow(state: &AppState, before: &Channel, name: &str, who: &User) -> ApiResult<Option<(String, Moved)>> {
    if before.kind != ChannelKind::Channel {
        return Ok(None);
    }
    let to = {
        let conn = state.db.conn().await;
        crate::chat::free_slug(&conn, name, Some(before.id)).await?
    };
    if to == before.name {
        return Ok(None);
    }
    let from = before.name.clone();
    let mut after = before.clone();
    after.name = to.clone();
    state.db.conn().await.execute("UPDATE channels SET name = ?1 WHERE id = ?2", (to.as_str(), before.id)).await?;
    crate::repos::rename_repository(state, &after).await;
    tracing::info!("#{from} is #{to} now");
    let mut moved = Moved::default();
    let workspace = state.workspace.slug();
    let rename = Rename { from: &from, to: &to, workspace: &workspace };
    moved.messages = relink_messages(state, &rename).await;
    moved.memories = rename_memories(state, &rename).await;
    rename_in_instructions(state, &rename);
    moved.repositories = relink_notes(state, &rename, who).await;
    Ok(Some((to, moved)))
}

/// Brings every channel's slug in line with its name, as the server starts: a channel whose slug is not the one its
/// name makes (named before slugs followed names) takes it through `follow`, as a rename does, everything that goes by
/// its slug following, and its log says so. A channel whose slug is already its name's is left as it is, so running it
/// again moves nothing.
///
/// Two channels whose names make the same slug: the one that has it keeps it, and the other takes a number after it
/// (`website-2`), as a rename does. A slug one channel gives up may be the one another's name makes: the moves to a
/// slug as the name makes it go first, again and again while one frees another, then those that need a number. The
/// commits in the notes are Polybius's, made through the workspace's first agent (else a head). Answers how many moves
/// were made.
pub async fn settle(state: &AppState) -> usize {
    let Some(who) = acting(state).await else { return 0 };
    let _gate = state.writes.lock().await;
    let (mut count, mut passes) = (0, 0);
    loop {
        let ids = match named_channels(state).await {
            Ok(ids) => ids,
            Err(e) => {
                tracing::error!("Could not list the channels to bring their slugs in line: {e:?}");
                return count;
            }
        };
        // (Each move takes a channel to a slug earlier in its name's order, so this ends; the bound is only a guard.)
        passes += 1;
        if passes > 2 * (ids.len() + 1) {
            break;
        }
        let plain = settle_pass(state, &ids, &who, true).await;
        count += plain;
        if plain > 0 {
            continue;
        }
        let numbered = settle_pass(state, &ids, &who, false).await;
        count += numbered;
        if numbered == 0 {
            break;
        }
    }
    count
}

/// One pass of `settle` over the channels `ids`: each whose slug is not its name's takes it (only if it is the slug as
/// the name makes it, with no number after it, when `plain_only`). Answers how many moved.
async fn settle_pass(state: &AppState, ids: &[Id], who: &User, plain_only: bool) -> usize {
    let mut count = 0;
    for id in ids {
        let Ok(Some(before)) = crate::chat::channel_by_id(&state.db, *id).await else { continue };
        if plain_only {
            let plain = crate::chat::slug_of(&before.display_name);
            let conn = state.db.conn().await;
            let to = crate::chat::free_slug(&conn, &before.display_name, Some(before.id)).await;
            if !to.is_ok_and(|to| to == plain) {
                continue;
            }
        }
        let (slug, moved) = match follow(state, &before, &before.display_name, who).await {
            Ok(Some(followed)) => followed,
            Ok(None) => continue,
            Err(e) => {
                tracing::error!("Could not bring #{}'s slug in line with its name: {e:?}", before.name);
                continue;
            }
        };
        count += 1;
        let Ok(Some(channel)) = crate::chat::channel_by_id(&state.db, *id).await else { continue };
        state.live.send(crate::chat::audience(&channel), Event::ChannelUpdated(channel.clone()));
        let text = format!(
            "Brought #{} in line with its name, {}: it is #{slug} now, and {}.",
            before.name,
            channel.shown_name(),
            moved.said()
        );
        let entry = crate::logbook::Entry::new(crate::logbook::kind::SETTINGS, "Polybius", text);
        crate::logbook::write_in(state, &channel, None, entry).await;
    }
    count
}

/// The channels (not archived) that have a display name of their own, oldest first: a channel with none goes by its
/// slug, which is then its name.
async fn named_channels(state: &AppState) -> ApiResult<Vec<Id>> {
    let conn = state.db.conn().await;
    let mut rows = conn
        .query("SELECT id FROM channels WHERE kind = 'channel' AND archived_at IS NULL AND display_name != '' ORDER BY id", ())
        .await?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next().await? {
        ids.push(row.get(0)?);
    }
    Ok(ids)
}

/// Who Polybius acts as when it brings slugs in line by itself: the workspace's first agent, shown as Polybius, else
/// its first head.
async fn acting(state: &AppState) -> Option<User> {
    if let Some(agent) = crate::agents::first(state).await {
        return Some(User { display_name: "Polybius".to_owned(), ..agent });
    }
    let users = crate::auth::all_users(&state.db).await.ok()?;
    users.into_iter().find(|u| !u.is_agent && !u.removed && polybius_protocol::access::workspace_role(u) == Role::Head)
}

/// In every workspace, the messages and message boxes linking to the channel's documents follow its new slug (each
/// message's people told of it): answers how many.
async fn relink_messages(state: &AppState, rename: &Rename<'_>) -> usize {
    let mut count = 0;
    for other in state.install().all() {
        let here = other.workspace.id == state.workspace.id;
        match relink_messages_in(&other, rename, here).await {
            Ok(n) => count += n,
            Err(e) => tracing::error!("Could not relink the messages of workspace {}: {e:?}", other.workspace.id),
        }
    }
    count
}

async fn relink_messages_in(state: &AppState, rename: &Rename<'_>, here: bool) -> ApiResult<usize> {
    let (a, b) = (format!("[[#{}/", rename.from), format!("c={}&", encoded(rename.from)));
    let mut found: Vec<(Id, String)> = Vec::new();
    let mut drafts: Vec<(Id, Id, Id, String)> = Vec::new();
    {
        let conn = state.db.conn().await;
        let mut rows = conn
            .query("SELECT id, body FROM messages WHERE instr(body, ?1) > 0 OR instr(body, ?2) > 0", (a.as_str(), b.as_str()))
            .await?;
        while let Some(row) = rows.next().await? {
            found.push((row.get(0)?, row.get(1)?));
        }
        let mut rows = conn
            .query(
                "SELECT user_id, channel_id, thread_root, body FROM drafts
                 WHERE instr(body, ?1) > 0 OR instr(body, ?2) > 0",
                (a.as_str(), b.as_str()),
            )
            .await?;
        while let Some(row) = rows.next().await? {
            drafts.push((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?));
        }
    }
    let mut count = 0;
    for (id, body) in found {
        let Some(body) = rename.relinked(&body, here) else { continue };
        state.db.conn().await.execute("UPDATE messages SET body = ?1 WHERE id = ?2", (body.as_str(), id)).await?;
        let _ = crate::chat::retell(state, id).await;
        count += 1;
    }
    for (user, channel, thread, body) in drafts {
        let Some(body) = rename.relinked(&body, here) else { continue };
        state
            .db
            .conn()
            .await
            .execute(
                "UPDATE drafts SET body = ?1 WHERE user_id = ?2 AND channel_id = ?3 AND thread_root = ?4",
                (body.as_str(), user, channel, thread),
            )
            .await?;
        count += 1;
    }
    Ok(count)
}

/// The agents' memories (those kept now) naming the channel, or linking to its documents, follow its new slug: answers
/// how many.
async fn rename_memories(state: &AppState, rename: &Rename<'_>) -> usize {
    let found = async {
        let conn = state.db.conn().await;
        let mut rows = conn
            .query(
                "SELECT id, text, COALESCE(summary, '') FROM memories WHERE status != 'forgotten' AND (instr(text, ?1) > 0 OR instr(COALESCE(summary, ''), ?1) > 0 OR instr(text, ?2) > 0)",
                (format!("#{}", rename.from), format!("c={}&", encoded(rename.from))),
            )
            .await?;
        let mut found: Vec<(Id, String, String)> = Vec::new();
        while let Some(row) = rows.next().await? {
            found.push((row.get(0)?, row.get(1)?, row.get(2)?));
        }
        Ok::<_, turso::Error>(found)
    }
    .await;
    let found = match found {
        Ok(found) => found,
        Err(e) => {
            tracing::error!("Could not read the memories naming #{}: {e}", rename.from);
            return 0;
        }
    };
    let mut count = 0;
    for (id, text, summary) in found {
        let (new_text, new_summary) = (rename.renamed(&text), rename.renamed(&summary));
        if new_text.is_none() && new_summary.is_none() {
            continue;
        }
        let text = new_text.unwrap_or(text);
        let summary = new_summary.unwrap_or(summary);
        let kept = state
            .db
            .conn()
            .await
            .execute(
                "UPDATE memories SET text = ?1, summary = NULLIF(?2, '') WHERE id = ?3",
                (text.as_str(), summary.as_str(), id),
            )
            .await;
        match kept {
            Ok(_) => count += 1,
            Err(e) => tracing::error!("Could not rename #{} in memory {id}: {e}", rename.from),
        }
    }
    count
}

/// The workspace's instructions for agents, when they name the channel, name it by its new slug (the version before
/// kept in their history, as an approved proposal's is).
fn rename_in_instructions(state: &AppState, rename: &Rename<'_>) {
    let Ok(Some(before)) = crate::instructions::current(&state.layout) else { return };
    let Some(after) = rename.renamed(&before) else { return };
    if let Err(e) = crate::instructions::write(&state.layout, Some(&before), &after, crate::db::now()) {
        tracing::error!("Could not rename #{} in the workspace's instructions: {e:?}", rename.from);
    }
}

/// In every channel's repository, the notes linking to the channel's documents follow its new slug: a commit on its
/// main branch, by `who`, with every file that changes. Answers in how many repositories.
async fn relink_notes(state: &AppState, rename: &Rename<'_>, who: &User) -> usize {
    let Ok(channels) = crate::chat::all_channels(&state.db).await else { return 0 };
    let mut count = 0;
    for channel in channels.iter().filter(|c| c.kind == ChannelKind::Channel) {
        match relink_notes_in(state, rename, who, channel).await {
            Ok(true) => count += 1,
            Ok(false) => {}
            Err(e) => tracing::error!("Could not relink the notes of #{}: {e:?}", channel.name),
        }
    }
    count
}

async fn relink_notes_in(state: &AppState, rename: &Rename<'_>, who: &User, channel: &Channel) -> ApiResult<bool> {
    let repo: PathBuf = state.git.path_of(channel.id);
    if !repo.is_dir() {
        return Ok(false);
    }
    let git = &state.git;
    let head = git.run(&repo, &["symbolic-ref", "--short", "HEAD"], None, 4096).await?;
    let branch = head.text().trim().to_owned();
    if !head.ok || branch.is_empty() {
        return Ok(false);
    }
    let tip = git.run(&repo, &["rev-parse", "--verify", "-q", &format!("refs/heads/{branch}^{{commit}}")], None, 4096).await?;
    let tip = tip.text().trim().to_owned();
    if tip.is_empty() {
        return Ok(false);
    }
    // (Its branch moved meanwhile, the commit is refused: `commit_texts`.)
    let (a, b) = (format!("[[#{}/", rename.from), format!("c={}&", encoded(rename.from)));
    let listed =
        git.run(&repo, &["grep", "-I", "-l", "-z", "-F", "-e", &a, "-e", &b, &tip, "--"], None, 16 * 1024 * 1024).await?;
    let prefix = format!("{tip}:");
    let paths: Vec<String> = listed
        .text()
        .split('\0')
        .filter_map(|p| p.strip_prefix(&prefix))
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect();
    let mut files = Vec::new();
    for path in paths {
        let shown = git.run(&repo, &["cat-file", "blob", &format!("{tip}:{path}")], None, crate::repos::MAX_BLOB).await?;
        if !shown.ok {
            continue;
        }
        let Ok(text) = String::from_utf8(shown.stdout.clone()) else { continue };
        if let Some(text) = rename.relinked(&text, true) {
            files.push((path, text));
        }
    }
    if files.is_empty() {
        return Ok(false);
    }
    let before = git.refs(&repo).await?;
    let identity = crate::repos::Identity::of(who, &state.public_origin);
    let message = format!("docs: the links to #{}'s documents follow its new name, #{}", rename.from, rename.to);
    crate::edits::commit_texts(git, &repo, &branch, &tip, &files, &message, &identity).await?;
    crate::announce::said_in_channel(state, who, channel.id, &channel.name, &repo, &before).await;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_names_follow_a_new_slug() {
        let rename = Rename { from: "site", to: "web", workspace: "atlas" };
        // Links to its documents, in its workspace.
        assert_eq!(
            rename.relinked("[[#site/Base.md]] [[#site/a.md#B|it]] /?w=atlas&c=site&file=x /?c=site&file=y", true).as_deref(),
            Some("[[#web/Base.md]] [[#web/a.md#B|it]] /?w=atlas&c=web&file=x /?c=web&file=y")
        );
        // Another channel's, a longer slug's, plain words: nothing.
        assert_eq!(rename.relinked("[[#sites/Base.md]] [[#site-2/x]] the site /?w=other&c=site&file=x", true), None);
        // From another workspace, only the addresses naming this one.
        assert_eq!(
            rename.relinked("[[#site/Base.md]] /?c=site&file=y /?w=atlas&c=site&file=x", false).as_deref(),
            Some("[[#site/Base.md]] /?c=site&file=y /?w=atlas&c=web&file=x")
        );
        // Named as the agents address it: a whole name, not a longer one, nor a page's heading.
        assert_eq!(
            rename.renamed("#site, (#site) #site. #site-2 #sites page#site [[#site/x]] #site").as_deref(),
            Some("#web, (#web) #web. #site-2 #sites page#site [[#web/x]] #web")
        );
        assert_eq!(rename.renamed("nothing here"), None);
        // A slug with letters of its own is written as the app writes it in addresses.
        let accented = Rename { from: "café", to: "bar", workspace: "atlas" };
        assert_eq!(accented.relinked("/?c=caf%C3%A9&file=x", true).as_deref(), Some("/?c=bar&file=x"));
    }

    /// Sets a channel's slug as if it had been left behind by its name (before slugs followed names).
    async fn stale(state: &AppState, id: Id, slug: &str) {
        state.db.conn().await.execute("UPDATE channels SET name = ?1 WHERE id = ?2", (slug, id)).await.unwrap();
    }

    async fn slug(state: &AppState, id: Id) -> String {
        crate::chat::channel_by_id(&state.db, id).await.unwrap().unwrap().name
    }

    /// What a channel's log says of its settings (its slug brought in line, among them).
    async fn logged(state: &AppState, id: Id) -> Vec<String> {
        let channel = crate::chat::channel_by_id(&state.db, id).await.unwrap().unwrap();
        let kinds = [crate::logbook::kind::SETTINGS.to_owned()];
        let span = crate::logbook::Span { from: 0, to: i64::MAX, kinds: &kinds, last: 100 };
        let book = crate::logbook::Book::of(&channel);
        crate::logbook::read(state, &book, &span, |_| true).await.into_iter().map(|e| e.text).collect()
    }

    #[tokio::test]
    async fn at_start_every_channel_s_slug_is_brought_in_line_with_its_name() {
        let (state, data, users) = crate::deploy::tests::people("slugs-settle").await;
        let ada = &users[0];
        let make = |name: &'static str| {
            let state = state.clone();
            let ada = ada.clone();
            async move { crate::chat::make_channel(&state, &ada, name, "", None, Vec::new()).await.unwrap() }
        };
        // Website kept the slug of a name it had before; Design's is right.
        let website = make("Website").await;
        stale(&state, website.id, "old-site").await;
        let design = make("Design").await;
        let body = "See [[#old-site/Base.md]] and #old-site.";
        let form =
            polybius_protocol::NewMessage { body: body.into(), thread_root: None, attachments: Vec::new(), anchor: None };
        let (linking, _) = crate::chat::post_as(&state, design.id, ada, form).await.unwrap();
        state
            .db
            .conn()
            .await
            .execute(
                "INSERT INTO memories (agent_id, kind, key, text, audience, status, created_at, updated_at)
                 VALUES (?1, 'fact', 'site', 'The site is in #old-site.', 'agent', 'active', 0, 0)",
                [ada.id],
            )
            .await
            .unwrap();
        // Two whose names make the same slug, one of which has it; two that have each other's; and one whose slug is
        // another's that will move.
        let site = make("Site").await;
        let other_site = make("Site").await;
        stale(&state, other_site.id, "older-site").await;
        let brand = make("Brand").await;
        let web = make("Web").await;
        stale(&state, brand.id, "web").await;
        stale(&state, web.id, "brand").await;
        let notes = make("Notes").await;
        let ideas = make("Ideas").await;
        stale(&state, notes.id, "old-notes").await;
        stale(&state, ideas.id, "notes").await;

        // (Brand moves twice: once to brand-2, so that Web takes web, then to brand.)
        assert_eq!(settle(&state).await, 7);
        assert_eq!(slug(&state, website.id).await, "website");
        let linked = crate::chat::message_by_id(&state.db, linking.id).await.unwrap().unwrap();
        assert_eq!(linked.body, "See [[#website/Base.md]] and #old-site.");
        let memory: String = {
            let conn = state.db.conn().await;
            let mut rows = conn.query("SELECT text FROM memories WHERE key = 'site'", ()).await.unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        assert_eq!(memory, "The site is in #website.");
        let said = logged(&state, website.id).await;
        assert!(
            said.iter().any(|t| t.starts_with("Brought #old-site in line with its name, Website: it is #website now")),
            "{said:?}"
        );
        // The one that had it keeps it; the other takes a number after it.
        assert_eq!((slug(&state, site.id).await, slug(&state, other_site.id).await), ("site".into(), "site-2".into()));
        // Each takes the slug the other gave up.
        assert_eq!((slug(&state, brand.id).await, slug(&state, web.id).await), ("brand".into(), "web".into()));
        // Notes waits for Ideas to give up its slug, and moves once.
        assert_eq!((slug(&state, notes.id).await, slug(&state, ideas.id).await), ("notes".into(), "ideas".into()));
        assert_eq!(logged(&state, notes.id).await.len(), 1);
        // One already right is left as it is, with nothing in its log.
        assert_eq!(slug(&state, design.id).await, "design");
        assert!(logged(&state, design.id).await.is_empty());
        assert!(logged(&state, site.id).await.is_empty());
        // Again, nothing moves.
        assert_eq!(settle(&state).await, 0);
        assert_eq!(logged(&state, website.id).await.len(), said.len());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
