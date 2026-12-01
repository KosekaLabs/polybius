//! `transcribe`: speech written down by the server's model, for an agent, in the language spoken (the model finds it
//! itself), saying which model heard it.
//!
//! - **A voice message's recordings**, heard again (one transcribed before by another model, or cut short), so that the
//!   agent reads what was said rather than ask its sender to say it again. What the message keeps is not changed: its
//!   sender corrects their own transcript.
//! - **Any audio or video file** (MP3, M4A, MP4, MOV, MKV, WebM, Ogg, WAV, AIFF, FLAC…): a message's attachment, or a
//!   file in the agent's own folders, an hour at most at a time (`from`, `to` for the rest), in parts of a few minutes
//!   (each ending at a whole sentence), so that voice messages are heard between two. Polybius keeps nothing of it:
//!   the text is the agent's, to write wherever its work needs it.
//!
//! Both come as timed blocks (`transcribe::blocks`): speech and pauses with their times, a line each, the quiet at
//! the start and end of what was heard included.

use std::path::{Path, PathBuf};

use polybius_protocol::AttachmentKind;
use serde_json::{Value, json};

use super::{Caller, id_in, lookups};
use crate::AppState;

/// The most of a file transcribed in one call, in seconds.
const AT_ONCE: f64 = 60.0 * 60.0;
/// How long each part asked of the model is, in seconds.
const PART: f64 = 5.0 * 60.0;
/// The largest file of the agent's own folders it transcribes (copied for the model meanwhile).
const LARGEST: usize = 2 * 1024 * 1024 * 1024;

/// `transcribe`: a message's voice recordings, or an audio or video file (a message's, or of the agent's own folders),
/// transcribed by the server's model.
pub(super) async fn transcribe(state: &AppState, caller: &Caller, arguments: &Value) -> Result<Value, String> {
    let path = arguments["path"].as_str().map(str::trim).filter(|p| !p.is_empty());
    let file = arguments["file"].as_str().map(str::trim).filter(|f| !f.is_empty());
    let id = id_in(arguments, "message")?;
    let (from, to) = (seconds_in(arguments, "from")?.unwrap_or(0.0), seconds_in(arguments, "to")?);
    if to.is_some_and(|to| to <= from) {
        return Err("`to` comes after `from`.".into());
    }
    match (id, path) {
        (Some(_), Some(_)) => {
            Err("Give either a message (`message`, and `file`) or a file of yours (`path`), not both.".into())
        }
        (None, None) => {
            Err("Give the message's id, as `message` (and `file` for one of its files), or a file of yours, as `path`.".into())
        }
        (Some(id), None) => {
            let (message, _, said) = lookups::message_for(state, caller, id).await?;
            match file {
                None => voices(state, id, &message, &said).await,
                Some(name) => {
                    let Some(attachment) = message.attachments.iter().find(|a| a.name == name) else {
                        let names: Vec<&str> = message.attachments.iter().map(|a| a.name.as_str()).collect();
                        return Err(if names.is_empty() {
                            format!("Message {id} holds no file.")
                        } else {
                            format!("Message {id} holds no file called {name}: it holds {}.", names.join(", "))
                        });
                    };
                    usable(state).await?;
                    let path = crate::files::file_path(&state.layout.files(), attachment.id);
                    let mut answer = heard_in(state, &path, from, to).await?;
                    answer["message"] = json!(id);
                    answer["in"] = json!(said);
                    answer["file"] = json!(attachment.name);
                    Ok(answer)
                }
            }
        }
        (None, Some(given)) => {
            usable(state).await?;
            let folders = caller.folders.clone();
            let owned = given.to_owned();
            let copy = tokio::task::spawn_blocking(move || copied(&folders, &owned))
                .await
                .map_err(|e| format!("The file could not be read ({e})."))??;
            let heard = heard_in(state, copy.path(), from, to).await;
            drop(copy);
            let mut answer = heard?;
            answer["path"] = json!(given);
            Ok(answer)
        }
    }
}

