//! Compaction: how Polybius's harness keeps a conversation within its model's window, so that a session goes on for as
//! long as its agent works and is never started anew for want of room (Claude Code compacts its own the same way).
//! What is decided here is written as plain functions over the conversation (`Marks`, `cut`, `chunks`, `render`,
//! `summary_message`); the requests that summarise are the harness's own (`run`), through the same gateway as any.
//!
//! - **When** (`Marks`): before each request, the harness measures the conversation (the context its provider reported
//!   for the last request, with what was added since estimated; else all of it estimated, see `model::estimate`). Past
//!   the mark, the window less what the model may write in one answer and a margin (`RESERVE_MARGIN`), or past the
//!   lower mark Polybius may set (`Config::compact_at`), it compacts before it asks. When the provider says the
//!   conversation no longer fits all the same (an estimate is only an estimate), it compacts once more, with a smaller
//!   tail (`Tail::Small`), and tries again.
//! - **Where** (`cut`): the newest messages stay as they were (the tail): as many as fit in a quarter of the window
//!   (less when the system prompt and the tools leave less room under the mark), and never fewer than the current turn's
//!   last `TURN_KEPT`. The cut comes only before a message of the model's, or before a message of the people's that
//!   holds no tool's result: a tool use is never parted from its result, and no message is ever split, so what the model
//!   thought (Anthropic's signed thinking) is given back whole. The conversation then starts with a message of the
//!   people's (the summary), and the next is the model's or the people's, as both APIs take it.
//! - **The summary:** the messages before the tail, written out as text (`render`: each tool's input and result cut to
//!   `RESULT_CHARS`, pictures as `[image]`), are summarised by the same model, asked with no tools and a system prompt of
//!   its own (`SYSTEM`), which names the sections the summary must have: the requests (each with its message, its place,
//!   who asked, its state and what was promised), the decisions and why, the files and branches touched, the commands
//!   and what came of them, what runs in the background, the errors not yet solved, and where the work stands. When
//!   they do not fit in one request, they are summarised in parts (`chunks`), and the parts' summaries together.
//! - **After:** the conversation is the summary (`summary_message`, with the agent's plan as its todo tool last set it)
//!   then the tail, written anew in its file (`Conversation::compacted`, the file before kept beside it), and Polybius is
//!   told as Claude Code tells it (`compact_boundary`), so it reads both harnesses' compactions alike.

use serde_json::Value;

use super::{
    conversation::{Block, Message, Role},
    model::{self, Api, Endpoint},
};

/// What the window keeps free beside the conversation and the most the model writes in one answer, in tokens: room for
/// the estimate's error, and for the tools' results of the step under way.
pub const RESERVE_MARGIN: u64 = 16_000;

/// The share of the window the tail may hold at most: a quarter.
const TAIL_SHARE: u64 = 4;

/// The fewest of the current turn's messages the tail keeps (all of them, in a shorter turn), whatever their size.
pub const TURN_KEPT: usize = 6;

/// The most of a tool's input or result, of a thought, written out for the summary, in characters (its beginning and
/// its end, where a command says how it went).
pub const RESULT_CHARS: usize = 2_000;

/// The most a summary is asked to be, in tokens (unless the model writes less in one answer).
pub const SUMMARY_OUTPUT: u64 = 32_000;

/// The least of the conversation, in tokens, worth compacting at the mark: below it, what the summary would free is
/// not worth a request (the conversation is mostly its tail). An overflow compacts whatever there is.
pub const LEAST_REPLACED: u64 = 16_000;

/// How small the tail is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tail {
    /// As much as fits in its share, at the mark.
    Normal,
    /// A quarter of that, nor more than a quarter of what the conversation holds (the window may be smaller than its
    /// catalog said), and only the current turn's last two messages for sure: when the provider said the conversation
    /// does not fit after all.
    Small,
}

impl Tail {
    /// The fewest of the current turn's messages it keeps.
    fn least(self) -> usize {
        match self {
            Tail::Normal => TURN_KEPT,
            Tail::Small => 2,
        }
    }
}

/// A model's window and the mark past which its conversation is compacted, in tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Marks {
    pub window: u64,
    pub mark: u64,
}

