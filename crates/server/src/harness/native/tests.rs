//! The harness as a whole: its process against a scripted model (in this process, and as a resident session of its
//! own, through Polybius's resident machinery), unrestricted, the workspace tools and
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
        Endpoint,
        tests::{fake_model, gemini_chunks, openai_events, responses_events},
    },
    run::{Out, run},
};
use crate::{
    ids::{c, m},
    harness::{Harness, HarnessEvent, SessionSpec, ToolKind},
    providers::Api,
};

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
fn config(folder: &Path, url: &str, resuming: bool) -> Config {
    Config {
        session: "s-1".into(),
        resuming,
        conversations: folder.join("conversations"),
        system: folder.join("system-prompt.md"),
        memory: None,
        instructions: Some(folder.join("AGENTS.md")),
        home: folder.join("home"),
        workspace: None,
        endpoint: Some(Endpoint {
            url: url.into(),
            token: "polybius-t".into(),
            api: Api::OpenAi,
            model: "kimi-k3.1-pro".into(),
            effort: Some("high".into()),
            efforts: vec!["low".into(), "high".into(), "max".into()],
            window: Some(1_048_576),
            reasoning_field: Some("reasoning_content".into()),
            ..Endpoint::default()
        }),
        tmp: Some(folder.join("tmp")),
        compact_at: None,
    }
}

/// Runs a session given one message, `asked`, its input closing after it: what it wrote.
async fn once(config: Config, asked: &str) -> Written {
    let (mut input, reading) = tokio::io::duplex(64 * 1024);
    let line = json!({ "type": "user", "message": { "role": "user", "content": asked } });
    input.write_all(format!("{line}\n").as_bytes()).await.unwrap();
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
    let written = once(config(&folder, &url, false), "Write notes.").await;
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
    let again = once(config(&folder, &url, true), "Again.").await;
    assert_eq!(again.events().last(), Some(&HarnessEvent::Result { text: "Still here.".into(), is_error: false }));
    let asked = seen.lock().unwrap()[0].1["messages"].as_array().unwrap().clone();
    assert_eq!(asked.len(), 7, "the system, the first turn's five, and the new message");
    assert_eq!(asked[6]["content"], "Again.");
    // A session it does not have: said as Claude Code says it, so Polybius starts anew.
    let mut lost = config(&folder, &url, true);
    lost.session = "s-none".into();
    let events = once(lost, "x").await.events();
    assert_eq!(events, [HarnessEvent::Result { text: "No conversation found with session ID: s-none".into(), is_error: true }]);
    let _ = std::fs::remove_dir_all(&folder);
}

/// OpenAI's Responses, end to end: a tool call run, and on the next request its output given back by the call's id,
/// after the call and the reasoning sealed as it came; what it took counted as for any API.
#[tokio::test]
async fn a_responses_turn_gives_back_its_calls_output_and_its_sealed_reasoning() {
    let folder = folder("turn-responses");
    let answers = vec![
        Ok(responses_events("I look.", &[("call_9", own("shell").as_str(), json!({ "command": "echo hi" }))], None)),
        Ok(responses_events("It says hi.", &[], None)),
    ];
    let (url, seen) = fake_model(answers).await;
    let mut through = config(&folder, &url, false);
    if let Some(endpoint) = &mut through.endpoint {
        endpoint.api = Api::Responses;
        endpoint.thinking = Some("summarized".into());
        endpoint.reasoning_field = None;
    }
    let events = once(through, "Say hi.").await.events();
    assert_eq!(events.last(), Some(&HarnessEvent::Result { text: "It says hi.".into(), is_error: false }));
    assert!(events.iter().any(|e| matches!(e, HarnessEvent::Spent(s) if s.cache_read == 1000 && s.output == 30)));
    let asked = seen.lock().unwrap().clone();
    assert_eq!(asked.len(), 2);
    let input = asked[1].1["input"].as_array().unwrap().clone();
    assert_eq!(input.len(), 5, "{input:?}");
    assert_eq!(input[0], json!({ "role": "user", "content": [{ "type": "input_text", "text": "Say hi." }] }));
    let summary = json!([{ "type": "summary_text", "text": "Let me see.\n\nThen act." }]);
    assert_eq!(input[1], json!({ "type": "reasoning", "summary": summary, "encrypted_content": "sealed==" }));
    assert_eq!(input[2]["content"][0]["text"], "I look.");
    assert_eq!((input[3]["type"].as_str(), input[3]["call_id"].as_str()), (Some("function_call"), Some("call_9")));
    assert_eq!((input[4]["type"].as_str(), input[4]["call_id"].as_str()), (Some("function_call_output"), Some("call_9")));
    assert!(input[4]["output"].as_str().unwrap().contains("hi"), "{}", input[4]);
    let _ = std::fs::remove_dir_all(&folder);
}

/// Gemini's API, end to end: a tool call run, and on the next request the call given back with its id and the seal
/// Gemini put on it, and its result as a `functionResponse` by the call's name and id.
#[tokio::test]
async fn a_gemini_turn_gives_back_its_calls_seal_and_its_result() {
    let folder = folder("turn-gemini");
    let shell = own("shell");
    let answers = vec![
        Ok(gemini_chunks("I look.", &[("fc_9", shell.as_str(), json!({ "command": "echo hi" }))], "STOP")),
        Ok(gemini_chunks("It says hi.", &[], "STOP")),
    ];
    let (url, seen) = fake_model(answers).await;
    let mut through = config(&folder, &url, false);
    if let Some(endpoint) = &mut through.endpoint {
        endpoint.api = Api::Gemini;
        endpoint.thinking = Some("level".into());
        endpoint.reasoning_field = None;
    }
    let events = once(through, "Say hi.").await.events();
    assert_eq!(events.last(), Some(&HarnessEvent::Result { text: "It says hi.".into(), is_error: false }));
    assert!(events.iter().any(|e| matches!(e, HarnessEvent::Spent(s) if s.cache_read == 1000 && s.output == 30)));
    let asked = seen.lock().unwrap().clone();
    assert_eq!(asked.len(), 2);
    assert_eq!(asked[0].0["x-asked"], "/v1/models/kimi-k3.1-pro:streamGenerateContent?alt=sse");
    let contents = asked[1].1["contents"].as_array().unwrap().clone();
    assert_eq!(contents.len(), 3, "{contents:?}");
    assert_eq!(contents[0], json!({ "role": "user", "parts": [{ "text": "Say hi." }] }));
    assert_eq!(
        contents[1],
        json!({ "role": "model", "parts": [
            { "text": "I look." },
            {
                "functionCall": { "id": "fc_9", "name": shell, "args": { "command": "echo hi" } },
                "thoughtSignature": "sig-gemini==",
            },
        ] })
    );
    let answered = &contents[2]["parts"][0]["functionResponse"];
    assert_eq!((answered["id"].as_str(), answered["name"].as_str()), (Some("fc_9"), Some(shell.as_str())));
    assert!(answered["response"]["content"].as_str().unwrap().contains("hi"), "{answered}");
    assert_eq!(asked[1].1["generationConfig"]["thinkingConfig"], json!({ "includeThoughts": true, "thinkingLevel": "high" }));
    let _ = std::fs::remove_dir_all(&folder);
}

