//! The Claude models an agent on Claude Code may work with, as Claude Code itself lists them for the account the agent
//! is signed in to: nothing of them is written into Polybius, so a new family, a model released an hour ago or a
//! renamed effort level is offered as soon as the installed Claude Code offers it.
//!
//! Claude Code says them when asked to start (its stream-json `initialize` control request, answered before any
//! message, with no conversation made): each model's value (what `--model` takes: an alias such as `opus`, a full name,
//! or `default`), the model it stands for, its name and description, and the effort levels it takes. Polybius asks it
//! contained in the agent's own folder, as it signs it in (`work::claude_with_folder`), and keeps the answer for each
//! agent (`KEPT`). A list kept is given at once, and asked again in the background once it is `FRESH` no more (one
//! question at a time for an agent; a failed one keeps the last answer); only when none was ever had does a caller
//! wait, at most `ANSWER`, and a failure then is not asked again for `RETRY`. A session starts with the model and
//! effort chosen for the agent only if its account still offers them (`offered`): else with Claude Code's default,
//! which the agent's setup says (`outdated`).

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

use polybius_protocol::words::{Words, words};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::layout::Layout;

/// How long a list is taken as it is before Claude Code is asked again.
const FRESH: Duration = Duration::from_secs(10 * 60);
/// How long Claude Code has to answer.
const ANSWER: Duration = Duration::from_secs(20);
/// How long a failure to have any list stands before Claude Code is asked again.
const RETRY: Duration = Duration::from_secs(2 * 60);
/// The value of the model Claude Code works with when none is named.
pub const DEFAULT: &str = "default";

/// A model as Claude Code offers it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Model {
    /// What `--model` takes.
    pub id: String,
    /// The model it stands for (an alias's or the default's), when Claude Code says.
    pub resolved: Option<String>,
    /// Its name, as people read it.
    pub label: String,
    pub description: String,
    /// The effort levels it takes, from the least (empty: it takes none); none when Claude Code does not say.
    pub efforts: Option<Vec<String>>,
}

/// What is kept for an agent: its list and when it was had, when the last failure to have one was, the lock its
/// questions take (one at a time), and how many times it was forgotten (`forget`): a question asked before that
/// was for the account it was signed in to then, and its answer is not kept.
#[derive(Default)]
struct Entry {
    models: Option<(Vec<Model>, Instant)>,
    failed: Option<Instant>,
    asking: Arc<tokio::sync::Mutex<()>>,
    generation: u64,
}

/// Each agent's, by its own folder.
static KEPT: LazyLock<Mutex<HashMap<PathBuf, Entry>>> = LazyLock::new(Mutex::default);

fn with_entry<T>(layout: &Layout, f: impl FnOnce(&mut Entry) -> T) -> T {
    let mut all = KEPT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    f(all.entry(layout.agent()).or_default())
}

/// The models Claude Code offers the agent `agent` (its username; `layout` is for it, Claude Code's `bin`): the list
/// kept, at once (asked again in the background once it is not fresh); when none was ever had, asked now, unless that
/// failed a moment ago. None when no list could be had.
pub async fn of(bin: &str, layout: &Layout, agent: &str) -> Option<Vec<Model>> {
    let (kept, failed, asking) = with_entry(layout, |e| (e.models.clone(), e.failed, Arc::clone(&e.asking)));
    if let Some((models, at)) = kept {
        if at.elapsed() >= FRESH
            && let Ok(held) = asking.try_lock_owned()
        {
            let (bin, layout, agent) = (bin.to_owned(), layout.clone(), agent.to_owned());
            tokio::spawn(async move {
                let _held = held;
                refresh(&bin, &layout, &agent).await;
            });
        }
        return Some(models);
    }
    if failed.is_some_and(|at| at.elapsed() < RETRY) {
        return None;
    }
    // (A question already under way is waited for, and its answer taken.)
    let _held = asking.lock().await;
    if let Some((models, _)) = with_entry(layout, |e| e.models.clone()) {
        return Some(models);
    }
    refresh(bin, layout, agent).await
}

/// Asks Claude Code for the agent's list and keeps what it says (on a failure, when that was).
async fn refresh(bin: &str, layout: &Layout, agent: &str) -> Option<Vec<Model>> {
    let asked = with_entry(layout, |e| e.generation);
    let found = ask(bin, layout, agent).await;
    keep(layout, agent, asked, found)
}

/// Keeps what Claude Code said of the agent's list when asked at `asked` (the entry's generation then), unless the list
/// was forgotten meanwhile (signed in or out: the answer may be the account's before). Answers the list kept now.
fn keep(layout: &Layout, agent: &str, asked: u64, found: Result<Vec<Model>, String>) -> Option<Vec<Model>> {
    with_entry(layout, |e| {
        if e.generation != asked {
            tracing::info!("@{agent} signed in or out while its models were asked: the answer is not kept");
            return e.models.as_ref().map(|(models, _)| models.clone());
        }
        match found {
            Ok(models) if !models.is_empty() => {
                e.models = Some((models.clone(), Instant::now()));
                e.failed = None;
                Some(models)
            }
            found => {
                if let Err(error) = found {
                    tracing::warn!("Claude Code did not list its models for @{agent}: {error}");
                }
                e.failed = Some(Instant::now());
                e.models.as_ref().map(|(models, _)| models.clone())
            }
        }
    })
}

