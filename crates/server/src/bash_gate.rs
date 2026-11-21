//! No command ever blocks an agent (Amon, 2026-11-20): what an agent runs that is not instant runs in the background,
//! so it is never stuck waiting on it, and answers whoever writes to it meanwhile. Polybius sees to it before each of
//! its shell commands: Claude Code runs this very program first (`polybius bash-gate SOCKET`, a `PreToolUse` hook on
//! its shell tool that Polybius sets in its settings, see `harness::claude_code::settings`), which judges the command
//! (`judge`) and answers Claude Code with the command as it is to run:
//!
//! - one the agent already sends to the background goes as it is;
//! - one known to take long (a build, tests, an install, a clone, a download, a server or a watcher) and every wait (a
//!   `sleep` of more than a moment, a loop that waits, a `tail -f`) goes to the background by itself: the agent is not
//!   refused and loses no turn, and Claude Code tells it when the command ends;
//! - every other one runs in the foreground, under a ceiling (30 seconds unless a head set another for the agent in
//!   Settings → Agents, `agent_bash_ceiling_{agent}`, asked from the server over the work's socket): past it, Claude
//!   Code stops waiting.
//!
//! The judgement reads the command's words, never runs it: each simple command of it (split at `;`, `&&`, `||`, `|`,
//! `&`, new lines and brackets), past its variables (`A=b`) and wrappers (`nice -n 19`, `timeout 60`, `env`, `time`…).
//! What it does not know runs under the ceiling, which bounds whatever it misses.

use std::{
    collections::HashMap,
    io::{BufRead, Read, Write},
    path::PathBuf,
    sync::{LazyLock, Mutex, PoisonError},
    time::Duration,
};

use axum::{
    Json,
    extract::{Path, State},
};
use polybius_protocol::{BASH_CEILING_SECONDS, BashCeiling, DEFAULT_BASH_CEILING_SECONDS, Id, User};
use serde_json::{Value, json};

use crate::{
    AppState,
    auth::CurrentUser,
    error::{ApiError, ApiResult},
    harness::BackgroundTask,
    jobs::Seat,
};

/// The longest a foreground command runs, unless a head set another for the agent: 30 seconds.
pub const CEILING_MS: u64 = DEFAULT_BASH_CEILING_SECONDS as u64 * 1000;
/// How long Claude Code runs a foreground command when the agent says nothing: 2 minutes.
const HARNESS_DEFAULT_MS: u64 = 120_000;
/// A `sleep` this long or shorter (in seconds) stays in the foreground.
const SHORT_SLEEP: f64 = 2.0;

fn key(agent: Id) -> String {
    format!("agent_bash_ceiling_{agent}")
}

/// The ceiling on `agent`'s foreground commands, in seconds.
pub async fn ceiling_seconds(state: &AppState, agent: Id) -> u32 {
    let kept = crate::db::setting(&state.db, &key(agent)).await.ok().flatten();
    kept.and_then(|n| n.parse::<u32>().ok())
        .filter(|n| BASH_CEILING_SECONDS.contains(n))
        .unwrap_or(DEFAULT_BASH_CEILING_SECONDS)
}

/// What the server answers the gate over the work's socket: the agent's ceiling, in milliseconds.
pub async fn decide(state: &AppState, agent: Id) -> Value {
    json!({ "ok": true, "ceiling_ms": u64::from(ceiling_seconds(state, agent).await) * 1000 })
}

/// The agent `id`, for a head: refused to anyone else, not found if it is not an agent.
async fn agent_for(state: &AppState, me: &User, id: Id) -> ApiResult<User> {
    crate::access::require_role(me, polybius_protocol::access::Act::ManageAgent)?;
    // (Not one a head removed.)
    crate::agents::agent_by_id(state, id).await
}

/// `GET /api/agents/{id}/bash-ceiling`: the longest one of an agent's shell commands runs in the foreground (a head
/// only).
pub async fn view(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
) -> ApiResult<Json<BashCeiling>> {
    let agent = agent_for(&state, &me, id).await?;
    Ok(Json(BashCeiling { seconds: ceiling_seconds(&state, agent.id).await }))
}

/// `PUT /api/agents/{id}/bash-ceiling`: a head sets it, one of the ceilings offered. It applies to the agent's next
/// command.
pub async fn edit(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Id>,
    Json(form): Json<BashCeiling>,
) -> ApiResult<Json<BashCeiling>> {
    let agent = agent_for(&state, &me, id).await?;
    if !BASH_CEILING_SECONDS.contains(&form.seconds) {
        return Err(ApiError::BadRequest("A command's ceiling is one of those offered, from 10 seconds to 10 minutes.".into()));
    }
    crate::db::set_setting(&state.db, &key(agent.id), Some(&form.seconds.to_string())).await?;
    tracing::info!("{} set the foreground ceiling of {} to {} s", me.username, agent.username, form.seconds);
    Ok(Json(BashCeiling { seconds: ceiling_seconds(&state, agent.id).await }))
}