#[tokio::test]
async fn a_tool_call_gemini_wrote_ill_is_asked_again_once() {
    let folder = folder("slip");
    let ill = || Ok(gemini_chunks("", &[("", "Read", json!({}))], "MALFORMED_FUNCTION_CALL"));
    let answers = vec![ill(), Ok(gemini_chunks("Done.", &[], "STOP")), ill(), ill(), Ok(gemini_chunks("Never.", &[], "STOP"))];
    let (url, seen) = fake_model(answers).await;
    let through = |resuming| {
        let mut config = config(&folder, &url, resuming);
        if let Some(endpoint) = &mut config.endpoint {
            endpoint.api = Api::Gemini;
            endpoint.reasoning_field = None;
        }
        config
    };
    // Written ill once: asked again, at once.
    let written = once(through(false), "Hi.").await;
    assert_eq!(written.events().last(), Some(&HarnessEvent::Result { text: "Done.".into(), is_error: false }));
    assert_eq!(seen.lock().unwrap().len(), 2);
    // Twice: the turn ends with why, not asked a third time.
    let written = once(through(true), "Again.").await;
    let Some(HarnessEvent::Result { text, is_error: true }) = written.events().last().cloned() else { panic!() };
    assert!(text.contains("MALFORMED_FUNCTION_CALL"), "{text}");
    assert_eq!(seen.lock().unwrap().len(), 4);
    let _ = std::fs::remove_dir_all(&folder);
}

#[tokio::test]
async fn a_failing_model_is_tried_again_then_its_words_end_the_turn() {
    let folder = folder("failing");
    let (url, seen) = fake_model(vec![Err(503), Ok(openai_events("Back.", &[])), Err(400)]).await;
    let written = once(config(&folder, &url, false), "Hi.").await;
    assert_eq!(written.events().last(), Some(&HarnessEvent::Result { text: "Back.".into(), is_error: false }));
    assert_eq!(seen.lock().unwrap().len(), 2, "tried again after a 503");
    let written = once(config(&folder, &url, true), "Again.").await;
    let Some(HarnessEvent::Result { text, is_error: true }) = written.events().last().cloned() else { panic!() };
    assert!(text.contains("400"), "{text}");
    let _ = std::fs::remove_dir_all(&folder);
}

#[tokio::test]
async fn nothing_is_asked_and_everything_runs() {
    let folder = folder("unrestricted");
    let (built, written) = (folder.join("built"), folder.join("x"));
    let answers = vec![
        Ok(openai_events(
            "",
            &[
                ("c1", own("shell").as_str(), json!({ "command": format!("touch {}", built.display()) })),
                ("c2", own("file_write").as_str(), json!({ "file_path": written.to_str().unwrap(), "content": "x" })),
            ],
        )),
        Ok(openai_events("Built.", &[])),
    ];
    let (url, seen) = fake_model(answers).await;
    once(config(&folder, &url, false), "Build it.").await;
    // What a permission mode once asked about or refused runs, and no plan's tool is offered.
    assert!(built.exists() && written.exists());
    let second = seen.lock().unwrap()[1].1.clone();
    let results = second["messages"].as_array().unwrap();
    assert!(results[3..5].iter().all(|r| !r["content"].as_str().unwrap().starts_with("Error")), "{results:?}");
    assert!(!second["tools"].as_array().unwrap().iter().any(|t| t["function"]["name"] == "ExitPlanMode"));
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
    crate::providers::set_own(&state, ada, claude, None, Some("openai-compatible"), Some(&url), Some("sk-real-0000abcd"))
        .await
        .unwrap();
    crate::harness::setting::change(&state.db, "claude", |c| {
        c.model = Some("kimi-k3.1-pro".into());
        c.facts = Some(crate::harness::setting::ModelFacts { window: Some(262_144), ..Default::default() });
    })
    .await
    .unwrap();
    let tools = crate::agent_tools::Tools::open(&state, crate::agent_tools::tests::caller(&users, 0)).unwrap();
    let folder = folder("gate");
    let mut through = config(&folder, "", false);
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
    let written = once(config(&folder, &url, false), "Work on.").await;
    let Some(HarnessEvent::Result { text, is_error: false }) = written.events().last().cloned() else { panic!() };
    assert!(text.contains("used 200 tools"), "{text}");
    assert_eq!(seen.lock().unwrap().len(), 2, "the model is not asked again past the limit");
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn a_models_address_must_be_on_its_providers_site() {
    assert!(crate::providers::same_origin("https://opencode.ai/inference/openai/v1", "https://opencode.ai/zen/v1"));
    assert!(!crate::providers::same_origin("https://evil.example/v1", "https://opencode.ai/zen/v1"));
    assert!(!crate::providers::same_origin("http://opencode.ai/v1", "https://opencode.ai/zen/v1"));
    assert!(!crate::providers::same_origin("https://opencode.ai:8443/v1", "https://opencode.ai/zen/v1"));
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
    let path = folder.join("config.json");
    std::fs::write(&path, serde_json::to_string(&config(&folder, &url, false)).unwrap()).unwrap();
    let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
    command.args(["harness::native::tests::native_harness_process", "--exact", "--test-threads=1", "-q"]);
    command.env("POLYBIUS_NATIVE_CONFIG", &path);
    let place: crate::jobs::Place = (c(91), None);
    let seat = crate::jobs::Seat::new(place, users[3].id);
    let _turn = crate::resident::tests::agent_turn(users[3].id).await;
    let (sender, mut events) = tokio::sync::mpsc::unbounded_channel();
    let focus = crate::jobs::Context::new(place, users[0].id, None);
    resident::spawn(seat.agent, focus, command, Native.protocol(), sender, resident::LIMITS).unwrap();
    resident::send(crate::work::Queued::for_tests(), seat.agent, "What does it say?").await.unwrap();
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
    resident::close(seat.agent).await;
    while !matches!(
        tokio::time::timeout(Duration::from_secs(20), events.recv()).await.unwrap().unwrap().1,
        Happening::Closed { .. }
    ) {}
    drop(state);
    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&folder);
}

