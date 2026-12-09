//! The tool the agent keeps the person's own files with (`files`): their pinned and recent repository files, the
//! sidebar's Files pill, listed, pinned and unpinned for them.

use serde_json::{Value, json};

use super::{Caller, Target, failed, target, time};
use crate::AppState;

/// `files`: lists, pins, or unpins repository files in the person's Files pill (pinned and recent files).
pub(super) async fn files(state: &AppState, caller: &Caller, arguments: &Value) -> Result<Value, String> {
    let asker = &caller.asker;
    let action = arguments["action"].as_str().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("list");
    let listed = match action {
        "list" => crate::user_files::list_for(state, asker).await.map_err(failed)?,
        "pin" | "unpin" => {
            let channel_arg = arguments["channel"].as_str().unwrap_or_default().trim();
            if channel_arg.is_empty() {
                return Err("`channel` is required (as `#name`).".into());
            }
            let raw_path = arguments["path"].as_str().unwrap_or_default().trim();
            if raw_path.is_empty() {
                return Err("`path` is required (a path in the channel's repository).".into());
            }
            let place = target(state, channel_arg).await?;
            let Target::Channel(channel) = place else {
                return Err("`channel` must be a channel with a repository, as `#name`.".into());
            };
            let path = crate::user_files::clean_path(raw_path).map_err(failed)?;
            if action == "pin" {
                crate::user_files::pin_for(state, asker, channel.id, &path).await.map_err(failed)?
            } else {
                crate::user_files::unpin_for(state, asker, channel.id, &path).await.map_err(failed)?
            }
        }
        other => return Err(format!("Unknown `action` `{other}`: use `list`, `pin`, or `unpin`.")),
    };
    let show = |files: &[polybius_protocol::UserFile]| -> Vec<Value> {
        files
            .iter()
            .map(|f| {
                json!({
                    "channel": format!("#{}", f.channel_name),
                    "path": f.path,
                    "at": time(f.at, false),
                })
            })
            .collect()
    };
    Ok(json!({
        "action": action,
        "for": format!("@{}", asker.username),
        "pinned": show(&listed.pinned),
        "recent": show(&listed.recent),
    }))
}
