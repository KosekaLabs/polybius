//! The migration's rehearsal (`polybius rehearse-migration`): before a new version goes live, it is started on a copy
//! of the real data, never on the data itself, to see that it reads and migrates it. Each database of the installation
//! (its accounts, and every workspace's) is copied into a folder of its own, opened by the new version's code, brought
//! to its schema and read through, table by table (`Db::rehearse`); then the copies go. An update runs it on the new
//! binary with copies it made itself, each taken whole while its database is held (see `deploy`); run by hand, it
//! copies the data folder's files itself, and tries once more before failing, as the server may have been writing
//! one while it was copied.

use std::{
    io,
    path::{Path, PathBuf},
};

use crate::db::{Db, MIGRATIONS};

/// The accounts' copy in a rehearsal's folder; each workspace's is `workspaces/<its folder>.db`.
pub const ACCOUNTS: &str = "accounts.db";
pub const WORKSPACES: &str = "workspaces";

/// Copies a database's files (the file, its log and its index, those there are) to `to`, named as it is with
/// `-wal` and `-shm` beside it.
pub fn copy_database(from: &Path, to: &Path) -> io::Result<()> {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::copy(from, to)?;
    for end in ["-wal", "-shm"] {
        let (from, to) = (with_end(from, end), with_end(to, end));
        if from.is_file() {
            std::fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

fn with_end(path: &Path, end: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(end);
    PathBuf::from(name)
}

/// A folder only the server's user reads (the copies hold the workspaces' secrets), made anew.
pub fn private_folder(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
}

/// Copies the databases of the installation in the data folder `data` (its `accounts.db`, and every
/// `workspaces/<folder>/workspace.db`) into `into`: how many.
pub fn copy_installation(data: &Path, into: &Path) -> io::Result<usize> {
    let mut copied = 0;
    let accounts = data.join(crate::accounts::FILE);
    if accounts.is_file() {
        copy_database(&accounts, &into.join(ACCOUNTS))?;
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
            copy_database(&database, &into.join(WORKSPACES).join(format!("{}.db", name.to_string_lossy())))?;
            copied += 1;
        }
    }
    Ok(copied)
}

/// Rehearses the migration on the copies in `folder`: a line for each database, or why one failed.
pub async fn check(folder: &Path) -> Result<Vec<String>, String> {
    let mut databases = Vec::new();
    let accounts = folder.join(ACCOUNTS);
    if accounts.is_file() {
        databases.push(("the accounts".to_owned(), accounts, crate::accounts::ACCOUNT_MIGRATIONS));
    }
    let mut workspaces: Vec<_> = std::fs::read_dir(folder.join(WORKSPACES))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "db"))
        .collect();
    workspaces.sort();
    for path in workspaces {
        let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        databases.push((format!("the workspace {name}"), path, MIGRATIONS));
    }
    if databases.is_empty() {
        return Err(format!("there is no database to rehearse in {}", folder.display()));
    }
    let mut said = Vec::new();
    for (name, path, migrations) in databases {
        let done = Db::rehearse(&path.to_string_lossy(), migrations).await.map_err(|e| format!("{name}: {e:#}"))?;
        let migrated = if done.before == done.after {
            format!("at version {}, nothing to migrate", done.after)
        } else {
            format!("migrated from version {} to {}", done.before, done.after)
        };
        said.push(format!("{name}: {migrated}, {} tables and {} rows read", done.tables, done.rows));
    }
    Ok(said)
}

/// `polybius rehearse-migration [--copies FOLDER]`: on the copies in that folder (an update's), else on copies of
/// the data folder's databases, made here and removed after (a second copy tried before it fails).
pub async fn run(data: &Path, words: &[String]) -> mabe::Result<()> {
    let copies = match words {
        [] => None,
        [flag, folder] if flag == "--copies" => Some(PathBuf::from(folder)),
        _ => mabe::bail!("Usage: polybius rehearse-migration [--copies FOLDER]"),
    };
    let said = match copies {
        Some(folder) => check(&folder).await,
        None => {
            let mut outcome = Err(String::new());
            for attempt in 1..=2 {
                let folder = std::env::temp_dir().join(format!("polybius-rehearsal-{}-{attempt}", std::process::id()));
                let _ = std::fs::remove_dir_all(&folder);
                outcome = match private_folder(&folder).and_then(|()| copy_installation(data, &folder)) {
                    Ok(_) => check(&folder).await,
                    Err(e) => Err(format!("the data could not be copied ({e})")),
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

    /// A copy of an older installation is migrated and read through, and the database it was copied from is left as
    /// it was.
    #[tokio::test]
    async fn an_older_installation_is_rehearsed_on_a_copy() {
        let data = folder("data");
        let workspace = data.join("workspaces/ada");
        std::fs::create_dir_all(&workspace).unwrap();
        let live = workspace.join("workspace.db");
        let older = Db::open_before(&live.to_string_lossy(), MIGRATIONS.len()).await.unwrap();
        drop(older);
        let accounts = data.join(crate::accounts::FILE);
        drop(Db::open_with(&accounts.to_string_lossy(), crate::accounts::ACCOUNT_MIGRATIONS).await.unwrap());

        let copies = folder("copies");
        assert_eq!(copy_installation(&data, &copies).unwrap(), 2);
        let said = check(&copies).await.unwrap();
        assert_eq!(said.len(), 2, "{said:?}");
        assert!(said[0].starts_with("the accounts: at version"), "{said:?}");
        let last = MIGRATIONS.len();
        assert!(said[1].starts_with(&format!("the workspace ada: migrated from version {} to {last}", last - 1)), "{said:?}");

        // The live file was never migrated: it is still one version behind.
        let again = Db::rehearse(&live.to_string_lossy(), MIGRATIONS).await.unwrap();
        assert_eq!((again.before, again.after), (last - 1, last));
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&copies);
    }

    /// A folder with no database fails, rather than passing with nothing checked.
    #[tokio::test]
    async fn nothing_to_rehearse_fails() {
        let empty = folder("empty");
        assert!(check(&empty).await.is_err());
        let _ = std::fs::remove_dir_all(&empty);
    }
}
