//! Voice messages: their transcripts, and where each person stopped in each.
//!
//! The transcript runs on our own machine, so no recording leaves it: Parakeet Redux, run by Polybius's own code on
//! the server's processor (`transcribe`), while an admin keeps transcription on; or, when the server names one
//! (`POLYBIUS_TRANSCRIBE`), a command that receives the file's path as its last argument and prints the transcript, so
//! any local speech-to-text tool can plug in. With transcription off, voice messages arrive without a transcript, and their senders can write one.
//!
//! Where someone stopped listening is kept for them alone, by voice message (`voice_positions`, migration 29), so a
//! message starts there again for them after a reload or on another device; one played to its end starts over.

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use polybius_protocol::{AttachmentKind, Id, Kind, Named, VoicePosition};

use crate::{
    AppState,
    auth::CurrentUser,
    db::{Db, RowIds, now},
    error::{ApiError, ApiResult},
    files::file_path,
    transcribe::Heard,
};

/// The farthest a position goes (a day): a voice message is never longer.
const LONGEST_MS: i64 = 24 * 60 * 60 * 1000;

/// What was heard of the voice message `id` while it was recorded live, unless that went amiss (or there was none): it
/// is transcribed whole then, never left with no transcript.
fn kept_live(id: Id, heard_live: Option<Result<Heard, String>>) -> Option<Heard> {
    match heard_live? {
        Ok(heard) => Some(heard),
        Err(problem) => {
            tracing::warn!("The live transcription of {id} failed ({problem}): it is transcribed whole");
            None
        }
    }
}

/// Transcribes the voice message `id` in the background: by the server's command if it names one, else by the model
/// (`transcribe`, waiting for it if need be), unless transcription is off. `live`: its uploader and the key of its
/// recording, sent live as it was made, whose parts were transcribed then (only what is left after them is transcribed
/// now).
pub fn transcribe_later(state: AppState, id: Id, live: Option<(Id, String)>) {
    tokio::spawn(async move {
        let path = file_path(&state.layout.files(), id);
        // (One wait for the model in all: what is left of it after the live recording's rest, for the whole.)
        let until = crate::transcribe::deadline();
        let heard_live = match &live {
            Some((owner, key)) if !crate::transcribe::by_command() => {
                crate::transcribe::live::finish(&state, *owner, key, &path, until).await
            }
            _ => None,
        };
        // (What the model heard, if it did: for the warning of a text far too short.)
        let mut heard = None;
        let transcript = if let Some(live) = kept_live(id, heard_live) {
            crate::transcribe::written(heard.insert(live))
        } else if crate::transcribe::by_command() {
            // (The admins' corrections, on what the command printed too.)
            crate::transcribe::corrected_text(&state, &by_command(id, &path).await).await
        } else if crate::transcribe::on(&state).await {
            match crate::transcribe::transcript(&state, &path, until).await {
                Ok(whole) => crate::transcribe::written(heard.insert(whole)),
                Err(problem) => {
                    tracing::warn!("The transcription of {id} failed: {problem}");
                    String::new()
                }
            }
        } else {
            return;
        };
        // A failed or empty transcription is recorded as an empty transcript, so nothing (the agent) waits for it, and
        // the sender can still write one.
        let text = if transcript.trim().is_empty() {
            format!("File {id}: no transcript (the transcription failed, or heard nothing).")
        } else {
            let said = format!("File {id} transcribed ({} characters).", transcript.chars().count());
            match heard.as_ref().and_then(crate::transcribe::too_short) {
                Some(warning) => format!("{said} {warning}"),
                None => said,
            }
        };
        crate::logbook::write_workspace(&state, crate::logbook::Entry::new(crate::logbook::kind::VOICE, "Polybius", text)).await;
        if let Err(e) = crate::files::set_transcript(&state, id, &transcript).await {
            tracing::error!("Could not save the transcript of {id}: {e}");
        }
    });
}

/// How long the recording at `path` lasts, in milliseconds, measured from its sound (none if it cannot be read).
pub async fn measured(path: &std::path::Path) -> Option<i64> {
    let path = path.to_owned();
    match tokio::task::spawn_blocking(move || crate::transcribe::measure(&path)).await {
        Ok(Ok(ms)) if ms > 0 => Some(ms),
        Ok(Ok(_)) => None,
        Ok(Err(problem)) => {
            tracing::warn!("A voice message could not be measured: {problem}");
            None
        }
        Err(_) => None,
    }
}

