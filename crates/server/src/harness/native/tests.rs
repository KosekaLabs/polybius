//! The harness as a whole: its process against a scripted model (in this process, and as a resident session of its
//! own, through Polybius's resident machinery), its permissions through an approvals socket, the workspace tools and
//! the model reached through the real gateway, and its driver's launch.

use std::{
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;

use super::{
    Config, Native, WorkspaceSocket, compact,
    conversation::{Block, Conversation, Message, Role},
    model::{
        Api, Endpoint,
        tests::{fake_model, openai_events},
    },
    run::{Out, run},
};
use crate::harness::{Harness, HarnessEvent, SessionSpec, ToolKind};

/// One of Polybius's own tools, by the name its model calls it.
fn own(tool: &str) -> String {
    format!("{}{tool}", super::tools::workspace::prefix())
}

/// A writer the tests read back.
#[derive(Clone, Default)]
struct Written(Arc<Mutex<Vec<u8>>>);

impl Write for Written {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Written {
    /// The lines written, as JSON.
    fn lines(&self) -> Vec<Value> {
        let text = String::from_utf8(self.0.lock().unwrap().clone()).unwrap();
        text.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }

    /// What Polybius reads of them, through Claude Code's protocol.
    fn events(&self) -> Vec<HarnessEvent> {
        self.lines().iter().flat_map(crate::harness::claude_code::events).collect()
    }
}

/// A folder of the test's own, made anew.
fn folder(name: &str) -> PathBuf {
    let folder = std::env::temp_dir().join(format!("polybius-native-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(folder.join("conversations")).unwrap();
    std::fs::create_dir_all(folder.join("home")).unwrap();
    std::fs::write(folder.join("system-prompt.md"), "# Polybius's manual for agents\n\nBe useful.").unwrap();
    folder
}

/// A configuration in `folder`, with the model fixed at `url`.
fn config(folder: &Path, url: &str, mode: &str, resuming: bool) -> Config {
    Config {
        session: "s-1".into(),
        resuming,
        resident: false,
        permissions: mode.into(),
        conversations: folder.join("conversations"),
        system: folder.join("system-prompt.md"),
        memory: None,
        instructions: folder.join("AGENTS.md"),
        home: folder.join("home"),
        workspace: None,
        approvals: None,
        endpoint: Some(Endpoint {
            url: url.into(),
            token: "polybius-t".into(),
            api: Api::OpenAi,
            model: "kimi-k3.1-pro".into(),
            effort: Some("high".into()),
            window: Some(1_048_576),
            reasoning_field: Some("reasoning_content".into()),
            ..Endpoint::default()
        }),
        tmp: Some(folder.join("tmp")),
        compact_at: None,
    }
}

/// Runs one piece of work run once, asked `asked`: what it wrote.
async fn once(config: Config, asked: &str) -> Written {
    let (mut input, reading) = tokio::io::duplex(64 * 1024);
    input.write_all(asked.as_bytes()).await.unwrap();
    drop(input);
    let written = Written::default();
    let out = Out::new(Box::new(written.clone()));
    tokio::time::timeout(Duration::from_secs(30), run(config, reading, out)).await.expect("in time");
    written
}

#[tokio::test]
async fn a_turn_runs_its_tools_and_says_it_as_claude_code_would() {
    let folder = folder("turn");
    let file = folder.join("home/notes.md");
    let path = file.to_str().unwrap();
    let answers = vec![
        Ok(openai_events(
            "I write it, then look.",
            &[
                ("call_1", own("file_write").as_str(), json!({ "file_path": path, "content": "hello\n" })),
                ("call_2", own("shell").as_str(), json!({ "command": format!("cat {path}") })),
            ],
        )),
        Ok(openai_events("Done: notes.md holds hello.", &[])),
    ];
    let (url, seen) = fake_model(answers).await;
    let written = once(config(&folder, &url, "bypass", false), "Write notes.").await;
    let events = written.events();
    // A turn: its beginning, the message taken, both tool uses and their ends, what the requests held, its window, its
    // answer.
    assert_eq!(events.first(), Some(&HarnessEvent::Began));
    assert!(events.contains(&HarnessEvent::Taken));
    assert!(events.contains(&HarnessEvent::Tool {
        id: Some("call_1".into()),
        kind: ToolKind::Write { path: path.into() },
        own: true
    }));
    let done = events.iter().filter(|e| matches!(e, HarnessEvent::ToolDone { .. })).count();
    assert_eq!(done, 2);
    assert!(events.contains(&HarnessEvent::Usage { context: 1200 }));
    assert!(events.iter().any(|e| matches!(e, HarnessEvent::Spent(s) if s.cache_read == 1000 && s.output == 30)));
    assert!(events.contains(&HarnessEvent::Window { tokens: 1_048_576 }));
    assert_eq!(events.last(), Some(&HarnessEvent::Result { text: "Done: notes.md holds hello.".into(), is_error: false }));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "hello\n");
    // The model was given the system prompt (the harness's words, Polybius's), the tools, the results with the server's
    // time, and its thought back.
    let asked = seen.lock().unwrap().clone();
    assert_eq!(asked.len(), 2);
    let system = asked[0].1["messages"][0]["content"].as_str().unwrap().to_owned();
    assert!(system.starts_with("# How you work") && system.contains("Be useful."), "{system}");
    let names: Vec<&str> =
        asked[0].1["tools"].as_array().unwrap().iter().map(|t| t["function"]["name"].as_str().unwrap()).collect();
    for name in super::tools::NAMES {
        assert!(names.contains(&own(name).as_str()), "{name} in {names:?}");
    }
    let second = asked[1].1["messages"].as_array().unwrap().clone();
    assert_eq!(second[1]["content"], "Write notes.");
    assert_eq!(second[2]["reasoning_content"], "Let me see.");
    let looked = second[4]["content"].as_str().unwrap();
    assert!(looked.contains("hello") && looked.contains("the server's time"), "{looked}");
    // Kept, then carried on: the conversation as it was, and the new message after it.
    let kept = Conversation::load(Conversation::file(&folder.join("conversations"), "s-1")).unwrap();
    assert_eq!(kept.messages.len(), 4);
    let (url, seen) = fake_model(vec![Ok(openai_events("Still here.", &[]))]).await;
    let again = once(config(&folder, &url, "bypass", true), "Again.").await;
    assert_eq!(again.events().last(), Some(&HarnessEvent::Result { text: "Still here.".into(), is_error: false }));
    let asked = seen.lock().unwrap()[0].1["messages"].as_array().unwrap().clone();
    assert_eq!(asked.len(), 7, "the system, the first turn's five, and the new message");
    assert_eq!(asked[6]["content"], "Again.");
    // A session it does not have: said as Claude Code says it, so Polybius starts anew.
    let mut lost = config(&folder, &url, "bypass", true);
    lost.session = "s-none".into();
    let events = once(lost, "x").await.events();
    assert_eq!(events, [HarnessEvent::Result { text: "No conversation found with session ID: s-none".into(), is_error: true }]);
    let _ = std::fs::remove_dir_all(&folder);
}

#[tokio::test]
async fn a_failing_model_is_tried_again_then_its_words_end_the_turn() {
    let folder = folder("failing");
    let (url, seen) = fake_model(vec![Err(503), Ok(openai_events("Back.", &[])), Err(400)]).await;
    let written = once(config(&folder, &url, "bypass", false), "Hi.").await;
    assert_eq!(written.events().last(), Some(&HarnessEvent::Result { text: "Back.".into(), is_error: false }));
    assert_eq!(seen.lock().unwrap().len(), 2, "tried again after a 503");
    let written = once(config(&folder, &url, "bypass", true), "Again.").await;
    let Some(HarnessEvent::Result { text, is_error: true }) = written.events().last().cloned() else { panic!() };
    assert!(text.contains("400"), "{text}");
    let _ = std::fs::remove_dir_all(&folder);
}

/// An approvals socket that answers every request as `allow` says, keeping what it was asked.
fn approvals(folder: &Path, allow: bool) -> (PathBuf, Arc<Mutex<Vec<Value>>>) {
    let socket = folder.join("approve.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let kept = asked.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut line = String::new();
            std::io::BufRead::read_line(&mut std::io::BufReader::new(&stream), &mut line).unwrap();
            kept.lock().unwrap().push(serde_json::from_str::<Value>(&line).unwrap());
            let answer = if allow { json!({ "allow": true }) } else { json!({ "allow": false, "message": "Bo said no." }) };
            writeln!(&stream, "{answer}").unwrap();
        }
    });
    (socket, asked)
}

#[tokio::test]
async fn what_the_mode_does_not_allow_is_asked_or_refused() {
    let folder = folder("asked");
    let (socket, asked) = approvals(&folder, false);
    let answers = vec![
        Ok(openai_events(
            "",
            &[("c1", own("shell").as_str(), json!({ "command": "cargo build" })), ("c2", own("shell").as_str(), json!({ "command": "ls" }))],
        )),
        Ok(openai_events("I could not build.", &[])),
    ];
    let (url, seen) = fake_model(answers).await;
    let mut asking = config(&folder, &url, "accept-edits", false);
    asking.approvals = Some(socket);
    once(asking, "Build it.").await;
    // The build was asked about (as Claude Code's card is), and refused with the people's words; the listing went.
    assert_eq!(asked.lock().unwrap().clone(), [json!({ "tool_name": "Bash", "input": { "command": "cargo build" } })]);
    let results = seen.lock().unwrap()[1].1["messages"].as_array().unwrap().clone();
    assert!(results[3]["content"].as_str().unwrap().starts_with("Error: Bo said no."), "{:?}", results[3]);
    assert!(!results[4]["content"].as_str().unwrap().starts_with("Error"), "{:?}", results[4]);
    // In plan mode, nothing is changed: a write is refused without asking, the plan's tool is offered.
    let (url, seen) = fake_model(vec![
        Ok(openai_events("", &[("c1", own("file_write").as_str(), json!({ "file_path": folder.join("x").to_str().unwrap(), "content": "x" }))])),
        Ok(openai_events("Planned.", &[])),
    ])
    .await;
    once(config(&folder, &url, "plan", false), "Change it.").await;
    let second = seen.lock().unwrap()[1].1.clone();
    assert!(second["messages"][3]["content"].as_str().unwrap().contains("plan mode"));
    assert!(second["tools"].as_array().unwrap().iter().any(|t| t["function"]["name"] == "ExitPlanMode"));
    assert!(!folder.join("x").exists());
    let _ = std::fs::remove_dir_all(&folder);
}

#[tokio::test]
async fn the_model_is_reached_through_the_gateway_and_the_workspace_tools_through_their_socket() {
    let (state, data, users) = crate::agent_tools::tests::workspace("native-gate").await;
    let (ada, claude) = (&users[0], &users[3]);
    crate::gateway::tests::started();
    let post = format!("{}parties", super::tools::workspace::prefix());
    let answers = vec![Ok(openai_events("", &[("c1", post.as_str(), json!({}))])), Ok(openai_events("Ada is here.", &[]))];
    let (url, seen) = fake_model(answers).await;
    // The agent works through Polybius's harness, with its own provider (an OpenAI-compatible server, its key).
    crate::harness::setting::change(&state.db, "claude", |c| c.harness = Some("polybius".into())).await.unwrap();
    let id =
        crate::providers::set_own(&state, ada, claude, None, Some("openai-compatible"), Some(&url), Some("sk-real-0000abcd"))
            .await
            .unwrap();
    crate::harness::setting::change(&state.db, "claude", |c| {
        c.provider = Some(id.to_string());
        c.model = Some("kimi-k3.1-pro".into());
        c.facts = Some(crate::harness::setting::ModelFacts { window: Some(262_144), ..Default::default() });
    })
    .await
    .unwrap();
    let tools = crate::agent_tools::Tools::open(&state, crate::agent_tools::tests::caller(&users, 0)).unwrap();
    let folder = folder("gate");
    let mut through = config(&folder, "", "bypass", false);
    through.endpoint = None;
    through.workspace = Some(WorkspaceSocket { socket: tools.socket().to_path_buf(), flags: Vec::new() });
    let written = once(through, "Who is here?").await;
    assert_eq!(written.events().last(), Some(&HarnessEvent::Result { text: "Ada is here.".into(), is_error: false }));
    assert!(written.events().contains(&HarnessEvent::Window { tokens: 262_144 }));
    // The provider got its key, never the token; the tool's answer went back to the model.
    let asked = seen.lock().unwrap().clone();
    assert_eq!(asked[0].0["authorization"], "Bearer sk-real-0000abcd");
    assert_eq!(asked[0].1["model"], "kimi-k3.1-pro");
    let names: Vec<String> =
        asked[0].1["tools"].as_array().unwrap().iter().map(|t| t["function"]["name"].as_str().unwrap().to_owned()).collect();
    assert!(names.contains(&post));
    assert!(asked[1].1["messages"][3]["content"].as_str().unwrap().contains("Ada"));
    // Set to Claude Code, its harness's way to the model is closed.
    crate::harness::setting::change(&state.db, "claude", |c| c.harness = Some("claude-code".into())).await.unwrap();
    let calls = crate::agent_tools::Calls::default();
    let refused = super::gate(&state, claude.id, &calls, false).await;
    assert_eq!(refused["ok"], false);
    drop(tools);
    drop(state);
    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&folder);
}

