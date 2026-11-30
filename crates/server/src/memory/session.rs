//! Where an agent's memory comes from, and how it reaches a session. The heads choose it for each agent in the settings
//! (`agent_memory_<id>`): **Polybius's**, or **the agent's own file**, as before (Claude Code's `CLAUDE.md` in the
//! agent's folder, which it reads at each start and writes itself). The agents there were when this memory came keep
//! their own file until a head moves them; a new agent starts on Polybius's.
//!
//! On Polybius's, each session gets its core (see `core_text`), written into the place's own sessions folder and bound
//! read only where Claude Code reads its memory (`View::with_memory`), with the memory tools listed. Moving an agent to
//! Polybius's memory sets its own file aside, beside it, as `CLAUDE.md.before-memory` (never overwritten: a second one
//! is named with the time), and it is shown empty to its sessions from then on, so what it held reaches no one through
//! them; an import reads it (see `import`). Moving it back puts the file back, if nothing took its place meanwhile.

use std::path::{Path, PathBuf};

use polybius_protocol::{Channel, User, memory::MemoryCore};

use crate::{AppState, error::ApiResult, jobs::Place};

/// Claude Code's memory file, in its folder.
pub const FILE: &str = "CLAUDE.md";
/// The agent's own file, once set aside.
pub const OLD: &str = "CLAUDE.md.before-memory";
/// The core written for a place's sessions, in its own sessions folder.
const CORE: &str = "memory-core.md";

fn key(agent: polybius_protocol::Id) -> String {
    format!("agent_memory_{agent}")
}

/// Whether the agent `agent`'s memory is Polybius's (not its own file).
pub async fn polybius(state: &AppState, agent: polybius_protocol::Id) -> bool {
    let kept = crate::db::setting(&state.db, &key(agent)).await.ok().flatten();
    kept.as_deref() != Some("own")
}

/// The agent's own memory file, where Claude Code reads it on the server.
pub fn own_file(config: &Path) -> PathBuf {
    config.join(FILE)
}

/// How large the agent's own memory file is, in bytes, if it has one.
pub fn own_file_size(config: &Path) -> Option<u64> {
    std::fs::metadata(own_file(config)).ok().filter(std::fs::Metadata::is_file).map(|m| m.len())
}

/// What an agent whose memory is its own file is told of it (`shown`: its folder, as its container shows it; `size`:
/// how large the file is): that it reads it at each start, and, once it is large, that it costs every turn.
pub fn own_file_told(shown: &Path, size: Option<u64>) -> String {
    let mut told = format!(
        "Your memory, the same in every conversation, is {}/{FILE}, read at each start: add to it, briefly, what you \
         should remember (decisions, how the team works, where each project stands).",
        shown.display()
    );
    if let Some(size) = size.filter(|s| *s >= polybius_protocol::memory::LARGE_MEMORY_FILE) {
        told.push_str(&format!(
            " It is {} KB now, and read whole into every session and each of its turns: keep in it only what every \
             session needs, move the rest into files of your home that you read when you need them, and tell a head that \
             Polybius's memory (your settings, at the end of your profile: Memory) would give each session a short core instead.",
            size.div_ceil(1024)
        ));
    }
    told
}

/// The agent's own files set aside, oldest first (`CLAUDE.md.before-memory`, then each named with its time).
pub fn set_aside_files(config: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(config) else { return Vec::new() };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(OLD))
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.path())
        .collect();
    // (The first one has no time; those after it are named in order.)
    files.sort_by_key(|p| (p.file_name().is_some_and(|n| n != OLD), p.clone()));
    files
}

/// Whether a file holds anything.
fn holds(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0)
}

/// The file an import reads when none is given: the agent's own file set aside, else its own file if it holds
/// anything.
pub fn old_file(config: &Path) -> Option<PathBuf> {
    let aside = config.join(OLD);
    if holds(&aside) {
        return Some(aside);
    }
    let own = own_file(config);
    holds(&own).then_some(own)
}

/// Sets the agent's own file aside, if it holds anything: as `CLAUDE.md.before-memory`, or, if that is taken, with the
/// time (`at`, as `20261117-093000`). Answers where it went.
fn set_aside(config: &Path, at: &str) -> std::io::Result<Option<PathBuf>> {
    let own = own_file(config);
    if !holds(&own) {
        return Ok(None);
    }
    let first = config.join(OLD);
    let to = if std::fs::symlink_metadata(&first).is_err() { first } else { config.join(format!("{OLD}-{at}")) };
    std::fs::rename(&own, &to)?;
    Ok(Some(to))
}

