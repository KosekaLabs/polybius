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
//! the rotation, and counts what goes (messages, tickets, channels, files, accounts made since); then it copies what
//! differs from the update's backup beside the data (`.rolling-back-{moment}/` in the data folder) and swaps it in by
//! renames, what it replaces going to `.rolled-back-{moment}/` there (all of it first, then the copies in place),
//! every rename journaled on the disk before the first is made, between two known programs. A failure (or a restart
//! into the version before that fails) puts everything back as it was, the backup set aside going with it, since it
//! then holds nothing the data does not; if anything cannot be put back, nothing writes any more and Polybius stops
//! (see `deploy::halt`). A start finishes a rollback stopped in the middle, or undoes it, before anything opens a
//! database, as the program then in place needs; drops its journal, the data kept as it is, when another version ran
//! on the data since; or refuses to start, saying why (see `recover`). An undo never runs over what was written since.
//! The command line does the same before it opens or replaces the data, but only as one of the two programs the
//! rollback names, in place with the other beside it; and `polybius recover --as-is` leaves a rollback neither can end
//! as it stands, or drops the journal of one taken to its end that a version from before journals ran on since (see
//! `keep_as_is`). A folder made again in the place of one set aside whole (a job of a channel made since, still writing
//! in it) goes aside beside it rather than stand in the way, and stays there (see `MADE_AGAIN`). The channels and workspaces deleted since come back with their records alone, which the rollback
//! says (see `Plan::gone`). Once the version before serves (`tidy`, at every start: a version brought back without it
//! leaves it to the next one that has it), what that folder holds of the records goes, the backup set aside holding
//! it; only the folders made since the update stay there, held nowhere else (the folder goes too when there are none).
//! A version just installed that does not start is rolled back with its data the same way (see `deploy::recover`),
//! nothing having been written meanwhile: its folder is tidied the same way, the update's backup holding its records.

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

/// The identity of a file, as the system knows it (its inode, size and time, to the nanosecond): a rename (a version
/// exchanged with the one before) keeps it, a copy (an update's new build) or a write does not. A rollback's journal
/// names by it the program the data before is for and the one the data put back is for, so a start after a stop in the
/// middle of it knows which data the program in place needs; and each copy it puts in place, so it knows whether
/// anything wrote in the data since. (Not the device's number: some disks get another at every boot.)
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Identity {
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
        Some(Identity { ino: m.ino(), len: m.size(), modified: m.mtime(), modified_ns: m.mtime_nsec() })
    }
}

/// The journal of a rollback under way, in the data folder: written to the disk before its first rename, and gone once
/// the data and the program in place agree again (see `Done::settle`). A start that finds it (see `recover`) finishes
/// the rollback or undoes it, as the program in place needs, before anything opens a database.
const JOURNAL: &str = ".rollback-journal.json";

/// What a rollback does to a part of the data folder (`rel`): what is there goes aside (`aside`: there was something),
/// and the backup's copy comes in its place from the copies beside the data (`put`), that copy being `copy` once
/// written beside the data (in its place, it is that one only as long as nothing writes in it), and what it replaces
/// or sets aside `was` (still there and still that one, the step was never taken, or was taken back, whatever became of
/// the copy). A folder made since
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
    was: Option<Identity>,
    #[serde(default)]
    whole: bool,
}

/// Where a step stands, as its paths tell: not begun, what was there gone aside only, or done; or, for a folder set
/// aside whole, done with a folder made again in its place since; or never taken, the backup's copy gone from beside
/// the data (removed by hand, say), so it can no longer be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stands {
    NotBegun,
    Aside,
    Done,
    MadeAgain,
    Lost,
}

/// What ends the name of a folder made again in the place of one a rollback set aside whole, set aside beside it (with
/// the moment, in milliseconds): `workspaces/later.made-again-1764547200000`. Held nowhere else, it is known by that
/// name alone, which comes with the rename that sets it aside (no journal to write first, none to lose): nothing that
/// clears a rollback's folder (an undo, `tidy`) ever removes it.
const MADE_AGAIN: &str = ".made-again-";

/// A rollback's journal (see `JOURNAL`): its folders (by their names in the data folder), its steps in order, the
/// folders its copies put in place make in the data (no folder there before: deepest first), the programs the data before
/// and after is for (a rollback never begins without both), and, for its folder's note, the backup it set what was
/// written since aside in (removed if it is undone), else the backup that holds its records all the same (`held`: the
/// update's, for a version just installed that never served; never removed), and the folders made since it set aside
/// whole.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Journal {
    staging: PathBuf,
    aside: PathBuf,
    steps: Vec<Step>,
    #[serde(default)]
    made: Vec<PathBuf>,
    before: Identity,
    after: Identity,
    set_aside: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    held: Option<PathBuf>,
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