/// A message's voice recordings, transcribed again, one after another.
#[allow(clippy::cast_precision_loss)]
async fn voices(
    state: &AppState,
    id: polybius_protocol::Id,
    message: &polybius_protocol::Message,
    said: &str,
) -> Result<Value, String> {
    let voices: Vec<_> = message.attachments.iter().filter(|a| a.kind == AttachmentKind::Voice).collect();
    if voices.is_empty() {
        let files: Vec<&str> = message.attachments.iter().map(|a| a.name.as_str()).collect();
        return Err(if files.is_empty() {
            format!("Message {id} holds no voice message.")
        } else {
            format!("Message {id} holds no voice message: name one of its files as `file` ({}).", files.join(", "))
        });
    }
    usable(state).await?;
    let mut heard = Vec::new();
    for voice in voices {
        let path = crate::files::file_path(&state.layout.files(), voice.id);
        let again = crate::transcribe::transcript(state, &path, crate::transcribe::deadline()).await?;
        heard.push(json!({
            "name": voice.name,
            "length": length(voice.duration_ms.map(|ms| ms as f64 / 1000.0)),
            "kept": voice.transcript.as_deref().unwrap_or_default(),
            "heard": crate::transcribe::written(&again),
        }));
        if let Some(warning) = crate::transcribe::too_short(&again)
            && let Some(last) = heard.last_mut()
        {
            last["warning"] = json!(warning);
        }
    }
    Ok(json!({
        "message": id,
        "in": said,
        "model": crate::transcribe::MODEL,
        "voice": heard,
        "note": "`kept` is the transcript the message shows, `heard` this one. The message is not changed: its sender \
            corrects their own transcript.",
    }))
}

/// Whether the server's model may transcribe now: on, and Polybius's own.
async fn usable(state: &AppState) -> Result<(), String> {
    if crate::transcribe::by_command() {
        return Err("This server transcribes by a command of its own: Polybius cannot run it again.".into());
    }
    if !crate::transcribe::on(state).await {
        return Err("Transcription is off on this server (Server → Settings → Transcription).".into());
    }
    Ok(())
}

/// The file at `path` (audio, or a video's sound) from `from` seconds to `to` (its end if none, an hour at most),
/// transcribed a part at a time, each ending at a whole sentence (the next starts there): its blocks of speech and
/// pauses with their times, the file's length, and where to go on from if there is more.
#[allow(clippy::cast_precision_loss)]
async fn heard_in(state: &AppState, path: &Path, from: f64, to: Option<f64>) -> Result<Value, String> {
    let measured = path.to_owned();
    let total = tokio::task::spawn_blocking(move || crate::transcribe::measure(&measured))
        .await
        .map_err(|e| format!("The file could not be read ({e})."))?
        .map_err(|e| format!("{e}: it holds no sound Polybius reads (audio, or a video's sound)."))?;
    let total = total as f64 / 1000.0;
    if from >= total {
        return Err(format!("It lasts {}: `from` is past its end.", length(Some(total))));
    }
    let end = to.unwrap_or(total).min(total).min(from + AT_ONCE);
    // (The whole stretch asked for, its quiet at either end shown as pauses.)
    let mut heard = crate::transcribe::Heard { from, to: end, ..crate::transcribe::Heard::default() };
    let mut at = from;
    while at < end {
        let until = (at + PART).min(end);
        let mut part = crate::transcribe::transcript_of_part(state, path, at, Some(until)).await?;
        // (A part before the last ends after its last whole sentence: what follows is heard again with the next.)
        let (kept, next) =
            if until < end { crate::transcribe::cut_at_sentence(&part.words, until) } else { (part.words.len(), until) };
        // (The speech of the stretch kept: as much of the part's as it is of the part.)
        heard.speech += part.speech * ((next - at) / (until - at)).clamp(0.0, 1.0);
        part.words.truncate(kept);
        heard.words.append(&mut part.words);
        at = if next > at { next } else { until };
    }
    let mut answer = json!({
        "model": crate::transcribe::MODEL,
        "length": length(Some(total)),
        "from": length(Some(from)),
        "to": length(Some(end)),
        "transcript": crate::transcribe::lines(&heard),
        "note": "Polybius keeps none of this: write it wherever the work needs it. Each line is a block, its times \
            first: what was said, or `…` for a pause (no one spoke for two seconds or more, the stretch's start and \
            end included).",
    });
    if let Some(warning) = crate::transcribe::too_short(&heard) {
        answer["warning"] = json!(warning);
    }
    if end < to.unwrap_or(total).min(total) {
        answer["next"] = json!(format!("There is more: ask again with `from` \"{}\".", length(Some(end))));
    }
    Ok(answer)
}