/// Measures, in the background, the voice messages whose length was never measured from their sound (those from
/// before it was, which kept what the recording browser counted), one after another: each length that was wrong is
/// corrected, and its message shown again to those who see it. Each is measured once, readable or not.
pub fn measure_all(state: &AppState) {
    let state = state.clone();
    tokio::spawn(async move {
        if let Err(e) = measure_unmeasured(&state).await {
            tracing::error!("Could not measure the voice messages: {e}");
        }
    });
}

async fn measure_unmeasured(state: &AppState) -> ApiResult<()> {
    let unmeasured: Vec<(Id, Option<i64>)> = {
        let conn = state.db.conn().await;
        let mut rows = conn
            .query("SELECT id, duration_ms FROM attachments WHERE kind = 'voice' AND length_measured = 0 ORDER BY created_at", ())
            .await?;
        let mut list = Vec::new();
        while let Some(row) = rows.next().await? {
            list.push((row.id(0)?, row.get(1)?));
        }
        list
    };
    let mut corrected = 0;
    for (id, kept) in unmeasured {
        let measured = measured(&file_path(&state.layout.files(), id)).await;
        let changed = measured.is_some_and(|ms| kept.is_none_or(|kept| (kept - ms).abs() >= 100));
        state
            .db
            .conn()
            .await
            .execute(
                "UPDATE attachments SET duration_ms = COALESCE(?1, duration_ms), length_measured = 1 WHERE id = ?2",
                (measured, id),
            )
            .await?;
        if changed {
            corrected += 1;
            show_again(state, id).await?;
        }
    }
    if corrected > 0 {
        tracing::info!("Corrected the length of {corrected} voice messages, measured from their sound.");
    }
    // Files never looked at (from before sound and video files were played): told what they are, and an audio file's
    // length measured.
    let unread: Vec<(Id, String)> = {
        let conn = state.db.conn().await;
        let mut rows =
            conn.query("SELECT id, name FROM attachments WHERE kind = 'file' AND length_measured = 0 ORDER BY created_at", ()).await?;
        let mut list = Vec::new();
        while let Some(row) = rows.next().await? {
            list.push((row.id(0)?, row.get(1)?));
        }
        list
    };
    let mut told = 0;
    for (id, name) in unread {
        let path = file_path(&state.layout.files(), id);
        let (mime, duration_ms) = crate::files::file_type_of(&path, &crate::files::head_of(&path).await, &name).await;
        let media = mime != "application/octet-stream";
        state
            .db
            .conn()
            .await
            .execute(
                "UPDATE attachments SET mime = CASE WHEN ?1 THEN ?2 ELSE mime END, duration_ms = ?3, length_measured = 1
                 WHERE id = ?4",
                (i64::from(media), mime.as_str(), duration_ms, id),
            )
            .await?;
        if media {
            told += 1;
            show_again(state, id).await?;
        }
    }
    if told > 0 {
        tracing::info!("Told {told} files they are sound or video, to be played.");
    }
    Ok(())
}

/// Shows the message the attachment `id` was sent with again to those who see it (none if it was not sent).
async fn show_again(state: &AppState, id: Id) -> ApiResult<()> {
    if let Some((_, _, Some(message_id))) = crate::files::attachment_by_id(&state.db, id).await?
        && let Some(message) = crate::chat::message_by_id(&state.db, message_id).await?
        && let Some(channel) = crate::chat::channel_by_id(&state.db, message.channel_id).await?
    {
        state.live.send(crate::chat::audience(&channel), polybius_protocol::Event::MessageEdited(message));
    }
    Ok(())
}

/// The transcript the server's command (`POLYBIUS_TRANSCRIBE`) prints for the recording at `path` (empty if it fails).
async fn by_command(id: Id, path: &std::path::Path) -> String {
    let command = std::env::var("POLYBIUS_TRANSCRIBE").unwrap_or_default();
    let mut words = command.split_whitespace();
    let Some(program) = words.next() else {
        return String::new();
    };
    match tokio::process::Command::new(program).args(words).arg(path).output().await {
        Ok(output) if output.status.success() => String::from_utf8_lossy(&output.stdout).trim().to_owned(),
        Ok(output) => {
            tracing::warn!(
                "The transcription of {id} failed: {}",
                String::from_utf8_lossy(&output.stderr).lines().last().unwrap_or_default()
            );
            String::new()
        }
        Err(e) => {
            tracing::warn!("Could not run the transcription command {program}: {e}");
            String::new()
        }
    }
}