#[tokio::test]
async fn a_turn_ends_at_its_most_tool_steps() {
    let folder = folder("steps");
    let calls: Vec<(String, String, Value)> = (0..100)
        .map(|n| (format!("call_{n}"), own("todo_write"), json!({ "todos": [{ "content": "Step", "status": "pending" }] })))
        .collect();
    let calls: Vec<(&str, &str, Value)> = calls.iter().map(|(id, name, input)| (id.as_str(), name.as_str(), input.clone())).collect();
    let answers = vec![Ok(openai_events("", &calls)), Ok(openai_events("", &calls)), Ok(openai_events("Never asked.", &[]))];
    let (url, seen) = fake_model(answers).await;
    let written = once(config(&folder, &url, "bypass", false), "Work on.").await;
    let Some(HarnessEvent::Result { text, is_error: false }) = written.events().last().cloned() else { panic!() };
    assert!(text.contains("used 200 tools"), "{text}");
    assert_eq!(seen.lock().unwrap().len(), 2, "the model is not asked again past the limit");
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn a_models_address_must_be_on_its_providers_site() {
    assert!(super::same_origin("https://opencode.ai/inference/openai/v1", "https://opencode.ai/zen/v1"));
    assert!(!super::same_origin("https://evil.example/v1", "https://opencode.ai/zen/v1"));
    assert!(!super::same_origin("http://opencode.ai/v1", "https://opencode.ai/zen/v1"));
    assert!(!super::same_origin("https://opencode.ai:8443/v1", "https://opencode.ai/zen/v1"));
}

/// A stand-in for the harness's process in its container: this test binary, run again with
/// `POLYBIUS_NATIVE_CONFIG` set, runs `polybius agent run` on that configuration.
#[test]
fn native_harness_process() {
    let Some(config) = std::env::var_os("POLYBIUS_NATIVE_CONFIG") else { return };
    super::run::main(Some(&config.to_string_lossy().into_owned())).unwrap();
    std::process::exit(0);
}

#[tokio::test]
async fn a_resident_session_runs_through_polybius_as_claude_codes_does() {
    use crate::resident::{self, Happening};
    let (state, data, users) = crate::agent_tools::tests::workspace("native-resident").await;
    let folder = folder("resident");
    let answers = vec![
        Ok(openai_events("", &[("c1", own("file_read").as_str(), json!({ "file_path": folder.join("system-prompt.md").to_str().unwrap() }))])),
        Ok(openai_events("It says to be useful.", &[])),
    ];
    let (url, _) = fake_model(answers).await;
    let mut resident_config = config(&folder, &url, "bypass", false);
    resident_config.resident = true;
    let path = folder.join("config.json");
    std::fs::write(&path, serde_json::to_string(&resident_config).unwrap()).unwrap();
    let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
    command.args(["harness::native::tests::native_harness_process", "--exact", "--test-threads=1", "-q"]);
    command.env("POLYBIUS_NATIVE_CONFIG", &path);
    let place: crate::jobs::Place = (91, None);
    let seat = crate::jobs::Seat::new(place, users[3].id);
    let (sender, mut events) = tokio::sync::mpsc::unbounded_channel();
    resident::spawn(seat, users[0].id, command, Native.protocol(true), sender, resident::LIMITS).unwrap();
    resident::send(seat, "What does it say?").await.unwrap();
    let mut said = Vec::new();
    loop {
        let (_, happened) =
            tokio::time::timeout(Duration::from_secs(30), events.recv()).await.expect("in time").expect("an event");
        let ended = matches!(happened, Happening::Result { .. });
        said.push(happened);
        if ended {
            break;
        }
    }
    assert_eq!(said[0], Happening::Turn);
    assert!(said.contains(&Happening::Taken));
    assert!(said.iter().any(|h| matches!(h, Happening::Step(step) if step.starts_with("Reading"))), "{said:?}");
    assert!(said.contains(&Happening::Context { tokens: 1200 }));
    assert!(said.contains(&Happening::Window { tokens: 1_048_576 }));
    assert_eq!(said.last(), Some(&Happening::Result { text: "It says to be useful.".into(), is_error: false }));
    resident::close(seat).await;
    while !matches!(
        tokio::time::timeout(Duration::from_secs(20), events.recv()).await.unwrap().unwrap().1,
        Happening::Closed { .. }
    ) {}
    drop(state);
    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&folder);
}