/// What the agent is told as a turn begins in `seat`: the commands of its own that still run there in the background
/// (what each is for, and for how long), so it keeps track of them and stops what is dead; and, once, those its last
/// session there had running when it ended, cut with it.
pub fn still_running(seat: Seat) -> Option<String> {
    let now = crate::db::now();
    let running = still_running_at(&crate::subagents::tasks_in(seat), now);
    let cut = cut_told(&take_cut(seat), now);
    let told: Vec<String> = [running, cut].into_iter().flatten().collect();
    (!told.is_empty()).then(|| told.join("\n\n"))
}

/// Commands, in words: `"Run the tests" (12 minutes), "a command" (3 hours)`; none if there are none (subagents are
/// told otherwise).
fn listed(tasks: &[(BackgroundTask, i64)], now: i64) -> Option<String> {
    let listed: Vec<String> = tasks
        .iter()
        .filter(|(task, _)| task.kind != "local_agent")
        .map(|(task, since)| {
            let what = if task.description.is_empty() { "a command" } else { task.description.as_str() };
            let minutes = (now - since).max(0) / 60_000;
            let long = match minutes {
                0 => "under a minute".to_owned(),
                1 => "1 minute".to_owned(),
                m if m < 120 => format!("{m} minutes"),
                m => format!("{} hours", m / 60),
            };
            format!("\"{what}\" ({long})")
        })
        .collect();
    (!listed.is_empty()).then(|| listed.join(", "))
}

fn still_running_at(tasks: &[(BackgroundTask, i64)], now: i64) -> Option<String> {
    listed(tasks, now).map(|listed| {
        format!(
            "Still running in the background here: {listed}. You are told when each ends; stop what is dead or no \
             longer needed."
        )
    })
}

fn cut_told(tasks: &[(BackgroundTask, i64)], now: i64) -> Option<String> {
    listed(tasks, now).map(|listed| {
        format!(
            "Your last session here ended while these commands ran in the background, and they were cut with it (for \
             how long they had run): {listed}. Start again what is still needed: a `job` outlives a session."
        )
    })
}

/// The commands each place's last session had running in the background when it ended, with when each began: told
/// once, as its next turn begins there. (Kept in memory: a restart takes its sessions back whole, see `keeper`.)
type Cut = HashMap<Seat, Vec<(BackgroundTask, i64)>>;
static CUT: LazyLock<Mutex<Cut>> = LazyLock::new(Mutex::default);

fn cut_kept() -> std::sync::MutexGuard<'static, Cut> {
    CUT.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The session in `seat` ended with these background tasks listed: its commands among them were cut with it.
pub fn cut(seat: Seat, tasks: Vec<(BackgroundTask, i64)>) {
    let commands: Vec<_> = tasks.into_iter().filter(|(task, _)| task.kind != "local_agent").collect();
    if !commands.is_empty() {
        cut_kept().entry(seat).or_default().extend(commands);
    }
}

fn take_cut(seat: Seat) -> Vec<(BackgroundTask, i64)> {
    cut_kept().remove(&seat).unwrap_or_default()
}

/// How long a command running in the background may print nothing before the agent is told: 15 minutes.
const QUIET: Duration = Duration::from_secs(15 * 60);
/// The file, in a session's folder of command outputs, that keeps which quiet commands it was told of (each with its
/// output's time then), so it is told once for each quiet spell.
const QUIET_KEPT: &str = ".polybius-quiet";

/// What the hook after each tool (`whereabouts::tool_time`, in the agent's container) adds to its context: the
/// commands of its session (`session_id` in the hook's input) running in the background that have printed nothing for
/// `QUIET`, each told once until it prints again. A command runs while a process of the container writes its output
/// (Claude Code points each background command's output at `…/<session>/tasks/<id>.output`); its output's time says
/// when it last printed.
pub fn quiet_note(hook: &Value) -> Option<String> {
    let session = hook["session_id"].as_str().filter(|s| !s.is_empty() && !s.contains('/'))?;
    let running = running_outputs(std::path::Path::new("/proc"), session);
    quiet_in(&running, std::time::SystemTime::now())
}

/// The output files of the commands of `session` running now, as the processes under `proc` write them.
fn running_outputs(proc: &std::path::Path, session: &str) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = Vec::new();
    let Ok(entries) = std::fs::read_dir(proc) else { return found };
    for entry in entries.flatten() {
        if !entry.file_name().to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(output) = std::fs::read_link(entry.path().join("fd/1")) else { continue };
        let is_task = output.extension().is_some_and(|e| e == "output")
            && output.parent().is_some_and(|tasks| {
                tasks.file_name().is_some_and(|n| n == "tasks")
                    && tasks.parent().and_then(|p| p.file_name()).is_some_and(|n| n == session)
            });
        if is_task && !found.contains(&output) {
            found.push(output);
        }
    }
    found.sort();
    found
}