/// Keeps where `user_id` stopped in the voice message `attachment_id` (0, or less: from the start, which forgets it).
async fn keep_position(db: &Db, user_id: Id, attachment_id: Id, position_ms: i64) -> ApiResult<()> {
    let conn = db.conn().await;
    if position_ms <= 0 {
        conn.execute("DELETE FROM voice_positions WHERE user_id = ?1 AND attachment_id = ?2", (user_id, attachment_id)).await?;
    } else {
        conn.execute(
            "INSERT OR REPLACE INTO voice_positions (user_id, attachment_id, position_ms, updated_at) VALUES (?1, ?2, ?3, ?4)",
            (user_id, attachment_id, position_ms.min(LONGEST_MS), now()),
        )
        .await?;
    }
    Ok(())
}

/// `PUT /api/attachments/{id}/position`: where the person stopped in a voice message they may hear (0: from the start).
pub async fn set_position(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<Named>,
    Json(form): Json<VoicePosition>,
) -> ApiResult<StatusCode> {
    let id = id.id(Kind::Attachment);
    let not_found = || ApiError::NotFound("This voice message does not exist.".into());
    let (attachment, _, message) = crate::files::attachment_by_id(&state.db, id).await?.ok_or_else(not_found)?;
    crate::chat::accessible_message(&state.db, message.ok_or_else(not_found)?, &me).await?;
    if attachment.kind != AttachmentKind::Voice {
        return Err(ApiError::BadRequest("Only a voice message keeps where you stopped.".into()));
    }
    keep_position(&state.db, me.id, id, form.position_ms).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Where `user_id` stopped in the voice messages of a conversation (its threads too), those not at their start.
async fn positions_in(db: &Db, user_id: Id, channel_id: Id) -> ApiResult<Vec<VoicePosition>> {
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            "SELECT p.attachment_id, p.position_ms FROM voice_positions p
             JOIN attachments a ON a.id = p.attachment_id
             JOIN messages m ON m.id = a.message_id
             WHERE p.user_id = ?1 AND m.channel_id = ?2 ORDER BY a.created_at",
            (user_id, channel_id),
        )
        .await?;
    let mut positions = Vec::new();
    while let Some(row) = rows.next().await? {
        positions.push(VoicePosition { attachment_id: row.id_if_any(0)?, position_ms: row.get(1)? });
    }
    Ok(positions)
}

/// `GET /api/channels/{id}/voice-positions`: where the person stopped in the conversation's voice messages.
pub async fn positions(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<polybius_protocol::Named>,
) -> ApiResult<Json<Vec<VoicePosition>>> {
    let id = id.id(polybius_protocol::Kind::Channel);
    crate::chat::accessible_channel(&state.db, id, &me).await?;
    Ok(Json(positions_in(&state.db, me.id, id).await?))
}

#[cfg(test)]
mod tests {
    use polybius_protocol::User;

    use super::*;
    use crate::db::RowIds;
    use crate::ids::{c, f, m, u};

    // A regression (2026-11-22): a live transcription that went amiss left the voice message with no transcript.
    #[test]
    fn a_live_transcription_amiss_is_transcribed_whole() {
        let words = vec![crate::transcribe::Word { from: 0.0, to: 1.0, text: "Hi.".into() }];
        let heard = Heard { words, speech: 1.0, from: 0.0, to: 1.2 };
        assert_eq!(kept_live(f(1), Some(Ok(heard.clone()))), Some(heard));
        assert_eq!(kept_live(f(1), Some(Err("nothing heard".into()))), None);
        assert_eq!(kept_live(f(1), None), None);
    }