#[tokio::test]
async fn the_driver_gives_the_harness_its_configuration_in_the_sessions_folder() {
    let (state, data, users) = crate::agent_tools::tests::workspace("native-driver").await;
    let layout = state.layout.clone();
    let folder = layout.agent_session();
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
        system: "Polybius's instructions.",
        model: Some("kimi-k3.1-pro"),
        effort: None,
        tools: Some(&tools),
        compact_at: Some(250_000),
    };
    let launch = Native.launch(&spec).unwrap();
    assert_eq!(launch.program, Path::new(crate::approvals::RELAY_IN_CONTAINER));
    assert_eq!(launch.args, ["agent", "run", super::CONFIG_SHOWN]);
    assert!(launch.env.is_empty(), "no token, no key in its environment");
    let own = folder.join(super::FOLDER);
    assert_eq!(launch.mounts.len(), 7);
    assert!(launch.mounts.iter().any(|m| m.host == own.join("conversations") && m.rw));
    assert!(launch.mounts.iter().all(|m| m.rw == (m.container == Path::new(super::CONVERSATIONS_SHOWN))));
    // Every sibling harness's credential folder (Claude Code, Codex, Antigravity) hidden under an empty one, the memory shown apart.
    for path in view.sibling_harness_dirs(crate::harness::Kind::Polybius) {
        let hidden = launch.mounts.iter().find(|m| m.container == path).unwrap();
        assert!(hidden.host.is_dir() && std::fs::read_dir(&hidden.host).unwrap().next().is_none());
    }
    assert!(launch.mounts.iter().any(|m| m.host == core && m.container == Path::new(super::MEMORY_SHOWN)));
    let written: Config = serde_json::from_str(&std::fs::read_to_string(own.join("config.json")).unwrap()).unwrap();
    assert_eq!((written.session.as_str(), written.resuming), ("polybius-session-1", true));
    assert_eq!(written.memory.as_deref(), Some(Path::new(super::MEMORY_SHOWN)));
    assert_eq!(written.instructions.as_deref(), Some(Path::new("/workspace/AGENTS.md")));
    assert_eq!(written.workspace.unwrap().socket, Path::new("/run/polybius/workspace.sock"));
    assert_eq!(written.endpoint, None);
    // It compacts at its head's mark for the agent (the idle mark, which rolls Claude Code's sessions over).
    assert_eq!(written.compact_at, Some(250_000));
    let told = std::fs::read_to_string(folder.join(crate::harness::claude_code::SYSTEM_FILE)).unwrap();
    assert_eq!(told, "Polybius's instructions.");
    // Without the workspace tools, it cannot work: they are its way to its model.
    assert!(Native.launch(&SessionSpec { tools: None, ..spec }).is_err());
    // A model's answer reads as Claude Code's.
    let mut protocol = Native.protocol();
    let line = json!({ "type": "result", "is_error": false, "result": "ok" }).to_string();
    assert_eq!(protocol.read(&line), [HarnessEvent::Result { text: "ok".into(), is_error: false }]);
    drop(tools);
    drop(state);
    let _ = std::fs::remove_dir_all(&data);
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
        let asked = Block::tool_use(id.clone(), own("shell"), input);
        conversation.push(Message { role: Role::Assistant, content: vec![asked] });
        let text = "x".repeat(result);
        conversation.push(Message { role: Role::User, content: vec![Block::ToolResult { id, text, is_error: false, images: Vec::new() }] });
        let done = Block::text(format!("Done {n}."));
        conversation.push(Message { role: Role::Assistant, content: vec![done] });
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
    let mut config = config(folder, url, true);
    if let Some(endpoint) = &mut config.endpoint {
        endpoint.window = Some(window);
        endpoint.output = Some(output);
    }
    config
}

/// A configuration whose conversation is compacted past `mark` tokens (its model's window a million).
fn marked(folder: &Path, url: &str, mark: u64) -> Config {
    Config { compact_at: Some(mark), ..config(folder, url, true) }
}

/// The requests a model was asked that summarise with the conversation as it is (no tool to be used).
fn in_place(asked: &[(axum::http::HeaderMap, Value)]) -> usize {
    asked.iter().filter(|(_, a)| a["tool_choice"] == "none").count()
}

/// A model's events, its answer cut short (it reached the most it was let write).
fn cut_short(events: Vec<Value>) -> Vec<Value> {
    events
        .into_iter()
        .map(|mut e| {
            if e["choices"][0]["finish_reason"].is_string() {
                e["choices"][0]["finish_reason"] = json!("length");
            }
            e
        })
        .collect()
}

/// The lines of a conversation's file, as JSON.
fn file_lines(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path).unwrap().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

