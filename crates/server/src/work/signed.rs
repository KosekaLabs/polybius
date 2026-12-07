//! The agent's commits, signed as they come in (see `signing`). Once their authorship is checked (`authorship`), the
//! commits that bringing the agent's work in would add to the channel's repository are made again, each with the same
//! tree, author, dates and message, its parents those made again before it:
//!
//! - for a person its `Asked-by:` line names who asked for the work (see `authorship::asked_by`), authored by the agent
//!   or by them: authored and committed by them, by the name and address they chose for their commits, signed with
//!   their key, when they sign and let the agents commit in their name (as the agent's otherwise; unsigned, by them,
//!   when they do not sign), as a commit crediting them below;
//! - authored by the agent: committed by the agent, signed with its key;
//! - crediting a party by its `Author:` line (see `authorship::credit`), checked or approved: authored by that party,
//!   by the name and address they chose for their commits, and committed and signed as their own commits are (by
//!   them, with their key, when they sign and let the agents commit in their name; by the agent, with its key, when
//!   they would rather the agents commit in their own names; as it was, unsigned, when they do not sign);
//! - anything else (a person who does not sign, a commit a head approved in someone else's name): as it was, made again
//!   only if a parent was, without a signature.
//!
//! A handle in a commit names whoever held it when the commit was written (see `authorship::Named`), and an address at
//! the server's host it is made with is the one under the handle its party held then (when it was written, for its
//! author; when it was committed, for its committer): so the agent's commits from a session begun before it was renamed
//! come in under the handle it took, never under the one it gave up.
//!
//! Made again, they are new commits: the agent's copy still holds them as it made them. So Polybius remembers, per
//! channel, which commit each one became (`signed_commits:<channel>` in the settings, the newest few thousand), and
//! when the copy brings them again (work it went on with on top of them, before its copy was brought level) they are
//! taken as what they became, not brought in twice; and the copy is brought level with what came in as soon as it can
//! be (its branch moved to the commits as they came in, which hold the same files, once nothing is at work in it and
//! while it is where the work left it).
//!
//! What is signed here is only ever what comes in now, once: a history already in a repository is never signed, made
//! again or rewritten, and nothing may be added that would (no setting, right or command). (A channel's published
//! copy, `mirror`, is another repository: each of its commits is made once, beside the channel's, from it.)

use std::{
    collections::HashMap,
    path::Path as FsPath,
    sync::{Mutex, PoisonError},
};

use polybius_protocol::{Id, User};

use super::{
    Copy,
    authorship::{Credit, Named, Person, asked_by, credit, party_asking},
    copy_git,
};
use crate::{AppState, repos::Identity};

/// The setting remembering what the agent's commits became in a channel, as `old new` lines, newest last.
fn map_key(channel: Id) -> String {
    format!("signed_commits:{channel}")
}

/// How many commits a channel's map remembers (the oldest are let go: a copy is brought level well before).
const REMEMBERED: usize = 4096;

/// The most git may say of the new commits, in bytes.
const MAX_LIST: usize = 16 << 20;

/// Who signs which commits as they come in: the agent its own, and the person the work was for theirs, if they sign
/// and let the agents commit in their name; and the parties the commits credit by their `Author:` lines, as found. A
/// handle in a commit names whoever held it when the commit was written (see `authorship::Named`).
pub(super) struct Signer {
    agent: Signs,
    /// The agent's account.
    agent_id: Id,
    /// The people whose names the agent's commits may carry (see `Copy::in_their_name`): those the work was for.
    people: Vec<Id>,
    /// The workspace's parties, as the commits name them.
    named: Named,
    /// The parties credited so far, by id (none: they come in as they were).
    credited: Mutex<HashMap<Id, Option<Credited>>>,
}

/// Someone who signs: the party, whose commits they are (by name and address), who commits them (as they are now),
/// with which key.
#[derive(Clone)]
struct Signs {
    party: Id,
    who: Person,
    identity: Identity,
    key: std::path::PathBuf,
}

