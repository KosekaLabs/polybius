//! The workspace tools of the server's (see `agent_tools`), reached from the container: listed as the relay lists them
//! to Claude Code (`agent_tools::listing`, by the same flags: Polybius's own tools among them, run in the container),
//! offered by Polybius's harness as Claude Code names them (`mcp__polybius-workspace__<tool>`, so the manual's words
//! and the steps read the same), and called over the same socket. The socket answers the tools' own questions too: the
//! agent's ceiling for a command (`bash_gate`), and where Polybius's harness reaches its model
//! (`harness::native::gate`).

use std::{path::PathBuf, time::Duration};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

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
    /// The workspace tools the relay would list with these flags (Polybius's own among them), as MCP lists them.
    pub fn listing(&self) -> Vec<Value> {
        let listed = crate::agent_tools::listing_for(&self.flags);
        listed["tools"].as_array().cloned().unwrap_or_default()
    }

    /// Asks the server one line over the socket, and reads its answer (`wait` at most, if given: a call may wait long,
    /// for a person). Dropped before its answer (the turn interrupted), its connection closes, which gives the call up
    /// on the server (see `agent_tools::serve`).
    pub async fn ask(&self, request: Value, wait: Option<Duration>) -> Result<Value, String> {
        let asked = async {
            let mut stream = tokio::net::UnixStream::connect(&self.socket).await?;
            stream.write_all(format!("{request}\n").as_bytes()).await?;
            let mut line = String::new();
            tokio::io::BufReader::new(stream).read_line(&mut line).await?;
            serde_json::from_str::<Value>(&line).map_err(std::io::Error::other)
        };
        let answered = match wait {
            Some(wait) => tokio::time::timeout(wait, asked)
                .await
                .unwrap_or_else(|_| Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "no answer in time"))),
            None => asked.await,
        };
        answered.map_err(|e| format!("Polybius could not be reached ({e})."))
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