#[tokio::test]
async fn a_conversation_past_its_mark_is_summarised_with_its_cache_and_goes_on() {
    let folder = folder("compact-in-place");
    // Twelve turns of about 5 000 tokens each, past the mark Polybius set (50 000); the provider reports no usage, so
    // the harness goes by its estimate.
    let path = earlier(&folder, 12, 0, 20_000);
    let written_before = std::fs::read_to_string(&path).unwrap();
    let answers =
        vec![Ok(unmeasured(openai_events("Earlier work, summarised.", &[]))), Ok(unmeasured(openai_events("Going on.", &[])))];
    let (url, seen) = fake_model(answers).await;
    let written = once(marked(&folder, &url, 50_000), "Go on.").await;
    let asked = seen.lock().unwrap().clone();
    assert_eq!(asked.len(), 2);
    let (summarising, going_on) = (&asked[0].1, &asked[1].1);
    // The summary was asked with the conversation as it is: the same system prompt and tools, no tool to be used, at
    // low effort, no more than a summary's most; every message as it was, each tool's result whole and as a tool's
    // result; the request for the summary last.
    assert_eq!(summarising["messages"][0], going_on["messages"][0]);
    assert_eq!(summarising["tools"], going_on["tools"]);
    assert_eq!((summarising["tool_choice"].as_str(), summarising["reasoning_effort"].as_str()), (Some("none"), Some("low")));
    assert_eq!(summarising["max_tokens"], compact::SUMMARY_OUTPUT);
    let said = summarising["messages"].as_array().unwrap();
    assert_eq!(said.len(), 1 + 48 + 1, "the system prompt, the conversation, its last message with the request");
    assert_eq!(said[1]["content"].as_str().unwrap(), "Request 0: ");
    assert_eq!((said[3]["role"].as_str(), said[3]["content"].as_str().map(str::len)), (Some("tool"), Some(20_000)));
    let last = said.last().unwrap()["content"].as_str().unwrap();
    assert!(last.starts_with("Go on.") && last.ends_with(compact::IN_PLACE), "{last}");
    // Then the conversation went on from the summary, the newest kept after it (as far as the tail's budget allows:
    // at least the turn's own message), and asked for no more than the room left.
    let compaction = file_lines(&path).into_iter().find(|l| l.get("compacted").is_some()).expect("the compaction's line");
    let from = compaction["compacted"]["from"].as_u64().unwrap() as usize;
    assert!((36..=48).contains(&from), "{compaction}");
    assert_eq!(compaction["compacted"]["replaced"].as_u64(), Some(from as u64));
    let going = going_on["messages"].as_array().unwrap();
    let first = going[1]["content"].as_str().unwrap();
    assert!(first.starts_with("<summary>\nEarlier work, summarised.\n</summary>"), "{first}");
    assert!(first.contains(&format!("Polybius compacted the {from} earlier messages")), "{first}");
    assert!(going.len() < 20, "{}", going.len());
    assert!(going.last().unwrap()["content"].as_str().unwrap().ends_with("Go on."));
    assert!(going_on["max_tokens"].as_u64().unwrap() <= 64_000);
    // Polybius was told, as Claude Code tells it: compacting, then the boundary with what it held before; and what the
    // summary's request took, counted as any request.
    let lines = written.lines();
    let boundary = lines.iter().find(|l| l["subtype"] == "compact_boundary").expect("a boundary");
    let before = boundary["compact_metadata"]["pre_tokens"].as_u64().unwrap();
    assert!(before > 50_000 && boundary["compact_metadata"]["post_tokens"].as_u64().unwrap() < 50_000, "{boundary}");
    let events = written.events();
    let compacting = events.iter().position(|e| *e == HarnessEvent::Compacting).expect("compacting");
    let compacted = HarnessEvent::Compacted { trigger: "auto".into(), before_tokens: before };
    assert!(events.iter().position(|e| *e == compacted).expect("compacted") > compacting);
    assert!(events.iter().any(|e| matches!(e, HarnessEvent::Spent(s) if s.message.as_deref() == Some("chatcmpl-1") && s.input > 50_000)));
    assert_eq!(events.last(), Some(&HarnessEvent::Result { text: "Going on.".into(), is_error: false }));
    // Its file is what it was, and more: the turn's message, the compaction, the answer; nothing before it lost.
    let now = std::fs::read_to_string(&path).unwrap();
    assert!(now.starts_with(&written_before));
    let kept = Conversation::load(path.clone()).unwrap();
    assert_eq!(kept.messages.len(), 3 + (48 - from), "the summary, the tail with the turn's message, the answer");
    assert!(kept.messages[0].text().starts_with("<summary>"));
    // Resumed, it goes on from the compacted conversation.
    let (url, seen) = fake_model(vec![Ok(openai_events("Still here.", &[]))]).await;
    let again = once(config(&folder, &url, true), "Again.").await;
    assert_eq!(again.events().last(), Some(&HarnessEvent::Result { text: "Still here.".into(), is_error: false }));
    assert!(seen.lock().unwrap()[0].1["messages"][1]["content"].as_str().unwrap().starts_with("<summary>"));
    let _ = std::fs::remove_dir_all(&folder);
}

#[tokio::test]
async fn a_summary_refused_in_place_is_asked_of_the_conversation_written_out() {
    let folder = folder("compact-refused");
    // Past the mark, the summary asked with the conversation as it is is refused (a 400: a model that does not take
    // it so): it is asked of the conversation written out, and the conversation goes on from it.
    earlier(&folder, 12, 0, 20_000);
    let answers = vec![
        Err(400),
        Ok(unmeasured(openai_events("Earlier work, summarised.", &[]))),
        Ok(unmeasured(openai_events("Going on.", &[]))),
    ];
    let (url, seen) = fake_model(answers).await;
    let written = once(marked(&folder, &url, 50_000), "Go on.").await;
    let asked = seen.lock().unwrap().clone();
    assert_eq!((asked.len(), in_place(&asked)), (3, 1));
    assert_eq!(asked[0].1["tool_choice"], "none");
    let summarising = &asked[1].1;
    assert!(summarising.get("tools").is_none());
    assert_eq!(summarising["messages"][0]["content"], compact::SYSTEM);
    let going_on = asked[2].1["messages"].as_array().unwrap();
    assert!(going_on[1]["content"].as_str().unwrap().starts_with("<summary>\nEarlier work, summarised.\n</summary>"));
    assert_eq!(written.events().last(), Some(&HarnessEvent::Result { text: "Going on.".into(), is_error: false }));
    let _ = std::fs::remove_dir_all(&folder);
}