#[tokio::test]
async fn the_driver_gives_the_harness_its_configuration_in_the_place_folder() {
    let (state, data, users) = crate::agent_tools::tests::workspace("native-driver").await;
    let layout = state.layout.clone();
    let place: crate::jobs::Place = (1, None);
    let folder = layout.session(place);
    let tools = crate::agent_tools::Tools::open(&state, crate::agent_tools::tests::caller(&users, 0)).unwrap();
    // (With the agent's memory, as Polybius binds it where Claude Code reads it.)
    let core = folder.join("core.md");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(&core, "# Memory").unwrap();
    let view = crate::work::tests::bare_view(&layout).with_memory(&core, &[]);
    let spec = SessionSpec {
        view: &view,
        folder: &folder,
        session: "polybius-session-1",
        resuming: true,
        resident: true,
        permissions: "auto",
        system: "Polybius's instructions.",
        model: Some("kimi-k3.1-pro"),
        effort: None,
        desk: None,
        tools: Some(&tools),
    };
    let launch = Native.launch(&spec).unwrap();
    assert_eq!(launch.program, Path::new(crate::approvals::RELAY_IN_CONTAINER));
    assert_eq!(launch.args, ["agent", "run", super::CONFIG_SHOWN]);
    assert!(launch.env.is_empty(), "no token, no key in its environment");
    let own = folder.join(super::FOLDER);
    assert_eq!(launch.mounts.len(), 5);
    assert!(launch.mounts.iter().any(|m| m.host == own.join("conversations") && m.rw));
    assert!(launch.mounts.iter().all(|m| m.rw == (m.container == Path::new(super::CONVERSATIONS_SHOWN))));
    // Claude Code's folder hidden under an empty one, the memory shown apart.
    let hidden = launch.mounts.iter().find(|m| m.container == view.config()).unwrap();
    assert!(hidden.host.is_dir() && std::fs::read_dir(&hidden.host).unwrap().next().is_none());
    assert!(launch.mounts.iter().any(|m| m.host == core && m.container == Path::new(super::MEMORY_SHOWN)));
    let written: Config = serde_json::from_str(&std::fs::read_to_string(own.join("config.json")).unwrap()).unwrap();
    assert_eq!((written.session.as_str(), written.resuming, written.resident), ("polybius-session-1", true, true));
    assert_eq!(written.permissions, "auto");
    assert_eq!(written.memory.as_deref(), Some(Path::new(super::MEMORY_SHOWN)));
    assert_eq!(written.instructions, Path::new("/workspace/AGENTS.md"));
    assert_eq!(written.workspace.unwrap().socket, Path::new("/run/polybius/workspace.sock"));
    assert_eq!((written.approvals, written.endpoint), (None, None));
    let told = std::fs::read_to_string(folder.join(crate::harness::claude_code::SYSTEM_FILE)).unwrap();
    assert_eq!(told, "Polybius's instructions.");
    // Without the workspace tools, it cannot work: they are its way to its model.
    assert!(Native.launch(&SessionSpec { tools: None, ..spec }).is_err());
    // A model's answer reads as Claude Code's.
    let mut protocol = Native.protocol(true);
    let line = json!({ "type": "result", "is_error": false, "result": "ok" }).to_string();
    assert_eq!(protocol.read(&line), [HarnessEvent::Result { text: "ok".into(), is_error: false }]);
    drop(tools);
    drop(state);
    let _ = std::fs::remove_dir_all(&data);
}

