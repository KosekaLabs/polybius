//! A rollback's data (see `deploy::roll_back`): the version before comes back with the data as the update's backup
//! holds it, so a migration may change or drop anything. Every update backs the records up at its restart, once the
//! calls and the agents are done and nothing is written (see `deploy::restart_with`), and `update.json` names that
//! backup; a rollback puts back from it the records: the installation's
//! accounts and every workspace's database (the agents' memory is in it), the attachments, the pictures, the
//! workspaces' instructions and their history (the layout's record stays the running installation's, which names its
//! roots as they are now). What people and agents make stays as it is:
//! the channels' repositories, their data folders and the agents' homes, which no migration touches and which
//! programs outliving the restart write in (the agents' sessions, a channel's jobs); and so do Polybius's keys and its
//! environment file. The folders of the workspaces, channels and agents made since the update (the backup lists those
//! there were: see `backups::Folders`) go aside whole, as the ids the databases give out come again.
//!
//! What was written since the update is never lost: at the restart, the agents done and the databases held (nothing is
//! written from then on), the rollback first sets the records as they are aside in a backup of their own, kept out of
//! the rotation, and counts what goes (messages, tasks, channels, files, accounts made since); then it copies what
//! differs from the update's backup beside the data (`.rolling-back-{moment}/` in the data folder) and swaps it in by
//! renames, what it replaces going to `.rolled-back-{moment}/` there, every rename recorded, so a failure (or a restart
//! into the version before that fails) puts everything back as it was. Once the version before serves (`tidy`, at every
//! start: a version brought back without it leaves it to the next one that has it), what
//! that folder holds of the records goes, the backup set aside holding it; only the folders made since the update stay
//! there, held nowhere else (the folder goes too when there are none). A version just installed that does not start
//! is rolled back with its data the same way (see `deploy::recover`), nothing having been written meanwhile.

use std::path::{Path, PathBuf};

use polybius_protocol::words::{Words, counted, words};

use crate::{
    AppState,
    backups::{self, Folders},
};

/// The data folder's mirror in a backup.
const DATA: &str = "polybius";

/// A rollback's data, from the update's backup at `backup`, made at `made_at`, listing the folders there were then;
/// and where what is written since goes aside (`set_aside_in`, the backups' folder, else the database copies'), with
/// how many of the backups there are kept.
#[derive(Clone, Debug)]
pub struct Plan {
    pub backup: PathBuf,
    pub made_at: i64,
    folders: Folders,
    pub set_aside_in: PathBuf,
    pub keep: usize,
}

impl Plan {
    /// The update's backup at `backup`, if a rollback can put it back: a backup of Polybius's, holding the accounts and
    /// listing its folders. Else why not.
    pub fn of(backup: &Path, set_aside_in: PathBuf, keep: usize) -> Result<Plan, String> {
        let Some((made_at, _)) = backups::about_of(backup) else {
            return Err(format!("{} is not there, or is no backup of Polybius", backup.display()));
        };
        if !backup.join(DATA).join(crate::accounts::FILE).is_file() {
            return Err(format!("{} holds no accounts", backup.display()));
        }
        let listed = std::fs::read(backup.join(backups::FOLDERS)).ok().and_then(|b| serde_json::from_slice(&b).ok());
        let Some(folders) = listed else {
            return Err(format!("{} does not list its folders ({})", backup.display(), backups::FOLDERS));
        };
        Ok(Plan { backup: backup.to_owned(), made_at, folders, set_aside_in, keep })
    }

    /// The moment the data goes back to, as people read it (`2026-12-01 00:02 UTC`).
    pub fn moment(&self) -> String {
        moment(self.made_at)
    }
}

/// A moment as people read it, to the minute (`2026-12-01 00:02 UTC`).
pub fn moment(at: i64) -> String {
    let at = crate::db::utc(at);
    format!("{} UTC", at.get(..16).unwrap_or(&at))
}

/// What a rollback does with a part of the data folder (by its path in it).
#[derive(Clone, Debug, PartialEq, Eq)]
enum Act {
    /// The backup's copy goes in its place (what is there goes aside).
    Replace(PathBuf),
    /// What is there goes aside, the backup having none.
    Aside(PathBuf),
    /// A folder made since the update (a workspace's, a channel's, an agent's) goes aside whole: what it holds (a
    /// repository, a data folder, a home) is in no backup of the records.
    MadeSince(PathBuf),
}

