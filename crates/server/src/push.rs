//! Notifications on people's devices, through Web Push: every message of a direct conversation, and in a channel a
//! message that mentions them, reaches the devices of whoever it concerns (`concerned`), unless they have Polybius open
//! in front of them.
//!
//! Each device subscribes with its browser's push service (Google's for Chrome and Android, Mozilla's for Firefox,
//! Apple's for Safari on the Mac, the iPhone and the iPad) and gives the server where to send and the keys to encrypt
//! with (RFC 8291); the server signs each request with its own key pair (VAPID, RFC 8292), made at its first start and
//! kept in the data folder (`push.key`). Only the push services' own addresses are accepted, so no one can make the
//! server send requests elsewhere. No third-party service is involved beyond the browsers' own push services, and they
//! see only encrypted messages.

use std::{path::Path, sync::OnceLock, time::Duration};

use aes_gcm::{
    Aes128Gcm, Nonce,
    aead::{Aead, KeyInit},
};
use axum::{Json, extract::State, http::StatusCode};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hkdf::Hkdf;
use mabe::{Context, Result};
use p256::{
    PublicKey, SecretKey,
    ecdh::diffie_hellman,
    ecdsa::{Signature, SigningKey, VerifyingKey, signature::Signer},
    elliptic_curve::sec1::ToEncodedPoint,
};
use polybius_protocol::{
    Channel, ChannelKind, Id, Message, PushEndpoint, PushKey, PushSubscription, PushTested, User,
    words::{Language, words},
};
use serde_json::json;
use sha2_hkdf::Sha256;

use crate::{
    AppState,
    auth::{CurrentUser, all_users},
    db::now,
    error::{ApiError, ApiResult},
    languages::Spoken,
};

/// How long a push service keeps a notification for a device that is offline: a day.
const TTL_SECONDS: u32 = 24 * 60 * 60;
/// The push services' hosts: exactly these, or any host under these suffixes.
const PUSH_HOSTS: &[&str] = &["fcm.googleapis.com", "updates.push.services.mozilla.com", "web.push.apple.com"];
const PUSH_HOST_SUFFIXES: &[&str] = &[".push.apple.com", ".notify.windows.com", ".push.services.mozilla.com"];

/// The server's key pair, which signs every request to the push services.
pub struct Keys {
    signing: SigningKey,
    /// The public key, uncompressed and in base64url, as browsers want it.
    public: String,
}

/// Loads the server's push key from where the workspace keeps it, or makes it the first time.
pub fn load_or_create(layout: &crate::layout::Layout) -> Result<Keys> {
    let path = layout.push_key();
    let signing = match std::fs::read(&path) {
        Ok(bytes) => SigningKey::from_slice(&bytes).ok().context("The push key in the data folder is damaged.")?,
        Err(_) => {
            let signing = loop {
                if let Ok(key) = SigningKey::from_slice(&random::<32>()?) {
                    break key;
                }
            };
            write_private(&path, &signing.to_bytes()).context("Could not save the push key in the data folder.")?;
            signing
        }
    };
    let public = URL_SAFE_NO_PAD.encode(VerifyingKey::from(&signing).to_encoded_point(false).as_bytes());
    Ok(Keys { signing, public })
}

/// The setting that notes a push key was made for the workspace: people's devices subscribed with it, so it is never
/// made anew without a word.
const MADE: &str = "push_key_made";

/// The push key, as `load_or_create` gives it, but never made anew once one was made (moved or lost, the devices
/// subscribed with it would stop getting notifications without anyone knowing why): then notifications are off until it
/// is put back.
pub async fn load_guarded(accounts: &crate::db::Db, layout: &crate::layout::Layout) -> Result<Keys> {
    let db = accounts;
    let made = crate::db::setting(db, MADE).await.ok().flatten().is_some();
    let path = layout.push_key();
    if made && std::fs::symlink_metadata(&path).is_err() {
        mabe::bail!(
            "the push key is not at {}, though one was made: put it back (from a backup) rather than make a new one",
            path.display()
        );
    }
    let keys = load_or_create(layout)?;
    if !made && let Err(e) = crate::db::set_setting(db, MADE, Some("1")).await {
        tracing::warn!("Could not note that the push key was made: {e:?}");
    }
    Ok(keys)
}

/// Writes a file only its owner may read.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(bytes)
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).ok().context("No randomness from the system.")?;
    Ok(bytes)
}