#[tokio::test]
async fn a_piece_of_work_run_once_through_polybius() {
    let (state, data, users) = crate::agent_tools::tests::workspace("native-once").await;
    let folder = folder("once");
    let (url, _) = fake_model(vec![Ok(openai_events("Done once.", &[]))]).await;
    let path = folder.join("config.json");
    std::fs::write(&path, serde_json::to_string(&config(&folder, &url, "bypass", false)).unwrap()).unwrap();
    let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
    command.args(["harness::native::tests::native_harness_process", "--exact", "--test-threads=1", "-q"]);
    command.env("POLYBIUS_NATIVE_CONFIG", &path);
    command.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    let child = command.spawn().unwrap();
    let job = crate::jobs::Job::unseen(&state, (2, None), users[3].id, users[0].id);
    let run = crate::jobs::follow(child, crate::harness::Kind::Polybius, Native.protocol(false), "Once", &job, None).await;
    assert!(run.began);
    assert_eq!(run.answer("an hour").unwrap(), "Done once.");
    drop(job);
    drop(state);
    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&folder);
}

/// A model's events without the usage its provider would report (as some do not).
fn unmeasured(events: Vec<Value>) -> Vec<Value> {
    events.into_iter().filter(|e| e.get("usage").is_none()).collect()
}

