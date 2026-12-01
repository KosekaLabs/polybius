//! The admins' hints (Settings → Transcription): words or phrases to expect, installation-wide (names, product names,
//! jargon, numbers spoken a certain way), one a line. The model takes no prompt: they are weighed while it decodes
//! (`boost`), for every transcript it makes: voice messages, files and the agents' `transcribe` alike (not what a
//! server's command prints, `POLYBIUS_TRANSCRIBE`, which hears by itself).

use unicode_normalization::UnicodeNormalization;

use crate::{
    AppState,
    db::{set_setting, setting},
};

/// The installation's setting that keeps them (JSON).
pub(super) const SETTING: &str = "transcription_hints";

/// A hint as it is kept: `polybius_protocol::clean_hint`, its accents composed (NFC) as the model's pieces are.
pub fn cleaned(hint: &str) -> String {
    polybius_protocol::clean_hint(hint).nfc().collect()
}

/// The hints the admins keep.
pub async fn kept(state: &AppState) -> Vec<String> {
    let text = setting(&state.accounts, SETTING).await.ok().flatten().unwrap_or_default();
    serde_json::from_str(&text).unwrap_or_default()
}

/// Keeps the hints (none: the setting goes).
pub async fn keep(state: &AppState, hints: &[String]) -> crate::error::ApiResult<()> {
    let text = serde_json::to_string(hints).unwrap_or_default();
    set_setting(&state.accounts, SETTING, (!hints.is_empty()).then_some(text.as_str())).await
}