/// HKDF-SHA-256: `len` bytes from `ikm`, with `salt` and `info`.
fn hkdf(salt: &[u8], ikm: &[u8], info: &[u8], len: usize) -> Option<Vec<u8>> {
    let mut out = vec![0u8; len];
    Hkdf::<Sha256>::new(Some(salt), ikm).expand(info, &mut out).ok()?;
    Some(out)
}

/// Encrypts a message for one device (RFC 8291, `aes128gcm` in one record), with the server's one-off key pair
/// `sender` and a random `salt`: the body of the request to its push service.
fn encrypt(plaintext: &[u8], device_key: &[u8], auth: &[u8], sender: &SecretKey, salt: &[u8; 16]) -> Option<Vec<u8>> {
    let device = PublicKey::from_sec1_bytes(device_key).ok()?;
    let sender_public = sender.public_key().to_encoded_point(false);
    let shared = diffie_hellman(sender.to_nonzero_scalar(), device.as_affine());
    let mut key_info = b"WebPush: info\0".to_vec();
    key_info.extend_from_slice(device_key);
    key_info.extend_from_slice(sender_public.as_bytes());
    let ikm = hkdf(auth, shared.raw_secret_bytes(), &key_info, 32)?;
    let key = hkdf(salt, &ikm, b"Content-Encoding: aes128gcm\0", 16)?;
    let nonce = hkdf(salt, &ikm, b"Content-Encoding: nonce\0", 12)?;
    // The last (and only) record ends with the delimiter 2, and no padding.
    let mut padded = plaintext.to_vec();
    padded.push(2);
    let ciphertext = Aes128Gcm::new_from_slice(&key).ok()?.encrypt(Nonce::from_slice(&nonce), padded.as_slice()).ok()?;
    let mut body = salt.to_vec();
    body.extend_from_slice(&4096u32.to_be_bytes());
    body.push(u8::try_from(sender_public.as_bytes().len()).ok()?);
    body.extend_from_slice(sender_public.as_bytes());
    body.extend_from_slice(&ciphertext);
    Some(body)
}

/// A push service's address, parsed as the request will be made, with its origin (`https://host`), if it is one of
/// the push services': HTTPS, their default port, no user name, and one of their hosts.
fn push_target(endpoint: &str) -> Option<(reqwest::Url, String)> {
    let url = reqwest::Url::parse(endpoint).ok()?;
    if url.scheme() != "https" || url.port().is_some() || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let host = url.host_str()?.to_ascii_lowercase();
    let plain = host.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-');
    let known = PUSH_HOSTS.contains(&host.as_str()) || PUSH_HOST_SUFFIXES.iter().any(|suffix| host.ends_with(suffix));
    (plain && known).then(|| (url, format!("https://{host}")))
}

/// The `Authorization` header for a request to a push service (VAPID, RFC 8292): a token signed with the server's
/// key, valid twelve hours, for that service's origin.
fn authorization(keys: &Keys, audience: &str, subject: &str) -> String {
    let encode = |bytes: &[u8]| URL_SAFE_NO_PAD.encode(bytes);
    let header = encode(br#"{"typ":"JWT","alg":"ES256"}"#);
    let expires = now() / 1000 + 12 * 60 * 60;
    let claims = encode(json!({ "aud": audience, "exp": expires, "sub": subject }).to_string().as_bytes());
    let signed = format!("{header}.{claims}");
    let signature: Signature = keys.signing.sign(signed.as_bytes());
    format!("vapid t={signed}.{}, k={}", encode(&signature.to_bytes()), keys.public)
}

fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| reqwest::Client::builder().timeout(Duration::from_secs(20)).build().unwrap_or_default())
}

/// Sends `payload` to every device of the people in `user_ids`. A device its push service no longer knows is
/// forgotten.
pub async fn send(state: &AppState, user_ids: &[Id], payload: &serde_json::Value) {
    // (Inert, nothing leaves the server: see `serve`.)
    if crate::inert() {
        return;
    }
    send_counted(state, user_ids, payload).await;
}