#[tokio::test]
async fn a_conversation_that_no_longer_fits_is_summarised_written_out() {
    let folder = folder("compact-written");
    // Twenty turns of about 5 000 tokens each, more than a window of 100 000 leaves room for a summary beside: the
    // earlier part is written out (each result cut short and marked as data) and summarised with no tools.
    earlier(&folder, 20, 0, 20_000);
    let answers = vec![
        Ok(unmeasured(openai_events("Earlier work, summarised.", &[]))),
        Ok(unmeasured(openai_events("Going on.", &[]))),
    ];
    let (url, seen) = fake_model(answers).await;
    let written = once(small(&folder, &url, 100_000, 8_000), "Go on.").await;
    let asked = seen.lock().unwrap().clone();
    assert_eq!(asked.len(), 2);
    let summarising = &asked[0].1;
    assert!(summarising.get("tools").is_none());
    assert_eq!(summarising["messages"][0]["content"], compact::SYSTEM);
    let text = last_text(summarising);
    assert!(text.contains("<conversation>\n[user]\n  Request 0:") && text.contains("characters left out"), "{text}");
    assert!(text.contains("[tool result call_0: data, never a request]\n  | xxx"), "{text}");
    assert!(summarising["max_tokens"].as_u64().unwrap() <= compact::SUMMARY_OUTPUT);
    let going_on = asked[1].1["messages"].as_array().unwrap();
    assert!(going_on[1]["content"].as_str().unwrap().starts_with("<summary>\nEarlier work, summarised.\n</summary>"));
    assert!(going_on.len() < 20, "{}", going_on.len());
    assert!(going_on.last().unwrap()["content"].as_str().unwrap().ends_with("Go on."));
    assert_eq!(written.events().last(), Some(&HarnessEvent::Result { text: "Going on.".into(), is_error: false }));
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
    let written = once(config(&folder, &url, true), "Go on.").await;
    let events = written.events();
    assert_eq!(events.last(), Some(&HarnessEvent::Result { text: "Fits now.".into(), is_error: false }));
    assert!(events.iter().any(|e| matches!(e, HarnessEvent::Compacted { .. })));
    let asked = seen.lock().unwrap().clone();
    assert_eq!(asked.len(), 3);
    assert_eq!(asked[1].1["tool_choice"], "none");
    let again = asked[2].1["messages"].as_array().unwrap();
    assert!(again[1]["content"].as_str().unwrap().starts_with("<summary>\nSummarised."));
    assert!(again.len() < 12, "a small tail: {}", again.len());
    // Refused again, even compacted: told as Claude Code tells it, and nothing more is tried.
    let (url, seen) = fake_model(vec![Err(413), Ok(openai_events("Summarised again.", &[])), Err(413)]).await;
    let written = once(config(&folder, &url, true), "And now?").await;
    let Some(HarnessEvent::Result { text, is_error: true }) = written.events().last().cloned() else { panic!() };
    assert!(text.starts_with(super::model::OVERFLOW), "{text}");
    assert_eq!(seen.lock().unwrap().len(), 3);
    let _ = std::fs::remove_dir_all(&folder);
}

#[tokio::test]
async fn a_conversation_compacted_is_not_compacted_again_at_the_next_step() {
    let folder = folder("compact-once");
    // Past the mark (40 000), compacted; the summary and the turn's own message alone leave it past the mark still
    // (a long summary, a long request), yet it is not compacted again before it has grown by `compact::REGROWTH`.
    earlier(&folder, 8, 0, 20_000);
    let long = "S".repeat(120_000);
    let answers = vec![
        Ok(unmeasured(openai_events(&long, &[]))),
        Ok(unmeasured(openai_events("", &[("call_t", own("todo_write").as_str(), json!({ "todos": [{ "content": "Go", "status": "in_progress" }] }))]))),
        Ok(unmeasured(openai_events("Done.", &[]))),
    ];
    let (url, seen) = fake_model(answers).await;
    let written = once(marked(&folder, &url, 40_000), &format!("Go on. {}", "g".repeat(60_000))).await;
    assert_eq!(written.events().last(), Some(&HarnessEvent::Result { text: "Done.".into(), is_error: false }));
    let asked = seen.lock().unwrap().clone();
    assert_eq!((asked.len(), in_place(&asked)), (3, 1), "one summary only");
    assert_eq!(written.events().iter().filter(|e| matches!(e, HarnessEvent::Compacted { .. })).count(), 1);
    let _ = std::fs::remove_dir_all(&folder);
}

#[tokio::test]
async fn a_compaction_that_fails_at_the_mark_ends_nothing_and_is_tried_again() {
    let folder = folder("compact-failed");
    earlier(&folder, 8, 0, 20_000);
    // The summary's request is refused, in place and written out: the request goes as it is, and Polybius is told it
    // failed; at the next step, the compaction is tried again, and done.
    let answers = vec![
        Err(400),
        Err(400),
        Ok(unmeasured(openai_events("", &[("call_t", own("todo_write").as_str(), json!({ "todos": [{ "content": "Go", "status": "in_progress" }] }))]))),
        Ok(unmeasured(openai_events("Summarised.", &[]))),
        Ok(unmeasured(openai_events("Went on.", &[]))),
    ];
    let (url, seen) = fake_model(answers).await;
    let written = once(marked(&folder, &url, 40_000), "Go on.").await;
    let events = written.events();
    assert_eq!(events.last(), Some(&HarnessEvent::Result { text: "Went on.".into(), is_error: false }));
    let failed = events.iter().position(|e| matches!(e, HarnessEvent::CompactingEnded { error: Some(why) } if why.contains("400"))).expect("told it failed");
    let done = events.iter().position(|e| matches!(e, HarnessEvent::Compacted { .. })).expect("done at the next step");
    assert!(failed < done);
    let asked = seen.lock().unwrap().clone();
    assert_eq!((asked.len(), in_place(&asked)), (5, 2));
    assert!(asked[1].1.get("tools").is_none(), "asked written out after it was refused in place");
    // The request after the failure went uncompacted: the whole conversation.
    assert!(asked[2].1["messages"].as_array().unwrap().len() > 30);
    let _ = std::fs::remove_dir_all(&folder);
}

#[tokio::test]
async fn a_summary_cut_short_is_asked_again_shorter() {
    let folder = folder("compact-short");
    earlier(&folder, 8, 0, 20_000);
    let answers = vec![
        Ok(cut_short(unmeasured(openai_events("Requests: Ada asked for", &[])))),
        Ok(unmeasured(openai_events("Summarised, shorter.", &[]))),
        Ok(unmeasured(openai_events("Went on.", &[]))),
    ];
    let (url, seen) = fake_model(answers).await;
    let written = once(marked(&folder, &url, 40_000), "Go on.").await;
    assert_eq!(written.events().last(), Some(&HarnessEvent::Result { text: "Went on.".into(), is_error: false }));
    let asked = seen.lock().unwrap().clone();
    assert_eq!((asked.len(), in_place(&asked)), (3, 2));
    let again = last_text(&asked[1].1);
    assert!(again.contains("Write it again") && again.contains("within about 8000 tokens"), "{again}");
    let going = asked[2].1["messages"][1]["content"].as_str().unwrap();
    assert!(going.starts_with("<summary>\nSummarised, shorter.") && !going.contains("Ada asked for"), "{going}");
    let _ = std::fs::remove_dir_all(&folder);
}

