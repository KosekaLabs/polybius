//! The agents' self-test (`polybius self-test`), which an update runs on the new version before installing it (see
//! `deploy`): an agent's life through the code that runs it, with a stand-in for Claude Code (`STAND_IN`: no model, no
//! tokens), in a folder of its own. A message is answered in a turn of its own, the agent shown at work only while it
//! runs; a message sent during a turn goes into it; a background task leaves the agent available, and its end begins a
//! turn by itself; a session waiting on its background task is kept warm, unseen; its context is measured; a session
//! its keeper holds lives on through a restart and is taken back where it was; an idle one closes; and Claude Code's
//! command line, for a session told the most an agent is told, is one a program starts with. Any step that fails
//! stops the update: a version that breaks the agents is never installed.

use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};

use polybius_protocol::Id;
use tokio::{process::Command, sync::mpsc};

use crate::{
    harness::Harness,
    jobs::Seat,
    resident::{self, Happening, Limits, Why},
};

/// A stand-in for Claude Code, which writes what it was seen to write: an `init` at each turn's start, its echo of each
/// message it takes, one `result` at each turn's end. A message saying "background" leaves a task running, answers, and
/// when the task ends begins a turn by itself; "hold" leaves one running until the next message comes; "slow" takes the
/// next message into its turn (and the held task's news, if any); "subagent" leaves a subagent at work, whose steps and
/// commands come after the turn's end, then begins a turn by itself for its report; "fill" reports a context of 873,000
/// tokens in a window of 1,000,000, its turn taking the next message; Polybius's note that a restart waits is answered
/// "Noted." (a task held runs on), and a ping to keep it warm "quiet"; "exit" ends it. Every line it reads is kept in
/// `input.jsonl` beside it.
pub(crate) const STAND_IN: &str = r#"
held=0
init() { echo '{"type":"system","subtype":"init","session_id":"s"}'; }
echo_it() { echo '{"type":"user","message":{"role":"user","content":"a message"},"parent_tool_use_id":null,"isReplay":true}'; }
answer() { echo "{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"$1\"}"; }
by_itself() { echo "{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"$1\",\"origin\":{\"kind\":\"task-notification\"}}"; }
step() { echo "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"tool_use\",\"name\":\"Bash\",\"input\":{\"command\":\"$1\"}}]},\"parent_tool_use_id\":$2}"; }
started() { echo "{\"type\":\"system\",\"subtype\":\"background_tasks_changed\",\"tasks\":[{\"task_id\":\"$1\",\"task_type\":\"$2\"}]}"; echo "{\"type\":\"system\",\"subtype\":\"task_started\",\"task_id\":\"$1\",\"is_backgrounded\":true}"; }
ended() { echo "{\"type\":\"system\",\"subtype\":\"task_notification\",\"task_id\":\"$1\",\"status\":\"completed\"}"; echo '{"type":"system","subtype":"background_tasks_changed","tasks":[]}'; }
while IFS= read -r line; do
  printf '%s\n' "$line" >> "${0%/*}/input.jsonl"
  case "$line" in
    *exit*) exit 0 ;;
  esac
  init
  echo_it
  case "$line" in
    *"is waiting to restart Polybius"*)
      answer 'Noted.'
      ;;
    *"keeps your context warm"*)
      answer 'quiet'
      ;;
    *fill*)
      echo '{"type":"assistant","message":{"content":[{"type":"text","text":"Working."}],"usage":{"input_tokens":3,"cache_creation_input_tokens":1000,"cache_read_input_tokens":871997}},"parent_tool_use_id":null}'
      IFS= read -r more
      echo_it
      echo '{"type":"result","subtype":"success","is_error":false,"result":"Saved.","modelUsage":{"claude-opus-5-5":{"inputTokens":3,"cacheReadInputTokens":871997,"cacheCreationInputTokens":1000,"contextWindow":1000000}}}'
      ;;
    *background*)
      step 'sleep 1' null
      started b1 local_bash
      answer 'Started it.'
      sleep 1
      ended b1
      init
      by_itself 'It finished.'
      ;;
    *hold*)
      step 'sleep 60' null
      started b2 local_bash
      answer 'Started it.'
      held=1
      ;;
    *slow*)
      step 'sleep 1' null
      echo '{"type":"system","subtype":"task_started","task_id":"f1","is_backgrounded":false}'
      news=$held
      if [ "$held" = 1 ]; then ended b2; held=0; fi
      IFS= read -r more
      printf '%s\n' "$more" >> "${0%/*}/input.jsonl"
      echo_it
      echo '{"type":"system","subtype":"task_notification","task_id":"f1","status":"completed"}'
      if [ "$news" = 1 ]; then echo '{"type":"user","message":{"role":"user","content":"<task-notification>"},"isReplay":true,"origin":{"kind":"task-notification"}}'; fi
      answer 'Slept.'
      ;;
    *subagent*)
      echo '{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Agent","input":{"description":"List","prompt":"ls /"}}]},"parent_tool_use_id":null}'
      started a1 local_agent
      answer 'Started it.'
      sleep 0.2
      step 'ls /' '"toolu_a1"'
      echo '{"type":"system","subtype":"task_started","task_id":"b9","owned_by_subagent":true,"is_backgrounded":false}'
      echo '{"type":"system","subtype":"task_notification","task_id":"b9","status":"completed"}'
      echo '{"type":"assistant","message":{"content":[{"type":"text","text":"bin etc"}]},"parent_tool_use_id":"toolu_a1"}'
      sleep 0.5
      ended a1
      init
      by_itself 'Its report.'
      ;;
    *)
      echo 'a warning, not an event'
      echo '{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read","input":{"file_path":"/workspace/x/a.rs"}}]}}'
      if [ "$held" = 1 ]; then ended b2; held=0; answer 'Done.'; init; by_itself 'It finished.'; else answer 'Done.'; fi
      ;;
  esac