/// A copy of a file of the agent's own folders or of a channel's data folder, read only ones too (see
/// `drafting::Folders::open_to_read`), for the model to read while it transcribes it: removed when dropped.
fn copied(folders: &super::drafting::Folders, given: &str) -> Result<TempCopy, String> {
    use std::io::Write;
    let (mut file, _) = folders.open_to_read(given, LARGEST)?;
    let path = std::env::temp_dir().join(format!(
        "polybius-transcribe-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or_default()
    ));
    let copy = TempCopy(path);
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(copy.path())
        .map_err(|e| format!("The file could not be copied for the model ({e})."))?;
    std::io::copy(&mut file, &mut out).map_err(|e| format!("The file could not be copied for the model ({e})."))?;
    out.flush().map_err(|e| format!("The file could not be copied for the model ({e})."))?;
    Ok(copy)
}

/// A file removed when dropped.
struct TempCopy(PathBuf);

impl TempCopy {
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempCopy {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// A moment in the arguments, as seconds (`90`) or as a clock reads it (`1:30`, `1:02:30`).
fn seconds_in(arguments: &Value, key: &str) -> Result<Option<f64>, String> {
    let bad = || format!("`{key}` is a moment in the file: seconds (`90`), or `m:ss` (`1:30`), or `h:mm:ss`.");
    match &arguments[key] {
        Value::Null => Ok(None),
        Value::Number(n) => n.as_f64().filter(|s| *s >= 0.0).map(Some).ok_or_else(bad),
        Value::String(text) => {
            let mut seconds = 0.0;
            for part in text.trim().split(':') {
                let n: f64 = part.trim().parse().map_err(|_| bad())?;
                if n < 0.0 {
                    return Err(bad());
                }
                seconds = seconds * 60.0 + n;
            }
            Ok(Some(seconds))
        }
        _ => Err(bad()),
    }
}

/// A length or a moment as `read` shows it (`0:08`, `1:02:30`).
fn length(seconds: Option<f64>) -> String {
    crate::transcribe::clock(seconds.unwrap_or(0.0))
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
        assert!(again(json!({ "message": 1, "path": "x.mp3" })).await.unwrap_err().contains("not both"));
        assert!(again(json!({ "message": 1, "from": "a:b" })).await.unwrap_err().contains("`from`"));
        assert!(again(json!({ "message": 1, "from": 60, "to": "0:30" })).await.unwrap_err().contains("after `from`"));
        assert!(again(json!({ "message": 1, "file": "talk.mp4" })).await.unwrap_err().contains("holds no file"));
        assert!(again(json!({ "path": "../../etc/passwd" })).await.is_err());
        assert!(again(json!({ "message": 99 })).await.unwrap_err().contains("no message 99"));
        // Never where the agent may not look (a conversation between two others).
        assert!(again(json!({ "message": 3 })).await.is_err());
        assert!(again(json!({ "message": 1 })).await.unwrap_err().contains("holds no voice message"));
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
        crate::db::set_setting(&state.accounts, "transcription", Some("off")).await.unwrap();
        let off = again(json!({ "message": 1 })).await.unwrap_err();
        assert!(off.contains("Transcription is off"), "{off}");
        let off = again(json!({ "message": 1, "file": "voice.webm" })).await.unwrap_err();
        assert!(off.contains("Transcription is off"), "{off}");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn moments_are_read_as_seconds_or_as_a_clock() {
        let read = |value: Value| seconds_in(&json!({ "at": value }), "at");
        assert_eq!(read(json!(90)).unwrap(), Some(90.0));
        assert_eq!(read(json!("1:30")).unwrap(), Some(90.0));
        assert_eq!(read(json!("1:02:30")).unwrap(), Some(3750.0));
        assert_eq!(read(Value::Null).unwrap(), None);
        assert!(read(json!("soon")).is_err() && read(json!(-1)).is_err() && read(json!(true)).is_err());
        assert_eq!(length(Some(8.4)), "0:08");
        assert_eq!(length(Some(3750.0)), "1:02:30");
    }
}
