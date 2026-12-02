//! The migration's rehearsal (`polybius rehearse-migration`): before a new version goes live, it is started on a copy
//! of the real data, never on the data itself, to see that it reads and migrates it. Each database of the installation
//! (its accounts, and every workspace's) is copied into a folder of its own, marked as a rehearsal's (`MARK`: a folder
//! without it is refused, so the live data folder is never taken for one), opened by the new version's code, brought
//! to its schema and read through, every row of every table (`Db::rehearse`); then the copies go. An update runs it on
//! the new binary with copies it made itself, each taken whole while its database is held (see `deploy`); run by hand,
//! it copies the data folder's files itself, into the data folder, and tries once more before failing, as the server
//! may have been writing one while it was copied (a copy torn that way could also pass: the update's own is the sure
//! one).

use std::{
    io,
    path::{Path, PathBuf},
};

use crate::db::{Db, MIGRATIONS};

/// The accounts' copy in a rehearsal's folder; each workspace's is `workspaces/<its folder>.db`.
pub const ACCOUNTS: &str = "accounts.db";
pub const WORKSPACES: &str = "workspaces";
/// The file that marks a folder as a rehearsal's copies.
pub const MARK: &str = ".rehearsal";
/// The start of a rehearsal folder's name, in the data folder or beside the database's copies.
pub const PREFIX: &str = ".rehearsal-";

/// Copies a database to `to`: the file and its log (the `-wal`, if any), named as it is with `-wal` beside it. Its
/// index (`-shm`) is left out, as a backup leaves it: it is made again when the copy is opened.
pub async fn copy_database(from: &Path, to: &Path) -> io::Result<()> {
    if let Some(parent) = to.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    tokio::fs::copy(from, to).await?;
    let (log, log_to) = (with_end(from, "-wal"), with_end(to, "-wal"));
    if log.is_file() {
        tokio::fs::copy(&log, &log_to).await?;
    }
    Ok(())
}

fn with_end(path: &Path, end: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(end);
    PathBuf::from(name)
}

/// A new rehearsal folder at `path`, marked, which only the server's user reads (the copies hold the workspaces'
/// secrets). One already there is an error: it is never taken over.
pub fn new_folder(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(path)?;
    std::fs::write(path.join(MARK), "The copies of a migration's rehearsal, removed once it ends.\n")
}