impl Act {
    fn path(&self) -> &Path {
        match self {
            Act::Replace(rel) | Act::Aside(rel) | Act::MadeSince(rel) => rel,
        }
    }
}

/// Whether two files are the same, as a backup tells (their size and time).
fn same(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    a.is_file() && b.is_file() && a.len() == b.len() && a.modified().ok().is_some() && a.modified().ok() == b.modified().ok()
}

/// What `acts` does with the file `rel`: the backup's in its place if it has one, else what is there aside.
fn file(backup: &Path, data: &Path, rel: PathBuf, acts: &mut Vec<Act>) {
    if backup.join(&rel).is_file() {
        acts.push(Act::Replace(rel));
    } else if std::fs::symlink_metadata(data.join(&rel)).is_ok() {
        acts.push(Act::Aside(rel));
    }
}

/// What `acts` does with the folder `rel` to make it as the backup holds it, file by file: what differs comes from the
/// backup, what the backup lacks goes aside, the rest stays (the attachments never change in place: only those added
/// or removed since move).
fn folder(backup: &Path, data: &Path, rel: &Path, acts: &mut Vec<Act>) -> std::io::Result<()> {
    let (from, live) = (backup.join(rel), data.join(rel));
    let live_kind = std::fs::symlink_metadata(&live).ok();
    if !std::fs::symlink_metadata(&from).is_ok_and(|m| m.is_dir()) {
        if live_kind.is_some() {
            acts.push(Act::Aside(rel.to_owned()));
        }
        return Ok(());
    }
    let live_is_dir = live_kind.as_ref().is_some_and(std::fs::Metadata::is_dir);
    if live_kind.is_some() && !live_is_dir {
        acts.push(Act::Aside(rel.to_owned()));
    }
    for entry in std::fs::read_dir(&from)?.flatten() {
        let rel = rel.join(entry.file_name());
        let kind = std::fs::symlink_metadata(entry.path())?;
        if kind.is_dir() {
            folder(backup, data, &rel, acts)?;
        } else if kind.is_file() {
            let unchanged = live_is_dir && std::fs::symlink_metadata(data.join(&rel)).is_ok_and(|m| same(&m, &kind));
            if !unchanged {
                acts.push(Act::Replace(rel));
            }
        }
    }
    if live_is_dir {
        for entry in std::fs::read_dir(&live)?.flatten() {
            let rel = rel.join(entry.file_name());
            if std::fs::symlink_metadata(backup.join(&rel)).is_err() {
                acts.push(Act::Aside(rel));
            }
        }
    }
    Ok(())
}

/// The path of a database's log (`-wal`) or index (`-shm`), beside it.
fn with_end(path: &Path, end: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(end);
    PathBuf::from(name)
}

/// What the rollback does in the data folder `data`, the update's backup's mirror of it being `backup`: the records put
/// back, and the folders made since set aside.
fn acts(backup: &Path, data: &Path, folders: &Folders) -> std::io::Result<Vec<Act>> {
    let mut acts = Vec::new();
    let database = |rel: PathBuf, acts: &mut Vec<Act>| {
        file(backup, data, with_end(&rel, "-wal"), acts);
        file(backup, data, with_end(&rel, "-shm"), acts);
        file(backup, data, rel, acts);
    };
    database(PathBuf::from(crate::accounts::FILE), &mut acts);
    // (The layout's record stays the running installation's: the backup's may name roots that are no longer there.)
    folder(backup, data, Path::new("avatars"), &mut acts)?;
    let workspaces = Path::new("workspaces");
    for (workspace, made) in &folders.of {
        let root = workspaces.join(workspace);
        database(root.join("workspace.db"), &mut acts);
        file(backup, data, root.join(crate::work::INSTRUCTIONS), &mut acts);
        for part in ["files", "avatars", "instructions-history"] {
            folder(backup, data, &root.join(part), &mut acts)?;
        }
        // The channels and agents made since, whole.
        for (kind, then) in [(crate::channel_data::CHANNELS, &made.channels), ("agents", &made.agents)] {
            for name in backups::folders_in(&data.join(&root).join(kind)) {
                if !then.contains(&name) {
                    acts.push(Act::MadeSince(root.join(kind).join(name)));
                }
            }
        }
    }
    // The workspaces made since, whole.
    for name in backups::folders_in(&data.join(workspaces)) {
        if !folders.workspaces.contains(&name) {
            acts.push(Act::MadeSince(workspaces.join(name)));
        }
    }
    Ok(acts)
}