done
"#;

/// The agent the self-test's sessions are of, and who asks them.
const AGENT: Id = 4;
const ASKER: Id = 1;

/// The places its sessions are in (numbers no channel has, past those of tests).
const PLACES: std::ops::RangeInclusive<Id> = 9_000_001..=9_000_007;

/// How long a step waits for what it expects.
const WAIT: Duration = Duration::from_secs(15);

/// Runs the self-test: each step said as it passes (`print`), and the first that fails, if one does.
pub async fn run(print: impl Fn(&str)) -> Result<(), String> {
    let folder = std::env::temp_dir().join(format!("polybius-self-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).map_err(|e| format!("its folder could not be made ({e})"))?;
    let script = folder.join("claude.sh");
    std::fs::write(&script, STAND_IN).map_err(|e| format!("the stand-in could not be written ({e})"))?;
    let test = Test { folder: folder.clone(), script };
    let outcome = test.steps(&print).await;
    for seat in resident::live_seats().into_iter().filter(|seat| PLACES.contains(&seat.place.0)) {
        resident::stop(seat);
    }
    let _ = std::fs::remove_dir_all(&folder);
    outcome
}

struct Test {
    folder: PathBuf,
    script: PathBuf,
}

/// A session's happenings, as the self-test follows them.
struct Events(mpsc::UnboundedReceiver<(Seat, Happening)>);

impl Events {
    /// What happens until `wanted` does (it included), within `WAIT`.
    async fn until(&mut self, what: &str, wanted: impl Fn(&Happening) -> bool) -> Result<Vec<Happening>, String> {
        let until = tokio::time::Instant::now() + WAIT;
        let mut seen = Vec::new();
        loop {
            match tokio::time::timeout_at(until, self.0.recv()).await {
                Ok(Some((_, happening))) => {
                    let found = wanted(&happening);
                    seen.push(happening);
                    if found {
                        return Ok(seen);
                    }
                }
                Ok(None) => return Err(format!("the session ended before {what} (it said: {seen:?})")),
                Err(_) => return Err(format!("{what} did not come in time (it said: {seen:?})")),
            }
        }
    }

    /// Until a turn's end, answering `text`.
    async fn answer(&mut self, text: &str) -> Result<Vec<Happening>, String> {
        self.until(&format!("the answer \"{text}\""), |h| matches!(h, Happening::Result { text: t, .. } if t == text)).await
    }
}

/// Limits for the self-test: quick, and nothing closing while a step runs.
const LIMITS: Limits = Limits {
    idle: Duration::from_secs(60),
    silent: Duration::from_secs(60),
    limit: None,
    last_call: Duration::from_secs(1),
    overtime: Duration::from_secs(1),
    grace: Duration::from_secs(5),
    write: Duration::from_secs(5),
    tick: Duration::from_millis(50),
    warm_after: Duration::from_secs(3600),
    warm_for: Duration::ZERO,
};

/// Whether the agent shows at work (presence's "Thinking…") in `seat`, its piece of work there waiting its turn or
/// not: the same either way.
fn thinking(seat: Seat) -> Result<bool, String> {
    let shown = |waiting: bool| {
        crate::presence::at_work_among(resident::activity(), [(seat, waiting)], Vec::new())
            .get(&seat.agent)
            .is_some_and(|at| at.thinking)
    };
    let (working, waiting) = (shown(false), shown(true));
    if working != waiting {
        return Err(format!("the agent shows at work {working} with its work under way, {waiting} with it waiting"));
    }
    Ok(working)
}

fn check(holds: bool, problem: impl FnOnce() -> String) -> Result<(), String> {
    if holds { Ok(()) } else { Err(problem()) }
}

impl Test {
    /// The stand-in's command.
    fn command(&self) -> Command {
        let mut command = Command::new("/bin/sh");
        command.arg(&self.script).current_dir(&self.folder);
        command
    }

    /// A session of the stand-in in `place` (a channel's number), with `limits`.
    fn spawn(&self, place: Id, limits: Limits) -> Result<(Seat, Events), String> {
        let seat = Seat::new((place, None), AGENT);
        let (sender, events) = mpsc::unbounded_channel();
        resident::spawn(seat, ASKER, self.command(), protocol(), sender, limits)
            .map_err(|e| format!("the session could not start ({e})"))?;
        Ok((seat, Events(events)))
    }

    async fn steps(&self, print: &impl Fn(&str)) -> Result<(), String> {
        let steps: [(&str, StepFn<'_>); 8] = [
            ("Claude Code starts, however long what the agent is told", Box::pin(self.started_at_length())),
            ("A message is answered in a turn of its own, the agent available after it", Box::pin(self.a_turn())),
            ("A message sent during a turn goes into it, the agent at work meanwhile", Box::pin(self.during_a_turn())),
            ("A background task leaves the agent available, and its end begins a turn", Box::pin(self.background())),
            ("A session waiting on its background task is kept warm, unseen", Box::pin(self.kept_warm())),
            ("Its context is measured, and the window it works in said", Box::pin(self.measured())),
            ("A session its keeper holds lives on through a restart", Box::pin(self.restart())),
            ("A session with nothing to do closes", Box::pin(self.idle())),
        ];
        for (what, step) in steps {
            step.await.map_err(|problem| format!("{what}: {problem}"))?;
            print(&format!("ok: {what}"));
        }
        Ok(())
    }

    async fn a_turn(&self) -> Result<(), String> {
        let (seat, mut events) = self.spawn(9_000_001, LIMITS)?;
        check(!thinking(seat)?, || "the agent shows at work before any message".into())?;
        send(seat, "hello").await?;
        let seen = events.answer("Done.").await?;
        check(seen.iter().any(|h| matches!(h, Happening::Step(_))), || format!("its tool use was not seen ({seen:?})"))?;
        check(!thinking(seat)? && !resident::at_work(seat), || "the agent still shows at work after its turn".into())?;
        resident::close(seat).await;
        Ok(())
    }

    async fn during_a_turn(&self) -> Result<(), String> {
        let (seat, mut events) = self.spawn(9_000_002, LIMITS)?;
        send(seat, "slow").await?;
        events.until("its turn", |h| *h == Happening::Turn).await?;
        // (Its turn waits for the next message.)
        check(thinking(seat)?, || "the agent does not show at work during its turn".into())?;
        send(seat, "and this too").await?;
        let seen = events.answer("Slept.").await?;
        let count = |wanted: &Happening| seen.iter().filter(|h| *h == wanted).count();
        check(count(&Happening::Taken) == 2 && count(&Happening::Turn) == 0, || {
            format!("the second message did not go into the turn ({seen:?})")
        })?;
        resident::close(seat).await;
        Ok(())
    }

    async fn background(&self) -> Result<(), String> {
        let (seat, mut events) = self.spawn(9_000_003, LIMITS)?;
        send(seat, "background").await?;
        events.answer("Started it.").await?;
        check(resident::in_background(seat) && resident::at_work(seat), || "its background task is not seen".into())?;
        check(!thinking(seat)?, || "the agent shows at work while only its background task runs".into())?;
        events.until("its task's end", |h| *h == Happening::Background { running: false }).await?;
        events.answer("It finished.").await?;
        check(!thinking(seat)?, || "the agent still shows at work after the turn its task began".into())?;
        resident::close(seat).await;
        Ok(())
    }

    async fn kept_warm(&self) -> Result<(), String> {
        let limits = Limits { warm_after: Duration::from_millis(300), warm_for: Duration::from_secs(60), ..LIMITS };
        let (seat, mut events) = self.spawn(9_000_004, limits)?;
        send(seat, "hold").await?;
        events.answer("Started it.").await?;
        let asked = Instant::now();
        events.until("the ping to keep it warm", |h| *h == Happening::Warm).await?;
        check(asked.elapsed() >= Duration::from_millis(250), || "it was pinged before its time".into())?;
        resident::warm(seat, "A note from Polybius: this only keeps your context warm.")
            .await
            .map_err(|e| format!("the ping was refused ({e})"))?;
        events.until("the ping's turn", |h| *h == Happening::Turn).await?;
        check(!thinking(seat)?, || "the agent shows at work for a ping".into())?;
        events.answer("quiet").await?;
        check(resident::in_background(seat), || "its task did not run on".into())?;
        resident::close(seat).await;
        Ok(())
    }

    async fn measured(&self) -> Result<(), String> {
        let (seat, mut events) = self.spawn(9_000_005, LIMITS)?;
        send(seat, "fill").await?;
        let seen = events.until("its context's measure", |h| matches!(h, Happening::Context { .. })).await?;
        let Some(Happening::Context { tokens }) = seen.last() else { unreachable!() };
        check(*tokens == 873_000, || format!("its context was measured at {tokens} tokens, not 873000"))?;
        send(seat, "and this too").await?;
        let seen = events.answer("Saved.").await?;
        check(seen.contains(&Happening::Window { tokens: 1_000_000 }), || format!("its window was not said ({seen:?})"))?;
        resident::close(seat).await;
        Ok(())
    }

    async fn restart(&self) -> Result<(), String> {
        let seat = Seat::new((9_000_006, None), AGENT);
        let sockets = self.folder.join("sockets");
        std::fs::create_dir_all(&sockets).map_err(|e| e.to_string())?;
        let socket = sockets.join(crate::keeper::SOCKET);
        let listener = tokio::net::UnixListener::bind(&socket).map_err(|e| format!("its keeper could not listen ({e})"))?;
        let mut command = self.command();
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let child = command.spawn().map_err(|e| format!("the stand-in did not start ({e})"))?;
        let keeper = tokio::spawn(crate::keeper::serve(listener, child));
        let limits = Limits { idle: Duration::from_millis(600), ..LIMITS };
        let (sender, events) = mpsc::unbounded_channel();
        let mut events = Events(events);
        let started = resident::State::new(Instant::now());
        resident::attach(seat, ASKER, protocol(), sender, limits, &socket, started, false)
            .await
            .map_err(|e| format!("its keeper could not be reached ({e})"))?;
        send(seat, "background").await?;
        events.answer("Started it.").await?;
        let (kept, age, _) = resident::kept_state(seat).ok_or("its state was not kept")?;
        check(resident::release(seat).await, || "it was not let go".into())?;
        events.until("its letting go", |h| *h == Happening::Closed { why: Some(Why::Released) }).await?;
        // (Its task ends while no server is there: its keeper keeps what it says.)
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let (sender, events) = mpsc::unbounded_channel();
        let mut events = Events(events);
        resident::adopt(seat, ASKER, protocol(), sender, limits, &socket, kept, age)
            .await
            .map_err(|e| format!("it could not be taken back ({e})"))?;
        let seen = events.until("its close once idle", |h| matches!(h, Happening::Closed { .. })).await?;
        check(seen.contains(&Happening::Background { running: false }), || format!("its task's end was lost ({seen:?})"))?;
        check(seen.iter().any(|h| matches!(h, Happening::Result { text, .. } if text == "It finished.")), || {
            format!("the turn its task began was lost ({seen:?})")
        })?;
        check(seen.last() == Some(&Happening::Closed { why: Some(Why::Idle) }), || {
            format!("it did not close idle ({seen:?})")
        })?;
        let _ = tokio::time::timeout(Duration::from_secs(5), keeper).await;
        Ok(())
    }

    /// Claude Code's command line for a session told the manual whole (longer than the 128 KiB Linux lets one argument
    /// hold): a program starts with it, and what the agent is told is in the file it names, whole.
    async fn started_at_length(&self) -> Result<(), String> {
        let launch = crate::work::longest_launch(&self.folder.join("launch"))?;
        let status = Command::new(&launch.program)
            .args(&launch.args)
            .envs(launch.env.iter().map(|(k, v)| (*k, v)))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .map_err(|e| format!("Claude Code could not be started with its command line ({e})"))?;
        check(status.success(), || format!("its command line's program ended with {status}"))?;
        let at = launch.args.iter().position(|a| a == "--append-system-prompt-file");
        let shown = at.and_then(|at| launch.args.get(at + 1));
        let file = shown.and_then(|shown| launch.mounts.iter().find(|m| m.container.as_os_str() == shown.as_str()));
        let file = file.ok_or_else(|| format!("what the agent is told is not in a file it is shown ({:?})", launch.args))?;
        let told = std::fs::read_to_string(&file.host).map_err(|e| format!("what the agent is told is unread ({e})"))?;
        check(told.len() > 128 * 1024 && told.contains("## Your workspace tools"), || {
            format!("what the agent is told is not whole ({} bytes)", told.len())
        })
    }

    async fn idle(&self) -> Result<(), String> {
        let limits = Limits { idle: Duration::from_millis(600), ..LIMITS };
        let (seat, mut events) = self.spawn(9_000_007, limits)?;
        send(seat, "hello").await?;
        events.answer("Done.").await?;
        let seen = events.until("its close", |h| matches!(h, Happening::Closed { .. })).await?;
        check(seen.last() == Some(&Happening::Closed { why: Some(Why::Idle) }), || {
            format!("it did not close idle ({seen:?})")
        })?;
        check(!resident::is_live(seat), || "it is still live".into())
    }
}

type StepFn<'a> = std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + 'a>>;

/// Claude Code's protocol, which the stand-in speaks.
fn protocol() -> Box<dyn crate::harness::Protocol> {
    crate::harness::claude_code::ClaudeCode::at(Path::new("claude")).protocol(true)
}

async fn send(seat: Seat, text: &str) -> Result<(), String> {
    resident::send(seat, text).await.map_err(|e| format!("\"{text}\" could not be sent ({e})"))
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn an_agents_life_passes_its_self_test() {
        let said = std::sync::Mutex::new(Vec::new());
        super::run(|line| said.lock().unwrap().push(line.to_owned())).await.unwrap();
        assert_eq!(said.lock().unwrap().len(), 8);
    }
}