/// Forgets the list kept for the agent (signed in or out: its account, and so its models, may be another), and what a
/// question under way will answer.
pub fn forget(layout: &Layout) {
    with_entry(layout, |e| {
        e.models = None;
        e.failed = None;
        e.generation += 1;
    });
}

/// Asks Claude Code for its models: started contained in the agent's folder, given the `initialize` control request,
/// read until it answers it, then stopped.
async fn ask(bin: &str, layout: &Layout, agent: &str) -> Result<Vec<Model>, String> {
    let args = [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--no-session-persistence",
        "--strict-mcp-config",
    ];
    let mut command = crate::work::claude_with_folder(bin, layout, agent, &args)?;
    command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let mut child = command.spawn().map_err(|e| format!("Claude Code could not start: {e}"))?;
    let mut input = child.stdin.take().ok_or("Claude Code took no input")?;
    let output = child.stdout.take().ok_or("Claude Code gave no output")?;
    let asked = r#"{"type":"control_request","request_id":"polybius-models","request":{"subtype":"initialize"}}"#;
    let answer = async {
        input.write_all(format!("{asked}\n").as_bytes()).await.map_err(|e| e.to_string())?;
        input.flush().await.map_err(|e| e.to_string())?;
        let mut lines = BufReader::new(output).lines();
        while let Some(line) = lines.next_line().await.map_err(|e| e.to_string())? {
            let Ok(said) = serde_json::from_str::<Value>(&line) else { continue };
            if said["type"] == "control_response" && said["response"]["request_id"] == "polybius-models" {
                return match said["response"]["subtype"].as_str() {
                    Some("success") => Ok(models_in(&said["response"]["response"])),
                    _ => Err(said["response"]["error"].as_str().unwrap_or("it refused").to_owned()),
                };
            }
        }
        Err("it ended without answering".to_owned())
    };
    let found = tokio::time::timeout(ANSWER, answer).await.unwrap_or_else(|_| Err("it did not answer in time".into()));
    drop(input);
    let _ = child.kill().await;
    found
}

/// The models of Claude Code's answer to `initialize`, in its order.
fn models_in(answer: &Value) -> Vec<Model> {
    let text = |value: &Value| value.as_str().map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned);
    answer["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|model| {
            let id = text(&model["value"])?;
            let efforts = model["supportedEffortLevels"].as_array().map(|all| all.iter().filter_map(text).collect());
            Some(Model {
                label: text(&model["displayName"]).unwrap_or_else(|| id.clone()),
                resolved: text(&model["resolvedModel"]),
                description: text(&model["description"]).unwrap_or_default(),
                efforts,
                id,
            })
        })
        .collect()
}

/// The model in effect for a choice of `model` (none: the default), in `models`: the one of that value, else one that
/// stands for it (a full name chosen, offered as an alias), never the default for a model named.
pub fn in_effect<'a>(models: &'a [Model], model: Option<&str>) -> Option<&'a Model> {
    let model = model.filter(|m| !m.is_empty()).unwrap_or(DEFAULT);
    models
        .iter()
        .find(|m| m.id == model)
        .or_else(|| models.iter().find(|m| m.id != DEFAULT && m.resolved.as_deref() == Some(model)))
}

/// Whether the model in effect takes the effort `effort` (Claude Code saying nothing of its levels: as chosen).
fn takes(model: Option<&Model>, effort: &str) -> bool {
    model.is_none_or(|m| m.efforts.as_ref().is_none_or(|all| all.iter().any(|e| e == effort)))
}

/// The model and effort a session starts with, for those chosen (`chosen`), as far as the agent's account still offers
/// them (`models`, as kept; none known: as chosen): a model it no longer offers gives way to the default, and an effort
/// the model in effect does not take is left out (Claude Code's own then).
pub fn offered<'a>(models: Option<&[Model]>, chosen: (Option<&'a str>, Option<&'a str>)) -> (Option<&'a str>, Option<&'a str>) {
    let Some(models) = models.filter(|m| !m.is_empty()) else { return chosen };
    let (model, effort) = chosen;
    let model = model.filter(|m| *m != DEFAULT && in_effect(models, Some(m)).is_some());
    let current = in_effect(models, model);
    (model, effort.filter(|e| current.is_some() && takes(current, e)))
}