/// A rollback's data in place: every rename it made (from, to), to undo them; where what it replaced went; and the
/// folder it copied the backup into, gone once it is done.
#[derive(Debug)]
pub struct Done {
    renamed: Vec<(PathBuf, PathBuf)>,
    pub aside: PathBuf,
    staging: PathBuf,
    /// How many parts it put back, and how many it set aside without putting anything back.
    pub replaced: usize,
    pub set_aside: usize,
    /// The folders made since the update it set aside whole, by their path in the data folder: in no backup.
    pub made_since: Vec<PathBuf>,
}

impl Done {
    /// Puts everything back as it was before the rollback (a restart into the version before that failed).
    pub fn undo(&self) {
        let mut whole = true;
        for (from, to) in self.renamed.iter().rev() {
            if let Some(parent) = from.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Err(e) = std::fs::rename(to, from) {
                whole = false;
                tracing::error!("The rollback could not put {} back: {e}", from.display());
            }
        }
        let _ = std::fs::remove_dir_all(&self.staging);
        if whole {
            let _ = std::fs::remove_dir_all(&self.aside);
        }
    }
}

/// Makes a folder only the server's user reads (it holds the databases' copies), and its parents.
fn private_folder(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(path)
}

/// Puts the update's backup (`plan`) back in place of the data folder `data`'s records, as the top says: copied beside
/// it first, then swapped in by renames, what it replaces set aside (`moment` names both folders). If anything fails,
/// the data is as it was. Nothing may be using the records meanwhile: the server holds them, or has not opened them.
pub fn put_back(data: &Path, plan: &Plan, moment: &str) -> Result<Done, String> {
    let backup = plan.backup.join(DATA);
    let acts = acts(&backup, data, &plan.folders).map_err(|e| format!("the backup could not be read ({e})"))?;
    let staging = data.join(format!(".rolling-back-{moment}"));
    let aside = data.join(format!(".rolled-back-{moment}"));
    // The backup's copies, beside the data (renames never cross a disk), each with its time, as a backup keeps it.
    let staged = || -> std::io::Result<()> {
        private_folder(&staging)?;
        for act in &acts {
            if let Act::Replace(rel) = act {
                let (from, to) = (backup.join(rel), staging.join(rel));
                if let Some(parent) = to.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::copy(&from, &to)?;
                let modified = std::fs::metadata(&from)?.modified()?;
                std::fs::File::options().write(true).open(&to)?.set_modified(modified)?;
            }
        }
        Ok(())
    };
    if let Err(e) = staged() {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(format!("the backup could not be copied beside the data ({e}); nothing changed"));
    }
    let mut done = Done { renamed: Vec::new(), aside, staging, replaced: 0, set_aside: 0, made_since: Vec::new() };
    let swapped = (|| -> std::io::Result<()> {
        private_folder(&done.aside)?;
        let mut rename = |from: PathBuf, to: PathBuf| -> std::io::Result<()> {
            if let Some(parent) = to.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::rename(&from, &to)?;
            done.renamed.push((from, to));
            Ok(())
        };
        for act in &acts {
            let rel = act.path();
            let live = data.join(rel);
            if std::fs::symlink_metadata(&live).is_ok() {
                rename(live.clone(), done.aside.join(rel))?;
            }
            if let Act::Replace(_) = act {
                rename(done.staging.join(rel), live)?;
            }
        }
        Ok(())
    })();
    if let Err(e) = swapped {
        done.undo();
        return Err(format!("the backup could not be put in place ({e}); the data is as it was"));
    }
    done.replaced = acts.iter().filter(|a| matches!(a, Act::Replace(_))).count();
    done.set_aside = acts.len() - done.replaced;
    done.made_since =
        acts.iter().filter_map(|a| if let Act::MadeSince(rel) = a { Some(rel.clone()) } else { None }).collect();
    let _ = std::fs::remove_dir_all(&done.staging);
    Ok(done)
}

/// The file in a rollback's `.rolled-back-{moment}/` that says where the records it holds are kept too, and which of
/// its folders are held nowhere else (see `tidy`).
const ASIDE: &str = "rolled-back.json";

/// What `ASIDE` says.
#[derive(serde::Serialize, serde::Deserialize)]
struct Aside {
    /// The backup the rollback set what was written since aside in: it holds the records the folder holds.
    set_aside: PathBuf,
    /// The folders made since the update, set aside whole, by their path in the folder: in no backup.
    made_since: Vec<PathBuf>,
}