/// How a commit crediting a party is made: authored by `author` (the identity of `party`, as it is now), and committed
/// and signed by `signs` (none: its committer as it was, unsigned).
#[derive(Clone)]
struct Credited {
    party: Id,
    author: Identity,
    signs: Option<Signs>,
}

impl Signer {
    /// Who signs a commit by `name` and `address` (as git gives its author, written at `at`), if anyone: the agent its
    /// own.
    fn of_author(&self, name: &str, address: &str, at: i64) -> Option<&Signs> {
        self.agent.who.is(name, address, at).then_some(&self.agent)
    }

    /// The person a commit (by `name` and `address`, as git gives its author, written at `at`) is for: whom its
    /// `Asked-by:` line names, else, naming no one, whom the work was for when it is by them (as git was set in copies
    /// of before). Them, and how their commits name them. None for the agent itself or another agent, someone the work
    /// was not for, or no one known.
    async fn person_for(&self, state: &AppState, message: &str, name: &str, address: &str, at: i64) -> Option<(User, Person)> {
        let written = asked_by(message);
        if written.is_empty() {
            let parties = &self.named.parties;
            for party in parties.iter().filter(|u| self.people.contains(&u.id) && !u.is_agent && u.id != self.agent_id) {
                let who = whose(state, &self.named, party).await;
                if who.is(name, address, at) {
                    return Some((party.clone(), who));
                }
            }
            return None;
        }
        let party = party_asking(&written, &self.named, at).ok()?;
        if party.is_agent || party.id == self.agent_id || !self.people.contains(&party.id) {
            return None;
        }
        Some((party.clone(), whose(state, &self.named, party).await))
    }

    /// How a commit crediting `user` is made (none: it comes in as it was).
    async fn credited(&self, state: &AppState, user: &User) -> Option<Credited> {
        let known = self.credited.lock().unwrap_or_else(PoisonError::into_inner).get(&user.id).cloned();
        if let Some(known) = known {
            return known;
        }
        let found = self.find(state, user).await;
        self.credited.lock().unwrap_or_else(PoisonError::into_inner).insert(user.id, found.clone());
        found
    }

    /// `credited`, worked out: the agent itself, another agent (by its own name, with its key), or a person, as they
    /// chose for their commits.
    async fn find(&self, state: &AppState, user: &User) -> Option<Credited> {
        let agent = Credited { party: self.agent_id, author: self.agent.identity.clone(), signs: Some(self.agent.clone()) };
        if user.id == self.agent_id {
            return Some(agent);
        }
        let (identity, who, sign) = if user.is_agent {
            (Identity::of(user, &state.public_origin), self.named.person(user), true)
        } else {
            let choices = crate::signing::choices(state, user).await;
            if !choices.agents_commit {
                // (They would rather the agents commit in their own names: the agent's then, the line crediting them.)
                return Some(agent);
            }
            let who = self.named.person(user).also(&choices.identity);
            (choices.identity, who, choices.sign)
        };
        let signs = if sign {
            match crate::signing::ensure_key(state, user).await {
                Ok(key) => Some(Signs { party: user.id, who, identity: identity.clone(), key }),
                Err(problem) => {
                    let handle = &user.username;
                    tracing::error!("Commits crediting @{handle} come in unsigned: their key could not be made ({problem})");
                    None
                }
            }
        } else {
            None
        };
        Some(Credited { party: user.id, author: identity, signs })
    }
}

/// How a person's commits name them (by the handles they held, and the name and address they chose, too).
async fn whose(state: &AppState, named: &Named, party: &User) -> Person {
    let chosen = crate::signing::choices(state, party).await;
    named.person(party).also(&chosen.identity)
}