/// Of the outputs `running`, those quiet for `QUIET` at `now` and not told yet for this quiet spell, in words; each
/// one told is kept as told (in its folder's `QUIET_KEPT`).
fn quiet_in(running: &[PathBuf], now: std::time::SystemTime) -> Option<String> {
    let mut told: Vec<String> = Vec::new();
    for output in running {
        let Some(folder) = output.parent() else { continue };
        let Some(id) = output.file_stem().map(|s| s.to_string_lossy().into_owned()) else { continue };
        let Ok(changed) = std::fs::metadata(output).and_then(|m| m.modified()) else { continue };
        let Ok(quiet_for) = now.duration_since(changed) else { continue };
        if quiet_for < QUIET {
            continue;
        }
        let stamp = changed.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or_default();
        let kept_at = folder.join(QUIET_KEPT);
        let kept = std::fs::read_to_string(&kept_at).unwrap_or_default();
        let entry = format!("{id} {stamp}");
        if kept.lines().any(|line| line == entry) {
            continue;
        }
        let kept: String = kept.lines().filter(|l| !l.starts_with(&format!("{id} "))).map(|l| format!("{l}\n")).collect();
        let _ = std::fs::write(&kept_at, format!("{kept}{entry}\n"));
        let last = last_line(output).map(|l| format!(", its last line: \"{l}\"")).unwrap_or_default();
        told.push(format!("{id} (quiet for {} minutes{last})", quiet_for.as_secs() / 60));
    }
    (!told.is_empty()).then(|| {
        format!(
            "Running in the background and printing nothing for a while: {}. Is it still needed? Look at its output, \
             or stop it if it is stuck.",
            told.join("; ")
        )
    })
}

/// The last line an output holds (200 characters at most), if any.
fn last_line(output: &std::path::Path) -> Option<String> {
    let mut file = std::fs::File::open(output).ok()?;
    let length = file.metadata().ok()?.len();
    std::io::Seek::seek(&mut file, std::io::SeekFrom::Start(length.saturating_sub(4096))).ok()?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail).ok()?;
    let tail = String::from_utf8_lossy(&tail);
    let line = tail.lines().rev().map(str::trim).find(|l| !l.is_empty())?;
    Some(line.chars().take(200).collect())
}

/// What becomes of a shell command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// It goes as the agent sent it (already in the background).
    Pass,
    /// It goes to the background, for this reason (what it is: "a build", "a wait"…).
    Background(&'static str),
    /// It runs in the foreground for this long at most, in milliseconds.
    Ceiling(u64),
}

/// Judges the shell tool's input (`command`, `run_in_background`, `timeout`), under a ceiling of `ceiling_ms`.
pub fn judge(input: &Value, ceiling_ms: u64) -> Verdict {
    if input["run_in_background"].as_bool() == Some(true) {
        return Verdict::Pass;
    }
    let command = input["command"].as_str().unwrap_or_default();
    if let Some(reason) = long(command) {
        return Verdict::Background(reason);
    }
    let asked = input["timeout"].as_u64().unwrap_or(HARNESS_DEFAULT_MS);
    Verdict::Ceiling(asked.min(ceiling_ms))
}

/// Why `command` would take long, if it is known to.
pub fn long(command: &str) -> Option<&'static str> {
    // A loop that waits, written over several commands (`until …; do sleep 5; done`), and an awaited `wait`.
    let words = words_of(command);
    let loops = words.iter().any(|w| matches!(w.as_str(), "while" | "until" | "for"));
    let simple = simple_commands(command);
    if loops && simple.iter().any(|c| c.first().is_some_and(|w| w == "sleep")) {
        return Some("a wait");
    }
    simple.iter().find_map(|c| long_simple(c))
}