/// Notes in a rollback's folder of what it replaced (`done`) where the records it holds are kept too (`set_aside`), for
/// `tidy` once the version before serves.
fn note_aside(done: &Done, set_aside: &Path) {
    let aside = Aside { set_aside: set_aside.to_owned(), made_since: done.made_since.clone() };
    let written = serde_json::to_vec(&aside).map_err(std::io::Error::other).and_then(|b| std::fs::write(done.aside.join(ASIDE), b));
    if let Err(e) = written {
        tracing::warn!("A rollback's folder {} could not note what it holds: it stays whole ({e})", done.aside.display());
    }
}

/// Removes from `dir` (at `rel` in a rollback's folder) everything but the paths `keep` and what leads to them.
fn prune(dir: &Path, rel: &Path, keep: &[PathBuf]) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)?.flatten() {
        let inner = rel.join(entry.file_name());
        if keep.contains(&inner) {
            continue;
        }
        let kind = std::fs::symlink_metadata(entry.path())?;
        if kind.is_dir() && keep.iter().any(|k| k.starts_with(&inner)) {
            prune(&entry.path(), &inner, keep)?;
        } else if kind.is_dir() {
            std::fs::remove_dir_all(entry.path())?;
        } else {
            std::fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

/// What a rollback's folder became once the version before served (see `tidy`).
#[derive(Debug, PartialEq, Eq)]
pub struct Tidied {
    /// The folder, `.rolled-back-{moment}/` in the data folder.
    pub folder: PathBuf,
    /// The backup set aside that holds the records it held.
    pub set_aside: PathBuf,
    /// The folders made since the update still in it (none: it is gone).
    pub kept: Vec<PathBuf>,
}

impl Tidied {
    /// In words, for the update's log and the workspaces' logs.
    pub fn said(&self) -> String {
        let records = format!(
            "The rollback's copy of the records it replaced is removed from {} (the backup set aside, {}, holds them)",
            self.folder.display(),
            self.set_aside.display()
        );
        if self.kept.is_empty() {
            return format!("{records}, and the folder with it.");
        }
        let kept: Vec<String> = self.kept.iter().map(|k| k.display().to_string()).collect();
        format!("{records}; the folders made since the update stay in it, held nowhere else: {}.", kept.join(", "))
    }
}

/// Once the version a rollback brought back serves, the rollback has succeeded: what its folders in the data folder
/// `data` (`.rolled-back-{moment}/`) hold of the records goes, the backup set aside holding it, and a folder with
/// nothing made since the update goes whole. A folder that says nothing of itself (a rollback by an earlier version, or
/// a version just installed that did not start, see `deploy::recover`), or whose backup set aside is gone, stays as it
/// is. Answers what became of each.
pub fn tidy(data: &Path) -> Vec<Tidied> {
    let mut tidied = Vec::new();
    for entry in std::fs::read_dir(data).into_iter().flatten().flatten() {
        let folder = entry.path();
        if !entry.file_name().to_string_lossy().starts_with(".rolled-back-") || !folder.is_dir() {
            continue;
        }
        let noted: Option<Aside> = std::fs::read(folder.join(ASIDE)).ok().and_then(|b| serde_json::from_slice(&b).ok());
        let Some(noted) = noted.filter(|n| backups::about_of(&n.set_aside).is_some()) else { continue };
        let pruned = if noted.made_since.is_empty() {
            std::fs::remove_dir_all(&folder)
        } else {
            prune(&folder, Path::new(""), &noted.made_since)
        };
        match pruned {
            Ok(()) => tidied.push(Tidied { folder, set_aside: noted.set_aside, kept: noted.made_since }),
            Err(e) => tracing::warn!("A rollback's folder {} could not be tidied: {e}", folder.display()),
        }
    }
    tidied
}

/// How many workspaces' instructions (`AGENTS.md`) a rollback of `plan` puts back as they were at the update, in the
/// data folder `data`: those changed since (a change approved since is undone with the rest of the records).
pub fn instructions_back(plan: &Plan, data: &Path) -> usize {
    plan.folders
        .of
        .keys()
        .filter(|workspace| {
            let rel = Path::new("workspaces").join(workspace).join(crate::work::INSTRUCTIONS);
            std::fs::read(plan.backup.join(DATA).join(&rel)).ok() != std::fs::read(data.join(&rel)).ok()
        })
        .count()
}

/// What a rollback takes away: what was made or changed since the update's backup.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub messages: i64,
    pub edited: i64,
    pub tasks: i64,
    pub channels: i64,
    pub files: i64,
    pub accounts: i64,
    /// The workspaces whose instructions go back as they were (see `instructions_back`).
    pub instructions: usize,
}

/// A count of `sql` with `?1` the moment since (0 if it cannot be counted: said in the log).
async fn count(conn: &turso::Connection, sql: &str, since: i64) -> i64 {
    let counted = async {
        let mut rows = conn.query(sql, [since]).await?;
        match rows.next().await? {
            Some(row) => row.get::<i64>(0),
            None => Ok(0),
        }
    };
    match counted.await {
        Ok(n) => n,
        Err(e) => {
            tracing::warn!("What a rollback takes away could not be counted ({sql}): {e}");
            0
        }
    }
}

impl Counts {
    /// What a workspace's database (`conn`) has had since `since`.
    async fn of_workspace(conn: &turso::Connection, since: i64) -> Counts {
        Counts {
            messages: count(conn, "SELECT COUNT(*) FROM messages WHERE created_at > ?1", since).await,
            edited: count(conn, "SELECT COUNT(*) FROM messages WHERE created_at <= ?1 AND edited_at > ?1", since).await,
            tasks: count(conn, "SELECT COUNT(*) FROM tasks WHERE created_at > ?1 OR updated_at > ?1", since).await,
            channels: count(conn, "SELECT COUNT(*) FROM channels WHERE created_at > ?1 AND kind <> 'direct'", since).await,
            files: count(conn, "SELECT COUNT(*) FROM attachments WHERE created_at > ?1", since).await,
            accounts: 0,
            instructions: 0,
        }
    }

    fn add(&mut self, other: Counts) {
        self.messages += other.messages;
        self.edited += other.edited;
        self.tasks += other.tasks;
        self.channels += other.channels;
        self.files += other.files;
        self.accounts += other.accounts;
        self.instructions += other.instructions;
    }

    /// What every workspace of the installation, and its accounts, have had since `since`: each database taken in
    /// turn (or as `held` holds them, at the restart).
    pub async fn since(state: &AppState, since: i64, held: Option<&backups::Held<'_>>) -> Counts {
        let mut all = Counts::default();
        match held {
            Some(held) => {
                for (_, conn) in &held.workspaces {
                    all.add(Counts::of_workspace(conn, since).await);
                }
                all.accounts = count(held.accounts, "SELECT COUNT(*) FROM users WHERE created_at > ?1", since).await;
            }
            None => {
                for workspace in state.install().all() {
                    let conn = workspace.db.conn().await;
                    all.add(Counts::of_workspace(&conn, since).await);
                }
                let conn = state.accounts.conn().await;
                all.accounts = count(&conn, "SELECT COUNT(*) FROM users WHERE created_at > ?1", since).await;
            }
        }
        all
    }

    /// In words: "12 new messages, 2 messages edited, 3 tasks added or changed, 0 channels, 1 file and 0 accounts".
    pub fn said(&self) -> Words {
        words("{messages}, {edited}, {tasks}, {channels}, {files} and {accounts}")
            .with("messages", counted(self.messages, "{n} new message", "{n} new messages"))
            .with("edited", counted(self.edited, "{n} message edited", "{n} messages edited"))
            .with("tasks", counted(self.tasks, "{n} task added or changed", "{n} tasks added or changed"))
            .with("channels", counted(self.channels, "{n} new channel", "{n} new channels"))
            .with("files", counted(self.files, "{n} new file", "{n} new files"))
            .with("accounts", counted(self.accounts, "{n} new account", "{n} new accounts"))
    }

    /// That the workspaces' instructions go back as they were, when they changed since the update: a sentence of its
    /// own, since a change to them was approved by people.
    pub fn instructions_said(&self) -> Option<Words> {
        (self.instructions > 0).then(|| {
            counted(
                self.instructions,
                "The workspace's instructions go back as they were before the update: what was approved since is undone.",
                "The instructions of {n} workspaces go back as they were before the update: what was approved since is undone.",
            )
        })
    }

    /// `instructions_said` in English after a space, or nothing.
    pub fn instructions_after(&self) -> String {
        self.instructions_said().map(|said| format!(" {}", said.english())).unwrap_or_default()
    }
}

/// A rollback's data at its restart, in place: what it did (to undo, should the restart fail), and the backup it set
/// what was written since aside in.
pub struct Rolled {
    pub done: Done,
    pub set_aside: PathBuf,
}

impl Rolled {
    /// Puts the data back as it was (the restart into the version before failed): the backup set aside goes too.
    pub fn undo(&self) {
        self.done.undo();
        let _ = std::fs::remove_dir_all(&self.set_aside);
    }
}

/// At the rollback's restart, the agents done and every database held (`held`, with the backups' turn): sets the
/// records as they are aside in a backup of their own, counts what goes, and puts the update's backup (`plan`) back.
/// `note` hears what it does, for the update's log. If anything fails, the data is as it was.
pub async fn at_restart(
    state: &AppState,
    plan: &Plan,
    held: &backups::Held<'_>,
    note: impl Fn(&str),
) -> Result<Rolled, String> {
    let made = backups::Made {
        scope: backups::Scope::Records,
        kept: Some(backups::Kept::SetAside),
        held: Some(held),
        keep: plan.keep,
    };
    let kept = backups::make_as(state, &plan.set_aside_in, &made)
        .await
        .map_err(|e| format!("what was written since could not be set aside ({})", e.words().english()))?;
    let set_aside = plan.set_aside_in.join(&kept.name);
    let mut counts = Counts::since(state, plan.made_at, Some(held)).await;
    counts.instructions = instructions_back(plan, state.layout.data());
    note(&format!(
        "Set aside what was written since {} in {}: {}.{}",
        plan.moment(),
        set_aside.display(),
        counts.said().english(),
        counts.instructions_after()
    ));
    let (data, owned, moment) = (state.layout.data().to_owned(), plan.clone(), backups::stamp(crate::db::now()));
    let done = tokio::task::spawn_blocking(move || put_back(&data, &owned, &moment))
        .await
        .unwrap_or_else(|_| Err("the data could not be put back (it stopped)".into()));
    match done {
        Ok(done) => {
            note_aside(&done, &set_aside);
            let said = format!(
                "The data is back as it was at {} (the update's backup, {}): what was written since ({}) is set aside \
                 in {}.{} Polybius restarts into the version before.",
                plan.moment(),
                plan.backup.display(),
                counts.said().english(),
                set_aside.display(),
                counts.instructions_after()
            );
            for workspace in state.install().all() {
                let entry = crate::logbook::Entry::new(crate::logbook::kind::SERVER, "Polybius", said.clone());
                crate::logbook::write_workspace(&workspace, entry).await;
            }
            note(&format!(
                "Put back the data as the update's backup ({}) holds it: {} parts put back, {} set aside, what they \
                 replaced in {} (its copy of the records removed once the version before serves).",
                plan.backup.display(),
                done.replaced,
                done.set_aside,
                done.aside.display()
            ));
            Ok(Rolled { done, set_aside })
        }
        Err(problem) => {
            let _ = tokio::fs::remove_dir_all(&set_aside).await;
            Err(problem)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn only_what_differs_moves_and_a_failure_undoes_it_all() {
        let root = std::env::temp_dir().join(format!("polybius-rollback-acts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (data, backup) = (root.join("data"), root.join("backup"));
        let mirror = backup.join(DATA);
        let ws = Path::new("workspaces/atlas");
        // The backup: the accounts, a workspace's database and two attachments.
        write(&mirror.join("accounts.db"), "accounts then");
        write(&mirror.join(ws).join("workspace.db"), "db then");
        write(&mirror.join(ws).join("files/1"), "one");
        write(&mirror.join(ws).join("files/2"), "two");
        write(&backup.join("backup.json"), r#"{"made_at": 5, "version": "0", "size": 0, "scope": "records"}"#);
        let folders = Folders {
            workspaces: vec!["atlas".into()],
            of: [(
                "atlas".to_owned(),
                backups::WorkspaceFolders { channels: vec!["old".into()], agents: vec!["claude".into()] },
            )]
            .into(),
        };
        write(&backup.join(backups::FOLDERS), &serde_json::to_string(&folders).unwrap());
        // The data now: the databases changed, an attachment added, one removed (2), one as it was (1), a channel, an
        // agent and a workspace made since, and what stays (a repository, the keys).
        write(&data.join("accounts.db"), "accounts now");
        write(&data.join("accounts.db-shm"), "index");
        write(&data.join(ws).join("workspace.db"), "db now");
        write(&data.join(ws).join("workspace.db-wal"), "log now");
        std::fs::create_dir_all(data.join(ws).join("files")).unwrap();
        std::fs::copy(mirror.join(ws).join("files/1"), data.join(ws).join("files/1")).unwrap();
        let then = std::fs::metadata(mirror.join(ws).join("files/1")).unwrap().modified().unwrap();
        std::fs::File::options().write(true).open(data.join(ws).join("files/1")).unwrap().set_modified(then).unwrap();
        write(&data.join(ws).join("files/3"), "three");
        write(&data.join(ws).join("channels/old/repository.git/HEAD"), "kept");
        write(&data.join(ws).join("channels/new/repository.git/HEAD"), "made since");
        write(&data.join(ws).join("agents/claude/home/notes"), "kept");
        write(&data.join(ws).join("agents/aria/home/notes"), "made since");
        write(&data.join("workspaces/later/workspace.db"), "made since");
        let plan = Plan::of(&backup, root.join("aside"), 14).unwrap();
        assert_eq!(plan.made_at, 5);
        let found = acts(&mirror, &data, &plan.folders).unwrap();
        let rel = |p: &str| PathBuf::from(p);
        for expected in [
            Act::Replace(rel("accounts.db")),
            Act::Aside(rel("accounts.db-shm")),
            Act::Replace(rel("workspaces/atlas/workspace.db")),
            Act::Aside(rel("workspaces/atlas/workspace.db-wal")),
            Act::Replace(rel("workspaces/atlas/files/2")),
            Act::Aside(rel("workspaces/atlas/files/3")),
            Act::MadeSince(rel("workspaces/atlas/channels/new")),
            Act::MadeSince(rel("workspaces/atlas/agents/aria")),
            Act::MadeSince(rel("workspaces/later")),
        ] {
            assert!(found.contains(&expected), "{expected:?} in {found:?}");
        }
        assert!(!found.iter().any(|a| a.path().ends_with("files/1")), "{found:?}");
        let before = |p: &str| std::fs::read_to_string(data.join(p)).ok();
        // The workspace's instructions changed since (a change approved since): they go back too, and are said apart.
        assert_eq!(instructions_back(&plan, &data), 0);
        write(&mirror.join(ws).join("AGENTS.md"), "# Rules then");
        write(&data.join(ws).join("AGENTS.md"), "# Rules now");
        assert_eq!(instructions_back(&plan, &data), 1);
        // Put back: as the backup holds it, what stays stays, and what it replaced is aside.
        let done = put_back(&data, &plan, "test").unwrap();
        assert_eq!(before("workspaces/atlas/AGENTS.md").as_deref(), Some("# Rules then"));
        assert_eq!(before("accounts.db").as_deref(), Some("accounts then"));
        assert_eq!(before("workspaces/atlas/workspace.db").as_deref(), Some("db then"));
        assert_eq!(before("workspaces/atlas/workspace.db-wal"), None);
        assert_eq!(before("workspaces/atlas/files/2").as_deref(), Some("two"));
        assert_eq!(before("workspaces/atlas/files/3"), None);
        assert_eq!(before("workspaces/atlas/channels/old/repository.git/HEAD").as_deref(), Some("kept"));
        assert_eq!(before("workspaces/atlas/channels/new/repository.git/HEAD"), None);
        assert_eq!(before("workspaces/atlas/agents/claude/home/notes").as_deref(), Some("kept"));
        assert!(!data.join("workspaces/later").exists());
        let aside = |p: &str| std::fs::read_to_string(done.aside.join(p)).unwrap();
        assert_eq!(aside("accounts.db"), "accounts now");
        assert_eq!(aside("workspaces/atlas/workspace.db-wal"), "log now");
        assert_eq!(aside("workspaces/atlas/files/3"), "three");
        assert_eq!(aside("workspaces/atlas/channels/new/repository.git/HEAD"), "made since");
        assert_eq!(aside("workspaces/later/workspace.db"), "made since");
        assert_eq!(done.made_since.len(), 3, "{:?}", done.made_since);
        // (Its instructions as they were then: nothing more to say of them.)
        assert_eq!(instructions_back(&plan, &data), 0);
        assert!(!data.join(".rolling-back-test").exists());
        // Undone (the restart failed): everything as it was.
        done.undo();
        assert_eq!(before("accounts.db").as_deref(), Some("accounts now"));
        assert_eq!(before("accounts.db-shm").as_deref(), Some("index"));
        assert_eq!(before("workspaces/atlas/workspace.db").as_deref(), Some("db now"));
        assert_eq!(before("workspaces/atlas/files/3").as_deref(), Some("three"));
        assert_eq!(before("workspaces/atlas/files/2"), None);
        assert_eq!(before("workspaces/atlas/channels/new/repository.git/HEAD").as_deref(), Some("made since"));
        assert_eq!(before("workspaces/later/workspace.db").as_deref(), Some("made since"));
        assert!(!done.aside.exists());
        // A backup that lists no folders is not one a rollback can put back.
        std::fs::remove_file(backup.join(backups::FOLDERS)).unwrap();
        assert!(Plan::of(&backup, root.join("aside"), 14).unwrap_err().contains("does not list its folders"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn once_the_version_before_serves_only_what_no_backup_holds_stays_aside() {
        let root = std::env::temp_dir().join(format!("polybius-rollback-tidy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (data, set_aside) = (root.join("data"), root.join("backups/2026-12-01-000200"));
        write(&set_aside.join("backup.json"), r#"{"made_at": 5, "version": "0", "size": 0, "scope": "records"}"#);
        // A rollback that set a channel made since aside, beside the records it replaced.
        let one = data.join(".rolled-back-2026-12-01-000300");
        write(&one.join("accounts.db"), "accounts now");
        write(&one.join("workspaces/atlas/workspace.db"), "db now");
        write(&one.join("workspaces/atlas/files/3"), "three");
        write(&one.join("workspaces/atlas/channels/new/repository.git/HEAD"), "made since");
        let mut done = Done {
            renamed: Vec::new(),
            aside: one.clone(),
            staging: root.join("none"),
            replaced: 0,
            set_aside: 0,
            made_since: vec![PathBuf::from("workspaces/atlas/channels/new")],
        };
        note_aside(&done, &set_aside);
        // Another with nothing made since; one of an earlier version, which says nothing of itself; and one whose
        // backup set aside is gone.
        let two = data.join(".rolled-back-2026-12-01-000400");
        write(&two.join("accounts.db"), "accounts now");
        done.aside = two.clone();
        done.made_since = Vec::new();
        note_aside(&done, &set_aside);
        let earlier = data.join(".rolled-back-2026-11-01-000000");
        write(&earlier.join("accounts.db"), "accounts then");
        let orphan = data.join(".rolled-back-2026-11-02-000000");
        write(&orphan.join("accounts.db"), "accounts then");
        done.aside = orphan.clone();
        note_aside(&done, &root.join("backups/gone"));
        let mut tidied = tidy(&data);
        tidied.sort_by(|a, b| a.folder.cmp(&b.folder));
        assert_eq!(tidied.len(), 2, "{tidied:?}");
        // The records go (the backup set aside holds them); the channel made since stays, held nowhere else.
        assert_eq!(tidied[0].kept, [PathBuf::from("workspaces/atlas/channels/new")]);
        assert!(std::fs::read_to_string(one.join("workspaces/atlas/channels/new/repository.git/HEAD")).is_ok());
        for gone in ["accounts.db", "workspaces/atlas/workspace.db", "workspaces/atlas/files", ASIDE] {
            assert!(!one.join(gone).exists(), "{gone}");
        }
        assert!(tidied[0].said().contains("the folders made since the update stay in it"), "{}", tidied[0].said());
        // With nothing made since, the folder goes whole.
        assert!(!two.exists());
        assert!(tidied[1].said().ends_with("and the folder with it."), "{}", tidied[1].said());
        // The others stay as they are.
        assert!(earlier.join("accounts.db").is_file() && orphan.join("accounts.db").is_file());
        // Done again, nothing more happens.
        assert!(tidy(&data).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn what_goes_is_said_with_its_counts() {
        let mut counts = Counts { messages: 12, edited: 1, tasks: 3, channels: 0, files: 2, accounts: 1, instructions: 0 };
        assert_eq!(
            counts.said().english(),
            "12 new messages, 1 message edited, 3 tasks added or changed, 0 new channels, 2 new files and 1 new account"
        );
        // The workspace's instructions said apart, only when they go back.
        assert_eq!(counts.instructions_said(), None);
        assert_eq!(counts.instructions_after(), "");
        counts.instructions = 1;
        assert_eq!(
            counts.instructions_after(),
            " The workspace's instructions go back as they were before the update: what was approved since is undone."
        );
        assert_eq!(moment(1_794_452_461_000), "2026-11-12 03:01 UTC");
    }
}