/// Who signs the commits of work `me` (the agent) did (`people`: whose names its commits may carry), the agent's key
/// made first if it has none (each person's, as their commits come). None if the agent's key cannot be made (the
/// server lacks `ssh-keygen`, say): nothing is signed then, and the commits come in as they were made, as before
/// signing was.
pub(super) async fn signer(state: &AppState, me: &User, people: Vec<Id>) -> Option<Signer> {
    let named = Named::load(state).await.unwrap_or_else(|problem| {
        tracing::error!("The agent's commits come in signed as its own only: the parties could not be read ({problem})");
        Named::default()
    });
    let agent = match crate::signing::ensure_key(state, me).await {
        Ok(key) => Signs { party: me.id, who: named.person(me), identity: Identity::of(me, &state.public_origin), key },
        Err(problem) => {
            tracing::error!("The agent's commits come in unsigned: its signing key could not be made ({problem})");
            return None;
        }
    };
    Some(Signer { agent, agent_id: me.id, people, named, credited: Mutex::default() })
}

/// What the agent's commits became in `channel`, as remembered.
async fn remembered(state: &AppState, channel: Id) -> Vec<(String, String)> {
    let kept = crate::db::setting(&state.db, &map_key(channel)).await.ok().flatten().unwrap_or_default();
    kept.lines().filter_map(|line| line.split_once(' ')).map(|(old, new)| (old.to_owned(), new.to_owned())).collect()
}

/// Remembers what more of the agent's commits became in `channel`.
pub(crate) async fn remember(state: &AppState, channel: Id, more: &[(String, String)]) {
    if more.is_empty() {
        return;
    }
    let mut pairs = remembered(state, channel).await;
    pairs.retain(|(old, _)| !more.iter().any(|(o, _)| o == old));
    pairs.extend(more.iter().cloned());
    let skip = pairs.len().saturating_sub(REMEMBERED);
    let text: String = pairs[skip..].iter().map(|(old, new)| format!("{old} {new}\n")).collect();
    if let Err(e) = crate::db::set_setting(&state.db, &map_key(channel), Some(&text)).await {
        tracing::warn!("Could not remember what the agent's commits became in channel {channel}: {e}");
    }
}

/// The agent's commits that came into `channel` made again, signed, as it made them (its copy may still hold them so).
pub(super) async fn brought(state: &AppState, channel: Id) -> Vec<String> {
    remembered(state, channel).await.into_iter().map(|(old, _)| old).collect()
}

/// What a commit of an agent's copy of `channel` became as it came in, made again (signed): `id` whole or its first
/// characters (7 at least). None if no such commit was made again (it came in as it was, or not yet).
pub(crate) async fn became(state: &AppState, channel: Id, id: &str) -> Option<String> {
    let id = id.trim().to_ascii_lowercase();
    if id.len() < 7 || !id.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    remembered(state, channel).await.into_iter().rev().find(|(old, _)| old.starts_with(&id)).map(|(_, new)| new)
}

/// Which commit of an agent's copy became `id` in `channel` as it came in, made again (signed): `id` whole or its first
/// characters (7 at least). None if no such commit was made again.
pub(crate) async fn came_from(state: &AppState, channel: Id, id: &str) -> Option<String> {
    let id = id.trim().to_ascii_lowercase();
    if id.len() < 7 || !id.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    remembered(state, channel).await.into_iter().rev().find(|(_, new)| new.starts_with(&id)).map(|(old, _)| old)
}

/// What the agent's commit `id` became as it came into `channel`, if it was made again (else itself).
pub(super) async fn translate(state: &AppState, channel: Id, id: &str) -> String {
    remembered(state, channel).await.into_iter().rev().find(|(old, _)| old == id).map_or_else(|| id.to_owned(), |(_, new)| new)
}

/// Whether the repository has the object `id`.
async fn has(state: &AppState, repo: &FsPath, id: &str) -> bool {
    state.git.run(repo, &["cat-file", "-e", &format!("{id}^{{commit}}")], None, 64).await.is_ok_and(|ran| ran.ok)
}

/// A commit as git keeps it: its header's fields (each with its continuation lines), and its message.
pub(crate) struct Raw {
    pub(crate) fields: Vec<(String, Vec<u8>)>,
    pub(crate) message: Vec<u8>,
}

