//! The bridge's sides, each spoken with as its harness's program would (its lines given, what the bridge sends it read
//! back), and what they write read as Polybius reads it (`claude_code::stream`).

use std::{
    io::Write,
    sync::{Arc, Mutex},
};

use serde_json::{Value, json};

use super::{
    Config, Mcp,
    acp::Acp,
    codex::Codex,
    run::{Flow, Out, Peer, SENT, Side},
};
use crate::harness::{HarnessEvent, Spent, ToolKind};

/// A writer whose bytes the test reads back.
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
    /// What Polybius reads of the lines written since last asked.
    fn events(&self) -> Vec<HarnessEvent> {
        let bytes = std::mem::take(&mut *self.0.lock().unwrap());
        let mut protocol = crate::harness::claude_code::stream();
        String::from_utf8(bytes).unwrap().lines().flat_map(|line| protocol.read(line)).collect()
    }
}

/// What the bridge sent the harness since last asked.
fn sent() -> Vec<Value> {
    SENT.with(|sent| std::mem::take(&mut *sent.borrow_mut()))
}

/// A session's configuration in a folder of the test's own.
fn config(name: &str, harness: &str, resuming: bool) -> (Config, std::path::PathBuf) {
    let folder = std::env::temp_dir().join(format!("polybius-bridge-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("system.md"), "You are an agent of the workspace.").unwrap();
    std::fs::write(folder.join("memory.md"), "Ada likes short answers.").unwrap();
    let config = Config {
        harness: harness.into(),
        program: "/bin/false".into(),
        session: "s-1".into(),
        resuming,
        state: folder.clone(),
        system: folder.join("system.md"),
        memory: Some(folder.join("memory.md")),
        workspace_instructions: None,
        socket: None,
        mcp: Mcp { name: "polybius-workspace".into(), command: "/run/polybius/polybius".into(), args: vec!["mcp-workspace".into()] },
        model: Some("gpt-6.2-sol".into()),
        effort: Some("max".into()),
        compact_at: Some(400_000),
        tool_timeout: 240,
    };
    (config, folder)
}

#[test]
fn codex_is_started_given_messages_and_read() {
    let (config, folder) = config("codex", "codex", false);
    let written = Written::default();
    let mut out = Out::new(Box::new(written.clone()), "s-1");
    let mut peer = Peer::detached(false);
    let mut codex = Codex::new(config.clone());
    sent();
    // Its command line: unrestricted by its own word, the workspace tools as its MCP server, compacting at the mark.
    let args = codex.args().join(" ");
    assert!(args.starts_with("app-server "), "{args}");
    assert!(args.contains(r#"mcp_servers."polybius-workspace".command="/run/polybius/polybius""#), "{args}");
    assert!(args.contains(r#"mcp_servers."polybius-workspace".args=["mcp-workspace"]"#), "{args}");
    assert!(args.contains("model_auto_compact_token_limit=400000"), "{args}");
    assert!(args.contains("project_doc_max_bytes=262144"), "{args}");
    // It says who it is, then starts the thread once answered.
    assert_eq!(codex.start(&mut peer, &mut out), Flow::Go);
    let first = sent();
    assert_eq!(first[0]["method"], "initialize");
    assert!(first[0].get("jsonrpc").is_none(), "Codex's JSON-RPC leaves the field out");
    // (A message that comes before its thread waits for it.)
    codex.message("Hello".into(), &mut peer, &mut out);
    assert!(sent().is_empty());
    codex.line(&json!({ "id": 1, "result": { "userAgent": "x" } }), &mut peer, &mut out);
    let thread = sent();
    assert_eq!(thread[0]["method"], "initialized");
    assert_eq!(thread[1]["method"], "thread/start");
    let params = &thread[1]["params"];
    assert_eq!((params["approvalPolicy"].as_str(), params["sandbox"].as_str()), (Some("never"), Some("danger-full-access")));
    assert_eq!(params["model"], "gpt-6.2-sol");
    let told = params["developerInstructions"].as_str().unwrap();
    assert!(told.contains("You are an agent") && told.contains("Ada likes short answers."), "{told}");
    // Its thread kept, the message waiting starts a turn, at Codex's own most for the most effort.
    codex.line(&json!({ "id": 2, "result": { "thread": { "id": "t-9" } } }), &mut peer, &mut out);
    assert_eq!(config.kept_id().as_deref(), Some("t-9"));
    let turn = sent();
    assert_eq!(turn[0]["method"], "turn/start");
    assert_eq!(turn[0]["params"]["threadId"], "t-9");
    assert_eq!(turn[0]["params"]["effort"], "xhigh");
    assert_eq!(turn[0]["params"]["input"][0]["text"], "Hello");
    assert!(written.events().is_empty(), "nothing is said taken before Codex takes it");
    codex.line(&json!({ "id": 3, "result": { "turn": { "id": "u-1" } } }), &mut peer, &mut out);
    assert_eq!(written.events(), [HarnessEvent::Began, HarnessEvent::Taken]);
    // A message while it works steers the turn, taken once Codex says so.
    codex.message("One more thing".into(), &mut peer, &mut out);
    let steer = sent();
    assert_eq!((steer[0]["method"].as_str(), steer[0]["params"]["expectedTurnId"].as_str()), (Some("turn/steer"), Some("u-1")));
    codex.line(&json!({ "id": 4, "result": {} }), &mut peer, &mut out);
    assert_eq!(written.events(), [HarnessEvent::Taken]);
    // Its tool uses, in Claude Code's words.
    let item = json!({ "type": "commandExecution", "id": "c-1", "command": "cargo test", "status": "inProgress" });
    codex.line(&json!({ "method": "item/started", "params": { "item": item } }), &mut peer, &mut out);
    let done = json!({ "type": "commandExecution", "id": "c-1", "command": "cargo test", "status": "failed" });
    codex.line(&json!({ "method": "item/completed", "params": { "item": done } }), &mut peer, &mut out);
    let call = json!({ "type": "mcpToolCall", "id": "m-1", "server": "polybius-workspace", "tool": "send", "arguments": { "to": "@ada" }, "status": "completed" });
    codex.line(&json!({ "method": "item/completed", "params": { "item": call } }), &mut peer, &mut out);
    assert_eq!(
        written.events(),
        [
            HarnessEvent::Tool { id: Some("c-1".into()), kind: ToolKind::Shell { command: "cargo test".into() }, own: true },
            HarnessEvent::ToolDone { id: Some("c-1".into()), is_error: true },
            HarnessEvent::Tool {
                id: Some("m-1".into()),
                kind: ToolKind::Mcp { server: "polybius-workspace".into(), tool: "send".into() },
                own: true
            },
            HarnessEvent::ToolDone { id: Some("m-1".into()), is_error: false },
        ]
    );
    // Its subagents, by the call that spawned each.
    let spawn = json!({ "type": "collabAgentToolCall", "id": "sa-1", "tool": "spawnAgent", "prompt": "Review the change", "receiverThreadIds": ["th-2"], "status": "completed" });
    codex.line(&json!({ "method": "item/completed", "params": { "item": spawn } }), &mut peer, &mut out);
    let started = json!({ "type": "subAgentActivity", "id": "act-1", "kind": "started", "agentThreadId": "th-2" });
    codex.line(&json!({ "method": "item/completed", "params": { "item": started } }), &mut peer, &mut out);
    let ended = json!({ "type": "subAgentActivity", "id": "act-2", "kind": "completed", "agentThreadId": "th-2" });
    codex.line(&json!({ "method": "item/completed", "params": { "item": ended } }), &mut peer, &mut out);
    use crate::harness::SubagentEvent;
    assert_eq!(
        written.events(),
        [
            HarnessEvent::Tool { id: Some("sa-1".into()), kind: ToolKind::Subagent { description: "Review the change".into() }, own: true },
            HarnessEvent::ToolDone { id: Some("sa-1".into()), is_error: false },
            HarnessEvent::Subagent(SubagentEvent::Started { id: "sa-1".into(), task: Some("th-2".into()), background: true }),
            HarnessEvent::Subagent(SubagentEvent::Ended { id: Some("sa-1".into()), task: Some("th-2".into()), failed: false }),
        ]
    );
    // What each request took, the context and the window.
    let usage = json!({ "threadId": "t-9", "turnId": "u-1", "tokenUsage": {
        "last": { "inputTokens": 50_000, "cachedInputTokens": 45_000, "outputTokens": 900, "reasoningOutputTokens": 300, "totalTokens": 50_900 },
        "total": { "inputTokens": 50_000, "cachedInputTokens": 45_000, "outputTokens": 900, "reasoningOutputTokens": 300, "totalTokens": 50_900 },
        "modelContextWindow": 400_000 } });
    codex.line(&json!({ "method": "thread/tokenUsage/updated", "params": usage }), &mut peer, &mut out);
    assert_eq!(
        written.events(),
        [
            HarnessEvent::Spent(Spent {
                message: Some("codex-u-1-1".into()),
                input: 5000,
                cache_read: 45_000,
                cache_write: 0,
                output: 900,
                subagent: false
            }),
            HarnessEvent::Usage { context: 50_000 },
            HarnessEvent::Window { tokens: 400_000 },
        ]
    );
    // Its approvals, were it to ask any, are granted.
    codex.line(&json!({ "id": 70, "method": "item/commandExecution/requestApproval", "params": {} }), &mut peer, &mut out);
    assert_eq!(sent()[0], json!({ "id": 70, "result": { "decision": "accept" } }));
    // Its compaction, and the turn's end with its last words.
    codex.line(&json!({ "method": "item/started", "params": { "item": { "type": "contextCompaction", "id": "k" } } }), &mut peer, &mut out);
    codex.line(&json!({ "method": "item/completed", "params": { "item": { "type": "contextCompaction", "id": "k" } } }), &mut peer, &mut out);
    let note = sent();
    assert_eq!(note[0]["method"], "turn/steer", "the requests open are given back to the turn under way");
    assert!(note[0]["params"]["input"][0]["text"].as_str().unwrap().contains("Your context was just compacted"));
    let said = json!({ "type": "agentMessage", "id": "a-1", "text": "All green." });
    codex.line(&json!({ "method": "item/completed", "params": { "item": said } }), &mut peer, &mut out);
    codex.line(&json!({ "method": "turn/completed", "params": { "threadId": "t-9", "turn": { "id": "u-1", "status": "completed" } } }), &mut peer, &mut out);
    let events = written.events();
    assert!(events.contains(&HarnessEvent::Compacting));
    assert!(events.contains(&HarnessEvent::Compacted { trigger: "auto".into(), before_tokens: 50_000 }));
    assert_eq!(events.last(), Some(&HarnessEvent::Result { text: "All green.".into(), is_error: false }));
    assert!(!codex.in_turn());
    // A failed turn says why.
    codex.message("Again".into(), &mut peer, &mut out);
    sent();
    codex.line(&json!({ "id": 6, "result": { "turn": { "id": "u-2" } } }), &mut peer, &mut out);
    let failed = json!({ "id": "u-2", "status": "failed", "error": { "message": "usage limit reached" } });
    codex.line(&json!({ "method": "turn/completed", "params": { "threadId": "t-9", "turn": failed } }), &mut peer, &mut out);
    assert_eq!(written.events().last(), Some(&HarnessEvent::Result { text: "usage limit reached".into(), is_error: true }));
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn a_session_carried_on_goes_on_from_its_own_thread_or_is_said_lost() {
    // Kept: Codex resumes it by its id.
    let (kept, folder) = config("codex-resume", "codex", true);
    kept.keep_id("t-kept");
    let written = Written::default();
    let mut out = Out::new(Box::new(written.clone()), "s-1");
    let mut peer = Peer::detached(false);
    let mut codex = Codex::new(kept);
    sent();
    codex.start(&mut peer, &mut out);
    codex.line(&json!({ "id": 1, "result": {} }), &mut peer, &mut out);
    let resume = sent();
    assert_eq!((resume[2]["method"].as_str(), resume[2]["params"]["threadId"].as_str()), (Some("thread/resume"), Some("t-kept")));
    // Gone: said as Claude Code says it, so Polybius starts the session anew.
    assert_eq!(codex.line(&json!({ "id": 2, "error": { "code": -32600, "message": "no rollout" } }), &mut peer, &mut out), Flow::End(1));
    assert_eq!(
        written.events(),
        [HarnessEvent::Result { text: "No conversation found with session ID: s-1".into(), is_error: true }]
    );
    let _ = std::fs::remove_dir_all(folder);
    // Never kept: lost at once.
    let (never, folder) = config("acp-resume", "antigravity", true);
    let mut acp = Acp::new(never);
    let mut peer = Peer::detached(true);
    acp.start(&mut peer, &mut out);
    assert_eq!(acp.line(&json!({ "jsonrpc": "2.0", "id": 1, "result": {} }), &mut peer, &mut out), Flow::End(1));
    assert!(matches!(written.events().as_slice(), [HarnessEvent::Result { is_error: true, .. }]));
    let _ = std::fs::remove_dir_all(folder);
    // Kept: Antigravity resumes without re-appending systemPrompt (which would duplicate it on every restart).
    let (kept, folder) = config("acp-resume-kept", "antigravity", true);
    kept.keep_id("g-kept");
    let mut acp = Acp::new(kept);
    let mut peer = Peer::detached(true);
    sent();
    acp.start(&mut peer, &mut out);
    acp.line(&json!({ "jsonrpc": "2.0", "id": 1, "result": {} }), &mut peer, &mut out);
    let resumed = sent();
    assert_eq!(resumed[1]["method"], "session/resume");
    assert_eq!(resumed[1]["params"]["sessionId"], "g-kept");
    assert!(resumed[1]["params"].get("_meta").is_none(), "session/resume must not re-append systemPrompt");
    // Falling back to session/load also omits systemPrompt.
    let resume_id = resumed[1]["id"].as_u64().unwrap();
    acp.line(&json!({ "jsonrpc": "2.0", "id": resume_id, "error": { "code": -32000, "message": "not active" } }), &mut peer, &mut out);
    let loaded = sent();
    assert_eq!(loaded[0]["method"], "session/load");
    assert!(loaded[0]["params"].get("_meta").is_none(), "session/load must not re-append systemPrompt");
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn antigravity_is_started_given_messages_and_read() {
    let (mut config, folder) = config("acp", "antigravity", false);
    // (Antigravity cuts its rule files off past a size: it is given the workspace's instructions whole.)
    std::fs::write(folder.join("AGENTS.md"), "# How you work here\nBe kind.\n").unwrap();
    config.workspace_instructions = Some(folder.join("AGENTS.md"));
    let written = Written::default();
    let mut out = Out::new(Box::new(written.clone()), "s-1");
    let mut peer = Peer::detached(true);
    let mut acp = Acp::new(config.clone());
    sent();
    assert_eq!(acp.args(), ["acp", "--dangerously-skip-permissions", "--disable-telemetry"]);
    acp.start(&mut peer, &mut out);
    let first = sent();
    assert_eq!((first[0]["method"].as_str(), first[0]["jsonrpc"].as_str()), (Some("initialize"), Some("2.0")));
    assert_eq!(first[0]["params"]["protocolVersion"], 1);
    acp.message("Hello".into(), &mut peer, &mut out);
    acp.line(&json!({ "jsonrpc": "2.0", "id": 1, "result": { "protocolVersion": 1 } }), &mut peer, &mut out);
    let new = sent();
    assert_eq!(new[0]["method"], "session/new");
    let params = &new[0]["params"];
    assert_eq!(params["mcpServers"][0]["name"], "polybius-workspace");
    assert_eq!(params["mcpServers"][0]["env"], json!([]));
    let told = params["_meta"]["antigravity"]["systemPrompt"]["append"].as_str().unwrap();
    assert!(told.contains("You are an agent") && told.contains("Ada likes short answers."));
    assert_eq!(told.matches("Be kind.").count(), 1, "{told}");
    assert!(told.find("Ada likes short answers.") < told.find("Be kind."), "{told}");
    // Its session open: its model and thinking level set as it offers them, the message waiting given.
    let options = json!([
        { "id": "model", "category": "model", "type": "select", "options": [{ "value": "gpt-6.2-sol", "name": "GPT" }] },
        { "id": "thinking", "category": "thought_level", "type": "select", "options": [{ "value": "high", "name": "High" }, { "value": "max", "name": "Max" }] },
    ]);
    acp.line(&json!({ "jsonrpc": "2.0", "id": 2, "result": { "sessionId": "g-1", "configOptions": options } }), &mut peer, &mut out);
    assert_eq!(config.kept_id().as_deref(), Some("g-1"));
    let set = sent();
    let methods: Vec<&str> = set.iter().filter_map(|m| m["method"].as_str()).collect();
    assert_eq!(methods, ["session/set_config_option", "session/set_config_option", "session/prompt"]);
    assert_eq!((set[0]["params"]["configId"].as_str(), set[0]["params"]["value"].as_str()), (Some("model"), Some("gpt-6.2-sol")));
    assert_eq!((set[1]["params"]["configId"].as_str(), set[1]["params"]["value"].as_str()), (Some("thinking"), Some("max")));
    assert_eq!(set[2]["params"]["prompt"][0]["text"], "Hello");
    let prompt = set[2]["id"].as_u64().unwrap();
    assert_eq!(written.events(), [HarnessEvent::Began, HarnessEvent::Taken]);
    // A message while it works steers the running turn immediately via a second session/prompt.
    acp.message("Also this".into(), &mut peer, &mut out);
    let steered = sent();
    assert_eq!(steered.len(), 1);
    assert_eq!(steered[0]["method"], "session/prompt");
    assert_eq!(steered[0]["params"]["prompt"][0]["text"], "Also this");
    let prompt2 = steered[0]["id"].as_u64().unwrap();
    assert_eq!(written.events(), [HarnessEvent::Taken]);
    // Its tool calls, its words, its context.
    let update = |u: Value| json!({ "jsonrpc": "2.0", "method": "session/update", "params": { "sessionId": "g-1", "update": u } });
    acp.line(&update(json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "Looking." } })), &mut peer, &mut out);
    acp.line(&update(json!({ "sessionUpdate": "tool_call", "toolCallId": "x-1", "title": "Run tests", "kind": "execute", "status": "pending", "rawInput": { "command": "cargo test" } })), &mut peer, &mut out);
    acp.line(&update(json!({ "sessionUpdate": "tool_call_update", "toolCallId": "x-1", "status": "completed" })), &mut peer, &mut out);
    acp.line(&update(json!({ "sessionUpdate": "tool_call", "toolCallId": "x-2", "title": "polybius-workspace/send", "kind": "other", "status": "in_progress", "rawInput": { "to": "@ada" } })), &mut peer, &mut out);
    acp.line(&update(json!({ "sessionUpdate": "tool_call_update", "toolCallId": "x-2", "status": "failed" })), &mut peer, &mut out);
    acp.line(&update(json!({ "sessionUpdate": "usage_update", "used": 120_000, "size": 1_000_000 })), &mut peer, &mut out);
    acp.line(&update(json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "Done, " } })), &mut peer, &mut out);
    acp.line(&update(json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "all green." } })), &mut peer, &mut out);
    let events: Vec<HarnessEvent> = written.events().into_iter().filter(|e| *e != HarnessEvent::Other).collect();
    assert_eq!(
        events,
        [
            HarnessEvent::Tool { id: Some("x-1".into()), kind: ToolKind::Shell { command: "cargo test".into() }, own: true },
            HarnessEvent::ToolDone { id: Some("x-1".into()), is_error: false },
            HarnessEvent::Tool {
                id: Some("x-2".into()),
                kind: ToolKind::Mcp { server: "polybius-workspace".into(), tool: "send".into() },
                own: true
            },
            HarnessEvent::ToolDone { id: Some("x-2".into()), is_error: true },
            HarnessEvent::Usage { context: 120_000 },
            HarnessEvent::Window { tokens: 1_000_000 },
        ]
    );
    // A permission it still asks for is granted.
    let ask = json!({ "jsonrpc": "2.0", "id": 9, "method": "session/request_permission", "params": { "options": [
        { "optionId": "no", "kind": "reject_once" }, { "optionId": "yes", "kind": "allow_once" }, { "optionId": "always", "kind": "allow_always" } ] } });
    acp.line(&ask, &mut peer, &mut out);
    assert_eq!(sent()[0]["result"]["outcome"], json!({ "outcome": "selected", "optionId": "always" }));
    // The earlier prompt resolves early without closing the turn while the steering prompt is still running.
    acp.line(&json!({ "jsonrpc": "2.0", "id": prompt, "result": { "stopReason": "end_turn" } }), &mut peer, &mut out);
    assert!(written.events().is_empty());
    assert!(acp.in_turn());
    // The turn ends once the steering prompt finishes, with its last words and what it took.
    let usage = json!({ "inputTokens": 900, "cachedReadTokens": 119_000, "outputTokens": 300, "thoughtTokens": 200 });
    acp.line(&json!({ "jsonrpc": "2.0", "id": prompt2, "result": { "stopReason": "end_turn", "usage": usage } }), &mut peer, &mut out);
    assert_eq!(
        written.events(),
        [
            HarnessEvent::Spent(Spent {
                message: Some(format!("agy-g-1-{prompt2}")),
                input: 900,
                cache_read: 119_000,
                cache_write: 0,
                output: 500,
                subagent: false
            }),
            HarnessEvent::Window { tokens: 1_000_000 },
            HarnessEvent::Result { text: "Done, all green.".into(), is_error: false },
        ]
    );
    assert!(!acp.in_turn());
    acp.message("Next".into(), &mut peer, &mut out);
    let next = sent();
    let id = next[0]["id"].as_u64().unwrap();
    acp.line(&json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32603, "message": "quota" } }), &mut peer, &mut out);
    assert_eq!(written.events().last(), Some(&HarnessEvent::Result { text: "quota".into(), is_error: true }));
    assert!(!acp.in_turn());
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn a_launch_names_the_bridge_its_harness_and_its_tools() {
    // (What it is given is read back from the configuration it writes.)
    let config = r#"{"harness":"codex","program":"/opt/polybius/tools/codex/0.174.0/bin/codex","session":"s","resuming":false,
        "state":"/run/polybius/bridge","system":"/run/polybius/system-prompt.md","mcp":{"name":"polybius-workspace",
        "command":"/run/polybius/polybius","args":[]},"tool_timeout":240}"#;
    let read: Config = serde_json::from_str(config).unwrap();
    assert_eq!((read.memory, read.model, read.compact_at), (None, None, None));
    assert!(super::runs(&["agent".into(), "bridge".into(), "x".into()]));
    assert!(!super::runs(&["agent".into(), "run".into()]));
    assert_eq!(super::tool_of(crate::harness::Kind::Antigravity), Some("antigravity"));
    assert_eq!(crate::tools::program_name("antigravity"), "agy");
}

