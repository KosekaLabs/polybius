//! The published copy's history: each of the channel's commits on the branches published gets its twin, the same commit
//! without what is left out, its addresses rewritten. Twins are made in the published copy's own repository, oldest
//! first, each on its parents' twins, and remembered (`Twins`, a file in that repository): so each run makes only the
//! twins of the commits that are new, and what was published never changes.
//!
//! A twin is made the same way every time from the same commit, rules and keys (an ed25519 signature is the same every
//! time too): made again from nothing, a history is the same commit for commit.
//!
//! - Its tree is the commit's without the paths left out (the settings' patterns, the branch's `.internal`, and that
//!   file itself and `.mirror-exempt`); a folder left empty goes. Its text files have the settings' replacements made
//!   (a file is text unless it holds a NUL in its first 8,000 bytes, as git tells; a symbolic link is left as it is).
//! - Its author and committer keep their names and dates; their addresses are rewritten (see `rules::Rewriter`), and so
//!   are the addresses in its message, which then has the replacements made too.
//! - A commit that changed only what is left out has no twin of its own: its children go on its parent's twin (a merge
//!   too, once its parents' twins are one). A commit that was empty to begin with keeps its twin.
//! - A signature over the commit holds nothing over its twin: the twin is signed again with the key of the one who
//!   committed it (whose its committer's address was when it was committed), if Polybius keeps one for them (see
//!   `signing`), else it goes unsigned. A merged tag's signature goes. A commit nothing changes in is its own twin, its
//!   signature kept.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Stdio,
};

use polybius_protocol::Id;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout},
};

use super::rules::{Patterns, Replacer, Rewriter};
use crate::{
    repos::Git,
    work::signed::{Raw, person_in, when, with_signature},
};

/// git's empty tree, in a repository of SHA-1 ids and in one of SHA-256 ids.
const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
const EMPTY_TREE_SHA256: &str = "6ef19b41225c5369f1c104d45d8d85efa9b057b53b14b4b9b939dd74decc5321";

/// The file in the published copy's repository that remembers each commit's twin.
const TWINS_FILE: &str = "polybius-twins";

/// What each of the channel's commits became: its twin, or none (a root commit that held only what is left out).
pub type Twins = HashMap<String, Option<String>>;

/// The twins remembered in the published copy's repository `repo`.
pub fn remembered(repo: &Path) -> Twins {
    let text = std::fs::read_to_string(repo.join(TWINS_FILE)).unwrap_or_default();
    text.lines()
        .filter_map(|line| line.split_once(' '))
        .map(|(id, twin)| (id.to_owned(), (twin != "-").then(|| twin.to_owned())))
        .collect()
}

/// Remembers the twins in `repo` (whole, written aside then put in place).
pub fn remember(repo: &Path, twins: &Twins) -> std::io::Result<()> {
    let mut lines: Vec<String> = twins.iter().map(|(id, twin)| format!("{id} {}\n", twin.as_deref().unwrap_or("-"))).collect();
    lines.sort();
    let part = repo.join(format!("{TWINS_FILE}.part"));
    std::fs::write(&part, lines.concat())?;
    std::fs::rename(part, repo.join(TWINS_FILE))
}