/// Sends `payload` as `send` does, and says how each device's push service answered.
async fn send_counted(state: &AppState, user_ids: &[Id], payload: &serde_json::Value) -> PushTested {
    let mut tested = PushTested::default();
    let Some(keys) = state.push.as_deref() else { return tested };
    if user_ids.is_empty() {
        return tested;
    }
    let subscriptions = match subscriptions_of(state, user_ids).await {
        Ok(subscriptions) => subscriptions,
        Err(e) => {
            tracing::error!("Could not read the push subscriptions: {e}");
            return tested;
        }
    };
    // (Which workspace it is from, so a tap on it opens that one.)
    let mut payload = payload.clone();
    if let Some(fields) = payload.as_object_mut() {
        fields.insert("workspace".into(), serde_json::Value::String(state.workspace.slug()));
    }
    let plaintext = payload.to_string();
    // The push services want a contact for the server: its address when it has a public one, else a placeholder.
    let subject = if state.public_origin.starts_with("https://") {
        state.public_origin.clone()
    } else {
        "mailto:polybius@localhost".to_owned()
    };
    for subscription in subscriptions {
        let Some((target, origin)) = push_target(&subscription.endpoint) else { continue };
        let (Ok(device_key), Ok(auth)) =
            (URL_SAFE_NO_PAD.decode(&subscription.p256dh), URL_SAFE_NO_PAD.decode(&subscription.auth))
        else {
            continue;
        };
        let (Ok(sender), Ok(salt)) = (one_off_key(), random::<16>()) else { continue };
        let Some(body) = encrypt(plaintext.as_bytes(), &device_key, &auth, &sender, &salt) else { continue };
        let request = client()
            .post(target)
            .header("TTL", TTL_SECONDS.to_string())
            .header("Urgency", "high")
            .header("Content-Encoding", "aes128gcm")
            .header("Content-Type", "application/octet-stream")
            .header("Authorization", authorization(keys, &origin, &subject))
            .body(body);
        match request.send().await {
            Ok(response) if response.status().is_success() => {
                tracing::debug!("Notification handed to {origin}");
                tested.accepted += 1;
            }
            Ok(response) if matches!(response.status().as_u16(), 404 | 410) => {
                tracing::info!("A device's push subscription at {origin} is gone ({}): forgotten", response.status());
                tested.gone += 1;
                let _ = state
                    .accounts
                    .conn()
                    .await
                    .execute("DELETE FROM push_subscriptions WHERE endpoint = ?1", [subscription.endpoint.as_str()])
                    .await;
            }
            Ok(response) => {
                let status = response.status();
                // (Its reason, as Apple's and Mozilla's give it: `{"reason":"BadJwtToken"}`, or a line of text.)
                let said = response.text().await.unwrap_or_default();
                let reason = serde_json::from_str::<serde_json::Value>(&said)
                    .ok()
                    .and_then(|v| ["reason", "message", "error"].iter().find_map(|k| v.get(*k)?.as_str().map(str::to_owned)))
                    .unwrap_or_else(|| said.chars().take(160).collect::<String>().trim().to_owned());
                tracing::warn!("A push service ({origin}) answered {status} for a notification: {reason}");
                let host = origin.trim_start_matches("https://");
                tested.refused.push(format!("{host}: {} {reason}", status.as_u16()).trim().to_owned());
            }
            Err(e) => {
                tracing::warn!("Could not reach a push service ({origin}): {e}");
                tested.unreachable += 1;
            }
        }
    }
    tested
}

/// A key pair for one message (each message is encrypted with a key of its own).
fn one_off_key() -> Result<SecretKey> {
    loop {
        if let Ok(key) = SecretKey::from_slice(&random::<32>()?) {
            return Ok(key);
        }
    }
}

async fn subscriptions_of(state: &AppState, user_ids: &[Id]) -> ApiResult<Vec<PushSubscription>> {
    let placeholders = vec!["?"; user_ids.len()].join(", ");
    let conn = state.accounts.conn().await;
    let mut rows = conn
        .query(
            format!("SELECT endpoint, p256dh, auth FROM push_subscriptions WHERE user_id IN ({placeholders})"),
            turso::params_from_iter(user_ids.to_vec()),
        )
        .await?;
    let mut subscriptions = Vec::new();
    while let Some(row) = rows.next().await? {
        subscriptions.push(PushSubscription { endpoint: row.get(0)?, p256dh: row.get(1)?, auth: row.get(2)? });
    }
    Ok(subscriptions)
}

