//! Importing an agent's old memory file (Claude Code's `CLAUDE.md`, or the copy set aside when it moved to Polybius's
//! memory) into Polybius's: one job of the agent itself, run in parts (the file cut at its lines, about `PART` long
//! each), each a contained Claude Code with no tool but its memory tools, given its part read only in what it is asked.
//! It sorts the part into episodes, facts and skills with `remember`, each as a proposal that whoever may change its
//! audience accepts, or not (the heads in bulk, in the settings; a member, their private ones, from the agent's
//! profile); and says at the end what it left out and what belongs in a channel's own files. Nothing it does reaches a
//! repository or a conversation.
//!
//! Started by a head from the settings, or from the command line (`polybius memory import --agent USERNAME [--file
//! PATH] [--dry-run]`). One import at a time per agent; where it stands is kept (`agent_memory_import_<id>`), and one a
//! restart cut short says so.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, PoisonError},
    time::Duration,
};

use polybius_protocol::{
    OldId, User,
    memory::{MemoryImport, MemoryStatus},
};
use serde_json::Value;

use crate::{AppState, agents::Backend};

/// About how long a part is, in characters.
const PART: usize = 30_000;
/// The largest file imported.
const MAX_FILE: u64 = 2 * 1024 * 1024;
/// How long a part may take.
const PART_TIMEOUT: Duration = Duration::from_secs(40 * 60);

/// The agents whose import runs now.
static RUNNING: LazyLock<Mutex<HashSet<OldId>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

fn key(agent: OldId) -> String {
    format!("agent_memory_import_{agent}")
}

fn running(agent: OldId) -> bool {
    RUNNING.lock().unwrap_or_else(PoisonError::into_inner).contains(&agent)
}

/// The agent `agent`'s latest import, if any. One kept as running that no longer runs was cut short by a restart.
pub async fn status(state: &AppState, agent: OldId) -> Option<MemoryImport> {
    let kept = crate::db::setting(&state.db, &key(agent)).await.ok().flatten()?;
    let mut import: MemoryImport = serde_json::from_str(&kept).ok()?;
    if import.running && !running(agent) {
        import.running = false;
        import.problem.get_or_insert_with(|| "Polybius restarted before it finished: import again to go on.".to_owned());
    }
    Some(import)
}

async fn keep(state: &AppState, agent: OldId, import: &MemoryImport) {
    let kept = serde_json::to_string(import).unwrap_or_default();
    if let Err(e) = crate::db::set_setting(&state.db, &key(agent), Some(&kept)).await {
        tracing::error!("Where the memory import stands could not be kept: {e}");
    }
}

/// A file cut into parts of about `most` characters, at its lines: a part ends before a heading once it is more than
/// half full, and a line longer than a part is a part of its own.
pub fn parts(text: &str, most: usize) -> Vec<String> {
    let mut parts = Vec::new();
    let mut part = String::new();
    for line in text.split_inclusive('\n') {
        let size = part.chars().count();
        let heading = line.starts_with('#');
        if !part.trim().is_empty() && (size + line.chars().count() > most || (heading && size > most / 2)) {
            parts.push(std::mem::take(&mut part));
        }
        part.push_str(line);
    }
    if !part.trim().is_empty() {
        parts.push(part);
    }
    parts
}

/// The file to import: the one given, else the agent's own file set aside, else its own file.
fn file_for(state: &AppState, given: Option<PathBuf>) -> Result<PathBuf, String> {
    match given {
        Some(file) => Ok(file),
        None => super::session::old_file(&state.layout.claude_config())
            .ok_or_else(|| "The agent has no memory file to import.".to_owned()),
    }
}

