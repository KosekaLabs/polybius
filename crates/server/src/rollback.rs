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
//! renames, what it replaces going to `.rolled-back-{moment}/` there, every rename journaled on the disk before the
//! first is made. A failure (or a restart into the version before that fails) puts everything back as it was, the
//! backup set aside going with it, since it then holds nothing the data does not; if anything cannot be put back,
//! nothing writes any more and Polybius stops (see `deploy::halt`). A start finishes a rollback stopped in the middle,
//! or undoes it, before anything opens a database, as the program then in place needs, or refuses to start, saying why
//! (see `recover`); the command line does the same before it opens or replaces the data. A folder made again in the
//! place of one set aside whole (a job of a channel made since, still writing in it) goes aside beside it rather than
//! stand in the way. The channels and workspaces deleted since come back with their records alone, which the rollback
//! says (see `Plan::gone`). Once the version before serves (`tidy`, at every start: a version brought back without it
//! leaves it to the next one that has it), what that folder holds of the records goes, the backup set aside holding
//! it; only the folders made since the update stay there, held nowhere else (the folder goes too when there are none).
//! A version just installed that does not start is rolled back with its data the same way (see `deploy::recover`),
//! nothing having been written meanwhile.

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
/// how many of the backups there are kept; and, for its journal, the program the data is for now (`before`) and the
/// one it is for once put back (`after`), when known (see `between`).
#[derive(Clone, Debug)]
pub struct Plan {
    pub backup: PathBuf,
    pub made_at: i64,
    folders: Folders,
    pub set_aside_in: PathBuf,
    pub keep: usize,
    before: Option<Identity>,
    after: Option<Identity>,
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
        Ok(Plan { backup: backup.to_owned(), made_at, folders, set_aside_in, keep, before: None, after: None })
    }

    /// The plan, its data swapped in while the program in place is `before` and for the program `after` (see
    /// `recover`).
    pub fn between(self, before: Option<Identity>, after: Option<Identity>) -> Plan {
        Plan { before, after, ..self }
    }

    /// What was deleted since the update, in the data folder `data`, which the rollback brings back with its records
    /// alone: the backup holds the records, never the repositories, data folders and homes.
    pub fn gone(&self, data: &Path) -> Gone {
        let workspaces = Path::new("workspaces");
        let mut gone = Gone::default();
        for workspace in &self.folders.workspaces {
            if !data.join(workspaces).join(workspace).is_dir() {
                gone.workspaces.push(workspace.clone());
            }
        }
        for (workspace, then) in &self.folders.of {
            let channels = data.join(workspaces).join(workspace).join(crate::channel_data::CHANNELS);
            if gone.workspaces.contains(workspace) {
                continue;
            }
            for channel in &then.channels {
                if !channels.join(channel).is_dir() {
                    gone.channels.push(workspaces.join(workspace).join(crate::channel_data::CHANNELS).join(channel));
                }
            }
        }
        gone
    }

    /// The moment the data goes back to, as people read it (`2026-12-01 00:02 UTC`).
    pub fn moment(&self) -> String {
        moment(self.made_at)
    }
}

/// What was deleted since an update (see `Plan::gone`): the workspaces, by their folders' names, and the channels, by
/// their folders' paths in the data folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Gone {
    pub workspaces: Vec<String>,
    pub channels: Vec<PathBuf>,
}

impl Gone {
    /// In words, if anything was deleted: that it comes back with its records alone.
    pub fn said(&self) -> Option<String> {
        let mut said = Vec::new();
        if !self.channels.is_empty() {
            let channels: Vec<String> = self.channels.iter().map(|c| c.display().to_string()).collect();
            said.push(format!(
                "The channels deleted since the update come back without their repository and data folder, which no \
                 backup of the records holds (a whole backup made before they were deleted may): {}.",
                channels.join(", ")
            ));
        }
        if !self.workspaces.is_empty() {
            said.push(format!(
                "The workspaces deleted since the update come back with their records alone, without their channels' \
                 repositories and data folders nor their agents' homes: {}.",
                self.workspaces.join(", ")
            ));
        }
        (!said.is_empty()).then(|| said.join(" "))
    }

    /// `said` after a space, or nothing.
    pub fn after(&self) -> String {
        self.said().map(|said| format!(" {said}")).unwrap_or_default()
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

/// The identity of a file, as the system knows it (its device, inode, size and time): a rename (a version exchanged
/// with the one before) keeps it, a copy (an update's new build) or a write does not. A rollback's journal names by it
/// the program the data before is for and the one the data put back is for, so a start after a stop in the middle of
/// it knows which data the program in place needs; and each copy it puts in place, so it knows whether anything wrote
/// in the data since.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Identity {
    dev: u64,
    ino: u64,
    len: u64,
    modified: i64,
    modified_ns: i64,
}

impl Identity {
    /// The file at `path` (never through a link), if it is there.
    pub fn of(path: &Path) -> Option<Identity> {
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::symlink_metadata(path).ok()?;
        Some(Identity { dev: m.dev(), ino: m.ino(), len: m.size(), modified: m.mtime(), modified_ns: m.mtime_nsec() })
    }
}

/// The journal of a rollback under way, in the data folder: written to the disk before its first rename, and gone once
/// the data and the program in place agree again (see `Done::settle`). A start that finds it (see `recover`) finishes
/// the rollback or undoes it, as the program in place needs, before anything opens a database.
const JOURNAL: &str = ".rollback-journal.json";

/// What a rollback does to a part of the data folder (`rel`): what is there goes aside (`aside`: there was something),
/// and the backup's copy comes in its place from the copies beside the data (`put`), that copy being `copy` once
/// written beside the data (in its place, it is that one only as long as nothing writes in it). A folder made since
/// the update goes aside `whole`: one made again in its place since (a job of a channel made since writing in it)
/// goes aside too, beside it (see `MADE_AGAIN`), rather than stand in the way.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Step {
    rel: PathBuf,
    aside: bool,
    put: bool,
    #[serde(default)]
    copy: Option<Identity>,
    #[serde(default)]
    whole: bool,
}

/// Where a step stands, as its paths tell: not begun, what was there gone aside only, or done; or, for a folder set
/// aside whole, done with a folder made again in its place since.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stands {
    NotBegun,
    Aside,
    Done,
    MadeAgain,
}

/// What ends the name of a folder made again in the place of one a rollback set aside whole, set aside beside it (with
/// the moment, in milliseconds): `workspaces/later.made-again-1764547200000`.
const MADE_AGAIN: &str = ".made-again-";

/// A rollback's journal (see `JOURNAL`): its folders (by their names in the data folder), its steps in order, the
/// folders its copies put in place make in the data (none there before: deepest first), the programs the data before
/// and after is for, and, for its folder's note, the backup it set what was written since aside in and the folders
/// made since it set aside whole.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Journal {
    staging: PathBuf,
    aside: PathBuf,
    steps: Vec<Step>,
    #[serde(default)]
    made: Vec<PathBuf>,
    before: Option<Identity>,
    after: Option<Identity>,
    set_aside: Option<PathBuf>,
    made_since: Vec<PathBuf>,
}