/// A git process kept running, read and written in turn.
struct Running {
    _child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Running {
    /// Starts git on `repo` with `args`, its stderr let go.
    fn start(git: &Git, repo: &Path, args: &[&str]) -> Result<Running, String> {
        let mut command = git.command();
        command.arg("--git-dir").arg(repo).args(args).stdin(Stdio::piped()).stderr(Stdio::null());
        let mut child = command.spawn().map_err(|e| format!("git could not start: {e}"))?;
        let (Some(input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
            return Err("git could not be talked to".into());
        };
        Ok(Running { _child: child, input, output: BufReader::new(output) })
    }

    async fn send(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.input.write_all(bytes).await.map_err(|e| format!("git stopped: {e}"))?;
        self.input.flush().await.map_err(|e| format!("git stopped: {e}"))
    }

    async fn line(&mut self) -> Result<String, String> {
        let mut line = String::new();
        let read = self.output.read_line(&mut line).await.map_err(|e| format!("git stopped: {e}"))?;
        if read == 0 {
            return Err("git stopped before it answered".into());
        }
        Ok(line.trim_end_matches('\n').to_owned())
    }
}

/// `git cat-file --batch`: objects read one after the other.
pub struct Objects(Running);

impl Objects {
    pub fn start(git: &Git, repo: &Path) -> Result<Self, String> {
        Running::start(git, repo, &["cat-file", "--batch"]).map(Objects)
    }

    /// The object `id`: its kind and what it holds; none if the repository has no such object.
    pub async fn read(&mut self, id: &str) -> Result<Option<(String, Vec<u8>)>, String> {
        self.0.send(format!("{id}\n").as_bytes()).await?;
        let header = self.0.line().await?;
        let fields: Vec<&str> = header.split(' ').collect();
        match fields[..] {
            [_, "missing"] => Ok(None),
            [_, kind, size] => {
                let size: usize = size.parse().map_err(|_| "git cat-file said something unexpected".to_owned())?;
                let mut content = vec![0; size + 1];
                self.0.output.read_exact(&mut content).await.map_err(|e| format!("git stopped: {e}"))?;
                content.pop();
                Ok(Some((kind.to_owned(), content)))
            }
            _ => Err(format!("git cat-file said something unexpected: {header}")),
        }
    }

    /// The commit `id`, read.
    pub async fn commit(&mut self, id: &str) -> Result<Raw, String> {
        match self.read(id).await? {
            Some((kind, content)) if kind == "commit" => Raw::parse(&content),
            _ => Err(format!("the commit {id} is not there")),
        }
    }

    /// The entries of the tree `id`.
    pub async fn tree(&mut self, id: &str) -> Result<Vec<Entry>, String> {
        match self.read(id).await? {
            Some((kind, content)) if kind == "tree" => entries(&content, id.len() / 2),
            _ => Err(format!("the tree {id} is not there")),
        }
    }
}

/// One entry of a tree: its mode, its name (as git keeps it, bytes), and the object it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub mode: String,
    pub name: Vec<u8>,
    pub id: String,
}

impl Entry {
    /// Whether it is a folder (a tree).
    pub fn folder(&self) -> bool {
        self.mode == "40000" || self.mode == "040000"
    }

    /// Whether it is a file (a blob, not a submodule's commit).
    pub fn file(&self) -> bool {
        !self.folder() && self.mode != "160000"
    }

    /// Its name, as text.
    pub fn named(&self) -> String {
        String::from_utf8_lossy(&self.name).into_owned()
    }
}

/// The entries of a tree as git keeps it (`mode name\0id`, the id `width` bytes).
fn entries(content: &[u8], width: usize) -> Result<Vec<Entry>, String> {
    let unreadable = || "a tree could not be read".to_owned();
    let mut found = Vec::new();
    let mut rest = content;
    while !rest.is_empty() {
        let space = rest.iter().position(|b| *b == b' ').ok_or_else(unreadable)?;
        let nul = rest.iter().position(|b| *b == 0).ok_or_else(unreadable)?;
        if nul < space || rest.len() < nul + 1 + width {
            return Err(unreadable());
        }
        let mode = String::from_utf8(rest[..space].to_vec()).map_err(|_| unreadable())?;
        let name = rest[space + 1..nul].to_vec();
        let id: String = rest[nul + 1..nul + 1 + width].iter().map(|b| format!("{b:02x}")).collect();
        found.push(Entry { mode, name, id });
        rest = &rest[nul + 1 + width..];
    }
    Ok(found)
}

/// `git mktree --batch -z`: trees written one after the other.
struct TreeWriter(Running);

impl TreeWriter {
    fn start(git: &Git, repo: &Path) -> Result<Self, String> {
        Running::start(git, repo, &["mktree", "--batch", "-z"]).map(TreeWriter)
    }

    /// Writes a tree of `entries`; answers its id.
    async fn write(&mut self, entries: &[Entry]) -> Result<String, String> {
        let mut input = Vec::new();
        for entry in entries {
            let (mode, kind) = match entry.mode.as_str() {
                "40000" | "040000" => ("040000", "tree"),
                "160000" => ("160000", "commit"),
                mode => (mode, "blob"),
            };
            input.extend_from_slice(format!("{mode} {kind} {}\t", entry.id).as_bytes());
            input.extend_from_slice(&entry.name);
            input.push(0);
        }
        input.push(0);
        self.0.send(&input).await?;
        let id = self.0.line().await?;
        if crate::repos::is_object_id(&id) { Ok(id) } else { Err(format!("git mktree failed: {id}")) }
    }
}

/// Makes the twins of commits, in the published copy's repository.
pub struct Exporter<'a> {
    git: &'a Git,
    repo: PathBuf,
    objects: Objects,
    trees: TreeWriter,
    exclude: &'a Patterns,
    rewriter: &'a Rewriter,
    replacer: &'a Replacer,
    /// What each file became once the replacements were made, by its blob's id (itself if nothing changed).
    replaced: HashMap<String, String>,
    /// Whose keys sign the twins of signed commits: each key by the address of the one who committed (lowercase).
    signers: &'a HashMap<Id, PathBuf>,
    /// What each tree became, by its id, where it is, and the rules it was filtered by (none: left empty).
    filtered: HashMap<(String, String, String), Option<String>>,
    /// The patterns of each `.internal` read, by its blob's id.
    internal: HashMap<String, Patterns>,
    /// Each commit's tree, by the commit's id (the channel's and the twins').
    trees_of: HashMap<String, String>,
    empty_tree: &'static str,
    pub twins: Twins,
}

