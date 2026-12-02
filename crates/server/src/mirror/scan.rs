//! The scan before anything is pushed: every object a push would send is read, and the push is refused if any of it
//! holds what must not go out:
//!
//! - a path left out (a twin's tree holding one: the filter missed it), or a `.internal` or `.mirror-exempt`;
//! - an internal address (one a rewrite names) in a commit's author or committer, its message, or a file, or an
//!   internal host (a rewrite's domain) named in a file;
//! - something shaped like a secret, in a message or a file, as reading the server hides them (`server_read::secrets`:
//!   private keys, tokens, passwords in addresses, values of settings named as secret); files the settings let through
//!   (`allow`), or the branches' `.mirror-exempt`, are not searched for secrets;
//! - one of the words that must not go out, in a path, a message or a file, as a whole word, whatever its case.
//!
//! A file the branches' `.mirror-exempt` lets hold a word, an address or a host is not refused for holding it (in its
//! text or its name); a commit's message always is.
//!
//! A finding says where (the file and its line, or the commit), never the secret itself. Binary files are not read.

use std::{collections::HashSet, path::Path};

use polybius_protocol::mirror::{EXEMPT_FILE, Finding, FindingKind, INTERNAL_FILE};

use super::{
    export::Objects,
    rules::{Exempt, Patterns, Rewriter, addresses_in, glob},
};
use crate::{
    repos::Git,
    server_read::secrets::looks_secret,
    work::signed::{Raw, person_in},
};

/// How many findings are kept to be shown (all are counted).
pub const SHOWN: usize = 200;
/// How many findings one file gives at most (the rest of it is counted as one more).
const PER_FILE: usize = 20;
/// How many bytes of files are read before they are searched, together.
const BATCH: usize = 8 << 20;

/// What the scan looks for.
#[derive(Clone, Debug, Default)]
pub struct Rules {
    pub exclude: Patterns,
    pub allow: Patterns,
    pub words: Vec<String>,
    pub rewriter: Rewriter,
    pub exempt: Exempt,
}

/// What the scan found: those kept to be shown, and how many in all.
#[derive(Debug, Default)]
pub struct Found {
    pub shown: Vec<Finding>,
    pub total: u64,
}

impl Found {
    fn add(&mut self, finding: Finding) {
        self.total += 1;
        if self.shown.len() < SHOWN {
            self.shown.push(finding);
        }
    }

    fn extend(&mut self, more: Vec<Finding>, total: u64) {
        let extra = total - more.len() as u64;
        for finding in more {
            self.add(finding);
        }
        self.total += extra;
    }
}

/// Whether `word` is in `lower` (a line in lowercase) as a whole word.
fn holds_word(lower: &str, word: &str) -> bool {
    let wordish = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    lower
        .match_indices(word)
        .any(|(at, _)| !wordish(lower[..at].chars().next_back()) && !wordish(lower[at + word.len()..].chars().next()))
}

/// The hosts named in `line`: its runs of letters, digits, dots and dashes holding a dot.
fn hosts_in(line: &str) -> impl Iterator<Item = &str> {
    line.split(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '-'))
        .map(|t| t.trim_matches('.'))
        .filter(|t| t.contains('.'))
}