/// What the agent's setup says of a choice its account no longer offers (`models`, as listed), if it is one: the model,
/// or the effort the model in effect does not take.
pub fn outdated(models: &[Model], model: Option<&str>, effort: Option<&str>) -> Option<Words> {
    if models.is_empty() {
        return None;
    }
    let model = model.filter(|m| !m.is_empty() && *m != DEFAULT);
    if let Some(model) = model
        && in_effect(models, Some(model)).is_none()
    {
        return Some(words("{model} is no longer offered to its account: it works with the default model.").with("model", model));
    }
    let (Some(effort), Some(current)) = (effort.filter(|e| !e.is_empty()), in_effect(models, model)) else { return None };
    if takes(Some(current), effort) {
        return None;
    }
    let name: polybius_protocol::words::Value =
        if model.is_none() { words("The default model").into() } else { current.label.clone().into() };
    Some(if current.efforts.as_ref().is_some_and(Vec::is_empty) {
        words("{model} takes no effort level: it works without one.").with("model", name)
    } else {
        words("{model} takes no effort {effort}: it works with its own.").with("model", name).with("effort", effort)
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn listed() -> Vec<Model> {
        models_in(&json!({"models": [
            {"value": "default", "resolvedModel": "claude-opus-9", "displayName": "Default (recommended)",
             "description": "Opus 9", "supportedEffortLevels": ["low", "high", "max"]},
            {"value": "opus", "resolvedModel": "claude-opus-9", "displayName": "Opus 9",
             "supportedEffortLevels": ["low", "high", "max"]},
            {"value": "claude-haiku-8", "displayName": "Haiku 8", "supportedEffortLevels": []},
            {"value": "sonnet[1m]", "displayName": "Sonnet 9 (1M)"},
            {"displayName": "no value"},
        ]}))
    }

    #[test]
    fn the_models_are_read_from_claude_codes_answer_in_its_order() {
        let models = listed();
        assert_eq!(models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["default", "opus", "claude-haiku-8", "sonnet[1m]"]);
        assert_eq!(models[1].resolved.as_deref(), Some("claude-opus-9"));
        assert_eq!((models[2].label.as_str(), models[2].efforts.as_deref()), ("Haiku 8", Some(&[][..])));
        assert_eq!(models[3].efforts, None, "not said");
        assert_eq!(in_effect(&models, None).unwrap().id, "default");
        assert_eq!(in_effect(&models, Some("claude-opus-9")).unwrap().id, "opus", "by the model it stands for, never the default");
        assert_eq!(in_effect(&models, Some("sonnet[1m]")).unwrap().id, "sonnet[1m]");
    }

    #[test]
    fn a_list_asked_before_a_sign_in_or_out_is_not_kept() {
        let data = std::env::temp_dir().join(format!("polybius-claude-models-{}", crate::ids::new()));
        let layout = Layout::within(&data).for_agent(Some("claude"));
        let kept = || with_entry(&layout, |e| e.models.as_ref().map(|(models, _)| models.clone()));
        // Asked, then signed in to another account before the answer: nothing of it is kept.
        let asked = with_entry(&layout, |e| e.generation);
        forget(&layout);
        assert_eq!(keep(&layout, "claude", asked, Ok(listed())), None);
        assert_eq!(kept(), None);
        // A failure then is not one of the new account's either.
        assert_eq!(keep(&layout, "claude", asked, Err("it ended".into())), None);
        assert!(with_entry(&layout, |e| e.failed.is_none()));
        // Asked since: kept.
        let asked = with_entry(&layout, |e| e.generation);
        assert_eq!(keep(&layout, "claude", asked, Ok(listed())), Some(listed()));
        assert_eq!(kept(), Some(listed()));
        forget(&layout);
        assert_eq!(kept(), None);
    }

    #[test]
    fn a_choice_no_longer_offered_gives_way_to_the_default_and_says_so() {
        let models = listed();
        // Offered: kept as chosen.
        assert_eq!(offered(Some(&models), (Some("opus"), Some("max"))), (Some("opus"), Some("max")));
        assert_eq!(outdated(&models, Some("opus"), Some("max")), None);
        // A model gone: the default, the effort kept if the default takes it.
        assert_eq!(offered(Some(&models), (Some("claude-opus-1"), Some("high"))), (None, Some("high")));
        let said = |w: Option<Words>| w.map(|w| w.english()).unwrap_or_default();
        assert!(said(outdated(&models, Some("claude-opus-1"), None)).contains("no longer offered"));
        // An effort the model does not take: left out.
        assert_eq!(offered(Some(&models), (Some("opus"), Some("xhigh"))), (Some("opus"), None));
        assert!(said(outdated(&models, Some("opus"), Some("xhigh"))).contains("Opus 9 takes no effort xhigh"));
        assert_eq!(offered(Some(&models), (Some("claude-haiku-8"), Some("low"))), (Some("claude-haiku-8"), None));
        assert!(said(outdated(&models, Some("claude-haiku-8"), Some("low"))).contains("takes no effort level"));
        // Levels not said: the effort as chosen.
        assert_eq!(offered(Some(&models), (Some("sonnet[1m]"), Some("max"))), (Some("sonnet[1m]"), Some("max")));
        assert_eq!(outdated(&models, Some("sonnet[1m]"), Some("max")), None);
        // The default, named: none.
        assert_eq!(offered(Some(&models), (Some("default"), None)), (None, None));
        // Nothing known: as chosen.
        assert_eq!(offered(None, (Some("claude-opus-1"), Some("xhigh"))), (Some("claude-opus-1"), Some("xhigh")));
        assert_eq!(outdated(&[], Some("claude-opus-1"), None), None);
    }
}