impl<'a> Exporter<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        git: &'a Git,
        repo: &Path,
        exclude: &'a Patterns,
        rewriter: &'a Rewriter,
        replacer: &'a Replacer,
        signers: &'a HashMap<Id, PathBuf>,
        twins: Twins,
        sha256: bool,
    ) -> Result<Self, String> {
        Ok(Exporter {
            git,
            repo: repo.to_path_buf(),
            objects: Objects::start(git, repo)?,
            trees: TreeWriter::start(git, repo)?,
            exclude,
            rewriter,
            replacer,
            replaced: HashMap::new(),
            signers,
            filtered: HashMap::new(),
            internal: HashMap::new(),
            trees_of: HashMap::new(),
            empty_tree: if sha256 { EMPTY_TREE_SHA256 } else { EMPTY_TREE },
            twins,
        })
    }

    /// The tree of the commit `id`.
    async fn tree_of(&mut self, id: &str) -> Result<String, String> {
        if let Some(tree) = self.trees_of.get(id) {
            return Ok(tree.clone());
        }
        let tree = self.objects.commit(id).await?.field("tree").ok_or("a commit has no tree")?;
        self.trees_of.insert(id.to_owned(), tree.clone());
        Ok(tree)
    }

    /// What is left out of a commit whose tree is `tree`: the settings' patterns and those of its `.internal`, with
    /// a key naming them (the `.internal`'s id, if it has one).
    async fn rules_for(&mut self, tree: &str) -> Result<(Patterns, String), String> {
        let file = polybius_protocol::mirror::INTERNAL_FILE.as_bytes();
        let marked = self.objects.tree(tree).await?.into_iter().find(|e| e.name == file && e.file());
        let Some(marked) = marked else { return Ok((self.exclude.clone(), String::new())) };
        if !self.internal.contains_key(&marked.id) {
            let text = match self.objects.read(&marked.id).await? {
                Some((_, content)) => String::from_utf8_lossy(&content).into_owned(),
                None => String::new(),
            };
            self.internal.insert(marked.id.clone(), Patterns::from_file(&text));
        }
        let more = &self.internal[&marked.id];
        Ok((self.exclude.with(more), marked.id))
    }

    /// The file `id` (a blob) with the replacements made: its id, itself if nothing changed (or it is binary).
    async fn replace_in(&mut self, id: &str) -> Result<String, String> {
        if let Some(done) = self.replaced.get(id) {
            return Ok(done.clone());
        }
        let content = match self.objects.read(id).await? {
            Some((kind, content)) if kind == "blob" => content,
            _ => return Err(format!("the file {id} is not there")),
        };
        let binary = content.iter().take(8000).any(|b| *b == 0);
        let made = match if binary { None } else { self.replacer.apply(&content) } {
            None => id.to_owned(),
            Some(changed) => {
                let made = self
                    .git
                    .run(&self.repo, &["hash-object", "-t", "blob", "-w", "--stdin"], Some(changed), 1024)
                    .await
                    .map_err(|e| e.to_string())?;
                let new = made.text().trim().to_owned();
                if !made.ok || !crate::repos::is_object_id(&new) {
                    return Err(format!("git hash-object failed: {}", made.stderr.trim()));
                }
                new
            }
        };
        self.replaced.insert(id.to_owned(), made.clone());
        Ok(made)
    }

    /// The tree `tree` (at `prefix`, from the top) without what `rules` leave out, its files' texts replaced: its id
    /// (itself, if nothing changed), or none if nothing is left in it.
    async fn filter(&mut self, tree: &str, prefix: &str, rules: &Patterns, key: &str) -> Result<Option<String>, String> {
        let memo = (tree.to_owned(), prefix.to_owned(), key.to_owned());
        if let Some(done) = self.filtered.get(&memo) {
            return Ok(done.clone());
        }
        let mut kept = Vec::new();
        let mut changed = false;
        for entry in self.objects.tree(tree).await? {
            let name = entry.named();
            let path = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
            let folder = entry.folder();
            let control = [polybius_protocol::mirror::INTERNAL_FILE, polybius_protocol::mirror::EXEMPT_FILE];
            if (prefix.is_empty() && control.contains(&name.as_str())) || rules.entry(&path, folder) {
                changed = true;
                continue;
            }
            if folder {
                match Box::pin(self.filter(&entry.id, &path, rules, key)).await? {
                    Some(id) if id == entry.id => kept.push(entry),
                    Some(id) => {
                        changed = true;
                        kept.push(Entry { id, ..entry });
                    }
                    None => changed = true,
                }
            } else if !self.replacer.is_empty() && entry.file() && entry.mode != "120000" {
                let id = self.replace_in(&entry.id).await?;
                changed |= id != entry.id;
                kept.push(Entry { id, ..entry });
            } else {
                kept.push(entry);
            }
        }
        let made = match (changed, kept.is_empty()) {
            (false, _) => Some(tree.to_owned()),
            (true, true) => None,
            (true, false) => Some(self.trees.write(&kept).await?),
        };
        self.filtered.insert(memo, made.clone());
        Ok(made)
    }

    /// Makes the twin of the commit `id` (its parents' twins made first).
    pub async fn export(&mut self, id: &str) -> Result<(), String> {
        let raw = self.objects.commit(id).await?;
        let tree = raw.field("tree").ok_or("a commit has no tree")?;
        self.trees_of.insert(id.to_owned(), tree.clone());
        let parents: Vec<String> =
            raw.fields.iter().filter(|(k, _)| k == "parent").map(|(_, v)| String::from_utf8_lossy(v).into_owned()).collect();
        let (rules, key) = self.rules_for(&tree).await?;
        let filtered = self.filter(&tree, "", &rules, &key).await?.unwrap_or_else(|| self.empty_tree.to_owned());
        let mut twin_parents: Vec<String> = Vec::new();
        for parent in &parents {
            match self.twins.get(parent) {
                Some(Some(twin)) if !twin_parents.contains(twin) => twin_parents.push(twin.clone()),
                Some(_) => {}
                None => return Err(format!("the commit {parent} has no twin yet, though a child of it does")),
            }
        }
        // Only what is left out changed: no twin of its own (unless it was empty to begin with).
        let was_empty = parents.len() <= 1
            && tree
                == match parents.first() {
                    Some(parent) => self.tree_of(parent).await?,
                    None => self.empty_tree.to_owned(),
                };
        if twin_parents.len() <= 1 && !was_empty {
            let parent_tree = match twin_parents.first() {
                Some(twin) => self.tree_of(&twin.clone()).await?,
                None => self.empty_tree.to_owned(),
            };
            if filtered == parent_tree {
                self.twins.insert(id.to_owned(), twin_parents.first().cloned());
                return Ok(());
            }
        }
        let author = raw.field("author").unwrap_or_default();
        let committer = raw.field("committer").unwrap_or_default();
        let (new_author, new_committer) = (self.rewriter.person(&author), self.rewriter.person(&committer));
        // (Its message's addresses as they were when it was written, whose key signs it as when it was committed; a
        // line with no time, which git never writes, as at the epoch, so each export of it is the same.)
        let written = when(&author).unwrap_or_default();
        let committed = when(&committer).unwrap_or_default();
        let message = match std::str::from_utf8(&raw.message) {
            Ok(text) => self.rewriter.text(text, written).into_bytes(),
            Err(_) => raw.message.clone(),
        };
        let message = self.replacer.apply(&message).unwrap_or(message);
        let signed = raw.fields.iter().any(|(k, _)| k == "gpgsig" || k == "gpgsig-sha256");
        let merged_tag = raw.fields.iter().any(|(k, _)| k == "mergetag");
        if filtered == tree
            && twin_parents == parents
            && new_author == author
            && new_committer == committer
            && message == raw.message
            && !merged_tag
        {
            self.twins.insert(id.to_owned(), Some(id.to_owned()));
            return Ok(());
        }
        let payload = twin_of(&raw, &filtered, &twin_parents, &new_author, &new_committer, &message);
        let key = person_in(&committer)
            .and_then(|(_, address, _)| self.rewriter.party(address, committed))
            .and_then(|party| self.signers.get(&party));
        let object = match key {
            Some(key) if signed => with_signature(&payload, &crate::signing::sign(key, &payload).await?, id.len() == 64),
            _ => payload,
        };
        let made = self
            .git
            .run(&self.repo, &["hash-object", "-t", "commit", "-w", "--stdin"], Some(object), 1024)
            .await
            .map_err(|e| e.to_string())?;
        let twin = made.text().trim().to_owned();
        if !made.ok || !crate::repos::is_object_id(&twin) {
            return Err(format!("git hash-object failed: {}", made.stderr.trim()));
        }
        self.trees_of.insert(twin.clone(), filtered);
        self.twins.insert(id.to_owned(), Some(twin));
        Ok(())
    }
}