/// What one text (a file at `path`, or a commit's message) holds that must not go out: findings, at most `PER_FILE`,
/// and how many in all.
fn text(
    rules: &Rules,
    hosts: &[String],
    path: Option<&str>,
    commit: Option<&str>,
    body: &str,
    secrets: bool,
) -> (Vec<Finding>, u64) {
    let mut found = Vec::new();
    let mut total = 0;
    // (A file the branches let hold what is found.)
    let lets = |found: &str| path.is_some_and(|p| rules.exempt.lets(p, found));
    let mut add = |kind: FindingKind, line: usize, what: String| {
        total += 1;
        if found.len() < PER_FILE {
            found.push(Finding {
                kind,
                path: path.map(str::to_owned),
                line: u32::try_from(line + 1).ok(),
                commit: commit.map(str::to_owned),
                what,
            });
        }
    };
    for (n, line) in body.lines().enumerate() {
        if secrets && looks_secret(line) {
            add(FindingKind::Secret, n, "Something shaped like a secret (a key, a token or a password).".into());
        }
        for (start, end) in addresses_in(line) {
            if rules.rewriter.internal(&line[start..end]) && !lets(&line[start..end]) {
                add(FindingKind::Address, n, format!("An internal address: {}.", &line[start..end]));
            }
        }
        if !hosts.is_empty() {
            // (Outside the addresses: a host in one is said with it.)
            let mut outside = line.to_owned();
            for (start, end) in addresses_in(line) {
                outside.replace_range(start..end, &" ".repeat(end - start));
            }
            for host in hosts_in(&outside) {
                let lower = host.to_lowercase();
                if hosts.iter().any(|h| glob(h, &lower, true)) && !lets(&lower) {
                    add(FindingKind::Address, n, format!("An internal host: {host}."));
                }
            }
        }
        if !rules.words.is_empty() {
            let lower = line.to_lowercase();
            for word in &rules.words {
                if holds_word(&lower, word) && !lets(word) {
                    add(FindingKind::Word, n, format!("The word “{word}”."));
                }
            }
        }
    }
    (found, total)
}

/// Searches files read (each with its path), together, off the server's threads.
async fn search(rules: &Rules, hosts: &[String], files: Vec<(String, Vec<u8>)>) -> (Vec<Finding>, u64) {
    let (rules, hosts) = (rules.clone(), hosts.to_vec());
    tokio::task::spawn_blocking(move || {
        let mut found = Vec::new();
        let mut total = 0;
        for (path, content) in files {
            let body = String::from_utf8_lossy(&content);
            let searched = !rules.allow.file(&path) && !rules.exempt.secrets.file(&path);
            let (more, count) = text(&rules, &hosts, Some(&path), None, &body, searched);
            found.extend(more);
            total += count;
        }
        (found, total)
    })
    .await
    .unwrap_or_else(|_| (Vec::new(), 0))
}

/// Whether a file's content is binary (as git tells it: a NUL in its first 8,000 bytes).
fn binary(content: &[u8]) -> bool {
    content.iter().take(8000).any(|b| *b == 0)
}

/// Scans what pushing `tips` would send from the published copy's repository `repo`, the commits `known` being
/// there already (what was published before).
pub async fn scan(git: &Git, repo: &Path, tips: &[String], known: &[String], rules: &Rules) -> Result<Found, String> {
    let input: String = tips.iter().map(|t| format!("{t}\n")).chain(known.iter().map(|k| format!("^{k}\n"))).collect();
    let ran = git
        .run(repo, &["rev-list", "--objects", "--stdin"], Some(input.into_bytes()), 512 << 20)
        .await
        .map_err(|e| e.to_string())?;
    if !ran.ok || ran.truncated {
        return Err(format!("git rev-list failed: {}", ran.stderr.trim()));
    }
    let hosts = rules.rewriter.internal_hosts();
    let mut objects = Objects::start(git, repo)?;
    let mut found = Found::default();
    let mut walked: HashSet<(String, String)> = HashSet::new();
    let mut pending: Vec<(String, Vec<u8>)> = Vec::new();
    let mut pending_bytes = 0;
    for line in ran.text().lines() {
        let (id, path) = match line.split_once(' ') {
            Some((id, path)) => (id, Some(path)),
            None => (line, None),
        };
        let Some((kind, content)) = objects.read(id).await? else { continue };
        match kind.as_str() {
            "commit" => {
                let raw = Raw::parse(&content)?;
                commit(rules, &hosts, id, &raw, &mut found);
                if let Some(tree) = raw.field("tree") {
                    walk(&mut objects, rules, id, &tree, "", &mut walked, &mut found).await?;
                }
            }
            "blob" if !binary(&content) => {
                pending_bytes += content.len();
                pending.push((path.unwrap_or_default().to_owned(), content));
                if pending_bytes >= BATCH {
                    let (more, total) = search(rules, &hosts, std::mem::take(&mut pending)).await;
                    found.extend(more, total);
                    pending_bytes = 0;
                }
            }
            _ => {}
        }
    }
    if !pending.is_empty() {
        let (more, total) = search(rules, &hosts, pending).await;
        found.extend(more, total);
    }
    Ok(found)
}