/// A message's text as a notification shows it, in `language`: on one line, its Markdown marks dropped, each file
/// placed in it by its name, at most 180 characters (a notice of Polybius's in that language).
fn preview(message: &Message, language: &impl Language) -> String {
    let text = message.notice.as_ref().map_or_else(|| message.body.clone(), |notice| notice.render(language));
    let body =
        polybius_protocol::marks::replace(&text, |id| message.attachments.iter().find(|a| a.id == id).map(|a| format!(" {} ", a.name)));
    let parts: Vec<&str> = body.split_whitespace().collect();
    let text: String =
        parts.join(" ").chars().filter(|c| !matches!(c, '*' | '_' | '`' | '#' | '>' | '~' | '\u{FFFC}')).collect();
    let text = text.trim();
    if text.is_empty() {
        return match message.attachments.first().map(|a| a.kind) {
            Some(polybius_protocol::AttachmentKind::Voice) => words("Sent a voice message").render(language),
            Some(polybius_protocol::AttachmentKind::Image) => words("Sent a picture").render(language),
            Some(polybius_protocol::AttachmentKind::File) => words("Sent a file").render(language),
            None => String::new(),
        };
    }
    if text.chars().count() > 180 { format!("{}…", text.chars().take(179).collect::<String>()) } else { text.to_owned() }
}

/// Whom a new message concerns, among the people of its conversation (agents have no devices), its author aside: in a
/// direct conversation, the other person, for every message, outside threads and in any thread; in a channel, those
/// the message mentions (`mentions`), outside threads and in a thread alike, and no one else, whoever began the thread
/// or wrote in it.
fn concerned(users: &[User], channel: &Channel, message: &Message, author: Id) -> Vec<Id> {
    let people = users.iter().filter(|u| !u.is_agent && u.id != author && channel.members.contains(&u.id));
    let concerned = people.filter(|u| match channel.kind {
        ChannelKind::Direct => true,
        ChannelKind::Channel => polybius_protocol::mentions(&message.body, &u.username),
    });
    concerned.map(|u| u.id).collect()
}

/// Tells the devices of whoever a new message concerns (`concerned`). People with Polybius open in front of them see
/// it there already.
pub fn notify(state: &AppState, channel: &Channel, message: &Message, author: &User) {
    if state.push.is_none() {
        return;
    }
    let (state, channel, message, author) = (state.clone(), channel.clone(), message.clone(), author.clone());
    tokio::spawn(async move {
        let Ok(users) = all_users(&state.db).await else { return };
        let present = state.live.present();
        let recipients: Vec<Id> =
            concerned(&users, &channel, &message, author.id).into_iter().filter(|id| !present.contains(id)).collect();
        if recipients.is_empty() {
            return;
        }
        let title = match (channel.kind, message.thread_root) {
            (ChannelKind::Channel, Some(_)) if message.anchor.is_some() => {
                let path = message.anchor.as_ref().map_or("", |a| a.path.as_str());
                let file = path.rsplit('/').next().unwrap_or(path);
                words("{name} commented on {file} in {channel}").with("file", file)
            }
            (ChannelKind::Direct, _) => words("{name}"),
            (ChannelKind::Channel, None) => words("{name} in {channel}"),
            (ChannelKind::Channel, Some(_)) => words("{name} replied in {channel}"),
        };
        let title = title.with("channel", channel.shown_name());
        // A message an agent wrote in its author's name says so: theirs, through the agent.
        let through = match message.via {
            Some(via) => crate::auth::user_by_id(&state.db, via.agent_id).await.ok().flatten(),
            None => None,
        };
        let tag = match message.thread_root {
            Some(root) => format!("t{root}"),
            None => format!("c{}", channel.id),
        };
        // Each in their own language.
        for (language, recipients) in by_language(&state, recipients).await {
            let name = match &through {
                Some(agent) => words("{person} via {agent}")
                    .with("person", &author.display_name)
                    .with("agent", &agent.display_name)
                    .render(&language),
                None => author.display_name.clone(),
            };
            let payload = json!({
                "title": title.clone().with("name", &name).render(&language),
                "body": preview(&message, &language),
                "channel": channel.id,
                "thread": message.thread_root,
                "tag": tag,
            });
            send(&state, &recipients, &payload).await;
        }
    });
}

/// People by the language they read Polybius in.
async fn by_language(state: &AppState, people: Vec<Id>) -> Vec<(Spoken, Vec<Id>)> {
    let mut grouped: Vec<(Spoken, Vec<Id>)> = Vec::new();
    for id in people {
        let language = Spoken::of(&state.accounts, id).await;
        match grouped.iter_mut().find(|(l, _)| *l == language) {
            Some((_, ids)) => ids.push(id),
            None => grouped.push((language, vec![id])),
        }
    }
    grouped
}