/// Whether anything is at `path` (a link included).
fn exists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// Writes a folder's entries to the disk: a rename or a new file in it lasts through a stop once it is.
pub(crate) fn sync_dir(path: &Path) -> std::io::Result<()> {
    std::fs::File::open(path)?.sync_all()
}

/// Renames `from` to `to`, making the folders it goes into.
fn rename_into(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    if tests::fails(to) {
        return Err(std::io::Error::other("a failure made for a test"));
    }
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::rename(from, to)
}

impl Journal {
    /// Writes it for good: beside its place first, to the disk, renamed over it, the data folder written too.
    fn write(&self, data: &Path) -> std::io::Result<()> {
        use std::io::Write;
        let path = data.join(JOURNAL);
        let part = with_end(&path, ".part");
        let mut file = std::fs::File::create(&part)?;
        file.write_all(&serde_json::to_vec(self).map_err(std::io::Error::other)?)?;
        file.sync_all()?;
        std::fs::rename(&part, &path)?;
        sync_dir(data)
    }

    /// The journal in the data folder, if a rollback left one; else why it cannot be read.
    fn read(data: &Path) -> Result<Option<Journal>, String> {
        let path = data.join(JOURNAL);
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(|e| format!("{} cannot be read ({e})", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{} cannot be read ({e})", path.display())),
        }
    }

    /// A step's paths: the live one, its place aside, and the backup's copy beside the data.
    fn paths(&self, data: &Path, step: &Step) -> (PathBuf, PathBuf, PathBuf) {
        (data.join(&step.rel), data.join(&self.aside).join(&step.rel), data.join(&self.staging).join(&step.rel))
    }

    /// Where `step` stands, or why it stands nowhere a rollback leaves it (something else changed its paths).
    fn stands(&self, data: &Path, step: &Step) -> Result<Stands, String> {
        let (live, away, staged) = self.paths(data, step);
        let (live, away, staged) = (exists(&live), exists(&away), exists(&staged));
        let stands = match (step.aside, step.put) {
            (true, true) => match (live, away, staged) {
                (true, false, true) => Some(Stands::NotBegun),
                (false, true, true) => Some(Stands::Aside),
                (true, true, false) => Some(Stands::Done),
                _ => None,
            },
            (false, true) => match (live, staged) {
                (false, true) => Some(Stands::NotBegun),
                (true, false) => Some(Stands::Done),
                _ => None,
            },
            (true, false) => match (live, away) {
                (true, false) => Some(Stands::NotBegun),
                (false, true) => Some(Stands::Done),
                (true, true) if step.whole => Some(Stands::MadeAgain),
                _ => None,
            },
            (false, false) => Some(Stands::Done),
        };
        stands.ok_or_else(|| {
            format!(
                "{} stands as no rollback leaves it (there: {}; aside: {}; the backup's copy: {})",
                step.rel.display(),
                yes(live),
                yes(away),
                yes(staged)
            )
        })
    }

    /// Where every step stands, if each stands where a rollback leaves it; else what does not.
    fn standing(&self, data: &Path) -> Result<Vec<Stands>, Vec<String>> {
        let (stands, wrong): (Vec<_>, Vec<_>) = self.steps.iter().map(|step| self.stands(data, step)).partition(Result::is_ok);
        if wrong.is_empty() {
            Ok(stands.into_iter().flatten().collect())
        } else {
            Err(wrong.into_iter().filter_map(Result::err).collect())
        }
    }

    /// Sets aside the folder made again in the place of `step`'s (one set aside whole), beside it in the rollback's
    /// folder (see `MADE_AGAIN`): answers its path there.
    fn made_again(&self, data: &Path, step: &Step) -> std::io::Result<PathBuf> {
        let name = step.rel.file_name().unwrap_or_default().to_string_lossy();
        let again = step.rel.with_file_name(format!("{name}{MADE_AGAIN}{}", crate::db::now()));
        rename_into(&data.join(&step.rel), &data.join(&self.aside).join(&again))?;
        Ok(again)
    }

    /// Takes `step` (standing as `stands`) to its end: what is there aside, the backup's copy in its place. Answers the
    /// path in the rollback's folder of a folder made again in its place, set aside too.
    fn forward(&self, data: &Path, step: &Step, stands: Stands) -> std::io::Result<Option<PathBuf>> {
        let (live, away, staged) = self.paths(data, step);
        if stands == Stands::MadeAgain {
            return self.made_again(data, step).map(Some);
        }
        if stands == Stands::NotBegun && step.aside {
            rename_into(&live, &away)?;
        }
        if stands != Stands::Done && step.put {
            rename_into(&staged, &live)?;
        }
        Ok(None)
    }

    /// Takes `step` (standing as `stands`) back to where it began: the backup's copy back beside the data, what was
    /// there back in its place (a folder made again there since set aside first, its path in the rollback's folder
    /// answered).
    fn backward(&self, data: &Path, step: &Step, stands: Stands) -> std::io::Result<Option<PathBuf>> {
        let (live, away, staged) = self.paths(data, step);
        let again = if stands == Stands::MadeAgain { Some(self.made_again(data, step)?) } else { None };
        if matches!(stands, Stands::Done | Stands::MadeAgain) && step.put {
            rename_into(&live, &staged)?;
        }
        if stands != Stands::NotBegun && step.aside {
            rename_into(&away, &live)?;
        }
        Ok(again)
    }

    /// The copies it put in place that were written in since (or removed), by their paths in the data folder: a
    /// program ran on the data put back.
    fn written_since(&self, data: &Path) -> Vec<PathBuf> {
        self.steps
            .iter()
            .filter(|step| step.put && step.copy.is_some())
            .filter(|step| {
                let (live, _, staged) = self.paths(data, step);
                !exists(&staged) && Identity::of(&live) != step.copy
            })
            .map(|step| step.rel.clone())
            .collect()
    }

    /// Whether every step was taken to its end: each copy gone from beside the data, each part set aside there. (What
    /// is in the data's places since is not looked at: a program that ran on the data may have made a database's log
    /// anew.)
    fn fully_forward(&self, data: &Path) -> bool {
        self.steps.iter().all(|step| {
            let (_, away, staged) = self.paths(data, step);
            (!step.put || !exists(&staged)) && (!step.aside || exists(&away))
        })
    }

    /// Takes every step forward (`forward`) or back: none if any stands where no rollback leaves it, or, back, if a
    /// copy it put in place was written in since (what does is said); else each in turn, what could not be done said.
    /// Answers the folders made again in the place of those set aside whole, set aside too, by their paths in the
    /// rollback's folder.
    fn take(&self, data: &Path, forward: bool) -> Result<Vec<PathBuf>, Vec<String>> {
        let standing = self.standing(data)?;
        if !forward {
            let written = self.written_since(data);
            if !written.is_empty() {
                return Err(written
                    .iter()
                    .map(|rel| format!("{} was written since the rollback put it in place", rel.display()))
                    .collect());
            }
        }
        let (mut left, mut again) = (Vec::new(), Vec::new());
        let mut steps: Vec<(&Step, Stands)> = self.steps.iter().zip(standing).collect();
        if !forward {
            steps.reverse();
        }
        for (step, stands) in steps {
            let done = if forward { self.forward(data, step, stands) } else { self.backward(data, step, stands) };
            match done {
                Ok(made) => again.extend(made),
                Err(e) => left.push(format!("{} ({e})", step.rel.display())),
            }
        }
        if let Err(e) = self.sync(data) {
            left.push(format!("the renames could not be written to the disk ({e})"));
        }
        if left.is_empty() { Ok(again) } else { Err(left) }
    }

    /// Writes to the disk every folder its steps change, up to the data folder: a rename lasts once they are.
    fn sync(&self, data: &Path) -> std::io::Result<()> {
        let mut folders = std::collections::BTreeSet::new();
        for step in &self.steps {
            let (live, away, staged) = self.paths(data, step);
            for path in [live, away, staged] {
                let mut folder = path.parent();
                while let Some(dir) = folder.filter(|d| d.starts_with(data)) {
                    if !folders.insert(dir.to_owned()) {
                        break;
                    }
                    folder = dir.parent();
                }
            }
        }
        for folder in folders.iter().filter(|f| exists(f)) {
            sync_dir(folder)?;
        }
        Ok(())
    }

    /// The rollback is over (the data and the program in place agree): the journal goes, then the copies beside the
    /// data (what is left of them).
    fn settle(&self, data: &Path) {
        if let Err(e) = std::fs::remove_file(data.join(JOURNAL)).and_then(|()| sync_dir(data)) {
            tracing::warn!("A rollback's journal could not be removed: {e}");
        }
        let _ = std::fs::remove_dir_all(data.join(&self.staging));
    }

    /// Takes every step back: the data as it was before the rollback, then the journal and the folders beside the data
    /// gone, with the folders its copies made in the data, left empty. If anything could not be put back, or a copy it
    /// put in place was written in since, all stays as it is (the journal too, for the next start), and what is said.
    /// Answers the folders made again in the place of those set aside whole, kept in the rollback's folder (it goes
    /// otherwise), held nowhere else.
    fn undo(&self, data: &Path) -> Result<Vec<PathBuf>, String> {
        // (The journal again first: a restart that failed had settled it, and a stop meanwhile ends the undo at the
        // next start. Renames work on a disk too full to write it: the undo goes on, and says so if it stops.)
        let journaled = self.write(data);
        // (Its folder no longer says it holds what a backup holds: never tidied, should anything stay in it.)
        let aside = data.join(&self.aside);
        let _ = std::fs::remove_file(aside.join(ASIDE));
        let again = self.take(data, false).map_err(|left| {
            let mut left = left.join("; ");
            if let Err(e) = &journaled {
                left.push_str(&format!(
                    "; and its journal could not be written again ({e}), so the next start does not know of it"
                ));
            }
            left
        })?;
        if let Err(e) = journaled {
            tracing::warn!("A rollback's journal could not be written again before its undo, which went through: {e}");
        }
        for folder in &self.made {
            let _ = std::fs::remove_dir(data.join(folder));
        }
        let cleared = if again.is_empty() { std::fs::remove_dir_all(&aside) } else { prune(&aside, Path::new(""), &again) };
        if let Err(e) = cleared {
            tracing::warn!("A rollback's folder {} could not be removed after its undo: {e}", aside.display());
        }
        self.settle(data);
        Ok(again)
    }

    /// The journal is out of date (`why`: a program ran on the data since the rollback put it back), so the data stays
    /// as it is, and the journal goes, its folder noted for `tidy` (the backup set aside holds its records), if every
    /// step was taken to its end; else why not, nothing moved.
    fn stale(&self, data: &Path, why: &str) -> Result<String, String> {
        let aside = data.join(&self.aside);
        if !self.fully_forward(data) {
            return Err(format!(
                "A rollback's journal is out of date ({why}), but the rollback did not put everything in place: the \
                 data is neither as it left it nor as it was before it. Nothing was opened; its journal, {}, says every \
                 rename.",
                data.join(JOURNAL).display()
            ));
        }
        if let Some(set_aside) = &self.set_aside {
            note_aside(&aside, set_aside, &self.made_since);
        }
        self.settle(data);
        Ok(format!(
            "A rollback's journal was out of date ({why}): the data stays as it is, and what the rollback replaced stays \
             in {}.",
            aside.display()
        ))
    }
}

/// In words, the folders made again in the place of folders a rollback set aside whole (`again`, by their paths in its
/// folder `aside`), set aside there too, if there are any.
pub fn made_again_said(aside: &Path, again: &[PathBuf]) -> Option<String> {
    (!again.is_empty()).then(|| {
        let again: Vec<String> = again.iter().map(|a| a.display().to_string()).collect();
        format!(
            "Folders made again since in the place of folders the rollback set aside whole are set aside too, in {}, \
             held nowhere else: {}.",
            aside.display(),
            again.join(", ")
        )
    })
}

/// "yes" or "no".
fn yes(there: bool) -> &'static str {
    if there { "yes" } else { "no" }
}