/// A twin, as git keeps a commit: the commit's header with its tree, parents, author and committer replaced, no
/// signature and no merged tag, then `message`.
fn twin_of(raw: &Raw, tree: &str, parents: &[String], author: &str, committer: &str, message: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut parents_written = false;
    let write_parents = |out: &mut Vec<u8>, written: &mut bool| {
        if !*written {
            for parent in parents {
                out.extend_from_slice(format!("parent {parent}\n").as_bytes());
            }
            *written = true;
        }
    };
    for (key, value) in &raw.fields {
        let value: &[u8] = match key.as_str() {
            "gpgsig" | "gpgsig-sha256" | "mergetag" => continue,
            "parent" => {
                write_parents(&mut out, &mut parents_written);
                continue;
            }
            "tree" => tree.as_bytes(),
            "author" => {
                write_parents(&mut out, &mut parents_written);
                author.as_bytes()
            }
            "committer" => committer.as_bytes(),
            _ => value,
        };
        out.extend_from_slice(key.as_bytes());
        out.push(b' ');
        for (i, line) in value.split(|b| *b == b'\n').enumerate() {
            if i > 0 {
                out.extend_from_slice(b"\n ");
            }
            out.extend_from_slice(line);
        }
        out.push(b'\n');
    }
    out.push(b'\n');
    out.extend_from_slice(message);
    out
}