#[test]
fn the_loop_ends_with_its_input_and_says_when_the_harness_stops() {
    use super::run::{Incoming, drive};
    let (config, folder) = config("loop", "codex", false);
    let written = Written::default();
    let mut out = Out::new(Box::new(written.clone()), "s-1");
    // Polybius's input ends: the session closes, quietly.
    let (send, inbox) = std::sync::mpsc::channel();
    send.send(Incoming::Line("not json".into())).unwrap();
    send.send(Incoming::Closed).unwrap();
    let mut codex = Codex::new(config.clone());
    assert_eq!(drive(&mut codex, &mut Peer::detached(false), &mut out, &inbox, "Codex"), 0);
    assert!(written.events().is_empty());
    // The harness stops in a turn: the turn ends failed, and the bridge with it.
    let (send, inbox) = std::sync::mpsc::channel();
    for line in [json!({ "id": 1, "result": {} }), json!({ "id": 2, "result": { "thread": { "id": "t" } } })] {
        send.send(Incoming::Line(line.to_string())).unwrap();
    }
    send.send(Incoming::Message("Hi".into())).unwrap();
    send.send(Incoming::Line(json!({ "id": 3, "result": { "turn": { "id": "u" } } }).to_string())).unwrap();
    send.send(Incoming::Ended).unwrap();
    let mut codex = Codex::new(config);
    assert_eq!(drive(&mut codex, &mut Peer::detached(false), &mut out, &inbox, "Codex"), 1);
    assert_eq!(
        written.events(),
        [HarnessEvent::Began, HarnessEvent::Taken, HarnessEvent::Result { text: "Codex stopped".into(), is_error: true }]
    );
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn antigravity_subagents_are_counted_and_recorded_as_reviews() {
    use crate::harness::SubagentEvent;
    let (config, folder) = config("agy-subagent", "antigravity", false);
    let written = Written::default();
    let mut out = Out::new(Box::new(written.clone()), "s-1");
    let mut peer = Peer::detached(true);
    let mut acp = Acp::new(config);
    sent();
    acp.start(&mut peer, &mut out);
    sent();
    acp.message("Review this".into(), &mut peer, &mut out);
    acp.line(&json!({ "jsonrpc": "2.0", "id": 1, "result": { "protocolVersion": 1 } }), &mut peer, &mut out);
    sent();
    acp.line(&json!({ "jsonrpc": "2.0", "id": 2, "result": { "sessionId": "g-sa" } }), &mut peer, &mut out);
    let prompt_id = sent().pop().unwrap()["id"].as_u64().unwrap();
    written.events();

    let update = |u: Value| json!({ "jsonrpc": "2.0", "method": "session/update", "params": { "sessionId": "g-sa", "update": u } });
    let agent = crate::ids::u(987_651);
    let task1 = polybius_protocol::Id::constant("agytask00001");
    let task2 = polybius_protocol::Id::constant("agytask00002");
    let since = crate::db::now() - 1_000;

    // define_subagent only defines a template and must NOT count as a review subagent.
    acp.line(&update(json!({
        "sessionUpdate": "tool_call", "toolCallId": "def-1", "name": "define_subagent",
        "status": "in_progress", "kind": "other", "title": "Run define_subagent",
        "rawInput": { "Name": "reviewer" }
    })), &mut peer, &mut out);
    acp.line(&update(json!({
        "sessionUpdate": "tool_call_update", "toolCallId": "def-1", "name": "define_subagent",
        "status": "completed", "kind": "other"
    })), &mut peer, &mut out);
    for ev in written.events() {
        assert!(!matches!(ev, HarnessEvent::Subagent(_)), "define_subagent must not emit SubagentEvent: {ev:?}");
        crate::subagents::took(agent, &ev);
    }
    assert!(crate::subagents::review_for(agent, since, task1).is_none());

    // A failed invoke_subagent starts and ends failed, so it is NOT recorded as a valid review.
    acp.line(&update(json!({
        "sessionUpdate": "tool_call", "toolCallId": "sa-fail", "name": "invoke_subagent",
        "status": "in_progress", "kind": "other", "title": "Run invoke_subagent",
        "rawInput": { "Role": "Failed Reviewer", "TypeName": "research" }
    })), &mut peer, &mut out);
    acp.line(&update(json!({
        "sessionUpdate": "tool_call_update", "toolCallId": "sa-fail", "name": "invoke_subagent",
        "status": "failed", "kind": "other"
    })), &mut peer, &mut out);
    let fail_events = written.events();
    assert!(fail_events.contains(&HarnessEvent::Subagent(SubagentEvent::Started {
        id: "sa-fail".into(),
        task: Some("sa-fail".into()),
        background: true,
    })));
    assert!(fail_events.contains(&HarnessEvent::Subagent(SubagentEvent::Ended {
        id: Some("sa-fail".into()),
        task: Some("sa-fail".into()),
        failed: true,
    })));
    for ev in &fail_events {
        crate::subagents::took(agent, ev);
    }
    assert_eq!(crate::subagents::at_work_of(agent), 0);
    assert!(crate::subagents::review_for(agent, since, task1).is_none());

    // A completed invoke_subagent counts while running and is recorded as a review for task(done).
    acp.line(&update(json!({
        "sessionUpdate": "tool_call", "toolCallId": "sa-ok", "name": "invoke_subagent",
        "status": "in_progress", "kind": "other", "title": "Run invoke_subagent",
        "rawInput": { "Role": "Code Reviewer", "TypeName": "research" }
    })), &mut peer, &mut out);
    let start_events = written.events();
    assert_eq!(
        start_events,
        [
            HarnessEvent::Tool {
                id: Some("sa-ok".into()),
                kind: ToolKind::Subagent { description: "Code Reviewer".into() },
                own: true,
            },
            HarnessEvent::Subagent(SubagentEvent::Started {
                id: "sa-ok".into(),
                task: Some("sa-ok".into()),
                background: true,
            }),
        ]
    );
    for ev in &start_events {
        crate::subagents::took(agent, ev);
    }
    assert_eq!(crate::subagents::at_work_of(agent), 1);

    acp.line(&update(json!({
        "sessionUpdate": "tool_call_update", "toolCallId": "sa-ok", "name": "invoke_subagent",
        "status": "completed", "kind": "other"
    })), &mut peer, &mut out);
    let end_events = written.events();
    assert_eq!(
        end_events,
        [
            HarnessEvent::ToolDone { id: Some("sa-ok".into()), is_error: false },
            HarnessEvent::Subagent(SubagentEvent::Ended {
                id: Some("sa-ok".into()),
                task: Some("sa-ok".into()),
                failed: false,
            }),
        ]
    );
    for ev in &end_events {
        crate::subagents::took(agent, ev);
    }
    assert_eq!(crate::subagents::at_work_of(agent), 0);
    let review = crate::subagents::review_for(agent, since, task1).expect("completed review recorded");
    assert_eq!(review.description, "Code Reviewer");

    // One-shot completed invoke_subagent with empty Role falls back to TypeName, and duplicate updates are ignored.
    let task3 = polybius_protocol::Id::constant("agytask00003");
    acp.line(&update(json!({
        "sessionUpdate": "tool_call", "toolCallId": "sa-oneshot", "name": "invoke_subagent",
        "status": "completed", "kind": "other", "title": "Run invoke_subagent",
        "rawInput": { "Role": "  ", "TypeName": "research" }
    })), &mut peer, &mut out);
    acp.line(&update(json!({
        "sessionUpdate": "tool_call_update", "toolCallId": "sa-oneshot", "name": "invoke_subagent",
        "status": "completed", "kind": "other"
    })), &mut peer, &mut out);
    let oneshot_events = written.events();
    assert_eq!(
        oneshot_events,
        [
            HarnessEvent::Tool {
                id: Some("sa-oneshot".into()),
                kind: ToolKind::Subagent { description: "research".into() },
                own: true,
            },
            HarnessEvent::Subagent(SubagentEvent::Started {
                id: "sa-oneshot".into(),
                task: Some("sa-oneshot".into()),
                background: true,
            }),
            HarnessEvent::ToolDone { id: Some("sa-oneshot".into()), is_error: false },
            HarnessEvent::Subagent(SubagentEvent::Ended {
                id: Some("sa-oneshot".into()),
                task: Some("sa-oneshot".into()),
                failed: false,
            }),
        ]
    );
    for ev in &oneshot_events {
        crate::subagents::took(agent, ev);
    }
    assert_eq!(crate::subagents::at_work_of(agent), 0);
    let oneshot_review = crate::subagents::review_for(agent, since, task3).expect("one-shot review recorded");
    assert_eq!(oneshot_review.description, "research");

    // An unclosed invoke_subagent is cleaned up as failed when the prompt finishes so at_work never leaks.
    acp.line(&update(json!({
        "sessionUpdate": "tool_call", "toolCallId": "sa-leak", "name": "invoke_subagent",
        "status": "in_progress", "kind": "other", "title": "Run invoke_subagent",
        "rawInput": { "TypeName": "research" }
    })), &mut peer, &mut out);
    for ev in written.events() {
        crate::subagents::took(agent, &ev);
    }
    assert_eq!(crate::subagents::at_work_of(agent), 1);
    acp.line(&json!({ "jsonrpc": "2.0", "id": prompt_id, "result": { "stopReason": "end_turn" } }), &mut peer, &mut out);
    for ev in written.events() {
        crate::subagents::took(agent, &ev);
    }
    assert_eq!(crate::subagents::at_work_of(agent), 0);
    assert!(crate::subagents::review_for(agent, since, task2).is_none());

    let _ = std::fs::remove_dir_all(folder);
}

/// Past the mark once a turn ends with nothing waiting, Antigravity is asked to compact (`/compact`): no turn of
/// Polybius's, its compaction told as Claude Code tells one, the messages that come meanwhile given after it, with the
/// requests open.
#[test]
fn antigravity_is_asked_to_compact_past_the_mark() {
    let (config, folder) = config("acp-compact", "antigravity", false);
    let written = Written::default();
    let mut out = Out::new(Box::new(written.clone()), "s-1");
    let mut peer = Peer::detached(true);
    let mut acp = Acp::new(config);
    acp.start(&mut peer, &mut out);
    acp.line(&json!({ "jsonrpc": "2.0", "id": 1, "result": { "protocolVersion": 1 } }), &mut peer, &mut out);
    acp.line(&json!({ "jsonrpc": "2.0", "id": 2, "result": { "sessionId": "g-1" } }), &mut peer, &mut out);
    sent();
    written.events();
    let update = |u: Value| json!({ "jsonrpc": "2.0", "method": "session/update", "params": { "sessionId": "g-1", "update": u } });
    let used = |tokens: u64| update(json!({ "sessionUpdate": "usage_update", "used": tokens, "size": 1_000_000 }));
    let said = |text: &str| update(json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": text } }));
    let ended = |id: u64| json!({ "jsonrpc": "2.0", "id": id, "result": { "stopReason": "end_turn" } });
    let told = |written: &Written| -> Vec<HarnessEvent> {
        written.events().into_iter().filter(|e| *e != HarnessEvent::Other).collect()
    };
    // A turn that ends under the mark (400,000 here): nothing more.
    acp.message("Hello".into(), &mut peer, &mut out);
    let id = sent()[0]["id"].as_u64().unwrap();
    acp.line(&used(399_000), &mut peer, &mut out);
    acp.line(&ended(id), &mut peer, &mut out);
    assert!(sent().is_empty());
    assert!(!told(&written).contains(&HarnessEvent::Compacting));
    // A turn that ends past it: its answer told, then it is asked to compact.
    acp.message("Read it all".into(), &mut peer, &mut out);
    let id = sent()[0]["id"].as_u64().unwrap();
    acp.line(&used(420_000), &mut peer, &mut out);
    acp.line(&said("Read."), &mut peer, &mut out);
    acp.line(&ended(id), &mut peer, &mut out);
    let compact = sent();
    assert_eq!(compact.len(), 1);
    assert_eq!(compact[0]["method"], "session/prompt");
    assert_eq!(compact[0]["params"]["prompt"], json!([{ "type": "text", "text": "/compact" }]));
    let compact = compact[0]["id"].as_u64().unwrap();
    let events = told(&written);
    assert!(
        events.ends_with(&[HarnessEvent::Result { text: "Read.".into(), is_error: false }, HarnessEvent::Compacting]),
        "{events:?}"
    );
    assert!(!acp.in_turn(), "no turn of Polybius's");
    // What it says as it compacts is no answer, nor what it measures then; a message meanwhile waits for its end.
    acp.line(&said("A summary of the conversation."), &mut peer, &mut out);
    acp.line(&used(421_000), &mut peer, &mut out);
    acp.message("Next".into(), &mut peer, &mut out);
    assert!(sent().is_empty());
    assert!(told(&written).is_empty());
    let usage = json!({ "inputTokens": 1_000, "cachedReadTokens": 400_000, "outputTokens": 500 });
    acp.line(&json!({ "jsonrpc": "2.0", "id": compact, "result": { "stopReason": "end_turn", "usage": usage } }), &mut peer, &mut out);
    assert_eq!(
        told(&written),
        [
            HarnessEvent::Spent(Spent {
                message: Some(format!("agy-g-1-{compact}")),
                input: 1_000,
                cache_read: 400_000,
                cache_write: 0,
                output: 500,
                subagent: false
            }),
            HarnessEvent::Compacted { trigger: "manual".into(), before_tokens: 420_000 },
            HarnessEvent::Began,
            HarnessEvent::Taken,
        ]
    );
    // The message that waited goes next, after the requests open (which the bridge says, not Polybius's message).
    let next = sent();
    assert_eq!(next.len(), 1);
    let blocks = next[0]["params"]["prompt"].as_array().unwrap();
    assert_eq!(blocks.len(), 2);
    assert!(blocks[0]["text"].as_str().unwrap().starts_with("Your context was just compacted"), "{blocks:?}");
    assert_eq!(blocks[1]["text"], "Next");
    // Measured anew: its turn's end asks for nothing more.
    acp.line(&ended(next[0]["id"].as_u64().unwrap()), &mut peer, &mut out);
    assert!(sent().is_empty());
    assert!(!told(&written).contains(&HarnessEvent::Compacting));
    // A compaction that fails is told so, and not asked again before another turn ends past the mark.
    acp.message("More".into(), &mut peer, &mut out);
    let id = sent()[0]["id"].as_u64().unwrap();
    acp.line(&used(450_000), &mut peer, &mut out);
    acp.line(&ended(id), &mut peer, &mut out);
    let compact = sent()[0]["id"].as_u64().unwrap();
    written.events();
    acp.line(&json!({ "jsonrpc": "2.0", "id": compact, "error": { "code": -32603, "message": "quota" } }), &mut peer, &mut out);
    assert_eq!(told(&written), [HarnessEvent::CompactingEnded { error: Some("quota".into()) }]);
    assert!(sent().is_empty());
    let _ = std::fs::remove_dir_all(folder);
}

#[tokio::test]
async fn bridge_launch_masks_sibling_harness_dirs_with_a_host_dir_outside_writable_state() {
    use crate::harness::{Harness, Kind, SessionSpec};
    let (state, data, users) = crate::agent_tools::tests::workspace("bridge-mask").await;
    let layout = state.layout.clone();
    let folder = layout.agent_session();
    std::fs::create_dir_all(&folder).unwrap();
    let tools = crate::agent_tools::Tools::open(&state, crate::agent_tools::tests::caller(&users, 0)).unwrap();
    let view = crate::work::tests::bare_view(&layout);
    let spec = SessionSpec {
        view: &view,
        folder: &folder,
        session: "s-1",
        resuming: false,
        system: "sys",
        model: None,
        effort: None,
        tools: Some(&tools),
        compact_at: None,
    };
    // The workspace's instructions are given only to a harness that does not read them whole by itself.
    let written = || -> Config { serde_json::from_str(&std::fs::read_to_string(folder.join("bridge.json")).unwrap()).unwrap() };
    let antigravity = super::Bridge { kind: Kind::Antigravity, program: "/opt/agy/bin/agy".into() };
    antigravity.launch(&spec).unwrap();
    assert_eq!(written().workspace_instructions, Some(std::path::PathBuf::from("/workspace/AGENTS.md")));
    let bridge = super::Bridge { kind: Kind::Codex, program: "/opt/codex/bin/codex".into() };
    let launch = bridge.launch(&spec).unwrap();
    assert_eq!(written().workspace_instructions, None);
    let state_host = launch.mounts.iter().find(|b| b.container == std::path::Path::new(super::STATE_SHOWN)).unwrap().host.clone();
    for sibling in view.sibling_harness_dirs(Kind::Codex) {
        let mount = launch.mounts.iter().find(|b| b.container == sibling).unwrap();
        assert!(!mount.rw, "{} mask must be read-only", sibling.display());
        assert!(
            !mount.host.starts_with(&state_host),
            "{} mask host {} must stay outside writable state {}",
            sibling.display(),
            mount.host.display(),
            state_host.display()
        );
    }
    drop(tools);
    drop(state);
    let _ = std::fs::remove_dir_all(&data);
}