/// A rollback's data in place, the program in place not yet the version it is for: its journal (to undo it, or to
/// settle it once the version before is in place); where what it replaced went.
#[derive(Debug)]
pub struct Done {
    journal: Journal,
    data: PathBuf,
    pub aside: PathBuf,
    /// How many parts it put back, and how many it set aside without putting anything back.
    pub replaced: usize,
    pub set_aside: usize,
    /// The folders made since the update it set aside whole, by their path in the data folder: in no backup.
    pub made_since: Vec<PathBuf>,
}

impl Done {
    /// Puts everything back as it was before the rollback (a restart into the version before that failed): answers
    /// the folders made again since in the place of those it set aside whole, kept in its folder (see
    /// `made_again_said`). If anything could not be put back, says what: then nothing may write in the data (a database
    /// may be aside, where a start never looks), and the journal stays, for the next start to finish the undo (see
    /// `recover`).
    pub fn undo(&self) -> Result<Vec<PathBuf>, String> {
        self.journal.undo(&self.data)
    }

    /// Writes its journal to the disk again, once settled (see `settle`), before the version that began the rollback
    /// comes back in place (a restart that failed): a stop from then on ends at the next start as the program then in
    /// place needs. If it cannot be written, `undo` tries again and says so.
    pub fn journal_again(&self) {
        if let Err(e) = self.journal.write(&self.data) {
            tracing::warn!("A rollback's journal could not be written again: {e}");
        }
    }

    /// Whether `path` was in a folder made since the update, set aside whole (nothing may be written there now: it
    /// would make the folder anew, in the way of an undo).
    pub fn set_aside_whole(&self, path: &Path) -> bool {
        self.made_since.iter().any(|rel| path.starts_with(self.data.join(rel)))
    }