    #[tokio::test]
    async fn a_voice_message_is_transcribed_as_ever_after_an_agent_s_call_is_given_up() {
        let (state, data, _) = workspace("given-up").await;
        let heard = r#"{"words":[{"from":0.0,"to":1.0,"text":"Heard"},{"from":1.0,"to":1.5,"text":"again."}],"speech":1.5}"#;
        let _stand_in = crate::transcribe::StandIn::run(&state, heard, 30, "*slow*").await;
        let worker = crate::transcribe::StandIn::pid().unwrap();
        // An agent's call to the model, given up while the model is at it: its work stops.
        let file = std::sync::Arc::new(std::fs::File::open("/dev/null").unwrap());
        let cut = tokio::time::timeout(std::time::Duration::from_millis(500), async {
            let held = crate::transcribe::hold(&state, crate::transcribe::deadline()).await?;
            crate::transcribe::heard_of_part(held, &file, "slow.mp3", 0.0, Some(60.0), &[], false, Default::default()).await
        })
        .await;
        assert!(cut.is_err());
        assert!(crate::transcribe::StandIn::ended(worker).await);
        // Ada's voice message (attachment 1) is transcribed in the background as ever, by the model loaded again.
        transcribe_later(state.clone(), f(1), None);
        let mut kept = None;
        // (Ten seconds at most, for a loaded machine.)
        for _ in 0..200 {
            let (attachment, _, _) = crate::files::attachment_by_id(&state.db, f(1)).await.unwrap().unwrap();
            kept = attachment.transcript.filter(|t| !t.is_empty());
            if kept.is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(kept.as_deref(), Some("Heard again."));
        drop(state);
        let _ = std::fs::remove_dir_all(data);
    }

    /// A workspace of its own: Ada (the admin), Bo and Cy; #general (Ada, Bo) with Ada's voice message (attachment 1),
    /// Bo's file (2) and a voice message in a thread (4); #design (Cy alone) with Cy's voice message (3).
    async fn workspace(name: &str) -> (AppState, std::path::PathBuf, Vec<User>) {
        let data = std::env::temp_dir().join(format!("polybius-voice-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let state = crate::open_workspace(crate::layout::Layout::within(&data)).await.unwrap();
        state
            .db
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO users (id, username, display_name, role, is_agent, created_at)
                 VALUES ('{u1}', 'ada', 'Ada', 'head', 0, 1), ('{u2}', 'bo', 'Bo', 'member', 0, 2),
                        ('{u3}', 'cy', 'Cy', 'member', 0, 3);
                 INSERT INTO grants (user_id, power, granted_at) SELECT id, 'admin', 0 FROM users WHERE role = 'head';
                 INSERT INTO channels (id, kind, name, created_by, created_at)
                 VALUES ('{c1}', 'channel', 'general', '{u1}', 0), ('{c2}', 'channel', 'design', '{u3}', 0);
                 INSERT INTO members (channel_id, user_id, joined_at) VALUES ('{c1}', '{u1}', 0), ('{c1}', '{u2}', 0),
                                                                             ('{c2}', '{u3}', 0);
                 INSERT INTO messages (id, channel_id, author_id, thread_root, body, created_at)
                 VALUES ('{m1}', '{c1}', '{u1}', NULL, '', 1), ('{m2}', '{c1}', '{u2}', NULL, 'Here.', 1000),
                        ('{m3}', '{c2}', '{u3}', NULL, '', 500), ('{m4}', '{c1}', '{u2}', '{m1}', '', 2000);
                 INSERT INTO attachments (id, message_id, uploader_id, name, mime, size, kind, duration_ms, created_at)
                 VALUES ('{f1}', '{m1}', '{u1}', 'voice.webm', 'audio/webm', 9, 'voice', 120000, 0),
                        ('{f2}', '{m2}', '{u2}', 'notes.pdf', 'application/pdf', 9, 'file', NULL, 1),
                        ('{f3}', '{m3}', '{u3}', 'voice.webm', 'audio/webm', 9, 'voice', 5000, 2),
                        ('{f4}', '{m4}', '{u2}', 'voice.webm', 'audio/webm', 9, 'voice', 8000, 3);",
                c1 = c(1),
                c2 = c(2),
                m1 = m(1),
                m2 = m(2),
                m3 = m(3),
                m4 = m(4),
                f1 = f(1),
                f2 = f(2),
                f3 = f(3),
                f4 = f(4),
                u1 = u(1),
                u2 = u(2),
                u3 = u(3),
            ))
            .await
            .unwrap();
        crate::accounts::take_in(&state).await.unwrap();
        let users = crate::auth::all_users(&state.db).await.unwrap();
        (state, data, users)
    }

    async fn set(state: &AppState, who: &User, attachment: Id, position_ms: i64) -> ApiResult<StatusCode> {
        let form = VoicePosition { attachment_id: None, position_ms };
        set_position(State(state.clone()), CurrentUser(who.clone()), Path(polybius_protocol::Named::Id(attachment)), Json(form)).await
    }

    async fn listed(state: &AppState, who: &User, channel: Id) -> ApiResult<Vec<(Id, i64)>> {
        let Json(list) = positions(State(state.clone()), CurrentUser(who.clone()), Path(polybius_protocol::Named::Id(channel))).await?;
        Ok(list.into_iter().map(|p| (p.attachment_id.expect("each listed with its voice message"), p.position_ms)).collect())
    }

    #[tokio::test]
    async fn each_person_has_their_own_place_in_each_voice_message() {
        let (state, data, users) = workspace("own").await;
        let (ada, bo) = (&users[0], &users[1]);

        assert_eq!(set(&state, bo, f(1), 62_000).await.unwrap(), StatusCode::NO_CONTENT);
        set(&state, bo, f(4), 3_000).await.unwrap();
        assert_eq!(listed(&state, bo, c(1)).await.unwrap(), [(f(1), 62_000), (f(4), 3_000)]);
        // Ada's are her own.
        assert!(listed(&state, ada, c(1)).await.unwrap().is_empty());
        set(&state, ada, f(1), 1_000).await.unwrap();
        assert_eq!(listed(&state, ada, c(1)).await.unwrap(), [(f(1), 1_000)]);

        // A later place replaces the earlier; back to the start (or before it), it is forgotten.
        set(&state, bo, f(1), 90_000).await.unwrap();
        assert_eq!(listed(&state, bo, c(1)).await.unwrap(), [(f(1), 90_000), (f(4), 3_000)]);
        set(&state, bo, f(1), 0).await.unwrap();
        set(&state, bo, f(4), -5).await.unwrap();
        assert!(listed(&state, bo, c(1)).await.unwrap().is_empty());
        assert_eq!(listed(&state, ada, c(1)).await.unwrap(), [(f(1), 1_000)]);
        let _ = std::fs::remove_dir_all(data);
    }

    #[tokio::test]
    async fn a_transcript_is_corrected_only_by_its_sender_before_it_is_sent() {
        let (state, data, users) = workspace("transcript").await;
        let (ada, bo) = (&users[0], &users[1]);
        // Bo's voice message still in his message box (no message yet): attachment 5.
        state
            .db
            .conn()
            .await
            .execute_batch(
                &format!(
                    "INSERT INTO attachments (id, message_id, uploader_id, name, mime, size, kind, duration_ms, transcript, created_at)
                     VALUES ('{}', NULL, '{u2}', 'voice.webm', 'audio/webm', 9, 'voice', 3000, 'helo there', 4);",
                    f(5),
                    u2 = crate::ids::u(2),
                ),
            )
            .await
            .unwrap();
        let correct = |who: &User, id: Id, text: &str| {
            let form = polybius_protocol::EditTranscript { transcript: text.to_owned() };
            crate::files::edit_transcript(State(state.clone()), CurrentUser(who.clone()), Path(polybius_protocol::Named::Id(id)), Json(form))
        };
        let Json(corrected) = correct(bo, f(5), "  hello there ").await.unwrap();
        assert_eq!(corrected.id, f(5));
        assert_eq!(corrected.transcript.as_deref(), Some("hello there"));
        // Nobody else's, not even a head's.
        assert!(matches!(correct(ada, f(5), "x").await, Err(ApiError::NotFound(_))));
        // Sent, it stays as it was sent: its sender's (Ada's 1), whoever asks.
        assert!(matches!(correct(ada, f(1), "x").await, Err(ApiError::Forbidden(_))));
        assert!(matches!(correct(bo, f(4), "x").await, Err(ApiError::Forbidden(_))));
        // A file has none.
        assert!(matches!(correct(bo, f(2), "x").await, Err(ApiError::BadRequest(_))));
        let _ = std::fs::remove_dir_all(data);
    }

    #[tokio::test]
    async fn only_voice_messages_one_may_hear_keep_a_place() {
        let (state, data, users) = workspace("access").await;
        let (bo, cy) = (&users[1], &users[2]);

        // Not in #general: neither its voice messages nor its list.
        assert!(matches!(set(&state, cy, f(1), 1_000).await, Err(ApiError::NotFound(_))));
        assert!(matches!(listed(&state, cy, c(1)).await, Err(ApiError::NotFound(_))));
        // A file has no place, and an attachment that does not exist neither.
        assert!(matches!(set(&state, bo, f(2), 1_000).await, Err(ApiError::BadRequest(_))));
        assert!(matches!(set(&state, bo, f(99), 1_000).await, Err(ApiError::NotFound(_))));
        // Each conversation lists its own.
        set(&state, cy, f(3), 2_000).await.unwrap();
        assert_eq!(listed(&state, cy, c(2)).await.unwrap(), [(f(3), 2_000)]);
        let _ = std::fs::remove_dir_all(data);
    }

    #[tokio::test]
    async fn a_deleted_message_takes_its_places_with_it() {
        let (state, data, users) = workspace("deleted").await;
        let (ada, bo) = (&users[0], &users[1]);
        set(&state, ada, f(1), 1_000).await.unwrap();
        set(&state, bo, f(1), 2_000).await.unwrap();
        set(&state, bo, f(4), 3_000).await.unwrap();

        let stored = crate::files::take_off_of(&state.db, &[m(1)]).await.unwrap();
        crate::files::remove_stored(&state.layout.files(), &stored).await;
        assert!(listed(&state, ada, c(1)).await.unwrap().is_empty());
        assert_eq!(listed(&state, bo, c(1)).await.unwrap(), [(f(4), 3_000)]);
        let mut rows = state.db.conn().await.query("SELECT COUNT(*) FROM voice_positions", ()).await.unwrap();
        let count: i64 = rows.next().await.unwrap().unwrap().get(0).unwrap();
        assert_eq!(count, 1);
        let _ = std::fs::remove_dir_all(data);
    }

    #[tokio::test]
    async fn the_lengths_kept_before_are_measured_once_from_the_sound() {
        let (state, data, _) = workspace("measured").await;
        // Ada's voice message (kept as 2:00) is 1.5 s of sound, a WAV at 8 kHz; the others' files are not there.
        let samples = 12_000_u32;
        let mut wav = Vec::new();
        for part in [&b"RIFF"[..], &(36 + samples * 2).to_le_bytes(), b"WAVEfmt ", &16_u32.to_le_bytes(), &1_u16.to_le_bytes()]
        {
            wav.extend_from_slice(part);
        }
        for part in [&1_u16.to_le_bytes()[..], &8_000_u32.to_le_bytes(), &16_000_u32.to_le_bytes(), &2_u16.to_le_bytes()] {
            wav.extend_from_slice(part);
        }
        wav.extend_from_slice(&16_u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(samples * 2).to_le_bytes());
        wav.extend((0..samples).flat_map(|i| if i % 2 == 0 { 100_i16 } else { -100 }.to_le_bytes()));
        std::fs::write(file_path(&state.layout.files(), f(1)), wav).unwrap();

        measure_unmeasured(&state).await.unwrap();
        let lengths = || async {
            let conn = state.db.conn().await;
            let mut rows = conn
                .query("SELECT id, duration_ms, length_measured FROM attachments WHERE kind = 'voice' ORDER BY created_at", ())
                .await
                .unwrap();
            let mut all = Vec::new();
            while let Some(row) = rows.next().await.unwrap() {
                all.push((row.id(0).unwrap(), row.get::<Option<i64>>(1).unwrap(), row.get::<i64>(2).unwrap()));
            }
            all
        };
        // Measured, corrected; unreadable, kept as it was; each measured once.
        assert_eq!(lengths().await, [(f(1), Some(1_500), 1), (f(3), Some(5_000), 1), (f(4), Some(8_000), 1)]);
        state.db.conn().await.execute("UPDATE attachments SET duration_ms = 7 WHERE id = ?1", [f(1)]).await.unwrap();
        measure_unmeasured(&state).await.unwrap();
        assert_eq!(lengths().await[0], (f(1), Some(7), 1));
        let _ = std::fs::remove_dir_all(data);
    }
}
