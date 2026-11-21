//! `transcribe`: a message's voice recordings transcribed again by the server's model, in a language the agent names
//! if it does (`fr`), else in the one the model hears, saying which, and which model heard them. A recording taken for another language than its
//! own is translated or cut short rather than written down ("for voice transcription." for eight seconds of French):
//! with this, the agent reads what was said, rather than ask its sender to say it again. What the message keeps is
//! not changed: its sender corrects their own transcript.

use polybius_protocol::AttachmentKind;
use serde_json::{Value, json};

use super::{Caller, id_in, lookups};
use crate::AppState;

/// `transcribe`: the voice recordings of a message the agent may look into for whom it works (see
/// `lookups::place_for`), transcribed again, one after another.
pub(super) async fn transcribe(state: &AppState, caller: &Caller, arguments: &Value) -> Result<Value, String> {
    let id = id_in(arguments, "message")?.ok_or("Give the message's id, as `message`.")?;
    let language = match &arguments["language"] {
        Value::Null => None,
        Value::String(code) if !code.trim().is_empty() => Some(code.trim().to_ascii_lowercase()),
        _ => return Err("`language` is a language's code, as Whisper names it (`en`, `fr`, `nl`…).".into()),
    };
    let (message, _, said) = lookups::message_for(state, caller, id).await?;
    let voices: Vec<_> = message.attachments.iter().filter(|a| a.kind == AttachmentKind::Voice).collect();
    if voices.is_empty() {
        return Err(format!("Message {id} holds no voice message."));
    }
    if crate::transcribe::by_command() {
        return Err("This server transcribes by a command of its own: Polybius cannot run it again.".into());
    }
    if !crate::transcribe::on(state).await {
        return Err("Transcription is off on this server (Settings → Transcription).".into());
    }
    // (The model the admins chose, which hears them: Settings → Transcription.)
    let model = format!("Whisper {}", crate::transcribe::chosen(state).await.name());
    let mut heard = Vec::new();
    for voice in voices {
        let path = crate::files::file_path(&state.layout.files(), voice.id);
        let again = crate::transcribe::transcript_in(state, &path, language.as_deref()).await?;
        heard.push(json!({
            "name": voice.name,
            "length": length(voice.duration_ms),
            "kept": voice.transcript.as_deref().unwrap_or_default(),
            "heard": again.text,
            "language": again.language,
        }));
    }
    Ok(json!({
        "message": id,
        "in": said,
        "model": model,
        "voice": heard,
        "note": "`kept` is the transcript the message shows, `heard` this one, in `language`. The message is not \
            changed: its sender corrects their own transcript.",
    }))
}

/// A recording's length as `read` shows it (`0:08`).
fn length(ms: Option<i64>) -> String {
    let seconds = ms.unwrap_or(0).max(0).div_euclid(1000);
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_tools::{
        Calls, call,
        tests::{caller, workspace},
    };

    #[tokio::test]
    async fn only_a_voice_message_is_transcribed_again() {
        let (state, data, users) = workspace("transcribe-again").await;
        let calls = Calls::default();
        let bo = caller(&users, 1);
        let again = async |arguments: Value| call(&state, &bo, &calls, "transcribe", &arguments).await;
        assert!(again(json!({})).await.unwrap_err().contains("`message`"));
        assert!(again(json!({ "message": 99 })).await.unwrap_err().contains("no message 99"));
        // Never where the agent may not look (a conversation between two others).
        assert!(again(json!({ "message": 3 })).await.is_err());
        assert!(again(json!({ "message": 1 })).await.unwrap_err().contains("holds no voice message"));
        assert!(again(json!({ "message": 1, "language": 4 })).await.unwrap_err().contains("language's code"));
        state
            .db
            .conn()
            .await
            .execute(
                "INSERT INTO attachments (message_id, uploader_id, name, mime, size, kind, duration_ms, transcript, created_at)
                 VALUES (1, 2, 'voice.webm', 'audio/webm', 10, 'voice', 8000, 'for voice transcription.', 0)",
                (),
            )
            .await
            .unwrap();
        // With transcription off, it says so.
        crate::db::set_setting(&state.accounts, "transcription_model", Some("off")).await.unwrap();
        let off = again(json!({ "message": 1, "language": "fr" })).await.unwrap_err();
        assert!(off.contains("Transcription is off"), "{off}");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