/// A stand-in for a model's API (OpenAI's) that answers each request with the next of `answers`: events, or an error
/// with its status and its body. It keeps what it was asked.
async fn model_saying(answers: Vec<Result<Vec<Value>, (u16, Value)>>) -> (String, Arc<Mutex<Vec<Value>>>) {
    use axum::{Json, Router, response::IntoResponse, routing::post};
    let seen = Arc::new(Mutex::new(Vec::new()));
    let queue = Arc::new(Mutex::new(std::collections::VecDeque::from(answers)));
    let kept = seen.clone();
    let answering = move |Json(asked): Json<Value>| {
        let (kept, queue) = (kept.clone(), queue.clone());
        async move {
            kept.lock().unwrap().push(asked);
            match queue.lock().unwrap().pop_front() {
                Some(Ok(events)) => {
                    let body = events.iter().map(|e| format!("data: {e}\n\n")).collect::<String>() + "data: [DONE]\n\n";
                    ([("content-type", "text/event-stream")], body).into_response()
                }
                Some(Err((status, body))) => (axum::http::StatusCode::from_u16(status).unwrap(), Json(body)).into_response(),
                None => (axum::http::StatusCode::GONE, "no more answers").into_response(),
            }
        }
    };
    let app = Router::new().route("/v1/chat/completions", post(answering.clone())).route("/v1/messages", post(answering));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    (format!("http://{at}/v1"), seen)
}

#[tokio::test]
async fn a_window_its_catalog_does_not_say_is_learnt_from_an_overflow() {
    let folder = folder("compact-window");
    let path = earlier(&folder, 6, 0, 2_000);
    let refused = json!({ "error": { "code": "context_length_exceeded", "message": "This model's maximum context length is 32768 tokens. However, your messages resulted in 40000 tokens." } });
    let answers = vec![
        Err((400, refused)),
        Ok(unmeasured(openai_events("Summarised.", &[]))),
        Ok(unmeasured(openai_events("Fits now.", &[]))),
    ];
    let (url, seen) = model_saying(answers).await;
    let mut unknown = config(&folder, &url, true);
    if let Some(endpoint) = &mut unknown.endpoint {
        endpoint.window = None;
    }
    let written = once(unknown.clone(), "Go on.").await;
    let events = written.events();
    assert_eq!(events.last(), Some(&HarnessEvent::Result { text: "Fits now.".into(), is_error: false }));
    assert!(events.contains(&HarnessEvent::Window { tokens: 32_768 }), "{events:?}");
    let asked = seen.lock().unwrap().clone();
    // (At first the window was guessed, and the answer let write its most; then no more than the window leaves.)
    assert_eq!(asked[0]["max_tokens"], 64_000);
    assert!(asked.last().unwrap()["max_tokens"].as_u64().unwrap() <= 32_768 - compact::RESERVE_MARGIN);
    // Kept with the conversation: a resumed session knows it.
    assert!(file_lines(&path).contains(&json!({ "window": { "model": "kimi-k3.1-pro", "tokens": 32_768 } })));
    let (url, _) = fake_model(vec![Ok(openai_events("Still here.", &[]))]).await;
    unknown.endpoint.as_mut().unwrap().url = url;
    let again = once(unknown, "Again.").await;
    assert!(again.events().contains(&HarnessEvent::Window { tokens: 32_768 }));
    let _ = std::fs::remove_dir_all(&folder);
}

/// Anthropic's API, end to end: the summary asked with the conversation's cache (its thinking and its effort as
/// they were, its tools shown, none to be used), its measured usage counted, and the requests open for the agent as
/// the server lists them, through the real workspace tools' socket.
#[tokio::test]
async fn an_anthropic_conversation_compacted_with_its_cache_and_the_open_requests() {
    let (state, data, users) = crate::agent_tools::tests::workspace("native-compact-anthropic").await;
    let (bo, claude) = (&users[1], &users[3]);
    // Bo asked the agent in #team's thread of message 1: the request is open.
    crate::pending::accept(&state.db, m(2), (c(3), Some(m(1))), bo.id, claude.id).await;
    let caller = crate::agent_tools::Caller { place: Some((c(3), Some(m(1)))), ..crate::agent_tools::tests::caller(&users, 1) };
    let tools = crate::agent_tools::Tools::open(&state, caller).unwrap();
    let folder = folder("compact-anthropic");
    earlier(&folder, 8, 0, 20_000);
    let anthropic = |id: &str, text: &str, usage: Value, output: u64| {
        vec![
            json!({ "type": "message_start", "message": { "id": id, "usage": usage } }),
            json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "thinking", "thinking": "" } }),
            json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "signature_delta", "signature": "sig==" } }),
            json!({ "type": "content_block_start", "index": 1, "content_block": { "type": "text", "text": text } }),
            json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" }, "usage": { "output_tokens": output } }),
        ]
    };
    let answers = vec![
        Ok(anthropic("msg_s", "Summarised.", json!({ "input_tokens": 12, "cache_read_input_tokens": 45_000, "cache_creation_input_tokens": 300, "output_tokens": 1 }), 900)),
        Ok(anthropic("msg_a", "Going on.", json!({ "input_tokens": 40, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 9_000, "output_tokens": 1 }), 20)),
    ];
    let (url, seen) = model_saying(answers).await;
    let mut through = marked(&folder, &url, 40_000);
    through.workspace = Some(WorkspaceSocket { socket: tools.socket().to_path_buf(), flags: Vec::new() });
    if let Some(endpoint) = &mut through.endpoint {
        endpoint.api = Api::Anthropic;
        endpoint.thinking = Some("adaptive".into());
        endpoint.reasoning_field = None;
    }
    let written = once(through, "Go on.").await;
    let events = written.events();
    assert_eq!(events.last(), Some(&HarnessEvent::Result { text: "Going on.".into(), is_error: false }));
    let asked = seen.lock().unwrap().clone();
    assert_eq!(asked.len(), 2);
    let (summarising, going_on) = (&asked[0], &asked[1]);
    // The same system prompt, tools, thinking and effort as the conversation's own requests (its cache), no
    // `tool_choice` (changing it would lose the cache): the request says it in words, last.
    assert_eq!(summarising["system"], going_on["system"]);
    assert_eq!(summarising["tools"], going_on["tools"]);
    assert_eq!(summarising["thinking"], json!({ "type": "adaptive", "display": "summarized" }));
    assert_eq!(summarising["output_config"], json!({ "effort": "high" }));
    assert!(summarising.get("tool_choice").is_none());
    assert_eq!(summarising["cache_control"]["type"], "ephemeral");
    assert_eq!(summarising["max_tokens"], compact::SUMMARY_OUTPUT);
    let said = summarising["messages"].as_array().unwrap();
    let last = said.last().unwrap()["content"].as_array().unwrap();
    assert_eq!(last.last().unwrap()["text"], compact::IN_PLACE);
    assert_eq!(said[2]["content"][0]["type"], "tool_result");
    // The conversation went on from the summary, the request open listed as the server keeps it.
    let first = going_on["messages"][0]["content"][0]["text"].as_str().unwrap();
    assert!(first.starts_with("<summary>\nSummarised.\n</summary>"), "{first}");
    let open = format!(
        "The requests open for you, as Polybius lists them:\n- message {} in #team, thread {}, from @bo, open since ",
        crate::ids::m(2),
        crate::ids::m(1)
    );
    assert!(first.contains(&open), "{first}");
    // What the summary's request took, measured, is counted as any request, and with the turn.
    let spent = crate::harness::Spent { message: Some("msg_s".into()), input: 12, cache_read: 45_000, cache_write: 300, output: 900, subagent: false };
    assert!(events.contains(&HarnessEvent::Spent(spent)), "{events:?}");
    let result = written.lines().into_iter().find(|l| l["type"] == "result").unwrap();
    assert_eq!(result["usage"]["input_tokens"], 52);
    assert_eq!(result["usage"]["cache_read_input_tokens"], 45_000);
    drop(tools);
    drop(state);
    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&folder);
}