/// Removes the rehearsal folders left in `parent` (by a server stopped during one).
pub fn remove_old(parent: &Path) {
    for entry in std::fs::read_dir(parent).into_iter().flatten().flatten() {
        if entry.file_name().to_string_lossy().starts_with(PREFIX) && entry.path().join(MARK).is_file() {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// Copies the databases of the installation in the data folder `data` (its `accounts.db`, and every
/// `workspaces/<folder>/workspace.db`) into `into`: how many.
async fn copy_installation(data: &Path, into: &Path) -> io::Result<usize> {
    let mut copied = 0;
    let accounts = data.join(crate::accounts::FILE);
    if accounts.is_file() {
        copy_database(&accounts, &into.join(ACCOUNTS)).await?;
        copied += 1;
    }
    let mut folders: Vec<_> = std::fs::read_dir(data.join("workspaces"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .map(|e| e.path())
        .collect();
    folders.sort();
    for folder in folders {
        let database = folder.join("workspace.db");
        if let (true, Some(name)) = (database.is_file(), folder.file_name()) {
            copy_database(&database, &into.join(WORKSPACES).join(format!("{}.db", name.to_string_lossy()))).await?;
            copied += 1;
        }
    }
    Ok(copied)
}

/// Rehearses the migration on the copies in `folder`, with the schemas `accounts` and `workspaces`, then what a start
/// does with the data before it serves (see `started`), the installation's signing keys being `signs`: a line for each
/// database, and for what a start would change; or why one failed. A folder not marked as a rehearsal's is refused.
async fn check(
    folder: &Path,
    accounts: &'static [&'static str],
    workspaces: &'static [&'static str],
    signs: &[crate::handle_history::Sign],
) -> Result<Vec<String>, String> {
    if !folder.join(MARK).is_file() {
        return Err(format!("{} is not a rehearsal's copies (it has no {MARK}): never the data itself", folder.display()));
    }
    let mut databases = Vec::new();
    let accounts_copy = folder.join(ACCOUNTS);
    if accounts_copy.is_file() {
        databases.push(("the accounts".to_owned(), accounts_copy, accounts));
    }
    let mut copies: Vec<_> = std::fs::read_dir(folder.join(WORKSPACES))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "db"))
        .collect();
    copies.sort();
    for path in copies {
        let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        databases.push((format!("the workspace {name}"), path, workspaces));
    }
    if databases.is_empty() {
        return Err(format!("there is no database to rehearse in {}", folder.display()));
    }
    let mut said = Vec::new();
    for (name, path, migrations) in &databases {
        let done = Db::rehearse(&path.to_string_lossy(), migrations).await.map_err(|e| format!("{name}: {e:#}"))?;
        let migrated = if done.before == done.after {
            format!("at version {}, nothing to migrate", done.after)
        } else {
            format!("migrated from version {} to {}", done.before, done.after)
        };
        said.push(format!("{name}: {migrated}, {} tables and {} rows read", done.tables, done.rows));
    }
    if accounts == crate::accounts::ACCOUNT_MIGRATIONS && workspaces == MIGRATIONS {
        said.extend(started(&databases, signs).await?);
    }
    Ok(said)
}

/// Runs on the copies `databases` (the accounts' first, if copied, then each workspace's: what it is, where), migrated,
/// what a start of this version does with the data before it serves, in its order, each step that a start does once
/// only if no start did it already, the installation's signing keys being `signs`: which handle each party held when
/// is brought up to date (`handle_history::reconcile`), then in each workspace its messages' mentions and their
/// histories are kept by id (`mentions::convert_in`, `message_edits::convert_in`), and the slugs it would move are said
/// (`slugs::planned`, changing nothing). A line for each that would change something, saying how much; an error if a
/// step fails, or a message's history cannot be read back after them.
async fn started(
    databases: &[(String, PathBuf, &[&str])],
    signs: &[crate::handle_history::Sign],
) -> Result<Vec<String>, String> {
    let mut said = Vec::new();
    let open =
        async |name: &str, path: &Path| Db::open_as_is(&path.to_string_lossy()).await.map_err(|e| format!("{name}: {e:#}"));
    let (accounts, workspaces) = match databases.split_first() {
        Some(((name, path, _), rest)) if path.file_name().is_some_and(|f| f == ACCOUNTS) => {
            (Some(open(name, path).await?), rest)
        }
        _ => (None, databases),
    };
    let mut opened = Vec::new();
    for (name, path, _) in workspaces {
        opened.push((name.as_str(), path, open(name, path).await?));
    }
    if let Some(accounts) = &accounts {
        // (Each workspace's agents, and when each was removed, by the workspace its copy is of.)
        let rows = crate::accounts::workspaces(accounts).await.map_err(|e| format!("the accounts: {e:?}"))?;
        let (mut removed, mut homes) = (std::collections::HashMap::new(), std::collections::HashMap::new());
        for (name, path, db) in &opened {
            let folder = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let Some(row) = rows.iter().find(|row| row.folder == folder) else { continue };
            let agents = crate::handle_history::agents_in(db).await.map_err(|e| format!("{name}: its agents ({e})"))?;
            for (agent, at) in agents {
                homes.insert(agent, row.id);
                if let Some(at) = at {
                    removed.entry(agent).and_modify(|first: &mut i64| *first = (*first).min(at)).or_insert(at);
                }
            }
        }
        let now = crate::db::now();
        let reconciled = crate::handle_history::reconcile(accounts, &removed, &homes, signs, now).await;
        match reconciled.map_err(|e| format!("the accounts: which handle each party held when ({e})"))? {
            0 => {}
            parties => said.push(format!(
                "the accounts: its start would bring which handle each party held when up to date for {parties} parties"
            )),
        }
    }
    for (name, _, db) in &opened {
        match &accounts {
            Some(accounts) => said.extend(kept_by_id(name, accounts, db).await?),
            None => said.push(format!("{name}: its mentions and histories are not checked, without the accounts' copy")),
        }
        let broken = crate::message_edits::unreadable(db).await.map_err(|e| format!("{name}: {e}"))?;
        if !broken.is_empty() {
            let shown: Vec<String> = broken.iter().take(5).map(|(id, why)| format!("message {id} ({why})")).collect();
            let more = if broken.len() > 5 { format!(" and {} more", broken.len() - 5) } else { String::new() };
            let count = broken.len();
            return Err(format!("{name}: {count} messages' histories cannot be read back: {}{more}", shown.join(", ")));
        }
        // What its first start would do with the channels' slugs, changing nothing (see `slugs::planned`).
        let moves = crate::slugs::planned(db).await.map_err(|e| format!("{name}: the slugs could not be planned ({e:?})"))?;
        if !moves.is_empty() {
            said.push(format!("{name}: its start would move these channels' slugs: {}", moves.join(", ")));
        }
    }
    Ok(said)
}

/// Keeps the messages and their histories of the workspace `name`'s copy `db` with mentions by id, as its start would
/// (each only if no start did already, see `mentions::convert`, `message_edits::convert`), with who held which handle
/// when as the accounts' copy `accounts` says: a line for each that changes something.
async fn kept_by_id(name: &str, accounts: &Db, db: &Db) -> Result<Vec<String>, String> {
    let mut said = Vec::new();
    let holders = crate::mentions::holders(accounts, db).await.map_err(|e| format!("{name}: who held which handle ({e})"))?;
    let done = async |setting: &str| crate::db::setting(db, setting).await.ok().flatten().is_some();
    if !done(crate::mentions::CONVERTED).await {
        let turned = crate::mentions::convert_in(db, &holders, true).await.map_err(|e| format!("{name}: {e}"))?;
        said.push(format!("{name}: its start would keep {turned} messages' mentions by id"));
    }
    if !done(crate::message_edits::CONVERTED).await {
        let c = crate::message_edits::convert_in(db, &holders, true).await.map_err(|e| format!("{name}: {e}"))?;
        said.push(format!(
            "{name}: its start would keep {} of {} messages' histories with mentions by id: {} would end with a version of \
             Polybius's, {} would be cut short",
            c.changed, c.read, c.by_polybius, c.cut
        ));
    }
    Ok(said)
}

/// `polybius rehearse-migration [--copies FOLDER]`: on the copies in that folder (an update's), else on copies of
/// the data folder's databases, made in it and removed after (a second copy tried before it fails). The installation's
/// signing keys, which tell which handles their parties held (see `handle_history::Sign`), are read in `signing`.
pub async fn run(data: &Path, signing: &Path, words: &[String]) -> mabe::Result<()> {
    let signs = crate::handle_history::signs_in(signing);
    let copies = match words {
        [] => None,
        [flag, folder] if flag == "--copies" => Some(PathBuf::from(folder)),
        _ => mabe::bail!("Usage: polybius rehearse-migration [--copies FOLDER]"),
    };
    let said = match copies {
        Some(folder) => check(&folder, crate::accounts::ACCOUNT_MIGRATIONS, MIGRATIONS, &signs).await,
        None => {
            // (Run by hand from a binary that is not the installed one, the data folder may be `./data`, where there
            // is nothing: say so, rather than fail on the copies' folder.)
            if !data.join(crate::accounts::FILE).is_file() && !data.join("workspaces").is_dir() {
                let shown = data.display();
                mabe::bail!("The migration's rehearsal failed: there is no installation in {shown}: name its data folder with --data");
            }
            remove_old(data);
            let mut outcome = Err(String::new());
            for attempt in 1..=2 {
                let folder = data.join(format!("{PREFIX}{}-{attempt}", std::process::id()));
                outcome = match new_folder(&folder) {
                    Err(e) => Err(format!("the copies' folder could not be made ({e})")),
                    Ok(()) => match copy_installation(data, &folder).await {
                        Ok(_) => check(&folder, crate::accounts::ACCOUNT_MIGRATIONS, MIGRATIONS, &signs).await,
                        Err(e) => Err(format!("the data could not be copied ({e})")),
                    },
                };
                let _ = std::fs::remove_dir_all(&folder);
                if outcome.is_ok() {
                    break;
                }
            }
            outcome
        }
    };
    match said {
        Ok(lines) => {
            for line in lines {
                println!("{line}");
            }
            println!("The migration's rehearsal passed.");
            Ok(())
        }
        Err(problem) => mabe::bail!("The migration's rehearsal failed: {problem}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of the test's own, made anew.
    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("polybius-rehearsal-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    /// An installation one migration behind: its accounts, and the workspace `ada`.
    async fn older_installation(name: &str) -> PathBuf {
        let data = folder(name);
        let workspace = data.join("workspaces/ada");
        std::fs::create_dir_all(&workspace).unwrap();
        drop(Db::open_before(&workspace.join("workspace.db").to_string_lossy(), MIGRATIONS.len()).await.unwrap());
        let accounts = data.join(crate::accounts::FILE);
        drop(Db::open_with(&accounts.to_string_lossy(), crate::accounts::ACCOUNT_MIGRATIONS).await.unwrap());
        data
    }

    /// A folder that holds no installation is refused, saying which, and nothing is made in it.
    #[tokio::test]
    async fn a_folder_without_an_installation_is_refused_plainly() {
        let empty = folder("empty");
        let refused = run(&empty, &empty.join("keys"), &[]).await.unwrap_err().to_string();
        assert!(refused.contains("there is no installation in") && refused.contains("--data"), "{refused}");
        assert_eq!(std::fs::read_dir(&empty).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&empty);
    }

    /// A copy of an older installation is migrated and read through, and the database it was copied from is left as
    /// it was.
    #[tokio::test]
    async fn an_older_installation_is_rehearsed_on_a_copy() {
        let data = older_installation("data").await;
        let copies = data.join(format!("{PREFIX}test"));
        new_folder(&copies).unwrap();
        assert_eq!(copy_installation(&data, &copies).await.unwrap(), 2);
        let said = check(&copies, crate::accounts::ACCOUNT_MIGRATIONS, MIGRATIONS, &[]).await.unwrap();
        assert_eq!(said.len(), 4, "{said:?}");
        assert!(said[0].starts_with("the accounts: at version"), "{said:?}");
        let last = MIGRATIONS.len();
        assert!(said[1].starts_with(&format!("the workspace ada: migrated from version {} to {last}", last - 1)), "{said:?}");

        // The live file was never migrated: it is still one version behind.
        let live = data.join("workspaces/ada/workspace.db");
        let again = Db::rehearse(&live.to_string_lossy(), MIGRATIONS).await.unwrap();
        assert_eq!((again.before, again.after), (last - 1, last));
        // The folder left by a rehearsal cut short goes; the data stays.
        remove_old(&data);
        assert!(!copies.exists() && live.is_file());
        let _ = std::fs::remove_dir_all(&data);
    }

    /// The rehearsal says which channels' slugs a workspace's start would bring in line with their names, and moves none.
    #[tokio::test]
    async fn the_slugs_a_start_would_move_are_said() {
        let data = older_installation("slugs").await;
        let live = data.join("workspaces/ada/workspace.db");
        let insert = "INSERT INTO channels (kind, name, display_name, created_by, created_at) VALUES
                      ('channel', 'fixture-old', 'Fixture new', 1, 0), ('channel', 'fixture-kept-2', 'Fixture kept', 1, 0)";
        Db::open_as_is(&live.to_string_lossy()).await.unwrap().conn().await.execute(insert, ()).await.unwrap();
        let copies = data.join(format!("{PREFIX}test"));
        new_folder(&copies).unwrap();
        copy_installation(&data, &copies).await.unwrap();
        let said = check(&copies, crate::accounts::ACCOUNT_MIGRATIONS, MIGRATIONS, &[]).await.unwrap();
        assert_eq!(said.len(), 5, "{said:?}");
        assert_eq!(said[2], "the workspace ada: its start would keep 0 messages' mentions by id");
        assert_eq!(said[4], "the workspace ada: its start would move these channels' slugs: #fixture-old to #fixture-new");
        let copy = Db::open_as_is(&copies.join(WORKSPACES).join("ada.db").to_string_lossy()).await.unwrap();
        let conn = copy.conn().await;
        let mut rows = conn.query("SELECT name FROM channels ORDER BY id", ()).await.unwrap();
        let mut names = Vec::new();
        while let Some(row) = rows.next().await.unwrap() {
            names.push(row.get::<String>(0).unwrap());
        }
        assert_eq!(names, ["fixture-old", "fixture-kept-2"]);
        drop(rows);
        drop(conn);
        drop(copy);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// The rehearsal runs on the copies what a start does with the data: the messages' mentions and their histories
    /// kept by id, saying how many and how; it fails when a history cannot be read back after, and the live data is
    /// left as it was.
    #[tokio::test]
    async fn a_start_s_conversions_are_rehearsed() {
        use crate::message_edits::delta;
        let data = older_installation("conversions").await;
        let live = data.join("workspaces/ada/workspace.db");
        let fix = delta::to_json(&delta::between("@bo, fix it?", "@bo, fixed it."));
        let write = async |sql: String| {
            Db::open_as_is(&live.to_string_lossy()).await.unwrap().conn().await.execute_batch(&sql).await.unwrap();
        };
        write(format!(
            "INSERT INTO users (username, display_name, role, is_agent, created_at) VALUES ('bo', 'Bo', 'member', 0, 0);
             INSERT INTO messages (id, channel_id, author_id, body, created_at)
             VALUES (1, 1, 1, '@bo, fixed it. Approved.', 0), (2, 1, 1, 'Three.', 0);
             INSERT INTO message_edits (message_id, n, at, change)
             VALUES (1, 0, 0, '@bo, fix it?'), (1, 1, 1000, '{fix}'), (2, 0, 0, 'One.'), (2, 1, 1000, '[100]');"
        ))
        .await;
        let rehearse = async |name: &str| {
            let copies = data.join(format!("{PREFIX}{name}"));
            new_folder(&copies).unwrap();
            copy_installation(&data, &copies).await.unwrap();
            check(&copies, crate::accounts::ACCOUNT_MIGRATIONS, MIGRATIONS, &[]).await
        };
        let said = rehearse("sound").await.unwrap();
        assert_eq!(
            said[2..],
            [
                "the workspace ada: its start would keep 1 messages' mentions by id",
                "the workspace ada: its start would keep 2 of 2 messages' histories with mentions by id: 1 would end with \
                 a version of Polybius's, 1 would be cut short"
            ],
            "{said:?}"
        );
        // A history with no first version, which no start can make whole, fails it.
        write("INSERT INTO messages (id, channel_id, author_id, body, created_at) VALUES (3, 1, 1, 'Lost.', 0);
               INSERT INTO message_edits (message_id, n, at, change) VALUES (3, 1, 1000, '[5]');"
            .to_owned())
        .await;
        let failed = rehearse("broken").await.unwrap_err();
        assert!(failed.contains("1 messages' histories cannot be read back: message 3 (it has no first version)"), "{failed}");
        // The live data was never converted.
        let db = Db::open_as_is(&live.to_string_lossy()).await.unwrap();
        let conn = db.conn().await;
        let mut rows = conn.query("SELECT body FROM messages WHERE id = 1", ()).await.unwrap();
        assert_eq!(rows.next().await.unwrap().unwrap().get::<String>(0).unwrap(), "@bo, fixed it. Approved.");
        drop(rows);
        drop(conn);
        drop(db);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// A migration that fails on the copy fails the rehearsal, naming the database and the migration.
    #[tokio::test]
    async fn a_failing_migration_fails_the_rehearsal() {
        static BROKEN: &[&str] = &["CREATE TABLE things (id INTEGER PRIMARY KEY);", "INSERT INTO nowhere VALUES (1);"];
        let data = folder("broken");
        let workspace = data.join("workspaces/ada");
        std::fs::create_dir_all(&workspace).unwrap();
        // Its first step ran; the second, which fails, has not yet.
        drop(Db::open_with_before(&workspace.join("workspace.db").to_string_lossy(), BROKEN, 2).await.unwrap());
        let copies = data.join(format!("{PREFIX}test"));
        new_folder(&copies).unwrap();
        copy_installation(&data, &copies).await.unwrap();
        let failed = check(&copies, crate::accounts::ACCOUNT_MIGRATIONS, BROKEN, &[]).await.unwrap_err();
        assert!(failed.starts_with("the workspace ada:") && failed.contains("migration 2"), "{failed}");
        let _ = std::fs::remove_dir_all(&data);
    }

    /// The data folder itself, or any folder not marked as a rehearsal's, is refused: its accounts are never migrated.
    #[tokio::test]
    async fn the_data_itself_is_refused() {
        let data = older_installation("live").await;
        let refused = check(&data, crate::accounts::ACCOUNT_MIGRATIONS, MIGRATIONS, &[]).await.unwrap_err();
        assert!(refused.contains("never the data itself"), "{refused}");
        let empty = data.join(format!("{PREFIX}empty"));
        new_folder(&empty).unwrap();
        assert!(check(&empty, crate::accounts::ACCOUNT_MIGRATIONS, MIGRATIONS, &[]).await.is_err());
        assert!(new_folder(&empty).is_err(), "a folder already there is never taken over");
        let _ = std::fs::remove_dir_all(&data);
    }

    /// By hand, it copies the data folder's databases itself, and removes its copies after.
    #[tokio::test]
    async fn by_hand_it_copies_the_data_folder() {
        let data = older_installation("hand").await;
        run(&data, &data.join("keys"), &[]).await.unwrap();
        let left: Vec<_> = std::fs::read_dir(&data)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(PREFIX))
            .collect();
        assert!(left.is_empty());
        let _ = std::fs::remove_dir_all(&data);
    }
}