/// Why one simple command (its words, past its variables and wrappers) would take long.
fn long_simple(words: &[String]) -> Option<&'static str> {
    let words = unwrapped(words);
    let program = words.first().map(|w| w.rsplit('/').next().unwrap_or(w))?;
    let rest = &words[1..];
    let sub = rest.iter().find(|w| !w.starts_with('-')).map(String::as_str).unwrap_or_default();
    let has = |flag: &str| rest.iter().any(|w| w == flag || w.starts_with(&format!("{flag}=")));
    let any = |list: &[&str]| list.contains(&sub);
    match program {
        "sleep" => {
            let seconds: f64 = rest.iter().filter_map(|w| seconds(w)).sum();
            (seconds > SHORT_SLEEP).then_some("a wait")
        }
        "wait" | "inotifywait" | "watch" => Some("a wait"),
        "tail" | "journalctl" if has("-f") || has("-F") || has("--follow") => Some("a wait"),
        "cargo" => match sub {
            "watch" => Some("a watcher"),
            "build" | "b" | "check" | "c" | "clippy" | "test" | "t" | "nextest" | "bench" | "run" | "r" | "doc" | "install"
            | "fetch" | "update" | "publish" | "llvm-cov" | "tarpaulin" | "miri" => Some("a build"),
            _ => None,
        },
        "rustc" | "make" | "gmake" | "ninja" | "gradle" | "gradlew" | "mvn" | "bazel" | "scons" | "xcodebuild" | "msbuild"
        | "dotnet" | "swift" | "zig" | "tsc" | "webpack" | "rollup" | "esbuild" | "trunk" | "wasm-pack" => match sub {
            "serve" | "watch" => Some("a watcher"),
            _ if has("--watch") || has("-w") && program == "tsc" => Some("a watcher"),
            _ => Some("a build"),
        },
        "cmake" if has("--build") => Some("a build"),
        "meson" if any(&["compile", "test", "install"]) => Some("a build"),
        "go" if any(&["build", "test", "run", "install", "get", "generate", "vet"]) => Some("a build"),
        "npm" | "pnpm" | "yarn" | "bun" => match sub {
            "dev" | "start" | "serve" | "preview" | "watch" => Some("a server"),
            "install" | "i" | "ci" | "add" | "update" | "upgrade" => Some("an install"),
            "" if program == "yarn" => Some("an install"),
            "test" | "t" | "run" | "run-script" | "build" | "exec" | "x" | "dlx" => Some("a build"),
            _ => None,
        },
        "npx" | "pnpx" | "bunx" | "deno" | "playwright" | "jest" | "vitest" | "mocha" | "karma" => Some("a build"),
        "vite" | "next" | "nuxt" | "astro" | "http-server" | "serve" | "live-server" | "nodemon" | "uvicorn" | "gunicorn"
        | "flask" | "hugo" | "jekyll" | "mkdocs" | "zola" => match sub {
            "build" => Some("a build"),
            _ => Some("a server"),
        },
        "pytest" | "tox" | "nox" | "py.test" | "ctest" | "bats" => Some("a build"),
        "python" | "python3" | "python2" => {
            let module = rest.iter().position(|w| w == "-m").and_then(|i| rest.get(i + 1)).map(String::as_str);
            match module {
                Some("pytest" | "unittest" | "tox" | "pip" | "build" | "venv") => Some("a build"),
                Some("http.server" | "SimpleHTTPServer") => Some("a server"),
                _ => None,
            }
        }
        "pip" | "pip3" | "pipx" | "conda" | "mamba" | "gem" | "bundle" | "composer" | "poetry" | "uv" | "rustup" | "apt"
        | "apt-get" | "dnf" | "yum" | "brew" | "nix" | "nix-build" | "nix-shell" | "flatpak" | "snap" => {
            any(&["install", "sync", "update", "upgrade", "add", "build", "lock", "toolchain", "target", "component"])
                .then_some("an install")
                .or_else(|| (program == "nix-build" || program == "nix-shell").then_some("a build"))
        }
        "git" if any(&["clone", "fetch", "pull", "push", "gc", "repack", "bisect", "lfs", "submodule"]) => {
            Some("a git transfer")
        }
        "docker" | "podman" | "buildah" | "docker-compose" => {
            any(&["build", "run", "pull", "push", "compose", "up", "buildx", "start", "exec", "logs"]).then_some("a container")
        }
        "wget" | "aria2c" | "rsync" | "scp" | "sftp" | "rclone" | "huggingface-cli" | "yt-dlp" => Some("a download"),
        "curl" if has("-o") || has("-O") || has("--output") || has("--remote-name") || has("-T") => Some("a download"),
        "ffmpeg" | "handbrake" | "blender" => Some("a long job"),
        "ssh" => Some("a remote session"),
        _ => None,
    }
}

/// A `sleep` argument in seconds (`5`, `0.5`, `2m`, `1h`, `infinity`).
fn seconds(word: &str) -> Option<f64> {
    if word == "infinity" {
        return Some(f64::INFINITY);
    }
    let (number, unit) = match word.char_indices().find(|(_, c)| c.is_ascii_alphabetic()) {
        Some((i, _)) => word.split_at(i),
        None => (word, "s"),
    };
    let n: f64 = number.parse().ok()?;
    Some(match unit {
        "s" => n,
        "m" => n * 60.0,
        "h" => n * 3600.0,
        "d" => n * 86_400.0,
        _ => return None,
    })
}