/// What a commit itself holds that must not go out: its author's and committer's addresses, its message.
fn commit(rules: &Rules, hosts: &[String], id: &str, raw: &Raw, found: &mut Found) {
    for who in ["author", "committer"] {
        let line = raw.field(who).unwrap_or_default();
        if let Some((_, address, _)) = person_in(&line)
            && rules.rewriter.internal(address)
        {
            found.add(Finding {
                kind: FindingKind::Address,
                path: None,
                line: None,
                commit: Some(id.to_owned()),
                what: format!("An internal address as its {who}: {address}."),
            });
        }
    }
    let message = String::from_utf8_lossy(&raw.message);
    let (more, total) = text(rules, hosts, None, Some(id), &message, true);
    found.extend(more, total);
}

/// Walks a commit's tree (`tree`, at `prefix`) for the paths left out and the words in paths; each tree once at each
/// place.
async fn walk(
    objects: &mut Objects,
    rules: &Rules,
    commit: &str,
    tree: &str,
    prefix: &str,
    walked: &mut HashSet<(String, String)>,
    found: &mut Found,
) -> Result<(), String> {
    if !walked.insert((tree.to_owned(), prefix.to_owned())) {
        return Ok(());
    }
    for entry in objects.tree(tree).await? {
        let name = entry.named();
        let path = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
        let folder = entry.folder();
        let at =
            |kind, what: String| Finding { kind, path: Some(path.clone()), line: None, commit: Some(commit.to_owned()), what };
        if rules.exclude.entry(&path, folder) || (prefix.is_empty() && [INTERNAL_FILE, EXEMPT_FILE].contains(&name.as_str())) {
            found.add(at(FindingKind::Excluded, "A path that is left out.".into()));
            continue;
        }
        let lower = name.to_lowercase();
        for word in rules.words.iter().filter(|w| holds_word(&lower, w) && !rules.exempt.lets_at(&path, folder, w)) {
            found.add(at(FindingKind::Word, format!("The word “{word}” in its name.")));
        }
        if folder {
            Box::pin(walk(objects, rules, commit, &entry.id, &path, walked, found)).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use polybius_protocol::mirror::AddressRewrite;

    #[test]
    fn a_text_is_searched_line_by_line() {
        let rewriter = Rewriter::new(
            vec![AddressRewrite { from: "*@intranet.example".into(), to: "github".into(), party: None }],
            "x@users.noreply.invalid".into(),
            Default::default(),
        );
        let rules = Rules { words: vec!["garden".into()], rewriter, ..Rules::default() };
        let hosts = rules.rewriter.internal_hosts();
        let body = "fine\nTOKEN=ghp_abcdefghijklmnopqrstuvwxyz0123456789\nmail ada@intranet.example\nsee https://intranet.example:4444/\nthe Garden plan\ngardening\n";
        let (found, total) = text(&rules, &hosts, Some("a.txt"), None, body, true);
        let kinds: Vec<(FindingKind, Option<u32>)> = found.iter().map(|f| (f.kind, f.line)).collect();
        assert_eq!(
            kinds,
            [
                (FindingKind::Secret, Some(2)),
                (FindingKind::Address, Some(3)),
                (FindingKind::Address, Some(4)),
                (FindingKind::Word, Some(5))
            ]
        );
        assert_eq!(total, 4);
        // Never the secret itself.
        assert!(found.iter().all(|f| !f.what.contains("ghp_")));
        // Let through, a file is not searched for secrets (the rest still is).
        let (found, _) = text(&rules, &hosts, Some("a.txt"), None, body, false);
        assert!(found.iter().all(|f| f.kind != FindingKind::Secret));
        assert!(holds_word("a garden.", "garden") && !holds_word("gardens", "garden"));
    }
}