impl Raw {
    /// Reads a commit object.
    pub(crate) fn parse(bytes: &[u8]) -> Result<Self, String> {
        let unreadable = || "a commit could not be read".to_owned();
        let end = bytes.windows(2).position(|w| w == b"\n\n").ok_or_else(unreadable)?;
        let (header, message) = (&bytes[..=end], &bytes[end + 2..]);
        let mut fields: Vec<(String, Vec<u8>)> = Vec::new();
        for line in header.split_inclusive(|b| *b == b'\n') {
            if let Some(more) = line.strip_prefix(b" ") {
                // A continuation of the field before (a signature, a merged tag).
                let (_, value) = fields.last_mut().ok_or_else(unreadable)?;
                value.push(b'\n');
                value.extend_from_slice(more.strip_suffix(b"\n").unwrap_or(more));
                continue;
            }
            let line = line.strip_suffix(b"\n").unwrap_or(line);
            let space = line.iter().position(|b| *b == b' ').ok_or_else(unreadable)?;
            let key = String::from_utf8(line[..space].to_vec()).map_err(|_| unreadable())?;
            fields.push((key, line[space + 1..].to_vec()));
        }
        Ok(Raw { fields, message: message.to_vec() })
    }

    /// A field's first value, as text.
    pub(crate) fn field(&self, key: &str) -> Option<String> {
        self.fields.iter().find(|(k, _)| k == key).map(|(_, v)| String::from_utf8_lossy(v).into_owned())
    }

    /// The commit again, with `parents`, its author `author` and committer `committer` if given (else as they were),
    /// and no signature (one made for the commit as it was holds no more).
    fn again(&self, parents: &[String], author: Option<&str>, committer: Option<&str>) -> Vec<u8> {
        let mut out = Vec::new();
        let mut parents_written = false;
        for (key, value) in &self.fields {
            let value: &[u8] = match key.as_str() {
                "gpgsig" | "gpgsig-sha256" => continue,
                "parent" => {
                    // All of them where the first was.
                    if !parents_written {
                        for parent in parents {
                            out.extend_from_slice(format!("parent {parent}\n").as_bytes());
                        }
                        parents_written = true;
                    }
                    continue;
                }
                "author" => {
                    // (A root commit, or one whose parents all went: none written yet.)
                    if !parents_written {
                        for parent in parents {
                            out.extend_from_slice(format!("parent {parent}\n").as_bytes());
                        }
                        parents_written = true;
                    }
                    author.map_or(value.as_slice(), str::as_bytes)
                }
                "committer" => committer.map_or(value.as_slice(), str::as_bytes),
                _ => value,
            };
            out.extend_from_slice(key.as_bytes());
            out.push(b' ');
            // (Continuation lines start with a space again.)
            for (i, line) in value.split(|b| *b == b'\n').enumerate() {
                if i > 0 {
                    out.extend_from_slice(b"\n ");
                }
                out.extend_from_slice(line);
            }
            out.push(b'\n');
        }
        out.push(b'\n');
        out.extend_from_slice(&self.message);
        out
    }
}

/// `Name <address> when` as git writes a person in a commit: the name and address, and the rest (the time and zone).
pub(crate) fn person_in(line: &str) -> Option<(&str, &str, &str)> {
    let open = line.rfind(" <")?;
    let close = line.rfind('>')?;
    (close > open).then(|| (line[..open].trim(), &line[open + 2..close], line[close + 1..].trim()))
}

/// When a commit's author or committer (`Name <address> seconds zone`, as git writes them) made it, in milliseconds.
pub(crate) fn when(line: &str) -> Option<i64> {
    let after = &line[line.rfind('>')? + 1..];
    after.split_whitespace().next()?.parse::<i64>().ok()?.checked_mul(1000)
}

/// Inserts an SSH signature into a commit object as git does: a `gpgsig` field (`gpgsig-sha256` in a repository of
/// SHA-256 ids) at the end of its header, each line after the first starting with a space.
pub(crate) fn with_signature(payload: &[u8], signature: &str, sha256: bool) -> Vec<u8> {
    let end = payload.windows(2).position(|w| w == b"\n\n").map_or(payload.len(), |at| at + 1);
    let mut field = String::from(if sha256 { "gpgsig-sha256" } else { "gpgsig" });
    for line in signature.lines() {
        field.push(' ');
        field.push_str(line);
        field.push('\n');
    }
    let mut out = payload[..end].to_vec();
    out.extend_from_slice(field.as_bytes());
    out.extend_from_slice(&payload[end..]);
    out
}