/// Tells some people's devices something (a review of their pull request, say), unless Polybius is open in front of
/// them: `payload` makes what each language says.
pub fn tell(state: &AppState, recipients: Vec<Id>, payload: impl Fn(&Spoken) -> serde_json::Value + Send + 'static) {
    tell_with(state, recipients, true, payload);
}

/// Tells some people's devices something that must not go unseen (the day's backup failed), even with Polybius open
/// in front of them.
pub fn alert(state: &AppState, recipients: Vec<Id>, payload: impl Fn(&Spoken) -> serde_json::Value + Send + 'static) {
    tell_with(state, recipients, false, payload);
}

fn tell_with(
    state: &AppState,
    recipients: Vec<Id>,
    unless_present: bool,
    payload: impl Fn(&Spoken) -> serde_json::Value + Send + 'static,
) {
    if state.push.is_none() {
        return;
    }
    let state = state.clone();
    tokio::spawn(async move {
        let present = if unless_present { state.live.present() } else { Default::default() };
        let recipients: Vec<Id> = recipients.into_iter().filter(|id| !present.contains(id)).collect();
        for (language, recipients) in by_language(&state, recipients).await {
            send(&state, &recipients, &payload(&language)).await;
        }
    });
}

/// `GET /api/push`: the server's public key, for a device to subscribe with (none when push is not available).
pub async fn key(State(state): State<AppState>, CurrentUser(_): CurrentUser) -> ApiResult<Json<PushKey>> {
    let keys = state.push.as_deref().ok_or_else(|| ApiError::NotFound("Notifications are not available.".into()))?;
    Ok(Json(PushKey { public_key: keys.public.clone() }))
}