/// The text of the last message a request held.
fn last_text(asked: &Value) -> &str {
    asked["messages"].as_array().and_then(|m| m.last()).and_then(|m| m["content"].as_str()).unwrap_or_default()
}

/// A conversation of `turns` earlier turns, kept for the session `s-1` in `folder`: each a request (with `asked`
/// characters more), a command and its result (of `result` characters), and an answer. Its file.
fn earlier(folder: &Path, turns: usize, asked: usize, result: usize) -> PathBuf {
    let path = Conversation::file(&folder.join("conversations"), "s-1");
    let mut conversation = Conversation::new(path.clone());
    for n in 0..turns {
        conversation.push(Message::user(format!("Request {n}: {}", "r".repeat(asked))));
        let id = format!("call_{n}");
        let input = json!({ "command": "ls" });
        conversation.push(Message { role: Role::Assistant, content: vec![Block::ToolUse { id: id.clone(), name: own("shell"), input }] });
        let text = "x".repeat(result);
        conversation.push(Message { role: Role::User, content: vec![Block::ToolResult { id, text, is_error: false, images: Vec::new() }] });
        conversation.push(Message { role: Role::Assistant, content: vec![Block::Text { text: format!("Done {n}.") }] });
    }
    path
}

/// A stand-in for a model's API (OpenAI's) that tells the requests that summarise (asked with no tools) from the
/// others: a summary says which it is (a part's by its number, the parts' made one with how many, the whole's), any
/// other request is answered `answer`; no usage is reported. It keeps what it was asked.
async fn summarising_model(answer: &'static str) -> (String, Arc<Mutex<Vec<Value>>>) {
    use axum::{Json, Router, response::IntoResponse, routing::post};
    let seen = Arc::new(Mutex::new(Vec::new()));
    let kept = seen.clone();
    let answering = move |Json(asked): Json<Value>| {
        let kept = kept.clone();
        async move {
            let said = last_text(&asked).to_owned();
            let text = if asked.get("tools").is_some() {
                answer.to_owned()
            } else if said.starts_with(compact::MERGE) {
                format!("Merged {} parts.", said.matches("<summary part=").count())
            } else if let Some(rest) = said.strip_prefix("Below is part ") {
                format!("Part {} summary.", rest.split(' ').next().unwrap_or_default())
            } else {
                "Whole summary.".to_owned()
            };
            kept.lock().unwrap().push(asked);
            let events = unmeasured(openai_events(&text, &[]));
            let body = events.iter().map(|e| format!("data: {e}\n\n")).collect::<String>() + "data: [DONE]\n\n";
            ([("content-type", "text/event-stream")], body).into_response()
        }
    };
    let app = Router::new().route("/v1/chat/completions", post(answering));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    (format!("http://{at}/v1"), seen)
}