    /// The version before is in place, with its record, written to the disk: the rollback is done, and its journal
    /// goes (just before the process becomes that version). Never while either is not written to the disk: the next
    /// start then finishes the rollback, the version before in place.
    pub fn settle(&self) {
        self.journal.settle(&self.data);
    }
}

/// Why a rollback's data could not be put in place, and whether the data is as it was: if not (`half`), nothing may
/// write in it, and the next start finishes putting it back (see `recover`).
#[derive(Debug)]
pub struct Failed {
    pub problem: String,
    pub half: bool,
}

impl Failed {
    fn whole(problem: String) -> Failed {
        Failed { problem, half: false }
    }
}

/// Makes a folder only the server's user reads (it holds the databases' copies), and its parents.
fn private_folder(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(path)
}

/// Puts the update's backup (`plan`) back in place of the data folder `data`'s records, as the top says: copied beside
/// it first, then swapped in by renames journaled on the disk first, what it replaces set aside (`moment` names both
/// folders), the folder aside noting where what it holds is kept too (`set_aside`, if anywhere). If anything fails,
/// the data is as it was, or the failure says it is not. Nothing may be using the records meanwhile: the server holds
/// them, or has not opened them. The journal stays until the version the data is for is in place (`Done::settle`).
pub fn put_back(data: &Path, plan: &Plan, moment: &str, set_aside: Option<&Path>) -> Result<Done, Failed> {
    let backup = plan.backup.join(DATA);
    let acts =
        acts(&backup, data, &plan.folders).map_err(|e| Failed::whole(format!("the backup could not be read ({e})")))?;
    let (staging_name, aside_name) = (PathBuf::from(format!(".rolling-back-{moment}")), PathBuf::from(format!(".rolled-back-{moment}")));
    let (staging, aside) = (data.join(&staging_name), data.join(&aside_name));
    // The backup's copies, beside the data (renames never cross a disk), each with its time, as a backup keeps it, and
    // written to the disk.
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
                let copy = std::fs::File::options().write(true).open(&to)?;
                copy.set_modified(modified)?;
                copy.sync_all()?;
            }
        }
        Ok(())
    };
    if let Err(e) = staged() {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(Failed::whole(format!("the backup could not be copied beside the data ({e}); nothing changed")));
    }
    let made_since: Vec<PathBuf> =
        acts.iter().filter_map(|a| if let Act::MadeSince(rel) = a { Some(rel.clone()) } else { None }).collect();
    let steps: Vec<Step> = acts
        .iter()
        .map(|act| {
            let (rel, put) = (act.path().to_owned(), matches!(act, Act::Replace(_)));
            let copy = if put { Identity::of(&staging.join(&rel)) } else { None };
            Step { aside: exists(&data.join(&rel)), put, copy, whole: matches!(act, Act::MadeSince(_)), rel }
        })
        .collect();
    // The folders the copies put in place make in the data (an undo removes those it leaves empty), deepest first.
    let mut made = std::collections::BTreeSet::new();
    for step in steps.iter().filter(|s| s.put) {
        let mut folder = step.rel.parent();
        while let Some(dir) = folder.filter(|d| !d.as_os_str().is_empty() && !exists(&data.join(d))) {
            made.insert(dir.to_owned());
            folder = dir.parent();
        }
    }
    let mut made: Vec<PathBuf> = made.into_iter().collect();
    made.sort_by_key(|dir| std::cmp::Reverse(dir.components().count()));
    let journal = Journal {
        steps,
        made,
        staging: staging_name,
        aside: aside_name,
        before: plan.before,
        after: plan.after,
        set_aside: set_aside.map(Path::to_owned),
        made_since: made_since.clone(),
    };
    // (The copies' folders written to the disk before the journal that names them.)
    if let Err(e) = private_folder(&aside).and_then(|()| journal.sync(data)).and_then(|()| journal.write(data)) {
        let _ = std::fs::remove_file(data.join(JOURNAL));
        let _ = std::fs::remove_dir(&aside);
        let _ = std::fs::remove_dir_all(&staging);
        return Err(Failed::whole(format!("the rollback's journal could not be written ({e}); nothing changed")));
    }
    let swapped = (|| -> Result<(), String> {
        for step in &journal.steps {
            let stands = journal.stands(data, step)?;
            journal.forward(data, step, stands).map_err(|e| format!("{} ({e})", step.rel.display()))?;
        }
        journal.sync(data).map_err(|e| format!("the renames could not be written to the disk ({e})"))
    })();
    if let Err(problem) = swapped {
        return Err(match journal.undo(data) {
            Ok(_) => Failed::whole(format!("the backup could not be put in place ({problem}); the data is as it was")),
            Err(left) => Failed {
                problem: format!(
                    "the backup could not be put in place ({problem}), and what it changed could not all be put back: {left}"
                ),
                half: true,
            },
        });
    }
    if let Some(set_aside) = set_aside {
        note_aside(&aside, set_aside, &made_since);
    }
    let replaced = journal.steps.iter().filter(|s| s.put).count();
    Ok(Done {
        set_aside: journal.steps.len() - replaced,
        replaced,
        journal,
        data: data.to_owned(),
        aside,
        made_since,
    })
}

/// At the start, before anything opens a database (and before a command on the command line opens one, or a restore
/// replaces it): a rollback stopped in the middle (its journal still in the data folder `data`) is finished or undone,
/// as the program in place (`program`) needs, since the data follows the program: finished if it is the version the
/// rollback brings back, undone if it is the version it began from (or cannot be told). A journal another program ran
/// past is out of date: one naming neither program (a version that knew no journal, brought back by a rollback
/// stopped as it restarted, ran since), or one whose copies put in place were written in since (a version ran on the
/// data put back, then the one the rollback began from came back by a rename); it goes, the data staying as it is, if
/// the rollback had put everything in place, and the start is refused otherwise. An undo never runs over what was
/// written since: neither the copies beside the data nor the backup set aside go without that check. The copies of a
/// backup no journal names (a rollback stopped while it copied, before it changed anything) go too. Answers what it
/// did, if anything; else, if the data could not be made whole, why (the server then must not start, and nothing may
/// open the data).
pub fn recover(data: &Path, program: Option<&Path>) -> Result<Option<String>, String> {
    let said = match Journal::read(data)? {
        Some(journal) => Some(resume(&journal, data, program.and_then(Identity::of))?),
        None => None,
    };
    remove_copies(data);
    Ok(said)
}

/// Whether a rollback's journal is in the data folder `data`: a rollback stopped in the middle, which the next start
/// finishes or undoes (see `recover`).
pub fn journaled(data: &Path) -> bool {
    exists(&data.join(JOURNAL))
}