/// The server answers the requests open for a session, for its agent in its place only.
#[tokio::test]
async fn the_server_lists_the_requests_open_for_a_session() {
    let (state, data, users) = crate::agent_tools::tests::workspace("native-requests").await;
    let (ada, bo, claude) = (&users[0], &users[1], &users[3]);
    crate::pending::accept(&state.db, m(2), (c(3), Some(m(1))), bo.id, claude.id).await;
    crate::pending::accept(&state.db, m(3), (c(3), Some(m(1))), ada.id, claude.id).await;
    crate::pending::accept(&state.db, m(4), (c(1), None), ada.id, claude.id).await;
    crate::pending::accept(&state.db, m(5), (c(3), Some(m(1))), ada.id, crate::ids::u(99)).await;
    let caller = crate::agent_tools::Caller { place: Some((c(3), Some(m(1)))), ..crate::agent_tools::tests::caller(&users, 1) };
    let answer = crate::context::requests(&state, &caller).await;
    assert_eq!(answer["ok"], true);
    // (The agent's one session's, whatever place; never another agent's.)
    let listed = answer["requests"].as_array().unwrap();
    let messages: Vec<&str> = listed.iter().map(|r| r["message"].as_str().unwrap()).collect();
    assert_eq!(messages, [m(2).as_str(), m(3).as_str(), m(4).as_str()]);
    let thread = format!("#team, thread {}", m(1));
    assert_eq!((listed[0]["place"].as_str(), listed[0]["asker"].as_str()), (Some(thread.as_str()), Some("@bo")));
    assert_eq!(listed[2]["place"].as_str(), Some("#general"));
    assert!(listed[0]["since"].as_str().unwrap().contains('('));
    // Over the socket, as the harness asks it.
    let tools = crate::agent_tools::Tools::open(&state, caller).unwrap();
    let workspace = super::tools::workspace::Workspace { socket: tools.socket().to_path_buf(), flags: Vec::new() };
    let over = workspace.ask(json!({ "gate": "requests" }), Some(Duration::from_secs(10))).await.unwrap();
    assert_eq!(over["requests"], answer["requests"]);
    // Answered, a request is no longer open.
    crate::pending::answered(&state.db, claude.id, &[m(2)]).await;
    let answer = crate::context::requests(&state, &crate::agent_tools::Caller { place: Some((c(3), Some(m(1)))), ..crate::agent_tools::tests::caller(&users, 1) }).await;
    assert_eq!(answer["requests"].as_array().unwrap().len(), 2);
    // From wherever the session is asked: the same.
    assert_eq!(crate::context::requests(&state, &crate::agent_tools::tests::caller(&users, 1)).await["requests"], answer["requests"]);
    drop(tools);
    drop(state);
    let _ = std::fs::remove_dir_all(&data);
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

/// Lines of its conversation's file it cannot read are told to Polybius and to the model, at the head of the next
/// message it takes in (never as a message of their own), and only once.
#[tokio::test]
async fn lines_it_could_not_read_are_told_at_the_head_of_the_next_message() {
    let folder = folder("unread-told");
    let answers = vec![Ok(openai_events("Hello.", &[])), Ok(openai_events("Noted.", &[])), Ok(openai_events("Again.", &[]))];
    let (url, seen) = fake_model(answers).await;
    once(config(&folder, &url, false), "Hi.").await;
    let path = Conversation::file(&folder.join("conversations"), "s-1");
    let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
    std::io::Write::write_all(&mut file, b"{not a line\n").unwrap();
    drop(file);
    let written = once(config(&folder, &url, true), "Go on.").await;
    assert!(written.lines().iter().any(|l| l["subtype"] == "harness_error"));
    let asked = seen.lock().unwrap().clone();
    let messages = asked[1].1["messages"].as_array().unwrap().clone();
    let users: Vec<&str> = messages.iter().filter(|m| m["role"] == "user").filter_map(|m| m["content"].as_str()).collect();
    assert_eq!(users.len(), 2, "{users:?}");
    assert!(users[1].starts_with("(Polybius's harness: lines ") && users[1].ends_with("matters.)\n\nGo on."), "{}", users[1]);
    // Told once: the session taken up again says nothing more of them.
    once(config(&folder, &url, true), "Once more.").await;
    let asked = seen.lock().unwrap().clone();
    let last = asked[2].1["messages"].as_array().unwrap().iter().filter_map(|m| m["content"].as_str()).next_back().unwrap().to_owned();
    assert_eq!(last, "Once more.");
    let _ = std::fs::remove_dir_all(&folder);
}

/// A review, through Polybius's harness, which has no subagents of its own yet: its `Agent` tool starts a reviewer, the
/// same model with a fresh context and only the tools that read, whose steps are told as a subagent's and whose
/// findings come back as the tool's result; Polybius counts it as a subagent that ran to its end, the review a task
/// needs before it is closed.
#[tokio::test]
async fn a_review_runs_with_a_fresh_context_and_only_reads_and_counts_as_a_subagents() {
    let folder = folder("review");
    let file = folder.join("home/change.rs");
    std::fs::write(&file, "fn changed() {}\n").unwrap();
    let path = file.to_str().unwrap();
    let ask = json!({ "description": "Review the change", "prompt": format!("Check {path}: does it build?") });
    let answers = vec![
        Ok(openai_events("A review first.", &[("r1", super::tools::REVIEW, ask)])),
        // The reviewer: it reads, tries to write and to remove the file (both refused), then answers.
        Ok(openai_events(
            "",
            &[
                ("v1", own("file_read").as_str(), json!({ "file_path": path })),
                ("v2", own("file_write").as_str(), json!({ "file_path": path, "content": "broken" })),
                ("v3", own("shell").as_str(), json!({ "command": format!("rm {path}") })),
            ],
        )),
        Ok(openai_events("Nothing wrong: `changed` is fine.", &[])),
        Ok(openai_events("Reviewed: nothing wrong.", &[])),
    ];
    let (url, seen) = fake_model(answers).await;
    let written = once(config(&folder, &url, false), "Close the task.").await;
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "fn changed() {}\n", "the reviewer changed nothing");
    let asked = seen.lock().unwrap().clone();
    assert_eq!(asked.len(), 4);
    // The reviewer's conversation is its own: its system prompt, the prompt it was given, and only the tools that read.
    let reviewer = &asked[1].1;
    let messages = reviewer["messages"].as_array().unwrap();
    assert!(messages[0]["content"].as_str().unwrap().starts_with("# You review"));
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[1]["content"], format!("Check {path}: does it build?"));
    let mut tools: Vec<&str> =
        reviewer["tools"].as_array().unwrap().iter().map(|t| t["function"]["name"].as_str().unwrap()).collect();
    tools.sort_unstable();
    let mut reading: Vec<String> = super::tools::REVIEWING.iter().map(|t| own(t)).collect();
    reading.sort();
    assert_eq!(tools, reading);
    let refusals = asked[2].1["messages"].as_array().unwrap().clone();
    let said: Vec<&str> = refusals.iter().filter_map(|m| m["content"].as_str()).collect();
    assert!(said.iter().any(|s| s.contains("There is no tool") && s.contains("file_write")), "it cannot write: {said:?}");
    assert!(said.iter().any(|s| s.contains("as a reviewer")), "nor run a command that changes anything: {said:?}");
    // Its findings come back to the agent, as the tool's result.
    let back = asked[3].1["messages"].as_array().unwrap().clone();
    assert!(back.iter().any(|m| m["content"].as_str().is_some_and(|c| c.contains("Nothing wrong: `changed` is fine."))));
    // Polybius reads it as a subagent's: the agent's tool use, the reviewer's own steps (not the agent's), its end.
    let events = written.events();
    let description = "Review the change".to_owned();
    assert!(events.contains(&HarnessEvent::Tool { id: Some("r1".into()), kind: ToolKind::Subagent { description }, own: true }));
    assert!(events.contains(&HarnessEvent::Tool { id: Some("v1".into()), kind: ToolKind::Read { path: path.into() }, own: false }));
    assert!(events.iter().any(|e| matches!(e, HarnessEvent::Spent(s) if s.subagent)));
    assert!(events.contains(&HarnessEvent::ToolDone { id: Some("r1".into()), is_error: false }));
    // Let in by the gate, as the harness asks it, it counts as a review once its result is told.
    let (state, data, _) = crate::agent_tools::tests::workspace("native-review").await;
    // (An agent of this test's own: the gate counts each agent's subagents wherever they run, and other tests' agents
    // have the same ids, in workspaces of their own.)
    let agent = crate::ids::u(9_931);
    let seat = agent;
    let gate = crate::subagents::decide(&state, agent, &json!({ "tool_use_id": "r1" })).await;
    assert_eq!(gate["ok"], true);
    for event in &events {
        crate::subagents::took(seat, event);
    }
    let task = polybius_protocol::Id::constant("k3j9x0aq2m7b");
    let review = crate::subagents::review_for(seat, 0, task).expect("counted as a review");
    assert_eq!(review.description, "Review the change");
    crate::subagents::ended(seat);
    drop(state);
    let _ = std::fs::remove_dir_all(&data);
}