/// `POST /api/push/subscriptions`: a device of the signed-in person asks for notifications. A device belongs to one
/// person at a time: subscribing again from another account moves it.
pub async fn subscribe(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Json(form): Json<PushSubscription>,
) -> ApiResult<StatusCode> {
    let invalid = || ApiError::BadRequest("This is not a push subscription Polybius can use.".into());
    if form.endpoint.len() > 2048 || push_target(&form.endpoint).is_none() {
        return Err(invalid());
    }
    let device_key = URL_SAFE_NO_PAD.decode(form.p256dh.trim_end_matches('=')).map_err(|_| invalid())?;
    let auth = URL_SAFE_NO_PAD.decode(form.auth.trim_end_matches('=')).map_err(|_| invalid())?;
    if PublicKey::from_sec1_bytes(&device_key).is_err() || device_key.len() != 65 || auth.len() != 16 {
        return Err(invalid());
    }
    let conn = state.accounts.conn().await;
    conn.execute(
        "INSERT OR REPLACE INTO push_subscriptions (endpoint, user_id, p256dh, auth, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        (form.endpoint.as_str(), me.id, URL_SAFE_NO_PAD.encode(&device_key), URL_SAFE_NO_PAD.encode(&auth), now()),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /api/push/subscriptions`: a device of the signed-in person stops its notifications.
pub async fn unsubscribe(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Json(form): Json<PushEndpoint>,
) -> ApiResult<StatusCode> {
    state
        .accounts
        .conn()
        .await
        .execute("DELETE FROM push_subscriptions WHERE endpoint = ?1 AND user_id = ?2", (form.endpoint.as_str(), me.id))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/push/test`: a notification to every device of the signed-in person, to see that it arrives.
pub async fn test(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<PushTested>> {
    if state.push.is_none() {
        return Err(ApiError::NotFound("Notifications are not available.".into()));
    }
    let language = Spoken::of(&state.accounts, me.id).await;
    let payload = json!({
        "title": words("Test notification").render(&language),
        "body": words("Notifications work on this device.").render(&language),
        "tag": "test",
    });
    // A few seconds first: a system shows no banner for the app in front, so the person has time to leave it.
    tokio::time::sleep(Duration::from_secs(TEST_DELAY_SECONDS)).await;
    Ok(Json(send_counted(&state, &[me.id], &payload).await))
}

/// How long the test notification waits before it is sent.
const TEST_DELAY_SECONDS: u64 = 5;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::c;
    use polybius_protocol::Id;

    fn b64(text: &str) -> Vec<u8> {
        URL_SAFE_NO_PAD.decode(text).unwrap()
    }

    /// RFC 8291, section 5 and appendix A: the same keys, salt and message give the same encrypted body.
    #[test]
    fn encrypts_as_the_rfc_example() {
        let sender = SecretKey::from_slice(&b64("yfWPiYE-n46HLnH0KqZOF1fJJU3MYrct3AELtAQ-oRw")).unwrap();
        let device_key = b64("BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4");
        let auth = b64("BTBZMqHH6r4Tts7J_aSIgg");
        let salt: [u8; 16] = b64("DGv6ra1nlYgDCS1FRnbzlw").try_into().unwrap();
        let body = encrypt(b"When I grow up, I want to be a watermelon", &device_key, &auth, &sender, &salt).unwrap();
        assert_eq!(
            URL_SAFE_NO_PAD.encode(body),
            "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPTpK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN"
        );
    }

    #[test]
    fn a_notification_says_a_notice_in_its_readers_language() {
        use polybius_protocol::words::Notice;
        let message = |notice: Option<Notice>, attachments: serde_json::Value| -> Message {
            serde_json::from_value(serde_json::json!({
                "id": crate::ids::m(1), "channel_id": crate::ids::c(1), "author_id": crate::ids::u(1), "thread_root": null,
                "body": "Ada stopped Claude before it finished.",
                "created_at": 0, "edited_at": null, "reply_count": 0, "attachments": attachments,
                "notice": notice,
            }))
            .unwrap()
        };
        let stopped = words("{who} stopped {agent} before it finished.").with("who", "Ada").with("agent", "Claude");
        let notice = message(Some(stopped.into()), serde_json::json!([]));
        let french = Spoken::Translated("fr");
        assert_eq!(preview(&notice, &Spoken::English), "Ada stopped Claude before it finished.");
        assert_eq!(preview(&notice, &french), "Ada a arrêté Claude avant la fin.");
        // A message with only a picture says so, in the language too.
        let picture = serde_json::json!([{ "id": crate::ids::f(2), "name": "a.png", "mime": "image/png", "size": 1, "kind": "image" }]);
        let mut only = message(None, picture);
        only.body = String::new();
        assert_eq!(
            (preview(&only, &Spoken::English), preview(&only, &french)),
            ("Sent a picture".into(), "A envoyé une image".into())
        );
    }

    #[tokio::test]
    async fn a_direct_conversation_notifies_of_every_message_and_a_channel_only_of_a_mention() {
        use polybius_protocol::NewMessage;
        // A workspace of its own: Ada, Bo and Cy, and the agent; #general (all of them), and Ada's and Bo's direct
        // conversation.
        let data = std::env::temp_dir().join(format!("polybius-push-concerned-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let state = crate::open_workspace(crate::layout::Layout::within(&data)).await.unwrap();
        state
            .db
            .conn()
            .await
            .execute_batch(
                &format!("INSERT INTO users (id, username, display_name, role, is_agent, created_at)
                 VALUES ('{u1}', 'ada', 'Ada', 'head', 0, 1), ('{u2}', 'bo', 'Bo', 'member', 0, 2),
                        ('{u3}', 'cy', 'Cy', 'member', 0, 3),
                        ('{u4}', 'claude', 'Claude', 'agent', 1, 4);
                 INSERT INTO channels (id, kind, name, created_by, created_at)
                 VALUES ('{c1}', 'channel', 'general', '{u1}', 0), ('{c2}', 'direct', '', '{u1}', 0);
                 INSERT INTO members (channel_id, user_id, joined_at)
                 VALUES ('{c1}', '{u1}', 0), ('{c1}', '{u2}', 0), ('{c1}', '{u3}', 0), ('{c1}', '{u4}', 0), ('{c2}', '{u1}', 0),
                        ('{c2}', '{u2}', 0);",
                    c1 = c(1),
                    c2 = c(2),
                    u1 = crate::ids::u(1),
                    u2 = crate::ids::u(2),
                    u3 = crate::ids::u(3),
                    u4 = crate::ids::u(4),
                ),
            )
            .await
            .unwrap();
        let users = all_users(&state.db).await.unwrap();
        let (ada, bo, cy) = (&users[0], &users[1], &users[2]);
        let say = async |channel: Id, who: &User, body: &str, thread_root: Option<polybius_protocol::Id>| {
            let form = NewMessage { body: body.into(), thread_root, attachments: Vec::new(), anchor: None };
            crate::chat::post_as(&state, channel, who, form).await.unwrap()
        };
        let told = |channel: &Channel, message: &Message| concerned(&users, channel, message, message.author_id);

        // A direct conversation: every message reaches the other person, outside threads and in a thread.
        let (first, direct) = say(c(2), ada, "Look.", None).await;
        assert_eq!(told(&direct, &first), [bo.id]);
        let (reply, _) = say(c(2), ada, "And this.", Some(first.id)).await;
        assert_eq!((reply.thread_root, told(&direct, &reply)), (Some(first.id), vec![bo.id]));
        let (back, _) = say(c(2), bo, "Seen.", Some(first.id)).await;
        assert_eq!(told(&direct, &back), [ada.id]);

        // A channel: a message that mentions no one reaches no one, outside threads...
        let (asked, general) = say(c(1), bo, "Lunch?", None).await;
        assert!(told(&general, &asked).is_empty());
        // ...nor in a thread, not even whoever began it and wrote in it.
        say(c(1), bo, "At noon.", Some(asked.id)).await;
        let (untagged, _) = say(c(1), ada, "Fine.", Some(asked.id)).await;
        assert_eq!(untagged.thread_root, Some(asked.id));
        assert!(told(&general, &untagged).is_empty());
        // One that mentions someone reaches them, and them alone, outside threads and in a thread.
        let (tagged, _) = say(c(1), ada, "@bo, where?", None).await;
        assert_eq!(told(&general, &tagged), [bo.id]);
        let (both, _) = say(c(1), ada, "@bo and @cy?", Some(asked.id)).await;
        assert_eq!(told(&general, &both), [bo.id, cy.id]);
        // Never its author, an agent, or someone whose handle only begins the same; nor someone not in the channel.
        let own = Message { body: "@ada @claude @cyril, see above.".into(), ..tagged.clone() };
        assert!(told(&general, &own).is_empty());
        let gone = "DELETE FROM members WHERE channel_id = ?1 AND user_id = ?2";
        state.db.conn().await.execute(gone, (c(1), crate::ids::u(3))).await.unwrap();
        let general = crate::chat::channel_by_id(&state.db, c(1)).await.unwrap().unwrap();
        assert_eq!(told(&general, &both), [bo.id]);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn only_push_services_are_accepted() {
        let origin = |endpoint: &str| push_target(endpoint).map(|(_, origin)| origin);
        assert_eq!(origin("https://fcm.googleapis.com/fcm/send/abc").as_deref(), Some("https://fcm.googleapis.com"));
        assert!(origin("https://web.push.apple.com/QGx").is_some());
        assert!(origin("https://updates.push.services.mozilla.com/wpush/v2/x").is_some());
        assert!(origin("https://db5p.notify.windows.com/w/?token=x").is_some());
        assert!(origin("http://fcm.googleapis.com/x").is_none());
        assert!(origin("https://localhost:3600/api").is_none());
        assert!(origin("https://fcm.googleapis.com.evil.example/x").is_none());
        assert!(origin("https://user@fcm.googleapis.com/x").is_none());
        assert!(origin("https://fcm.googleapis.com:8443/x").is_none());
        // A backslash is a slash to URL parsers: this host is evil.example, whatever the text after it says.
        assert!(origin("https://evil.example\\.push.apple.com/x").is_none());
        assert!(origin("https://evil.example\\@fcm.googleapis.com/x").is_none());
    }

    #[test]
    fn signs_a_token_the_public_key_verifies() {
        use p256::ecdsa::signature::Verifier;
        let dir = std::env::temp_dir().join(format!("polybius-push-test-{}", std::process::id()));
        let layout = crate::layout::Layout::within(&dir);
        layout.establish().unwrap();
        let keys = load_or_create(&layout).unwrap();
        let again = load_or_create(&layout).unwrap();
        assert_eq!(keys.public, again.public);
        let header = authorization(&keys, "https://fcm.googleapis.com", "mailto:polybius@localhost");
        let token = header.strip_prefix("vapid t=").unwrap().split(", k=").next().unwrap();
        let (signed, signature) = token.rsplit_once('.').unwrap();
        let signature = Signature::from_slice(&b64(signature)).unwrap();
        let public = VerifyingKey::from_sec1_bytes(&b64(&keys.public)).unwrap();
        assert!(public.verify(signed.as_bytes(), &signature).is_ok());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