/// A simple command's words past its variables (`A=b`) and the wrappers that run it (`nice -n 19`, `timeout 60`,
/// `env -u X`, `time`, `nohup`, `sudo`, `exec`, `command`, `ionice -c3`, `stdbuf -oL`, `xargs`).
fn unwrapped(words: &[String]) -> &[String] {
    let mut i = 0;
    while let Some(word) = words.get(i) {
        let word = word.as_str();
        let assignment =
            word.find('=').is_some_and(|at| at > 0 && word[..at].chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
        if assignment {
            i += 1;
            continue;
        }
        let takes_value: &[&str] = match word {
            "nice" => &["-n"],
            "ionice" => &["-c", "-n", "-p"],
            "env" => &["-u", "-C", "-S"],
            "timeout" => &["-s", "-k", "--signal", "--kill-after"],
            "stdbuf" | "sudo" | "xargs" | "time" | "nohup" | "exec" | "command" | "builtin" | "chrt" | "taskset" => &[],
            _ => break,
        };
        i += 1;
        // Its options (and their values), then, for `timeout`, its duration.
        while let Some(option) = words.get(i).filter(|w| w.starts_with('-')) {
            i += 1;
            if takes_value.contains(&option.as_str()) {
                i += 1;
            }
        }
        if word == "timeout" && words.get(i).is_some_and(|w| seconds(w).is_some()) {
            i += 1;
        }
        if word == "chrt" || word == "taskset" {
            i += 1;
        }
    }
    &words[i.min(words.len())..]
}

/// The command's simple commands, each as its words: split where the shell would start another.
fn simple_commands(command: &str) -> Vec<Vec<String>> {
    let mut commands = Vec::new();
    let mut words: Vec<String> = Vec::new();
    for token in tokens(command) {
        match token {
            Token::Word(word) => {
                // A loop's or a condition's own words start another command after them.
                if words.is_empty() && matches!(word.as_str(), "do" | "then" | "else" | "elif" | "!" | "{") {
                    continue;
                }
                words.push(word);
            }
            Token::Break => {
                if !words.is_empty() {
                    commands.push(std::mem::take(&mut words));
                }
            }
        }
    }
    if !words.is_empty() {
        commands.push(words);
    }
    commands
}

/// All the command's words, in order.
fn words_of(command: &str) -> Vec<String> {
    tokens(command)
        .into_iter()
        .filter_map(|t| match t {
            Token::Word(w) => Some(w),
            Token::Break => None,
        })
        .collect()
}

#[derive(Debug, PartialEq)]
enum Token {
    Word(String),
    /// Where one simple command ends and another may begin.
    Break,
}

/// The command's words and breaks, roughly as the shell reads them: quotes kept together (without their marks), a
/// backslash escaping what follows, `#` starting a comment at a word's start.
fn tokens(command: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = command.chars().peekable();
    let end = |word: &mut String, in_word: &mut bool, tokens: &mut Vec<Token>| {
        if *in_word {
            tokens.push(Token::Word(std::mem::take(word)));
            *in_word = false;
        }
    };
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                for q in chars.by_ref() {
                    if q == '\'' {
                        break;
                    }
                    word.push(q);
                }
            }
            '"' => {
                in_word = true;
                while let Some(q) = chars.next() {
                    match q {
                        '"' => break,
                        '\\' => {
                            if let Some(n) = chars.next() {
                                word.push(n);
                            }
                        }
                        _ => word.push(q),
                    }
                }
            }
            '\\' => {
                // (A backslash before a new line joins the lines.)
                if let Some(n) = chars.next().filter(|n| *n != '\n') {
                    in_word = true;
                    word.push(n);
                }
            }
            '#' if !in_word => {
                for n in chars.by_ref() {
                    if n == '\n' {
                        break;
                    }
                }
                tokens.push(Token::Break);
            }
            ';' | '&' | '|' | '\n' | '(' | ')' | '`' => {
                end(&mut word, &mut in_word, &mut tokens);
                tokens.push(Token::Break);
            }
            // `$(`: a command inside a command.
            '$' if chars.peek() == Some(&'(') => {
                chars.next();
                end(&mut word, &mut in_word, &mut tokens);
                tokens.push(Token::Break);
            }
            // Redirections end a word; what they name is a word of no account.
            '<' | '>' => {
                end(&mut word, &mut in_word, &mut tokens);
                while chars.peek().is_some_and(|n| matches!(n, '<' | '>' | '&')) {
                    chars.next();
                }
            }
            c if c.is_whitespace() => end(&mut word, &mut in_word, &mut tokens),
            c => {
                in_word = true;
                word.push(c);
            }
        }
    }
    end(&mut word, &mut in_word, &mut tokens);
    tokens
}

