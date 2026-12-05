//! The Claude models an agent on Claude Code may work with, as Claude Code itself lists them for the account the agent
//! is signed in to: nothing of them is written into Polybius, so a new family, a model released an hour ago or a
//! renamed effort level is offered as soon as the installed Claude Code offers it.
//!
//! Claude Code says them when asked to start (its stream-json `initialize` control request, answered before any
//! message, with no conversation made): each model's value (what `--model` takes: an alias such as `opus`, a full name,
//! or `default`), the model it stands for, its name and description, and the effort levels it takes. Polybius asks it
//! contained in the agent's own folder, as it signs it in (`work::claude_with_folder`), keeps the answer for each agent
//! (`KEPT`) and asks again once it is `FRESH` no more, keeping the last answer when asking fails. A session starts with
//! the model and effort chosen for the agent only if its account still offers them (`offered`): else with Claude
//! Code's default, which the agent's setup says (`outdated`).

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::layout::Layout;

/// How long a list is taken as it is before Claude Code is asked again.
const FRESH: Duration = Duration::from_secs(10 * 60);
/// How long Claude Code has to answer.
const ANSWER: Duration = Duration::from_secs(30);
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
    /// The effort levels it takes, from the least (none when it takes no effort).
    pub efforts: Vec<String>,
}

impl Model {
    /// Whether it is the model `name` (its value, or the model it stands for).
    fn is(&self, name: &str) -> bool {
        self.id == name || self.resolved.as_deref() == Some(name)
    }
}

/// Each agent's list (its folder and its username), with when it was had.
type Kept = HashMap<(PathBuf, String), (Vec<Model>, Instant)>;
static KEPT: LazyLock<Mutex<Kept>> = LazyLock::new(Mutex::default);

fn key(layout: &Layout, agent: &str) -> (PathBuf, String) {
    (layout.home().to_path_buf(), agent.to_owned())
}

/// The models Claude Code offers the agent `agent` (its username; `layout` is for it), asked of it when the list kept
/// is not fresh (Claude Code's `bin`), else as kept; none when it was never had.
pub async fn of(bin: &str, layout: &Layout, agent: &str) -> Option<Vec<Model>> {
    let kept = kept_with_age(layout, agent);
    if let Some((models, at)) = &kept
        && at.elapsed() < FRESH
    {
        return Some(models.clone());
    }
    match ask(bin, layout, agent).await {
        Ok(models) if !models.is_empty() => {
            let mut all = KEPT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            all.insert(key(layout, agent), (models.clone(), Instant::now()));
            Some(models)
        }
        Ok(_) => kept.map(|(models, _)| models),
        Err(e) => {
            tracing::warn!("Claude Code did not list its models for @{agent}: {e}");
            kept.map(|(models, _)| models)
        }
    }
}

fn kept_with_age(layout: &Layout, agent: &str) -> Option<(Vec<Model>, Instant)> {
    KEPT.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&key(layout, agent)).cloned()
}

/// Forgets the list kept for the agent (signed in or out: its account, and so its models, may be another).
pub fn forget(layout: &Layout, agent: &str) {
    KEPT.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&key(layout, agent));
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
            let efforts = model["supportedEffortLevels"].as_array().into_iter().flatten().filter_map(text).collect();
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

/// The model in effect for a choice of `model` (none: the default), in `models`.
pub fn in_effect<'a>(models: &'a [Model], model: Option<&str>) -> Option<&'a Model> {
    let model = model.filter(|m| !m.is_empty()).unwrap_or(DEFAULT);
    models.iter().find(|m| m.is(model))
}

/// The model and effort a session starts with, for those chosen (`chosen`), as far as the agent's account still offers
/// them (`models`, as kept; none known: as chosen): a model it no longer offers gives way to the default, and an effort
/// the model in effect does not take is left out (Claude Code's own then).
pub fn offered<'a>(models: Option<&[Model]>, chosen: (Option<&'a str>, Option<&'a str>)) -> (Option<&'a str>, Option<&'a str>) {
    let Some(models) = models.filter(|m| !m.is_empty()) else { return chosen };
    let (model, effort) = chosen;
    let model = model.filter(|m| *m != DEFAULT && in_effect(models, Some(m)).is_some());
    let takes = in_effect(models, model).map_or(&[][..], |m| &m.efforts[..]);
    (model, effort.filter(|e| takes.iter().any(|t| t == e)))
}

/// What the agent's setup says of a choice its account no longer offers (`models`, as listed), if it is one: the model,
/// or the effort the model in effect does not take.
pub fn outdated(models: &[Model], model: Option<&str>, effort: Option<&str>) -> Option<String> {
    if models.is_empty() {
        return None;
    }
    if let Some(model) = model.filter(|m| !m.is_empty() && *m != DEFAULT)
        && in_effect(models, Some(model)).is_none()
    {
        return Some(format!("{model} is no longer offered to its account: it works with the default model"));
    }
    let (Some(effort), Some(current)) = (effort.filter(|e| !e.is_empty()), in_effect(models, model)) else { return None };
    if current.efforts.iter().any(|e| e == effort) {
        return None;
    }
    Some(if current.efforts.is_empty() {
        format!("{} takes no effort level: it works with its own", current.label)
    } else {
        format!("{} takes no effort {effort}: it works with its own", current.label)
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
            {"value": "claude-haiku-8", "displayName": "Haiku 8"},
            {"displayName": "no value"},
        ]}))
    }

    #[test]
    fn the_models_are_read_from_claude_codes_answer_in_its_order() {
        let models = listed();
        assert_eq!(models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["default", "opus", "claude-haiku-8"]);
        assert_eq!(models[1].resolved.as_deref(), Some("claude-opus-9"));
        assert_eq!((models[2].label.as_str(), models[2].efforts.len()), ("Haiku 8", 0));
        assert_eq!(in_effect(&models, None).unwrap().id, "default");
        assert_eq!(in_effect(&models, Some("claude-opus-9")).unwrap().id, "default", "by the model it stands for");
    }

    #[test]
    fn a_choice_no_longer_offered_gives_way_to_the_default_and_says_so() {
        let models = listed();
        // Offered: kept as chosen.
        assert_eq!(offered(Some(&models), (Some("opus"), Some("max"))), (Some("opus"), Some("max")));
        assert_eq!(outdated(&models, Some("opus"), Some("max")), None);
        // A model gone: the default, the effort kept if the default takes it.
        assert_eq!(offered(Some(&models), (Some("claude-opus-1"), Some("high"))), (None, Some("high")));
        assert!(outdated(&models, Some("claude-opus-1"), None).unwrap().contains("no longer offered"));
        // An effort the model does not take: left out.
        assert_eq!(offered(Some(&models), (Some("opus"), Some("xhigh"))), (Some("opus"), None));
        assert!(outdated(&models, Some("opus"), Some("xhigh")).unwrap().contains("takes no effort xhigh"));
        assert_eq!(offered(Some(&models), (Some("claude-haiku-8"), Some("low"))), (Some("claude-haiku-8"), None));
        assert!(outdated(&models, Some("claude-haiku-8"), Some("low")).unwrap().contains("takes no effort level"));
        // The default, named: none.
        assert_eq!(offered(Some(&models), (Some("default"), None)), (None, None));
        // Nothing known: as chosen.
        assert_eq!(offered(None, (Some("claude-opus-1"), Some("xhigh"))), (Some("claude-opus-1"), Some("xhigh")));
        assert_eq!(outdated(&[], Some("claude-opus-1"), None), None);
    }
}
