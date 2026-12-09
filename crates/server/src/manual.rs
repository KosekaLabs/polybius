//! Polybius's manual: what Polybius tells its agents of itself. It ships with Polybius and changes only with its
//! updates: no head, no admin edits it. It is documentation only, never rules of behaviour (those are each workspace's,
//! in its `AGENTS.md`).
//!
//! It has two parts. What an agent needs at all times comes first in its instructions, after its harness's own and
//! before the workspace's `AGENTS.md` (see `prompt`): how its work runs (`manual/agents.md`), then every tool it is
//! given, in detail, each from its own definition (what the tool server lists) and its page of prose
//! (`manual/tools/<tool>.md`). The rest, how Polybius works for everyone (its roles, settings, command line, updates,
//! publishing, limits…), is a set of pages (`manual/docs/<topic>.md`) the agent reads when it needs them, with its
//! `docs` tool (see `docs`): its contents, a page, a section of one, or the paragraphs holding given words.
//!
//! A page is Markdown: its title on its first line (`# Title`), then a paragraph saying what it covers (the contents
//! show it), then its sections (`## …`). The tests below fail if a tool has no prose, or if the command line or a
//! setting is left out of the pages.

use serde_json::{Value, json};

/// What an agent needs at all times, before its tools.
const AGENTS: &str = include_str!("manual/agents.md");

/// A tool's prose, by its name.
macro_rules! tool_notes {
    ($($name:literal),* $(,)?) => {
        &[$(($name, include_str!(concat!("manual/tools/", $name, ".md")))),*]
    };
}

/// Each tool's page of prose: what it is for, what it answers, its limits, an example. Its definition (description and
/// arguments) comes from the tool server's listing.
const TOOL_NOTES: &[(&str, &str)] = tool_notes![
    "file_read",
    "file_write",
    "file_edit",
    "file_glob",
    "file_grep",
    "shell",
    "shell_stop",
    "web_fetch",
    "todo_write",
    "parties",
    "channels",
    "read",
    "search",
    "post",
    "draft",
    "attach",
    "send",
    "terminal",
    "update",
    "version",
    "logs",
    "log",
    "archive",
    "release",
    "seen",
    "downloads",
    "presence",
    "profile",
    "may",
    "session",
    "unmerged",
    "commits",
    "notices",
    "edits",
    "transcribe",
    "unpack",
    "edit",
    "delete",
    "requests",
    "ask",
    "ticket",
    "tickets",
    "files",
    "time",
    "location",
    "local_prompt",
    "job",
    "jobs",
    "watch",
    "watches",
    "docs",
    "browser_tabs",
    "browser_open",
    "browser_read",
    "browser_click",
    "browser_type",
    "browser_press",
    "browser_scroll",
    "browser_go",
    "browser_screenshot",
    "browser_image",
    "browser_rename",
    "browser_close",
    "browser_share",
    "server_list",
    "server_read",
    "server_run",
    "remember",
    "recall",
    "forget",
    "memory_core",
];

/// A page of the documentation.
pub struct Page {
    /// How the `docs` tool names it.
    pub topic: &'static str,
    pub text: &'static str,
}

impl Page {
    /// Its title, from its first line.
    pub fn title(&self) -> &'static str {
        self.text.lines().next().and_then(|l| l.strip_prefix("# ")).unwrap_or(self.topic).trim()
    }

    /// The paragraph after its title, saying what it covers.
    pub fn summary(&self) -> String {
        let rest = self.text.split_once('\n').map_or("", |(_, rest)| rest);
        rest.trim_start().split("\n\n").next().unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// Its sections' headings, in order (`## …`, and `### …` under them).
    pub fn sections(&self) -> Vec<&'static str> {
        self.text.lines().filter_map(|l| l.strip_prefix("## ").or_else(|| l.strip_prefix("### "))).map(str::trim).collect()
    }

    /// A section of it, by words of its heading (each of them, case aside): its heading and what follows, up to the next
    /// heading of the same level or above.
    pub fn section(&self, words: &str) -> Option<String> {
        let wanted = lowered_words(words);
        let lines: Vec<&str> = self.text.lines().collect();
        let level = |line: &str| line.chars().take_while(|c| *c == '#').count();
        let start = lines.iter().position(|line| {
            let depth = level(line);
            (2..=4).contains(&depth) && {
                let heading = line[depth..].to_lowercase();
                wanted.iter().all(|w| heading.contains(w.as_str()))
            }
        })?;
        let depth = level(lines[start]);
        let end = lines[start + 1..]
            .iter()
            .position(|line| (1..=depth).contains(&level(line)) && line.chars().nth(level(line)) == Some(' '))
            .map_or(lines.len(), |i| start + 1 + i);
        Some(lines[start..end].join("\n").trim_end().to_owned())
    }
}