/// Removes the copies of a backup left beside the data folder `data` (`.rolling-back-{moment}/`).
fn remove_copies(data: &Path) {
    for entry in std::fs::read_dir(data).into_iter().flatten().flatten() {
        if entry.file_name().to_string_lossy().starts_with(".rolling-back-")
            && let Err(e) = std::fs::remove_dir_all(entry.path())
        {
            tracing::warn!("A rollback's copies left beside the data ({}) could not be removed: {e}", entry.path().display());
        }
    }
}

/// `recover` with a journal: what it did, or why the data could not be made whole.
fn resume(journal: &Journal, data: &Path, now: Option<Identity>) -> Result<String, String> {
    let aside = data.join(&journal.aside);
    let journal_path = data.join(JOURNAL);
    match now {
        Some(now) if Some(now) == journal.after => {
            let again = journal.take(data, true).map_err(|left| {
                format!(
                    "A rollback stopped in the middle could not be finished ({}): the program in place is the version \
                     it brings back, which cannot read the data as it is. Nothing was opened; its journal, {}, says \
                     every rename.",
                    left.join("; "),
                    journal_path.display()
                )
            })?;
            if let Some(set_aside) = &journal.set_aside {
                note_aside(&aside, set_aside, &[journal.made_since.clone(), again.clone()].concat());
            }
            journal.settle(data);
            Ok(format!(
                "A rollback stopped in the middle is finished: the data is as the update's backup holds it, what it \
                 replaced in {}.{}",
                aside.display(),
                made_again_said(&aside, &again).map(|said| format!(" {said}")).unwrap_or_default()
            ))
        }
        Some(now) if journal.before.is_some_and(|before| before != now) => journal.stale(
            data,
            "it names neither the version in place nor the one it began from: another version ran on the data since",
        ),
        _ => {
            let written = journal.written_since(data);
            if !written.is_empty() {
                let written: Vec<String> = written.iter().map(|w| w.display().to_string()).collect();
                return journal.stale(
                    data,
                    &format!("what it put in place was written in since ({}): a version ran on it", written.join(", ")),
                );
            }
            let again = journal.undo(data).map_err(|left| {
                format!(
                    "A rollback stopped in the middle could not be undone ({left}): the program in place is the version \
                     it began from, which must not open the data half put back. Nothing was opened; its journal, {}, \
                     says every rename.",
                    journal_path.display()
                )
            })?;
            if let Some(set_aside) = &journal.set_aside {
                let _ = std::fs::remove_dir_all(set_aside);
            }
            Ok(format!(
                "A rollback stopped in the middle is undone: the data is as it was before it.{}",
                made_again_said(&aside, &again).map(|said| format!(" {said}")).unwrap_or_default()
            ))
        }
    }
}