/// A configuration whose model has a window of `window` tokens, and writes `output` at most.
fn small(folder: &Path, url: &str, window: u64, output: u64) -> Config {
    let mut config = config(folder, url, "bypass", true);
    if let Some(endpoint) = &mut config.endpoint {
        endpoint.window = Some(window);
        endpoint.output = Some(output);
    }
    config
}

#[tokio::test]
async fn a_conversation_past_its_mark_is_compacted_by_its_estimate_and_goes_on() {
    let folder = folder("compact-estimate");
    // Twenty turns of about 5 000 tokens each, past the mark of a window of 100 000 (76 000: 8 000 for the answer, and
    // the margin); the provider reports no usage, so the harness goes by its estimate.
    let path = earlier(&folder, 20, 0, 20_000);
    let answers = vec![
        Ok(unmeasured(openai_events("Earlier work, summarised.", &[]))),
        Ok(unmeasured(openai_events("Going on.", &[]))),
    ];
    let (url, seen) = fake_model(answers).await;
    let written = once(small(&folder, &url, 100_000, 8_000), "Go on.").await;
    // The summary was asked first, of the same model, with no tools and its own system prompt, the earlier part written
    // out (its results cut short), its answer short too; then the conversation went on from it.
    let asked = seen.lock().unwrap().clone();
    assert_eq!(asked.len(), 2);
    let summarising = &asked[0].1;
    assert!(summarising.get("tools").is_none());
    assert_eq!(summarising["messages"][0]["content"], compact::SYSTEM);
    let text = last_text(summarising);
    assert!(text.contains("<conversation>\n[user]\nRequest 0:") && text.contains("characters left out"), "{text}");
    assert_eq!(summarising["model"], "kimi-k3.1-pro");
    let going_on = asked[1].1["messages"].as_array().unwrap();
    let first = going_on[1]["content"].as_str().unwrap();
    assert!(first.starts_with("<summary>\nEarlier work, summarised.\n</summary>"), "{first}");
    assert!(first.contains("Polybius compacted the"), "{first}");
    assert_eq!(going_on.last().unwrap()["content"], "Go on.");
    assert!(going_on.len() < 60, "{}", going_on.len());
    // Polybius was told, as Claude Code tells it: compacting, then the boundary with what it held before.
    let lines = written.lines();
    let boundary = lines.iter().find(|l| l["subtype"] == "compact_boundary").expect("a boundary");
    assert_eq!(boundary["compact_metadata"]["trigger"], "auto");
    let before = boundary["compact_metadata"]["pre_tokens"].as_u64().unwrap();
    assert!(before > 76_000, "{before}");
    let events = written.events();
    let compacting = events.iter().position(|e| *e == HarnessEvent::Compacting).expect("compacting");
    let compacted = HarnessEvent::Compacted { trigger: "auto".into(), before_tokens: before };
    assert!(events.iter().position(|e| *e == compacted).expect("compacted") > compacting);
    assert_eq!(events.last(), Some(&HarnessEvent::Result { text: "Going on.".into(), is_error: false }));
    // Its file was written anew, its compaction first; the one before kept whole beside it.
    let kept = Conversation::load(path.clone()).unwrap();
    let compaction = kept.compacted.clone().unwrap();
    assert_eq!((kept.compactions, compaction.before_tokens), (1, before));
    assert_eq!(kept.messages.len(), 81 - compaction.replaced + 2, "the summary, the tail, the answer");
    assert!(kept.messages[0].text().starts_with("<summary>"));
    let first_line = std::fs::read_to_string(&path).unwrap().lines().next().unwrap().to_owned();
    assert!(first_line.starts_with("{\"compacted\":"), "{first_line}");
    let before_file = Conversation::load(folder.join("conversations/s-1.1.jsonl")).unwrap();
    assert_eq!(before_file.messages.len(), 81);
    // Resumed, it goes on from the compacted conversation.
    let (url, seen) = fake_model(vec![Ok(openai_events("Still here.", &[]))]).await;
    let again = once(config(&folder, &url, "bypass", true), "Again.").await;
    assert_eq!(again.events().last(), Some(&HarnessEvent::Result { text: "Still here.".into(), is_error: false }));
    assert!(seen.lock().unwrap()[0].1["messages"][1]["content"].as_str().unwrap().starts_with("<summary>"));
    let _ = std::fs::remove_dir_all(&folder);
}