/// The documentation's pages, by topic.
macro_rules! pages {
    ($($topic:literal),* $(,)?) => {
        &[$(Page { topic: $topic, text: include_str!(concat!("manual/docs/", $topic, ".md")) }),*]
    };
}

/// Every page, in the order the contents list them.
pub const PAGES: &[Page] = pages![
    "overview",
    "roles",
    "conversations",
    "files",
    "repositories",
    "agents",
    "tickets",
    "commits",
    "approvals",
    "memory",
    "calls",
    "people",
    "search",
    "settings-personal",
    "settings-workspace",
    "settings-server",
    "cli",
    "updates",
    "backups",
    "publishing",
    "transcription",
    "server-access",
    "browser",
    "limits",
];

/// A page by its topic (its name, case aside, or words of its title).
pub fn page(topic: &str) -> Option<&'static Page> {
    let topic = topic.trim().trim_start_matches('#').to_lowercase();
    PAGES.iter().find(|p| p.topic == topic).or_else(|| {
        let wanted = lowered_words(&topic);
        (!wanted.is_empty())
            .then(|| PAGES.iter().find(|p| wanted.iter().all(|w| p.title().to_lowercase().contains(w.as_str()))))
            .flatten()
    })
}

fn lowered_words(text: &str) -> Vec<String> {
    text.split(|c: char| c.is_whitespace() || c == '-' || c == '/').filter(|w| !w.is_empty()).map(str::to_lowercase).collect()
}

/// The most paragraphs a search answers.
const MOST_FOUND: usize = 20;

/// The `docs` tool: the contents (nothing given), a page (`topic`), one of its sections (`section` too), or the
/// paragraphs of every page holding all the given words (`words`).
pub fn docs(arguments: &Value) -> Result<Value, String> {
    let given = |name: &str| arguments[name].as_str().map(str::trim).filter(|s| !s.is_empty());
    if let Some(words) = given("words") {
        return Ok(search(words));
    }
    let Some(topic) = given("topic") else {
        let pages: Vec<Value> = PAGES
            .iter()
            .map(|p| json!({ "topic": p.topic, "title": p.title(), "covers": p.summary(), "sections": p.sections() }))
            .collect();
        return Ok(json!({
            "pages": pages,
            "how": "`docs` with `topic` gives a page whole; with `section` too, only that section; with `words`, the \
                    paragraphs of every page that hold them all.",
        }));
    };
    let Some(page) = page(topic) else {
        let topics: Vec<&str> = PAGES.iter().map(|p| p.topic).collect();
        return Err(format!("There is no page called {topic}. The pages: {}.", topics.join(", ")));
    };
    match given("section") {
        Some(section) => match page.section(section) {
            Some(text) => Ok(json!({ "topic": page.topic, "title": page.title(), "text": text })),
            None => Err(format!(
                "The page {} has no section called {section}. Its sections: {}.",
                page.topic,
                page.sections().join("; ")
            )),
        },
        None => Ok(json!({ "topic": page.topic, "title": page.title(), "text": page.text })),
    }
}

/// The paragraphs of every page holding all of `words` (case aside), each with its page and section.
fn search(words: &str) -> Value {
    let wanted = lowered_words(words);
    let mut found = Vec::new();
    let mut more = 0;
    for page in PAGES {
        let mut heading = page.title();
        for paragraph in page.text.split("\n\n") {
            let paragraph = paragraph.trim();
            if let Some(h) = paragraph.lines().next().and_then(|l| l.trim_start_matches('#').strip_prefix(' '))
                && paragraph.starts_with('#')
            {
                heading = h.trim();
            }
            let lowered = paragraph.to_lowercase();
            if wanted.is_empty() || !wanted.iter().all(|w| lowered.contains(w.as_str())) {
                continue;
            }
            if found.len() == MOST_FOUND {
                more += 1;
                continue;
            }
            found.push(json!({ "topic": page.topic, "section": heading, "text": paragraph }));
        }
    }
    let mut answer = json!({ "found": found });
    if more > 0 {
        answer["more"] = json!(more);
        answer["note"] = json!("More paragraphs hold those words: give more words, or read a page whole.");
    }
    if found.is_empty() {
        answer["note"] = json!("No paragraph holds all those words: try fewer, or read the contents (`docs` alone).");
    }
    answer
}