/// Reads the file to import, whole.
fn read(file: &Path) -> Result<String, String> {
    let meta = std::fs::metadata(file).map_err(|e| format!("{} cannot be read ({e}).", file.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a file.", file.display()));
    }
    if meta.len() > MAX_FILE {
        return Err(format!("{} is larger than 2 MB: cut it first.", file.display()));
    }
    let bytes = std::fs::read(file).map_err(|e| format!("{} cannot be read ({e}).", file.display()))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Starts importing the agent `agent`'s old memory file (`file`, else its own: see `file_for`), for the head `by`, in the
/// background; with `dry_run`, only says what it would do. Answers what it does, in a sentence.
pub async fn start(state: &AppState, agent: &User, by: &User, file: Option<PathBuf>, dry_run: bool) -> Result<String, String> {
    let file = file_for(&crate::agents::state_for(state, agent.id).await, file)?;
    let text = read(&file)?;
    let parts = parts(&text, PART);
    if parts.is_empty() {
        return Err(format!("{} is empty: there is nothing to import.", file.display()));
    }
    let size = crate::cli::size(i64::try_from(text.len()).unwrap_or(i64::MAX));
    let lines = text.lines().count();
    let said = |n: usize| if n == 1 { "1 part".to_owned() } else { format!("{n} parts") };
    if dry_run {
        return Ok(format!(
            "Would import {} ({size}, {lines} lines) in {}: one job of {} at a time, the file read only, with only its \
             memory tools. All it keeps is proposed, for whoever may change each memory's audience to accept, or not.",
            file.display(),
            said(parts.len()),
            agent.display_name
        ));
    }
    let config = crate::agents::config_of(&state.db, agent).await.ok_or("There is no agent to run the import.")?;
    // (In the agent's own folders.)
    let state = &crate::agents::state_for(state, agent.id).await;
    if let Some(problem) = crate::work::unable(state, &config).await {
        return Err(format!("{} cannot run the import: {problem}.", agent.display_name));
    }
    let Backend::ClaudeCode { bin, model, effort } = config.backend.clone() else {
        return Err("Only an agent running on Claude Code can import its file.".into());
    };
    if !RUNNING.lock().unwrap_or_else(PoisonError::into_inner).insert(agent.id) {
        return Err(format!("An import of {}'s memory runs already.", agent.display_name));
    }
    let import = MemoryImport {
        running: true,
        started_at: crate::db::now(),
        finished_at: None,
        parts: u32::try_from(parts.len()).unwrap_or(u32::MAX),
        done: 0,
        proposed: 0,
        notes: Vec::new(),
        problem: None,
    };
    keep(state, agent.id, &import).await;
    tracing::info!("{} imports {}'s memory from {} ({} parts)", by.username, agent.username, file.display(), parts.len());
    let job = Job { state: state.clone(), agent: agent.clone(), by: by.clone(), bin, model, effort, name: config.name.clone() };
    let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let count = parts.len();
    tokio::spawn(async move {
        job.run(&name, parts, import).await;
        RUNNING.lock().unwrap_or_else(PoisonError::into_inner).remove(&job.agent.id);
    });
    Ok(format!(
        "The import of {} ({size}) started, in {}: {} sorts it into proposals, which the heads see in its settings, at the end of its profile: \
         Memory (and each person their private ones, on {}'s profile).",
        file.display(),
        said(count),
        agent.display_name,
        agent.display_name
    ))
}

/// An import under way.
struct Job {
    state: AppState,
    agent: User,
    by: User,
    bin: String,
    model: Option<String>,
    effort: Option<String>,
    /// The agent's name, as it is told.
    name: String,
}

impl Job {
    /// Runs each part in turn, keeping where it stands; stops at the first that fails.
    async fn run(&self, file: &str, parts: Vec<String>, mut import: MemoryImport) {
        let count = parts.len();
        for (at, part) in parts.into_iter().enumerate() {
            let done = self.part(file, at + 1, count, &part).await;
            import.proposed = self.proposed(import.started_at).await;
            match done {
                Ok(said) => {
                    import.done += 1;
                    if !said.trim().is_empty() {
                        import.notes.push(format!("Part {} of {count}: {}", at + 1, said.trim()));
                    }
                }
                Err(problem) => {
                    tracing::warn!("The import of {}'s memory stopped at part {}: {problem}", self.agent.username, at + 1);
                    import.problem = Some(format!("Part {} of {count} failed: {problem}", at + 1));
                    break;
                }
            }
            keep(&self.state, self.agent.id, &import).await;
        }
        import.running = false;
        import.finished_at = Some(crate::db::now());
        keep(&self.state, self.agent.id, &import).await;
        tracing::info!("The import of {}'s memory ended: {} proposals", self.agent.username, import.proposed);
    }

    /// How many proposals the import made since it began.
    async fn proposed(&self, since: i64) -> u32 {
        let memories = super::of_agent(&self.state.db, self.agent.id).await.unwrap_or_default();
        let made =
            memories.iter().filter(|m| m.imported && m.status == MemoryStatus::Proposed && m.created_at >= since).count();
        u32::try_from(made).unwrap_or(u32::MAX)
    }

    /// One part: a contained Claude Code with only the memory tools, the part in what it is asked. Answers what the agent
    /// said at its end.
    async fn part(&self, file: &str, at: usize, of: usize, part: &str) -> Result<String, String> {
        let caller = crate::agent_tools::Caller {
            asker: self.by.clone(),
            agent: self.agent.clone(),
            folders: crate::agent_tools::Folders::default(),
            place: None,
            request: None,
        };
        let tools = crate::agent_tools::Tools::open(&self.state, caller)?.importing();
        let (name, server) = crate::agent_tools::server_with(false, crate::agent_tools::Offered::MemoryOnly);
        let mcp = serde_json::json!({ "mcpServers": { name: server } }).to_string();
        let system = system(&self.name, &self.agent.username);
        let mut args: Vec<String> = [
            "-p",
            "--output-format",
            "json",
            "--tools",
            "",
            "--strict-mcp-config",
            "--no-session-persistence",
            "--setting-sources",
            "project",
            "--allowedTools",
        ]
        .map(str::to_owned)
        .to_vec();
        args.extend([
            crate::harness::claude_code::allowed_tools(),
            "--mcp-config".into(),
            mcp,
            "--system-prompt".into(),
            system,
        ]);
        if let Some(model) = &self.model {
            args.extend(["--model".into(), model.clone()]);
        }
        if let Some(effort) = &self.effort {
            args.extend(["--effort".into(), effort.clone()]);
        }
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let mut command =
            crate::work::claude_for_memory_import(&self.bin, &self.state.layout, &self.agent.username, &tools, &args)?;
        let mut child = command.spawn().map_err(|e| format!("Claude Code could not be started: {e}"))?;
        let prompt = asked(&self.by.display_name, file, at, of, part);
        if let Some(mut stdin) = child.stdin.take() {
            tokio::spawn(async move {
                use tokio::io::AsyncWriteExt;
                let _ = stdin.write_all(prompt.as_bytes()).await;
            });
        }
        let output = tokio::time::timeout(PART_TIMEOUT, child.wait_with_output())
            .await
            .map_err(|_| "it took too long".to_owned())?
            .map_err(|e| format!("Claude Code failed: {e}"))?;
        drop(tools);
        match serde_json::from_slice::<Value>(&output.stdout).ok() {
            Some(result) if result["is_error"] != true && output.status.success() => {
                Ok(result["result"].as_str().unwrap_or_default().to_owned())
            }
            Some(result) => {
                Err(format!("Claude Code answered with an error: {}", result["result"].as_str().unwrap_or("unknown")))
            }
            None => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                Err(format!("Claude Code failed: {}", stderr.lines().last().unwrap_or("no output")))
            }
        }
    }
}

/// What the agent is told for an import.
fn system(name: &str, username: &str) -> String {
    format!(
        "You are {name} (@{username}), an agent of a team's workspace in Polybius. Polybius now keeps your memory in its \
         database, shared out by audience, and this job moves your old memory file into it. The file is given to you in \
         parts, read only, in what you are asked. You have no tool but your memory tools (`remember`, `recall`, \
         `memory_core`), and what you remember here is proposed: whoever may change each memory's audience accepts it, \
         or not. Never put a credential, token or key in your memory."
    )
}

/// What the agent is asked for one part of the file.
fn asked(by: &str, file: &str, at: usize, of: usize, part: &str) -> String {
    format!(
        "Here is part {at} of {of} of your old memory file ({file}), as it is, between the lines.\n\n-----\n{part}\n-----\n\n\
         Sort what is still worth knowing in it into your memory with `remember`, one memory for each thing:\n\
         - a fact: what is true now, under a key that names it (`polybius.release.status`, `ada.language`); one fact \
         per thing, the latest state only;\n\
         - an episode: what happened, in a sentence or two, with its date, who and where;\n\
         - a skill: how something is done here, under a short slug as its key, as Markdown steps.\n\
         Give each its audience: `workspace` (what anyone in the workspace may know), `#channel` (what concerns one \
         channel's project), `@username` (what is that person's alone: their preferences, what they told you in \
         private), or `agent` (your own ways of working: tools, habits). Give `about` (@username) when it is about \
         someone. Pin only the few facts you need in every conversation. Before you keep something, `recall` whether an \
         earlier part has it already, and leave out what is out of date or only history no one needs. What belongs in a \
         channel's own notes (a project's log, its running state) is not memory: leave it out too. {by} started this \
         import.\n\n\
         When you are done with this part, end with a short list, nothing else: what you left out and why, and what \
         should move to which channel's files."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_cut_at_its_lines_and_before_headings() {
        let text = "# One\na line\nanother line\n## Two\nmore\n";
        assert_eq!(parts(text, 1000), [text.to_owned()], "small enough: one part");
        let cut = parts(text, 30);
        assert_eq!(cut, ["# One\na line\nanother line\n", "## Two\nmore\n"]);
        assert_eq!(cut.concat(), text, "nothing lost");
        let long = format!("{}\nshort\n", "x".repeat(50));
        assert_eq!(parts(&long, 20), [format!("{}\n", "x".repeat(50)), "short\n".to_owned()]);
        assert!(parts("  \n\n", 10).is_empty());
    }

    #[tokio::test]
    async fn a_dry_run_says_what_it_would_do_and_nothing_runs() {
        let (state, data, users) = crate::agent_tools::tests::workspace("memory-import-dry").await;
        let file = data.join("CLAUDE.md");
        std::fs::write(&file, "# Memory\n- Bo prefers French.\n").unwrap();
        let said = start(&state, &users[3], &users[0], Some(file.clone()), true).await.unwrap();
        assert!(said.starts_with(&format!("Would import {}", file.display())), "{said}");
        assert!(said.contains("in 1 part"));
        assert!(status(&state, users[3].id).await.is_none());
        let missing = start(&state, &users[3], &users[0], Some(data.join("none.md")), true).await;
        assert!(missing.is_err());
    }

    #[tokio::test]
    async fn an_import_a_restart_cut_short_says_so() {
        let (state, _data, users) = crate::agent_tools::tests::workspace("memory-import-cut").await;
        let agent = users[3].id;
        let cut = MemoryImport {
            running: true,
            started_at: 1,
            finished_at: None,
            parts: 3,
            done: 1,
            proposed: 12,
            notes: Vec::new(),
            problem: None,
        };
        keep(&state, agent, &cut).await;
        let now = status(&state, agent).await.unwrap();
        assert!(!now.running && now.problem.unwrap().contains("restarted"));
    }
}