/// A rollback whose `put_back` stopped (it panicked): undone, if it had begun (its journal says what it did). Answers
/// how the data is.
fn abandoned(data: &Path) -> Failed {
    let problem = "the data could not be put back (it stopped)";
    match Journal::read(data) {
        Ok(None) => {
            remove_copies(data);
            Failed::whole(format!("{problem}; nothing changed"))
        }
        Ok(Some(journal)) => match journal.undo(data) {
            Ok(_) => Failed::whole(format!("{problem}; the data is as it was")),
            Err(left) => Failed { problem: format!("{problem}, and what it changed could not all be put back: {left}"), half: true },
        },
        Err(e) => Failed { problem: format!("{problem}, and {e}"), half: true },
    }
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

/// Notes in a rollback's folder (`folder`) where the records it holds are kept too (`set_aside`), and the folders made
/// since it holds (`made_since`), for `tidy` once the version before serves.
fn note_aside(folder: &Path, set_aside: &Path, made_since: &[PathBuf]) {
    let aside = Aside { set_aside: set_aside.to_owned(), made_since: made_since.to_vec() };
    let written = serde_json::to_vec(&aside).map_err(std::io::Error::other).and_then(|b| std::fs::write(folder.join(ASIDE), b));
    if let Err(e) = written {
        tracing::warn!("A rollback's folder {} could not note what it holds: it stays whole ({e})", folder.display());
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

/// A rollback's data at its restart, in place: what it did (to undo, should the restart fail; to settle once the version
/// before is in place), and the backup it set what was written since aside in.
pub struct Rolled {
    pub done: Done,
    pub set_aside: PathBuf,
}

impl Rolled {
    /// Puts the data back as it was (the restart into the version before failed): the backup set aside goes too, once
    /// everything is back. Answers the folders made again kept aside (see `Done::undo`). If anything could not be put
    /// back, says what, the backup set aside kept.
    pub fn undo(&self) -> Result<Vec<PathBuf>, String> {
        let again = self.done.undo()?;
        let _ = std::fs::remove_dir_all(&self.set_aside);
        Ok(again)
    }
}

/// At the rollback's restart, the agents done and every database held (`held`, with the backups' turn): sets the
/// records as they are aside in a backup of their own, counts what goes, and puts the update's backup (`plan`) back.
/// `note` hears what it does, for the update's log. If anything fails, the data is as it was, or the failure says it
/// is not (see `Failed`).
pub async fn at_restart(
    state: &AppState,
    plan: &Plan,
    held: &backups::Held<'_>,
    note: impl Fn(&str),
) -> Result<Rolled, Failed> {
    let made = backups::Made {
        scope: backups::Scope::Records,
        kept: Some(backups::Kept::SetAside),
        held: Some(held),
        keep: plan.keep,
    };
    let kept = backups::make_as(state, &plan.set_aside_in, &made).await.map_err(|e| {
        Failed::whole(format!("what was written since could not be set aside ({})", e.words().english()))
    })?;
    let set_aside = plan.set_aside_in.join(&kept.name);
    let mut counts = Counts::since(state, plan.made_at, Some(held)).await;
    counts.instructions = instructions_back(plan, state.layout.data());
    let gone = plan.gone(state.layout.data());
    note(&format!(
        "Set aside what was written since {} in {}: {}.{}",
        plan.moment(),
        set_aside.display(),
        counts.said().english(),
        counts.instructions_after()
    ));
    let (data, owned, moment, kept_in) =
        (state.layout.data().to_owned(), plan.clone(), backups::stamp(crate::db::now()), set_aside.clone());
    let done = match tokio::task::spawn_blocking(move || put_back(&data, &owned, &moment, Some(&kept_in))).await {
        Ok(done) => done,
        // (It stopped: what its journal says it did is undone.)
        Err(_) => {
            let data = state.layout.data().to_owned();
            Err(tokio::task::spawn_blocking(move || abandoned(&data)).await.unwrap_or_else(|_| Failed {
                problem: "the data could not be put back (it stopped), nor what it changed undone".into(),
                half: true,
            }))
        }
    };
    match done {
        Ok(done) => {
            let said = format!(
                "The data is back as it was at {} (the update's backup, {}): what was written since ({}) is set aside \
                 in {}.{}{} Polybius restarts into the version before.",
                plan.moment(),
                plan.backup.display(),
                counts.said().english(),
                set_aside.display(),
                counts.instructions_after(),
                gone.after()
            );
            // Only in the workspaces the data put back has: a workspace made since is aside whole, and nothing is
            // written where it was.
            for workspace in state.install().all() {
                if done.set_aside_whole(workspace.layout.root()) {
                    continue;
                }
                let entry = crate::logbook::Entry::new(crate::logbook::kind::SERVER, "Polybius", said.clone());
                crate::logbook::write_workspace(&workspace, entry).await;
            }
            note(&format!(
                "Put back the data as the update's backup ({}) holds it: {} parts put back, {} set aside, what they \
                 replaced in {} (its copy of the records removed once the version before serves).{}",
                plan.backup.display(),
                done.replaced,
                done.set_aside,
                done.aside.display(),
                gone.after()
            ));
            Ok(Rolled { done, set_aside })
        }
        Err(failed) => {
            // (Kept while the data is not as it was: it holds what was written since.)
            if !failed.half {
                let _ = tokio::fs::remove_dir_all(&set_aside).await;
            }
            Err(failed)
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The renames that fail, for a test: into `rel` in a folder of the data folder `data` whose name begins with the
    /// given one (`.rolling-back-`, `.rolled-back-`), or in the data folder itself (none given).
    pub(crate) static FAILING: std::sync::Mutex<Vec<(PathBuf, &'static str, PathBuf)>> = std::sync::Mutex::new(Vec::new());

    /// Whether a rename into `to` fails, for a test (see `FAILING`).
    pub(crate) fn fails(to: &Path) -> bool {
        FAILING.lock().unwrap().iter().any(|(data, folder, rel)| {
            let Ok(inner) = to.strip_prefix(data) else { return false };
            if folder.is_empty() {
                return inner == rel;
            }
            let mut parts = inner.components();
            parts.next().is_some_and(|first| first.as_os_str().to_string_lossy().starts_with(folder)) && parts.as_path() == rel
        })
    }

    /// Makes the renames into `rel` in a folder of `data` named as `folder` begins fail, for a test; or, `rel` none,
    /// every rename in `data` succeed again.
    pub(crate) fn fail(data: &Path, folder: &'static str, rel: Option<&str>) {
        let mut failing = FAILING.lock().unwrap();
        match rel {
            Some(rel) => failing.push((data.to_owned(), folder, PathBuf::from(rel))),
            None => failing.retain(|(d, _, _)| d != data),
        }
    }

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
        write(&mirror.join(ws).join("avatars/7.png"), "a picture removed since, with its folder");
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
        let done = put_back(&data, &plan, "test", None).unwrap();
        assert_eq!(before("workspaces/atlas/AGENTS.md").as_deref(), Some("# Rules then"));
        assert_eq!(before("accounts.db").as_deref(), Some("accounts then"));
        assert_eq!(before("workspaces/atlas/workspace.db").as_deref(), Some("db then"));
        assert_eq!(before("workspaces/atlas/workspace.db-wal"), None);
        assert_eq!(before("workspaces/atlas/files/2").as_deref(), Some("two"));
        assert_eq!(before("workspaces/atlas/files/3"), None);
        assert!(before("workspaces/atlas/avatars/7.png").is_some());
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
        // Journaled until the version before is in place.
        assert!(data.join(JOURNAL).is_file());
        // Undone (the restart failed): everything as it was, the journal and the copies gone.
        done.undo().unwrap();
        assert!(!data.join(JOURNAL).exists() && !data.join(".rolling-back-test").exists());
        assert_eq!(before("accounts.db").as_deref(), Some("accounts now"));
        assert_eq!(before("accounts.db-shm").as_deref(), Some("index"));
        assert_eq!(before("workspaces/atlas/workspace.db").as_deref(), Some("db now"));
        assert_eq!(before("workspaces/atlas/files/3").as_deref(), Some("three"));
        assert_eq!(before("workspaces/atlas/files/2"), None);
        assert!(!data.join(ws).join("avatars").exists(), "the folder its copy made goes, left empty");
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
        note_aside(&one, &set_aside, &[PathBuf::from("workspaces/atlas/channels/new")]);
        // Another with nothing made since; one of an earlier version, which says nothing of itself; and one whose
        // backup set aside is gone.
        let two = data.join(".rolled-back-2026-12-01-000400");
        write(&two.join("accounts.db"), "accounts now");
        note_aside(&two, &set_aside, &[]);
        let earlier = data.join(".rolled-back-2026-11-01-000000");
        write(&earlier.join("accounts.db"), "accounts then");
        let orphan = data.join(".rolled-back-2026-11-02-000000");
        write(&orphan.join("accounts.db"), "accounts then");
        note_aside(&orphan, &root.join("backups/gone"), &[]);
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

    /// A data folder and an update's backup of it: the accounts and a workspace's database changed since, an attachment
    /// added, and a workspace made since; a channel and a workspace deleted since (listed by the backup, gone now).
    fn fixture(root: &Path) -> (PathBuf, Plan) {
        let _ = std::fs::remove_dir_all(root);
        let (data, backup) = (root.join("data"), root.join("backup"));
        let mirror = backup.join(DATA);
        write(&mirror.join("accounts.db"), "accounts then");
        write(&mirror.join("workspaces/atlas/workspace.db"), "db then");
        write(&mirror.join("workspaces/gone/workspace.db"), "gone then");
        write(&backup.join("backup.json"), r#"{"made_at": 5, "version": "0", "size": 0, "scope": "records"}"#);
        let folders = Folders {
            workspaces: vec!["atlas".into(), "gone".into()],
            of: [
                ("atlas".to_owned(), backups::WorkspaceFolders { channels: vec!["kept".into(), "deleted".into()], agents: vec![] }),
                ("gone".to_owned(), backups::WorkspaceFolders { channels: vec!["any".into()], agents: vec![] }),
            ]
            .into(),
        };
        write(&backup.join(backups::FOLDERS), &serde_json::to_string(&folders).unwrap());
        write(&data.join("accounts.db"), "accounts now");
        write(&data.join("workspaces/atlas/workspace.db"), "db now");
        write(&data.join("workspaces/atlas/files/3"), "three");
        write(&data.join("workspaces/atlas/channels/kept/repository.git/HEAD"), "kept");
        write(&data.join("workspaces/later/workspace.db"), "made since");
        (data, Plan::of(&backup, root.join("aside"), 14).unwrap())
    }

    /// The data folder as it reads: the accounts, the workspace's database, the attachment added since, the workspace
    /// made since.
    fn reads(data: &Path) -> [Option<String>; 4] {
        ["accounts.db", "workspaces/atlas/workspace.db", "workspaces/atlas/files/3", "workspaces/later/workspace.db"]
            .map(|p| std::fs::read_to_string(data.join(p)).ok())
    }

    const NOW: [Option<&str>; 4] = [Some("accounts now"), Some("db now"), Some("three"), Some("made since")];
    const THEN: [Option<&str>; 4] = [Some("accounts then"), Some("db then"), None, None];

    fn as_read(of: [Option<&str>; 4]) -> [Option<String>; 4] {
        of.map(|o| o.map(str::to_owned))
    }

    /// Two programs: the version a rollback begins from, and the one it brings back.
    fn programs(root: &Path) -> (PathBuf, PathBuf, Plan) {
        let (new, old) = (root.join("polybius"), root.join("polybius.old"));
        write(&new, "new binary");
        write(&old, "old binary");
        let plan = Plan::of(&root.join("backup"), root.join("aside"), 14).unwrap().between(Identity::of(&new), Identity::of(&old));
        (new, old, plan)
    }

    /// A rollback stopped half way: its steps after the first `made` taken back, its journal left.
    fn stopped_half_way(data: &Path, plan: &Plan, set_aside: &Path, made: usize) -> Journal {
        let done = put_back(data, plan, "half", Some(set_aside)).unwrap();
        let journal = done.journal.clone();
        for step in journal.steps.iter().skip(made).rev() {
            let stands = journal.stands(data, step).unwrap();
            journal.backward(data, step, stands).unwrap();
        }
        // (A stop as it renamed: what was there aside, the backup's copy not yet in its place.)
        let step = journal.steps.iter().find(|s| s.aside && s.put).unwrap();
        let stands = journal.stands(data, step).unwrap();
        if stands == Stands::NotBegun {
            std::fs::rename(data.join(&step.rel), data.join(&journal.aside).join(&step.rel)).unwrap();
        }
        let _ = std::fs::remove_file(data.join(&journal.aside).join(ASIDE));
        journal
    }

    /// A set-aside backup, as `at_restart` makes one, at `root`.
    fn set_aside_in(root: &Path) -> PathBuf {
        let set_aside = root.join("backups/2026-12-01-000200");
        write(&set_aside.join("backup.json"), r#"{"made_at": 6, "version": "0", "size": 0, "scope": "records"}"#);
        set_aside
    }

    /// Everything anew at `root`: the data folder and its backup (see `fixture`), the two programs (see `programs`),
    /// and a set-aside backup.
    fn fresh(root: &Path) -> (PathBuf, PathBuf, PathBuf, Plan, PathBuf) {
        let (data, _) = fixture(root);
        let (new, old, plan) = programs(root);
        (data, new, old, plan, set_aside_in(root))
    }

    #[test]
    fn a_start_finishes_or_undoes_a_rollback_stopped_half_way_as_the_program_in_place_needs() {
        let root = std::env::temp_dir().join(format!("polybius-rollback-journal-{}", std::process::id()));
        let (data, new, old, plan, set_aside) = fresh(&root);
        assert_eq!(reads(&data), as_read(NOW));
        // Nothing to do without a journal; copies left by a rollback stopped as it copied go.
        write(&data.join(".rolling-back-2026-11-30-000000/accounts.db"), "a copy");
        assert_eq!(recover(&data, Some(new.as_path())), Ok(None));
        assert!(!data.join(".rolling-back-2026-11-30-000000").exists());

        // Stopped half way, the version it began from in place: undone, the backup set aside gone with it, and the
        // folder its copy of a deleted workspace's database made.
        let journal = stopped_half_way(&data, &plan, &set_aside, 4);
        assert!(data.join(JOURNAL).is_file() && data.join("workspaces/gone/workspace.db").is_file());
        assert_ne!(reads(&data), as_read(NOW));
        let said = recover(&data, Some(new.as_path())).unwrap().unwrap();
        assert!(said.contains("is undone"), "{said}");
        assert_eq!(reads(&data), as_read(NOW));
        for gone in [data.join(JOURNAL), data.join(&journal.staging), data.join(&journal.aside), set_aside.clone()] {
            assert!(!gone.exists(), "{}", gone.display());
        }
        assert!(!data.join("workspaces/gone").exists());

        // Stopped half way, the version it brings back in place: finished, its folder noted for `tidy`.
        let set_aside = set_aside_in(&root);
        let journal = stopped_half_way(&data, &plan, &set_aside, 2);
        let said = recover(&data, Some(old.as_path())).unwrap().unwrap();
        assert!(said.contains("is finished"), "{said}");
        assert_eq!(reads(&data), as_read(THEN));
        assert!(!data.join(JOURNAL).exists() && !data.join(&journal.staging).exists());
        let aside = data.join(&journal.aside);
        assert_eq!(std::fs::read_to_string(aside.join("accounts.db")).unwrap(), "accounts now");
        assert_eq!(std::fs::read_to_string(aside.join("workspaces/later/workspace.db")).unwrap(), "made since");
        assert!(aside.join(ASIDE).is_file());
        assert_eq!(tidy(&data).len(), 1);
        assert!(set_aside.join("backup.json").is_file());

        // Stopped in the middle of its first step (what was there aside, the backup's copy not yet in its place): the
        // version it brings back in place, finished.
        let (data, _, old, plan, set_aside) = fresh(&root);
        let journal = stopped_half_way(&data, &plan, &set_aside, 0);
        assert_eq!(journal.stands(&data, &journal.steps[0]), Ok(Stands::Aside));
        assert!(recover(&data, Some(old.as_path())).unwrap().unwrap().contains("is finished"));
        assert_eq!(reads(&data), as_read(THEN));

        // Something written in the way since: nothing moves, the start refused.
        let (data, new, _, plan, set_aside) = fresh(&root);
        put_back(&data, &plan, "in-the-way", Some(&set_aside)).unwrap();
        write(&data.join("workspaces/atlas/files/3"), "an attachment written since");
        let problem = recover(&data, Some(new.as_path())).unwrap_err();
        assert!(problem.contains("workspaces/atlas/files stands as no rollback leaves it"), "{problem}");
        assert!(data.join(JOURNAL).is_file());
        assert_eq!(reads(&data)[0].as_deref(), Some("accounts then"));
        assert!(set_aside.join("backup.json").is_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_folder_made_again_where_one_was_set_aside_whole_goes_aside_beside_it() {
        let root = std::env::temp_dir().join(format!("polybius-rollback-again-{}", std::process::id()));
        let (data, new, _, plan, set_aside) = fresh(&root);
        // Undone: the workspace made since comes back, the folder made again in its place kept aside, held nowhere
        // else, the rest of the rollback's folder gone.
        let done = put_back(&data, &plan, "again", Some(&set_aside)).unwrap();
        write(&data.join("workspaces/later/logs/2026-12-01.md"), "a log written since");
        let said = recover(&data, Some(new.as_path())).unwrap().unwrap();
        assert!(said.contains("is undone") && said.contains("made again"), "{said}");
        assert_eq!(reads(&data), as_read(NOW));
        let kept: Vec<PathBuf> =
            std::fs::read_dir(done.aside.join("workspaces")).unwrap().flatten().map(|e| e.path()).collect();
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert!(kept[0].file_name().unwrap().to_string_lossy().starts_with(&format!("later{MADE_AGAIN}")));
        assert_eq!(std::fs::read_to_string(kept[0].join("logs/2026-12-01.md")).unwrap(), "a log written since");
        assert!(!done.aside.join("accounts.db").exists() && !data.join(JOURNAL).exists());
        // Finished: likewise, and noted, so `tidy` keeps it.
        let (data, _, old, plan, set_aside) = fresh(&root);
        let done = put_back(&data, &plan, "again", Some(&set_aside)).unwrap();
        write(&data.join("workspaces/later/logs/2026-12-01.md"), "a log written since");
        let said = recover(&data, Some(old.as_path())).unwrap().unwrap();
        assert!(said.contains("is finished") && said.contains("made again"), "{said}");
        assert_eq!(reads(&data), as_read(THEN));
        assert!(!data.join("workspaces/later").exists());
        let tidied = tidy(&data);
        assert_eq!(tidied.len(), 1);
        assert_eq!(tidied[0].kept.len(), 2, "{:?}", tidied[0].kept);
        assert!(done.aside.join("workspaces/later/workspace.db").is_file());
        assert!(!done.aside.join("accounts.db").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_journal_another_version_ran_past_goes_only_if_the_rollback_put_everything_in_place() {
        let root = std::env::temp_dir().join(format!("polybius-rollback-stale-{}", std::process::id()));
        let other = root.join("polybius.later");
        // Naming neither program, stopped half way: the start refused, nothing moved.
        let (data, _, _, plan, set_aside) = fresh(&root);
        write(&other, "a later binary");
        stopped_half_way(&data, &plan, &set_aside, 1);
        let half = reads(&data);
        let problem = recover(&data, Some(other.as_path())).unwrap_err();
        assert!(problem.contains("out of date") && problem.contains("names neither"), "{problem}");
        assert_eq!(reads(&data), half);
        assert!(data.join(JOURNAL).is_file());
        // Naming neither program, everything in place (and something made since where the rollback set something
        // aside, as a database's log would be): it goes, the data as it is, its folder noted for `tidy`.
        let (data, _, _, plan, set_aside) = fresh(&root);
        write(&other, "a later binary");
        let done = put_back(&data, &plan, "stale", Some(&set_aside)).unwrap();
        write(&data.join("workspaces/atlas/files/3"), "an attachment written since");
        let said = recover(&data, Some(other.as_path())).unwrap().unwrap();
        assert!(said.contains("was out of date") && said.contains("names neither"), "{said}");
        assert_eq!(reads(&data)[..2], as_read(THEN)[..2]);
        assert_eq!(reads(&data)[2].as_deref(), Some("an attachment written since"));
        assert!(!data.join(JOURNAL).exists() && done.aside.join(ASIDE).is_file());
        // The version it began from back in place by a rename, after a version ran on the data put back: the undo
        // would lose what was written, so the journal goes, the data and the backup set aside as they are.
        let (data, new, _, plan, set_aside) = fresh(&root);
        let done = put_back(&data, &plan, "written", Some(&set_aside)).unwrap();
        write(&data.join("accounts.db"), "accounts written by the version before");
        let rolled = Rolled { done, set_aside: set_aside.clone() };
        let left = rolled.undo().unwrap_err();
        assert!(left.contains("accounts.db was written since"), "{left}");
        let said = recover(&data, Some(new.as_path())).unwrap().unwrap();
        assert!(said.contains("was out of date") && said.contains("written in since (accounts.db)"), "{said}");
        assert_eq!(reads(&data)[0].as_deref(), Some("accounts written by the version before"));
        assert!(!data.join(JOURNAL).exists() && set_aside.join("backup.json").is_file());
        // Likewise, but stopped half way: refused.
        let (data, new, _, plan, set_aside) = fresh(&root);
        stopped_half_way(&data, &plan, &set_aside, 1);
        write(&data.join("accounts.db"), "accounts written by the version before");
        assert!(recover(&data, Some(new.as_path())).unwrap_err().contains("out of date"));
        assert!(data.join(JOURNAL).is_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_undo_that_cannot_put_everything_back_says_so_and_keeps_what_was_written_since() {
        let root = std::env::temp_dir().join(format!("polybius-rollback-undo-{}", std::process::id()));
        let (data, _, _, plan, set_aside) = fresh(&root);
        let done = put_back(&data, &plan, "test", Some(&set_aside)).unwrap();
        // The workspace made since is aside whole: nothing may be written in it (its log, say).
        assert!(done.set_aside_whole(&data.join("workspaces/later/logs")));
        assert!(!done.set_aside_whole(&data.join("workspaces/atlas/logs")));
        // Something written where the undo puts back what it set aside: it says so, and keeps its journal, the folder
        // aside (unnoted, never tidied) and the backup set aside.
        write(&data.join("workspaces/atlas/files/3"), "an attachment written since");
        let rolled = Rolled { done, set_aside: set_aside.clone() };
        let left = rolled.undo().unwrap_err();
        assert!(left.contains("workspaces/atlas/files"), "{left}");
        assert!(data.join(JOURNAL).is_file());
        assert!(rolled.done.aside.join("workspaces/later/workspace.db").is_file());
        assert!(!rolled.done.aside.join(ASIDE).exists());
        assert!(set_aside.join("backup.json").is_file());
        assert_eq!(reads(&data)[0].as_deref(), Some("accounts then"), "nothing moved");
        // Once out of the way, the next start puts everything back.
        std::fs::remove_dir_all(data.join("workspaces/atlas/files")).unwrap();
        assert!(recover(&data, None).unwrap().unwrap().contains("is undone"));
        assert_eq!(reads(&data), as_read(NOW));
        // A rename that fails as the data is put back, and another as it is put back as it was: said to be half, the
        // journal kept; the next start puts the rest back.
        let (data, plan) = fixture(&root);
        fail(&data, ".rolled-back-", Some("workspaces/atlas/files"));
        fail(&data, ".rolling-back-", Some("accounts.db"));
        let failed = put_back(&data, &plan, "half", None).unwrap_err();
        assert!(failed.half && failed.problem.contains("could not all be put back"), "{}", failed.problem);
        assert!(data.join(JOURNAL).is_file());
        fail(&data, "", None);
        assert!(recover(&data, None).unwrap().unwrap().contains("is undone"));
        assert_eq!(reads(&data), as_read(NOW));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn what_was_deleted_since_is_said_to_come_back_with_its_records_alone() {
        let root = std::env::temp_dir().join(format!("polybius-rollback-gone-{}", std::process::id()));
        let (data, plan) = fixture(&root);
        let gone = plan.gone(&data);
        assert_eq!(gone.workspaces, ["gone"]);
        assert_eq!(gone.channels, [PathBuf::from("workspaces/atlas/channels/deleted")]);
        let said = gone.said().unwrap();
        assert!(said.contains("without their repository and data folder") && said.contains("channels/deleted"), "{said}");
        assert!(said.contains("records alone") && said.ends_with(": gone."), "{said}");
        assert_eq!(Gone::default().said(), None);
        assert_eq!(Gone::default().after(), "");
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