/// The commits reachable from `tips`, each after its parents: their ids, each with its parents'.
pub async fn in_order(git: &Git, repo: &Path, tips: &[String]) -> Result<Vec<(String, Vec<String>)>, String> {
    let input: String = tips.iter().map(|t| format!("{t}\n")).collect();
    let ran = git
        .run(repo, &["rev-list", "--stdin", "--topo-order", "--reverse", "--parents"], Some(input.into_bytes()), 256 << 20)
        .await
        .map_err(|e| e.to_string())?;
    if !ran.ok || ran.truncated {
        return Err(format!("git rev-list failed: {}", ran.stderr.trim()));
    }
    Ok(ran
        .text()
        .lines()
        .filter_map(|line| {
            let mut ids = line.split_whitespace().map(str::to_owned);
            Some((ids.next()?, ids.collect()))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tree_is_read_as_git_keeps_it() {
        let mut content = b"100644 a.txt\0".to_vec();
        content.extend([0x11; 20]);
        content.extend(b"40000 dir\0");
        content.extend([0xab; 20]);
        let read = entries(&content, 20).unwrap();
        assert_eq!(read.len(), 2);
        assert_eq!(
            (read[0].mode.as_str(), read[0].named(), read[0].id.as_str()),
            ("100644", "a.txt".into(), "11".repeat(20).as_str())
        );
        assert!(read[1].folder() && !read[1].file() && read[1].id == "ab".repeat(20));
        assert!(entries(b"100644 broken", 20).is_err());
    }

    #[test]
    fn a_twin_keeps_the_header_but_what_changes() {
        let sig = "-----BEGIN SSH SIGNATURE-----\nabc\n-----END SSH SIGNATURE-----".replace('\n', "\n ");
        let bytes = format!(
            "tree {t}\nparent {p}\nparent {q}\nauthor Ada <ada@host.example> 1700000000 +0100\ncommitter Ada \
             <ada@host.example> 1700000001 +0000\nencoding UTF-8\nmergetag object x\n type commit\ngpgsig {sig}\n\nfeat: one\n",
            t = "1".repeat(40),
            p = "2".repeat(40),
            q = "3".repeat(40),
        );
        let raw = Raw::parse(bytes.as_bytes()).unwrap();
        let twin = twin_of(&raw, &"9".repeat(40), &["8".repeat(40)], "Ada <a@x> 1 +0100", "Ada <a@x> 2 +0000", b"feat: one!\n");
        assert_eq!(
            String::from_utf8(twin).unwrap(),
            format!(
                "tree {}\nparent {}\nauthor Ada <a@x> 1 +0100\ncommitter Ada <a@x> 2 +0000\nencoding UTF-8\n\nfeat: one!\n",
                "9".repeat(40),
                "8".repeat(40)
            )
        );
        // A root (or a commit whose parents all went) has none.
        let root = twin_of(&raw, "t", &[], "A", "C", b"m");
        assert_eq!(String::from_utf8(root).unwrap(), "tree t\nauthor A\ncommitter C\nencoding UTF-8\n\nm");
    }
}