/// A tool's page of prose, if it has one.
fn notes(tool: &str) -> Option<&'static str> {
    TOOL_NOTES.iter().find(|(name, _)| *name == tool).map(|(_, text)| *text)
}

/// One tool, as the manual shows it: its name, its description, its arguments, then its prose.
fn tool_entry(tool: &Value, prefix: &str) -> String {
    let name = tool["name"].as_str().unwrap_or_default();
    let mut entry = format!("### `{name}` (`{prefix}{name}`)\n\n{}\n", flat(tool["description"].as_str().unwrap_or_default()));
    let required: Vec<&str> =
        tool["inputSchema"]["required"].as_array().map(|r| r.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    match tool["inputSchema"]["properties"].as_object().filter(|p| !p.is_empty()) {
        Some(properties) => {
            entry.push_str("\nArguments:\n");
            for (argument, schema) in properties {
                let kind = schema["type"].as_str().map_or_else(|| "any".to_owned(), str::to_owned);
                let kind = match schema["enum"].as_array() {
                    Some(choices) => {
                        let choices: Vec<String> = choices.iter().map(|c| format!("`{}`", c.as_str().unwrap_or_default())).collect();
                        format!("{kind}: {}", choices.join(", "))
                    }
                    None => kind,
                };
                let needed = if required.contains(&argument.as_str()) { ", required" } else { "" };
                let said = flat(schema["description"].as_str().unwrap_or_default());
                entry.push_str(&format!("- `{argument}` ({kind}{needed}): {said}\n"));
            }
        }
        None => entry.push_str("\nNo arguments.\n"),
    }
    if let Some(prose) = notes(name) {
        entry.push('\n');
        entry.push_str(prose.trim());
        entry.push('\n');
    }
    entry
}

/// A description written over several lines in the code, on one line.
fn flat(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The manual as it comes first in an agent's instructions: what it needs at all times, then each tool of `listing`
/// (the tool server's, as this agent is given it), named as its harness calls them (`prefix`).
pub fn prompt(listing: Option<&Value>, prefix: &str) -> String {
    let mut text = AGENTS.trim_end().to_owned();
    if let Some(tools) = listing.and_then(|l| l["tools"].as_array()).filter(|t| !t.is_empty()) {
        text.push_str(
            "\n\n## Your workspace tools\n\nEach tool Polybius gives you, as it is defined, then how it works. Polybius's \
             own tools for your container come first (`file_read`, `file_write`, `file_edit`, `file_glob`, `file_grep`, \
             `shell`, `shell_stop`, `web_fetch`, `todo_write`): every agent has them, whatever its harness, and they run \
             unrestricted in your container; a harness may have tools of its own beside them, which it describes.\n\n",
        );
        let entries: Vec<String> = tools.iter().map(|tool| tool_entry(tool, prefix)).collect();
        text.push_str(&entries.join("\n"));
    }
    text.trim_end().to_owned()
}

/// The fingerprint of Polybius's manual (prose and workspace tool definitions) last told to a workspace's sessions.
const FINGERPRINT: &str = "manual_fingerprint";

/// A fingerprint of the manual and workspace tool definitions shipped with this version of Polybius.
pub fn fingerprint() -> String {
    let listing = crate::agent_tools::every_tool();
    let text = prompt(Some(&listing), "");
    crate::ids::sha256_hex(&text)
}

/// What kept sessions are told when Polybius's manual or workspace tools changed across a restart.
pub fn renewed() -> String {
    "Polybius's manual and workspace tools changed with this update (some tools, names or rules may differ from the \
     copy in your earlier instructions): check the live tool definitions and use `docs` whenever unsure, until your \
     session process next starts anew."
        .to_owned()
}

/// Once the sessions kept through a restart are taken back: for each workspace where the manual's fingerprint changed
/// since the last start, tells every running session of its agents that the manual and workspace tools changed, then
/// records the fingerprint of now. Answers how many sessions it reached.
pub async fn tell_sessions(install: &crate::workspaces::Installation) -> usize {
    let now = fingerprint();
    let mut reached = 0;
    for state in install.all() {
        let prev = match crate::db::setting(&state.db, FINGERPRINT).await {
            Ok(prev) => prev,
            Err(e) => {
                tracing::warn!("Workspace {}'s manual fingerprint could not be read: {e:?}", state.workspace.id);
                continue;
            }
        };
        if prev.as_deref() == Some(now.as_str()) {
            continue;
        }
        reached += crate::work::tell_workspace_sessions(state.workspace.id, &renewed()).await;
        if let Err(e) = crate::db::set_setting(&state.db, FINGERPRINT, Some(&now)).await {
            tracing::warn!("Workspace {}'s manual fingerprint could not be kept: {e:?}", state.workspace.id);
        }
    }
    reached
}

/// The `docs` tool, as the tool server lists it.
pub fn listing() -> Value {
    json!({
        "name": "docs",
        "description": "Polybius's documentation, the same for every agent and every workspace: how Polybius works for \
            the people who use it (roles and rights, conversations, files, repositories, calls, every setting and where \
            it is, the `polybius` command line in full, updates, backups, publishing, transcription, limits). Nothing \
            given: its contents, each page's topic, title, what it covers and its sections. `topic`: a page whole; \
            with `section`, only that section. `words`: the paragraphs of every page that hold them all.",
        "inputSchema": { "type": "object", "properties": {
            "topic": { "type": "string", "description": "A page's topic, as the contents name it (`cli`, `updates`, \
                `settings-workspace`), or words of its title." },
            "section": { "type": "string", "description": "With `topic`: words of a section's heading, for that section \
                alone (`update apply`, `Notifications`)." },
            "words": { "type": "string", "description": "Words to find, all of them, case aside: every paragraph that \
                holds them, with its page and section (20 at most)." },
        } },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every tool Polybius may give an agent, as the tool server lists them.
    fn every_tool() -> Vec<Value> {
        let listed = crate::agent_tools::every_tool();
        listed["tools"].as_array().unwrap().clone()
    }

    #[test]
    fn every_tool_has_its_prose_and_every_prose_its_tool() {
        let tools = every_tool();
        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        for name in &names {
            let prose = notes(name).unwrap_or_else(|| panic!("the tool `{name}` has no page of prose (manual/tools/{name}.md)"));
            let words = prose.split_whitespace().count();
            assert!(words >= 80, "the tool `{name}`'s prose is too short to say how it works ({words} words)");
        }
        for (name, _) in TOOL_NOTES {
            assert!(names.contains(name), "manual/tools/{name}.md is about no tool Polybius gives");
        }
        // And each tool says what it does, and each argument what it is.
        for tool in &tools {
            let name = tool["name"].as_str().unwrap();
            assert!(tool["description"].as_str().unwrap_or_default().len() >= 60, "`{name}` has no real description");
            for (argument, schema) in tool["inputSchema"]["properties"].as_object().unwrap() {
                assert!(
                    schema["description"].as_str().is_some_and(|d| d.len() >= 10),
                    "`{name}`'s argument `{argument}` says nothing of itself"
                );
            }
        }
    }

    #[test]
    fn the_prompt_holds_every_tool_given_and_no_other() {
        let listed = crate::agent_tools::every_tool();
        let text = prompt(Some(&listed), "mcp__polybius-workspace__");
        for tool in listed["tools"].as_array().unwrap() {
            let name = tool["name"].as_str().unwrap();
            assert!(text.contains(&format!("### `{name}` (`mcp__polybius-workspace__{name}`)")), "{name}");
        }
        let few = json!({ "tools": [listed["tools"][0].clone()] });
        let text = prompt(Some(&few), "");
        assert_eq!(text.matches("\n### `").count(), 1);
        assert!(!prompt(None, "").contains("Your workspace tools"));
    }

    #[test]
    fn each_page_has_a_title_a_summary_and_sections() {
        for page in PAGES {
            assert!(page.text.starts_with("# "), "{} has no title", page.topic);
            assert!(page.summary().len() > 40, "{} says nothing of what it covers", page.topic);
            assert!(!page.sections().is_empty(), "{} has no sections", page.topic);
        }
        let topics: std::collections::BTreeSet<&str> = PAGES.iter().map(|p| p.topic).collect();
        assert_eq!(topics.len(), PAGES.len(), "two pages share a topic");
    }

    #[test]
    fn the_docs_tool_gives_the_contents_a_page_a_section_and_what_holds_words() {
        let contents = docs(&json!({})).unwrap();
        assert_eq!(contents["pages"].as_array().unwrap().len(), PAGES.len());
        let cli = docs(&json!({ "topic": "cli" })).unwrap();
        assert!(cli["text"].as_str().unwrap().starts_with("# "));
        // By words of its title too.
        assert_eq!(docs(&json!({ "topic": "command line" })).unwrap()["topic"], "cli");
        let section = docs(&json!({ "topic": "cli", "section": "update apply" })).unwrap();
        let text = section["text"].as_str().unwrap();
        assert!(text.starts_with('#') && text.contains("update apply"), "{text}");
        assert!(docs(&json!({ "topic": "nothing-of-the-sort" })).unwrap_err().contains("The pages:"));
        let found = docs(&json!({ "words": "rollback" })).unwrap();
        assert!(!found["found"].as_array().unwrap().is_empty());
        assert!(found["found"][0]["topic"].is_string() && found["found"][0]["section"].is_string());
    }

    /// The command line's own help, every command of it.
    fn commands() -> Vec<String> {
        let help = crate::cli::HELP;
        let listed = help.split("Commands:\n").nth(1).unwrap().split("\n\n").next().unwrap();
        listed
            .lines()
            .filter(|line| line.starts_with("  ") && !line.starts_with("   "))
            .map(|line| {
                line.split_whitespace()
                    .take_while(|w| w.chars().all(|c| c.is_ascii_lowercase() || c == '-'))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .filter(|c| !c.is_empty())
            .collect()
    }

    #[test]
    fn the_command_line_page_tells_of_every_command() {
        let cli = page("cli").unwrap();
        let headings = cli.sections();
        let commands = commands();
        assert!(commands.len() > 40, "{commands:?}");
        for command in commands {
            assert!(
                headings.iter().any(|h| h.trim_matches('`').starts_with(&format!("polybius {command}"))),
                "the page cli has no section for `polybius {command}`"
            );
        }
    }

    /// The titles of the settings' cards, as the web client's code gives them (`card(tr("Title"), …)`).
    fn cards() -> std::collections::BTreeSet<String> {
        let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../web/src");
        let mut titles = std::collections::BTreeSet::new();
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let code = std::fs::read_to_string(&path).unwrap();
            for (at, _) in code.match_indices("card(") {
                if code[..at].chars().last().is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
                    continue;
                }
                let rest = code[at + "card(".len()..].trim_start();
                if let Some(title) = rest.strip_prefix("tr(\"").and_then(|r| r.split_once("\")")).map(|(t, _)| t) {
                    titles.insert(title.to_owned());
                }
            }
        }
        titles
    }

    #[test]
    fn the_settings_pages_tell_of_every_card() {
        let headings: Vec<&str> = ["settings-personal", "settings-workspace", "settings-server"]
            .iter()
            .flat_map(|topic| page(topic).unwrap().sections())
            .collect();
        let cards = cards();
        assert!(cards.len() > 15, "{cards:?}");
        for card in cards {
            assert!(headings.contains(&card.as_str()), "no section of the settings' pages is called {card}");
        }
    }

    #[tokio::test]
    async fn kept_sessions_are_told_once_when_the_manual_changes() {
        let (state, data, _) = crate::agent_tools::tests::workspace("manual-fingerprint").await;
        // First start with this build records the fingerprint (0 running sessions here).
        assert_eq!(tell_sessions(&state.install()).await, 0);
        assert_eq!(crate::db::setting(&state.db, FINGERPRINT).await.unwrap(), Some(fingerprint()));
        // Same fingerprint on the next start: nothing changes.
        assert_eq!(tell_sessions(&state.install()).await, 0);
        // An older fingerprint from before an update is replaced by the current one.
        crate::db::set_setting(&state.db, FINGERPRINT, Some("old")).await.unwrap();
        assert_eq!(tell_sessions(&state.install()).await, 0);
        assert_eq!(crate::db::setting(&state.db, FINGERPRINT).await.unwrap(), Some(fingerprint()));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