impl Marks {
    /// The marks for a model reached at `endpoint`: its window (as its catalog says it, else `model::GUESSED_WINDOW`),
    /// and its mark, the window less what the model may write in one answer and `RESERVE_MARGIN` (never less than half
    /// the window, for a small one), or `lower`, the mark Polybius set, when it is lower.
    pub fn of(endpoint: &Endpoint, lower: Option<u64>) -> Marks {
        let window = endpoint.window.unwrap_or(model::GUESSED_WINDOW);
        let reserve = (model::most_output(endpoint) + RESERVE_MARGIN).min(window / 2);
        let mark = window - reserve;
        Marks { window, mark: lower.map_or(mark, |lower| lower.min(mark)) }
    }

    /// How many tokens the tail may hold, when what is sent with every request (the system prompt, the tools) holds
    /// `base` and the conversation `held`: its share of the window, or half the room left under the mark when that is
    /// less (so that the conversation compacted is well under the mark, and is not compacted again at once); less
    /// still for a small tail (see `Tail::Small`).
    pub fn tail(&self, base: u64, held: u64, tail: Tail) -> u64 {
        let budget = (self.window / TAIL_SHARE).min(self.mark.saturating_sub(base) / 2);
        match tail {
            Tail::Normal => budget,
            Tail::Small => (budget / 4).min(held / 4),
        }
    }
}

/// About how many tokens a message holds (see `model::estimate`).
pub fn size(message: &Message) -> u64 {
    model::estimate("", &[], std::slice::from_ref(message))
}

/// Where the tail of `messages` begins at the latest: so that it holds the current turn's last messages (the turn
/// began at `turn_from`), as many as `tail` keeps for sure.
pub fn keep_from(messages: &[Message], turn_from: usize, tail: Tail) -> usize {
    let len = messages.len();
    len - tail.least().min(len.saturating_sub(turn_from))
}

/// Whether the tail may begin at `message`: a message of the model's, or one of the people's that holds no tool's
/// result (so that no tool use is parted from its result).
fn may_begin(message: &Message) -> bool {
    message.role == Role::Assistant || !message.content.iter().any(|b| matches!(b, Block::ToolResult { .. }))
}

/// Where to cut `messages`: the index of the first message of the tail, the messages before it to be summarised. The
/// tail holds as many of the newest messages as fit in `budget` tokens, and at least those from `keep_from` on (even
/// past the budget), and begins only where it may (`may_begin`). None when there is nothing before such a tail to
/// summarise.
pub fn cut(messages: &[Message], budget: u64, keep_from: usize) -> Option<usize> {
    let len = messages.len();
    let keep_from = keep_from.min(len);
    let mut tail: u64 = messages[keep_from..].iter().map(size).sum();
    let mut chosen = None;
    let mut at = keep_from;
    while at >= 1 {
        if at < len && may_begin(&messages[at]) {
            let over = tail > budget;
            // (The largest tail within the budget; past it, the smallest the turn allows.)
            if !over || chosen.is_none() {
                chosen = Some(at);
            }
            if over {
                break;
            }
        }
        at -= 1;
        tail += size(&messages[at]);
    }
    chosen
}

/// A message written out as text for the summary: each block under who wrote it, a tool's input and result and a
/// thought cut to `RESULT_CHARS`, a picture as `[image]` (a thought sealed by its API is left out: it cannot be read).
pub fn render(message: &Message) -> String {
    let who = match message.role {
        Role::User => "user",
        Role::Assistant => "assistant",
    };
    let mut out = String::new();
    for block in &message.content {
        match block {
            Block::Text { text } if !text.trim().is_empty() => out.push_str(&format!("[{who}]\n{}\n\n", text.trim())),
            Block::Thinking { text, .. } if !text.trim().is_empty() => {
                out.push_str(&format!("[{who}, thinking]\n{}\n\n", shortened(text.trim(), RESULT_CHARS)));
            }
            Block::ToolUse { id, name, input } => {
                out.push_str(&format!("[tool use {id}: {name}]\n{}\n\n", shortened(&input.to_string(), RESULT_CHARS)));
            }
            Block::ToolResult { id, text, is_error, images } => {
                let failed = if *is_error { ", failed" } else { "" };
                out.push_str(&format!("[tool result {id}{failed}]\n{}\n", shortened(text.trim(), RESULT_CHARS)));
                for _ in images {
                    out.push_str("[image]\n");
                }
                out.push('\n');
            }
            Block::Text { .. } | Block::Thinking { .. } | Block::Redacted { .. } => {}
        }
    }
    out
}

