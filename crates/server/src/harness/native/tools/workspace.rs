//! The workspace tools (see `agent_tools`), offered as tools of the harness's own: listed as the relay lists them to
//! Claude Code (`agent_tools::listing`, by the same flags), named as Claude Code names them
//! (`mcp__polybius-workspace__<tool>`, so the manual's words and the steps read the same), and called over the same
//! socket. The socket answers the harness's own questions too: the agent's ceiling for a command (`bash_gate`), and
//! where its model is reached (`harness::native::gate`).

use std::{
    io::{BufRead, Write},
    path::PathBuf,
    time::Duration,
};

use serde_json::{Value, json};

use super::Outcome;
use crate::harness::native::conversation::Image;

/// The workspace tools' socket in the container, and the relay's flags (what it lists).
#[derive(Clone, Debug)]
pub struct Workspace {
    pub socket: PathBuf,
    pub flags: Vec<String>,
}

/// The prefix of a workspace tool's name, as Claude Code names it.
pub fn prefix() -> String {
    format!("mcp__{}__", crate::agent_tools::SERVER)
}

impl Workspace {
    /// The tools, as the model is offered them: each by its prefixed name, its description and its input.
    pub fn specs(&self) -> Vec<(String, String, Value)> {
        let listing = crate::agent_tools::listing_for(&self.flags);
        listing["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|tool| {
                let name = tool["name"].as_str()?;
                let description = tool["description"].as_str().unwrap_or_default().to_owned();
                let schema = tool.get("inputSchema").cloned().unwrap_or_else(|| json!({ "type": "object" }));
                Some((format!("{}{name}", prefix()), description, schema))
            })
            .collect()
    }

    /// Asks the server one line over the socket, and reads its answer (in a thread of its own: a call may wait long,
    /// for a person).
    pub async fn ask(&self, request: Value, wait: Option<Duration>) -> Result<Value, String> {
        let socket = self.socket.clone();
        let asked = tokio::task::spawn_blocking(move || -> std::io::Result<Value> {
            let mut stream = std::os::unix::net::UnixStream::connect(&socket)?;
            stream.set_read_timeout(wait)?;
            writeln!(stream, "{request}")?;
            let mut line = String::new();
            std::io::BufReader::new(stream).read_line(&mut line)?;
            serde_json::from_str(&line).map_err(std::io::Error::other)
        })
        .await;
        match asked {
            Ok(Ok(answer)) => Ok(answer),
            Ok(Err(e)) => Err(format!("Polybius could not be reached ({e}).")),
            Err(e) => Err(format!("Polybius could not be reached ({e}).")),
        }
    }

    /// Calls the workspace tool `tool` (its own name, without the prefix): what it answered (a picture as a picture).
    pub async fn call(&self, tool: &str, input: &Value) -> Outcome {
        match self.ask(json!({ "tool": tool, "arguments": input }), None).await {
            Ok(answer) => {
                let ok = answer["ok"] == true;
                let text = answer["text"].as_str().unwrap_or_default().to_owned();
                let (text, images) = pictures(ok, text);
                Outcome { text, is_error: !ok, images }
            }
            Err(e) => Outcome::error(e),
        }
    }

    /// The agent's ceiling for a command in the foreground, in milliseconds (as the bash gate asks it).
    pub async fn ceiling_ms(&self) -> u64 {
        let asked = self.ask(json!({ "gate": "bash" }), Some(Duration::from_secs(3))).await;
        asked.ok().and_then(|a| a["ceiling_ms"].as_u64()).unwrap_or(crate::bash_gate::CEILING_MS)
    }
}

/// A tool's answer with the picture it holds, if any, taken apart (as the relay gives it to Claude Code, see
/// `agent_tools::content`).
fn pictures(ok: bool, text: String) -> (String, Vec<Image>) {
    if ok
        && text.starts_with('{')
        && text.contains("\"image\"")
        && let Ok(Value::Object(mut answer)) = serde_json::from_str::<Value>(&text)
        && let Some(image) = answer.remove("image").filter(|i| i["data"].is_string())
    {
        let media_type = image["mimeType"].as_str().unwrap_or("image/jpeg").to_owned();
        let data = image["data"].as_str().unwrap_or_default().to_owned();
        return (Value::Object(answer).to_string(), vec![Image { media_type, data }]);
    }
    (text, Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_is_taken_out_of_an_answer() {
        let (text, images) = pictures(true, r#"{"image":{"data":"AAA","mimeType":"image/png"},"title":"T"}"#.into());
        assert_eq!((text.as_str(), images[0].media_type.as_str()), (r#"{"title":"T"}"#, "image/png"));
        assert_eq!(pictures(false, "{\"image\":1}".into()).1, Vec::new());
    }
}