/// Makes the commit `id` again as the signer says (its parents now `parents`), unless nothing would change. Answers
/// what it became.
async fn again(state: &AppState, repo: &FsPath, signer: &Signer, id: &str, parents: &[String]) -> Result<String, String> {
    let ran = state.git.run(repo, &["cat-file", "commit", id], None, 64 << 20).await.map_err(|e| e.to_string())?;
    if !ran.ok || ran.truncated {
        return Err(format!("git cat-file failed: {}", ran.stderr.trim()));
    }
    let raw = Raw::parse(&ran.stdout)?;
    let was: Vec<String> =
        raw.fields.iter().filter(|(k, _)| k == "parent").map(|(_, v)| String::from_utf8_lossy(v).into_owned()).collect();
    let author = raw.field("author").unwrap_or_default();
    let (name, address, written) = person_in(&author).ok_or("a commit's author could not be read")?;
    // (When it was written: what its handles named then. A line with no time, which git never writes, as at the epoch.)
    let at = when(&author).unwrap_or_default();
    // Crediting a party by its `Author:` line: theirs (the guard checked it, or a head approved it). Else, made by the
    // agent (or by them) for a person its `Asked-by:` line names, who asked for the work: theirs, as they chose for the
    // agents' commits in their name. Else by its author.
    let message = String::from_utf8_lossy(&raw.message);
    let credited = match credit(&message) {
        Credit::Named(handle) => match signer.named.holder(&handle, at).cloned() {
            Some(user) => signer.credited(state, &user).await,
            None => None,
        },
        Credit::Unclear(_) => None,
        Credit::Nobody => match signer.person_for(state, &message, name, address, at).await {
            Some((party, who)) if signer.agent.who.is(name, address, at) || who.is(name, address, at) => {
                signer.credited(state, &party).await
            }
            _ => None,
        },
    };
    // Its author as they were when it was written: an address at the server's host is under the handle they held then
    // (the agent's commits from a session begun before it was renamed come in under its handle since), as `holder`
    // tells it. Whoever held none then is not made its author, and the commit stays as written: the guard, which ran
    // before, lets in an address at the host only for whom `Holders::named` names, who held a handle then, so only
    // a commit a head approved comes here so.
    let credited = credited.and_then(|c| Some((signer.named.then(c.party, &c.author, at)?, c.signs)));
    let (author, signs) = match &credited {
        Some((then, signs)) => {
            let line = format!("{} <{}> {written}", then.name, then.address);
            (Some(line).filter(|line| *line != author), signs.as_ref())
        }
        None => {
            let as_written = Identity { name: name.to_owned(), address: address.to_owned() };
            match signer.of_author(name, address, at).zip(signer.named.then(signer.agent_id, &as_written, at)) {
                Some((signs, then)) => {
                    let moved = !then.address.eq_ignore_ascii_case(address);
                    (moved.then(|| format!("{name} <{}> {written}", then.address)), Some(signs))
                }
                None => (None, None),
            }
        }
    };
    // Its committer the one who signs, as they were when it was committed (when they held no handle then, as only a
    // commit a head approved may say, it stays unsigned and as it was).
    let signed = match signs {
        Some(signs) => {
            let line = raw.field("committer").unwrap_or_default();
            let (_, _, committed) = person_in(&line).ok_or("a commit's committer could not be read")?;
            signer
                .named
                .then(signs.party, &signs.identity, when(&line).unwrap_or_default())
                .map(|then| (signs, format!("{} <{}> {committed}", then.name, then.address)))
        }
        None => None,
    };
    let (signs, committer) = signed.unzip();
    if signs.is_none() && author.is_none() && was == parents {
        return Ok(id.to_owned());
    }
    let payload = raw.again(parents, author.as_deref(), committer.as_deref());
    let object = match signs {
        Some(signs) => with_signature(&payload, &crate::signing::sign(&signs.key, &payload).await?, id.len() == 64),
        None => payload,
    };
    let made = state.git.run(repo, &["hash-object", "-t", "commit", "-w", "--stdin"], Some(object), 1024).await;
    let made = made.map_err(|e| e.to_string())?;
    let new = made.text().trim().to_owned();
    if !made.ok || !crate::repos::is_object_id(&new) {
        return Err(format!("git hash-object failed: {}", made.stderr.trim()));
    }
    Ok(new)
}