/// `text`, or, when it holds more than `most` characters, its beginning and its end (half each), saying how much was
/// left out between them.
pub fn shortened(text: &str, most: usize) -> String {
    let count = text.chars().count();
    if count <= most {
        return text.to_owned();
    }
    let half = most / 2;
    let head: String = text.chars().take(half).collect();
    let tail: String = text.chars().skip(count - half).collect();
    format!("{head}\n[… {} characters left out …]\n{tail}", count - 2 * half)
}

/// The messages to summarise, written out (`render`) in parts of at most `budget` tokens each (about four characters a
/// token, as `model::estimate` counts), oldest first, each message whole in one part (one that alone holds more is cut
/// to the budget, its beginning and its end).
pub fn chunks(messages: &[Message], budget: u64) -> Vec<String> {
    let most = usize::try_from(budget.saturating_mul(4)).unwrap_or(usize::MAX).max(RESULT_CHARS);
    let mut parts: Vec<String> = Vec::new();
    let mut part = String::new();
    for message in messages {
        let mut written = render(message);
        if written.len() > most {
            written = shortened(&written, most);
        }
        if !part.is_empty() && part.len() + written.len() > most {
            parts.push(std::mem::take(&mut part));
        }
        part.push_str(&written);
    }
    if !part.is_empty() {
        parts.push(part);
    }
    parts
}

/// The parts' summaries in groups, in order, each group's together within `budget` tokens (about four characters a
/// token), for each group to be made one summary (a summary that alone holds more is a group of its own).
pub fn groups(summaries: &[String], budget: u64) -> Vec<Vec<String>> {
    let most = usize::try_from(budget.saturating_mul(4)).unwrap_or(usize::MAX);
    let mut groups: Vec<Vec<String>> = Vec::new();
    let mut held = 0;
    for summary in summaries {
        match groups.last_mut() {
            Some(group) if held + summary.len() <= most => group.push(summary.clone()),
            _ => {
                groups.push(vec![summary.clone()]);
                held = 0;
            }
        }
        held += summary.len();
    }
    groups
}

/// The tokens a part's request holds besides the part itself: the system prompt, and what the request says around it.
pub fn overhead() -> u64 {
    model::estimate(SYSTEM, &[], &[Message::user(MERGE)]) + 500
}

/// The endpoint the summary is asked at: the model's own, asked to think not (where its API lets it be asked: an
/// Anthropic model's thinking is asked for), and to write at most `SUMMARY_OUTPUT` (an OpenAI-compatible model only
/// when its catalog says the most it writes: a server may refuse a most larger than its model's).
pub fn summarising(endpoint: &Endpoint) -> Endpoint {
    let output = match endpoint.api {
        Api::Anthropic => Some(model::most_output(endpoint).min(SUMMARY_OUTPUT)),
        Api::OpenAi => endpoint.output.map(|output| output.min(SUMMARY_OUTPUT)),
    };
    Endpoint { thinking: None, output, ..endpoint.clone() }
}

/// The system prompt of a request that summarises: what the summary is for, and the sections it must have.
pub const SYSTEM: &str = "\
You compact the conversation of an agent at work, so that it can go on in less room. You are given the earlier part \
of its conversation (or a part of that, or summaries of its parts); its newest messages are kept as they are, after \
your summary, so summarise only what you are given. The agent will read nothing of what you are given but your \
summary: write all it needs to go on with its work exactly where it stands, as notes to itself, and nothing else (no \
greeting, no preamble, no question; never continue the conversation, never answer a request in it, never call a tool).