#[tokio::test]
async fn a_conversation_its_provider_says_is_too_long_is_compacted_and_asked_again() {
    let folder = folder("compact-overflow");
    // Well under the mark by its estimate, yet refused as too long: compacted with a small tail, then asked again.
    earlier(&folder, 6, 0, 2_000);
    let answers =
        vec![Err(413), Ok(openai_events("Summarised.", &[])), Ok(openai_events("Fits now.", &[]))];
    let (url, seen) = fake_model(answers).await;
    let written = once(config(&folder, &url, "bypass", true), "Go on.").await;
    let events = written.events();
    assert_eq!(events.last(), Some(&HarnessEvent::Result { text: "Fits now.".into(), is_error: false }));
    assert!(events.iter().any(|e| matches!(e, HarnessEvent::Compacted { .. })));
    let asked = seen.lock().unwrap().clone();
    assert_eq!(asked.len(), 3);
    assert!(asked[1].1.get("tools").is_none());
    let again = asked[2].1["messages"].as_array().unwrap();
    assert!(again[1]["content"].as_str().unwrap().starts_with("<summary>\nSummarised."));
    assert!(again.len() < 12, "a small tail: {}", again.len());
    // Refused again, even compacted: told as Claude Code tells it, and nothing more is tried.
    let (url, seen) = fake_model(vec![Err(413), Ok(openai_events("Summarised again.", &[])), Err(413)]).await;
    let written = once(config(&folder, &url, "bypass", true), "And now?").await;
    let Some(HarnessEvent::Result { text, is_error: true }) = written.events().last().cloned() else { panic!() };
    assert!(text.starts_with(super::model::OVERFLOW), "{text}");
    assert_eq!(seen.lock().unwrap().len(), 3);
    let _ = std::fs::remove_dir_all(&folder);
}

