//! Transcribing voice messages. The transcript runs on our own machine, so no recording leaves it. For now the server
//! hands the recording to a command named by `POLYBIUS_TRANSCRIBE` (it receives the file's path as its last argument
//! and prints the transcript), which lets any local speech-to-text tool plug in; the Blueprint's plan is Whisper run in
//! Rust on the GPU, built into the server. Without the variable, voice messages arrive without a transcript, and their
//! senders can write one.

use polybius_protocol::Id;

use crate::{AppState, files::file_path};

/// Transcribes the voice message `id` in the background, if a transcription command is configured.
pub fn transcribe_later(state: AppState, id: Id) {
    let Ok(command) = std::env::var("POLYBIUS_TRANSCRIBE") else {
        return;
    };
    tokio::spawn(async move {
        let path = file_path(&state.files, id);
        let mut words = command.split_whitespace();
        let Some(program) = words.next() else {
            return;
        };
        let output = tokio::process::Command::new(program).args(words).arg(&path).output().await;
        // A failed or empty transcription is recorded as an empty transcript, so nothing (the agent) waits for it, and
        // the sender can still write one.
        let transcript = match output {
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
        };
        if let Err(e) = crate::files::set_transcript(&state, id, &transcript).await {
            tracing::error!("Could not save the transcript of {id}: {e}");
        }
    });
}