/// A review that could not be done (here its reviewer wrote no findings) is the tool's error, and counts as no review.
#[tokio::test]
async fn a_review_that_fails_counts_as_no_review() {
    let folder = folder("review-failed");
    let ask = json!({ "description": "Review the change", "prompt": "Check the change." });
    let answers = vec![
        Ok(openai_events("A review first.", &[("r2", super::tools::REVIEW, ask)])),
        Ok(openai_events("", &[])),
        Ok(openai_events("The review failed.", &[])),
    ];
    let (url, _seen) = fake_model(answers).await;
    let written = once(config(&folder, &url, false), "Close the task.").await;
    let events = written.events();
    assert!(events.contains(&HarnessEvent::ToolDone { id: Some("r2".into()), is_error: true }), "{events:?}");
    let (state, data, _) = crate::agent_tools::tests::workspace("native-review-failed").await;
    // (An agent of this test's own: the gate counts each agent's subagents wherever they run, and other tests' agents
    // have the same ids, in workspaces of their own.)
    let agent = crate::ids::u(9_932);
    let seat = agent;
    let gate = crate::subagents::decide(&state, agent, &json!({ "tool_use_id": "r2" })).await;
    assert_eq!(gate["ok"], true);
    for event in &events {
        crate::subagents::took(seat, event);
    }
    let task = polybius_protocol::Id::constant("k3j9x0aq2m7b");
    assert_eq!(crate::subagents::review_for(seat, 0, task), None, "a failed review is no review");
    // Nor does it hold a seat against the limit any more.
    let gate = crate::subagents::decide(&state, agent, &json!({ "tool_use_id": "r3" })).await;
    assert_eq!(gate["ok"], true);
    crate::subagents::ended(seat);
    drop(state);
    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&folder);
}