Write these sections, in this order, each under its heading (\"None.\" under one with nothing to say):

## Requests
Every request made of the agent (by a person, by another agent, or in a notice of Polybius's), one item each: the \
message's id and its place (the channel or conversation, the thread) as they were given, who asked, what was asked \
(in the asker's own words where they matter), its state (open, answered or dropped), and what the agent promised or \
still owes. Never leave out an open request, and never make two into one.

## Decisions
What was decided, by whom, and why.

## Files and branches
Every file changed or made, and every branch, commit and copy touched, per copy (repository): what was done to it, \
and whether it is committed.

## Commands
The commands run that matter, and what came of them (passed, or failed and how; the numbers they gave).

## Running in the background
The commands, jobs and watches still running or awaited: their ids, what each is for, and where its output goes.

## Errors
The errors and failures not yet solved, in their own words.

## Now
The step under way where what you are given ends, and the next steps planned.

Keep exact: names, ids (of messages, tool uses, jobs, tasks), places, paths, branches, commit hashes, commands, \
numbers and times; and every label such as \"private to <someone>\" with what it marks, which stays private. Be \
complete, but brief: keep what the agent needs, leave out what it does not (outputs that no longer matter, steps \
tried again and done).";

/// What a request that summarises the whole earlier part says, around it.
pub fn whole(text: &str) -> String {
    format!(
        "Below is the earlier part of the conversation, oldest first. Summarise it, in the sections.\n\n\
         <conversation>\n{text}</conversation>"
    )
}

/// What a request that summarises one part of the earlier part says, around it.
pub fn part(number: usize, of: usize, text: &str) -> String {
    format!(
        "Below is part {number} of {of} of the earlier part of the conversation, oldest first. Summarise this part \
         alone, in the sections.\n\n<conversation>\n{text}</conversation>"
    )
}

/// What a request that makes one summary of the parts' summaries says, before them.
pub const MERGE: &str = "Below are the summaries of consecutive parts of the earlier part of the conversation, oldest \
first. Make them one summary, in the sections: where a later part says otherwise, it holds (a request answered later \
is answered, a file changed again is as it was changed last), and every request still open stays.";

/// What a request that makes one summary of `summaries` says.
pub fn merge(summaries: &[String]) -> String {
    let mut text = format!("{MERGE}\n");
    for (n, summary) in summaries.iter().enumerate() {
        text.push_str(&format!("\n<summary part=\"{}\">\n{}\n</summary>\n", n + 1, summary.trim()));
    }
    text
}

/// The message the compacted conversation begins with: the summary of the `replaced` messages before its tail, when
/// it was made (`at`, the server's time in words), the agent's plan as its todo tool last set it (`todos`), and the
/// requests open for it as Polybius lists them (`open_requests`, verbatim). The server has no such list to give yet: it
/// will answer it on the workspace tools' socket (`{"gate":"requests"}`), as it answers for the model (`gate`), and its
/// answer goes here.
pub fn summary_message(summary: &str, replaced: usize, at: &str, todos: &Value, open_requests: Option<&str>) -> Message {
    let mut text = format!("<summary>\n{}\n</summary>\n\n", summary.trim());
    if todos.as_array().is_some_and(|t| !t.is_empty()) {
        let plan = serde_json::to_string_pretty(todos).unwrap_or_default();
        text.push_str(&format!("Your plan, as your todo tool last set it:\n```json\n{plan}\n```\n\n"));
    }
    if let Some(requests) = open_requests {
        text.push_str(&format!("The requests open for you, as Polybius lists them:\n{}\n\n", requests.trim()));
    }
    text.push_str(&format!(
        "(Polybius compacted the {replaced} earlier messages of this conversation at {at}, to keep it within your \
         model's window: the summary above stands for them, and the messages after it are as they were. To know more \
         than it says, look it up with your tools: `recall` for your memory, `read` for a conversation, `notices` for \
         what Polybius told you.)"
    ));
    Message::user(text)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn said(role: Role, text: &str) -> Message {
        Message { role, content: vec![Block::Text { text: text.into() }] }
    }

    fn uses(id: &str, thought: Option<&str>) -> Message {
        let mut content = Vec::new();
        if let Some(thought) = thought {
            content.push(Block::Thinking { text: thought.into(), signature: Some(format!("sig-{id}")) });
        }
        content.push(Block::ToolUse { id: id.into(), name: "Bash".into(), input: json!({ "command": "ls" }) });
        Message { role: Role::Assistant, content }
    }

    fn result(id: &str, text: &str) -> Message {
        Message {
            role: Role::User,
            content: vec![Block::ToolResult { id: id.into(), text: text.into(), is_error: false, images: Vec::new() }],
        }
    }

    /// A conversation of several turns, each a request, a tool use and its result, and an answer; the tool results
    /// big.
    fn turns(n: usize) -> Vec<Message> {
        let mut messages = Vec::new();
        for t in 0..n {
            messages.push(said(Role::User, &format!("Request {t}.")));
            messages.push(uses(&format!("t{t}"), Some("Look first.")));
            messages.push(result(&format!("t{t}"), &"x".repeat(4000)));
            messages.push(said(Role::Assistant, &format!("Done {t}.")));
        }
        messages
    }

    #[test]
    fn the_marks_leave_room_for_an_answer() {
        let endpoint =
            |window: Option<u64>, output: Option<u64>| Endpoint { api: Api::Anthropic, window, output, ..Endpoint::default() };
        assert_eq!(Marks::of(&endpoint(Some(1_000_000), None), None), Marks { window: 1_000_000, mark: 920_000 });
        assert_eq!(Marks::of(&endpoint(Some(200_000), Some(8_000)), None).mark, 176_000);
        // A window the catalog does not say is guessed; a small one keeps half of itself for the answer at most.
        assert_eq!(Marks::of(&endpoint(None, None), None), Marks { window: 128_000, mark: 64_000 });
        // A lower mark set holds; a higher one does not.
        assert_eq!(Marks::of(&endpoint(Some(1_000_000), None), Some(400_000)).mark, 400_000);
        assert_eq!(Marks::of(&endpoint(Some(200_000), None), Some(400_000)).mark, 120_000);
        // The tail: a quarter of the window, or half the room under the mark.
        let marks = Marks::of(&endpoint(Some(1_000_000), None), None);
        assert_eq!(marks.tail(20_000, 900_000, Tail::Normal), 250_000);
        assert_eq!(marks.tail(20_000, 900_000, Tail::Small), 62_500);
        // (A conversation said not to fit while it holds far less than the window: a quarter of it.)
        assert_eq!(marks.tail(20_000, 100_000, Tail::Small), 25_000);
        let low = Marks::of(&endpoint(Some(1_000_000), None), Some(100_000));
        assert_eq!(low.tail(20_000, 900_000, Tail::Normal), 40_000);
    }

    #[test]
    fn the_cut_never_parts_a_tool_use_from_its_result() {
        let messages = turns(10);
        // Each turn holds about 1 000 tokens: a budget of 2 500 keeps the last two turns and the answer before them,
        // and cuts before that answer (the result before it would not fit).
        let at = cut(&messages, 2_500, keep_from(&messages, 36, Tail::Normal)).unwrap();
        assert_eq!(at, 31);
        assert_eq!(messages[at], said(Role::Assistant, "Done 7."));
        // However the budget falls, the tail begins with a message of the model's or a request, never a result.
        for budget in (0..12_000).step_by(97) {
            let Some(at) = cut(&messages, budget, keep_from(&messages, 40, Tail::Normal)) else { continue };
            assert!(may_begin(&messages[at]), "{budget}: {:?}", messages[at]);
            let tail: u64 = messages[at..].iter().map(size).sum();
            assert!(tail <= budget.max(size(&messages[39])), "{budget}: {tail}");
        }
        // The current turn's last messages are kept, past the budget; within a turn the cut comes before the model's
        // message, its signed thought whole with its tool use.
        let mut long = turns(3);
        for t in 0..8 {
            long.push(uses(&format!("u{t}"), Some("Again.")));
            long.push(result(&format!("u{t}"), &"y".repeat(40_000)));
        }
        let from = keep_from(&long, 12, Tail::Normal);
        assert_eq!(from, long.len() - 6);
        let at = cut(&long, 1_000, from).unwrap();
        assert_eq!(at, long.len() - 6);
        assert_eq!(long[at].role, Role::Assistant);
        assert!(matches!(&long[at].content[0], Block::Thinking { signature: Some(_), .. }));
        // A small tail keeps the last use and its result only.
        let at = cut(&long, 0, keep_from(&long, 12, Tail::Small)).unwrap();
        assert_eq!(at, long.len() - 2);
        // Nothing before the tail: nothing to cut.
        assert_eq!(cut(&long[..2], 0, 0), None);
        assert_eq!(cut(&[said(Role::User, "Hi.")], 0, 0), None);
    }

    #[test]
    fn the_compacted_conversation_reads_well_in_both_apis() {
        let messages = turns(6);
        for budget in [0, 1_000, 2_500] {
            let at = cut(&messages, budget, keep_from(&messages, 20, Tail::Normal)).unwrap();
            let mut compacted = vec![summary_message("Earlier: requests 0 to 3.", at, "now", &json!([]), None)];
            compacted.extend(messages[at..].iter().cloned());
            let endpoint = Endpoint { url: "http://x/v1".into(), ..Endpoint::default() };
            // OpenAI's: after the system prompt, the summary; each tool's result right after the call it answers.
            let body = model::openai_body(&endpoint, "S", &[], &compacted);
            let said = body["messages"].as_array().unwrap();
            assert_eq!((said[1]["role"].as_str(), said[2]["role"] != "tool"), (Some("user"), true), "{said:?}");
            assert!(said[1]["content"].as_str().unwrap().starts_with("<summary>"));
            for (n, message) in said.iter().enumerate().filter(|(_, m)| m["role"] == "tool") {
                let before = &said[n - 1];
                let asked = before["tool_calls"].as_array().map(|calls| calls[0]["id"].clone());
                assert_eq!(asked, Some(message["tool_call_id"].clone()), "{said:?}");
            }
            // Anthropic's: the people's first, the roles taking turns, each result after its use, the thought signed.
            let body = model::anthropic_body(&Endpoint { api: Api::Anthropic, ..endpoint }, "S", &[], &compacted);
            let said = body["messages"].as_array().unwrap();
            assert_eq!(said[0]["role"], "user");
            for pair in said.windows(2) {
                assert_ne!(pair[0]["role"], pair[1]["role"]);
                let first = &pair[1]["content"][0];
                if first["type"] == "tool_result" {
                    let used = pair[0]["content"].as_array().unwrap().iter().find(|b| b["type"] == "tool_use").unwrap();
                    assert_eq!(used["id"], first["tool_use_id"]);
                    assert_eq!(pair[0]["content"][0]["type"], "thinking");
                    assert!(pair[0]["content"][0]["signature"].is_string());
                }
            }
        }
    }

    #[test]
    fn the_earlier_part_written_out_and_in_parts() {
        let picture = super::super::conversation::Image { media_type: "image/png".into(), data: "AAAA".into() };
        let message = Message {
            role: Role::User,
            content: vec![Block::ToolResult {
                id: "t1".into(),
                text: format!("{}END", "z".repeat(10_000)),
                is_error: true,
                images: vec![picture],
            }],
        };
        let written = render(&message);
        assert!(written.starts_with("[tool result t1, failed]\nzzz"), "{written}");
        assert!(written.contains("characters left out") && written.contains("END\n[image]"), "{written}");
        assert!(written.len() < RESULT_CHARS + 200);
        assert_eq!(render(&said(Role::Assistant, "Ok.")), "[assistant]\nOk.\n\n");
        // In parts of the budget's size, each message whole, oldest first.
        let messages = turns(10);
        let parts = chunks(&messages, 1_500);
        assert!(parts.len() > 2, "{}", parts.len());
        assert!(parts.iter().all(|p| p.len() <= 6_000));
        assert!(parts[0].starts_with("[user]\nRequest 0.") && parts.last().unwrap().ends_with("Done 9.\n\n"));
        assert_eq!(parts.concat(), messages.iter().map(render).collect::<String>());
        // A message larger than a part alone is cut to it.
        let big = [said(Role::User, &"w".repeat(50_000))];
        let parts = chunks(&big, 2_000);
        assert_eq!(parts.len(), 1);
        assert!(parts[0].len() < 8_100);
    }

    #[test]
    fn the_summary_message_holds_the_plan() {
        let todos = json!([{ "content": "Fix the build", "status": "in_progress" }]);
        let message = summary_message(" Ada asked for the build. ", 42, "Monday 09:00 UTC", &todos, Some("- message 7, Ada"));
        let text = message.text();
        assert!(text.starts_with("<summary>\nAda asked for the build.\n</summary>"), "{text}");
        assert!(text.contains("\"Fix the build\"") && text.contains("- message 7, Ada"));
        assert!(text.contains("compacted the 42 earlier messages") && text.contains("Monday 09:00 UTC"));
        let bare = summary_message("S.", 1, "now", &json!([]), None).text();
        assert!(!bare.contains("plan") && !bare.contains("requests open"));
        assert!(merge(&["A.".into(), "B.".into()]).contains("<summary part=\"2\">\nB.\n</summary>"));
        // Summaries in groups that fit, in order.
        let summaries: Vec<String> = ["a".repeat(30), "b".repeat(30), "c".repeat(30), "d".repeat(90)].into();
        let grouped = groups(&summaries, 16);
        assert_eq!(grouped.iter().map(Vec::len).collect::<Vec<_>>(), [2, 1, 1]);
        assert_eq!(grouped[1][0], "c".repeat(30));
        assert_eq!(groups(&summaries, 1_000).len(), 1);
        // The summary is asked with no thinking, and no more than its most.
        let asked = summarising(&Endpoint { api: Api::Anthropic, thinking: Some("adaptive".into()), ..Endpoint::default() });
        assert_eq!((asked.thinking, asked.output), (None, Some(SUMMARY_OUTPUT)));
        assert_eq!(summarising(&Endpoint::default()).output, None);
    }
}