/// Signs the commits that bringing `tip` into the channel's repository `repo` would add (those on none of its
/// branches or tags, but the branches holding the agent's commits for their authorship, which are not in yet), as the
/// signer says, each made again on what its parents became. Answers what `tip` became.
pub(super) async fn sign_new(
    state: &AppState,
    repo: &FsPath,
    channel: Id,
    signer: &Signer,
    tip: &str,
) -> Result<String, String> {
    let refs = state.git.refs(repo).await.map_err(|e| e.to_string())?;
    let held: Vec<String> =
        super::unmerged::held(state, channel).await.into_iter().map(|u| format!("refs/heads/{}", u.branch)).collect();
    let known: String = refs
        .iter()
        .filter(|(name, _)| (name.starts_with("refs/heads/") && !held.contains(name)) || name.starts_with("refs/tags/"))
        .map(|(_, (_, commit))| format!("^{commit}\n"))
        .collect();
    let revs = format!("{tip}\n{known}");
    let ran = state
        .git
        .run(repo, &["rev-list", "--stdin", "--topo-order", "--reverse", "--parents"], Some(revs.into_bytes()), MAX_LIST)
        .await
        .map_err(|e| e.to_string())?;
    if !ran.ok || ran.truncated {
        return Err(format!("git rev-list failed: {}", ran.stderr.trim()));
    }
    let earlier: HashMap<String, String> = remembered(state, channel).await.into_iter().collect();
    let mut became: HashMap<String, String> = HashMap::new();
    let mut more = Vec::new();
    for line in ran.text().lines() {
        let mut ids = line.split_whitespace();
        let Some(id) = ids.next() else { continue };
        // Made again when it came in before (the copy still holds it as it was): the same again.
        if let Some(signed) = earlier.get(id)
            && has(state, repo, signed).await
        {
            became.insert(id.to_owned(), signed.clone());
            continue;
        }
        let parents: Vec<String> = ids.map(|p| became.get(p).cloned().unwrap_or_else(|| p.to_owned())).collect();
        let new = again(state, repo, signer, id, &parents).await?;
        if new != id {
            more.push((id.to_owned(), new.clone()));
        }
        became.insert(id.to_owned(), new);
    }
    remember(state, channel, &more).await;
    Ok(became.get(tip).cloned().unwrap_or_else(|| tip.to_owned()))
}

/// Signs one commit Polybius made itself for the agent's work (a merge), as the signer says, its parents as they are.
/// Answers what it became.
pub(super) async fn sign_one(state: &AppState, repo: &FsPath, signer: &Signer, id: &str) -> Result<String, String> {
    let ran = state.git.run(repo, &["rev-list", "--parents", "-n", "1", id], None, 4096).await.map_err(|e| e.to_string())?;
    if !ran.ok {
        return Err(format!("git rev-list failed: {}", ran.stderr.trim()));
    }
    let parents: Vec<String> = ran.text().split_whitespace().skip(1).map(str::to_owned).collect();
    again(state, repo, signer, id, &parents).await
}