/// Puts the agent's own file back, if nothing took its place (its file is missing or empty). Whether it did.
fn put_back(config: &Path) -> std::io::Result<bool> {
    let (own, aside) = (own_file(config), config.join(OLD));
    if holds(&own) || !holds(&aside) {
        return Ok(false);
    }
    std::fs::rename(&aside, &own)?;
    Ok(true)
}

/// A time as a file's name carries it: `20261117-093000`, in UTC.
fn stamp(ms: i64) -> String {
    crate::db::utc(ms).replace(['-', ':'], "").replace(' ', "-")
}

/// A head (`by`) moves the agent `agent` to Polybius's memory (`polybius`), or back to its own file. Its own file is set
/// aside, or put back, at once (see the module's notes).
pub async fn set(state: &AppState, agent: &User, polybius: bool, by: &User) -> ApiResult<()> {
    crate::db::set_setting(&state.db, &key(agent.id), Some(if polybius { "polybius" } else { "own" })).await?;
    // (In the agent's own folders.)
    let config = crate::agents::state_for(state, agent.id).await.layout.claude_config();
    if polybius {
        match set_aside(&config, &stamp(crate::db::now())) {
            Ok(Some(to)) => tracing::info!("The agent's own memory file was set aside as {}", to.display()),
            Ok(None) => {}
            Err(e) => tracing::error!("The agent's own memory file could not be set aside: {e}"),
        }
    } else if let Err(e) = put_back(&config) {
        tracing::error!("The agent's own memory file could not be put back: {e}");
    }
    let now = if polybius { "Polybius's" } else { "its own file" };
    tracing::info!("{} moved the memory of {} to {now}", by.username, agent.username);
    Ok(())
}

/// What a session of an agent on Polybius's memory is given: its core, on the server, and its own files set aside (in
/// its folder, by name), to be shown empty.
pub struct ForSession {
    pub core: PathBuf,
    pub hidden: Vec<String>,
}

/// The core of the agent `agent`'s memory for a session working for `asker` in `channel` (at `place`), as it stands
/// now (`private_shown`: with `asker`'s private memories, which only they and the agent working for them see).
pub async fn core_for(
    state: &AppState,
    agent: &User,
    asker: &User,
    place: Option<(&Channel, Option<polybius_protocol::Id>)>,
    private_shown: bool,
) -> ApiResult<MemoryCore> {
    let memories = super::of_agent(&state.db, agent.id).await?;
    let users = crate::auth::all_users(&state.db).await?;
    let viewer = super::Viewer::of(&state.db, asker).await?;
    Ok(super::core_text::render(&super::core_text::Given {
        asker,
        viewer: &viewer,
        place,
        memories: &memories,
        users: &users,
        now: crate::db::now(),
        private_shown,
    }))
}

/// Gets a session of `agent` working for `asker` in `channel` (at `place`) its memory, when it is Polybius's: the core
/// written into the place's own sessions folder. None when the agent keeps its own file, or the core could not be
/// written (its session then starts without it).
pub async fn for_session(state: &AppState, agent: &User, asker: &User, channel: &Channel, place: Place) -> Option<ForSession> {
    if !polybius(state, agent.id).await {
        return None;
    }
    let core = match core_for(state, agent, asker, Some((channel, place.1)), true).await {
        Ok(core) => core,
        Err(e) => {
            tracing::error!("The agent's memory could not be read for its session: {e}");
            return None;
        }
    };
    let path = state.layout.session(place).join(CORE);
    let written = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&path, &core.text));
    if let Err(e) = written {
        tracing::error!("The core of the agent's memory could not be written ({}): {e}", path.display());
        return None;
    }
    let hidden = set_aside_files(&state.layout.claude_config())
        .iter()
        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .collect();
    Some(ForSession { core: path, hidden })
}