/// What the hook answers Claude Code, for the hook's input `hook`, under a ceiling of `ceiling_ms`: the command as it is
/// to run, or nothing when it goes as it is. It decides no permission: Claude Code's own permission flow goes on, on
/// the command as it now is.
pub fn answer(hook: &Value, ceiling_ms: u64) -> Option<Value> {
    let input = &hook["tool_input"];
    let mut updated = input.clone();
    let reason = match judge(input, ceiling_ms) {
        Verdict::Pass => return None,
        Verdict::Background(what) => {
            updated["run_in_background"] = json!(true);
            format!(
                "Polybius runs this in the background ({what}): no command may block you. You are told when it ends; \
                 meanwhile, carry on and answer whoever writes to you."
            )
        }
        Verdict::Ceiling(ms) => {
            if input["timeout"].as_u64() == Some(ms) {
                return None;
            }
            updated["timeout"] = json!(ms);
            format!("Polybius stops waiting on this foreground command after {} s.", ms / 1000)
        }
    };
    // (No permission decision: the gate never allows anything, it only rewrites; Claude Code takes the rewritten input
    // as it is, checked against the tool's schema, and its permission mode decides as before. Seen with 2.1.318.)
    Some(json!({ "hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "updatedInput": updated,
        "permissionDecisionReason": reason,
    } }))
}