/// Writes to the disk everything written on the file system that holds `path` (a file or a folder): every file and
/// folder made or changed there lasts through a power cut once it is. Answers why not (where the system tells: a write
/// to the disk that failed since). (One a test can make fail, as a rename into `path`: see `tests::fail`.)
pub(crate) fn sync_fs(path: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    if tests::fails(path) {
        return Err(std::io::Error::other("a failure made for a test"));
    }
    let opened = std::fs::File::open(path)?;
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: the descriptor is open through the call.
        if unsafe { libc::syncfs(opened.as_raw_fd()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        drop(opened);
        // SAFETY: no argument; it writes every file system to the disk.
        unsafe { libc::sync() };
    }
    Ok(())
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
        #[cfg(test)]
        if tests::fails(&path) {
            return Err(std::io::Error::other("a failure made for a test"));
        }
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

    /// The backup its folder's note names, which holds the records the folder holds (see `held`).
    fn noted_in(&self) -> Option<&Path> {
        self.set_aside.as_deref().or(self.held.as_deref())
    }

    /// A step's paths: the live one, its place aside, and the backup's copy beside the data.
    fn paths(&self, data: &Path, step: &Step) -> (PathBuf, PathBuf, PathBuf) {
        (data.join(&step.rel), data.join(&self.aside).join(&step.rel), data.join(&self.staging).join(&step.rel))
    }

    /// Where `step` stands, or why it stands nowhere a rollback leaves it (something else changed its paths).
    fn stands(&self, data: &Path, step: &Step) -> Result<Stands, String> {
        let (live, away, staged) = self.paths(data, step);
        // (A folder its copies made where a file was set aside: see `made`.)
        let made_here = self.made.contains(&step.rel) && is_dir(&live);
        let lost = self.lost(data, step);
        let (live, away, staged) = (exists(&live), exists(&away), exists(&staged));
        let stands = match (step.aside, step.put) {
            (true, true) => match (live, away, staged) {
                (true, false, true) => Some(Stands::NotBegun),
                (false, true, true) => Some(Stands::Aside),
                (true, true, false) => Some(Stands::Done),
                (true, false, false) if lost => Some(Stands::Lost),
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
                (true, true) if made_here => Some(Stands::Done),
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
    /// folder, under a name of its own (see `MADE_AGAIN`), which is all that says what it is: nothing that clears the
    /// folder removes it.
    fn made_again(&self, data: &Path, step: &Step) -> std::io::Result<()> {
        let name = step.rel.file_name().unwrap_or_default().to_string_lossy();
        let mut at = crate::db::now();
        let mut again = step.rel.with_file_name(format!("{name}{MADE_AGAIN}{at}"));
        while exists(&data.join(&self.aside).join(&again)) {
            at += 1;
            again = step.rel.with_file_name(format!("{name}{MADE_AGAIN}{at}"));
        }
        rename_into(&data.join(&step.rel), &data.join(&self.aside).join(&again))
    }

    /// Whether `step` was never taken and can no longer be: what it replaces still in place, the very one it was, and
    /// the backup's copy gone from beside the data.
    fn lost(&self, data: &Path, step: &Step) -> bool {
        let (live, _, staged) = self.paths(data, step);
        step.put && step.was.is_some() && !exists(&staged) && Identity::of(&live) == step.was
    }

    /// Takes every step (each standing as `standing` says) to its end, in two rounds: first what goes aside (what is
    /// there, and the folders made since, a folder made again in the place of one set aside whole going aside beside
    /// it), then the backup's copies in their places. So the copies all gone from beside the data means every part of
    /// the rollback was taken (see `fully_forward`). Stops at the first rename that fails, saying which.
    fn forward_all(&self, data: &Path, standing: &[Stands]) -> Result<(), String> {
        let failed = |step: &Step, e: std::io::Error| format!("{} ({})", step.rel.display(), told(&e));
        for (step, &stands) in self.steps.iter().zip(standing) {
            let (live, away, _) = self.paths(data, step);
            match stands {
                Stands::MadeAgain => self.made_again(data, step).map_err(|e| failed(step, e))?,
                Stands::NotBegun if step.aside => rename_into(&live, &away).map_err(|e| failed(step, e))?,
                _ => {}
            }
        }
        for (step, &stands) in self.steps.iter().zip(standing) {
            let (live, _, staged) = self.paths(data, step);
            if step.put && matches!(stands, Stands::NotBegun | Stands::Aside) {
                rename_into(&staged, &live).map_err(|e| failed(step, e))?;
            }
        }
        Ok(())
    }

    /// Takes `step` (standing as `stands`) back to where it began: the backup's copy back beside the data, what was
    /// there back in its place (a folder made again there since set aside first, and a folder its copies made where a
    /// file was, left empty, removed first). A step never taken stays as it is.
    fn backward(&self, data: &Path, step: &Step, stands: Stands) -> std::io::Result<()> {
        let (live, away, staged) = self.paths(data, step);
        if stands == Stands::Lost {
            return Ok(());
        }
        if stands == Stands::MadeAgain {
            self.made_again(data, step)?;
        }
        if matches!(stands, Stands::Done | Stands::MadeAgain) && step.put {
            rename_into(&live, &staged)?;
        }
        if stands != Stands::NotBegun && step.aside {
            if self.made.contains(&step.rel) && is_dir(&live) {
                std::fs::remove_dir(&live)?;
            }
            rename_into(&away, &live)?;
        }
        Ok(())
    }

    /// What was written in since in the places it changed (or removed), by their paths in the data folder: a program
    /// ran on the data put back. A copy it put in place that is no longer that copy (or of a journal that did not say
    /// which it was); something where it set a part aside (but for a folder made again where one was set aside whole,
    /// which goes aside beside it); a database's log or index beside a database it put in place, where it had none. (A
    /// step never taken, its copy gone, is none: what is there is what was, see `lost`; nor a copy put where nothing
    /// was, gone both from its place and from beside the data: the step then stands as no rollback leaves it, and an
    /// undo never runs over it.)
    fn written_since(&self, data: &Path) -> Vec<PathBuf> {
        let mut written = Vec::new();
        for step in &self.steps {
            let (live, away, staged) = self.paths(data, step);
            // (A copy put where nothing was, gone from its place and from beside the data: unknown, see `stands`.)
            let put_in_place = step.put && !exists(&staged) && !self.lost(data, step) && (step.aside || exists(&live));
            let since = if step.put {
                put_in_place && (step.copy.is_none() || Identity::of(&live) != step.copy)
            } else {
                step.aside && !step.whole && !self.made.contains(&step.rel) && exists(&live) && exists(&away)
            };
            if since {
                written.push(step.rel.clone());
            }
            if put_in_place && step.rel.extension().is_some_and(|end| end == "db") {
                for end in ["-wal", "-shm"] {
                    let beside = with_end(&step.rel, end);
                    if exists(&data.join(&beside)) && !self.steps.iter().any(|s| s.rel == beside) {
                        written.push(beside);
                    }
                }
            }
        }
        written
    }

    /// Whether the rollback was taken to its end, every step of it (an undo stopped half way takes some back, in any
    /// order), as judged for a journal out of date, a program having run on the data since (see `stale`): every copy
    /// gone from beside the data into its place (that folder goes only once the rollback settles, and loses a copy only
    /// by the rename that puts it in place), none of them a step never taken (see `lost`), whatever became of it since
    /// (one put where nothing was, gone from its place too, was removed by the program that ran since: a channel or a
    /// workspace deleted again); every folder made since gone from its place, or aside; and nothing else set aside back
    /// in its place, the very one it was. What else is in the data's places since is not looked at, nor the rest of what
    /// is aside: a program that ran on the data may have made a database's log anew, and a version that knew no journal
    /// may have tidied the rollback's folder.
    fn fully_forward(&self, data: &Path) -> bool {
        self.steps.iter().all(|step| {
            let (live, away, staged) = self.paths(data, step);
            if step.put {
                !exists(&staged) && !self.lost(data, step)
            } else if step.whole {
                exists(&away) || !exists(&live)
            } else {
                // (A journal of before says nothing of what it set aside: taken, as it then held.)
                !step.aside || exists(&away) || step.was.is_none_or(|was| Identity::of(&live) != Some(was))
            }
        })
    }

    /// Takes every step forward (see `forward_all`) or back: none if any stands where no rollback leaves it, or,
    /// forward, if a step can no longer be taken (its copy gone), or, back, if anything was written in since (what is
    /// said); else, back, each in turn, what could not be done said.
    fn take(&self, data: &Path, forward: bool) -> Result<(), Vec<String>> {
        // (Said first, whatever else stands where it should not: no fix of that would bring them back.)
        let lost: Vec<String> = self
            .steps
            .iter()
            .filter(|step| forward && self.lost(data, step))
            .map(|step| format!("the backup's copy of {} is gone from {}", step.rel.display(), self.staging.display()))
            .collect();
        if !lost.is_empty() {
            return Err(lost);
        }
        let standing = self.standing(data)?;
        let mut left = Vec::new();
        if forward {
            if let Err(e) = self.forward_all(data, &standing) {
                left.push(e);
            }
        } else {
            let written = self.written_since(data);
            if !written.is_empty() {
                return Err(written
                    .iter()
                    .map(|rel| format!("{} was written in since the rollback put the data in place", rel.display()))
                    .collect());
            }
            for (step, stands) in self.steps.iter().zip(standing).rev() {
                if let Err(e) = self.backward(data, step, stands) {
                    left.push(format!("{} ({})", step.rel.display(), told(&e)));
                }
            }
        }
        if let Err(e) = self.sync(data) {
            left.push(format!("the renames could not be written to the disk ({e})"));
        }
        if left.is_empty() { Ok(()) } else { Err(left) }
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
    /// data (what is left of them), only once it has (they tell a start whether the rollback was taken to its end).
    fn settle(&self, data: &Path) {
        match std::fs::remove_file(data.join(JOURNAL)).and_then(|()| sync_dir(data)) {
            Ok(()) => {
                let _ = std::fs::remove_dir_all(data.join(&self.staging));
            }
            Err(e) => tracing::warn!("A rollback's journal could not be removed: {e}"),
        }
    }

    /// Takes every step back: the data as it was before the rollback, then the journal and the folder of copies gone,
    /// with the folders its copies made in the data and those that held what came back from its folder, left empty
    /// (only what is in no other place stays there: the folders made again, see `MADE_AGAIN`). If anything could not
    /// be put back, or anything was written in since, all stays as it is (the journal too, for the next start), and
    /// what is said. Answers the folders made again kept in the rollback's folder.
    fn undo(&self, data: &Path) -> Result<Vec<PathBuf>, String> {
        // (The journal again first: a restart that failed had settled it, and a stop meanwhile ends the undo at the
        // next start. Renames work on a disk too full to write it: the undo goes on, and says so if it stops.)
        let journaled = self.write(data);
        // (Its folder no longer says it holds what a backup holds: never tidied, should anything stay in it.)
        let aside = data.join(&self.aside);
        let _ = std::fs::remove_file(aside.join(ASIDE));
        self.take(data, false).map_err(|left| {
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
        remove_empty(&aside);
        if exists(&aside) && made_again_in(&aside).is_empty() {
            tracing::warn!("A rollback's folder {} keeps what its undo did not expect there", aside.display());
        }
        self.settle(data);
        Ok(made_again_in(&aside))
    }

    /// The journal is out of date (`why`: a program ran on the data since the rollback put it back), so the data stays
    /// as it is, and the journal goes, its folder noted for `tidy` (the backup set aside holds its records), if the
    /// rollback was taken to its end; else why not, nothing moved.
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
        if let Some(noted) = self.noted_in()
            && exists(&aside)
        {
            note_aside(&aside, noted, &[self.made_since.clone(), made_again_in(&aside)].concat());
        }
        self.settle(data);
        Ok(format!(
            "A rollback's journal was out of date ({why}): the data stays as it is, and what the rollback replaced stays \
             in {}.",
            aside.display()
        ))
    }
}

/// An error of a rename, in words: a file where a folder is needed, or a folder where a file goes, said plainly.
fn told(e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(libc::ENOTDIR) => format!("a file stands where a folder is needed: {e}"),
        Some(libc::EISDIR) => format!("a folder stands where a file goes: {e}"),
        Some(libc::ENOTEMPTY | libc::EEXIST) => format!("a folder with something in it is in the way: {e}"),
        _ => e.to_string(),
    }
}

/// Whether a folder is at `path` (never through a link).
fn is_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

/// Removes the empty folders in `dir`, and `dir` if it is left empty; never a folder made again (see `MADE_AGAIN`),
/// nor anything in one.
fn remove_empty(dir: &Path) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) && !entry.file_name().to_string_lossy().contains(MADE_AGAIN) {
            remove_empty(&entry.path());
        }
    }
    let _ = std::fs::remove_dir(dir);
}

/// The folders made again set aside in a rollback's folder `folder` (see `MADE_AGAIN`), by their paths in it: in the
/// place of a workspace, or of a channel or an agent in a workspace, the folders a rollback sets aside whole.
fn made_again_in(folder: &Path) -> Vec<PathBuf> {
    let names = |dir: &Path| -> Vec<std::ffi::OsString> {
        std::fs::read_dir(dir).into_iter().flatten().flatten().map(|entry| entry.file_name()).collect()
    };
    let again = |name: &std::ffi::OsStr| name.to_string_lossy().contains(MADE_AGAIN);
    let workspaces = Path::new("workspaces");
    let mut found = Vec::new();
    for workspace in names(&folder.join(workspaces)) {
        let rel = workspaces.join(&workspace);
        if again(&workspace) {
            found.push(rel);
            continue;
        }
        for kind in [crate::channel_data::CHANNELS, "agents"] {
            for name in names(&folder.join(&rel).join(kind)) {
                if again(&name) {
                    found.push(rel.join(kind).join(name));
                }
            }
        }
    }
    found.sort();
    found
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
    /// place needs. Else why not (unless the journal never went: then it is still there, as it was): then the version
    /// it brings back must stay in place, the data being for it, and nothing written in the data.
    pub fn journal_again(&self) -> Result<(), String> {
        match self.journal.write(&self.data) {
            Ok(()) => Ok(()),
            Err(_) if Journal::read(&self.data).is_ok_and(|kept| kept.as_ref() == Some(&self.journal)) => Ok(()),
            Err(e) => Err(format!("the rollback's journal could not be written again ({e})")),
        }
    }

    /// Whether the program at `program` is the one the rollback began from, the one the data before is for: only with
    /// it in place may the data go back as it was.
    pub fn began_from(&self, program: Option<&Path>) -> bool {
        program.and_then(Identity::of) == Some(self.journal.before)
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
/// folders), the folder aside noting where what it holds is kept too: `set_aside`, else (a version just installed that
/// did not start, which never served: nothing was written since) the update's backup itself. Only between two known
/// programs (see `Plan::between`). If anything fails, the data is as it was, or the failure says it is not. Nothing may
/// be using the records meanwhile: the server holds them, or has not opened them. The journal stays until the version
/// the data is for is in place (`Done::settle`).
pub fn put_back(data: &Path, plan: &Plan, moment: &str, set_aside: Option<&Path>) -> Result<Done, Failed> {
    // (Its journal names both programs, for a start after a stop to know which data the program in place needs.)
    let (Some(before), Some(after)) = (plan.before, plan.after) else {
        return Err(Failed::whole(
            "the program in place and the one it brings back are not both known (its journal must name them); nothing \
             changed"
                .to_owned(),
        ));
    };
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
            let aside = exists(&data.join(&rel));
            let copy = if put { Identity::of(&staging.join(&rel)) } else { None };
            let was = if aside { Identity::of(&data.join(&rel)) } else { None };
            Step { aside, put, copy, was, whole: matches!(act, Act::MadeSince(_)), rel }
        })
        .collect();
    // The folders the copies put in place make in the data (an undo removes those it leaves empty), deepest first:
    // where there was none, or a file (set aside first).
    let mut made = std::collections::BTreeSet::new();
    for step in steps.iter().filter(|s| s.put) {
        let mut folder = step.rel.parent();
        while let Some(dir) = folder.filter(|d| !d.as_os_str().is_empty() && !is_dir(&data.join(d))) {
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
        before,
        after,
        set_aside: set_aside.map(Path::to_owned),
        held: set_aside.is_none().then(|| plan.backup.clone()),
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
        let standing = journal.standing(data).map_err(|wrong| wrong.join("; "))?;
        journal.forward_all(data, &standing)?;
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
    if let Some(noted) = journal.noted_in() {
        note_aside(&aside, noted, &made_since);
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

/// Who finishes or undoes a rollback stopped in the middle (see `recover`), which says what it may do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    /// The server, as it starts: the program it runs is the one in place, which then opens the data.
    Start,
    /// A command on the command line, before it opens the data: its program may be another build than the one in
    /// place, or the one beside it, so it acts only as one of the two the rollback names, the other beside it as an
    /// exchange leaves them (`.old`); else it refuses, and says to start the server.
    Command,
    /// `polybius restore`, before it replaces the data: as a command, the backup the rollback set aside kept should
    /// it undo it (it may be the one restored).
    Restore,
}

/// Before anything opens a database (at the start, or before a command on the command line opens one, or a restore
/// replaces it, as `by` says): a rollback stopped in the middle (its journal still in the data folder `data`) is
/// finished or undone, as the program in place (`program`) needs, since the data follows the program: finished if it
/// is the version the rollback brings back, undone if it is the version it began from (for a command, only with the
/// other beside it, see `By::Command`). Undone only if nothing was written in since in what it changed (see
/// `Journal::written_since`), with the backup it set aside (which then holds nothing the data does not; kept for a
/// restore). Otherwise the journal may be out of date: at the start, one naming neither program (a version that knew no
/// journal, brought back by a rollback stopped as it restarted, ran since), or one whose places were written in since
/// (a version ran on the data put back, then the one the rollback began from came back by a rename), goes, the data
/// staying as it is, if the rollback was taken to its end (see `Journal::fully_forward`). In every other case nothing
/// moves and the answer says why: the program in place cannot be told, the rollback cannot be taken either way, it is
/// out of date but was not taken to its end, or (a command) its program is not one of the two as an exchange leaves
/// them. The copies of a backup no journal names (a rollback stopped while it copied, before it changed anything) go
/// too. Answers what it did, if anything; else, if the data could not be made whole, why (then nothing may open the
/// data: the way out is a start of a version the rollback names, or `keep_as_is`).
pub fn recover(data: &Path, program: Option<&Path>, by: By) -> Result<Option<String>, String> {
    let said = match Journal::read(data)? {
        Some(journal) => {
            let beside = program.map(|program| with_end(program, ".old"));
            Some(resume(&journal, data, program.and_then(Identity::of), beside.as_deref().and_then(Identity::of), by)?)
        }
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

/// Whether the journal of a rollback stopped in the middle, in the data folder `data`, names `program` as the program it
/// began from or the one it brings back (for a program an update just copied in place, a journal written since: a copy
/// has an identity of its own). None if there is no journal, it cannot be read, or the program cannot be told.
pub fn journal_names(data: &Path, program: Option<Identity>) -> Option<bool> {
    let program = program?;
    let journal = Journal::read(data).ok()??;
    Some(journal.before == program || journal.after == program)
}

/// Whether a rollback left anything in the data folder `data`: its journal, or its folder of what it set aside
/// (`.rolled-back-{moment}/`). Then a database missing there was moved by it, never one to make anew.
pub fn left_aside(data: &Path) -> bool {
    journaled(data)
        || std::fs::read_dir(data).into_iter().flatten().flatten().any(|entry| {
            entry.file_name().to_string_lossy().starts_with(".rolled-back-") && entry.file_type().is_ok_and(|t| t.is_dir())
        })
}

/// A rollback stopped in the middle in the data folder `data`, left as it stands by a person's decision (`polybius
/// recover --as-is`). Taken to its end, and written in since or its parts no longer where it left them (a version from
/// before journals, brought back, served on it, made a database's log anew and tidied the rollback's folder), its
/// journal goes as the start of a version it does not name lets it go, the data as it is (nothing it set aside comes
/// back) and its folder noted for `tidy` (see `Journal::stale`); judged first, whatever its steps' places say. Else only
/// when neither program it names can end it (something stands where no rollback leaves it, see `Journal::stands`, or a
/// step's copy is gone and something was written in since; else the answer says so, and nothing changes): what it set
/// aside goes back where nothing stands now (a database moved aside is never made anew empty), but for the folders made
/// since, which stay aside whole (the databases in place may give their ids out again); then its journal and the copies
/// beside the data go (the update's backup holds them). What it set aside stays in its folder (never tidied: it no
/// longer says what it holds), as does the backup it set aside. Answers what was done, with what is missing or aside
/// path by path, or why nothing was.
pub fn keep_as_is(data: &Path) -> Result<String, String> {
    let journal = match Journal::read(data) {
        Ok(Some(journal)) => Some(journal),
        Ok(None) => return Err(format!("No rollback stopped in the middle is in {}: nothing to do.", data.display())),
        // (A journal that cannot be read is left all the same: it can say nothing to a start either.)
        Err(_) => None,
    };
    let mut back = Vec::new();
    if let Some(journal) = &journal {
        let written = journal.written_since(data);
        let standing = journal.standing(data);
        // (Taken to its end, and written in since or its parts no longer as it left them (a version from before
        // journals, brought back, ran on it: its `tidy` prunes the rollback's folder, a database's log is made anew where
        // one was set aside): the start of a version it does not name lets it go, the data as it is, and nothing set
        // aside comes back, as it was meant to stay aside. Judged before and apart from where the steps stand, which
        // such a version leaves as no rollback does.)
        if journal.fully_forward(data) && (!written.is_empty() || standing.is_err()) {
            let why = if written.is_empty() {
                "the rollback put everything in place, and its folder changed since: a version ran on it"
            } else {
                "the rollback put everything in place, and a version ran on it since"
            };
            return journal.stale(data, why);
        }
        if let Ok(standing) = standing {
            let finishes = !standing.contains(&Stands::Lost);
            let undoes = written.is_empty();
            if finishes || undoes {
                let by = match (finishes, undoes) {
                    (true, true) => "the version it brings back finishes it, and the one it began from undoes it",
                    (true, false) => "the version it brings back finishes it",
                    _ => "the version it began from undoes it",
                };
                return Err(format!(
                    "The rollback stopped in the middle in {} can still be ended: {by}. Start the server with that \
                     version in place, or run `polybius recover` as it (the other beside it as `.old`). Nothing changed: \
                     `--as-is` is only for a rollback neither can end.",
                    data.display()
                ));
            }
        }
        let _ = std::fs::remove_file(data.join(&journal.aside).join(ASIDE));
        for step in journal.steps.iter().rev().filter(|step| step.aside && !step.whole) {
            let (live, away, _) = journal.paths(data, step);
            if !exists(&live) && exists(&away) {
                match rename_into(&away, &live) {
                    Ok(()) => back.push(step.rel.display().to_string()),
                    Err(e) => return Err(format!("{} could not be put back from {} ({}); nothing else changed.", step.rel.display(), away.display(), told(&e))),
                }
            }
        }
        journal.sync(data).map_err(|e| format!("What was put back could not be written to the disk ({e}); its journal stays."))?;
    }
    std::fs::remove_file(data.join(JOURNAL))
        .and_then(|()| sync_dir(data))
        .map_err(|e| format!("The rollback's journal, {}, could not be removed ({e}).", data.join(JOURNAL).display()))?;
    remove_copies(data);
    let Some(journal) = journal else {
        return Ok(format!(
            "The rollback stopped in the middle is left as it stands: its journal, which could not be read, and its \
             copies of the backup are removed. What it set aside stays whole in its folder in {} (.rolled-back-…). Look \
             at the data before starting Polybius.",
            data.display()
        ));
    };
    let aside = data.join(&journal.aside);
    let mut stands = Vec::new();
    if !back.is_empty() {
        stands.push(format!("Put back from what it set aside, nothing standing in its place: {}", back.join(", ")));
    }
    let (mut beside, mut only, mut missing) = (Vec::new(), Vec::new(), Vec::new());
    for step in &journal.steps {
        let (live, away, _) = journal.paths(data, step);
        let rel = step.rel.display().to_string();
        match (exists(&live), exists(&away)) {
            (true, true) => beside.push(rel),
            (false, true) => only.push(rel),
            // (Where nothing stood before, nothing missing.)
            (false, false) if step.aside => missing.push(rel),
            _ => {}
        }
    }
    for (list, said) in [
        (beside, "In place, what was there before aside"),
        (only, "Aside only, nothing in its place"),
        (missing, "Missing, neither in place nor aside (the update's backup holds the copy the rollback would have put there, if any)"),
    ] {
        if !list.is_empty() {
            stands.push(format!("{said}: {}", list.join(", ")));
        }
    }
    if stands.is_empty() {
        stands.push("Every part of the data it names stands in its place, none of them aside".to_owned());
    }
    let set_aside = journal.set_aside.as_ref().map(|b| format!(", and the records as they were before it in {}", b.display()));
    Ok(format!(
        "The rollback stopped in the middle is left as it stands: its journal and its copies of the backup are removed. \
         {}. What it set aside stays in {}{}. Look at the data before starting Polybius.",
        stands.join(". "),
        aside.display(),
        set_aside.unwrap_or_default()
    ))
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

/// `recover` with a journal, the program in place being `now` and the one beside it `beside` (for a command, see
/// `By::Command`): what it did, or why the data could not be made whole.
fn resume(journal: &Journal, data: &Path, now: Option<Identity>, beside: Option<Identity>, by: By) -> Result<String, String> {
    let aside = data.join(&journal.aside);
    let journal_path = data.join(JOURNAL);
    let Some(now) = now else {
        return Err(format!(
            "A rollback stopped in the middle is in {}, and the program in place cannot be told: the data follows the \
             program, so nothing was opened. Its journal, {}, says every rename.",
            data.display(),
            journal_path.display()
        ));
    };
    // (At the start, the program is the one in place; a command's is that one only with the other beside it.)
    let is = |program: Identity, other: Identity| now == program && (by == By::Start || beside == Some(other));
    if is(journal.after, journal.before) {
        journal.take(data, true).map_err(|left| {
            format!(
                "A rollback stopped in the middle could not be finished ({}): the program in place is the version it \
                 brings back, which cannot read the data as it is. Nothing was opened; its journal, {}, says every \
                 rename.",
                left.join("; "),
                journal_path.display()
            )
        })?;
        let again = made_again_in(&aside);
        if let Some(noted) = journal.noted_in() {
            note_aside(&aside, noted, &[journal.made_since.clone(), again.clone()].concat());
        }
        journal.settle(data);
        return Ok(format!(
            "A rollback stopped in the middle is finished: the data is as the update's backup holds it, what it \
             replaced in {}.{}",
            aside.display(),
            made_again_said(&aside, &again).map(|said| format!(" {said}")).unwrap_or_default()
        ));
    }
    if !is(journal.before, journal.after) {
        if by != By::Start {
            return Err(format!(
                "A rollback stopped in the middle is in {}, and this program is neither the version it began from nor \
                 the one it brings back, in place with the other beside it as `.old` (another build, or the program \
                 beside the one in place, say), so it cannot tell which the data must follow. Nothing was opened: start \
                 the server, which finishes or undoes it as the version in place needs.",
                data.display()
            ));
        }
        return journal.stale(
            data,
            "it names neither the version in place nor the one it began from: another version ran on the data since",
        );
    }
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
            "A rollback stopped in the middle could not be undone ({left}): the program in place is the version it \
             began from, which must not open the data half put back. Nothing was opened; its journal, {}, says every \
             rename.",
            journal_path.display()
        )
    })?;
    let set_aside = match (&journal.set_aside, by) {
        (Some(set_aside), By::Restore) => format!(
            " The backup it set aside, {}, is kept, should it be the one restored: remove it by hand once it is not \
             needed.",
            set_aside.display()
        ),
        (Some(set_aside), _) => {
            let _ = std::fs::remove_dir_all(set_aside);
            String::new()
        }
        (None, _) => String::new(),
    };
    Ok(format!(
        "A rollback stopped in the middle is undone: the data is as it was before it.{set_aside}{}",
        made_again_said(&aside, &again).map(|said| format!(" {said}")).unwrap_or_default()
    ))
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
    /// The backup that holds the records the folder holds: the one the rollback set what was written since aside in,
    /// else the update's (see `Journal::held`).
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
    /// The backup that holds the records it held: the one set aside, or the update's (see `put_back`).
    pub set_aside: PathBuf,
    /// The folders made since the update still in it (none: it is gone).
    pub kept: Vec<PathBuf>,
}

impl Tidied {
    /// In words, for the update's log and the workspaces' logs.
    pub fn said(&self) -> String {
        let records = format!(
            "The rollback's copy of the records it replaced is removed from {} (the backup {} holds them)",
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
/// `data` (`.rolled-back-{moment}/`) hold of the records goes, the backup its note names holding it, and a folder with
/// nothing made since the update (nor made again: see `MADE_AGAIN`) goes whole. A folder that says nothing of itself
/// (a rollback by an earlier version), or whose backup is gone, stays as it is. Answers what became of each.
pub fn tidy(data: &Path) -> Vec<Tidied> {
    let mut tidied = Vec::new();
    for entry in std::fs::read_dir(data).into_iter().flatten().flatten() {
        let folder = entry.path();
        if !entry.file_name().to_string_lossy().starts_with(".rolled-back-") || !folder.is_dir() {
            continue;
        }
        let noted: Option<Aside> = std::fs::read(folder.join(ASIDE)).ok().and_then(|b| serde_json::from_slice(&b).ok());
        let Some(noted) = noted.filter(|n| backups::about_of(&n.set_aside).is_some()) else { continue };
        // (The folders made again stay too, whether noted or not: see `MADE_AGAIN`.)
        let mut kept = noted.made_since;
        kept.extend(made_again_in(&folder).into_iter().filter(|again| !kept.contains(again)).collect::<Vec<_>>());
        let pruned = if kept.is_empty() { std::fs::remove_dir_all(&folder) } else { prune(&folder, Path::new(""), &kept) };
        match pruned {
            Ok(()) => tidied.push(Tidied { folder, set_aside: noted.set_aside, kept }),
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
    pub tickets: i64,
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
            // (Edited by their authors, or by Polybius as their links followed a renamed channel or workspace.)
            edited: count(
                conn,
                "SELECT COUNT(*) FROM messages WHERE created_at <= ?1 AND (edited_at > ?1 OR rewritten_at > ?1)",
                since,
            )
            .await,
            tickets: count(conn, "SELECT COUNT(*) FROM tickets WHERE created_at > ?1 OR updated_at > ?1", since).await,
            channels: count(conn, "SELECT COUNT(*) FROM channels WHERE created_at > ?1 AND kind <> 'direct'", since).await,
            files: count(conn, "SELECT COUNT(*) FROM attachments WHERE created_at > ?1", since).await,
            accounts: 0,
            instructions: 0,
        }
    }

    fn add(&mut self, other: Counts) {
        self.messages += other.messages;
        self.edited += other.edited;
        self.tickets += other.tickets;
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

    /// In words: "12 new messages, 2 messages edited (by their authors or Polybius), 3 tickets added or changed, 0
    /// channels, 1 file and 0 accounts".
    pub fn said(&self) -> Words {
        words("{messages}, {edited}, {tickets}, {channels}, {files} and {accounts}")
            .with("messages", counted(self.messages, "{n} new message", "{n} new messages"))
            .with(
                "edited",
                counted(
                    self.edited,
                    "{n} message edited (by its author or Polybius)",
                    "{n} messages edited (by their authors or Polybius)",
                ),
            )
            .with("tickets", counted(self.tickets, "{n} ticket added or changed", "{n} tickets added or changed"))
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
    use crate::ids::c;

    /// The renames that fail, for a test: into `rel` in a folder of the data folder `data` whose name begins with the
    /// given one (`.rolling-back-`, `.rolled-back-`), or in the data folder itself (none given); the first one only, if
    /// `once`.
    pub(crate) static FAILING: std::sync::Mutex<Vec<Failing>> = std::sync::Mutex::new(Vec::new());

    /// A rename that fails, for a test: the data folder, the folder's name's beginning, the path in it, and whether once.
    pub(crate) type Failing = (PathBuf, &'static str, PathBuf, bool);

    /// Renames into a path that succeed so many times more before one fails, for a test (see `fail_after`).
    static AFTER: std::sync::Mutex<Vec<(PathBuf, usize)>> = std::sync::Mutex::new(Vec::new());

    /// Makes a rename into `rel` in the folder `data` fail once, after `passes` more into it succeeded, for a test.
    pub(crate) fn fail_after(data: &Path, rel: &str, passes: usize) {
        AFTER.lock().unwrap().push((data.join(rel), passes));
    }

    /// Whether a rename into `to` fails, for a test (see `FAILING`, `fail_after`).
    pub(crate) fn fails(to: &Path) -> bool {
        {
            let mut after = AFTER.lock().unwrap();
            if let Some(at) = after.iter().position(|(path, _)| path == to) {
                if after[at].1 == 0 {
                    after.remove(at);
                    return true;
                }
                after[at].1 -= 1;
            }
        }
        let mut failing = FAILING.lock().unwrap();
        let found = failing.iter().position(|(data, folder, rel, _)| {
            let Ok(inner) = to.strip_prefix(data) else { return false };
            if folder.is_empty() {
                return inner == rel;
            }
            let mut parts = inner.components();
            parts.next().is_some_and(|first| first.as_os_str().to_string_lossy().starts_with(folder)) && parts.as_path() == rel
        });
        if let Some(at) = found
            && failing[at].3
        {
            failing.remove(at);
        }
        found.is_some()
    }

    /// Makes the renames into `rel` in a folder of `data` named as `folder` begins fail, for a test; or, `rel` none,
    /// every rename in `data` succeed again.
    pub(crate) fn fail(data: &Path, folder: &'static str, rel: Option<&str>) {
        let mut failing = FAILING.lock().unwrap();
        match rel {
            Some(rel) => failing.push((data.to_owned(), folder, PathBuf::from(rel), false)),
            None => failing.retain(|(d, _, _, _)| d != data),
        }
    }

    /// Makes the next rename into `rel` in the folder `data` fail, for a test, and the ones after it succeed.
    pub(crate) fn fail_once(data: &Path, rel: &str) {
        FAILING.lock().unwrap().push((data.to_owned(), "", PathBuf::from(rel), true));
    }

    /// Renames that are made, then say they failed (as one on a disk over the network may), for a test.
    static MADE_BUT_FAILING: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

    /// Makes the next rename into `to` be made, then say it failed, for a test.
    pub(crate) fn made_but_fails(to: &Path) {
        MADE_BUT_FAILING.lock().unwrap().push(to.to_owned());
    }

    /// Whether a rename into `to` is made, then says it failed, for a test (see `made_but_fails`): once.
    pub(crate) fn made_but_failing(to: &Path) -> bool {
        let mut failing = MADE_BUT_FAILING.lock().unwrap();
        let found = failing.iter().position(|path| path == to);
        found.map(|at| failing.remove(at)).is_some()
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
        // (Without the two programs it goes between, no rollback begins.)
        let plan = Plan::of(&backup, root.join("aside"), 14).unwrap();
        let refused = put_back(&data, &plan, "test", None).unwrap_err();
        assert!(!refused.half && refused.problem.contains("not both known"), "{}", refused.problem);
        assert!(!data.join(JOURNAL).exists() && !data.join(".rolling-back-test").exists());
        let (_, _, plan) = programs(&root);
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
        assert_eq!(recover(&data, Some(new.as_path()), By::Start), Ok(None));
        assert!(!data.join(".rolling-back-2026-11-30-000000").exists());

        // Stopped half way, the version it began from in place: undone, the backup set aside gone with it, and the
        // folder its copy of a deleted workspace's database made.
        let journal = stopped_half_way(&data, &plan, &set_aside, 4);
        assert!(data.join(JOURNAL).is_file() && data.join("workspaces/gone/workspace.db").is_file());
        assert_ne!(reads(&data), as_read(NOW));
        let said = recover(&data, Some(new.as_path()), By::Start).unwrap().unwrap();
        assert!(said.contains("is undone"), "{said}");
        assert_eq!(reads(&data), as_read(NOW));
        for gone in [data.join(JOURNAL), data.join(&journal.staging), data.join(&journal.aside), set_aside.clone()] {
            assert!(!gone.exists(), "{}", gone.display());
        }
        assert!(!data.join("workspaces/gone").exists());

        // Stopped half way, the version it brings back in place: finished, its folder noted for `tidy`.
        let set_aside = set_aside_in(&root);
        let journal = stopped_half_way(&data, &plan, &set_aside, 2);
        let said = recover(&data, Some(old.as_path()), By::Start).unwrap().unwrap();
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
        assert!(recover(&data, Some(old.as_path()), By::Start).unwrap().unwrap().contains("is finished"));
        assert_eq!(reads(&data), as_read(THEN));

        // Something in the way since, where it stopped: nothing moves, the start refused.
        let (data, new, _, plan, set_aside) = fresh(&root);
        stopped_half_way(&data, &plan, &set_aside, 0);
        write(&data.join("accounts.db"), "accounts in the way");
        let problem = recover(&data, Some(new.as_path()), By::Start).unwrap_err();
        assert!(problem.contains("accounts.db stands as no rollback leaves it"), "{problem}");
        assert!(data.join(JOURNAL).is_file());
        assert_eq!(reads(&data)[0].as_deref(), Some("accounts in the way"));
        assert!(set_aside.join("backup.json").is_file());
        // The program in place that cannot be told: refused too, nothing moved.
        std::fs::remove_file(data.join("accounts.db")).unwrap();
        assert!(recover(&data, None, By::Start).unwrap_err().contains("cannot be told"));
        assert!(data.join(JOURNAL).is_file());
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
        let said = recover(&data, Some(new.as_path()), By::Start).unwrap().unwrap();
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
        let said = recover(&data, Some(old.as_path()), By::Start).unwrap().unwrap();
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
    fn a_folder_made_again_stays_through_an_undo_that_fails_and_a_stop_before_the_journal_goes() {
        let root = std::env::temp_dir().join(format!("polybius-rollback-again-failed-{}", std::process::id()));
        let (data, new, _, plan, set_aside) = fresh(&root);
        let done = put_back(&data, &plan, "again", Some(&set_aside)).unwrap();
        write(&data.join("workspaces/later/repository.git/HEAD"), "a repository made since");
        // The undo sets the folder made again aside, then fails on a later rename: half, the journal kept.
        fail(&data, ".rolling-back-", Some("accounts.db"));
        let rolled = Rolled { done, set_aside: set_aside.clone() };
        assert!(rolled.undo().is_err());
        fail(&data, "", None);
        let aside = rolled.done.aside.clone();
        assert_eq!(made_again_in(&aside).len(), 1);
        // Undone again, then a stop as its folder was cleared, before its journal went.
        rolled.done.journal.take(&data, false).unwrap();
        remove_empty(&aside);
        assert!(data.join(JOURNAL).is_file());
        // The next start ends the undo: the folder made again stays aside, with what it holds.
        let said = recover(&data, Some(new.as_path()), By::Start).unwrap().unwrap();
        assert!(said.contains("is undone") && said.contains("made again"), "{said}");
        assert_eq!(reads(&data), as_read(NOW));
        let again = made_again_in(&aside);
        assert_eq!(again.len(), 1);
        assert_eq!(std::fs::read_to_string(aside.join(&again[0]).join("repository.git/HEAD")).unwrap(), "a repository made since");
        // And `tidy`, its folder noted without it, keeps it too.
        note_aside(&aside, &set_aside_in(&root), &[]);
        let tidied = tidy(&data);
        assert_eq!(tidied.len(), 1);
        assert_eq!(tidied[0].kept, again);
        assert!(aside.join(&again[0]).join("repository.git/HEAD").is_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_file_is_known_by_its_identity_whatever_number_its_disk_has_after_a_boot() {
        let root = std::env::temp_dir().join(format!("polybius-rollback-identity-{}", std::process::id()));
        write(&root.join("polybius"), "a binary");
        let identity = Identity::of(&root.join("polybius")).unwrap();
        // As a journal kept it before a boot that gave its disk another number.
        let mut kept = serde_json::to_value(identity).unwrap();
        kept["dev"] = serde_json::json!(4242);
        assert_eq!(serde_json::from_value::<Identity>(kept).unwrap(), identity);
        // A rename keeps it; a write does not, even of as many bytes, nor a new time alone.
        std::fs::rename(root.join("polybius"), root.join("polybius.old")).unwrap();
        assert_eq!(Identity::of(&root.join("polybius.old")), Some(identity));
        let file = std::fs::File::options().write(true).open(root.join("polybius.old")).unwrap();
        file.set_modified(std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000)).unwrap();
        let retimed = Identity::of(&root.join("polybius.old")).unwrap();
        assert_eq!(retimed.len, identity.len);
        assert_ne!(retimed, identity);
        std::fs::write(root.join("polybius.old"), "b binary").unwrap();
        assert_ne!(Identity::of(&root.join("polybius.old")), Some(retimed));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_journal_that_does_not_say_which_copies_it_put_in_place_is_never_undone_over_them() {
        let root = std::env::temp_dir().join(format!("polybius-rollback-old-journal-{}", std::process::id()));
        let (data, new, _, plan, set_aside) = fresh(&root);
        let done = put_back(&data, &plan, "old", Some(&set_aside)).unwrap();
        // As a journal of before kept it: no copy said.
        let mut journal = done.journal.clone();
        for step in &mut journal.steps {
            step.copy = None;
        }
        journal.write(&data).unwrap();
        let said = recover(&data, Some(new.as_path()), By::Start).unwrap().unwrap();
        assert!(said.contains("was out of date") && said.contains("accounts.db"), "{said}");
        assert_eq!(reads(&data), as_read(THEN));
        assert!(set_aside.join("backup.json").is_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_file_where_the_backup_has_a_folder_goes_aside_and_comes_back() {
        let root = std::env::temp_dir().join(format!("polybius-rollback-file-folder-{}", std::process::id()));
        let (data, _, _, plan, set_aside) = fresh(&root);
        write(&plan.backup.join(DATA).join("avatars/1.png"), "a picture then");
        write(&data.join("avatars"), "a file in its place");
        let done = put_back(&data, &plan, "file", Some(&set_aside)).unwrap();
        assert_eq!(std::fs::read_to_string(data.join("avatars/1.png")).unwrap(), "a picture then");
        assert!(done.journal.made.contains(&PathBuf::from("avatars")));
        done.undo().unwrap();
        assert_eq!(std::fs::read_to_string(data.join("avatars")).unwrap(), "a file in its place");
        assert_eq!(reads(&data), as_read(NOW));
        // What a rename says when a file stands where a folder is needed, or the other way round.
        assert!(told(&std::io::Error::from_raw_os_error(libc::ENOTDIR)).starts_with("a file stands where a folder is needed"));
        assert!(told(&std::io::Error::from_raw_os_error(libc::EISDIR)).starts_with("a folder stands where a file goes"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_command_acts_only_as_one_of_the_two_programs_and_a_rollback_no_start_can_end_is_left_as_it_stands() {
        let root = std::env::temp_dir().join(format!("polybius-rollback-command-{}", std::process::id()));
        let other = root.join("polybius.build");
        // Another build: nothing moves, even with everything in place, and it says to start the server.
        let (data, new, old, plan, set_aside) = fresh(&root);
        write(&other, "a local build");
        put_back(&data, &plan, "command", Some(&set_aside)).unwrap();
        let problem = recover(&data, Some(other.as_path()), By::Command).unwrap_err();
        assert!(problem.contains("neither") && problem.contains("start the server"), "{problem}");
        assert!(data.join(JOURNAL).is_file());
        // The version it brings back, not in place but beside it (`polybius.old <command>`): nothing moves either.
        let problem = recover(&data, Some(old.as_path()), By::Command).unwrap_err();
        assert!(problem.contains("neither") && problem.contains("start the server"), "{problem}");
        assert!(data.join(JOURNAL).is_file() && reads(&data) == as_read(THEN));
        // The version it began from, for a restore: undone, the backup set aside kept (it may be the one restored).
        let said = recover(&data, Some(new.as_path()), By::Restore).unwrap().unwrap();
        assert!(said.contains("is undone") && said.contains("is kept"), "{said}");
        assert_eq!(reads(&data), as_read(NOW));
        assert!(set_aside.join("backup.json").is_file());
        // A command, run as the version it began from (in place, the other beside it): undone.
        let (data, new, _, plan, set_aside) = fresh(&root);
        stopped_half_way(&data, &plan, &set_aside, 2);
        assert!(recover(&data, Some(new.as_path()), By::Command).unwrap().unwrap().contains("is undone"));
        assert_eq!(reads(&data), as_read(NOW));
        // A command, run as the version it brings back, once exchanged with it (in place, the other beside it):
        // finished; run as the version it began from, now beside it, nothing moves.
        let (data, new, old, plan, set_aside) = fresh(&root);
        stopped_half_way(&data, &plan, &set_aside, 2);
        let between = root.join("polybius.between");
        std::fs::rename(&new, &between).unwrap();
        std::fs::rename(&old, &new).unwrap();
        std::fs::rename(&between, &old).unwrap();
        assert!(recover(&data, Some(old.as_path()), By::Command).unwrap_err().contains("neither"));
        assert!(recover(&data, Some(new.as_path()), By::Command).unwrap().unwrap().contains("is finished"));
        assert_eq!(reads(&data), as_read(THEN));
        // One a program it names can still end: not left as it stands, nothing changed.
        let (data, _, _, plan, set_aside) = fresh(&root);
        stopped_half_way(&data, &plan, &set_aside, 2);
        let half = reads(&data);
        let refused = keep_as_is(&data).unwrap_err();
        assert!(refused.contains("can still be ended") && refused.contains("finishes it"), "{refused}");
        assert!(data.join(JOURNAL).is_file() && reads(&data) == half);
        // Taken to its end, then written in (a version from before journals, brought back, served on it and never
        // drops it): its journal goes, the data as it is, its folder noted for `tidy`, as any start would leave it.
        let (data, _, _, plan, set_aside) = fresh(&root);
        let done = put_back(&data, &plan, "served", Some(&set_aside)).unwrap();
        write(&data.join("accounts.db"), "accounts written since");
        let said = keep_as_is(&data).unwrap();
        assert!(said.contains("the data stays as it is"), "{said}");
        assert!(!data.join(JOURNAL).exists() && !data.join(&done.journal.staging).exists());
        assert_eq!(std::fs::read_to_string(data.join("accounts.db")).unwrap(), "accounts written since");
        assert!(data.join(&done.journal.aside).join(ASIDE).is_file());
        assert_eq!(tidy(&data).len(), 1);
        // Stopped where no start can end it: left as it stands, by a person's decision, what it set aside kept whole.
        let (data, new, _, plan, set_aside) = fresh(&root);
        let journal = stopped_half_way(&data, &plan, &set_aside, 0);
        write(&data.join("accounts.db"), "accounts in the way");
        assert!(recover(&data, Some(new.as_path()), By::Start).is_err());
        assert!(left_aside(&data));
        let said = keep_as_is(&data).unwrap();
        assert!(said.contains("left as it stands"), "{said}");
        assert!(said.contains("In place, what was there before aside: accounts.db"), "{said}");
        assert!(!data.join(JOURNAL).exists() && !data.join(&journal.staging).exists());
        assert_eq!(std::fs::read_to_string(data.join(&journal.aside).join("accounts.db")).unwrap(), "accounts now");
        assert!(set_aside.join("backup.json").is_file());
        assert!(tidy(&data).is_empty());
        assert!(keep_as_is(&data).unwrap_err().contains("nothing to do"));
        assert!(left_aside(&data), "its folder stays");
        // The accounts moved aside and nothing in their place, something else in the way: they come back, never left
        // missing (a start would make them anew, empty).
        let (data, new, _, plan, set_aside) = fresh(&root);
        let journal = stopped_half_way(&data, &plan, &set_aside, 0);
        write(&data.join(&journal.aside).join("workspaces/atlas/workspace.db"), "something aside in the way");
        assert!(!data.join("accounts.db").exists());
        assert!(recover(&data, Some(new.as_path()), By::Start).is_err());
        let said = keep_as_is(&data).unwrap();
        assert!(said.contains("Put back from what it set aside, nothing standing in its place: accounts.db"), "{said}");
        assert!(said.contains("In place, what was there before aside: workspaces/atlas/workspace.db"), "{said}");
        assert_eq!(std::fs::read_to_string(data.join("accounts.db")).unwrap(), "accounts now");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_rollback_taken_to_its_end_that_a_version_from_before_journals_served_on_is_let_go_as_it_stands() {
        let root = std::env::temp_dir().join(format!("polybius-rollback-pre-journal-{}", std::process::id()));
        // Taken to its end; then the version it brought back, which knows no journal, served: it tidied the rollback's
        // folder and made the accounts' log anew where the rollback had set one aside. Its steps no longer stand as a
        // rollback leaves them, and nothing else was written: `--as-is` lets the journal go, the data as it is, and
        // puts nothing back (the attachment set aside stays gone, its id free to be handed out again).
        let (data, _, _, plan, set_aside) = fresh(&root);
        write(&data.join("accounts.db-wal"), "a log of then");
        let done = put_back(&data, &plan, "pruned", Some(&set_aside)).unwrap();
        assert_eq!(tidy(&data).len(), 1);
        assert!(!done.aside.join("accounts.db-wal").exists() && !done.aside.join("workspaces/atlas/files").exists());
        write(&data.join("accounts.db-wal"), "a log made again");
        assert!(done.journal.standing(&data).is_err());
        assert!(done.journal.written_since(&data).is_empty());
        let said = keep_as_is(&data).unwrap();
        assert!(said.contains("was out of date") && said.contains("the data stays as it is"), "{said}");
        assert!(!data.join(JOURNAL).exists() && !data.join(&done.journal.staging).exists());
        assert_eq!(reads(&data), as_read(THEN));
        assert_eq!(std::fs::read_to_string(data.join("accounts.db-wal")).unwrap(), "a log made again");
        // (Its folder noted again for `tidy`: the workspace made since stays in it.)
        assert!(done.aside.join(ASIDE).is_file() && done.aside.join("workspaces/later/workspace.db").is_file());
        // Likewise with the folder not tidied, the accounts written in since too: what was set aside stays aside,
        // never put back where nothing stands now.
        let (data, _, _, plan, set_aside) = fresh(&root);
        write(&data.join("accounts.db-wal"), "a log of then");
        let done = put_back(&data, &plan, "unpruned", Some(&set_aside)).unwrap();
        write(&data.join("accounts.db-wal"), "a log made again");
        write(&data.join("accounts.db"), "accounts written since");
        assert!(done.journal.standing(&data).is_err());
        let said = keep_as_is(&data).unwrap();
        assert!(said.contains("was out of date") && said.contains("the data stays as it is"), "{said}");
        assert!(!data.join(JOURNAL).exists());
        assert_eq!(reads(&data), as_read([Some("accounts written since"), Some("db then"), None, None]));
        assert_eq!(std::fs::read_to_string(done.aside.join("workspaces/atlas/files/3")).unwrap(), "three");
        assert_eq!(std::fs::read_to_string(done.aside.join("accounts.db-wal")).unwrap(), "a log of then");
        assert_eq!(tidy(&data).len(), 1);
        assert!(!done.aside.join("workspaces/atlas/files").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_undo_stopped_after_the_folders_made_since_came_back_is_not_taken_for_a_rollback_taken_to_its_end() {
        let root = std::env::temp_dir().join(format!("polybius-rollback-between-{}", std::process::id()));
        let other = root.join("polybius.later");
        // Every copy in place, but the workspace made since back in its place (an undo stopped there), or something
        // else set aside back in its place: neither is a rollback taken to its end.
        for whole in [true, false] {
            let (data, _, old, plan, set_aside) = fresh(&root);
            write(&other, "a later binary");
            let done = put_back(&data, &plan, "between", Some(&set_aside)).unwrap();
            let journal = done.journal.clone();
            let mut back = journal.steps.iter().filter(|s| !s.put && s.whole == whole).peekable();
            assert!(back.peek().is_some());
            for step in back {
                journal.backward(&data, step, journal.stands(&data, step).unwrap()).unwrap();
            }
            assert_eq!(data.join("workspaces/later/workspace.db").is_file(), whole);
            assert!(!data.join(&journal.staging).join("accounts.db").exists(), "every copy in place");
            let problem = recover(&data, Some(other.as_path()), By::Start).unwrap_err();
            assert!(problem.contains("did not put everything in place"), "{problem}");
            assert!(data.join(JOURNAL).is_file());
            // The version it brings back finishes it.
            assert!(recover(&data, Some(old.as_path()), By::Start).unwrap().unwrap().contains("is finished"));
            assert_eq!(reads(&data), as_read(THEN));
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_step_whose_copy_was_removed_by_hand_is_never_taken_for_one_written_in_since() {
        let root = std::env::temp_dir().join(format!("polybius-rollback-lost-{}", std::process::id()));
        let other = root.join("polybius.later");
        // Undone, its journal kept (a stop before it went), then its copies removed by hand: what is in place is what
        // was there before, the very files, not what the rollback put there and a version wrote in since.
        let (data, new, old, plan, set_aside) = fresh(&root);
        write(&other, "a later binary");
        let done = put_back(&data, &plan, "lost", Some(&set_aside)).unwrap();
        done.journal.take(&data, false).unwrap();
        std::fs::remove_dir_all(data.join(&done.journal.staging)).unwrap();
        assert_eq!(reads(&data), as_read(NOW));
        let step = done.journal.steps.iter().find(|s| s.rel == Path::new("accounts.db")).unwrap();
        assert_eq!(done.journal.stands(&data, step), Ok(Stands::Lost));
        assert!(done.journal.written_since(&data).iter().all(|w| w != Path::new("accounts.db")));
        // No program settles it as the data stands, nor finishes it (the copies are gone): nothing moves.
        assert!(recover(&data, Some(other.as_path()), By::Start).unwrap_err().contains("did not put everything in place"));
        // (Undone already but for the deleted workspace's database it put where nothing was: gone from its place and
        // from beside the data, none can tell whether it was ever put there.)
        let problem = recover(&data, Some(new.as_path()), By::Start).unwrap_err();
        assert!(problem.contains("could not be undone") && problem.contains("workspaces/gone/workspace.db stands as no"), "{problem}");
        let problem = recover(&data, Some(old.as_path()), By::Start).unwrap_err();
        assert!(problem.contains("the backup's copy of accounts.db is gone"), "{problem}");
        assert!(data.join(JOURNAL).is_file());
        assert_eq!(reads(&data), as_read(NOW));
        // Left as it stands, by a person's decision.
        let said = keep_as_is(&data).unwrap();
        assert!(said.contains("left as it stands"), "{said}");
        assert_eq!(reads(&data), as_read(NOW));
        assert!(!data.join(JOURNAL).exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_folder_of_a_rollback_with_no_backup_set_aside_is_noted_with_the_update_s_and_tidied() {
        let root = std::env::temp_dir().join(format!("polybius-rollback-held-{}", std::process::id()));
        // A version just installed that never served: nothing set aside, the update's backup holding the records.
        let (data, _, old, plan, _) = fresh(&root);
        let done = put_back(&data, &plan, "held", None).unwrap();
        assert_eq!(done.journal.held.as_deref(), Some(plan.backup.as_path()));
        let said = recover(&data, Some(old.as_path()), By::Start).unwrap().unwrap();
        assert!(said.contains("is finished"), "{said}");
        let aside = data.join(&done.journal.aside);
        let note: Aside = serde_json::from_slice(&std::fs::read(aside.join(ASIDE)).unwrap()).unwrap();
        assert_eq!(note.set_aside, plan.backup);
        let tidied = tidy(&data);
        assert_eq!(tidied.len(), 1);
        assert_eq!(tidied[0].kept, vec![PathBuf::from("workspaces/later")]);
        assert!(!aside.join("accounts.db").exists() && aside.join("workspaces/later/workspace.db").is_file());
        assert!(plan.backup.join("backup.json").is_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_copy_put_where_nothing_was_and_gone_since_is_taken_once_a_version_ran_but_never_for_one_written_in_since() {
        let root = std::env::temp_dir().join(format!("polybius-rollback-put-gone-{}", std::process::id()));
        let other = root.join("polybius.later");
        // Everything put in place, then the deleted workspace's database it brought back gone again (the copies' folder
        // loses a copy only as it goes in place, so it was put there, then removed: the workspace deleted once more).
        // Never that database taken for one written in since, and neither program the rollback names takes it either
        // way: the step stands as no rollback leaves it; nothing moves.
        let (data, new, old, plan, set_aside) = fresh(&root);
        write(&other, "a later binary");
        let done = put_back(&data, &plan, "gone", Some(&set_aside)).unwrap();
        std::fs::remove_file(data.join("workspaces/gone/workspace.db")).unwrap();
        assert!(done.journal.written_since(&data).is_empty());
        for program in [&new, &old] {
            let problem = recover(&data, Some(program.as_path()), By::Start).unwrap_err();
            assert!(problem.contains("workspaces/gone/workspace.db stands as no rollback leaves it"), "{problem}");
        }
        assert!(data.join(JOURNAL).is_file());
        assert_eq!(reads(&data), as_read(THEN));
        // Out of date (another version ran on the data since): the rollback was taken to its end, so the journal
        // goes, the data as it is, its folder noted for `tidy`.
        assert!(done.journal.fully_forward(&data));
        let said = recover(&data, Some(other.as_path()), By::Start).unwrap().unwrap();
        assert!(said.contains("was out of date") && said.contains("names neither"), "{said}");
        assert_eq!(reads(&data), as_read(THEN));
        assert!(!data.join(JOURNAL).exists() && done.aside.join(ASIDE).is_file());
        assert!(!data.join("workspaces/gone/workspace.db").exists());
        // Left as it stands, by a person's decision: likewise, nothing it set aside put back (the attachment added
        // since stays aside).
        let (data, _, _, plan, set_aside) = fresh(&root);
        let done = put_back(&data, &plan, "gone-as-is", Some(&set_aside)).unwrap();
        std::fs::remove_file(data.join("workspaces/gone/workspace.db")).unwrap();
        let said = keep_as_is(&data).unwrap();
        assert!(said.contains("the data stays as it is"), "{said}");
        assert_eq!(reads(&data), as_read(THEN));
        assert_eq!(std::fs::read_to_string(done.aside.join("workspaces/atlas/files/3")).unwrap(), "three");
        assert!(!data.join(JOURNAL).exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_rollback_stopped_as_it_put_its_copies_in_place_ends_as_the_program_in_place_needs() {
        let root = std::env::temp_dir().join(format!("polybius-rollback-second-pass-{}", std::process::id()));
        let other = root.join("polybius.later");
        // Everything aside, and the first copies in place, the others still beside the data: a stop in the second pass.
        let stopped = |root: &Path| {
            let (data, new, old, plan, set_aside) = fresh(root);
            let done = put_back(&data, &plan, "second", Some(&set_aside)).unwrap();
            let journal = done.journal.clone();
            let put: Vec<&Step> = journal.steps.iter().filter(|s| s.put).collect();
            assert!(put.len() > 1, "{put:?}");
            for step in &put[1..] {
                let (live, _, staged) = journal.paths(&data, step);
                std::fs::rename(&live, &staged).unwrap();
            }
            assert_eq!(journal.stands(&data, put[0]), Ok(Stands::Done));
            assert!(put[1..].iter().all(|s| matches!(journal.stands(&data, s), Ok(Stands::Aside | Stands::NotBegun))));
            (data, new, old)
        };
        // The version it brings back: finished.
        let (data, _, old) = stopped(&root);
        assert!(recover(&data, Some(old.as_path()), By::Start).unwrap().unwrap().contains("is finished"));
        assert_eq!(reads(&data), as_read(THEN));
        // The version it began from: undone.
        let (data, new, _) = stopped(&root);
        assert!(recover(&data, Some(new.as_path()), By::Start).unwrap().unwrap().contains("is undone"));
        assert_eq!(reads(&data), as_read(NOW));
        // Another: refused, nothing moved.
        let (data, _, _) = stopped(&root);
        write(&other, "a later binary");
        let half = reads(&data);
        assert!(recover(&data, Some(other.as_path()), By::Start).unwrap_err().contains("did not put everything in place"));
        assert!(data.join(JOURNAL).is_file() && reads(&data) == half);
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
        let problem = recover(&data, Some(other.as_path()), By::Start).unwrap_err();
        assert!(problem.contains("out of date") && problem.contains("names neither"), "{problem}");
        assert_eq!(reads(&data), half);
        assert!(data.join(JOURNAL).is_file());
        // Naming neither program, everything in place (and something made since where the rollback set something
        // aside, as a database's log would be): it goes, the data as it is, its folder noted for `tidy`.
        let (data, _, _, plan, set_aside) = fresh(&root);
        write(&other, "a later binary");
        let done = put_back(&data, &plan, "stale", Some(&set_aside)).unwrap();
        write(&data.join("workspaces/atlas/files/3"), "an attachment written since");
        let said = recover(&data, Some(other.as_path()), By::Start).unwrap().unwrap();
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
        assert!(left.contains("accounts.db was written in since"), "{left}");
        let said = recover(&data, Some(new.as_path()), By::Start).unwrap().unwrap();
        assert!(said.contains("was out of date") && said.contains("written in since (accounts.db)"), "{said}");
        assert_eq!(reads(&data)[0].as_deref(), Some("accounts written by the version before"));
        assert!(!data.join(JOURNAL).exists() && set_aside.join("backup.json").is_file());
        // Likewise, but stopped half way: refused.
        let (data, new, _, plan, set_aside) = fresh(&root);
        stopped_half_way(&data, &plan, &set_aside, 1);
        write(&data.join("accounts.db"), "accounts written by the version before");
        assert!(recover(&data, Some(new.as_path()), By::Start).unwrap_err().contains("out of date"));
        assert!(data.join(JOURNAL).is_file());
        // Something made where the rollback set a part aside (an attachment), or a database's log made beside a
        // database it put in place: written in since too.
        for (written, rel) in [("workspaces/atlas/files/3", "workspaces/atlas/files"), ("accounts.db-wal", "accounts.db-wal")] {
            let (data, new, _, plan, set_aside) = fresh(&root);
            put_back(&data, &plan, "made", Some(&set_aside)).unwrap();
            write(&data.join(written), "written by the version before");
            let said = recover(&data, Some(new.as_path()), By::Start).unwrap().unwrap();
            assert!(said.contains("was out of date") && said.contains(&format!("written in since ({rel})")), "{said}");
            assert_eq!(std::fs::read_to_string(data.join(written)).unwrap(), "written by the version before");
            assert!(!data.join(JOURNAL).exists());
        }
        // A journal that outlived its rollback while a version that knew none tidied its folder: everything was put in
        // place, so it goes.
        let (data, _, _, plan, set_aside) = fresh(&root);
        write(&other, "a later binary");
        let done = put_back(&data, &plan, "tidied", Some(&set_aside)).unwrap();
        std::fs::remove_dir_all(&done.aside).unwrap();
        assert!(recover(&data, Some(other.as_path()), By::Start).unwrap().unwrap().contains("was out of date"));
        assert_eq!(reads(&data), as_read(THEN));
        assert!(!data.join(JOURNAL).exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_undo_that_cannot_put_everything_back_says_so_and_keeps_what_was_written_since() {
        let root = std::env::temp_dir().join(format!("polybius-rollback-undo-{}", std::process::id()));
        let (data, new, _, plan, set_aside) = fresh(&root);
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
        assert!(recover(&data, Some(new.as_path()), By::Start).unwrap().unwrap().contains("is undone"));
        assert_eq!(reads(&data), as_read(NOW));
        // A rename that fails as the data is put back, and another as it is put back as it was: said to be half, the
        // journal kept; the next start puts the rest back.
        let (data, new, _, plan, _) = fresh(&root);
        fail(&data, ".rolled-back-", Some("workspaces/atlas/files"));
        fail(&data, "", Some("accounts.db"));
        let failed = put_back(&data, &plan, "half", None).unwrap_err();
        assert!(failed.half && failed.problem.contains("could not all be put back"), "{}", failed.problem);
        assert!(data.join(JOURNAL).is_file());
        fail(&data, "", None);
        assert!(recover(&data, Some(new.as_path()), By::Start).unwrap().unwrap().contains("is undone"));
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

    /// The messages edited since are counted whoever edited them: their authors, or Polybius as their links followed a
    /// renamed channel or workspace.
    #[tokio::test]
    async fn messages_edited_by_polybius_are_counted_too() {
        let (state, data, users) = crate::agent_tools::tests::workspace("rollback-edited").await;
        let since = 10_000;
        {
            let conn = state.db.conn().await;
            for (edited, rewritten) in [(Some(since + 1), None), (None, Some(since + 1)), (Some(5), Some(5)), (None, None)] {
                conn.execute(
                    &format!("INSERT INTO messages (id, channel_id, author_id, body, created_at, edited_at, rewritten_at)
                     VALUES (?4, '{c1}', ?1, 'Text.', COALESCE((SELECT MAX(created_at) FROM messages), 0) + 1, ?2, ?3)", c1 = c(1)),
                    (users[0].id, edited, rewritten, crate::ids::new()),
                )
                .await
                .unwrap();
            }
        }
        let counts = Counts::of_workspace(&*state.db.conn().await, since).await;
        assert_eq!(counts.edited, 2);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn what_goes_is_said_with_its_counts() {
        let mut counts = Counts { messages: 12, edited: 1, tickets: 3, channels: 0, files: 2, accounts: 1, instructions: 0 };
        assert_eq!(
            counts.said().english(),
            "12 new messages, 1 message edited (by its author or Polybius), 3 tickets added or changed, 0 new channels, 2 new \
             files and 1 new account"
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