/// Gets the agent `agent`'s one session its memory, when it is Polybius's: the core as the agent itself recalls it
/// (the workspace's, those of the channels it is in, its own), whoever asks it next, written into its session's own
/// folder. What is private to a person is recalled for them, with `recall`, as their requests come. None when the agent
/// keeps its own file, or the core could not be written (its session then starts without it).
pub async fn for_agent(state: &AppState, agent: &User) -> Option<ForSession> {
    if !polybius(state, agent.id).await {
        return None;
    }
    let core = match core_for(state, agent, agent, None, false).await {
        Ok(core) => core,
        Err(e) => {
            tracing::error!("The agent's memory could not be read for its session: {e}");
            return None;
        }
    };
    let path = state.layout.agent_session().join(CORE);
    let written = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&path, &core.text));
    if let Err(e) = written {
        tracing::error!("The core of the agent's memory could not be written ({}): {e}", path.display());
        return None;
    }
    let hidden = set_aside_files(&state.layout.claude_config())
        .iter()
        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .collect();
    Some(ForSession { core: path, hidden })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("polybius-memory-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn an_agent_is_told_when_its_own_file_grows_large() {
        let config = folder("own-size");
        let shown = Path::new("/home/agent/.claude");
        // No file, or a small one: where it is, and how to keep it.
        assert_eq!(own_file_size(&config), None);
        std::fs::write(own_file(&config), "Short notes.").unwrap();
        assert_eq!(own_file_size(&config), Some(12));
        let told = own_file_told(shown, own_file_size(&config));
        assert!(told.starts_with("Your memory, the same in every conversation, is /home/agent/.claude/CLAUDE.md"), "{told}");
        assert!(!told.contains("KB"), "{told}");
        // Large: how large, what it costs, and what to do.
        let large = polybius_protocol::memory::LARGE_MEMORY_FILE + 100;
        std::fs::write(own_file(&config), "x".repeat(usize::try_from(large).unwrap())).unwrap();
        let told = own_file_told(shown, own_file_size(&config));
        assert!(told.contains("It is 33 KB now, and read whole into every session and each of its turns"), "{told}");
        assert!(told.contains("Polybius's memory (your settings, at the end of your profile: Memory)"), "{told}");
        let _ = std::fs::remove_dir_all(&config);
    }

    #[test]
    fn the_switch_keeps_the_old_file_and_puts_it_back() {
        let config = folder("switch");
        std::fs::write(own_file(&config), "My notes.").unwrap();
        // Moved to Polybius's: the file is set aside, whole.
        assert_eq!(set_aside(&config, "20261117-090000").unwrap(), Some(config.join(OLD)));
        assert!(!own_file(&config).exists());
        assert_eq!(std::fs::read_to_string(config.join(OLD)).unwrap(), "My notes.");
        assert_eq!(old_file(&config), Some(config.join(OLD)));
        // Something written there meanwhile is never lost: set aside again, it goes beside the first.
        std::fs::write(own_file(&config), "Later notes.").unwrap();
        assert_eq!(set_aside(&config, "20261117-100000").unwrap(), Some(config.join(format!("{OLD}-20261117-100000"))));
        assert_eq!(std::fs::read_to_string(config.join(OLD)).unwrap(), "My notes.");
        assert_eq!(set_aside_files(&config), [config.join(OLD), config.join(format!("{OLD}-20261117-100000"))]);
        // Back to its own file: put back, if nothing took its place (an empty file, as a session's leaves, did not).
        std::fs::write(own_file(&config), "").unwrap();
        assert!(put_back(&config).unwrap());
        assert_eq!(std::fs::read_to_string(own_file(&config)).unwrap(), "My notes.");
        // A file that holds something is never put back over.
        std::fs::write(config.join(OLD), "Other notes.").unwrap();
        assert!(!put_back(&config).unwrap());
        assert_eq!(std::fs::read_to_string(own_file(&config)).unwrap(), "My notes.");
        // Nothing to set aside: nothing moves.
        let empty = folder("switch-empty");
        assert_eq!(set_aside(&empty, "x").unwrap(), None);
        assert_eq!(old_file(&empty), None);
    }

    #[test]
    fn a_files_time_is_its_name() {
        assert_eq!(stamp(1_794_906_000_000), "20261117-090000");
    }

    #[tokio::test]
    async fn new_agents_start_on_polybius_and_the_ones_before_on_their_own_file() {
        let (state, _data, users) = crate::agent_tools::tests::workspace("memory-switch").await;
        let agent = &users[3];
        assert!(polybius(&state, agent.id).await, "an agent made after the migration");
        let data = std::env::temp_dir().join(format!("polybius-memory-{}-older", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let path = data.join("workspace.db");
        let older = crate::db::Db::open_before(path.to_str().unwrap(), 34).await.unwrap();
        older
            .conn()
            .await
            .execute(
                "INSERT INTO users (username, display_name, password_hash, is_agent, created_at) VALUES ('claude', 'Claude', '!', 1, 0)",
                (),
            )
            .await
            .unwrap();
        drop(older);
        let db = crate::db::Db::open(path.to_str().unwrap()).await.unwrap();
        assert_eq!(crate::db::setting(&db, "agent_memory_1").await.unwrap().as_deref(), Some("own"));
    }
}