/// `polybius bash-gate SOCKET`: the hook Claude Code runs before each shell command, in the agent's container. It asks
/// the server for the agent's ceiling over the work's socket (`CEILING_MS` when the server cannot be reached, so a
/// command never waits on it), then answers Claude Code with the command as it is to run (`answer`).
pub fn gate(socket: Option<&String>) -> mabe::Result<()> {
    let mut input = String::new();
    let _ = std::io::stdin().take(1024 * 1024).read_to_string(&mut input);
    let hook: Value = serde_json::from_str(&input).unwrap_or(Value::Null);
    let asked = socket.and_then(|socket| {
        (|| -> std::io::Result<Value> {
            let mut stream = std::os::unix::net::UnixStream::connect(socket)?;
            stream.set_read_timeout(Some(Duration::from_secs(3)))?;
            writeln!(stream, "{}", json!({ "gate": "bash" }))?;
            let mut line = String::new();
            std::io::BufReader::new(stream).read_line(&mut line)?;
            serde_json::from_str(&line).map_err(std::io::Error::other)
        })()
        .ok()
    });
    let ceiling_ms = asked.and_then(|a| a["ceiling_ms"].as_u64()).unwrap_or(CEILING_MS);
    if let Some(output) = answer(&hook, ceiling_ms) {
        println!("{output}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn verdict(command: &str) -> Verdict {
        judge(&json!({ "command": command }), CEILING_MS)
    }

    #[test]
    fn long_commands_and_waits_go_to_the_background() {
        for (command, what) in [
            ("cargo test -p polybius-server", "a build"),
            ("cd crates/server && nice -n 19 cargo build -j2 2>&1 | tail -5", "a build"),
            ("CARGO_BUILD_JOBS=2 nice -n 19 cargo clippy --all-targets", "a build"),
            ("timeout 600 cargo nextest run", "a build"),
            ("npm ci", "an install"),
            ("npm run build", "a build"),
            ("npx playwright test", "a build"),
            ("pnpm dev", "a server"),
            ("python3 -m http.server 8000", "a server"),
            ("python -m pytest -q tests/", "a build"),
            ("pip install -r requirements.txt", "an install"),
            ("git clone https://example.org/x.git", "a git transfer"),
            ("wget https://example.org/big.bin", "a download"),
            ("curl -L -o model.bin https://example.org/m", "a download"),
            ("make -j2", "a build"),
            ("docker build -t x .", "a container"),
            ("sleep 30", "a wait"),
            ("sleep 1m && ls", "a wait"),
            ("until [ -f done ]; do sleep 5; done", "a wait"),
            ("while true; do date; sleep 1; done", "a wait"),
            ("tail -f server.log", "a wait"),
            ("ls; $(cargo build)", "a build"),
            ("echo start\ncargo test\necho end", "a build"),
        ] {
            assert_eq!(verdict(command), Verdict::Background(what), "{command}");
        }
    }

    #[test]
    fn quick_commands_run_under_the_ceiling() {
        for command in [
            "ls -la",
            "git status --short",
            "git log --oneline -5",
            "grep -rn 'cargo build' crates/",
            "echo 'npm install' > notes.txt",
            "sleep 1",
            "sleep 0.5 && ls",
            "cargo --version",
            "cargo fmt",
            "cat Cargo.toml # cargo build later",
            "curl -s http://localhost:8080/health",
            "python3 -I script.py",
            "for f in *.rs; do wc -l $f; done",
            "sed -n 1,40p src/main.rs",
        ] {
            assert_eq!(verdict(command), Verdict::Ceiling(CEILING_MS), "{command}");
        }
    }

    #[test]
    fn the_ceiling_bounds_what_the_agent_asks_and_a_background_command_passes() {
        let shorter = judge(&json!({ "command": "ls", "timeout": 5_000 }), CEILING_MS);
        assert_eq!(shorter, Verdict::Ceiling(5_000));
        let longer = judge(&json!({ "command": "ls", "timeout": 600_000 }), CEILING_MS);
        assert_eq!(longer, Verdict::Ceiling(CEILING_MS));
        let other = judge(&json!({ "command": "ls", "timeout": 600_000 }), 90_000);
        assert_eq!(other, Verdict::Ceiling(90_000));
        let background = judge(&json!({ "command": "cargo test", "run_in_background": true }), CEILING_MS);
        assert_eq!(background, Verdict::Pass);
    }

    #[test]
    fn the_answer_moves_the_command_or_bounds_it_and_keeps_the_permission_flow() {
        let hook = |command: &str, mode: &str| {
            json!({ "tool_name": "Bash", "permission_mode": mode,
                    "tool_input": { "command": command, "description": "d" } })
        };
        let moved = answer(&hook("cargo test", "bypassPermissions"), CEILING_MS).unwrap();
        let out = &moved["hookSpecificOutput"];
        assert_eq!(out["hookEventName"], "PreToolUse");
        assert!(out.get("permissionDecision").is_none());
        assert_eq!(out["updatedInput"]["run_in_background"], true);
        assert_eq!(out["updatedInput"]["command"], "cargo test");
        assert_eq!(out["updatedInput"]["description"], "d");
        // In a mode that asks, the command is asked about as it now is: the gate never allows it on its own.
        let asked = answer(&hook("cargo test", "default"), CEILING_MS).unwrap();
        assert!(asked["hookSpecificOutput"].get("permissionDecision").is_none());
        assert_eq!(asked["hookSpecificOutput"]["updatedInput"]["run_in_background"], true);
        let bounded = answer(&hook("ls", "bypassPermissions"), CEILING_MS).unwrap();
        assert_eq!(bounded["hookSpecificOutput"]["updatedInput"]["timeout"], CEILING_MS);
        assert!(bounded["hookSpecificOutput"]["updatedInput"].get("run_in_background").is_none());
        // Already as it is to run: nothing to say.
        let mut background = hook("cargo test", "bypassPermissions");
        background["tool_input"]["run_in_background"] = json!(true);
        assert!(answer(&background, CEILING_MS).is_none());
        let mut within = hook("ls", "bypassPermissions");
        within["tool_input"]["timeout"] = json!(CEILING_MS);
        assert!(answer(&within, CEILING_MS).is_none());
    }

    #[test]
    fn a_turn_is_told_what_still_runs_in_the_background() {
        let task = |id: &str, kind: &str, description: &str| BackgroundTask {
            id: id.to_owned(),
            kind: kind.to_owned(),
            description: description.to_owned(),
        };
        let now = 10 * 3_600_000;
        assert_eq!(still_running_at(&[], now), None);
        // (Its subagents are told otherwise.)
        assert_eq!(still_running_at(&[(task("a1", "local_agent", "Review"), now)], now), None);
        let told = still_running_at(
            &[
                (task("b1", "local_bash", "Run the tests"), now - 12 * 60_000),
                (task("b2", "local_bash", ""), now - 3 * 3_600_000),
            ],
            now,
        )
        .unwrap();
        assert!(
            told.starts_with("Still running in the background here: \"Run the tests\" (12 minutes), \"a command\" (3 hours).")
        );
    }

    #[test]
    fn commands_cut_with_a_session_are_told_once_in_its_place() {
        let task = |id: &str, kind: &str| BackgroundTask {
            id: id.to_owned(),
            kind: kind.to_owned(),
            description: format!("Do {id}"),
        };
        let seat = Seat::new((9_911, None), 77);
        let other = Seat::new((9_912, None), 77);
        let now = crate::db::now();
        cut(seat, vec![(task("b1", "local_bash"), now - 5 * 60_000), (task("a1", "local_agent"), now)]);
        cut(other, vec![(task("a2", "local_agent"), now)]);
        let told = still_running(seat).unwrap();
        assert!(told.starts_with("Your last session here ended while these commands ran in the background"), "{told}");
        assert!(told.contains("\"Do b1\" (5 minutes)") && !told.contains("a1"), "{told}");
        // Once, and only where it ran; a subagent is not a command.
        assert_eq!(still_running(seat), None);
        assert_eq!(still_running(other), None);
    }

    #[test]
    fn a_quiet_command_is_told_once_for_each_quiet_spell() {
        let root = std::env::temp_dir().join(format!("polybius-quiet-{}", std::process::id()));
        let tasks = root.join("s-1").join("tasks");
        std::fs::create_dir_all(&tasks).unwrap();
        let (quiet, busy) = (tasks.join("bq1.output"), tasks.join("bb2.output"));
        std::fs::write(&quiet, "building…\nstep 3 of 9\n").unwrap();
        std::fs::write(&busy, "ok\n").unwrap();
        let running = [busy.clone(), quiet.clone()];
        let changed = std::fs::metadata(&quiet).unwrap().modified().unwrap();
        // Not yet quiet long enough.
        assert_eq!(quiet_in(&running, changed + Duration::from_secs(60)), None);
        let later = changed + Duration::from_secs(20 * 60);
        // (The busy one printed since.)
        let file = std::fs::File::options().append(true).open(&busy).unwrap();
        file.set_modified(later - Duration::from_secs(30)).unwrap();
        let told = quiet_in(&running, later).unwrap();
        assert!(told.contains("bq1 (quiet for 20 minutes, its last line: \"step 3 of 9\")"), "{told}");
        assert!(!told.contains("bb2"), "{told}");
        // Told once for this spell; again once it printed and went quiet again.
        assert_eq!(quiet_in(&running, later + Duration::from_secs(60)), None);
        let file = std::fs::File::options().append(true).open(&quiet).unwrap();
        file.set_modified(later).unwrap();
        assert!(quiet_in(&running, later + QUIET + Duration::from_secs(1)).unwrap().contains("bq1"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn running_commands_are_found_by_the_output_their_processes_write() {
        let root = std::env::temp_dir().join(format!("polybius-proc-{}", std::process::id()));
        let fake = |pid: &str, target: &str| {
            let fd = root.join(pid).join("fd");
            std::fs::create_dir_all(&fd).unwrap();
            std::os::unix::fs::symlink(target, fd.join("1")).unwrap();
        };
        fake("10", "/tmp/claude-1/-w/s-1/tasks/b1.output");
        fake("11", "/tmp/claude-1/-w/s-1/tasks/b1.output");
        fake("12", "/tmp/claude-1/-w/s-2/tasks/b2.output");
        fake("13", "/dev/null");
        std::fs::create_dir_all(root.join("self")).unwrap();
        let found = running_outputs(&root, "s-1");
        assert_eq!(found, vec![PathBuf::from("/tmp/claude-1/-w/s-1/tasks/b1.output")]);
        assert!(quiet_note(&json!({ "session_id": "../x" })).is_none());
        std::fs::remove_dir_all(&root).unwrap();
    }



    #[tokio::test]
    async fn only_a_head_sets_the_ceiling_and_the_gate_is_told_it() {
        use crate::error::ApiError;
        let (state, _data, users) = crate::deploy::tests::people("bash_gate").await;
        let (ada, bo, claude) = (&users[0], &users[1], &users[3]);
        let me = |u: &User| CurrentUser(u.clone());
        let Json(ceiling) = view(State(state.clone()), me(ada), Path(claude.id)).await.unwrap();
        assert_eq!(ceiling.seconds, DEFAULT_BASH_CEILING_SECONDS);
        assert_eq!(decide(&state, claude.id).await["ceiling_ms"], CEILING_MS);
        let refused = edit(State(state.clone()), me(bo), Path(claude.id), Json(BashCeiling { seconds: 60 })).await;
        assert!(matches!(refused, Err(ApiError::Forbidden(_))));
        let odd = edit(State(state.clone()), me(ada), Path(claude.id), Json(BashCeiling { seconds: 7 })).await;
        assert!(matches!(odd, Err(ApiError::BadRequest(_))));
        let not_an_agent = edit(State(state.clone()), me(ada), Path(bo.id), Json(BashCeiling { seconds: 60 })).await;
        assert!(matches!(not_an_agent, Err(ApiError::NotFound(_))));
        let Json(set) = edit(State(state.clone()), me(ada), Path(claude.id), Json(BashCeiling { seconds: 120 })).await.unwrap();
        assert_eq!(set.seconds, 120);
        assert_eq!(decide(&state, claude.id).await["ceiling_ms"], 120_000);
    }

    #[test]
    fn the_words_are_read_as_the_shell_reads_them() {
        assert_eq!(
            simple_commands("A=1 nice -n 19 cargo build && echo \"a; b\" | tee x"),
            vec![vec!["A=1", "nice", "-n", "19", "cargo", "build"], vec!["echo", "a; b"], vec!["tee", "x"]]
                .into_iter()
                .map(|c| c.into_iter().map(str::to_owned).collect::<Vec<_>>())
                .collect::<Vec<_>>()
        );
        let w = |s: &[&str]| s.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
        assert_eq!(unwrapped(&w(&["env", "-u", "X", "A=1", "timeout", "-k", "5", "60", "cargo"])), &w(&["cargo"])[..]);
        assert_eq!(seconds("2m"), Some(120.0));
        assert_eq!(seconds("0.5"), Some(0.5));
        assert_eq!(seconds("x"), None);
    }
}