/// Brings a copy level with what its work became as it came in: it takes the commits as they came in (`now`) from the
/// repository, so what comes in next from it builds on them; and, once nothing is at work in it (`idle`), its main
/// branch moves from `was` (the commit it made) to `now` (the same files, signed), if it is still at `was`. While the
/// agent may still be at work there, its branch is left where it is (moving it then could fail a commit of its own
/// under way); its commits as it made them are taken as what they became when they come again.
pub(super) async fn level(state: &AppState, copy: &Copy, repo: &FsPath, was: &str, now: &str, idle: bool) {
    if was == now {
        return;
    }
    let [fetch, update] = level_steps(repo, &copy.main, was, now);
    let (fetch, update): (Vec<&str>, Vec<&str>) =
        (fetch.iter().map(String::as_str).collect(), update.iter().map(String::as_str).collect());
    let fetched = copy_git(state, &copy.path, Some(repo), &fetch, &[]).await;
    let moved = match fetched {
        Ok(_) if idle => copy_git(state, &copy.path, None, &update, &[]).await.map(|_| ()),
        Ok(_) => Ok(()),
        Err(problem) => Err(problem),
    };
    if let Err(problem) = moved {
        tracing::debug!("The agent's copy of channel {} stays where its work went on: {problem}", copy.channel.id);
    }
}

/// What git does in a copy to bring it level (see `level`): it takes the commit `now` from the repository (on one of
/// its branches, or reached from one), then moves its main branch from `was` to it, only if it is still at `was`. The
/// files are the same, so what is checked out and staged stays as it is.
pub(super) fn level_steps(repo: &FsPath, main: &str, was: &str, now: &str) -> [Vec<String>; 2] {
    let owned = |args: &[&str]| args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>();
    [
        owned(&["fetch", "--quiet", "--no-tags", &repo.to_string_lossy(), now]),
        owned(&["update-ref", &format!("refs/heads/{main}"), now, was]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_commit_is_made_again_as_it_was_but_for_what_changes() {
        let sig = "-----BEGIN PGP SIGNATURE-----\n\nabc\n-----END PGP SIGNATURE-----";
        let continued = sig.replace('\n', "\n ");
        let bytes = format!(
            "tree {t}\nparent {p}\nparent {q}\nauthor Ada <ada@example.com> 1700000000 +0100\ncommitter Claude \
             <claude@example.com> 1700000001 +0000\nencoding ISO-8859-1\ngpgsig {continued}\n\nfeat: one\n\nAsked-by: Ada\n",
            t = "1".repeat(40),
            p = "2".repeat(40),
            q = "3".repeat(40),
        );
        let raw = Raw::parse(bytes.as_bytes()).unwrap();
        assert_eq!(raw.field("gpgsig").unwrap(), sig);
        assert_eq!(raw.message, b"feat: one\n\nAsked-by: Ada\n");
        // Unchanged but for its signature, which goes.
        let parents = ["2".repeat(40), "3".repeat(40)];
        let same = String::from_utf8(raw.again(&parents, None, None)).unwrap();
        assert_eq!(same, bytes.replace(&format!("gpgsig {continued}\n"), ""));
        // Other parents, another committer.
        let other =
            String::from_utf8(raw.again(&["4".repeat(40)], None, Some("Ada <ada@example.com> 1700000001 +0000"))).unwrap();
        assert!(other.contains(&format!("tree {}\nparent {}\nauthor Ada", "1".repeat(40), "4".repeat(40))), "{other}");
        assert!(other.contains("\ncommitter Ada <ada@example.com> 1700000001 +0000\nencoding ISO-8859-1\n\nfeat: one"));
        // A root commit gets its parents before its author.
        let root =
            Raw::parse(format!("tree {}\nauthor A <a@x> 1 +0000\ncommitter A <a@x> 1 +0000\n\nm", "1".repeat(40)).as_bytes())
                .unwrap();
        let rooted = String::from_utf8(root.again(&["5".repeat(40)], None, None)).unwrap();
        assert!(rooted.starts_with(&format!("tree {}\nparent {}\nauthor A", "1".repeat(40), "5".repeat(40))), "{rooted}");
        // A signature goes at the end of the header, its lines continued.
        let signed = String::from_utf8(with_signature(b"tree x\nauthor a\n\nmsg\n", "L1\nL2\n", false)).unwrap();
        assert_eq!(signed, "tree x\nauthor a\ngpgsig L1\n L2\n\nmsg\n");
        assert_eq!(
            person_in("Ada L. <ada@example.com> 1700000000 +0100"),
            Some(("Ada L.", "ada@example.com", "1700000000 +0100"))
        );
        assert_eq!(person_in("nobody"), None);
    }
}