#[tokio::test]
async fn a_conversation_too_long_for_one_summary_is_summarised_in_parts() {
    let folder = folder("compact-parts");
    // Twelve turns of about 8 000 tokens each, for a model whose window is 60 000: its earlier part does not fit one
    // request, so it is summarised in parts, then the parts' summaries made one.
    earlier(&folder, 12, 30_000, 2_000);
    let (url, seen) = summarising_model("Going on.").await;
    let written = once(small(&folder, &url, 60_000, 4_000), "Go on.").await;
    assert_eq!(written.events().last(), Some(&HarnessEvent::Result { text: "Going on.".into(), is_error: false }));
    let asked = seen.lock().unwrap().clone();
    let parts: Vec<&Value> = asked.iter().filter(|a| last_text(a).starts_with("Below is part ")).collect();
    assert!(parts.len() >= 2, "{}", parts.len());
    assert!(last_text(parts[0]).starts_with(&format!("Below is part 1 of {}", parts.len())));
    let merges: Vec<&Value> = asked.iter().filter(|a| last_text(a).starts_with(compact::MERGE)).collect();
    assert_eq!(merges.len(), 1);
    for n in 1..=parts.len() {
        assert!(last_text(merges[0]).contains(&format!("Part {n} summary.")), "{}", last_text(merges[0]));
    }
    // Each request fit its window.
    for request in &asked {
        let size = request.to_string().len() as u64 / 4;
        assert!(size < 60_000, "{size}");
    }
    let last = asked.last().unwrap();
    assert!(last.get("tools").is_some());
    let first = last["messages"][1]["content"].as_str().unwrap();
    assert!(first.starts_with(&format!("<summary>\nMerged {} parts.", parts.len())), "{first}");
    assert_eq!(asked.len(), parts.len() + 2);
    let _ = std::fs::remove_dir_all(&folder);
}
