//! Passkeys: how people sign in to Polybius. An account is made with one (a sign-up from an invite), and signs in with
//! any of its passkeys (`navigator.credentials.get`, the browser offering the ones it holds for this address, or a
//! phone nearby through its QR code). Someone may add a passkey on each device (`/api/me/passkeys`) and remove one,
//! never their last. Someone who lost every passkey gets a recovery link from a head (`/api/users/{id}/recovery`): it
//! makes a new passkey for their account, once, and ends every other session of theirs.
//!
//! WebAuthn, done here (no library, no TLS stack): a ceremony begins with options holding a random challenge, kept here
//! five minutes (`PENDING`, in memory: a restart only asks to try again); the browser's answer is checked against it
//! (its type, its challenge, the origin the page was opened at, the address's hash, the person present and verified by
//! their device). Made, the passkey's public key is kept as its COSE key (ES256, EdDSA or RS256); used, its signature
//! over the authenticator's data and the hash of the client's data is checked with it (`ring`). Attestation is not
//! asked for: which device made a passkey matters not, only that the same one signs again.

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
};

use axum::{
    Json,
    extract::{Path, State},
    http::HeaderMap,
};
use axum_extra::extract::cookie::CookieJar;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use polybius_protocol::{
    Id, Passkey, PasskeyAnswer, PasskeyStart, Recover, Recovery, RecoveryInfo, SignUp, User, access::Act,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    AppState,
    auth::{CurrentUser, new_token, token_hash},
    db::{RowIds, now},
    error::{ApiError, ApiResult, to_completion},
};

/// How long a ceremony waits for the browser's answer, in milliseconds (the options' timeout says the same).
const CEREMONY_MS: i64 = 5 * 60 * 1000;
/// How long a recovery link is valid: a day.
const RECOVERY_MS: i64 = 24 * 60 * 60 * 1000;
/// The algorithms a passkey may sign with, most wanted first: ES256, EdDSA, RS256 (COSE's numbers).
const ALGORITHMS: [i64; 3] = [-7, -8, -257];
/// The longest name a passkey is shown by, in characters.
const MAX_NAME: usize = 64;

/// What a ceremony was begun for.
#[derive(Clone, Debug)]
enum Purpose {
    /// Signing in: whoever answers with one of their passkeys.
    SignIn,
    /// Making the passkey of an account the sign-up makes (its username, and the handle given to the device).
    SignUp { username: String, handle: String },
    /// Adding a passkey to `user`'s account (signed in, or with a recovery link: `recovery`, its token's hash).
    Add { user: Id, handle: String, recovery: Option<String> },
}

/// A ceremony waiting for its answer.
#[derive(Clone, Debug)]
struct Pending {
    purpose: Purpose,
    challenge: String,
    origin: String,
    rp_id: String,
    expires_at: i64,
}

static PENDING: LazyLock<Mutex<HashMap<String, Pending>>> = LazyLock::new(Mutex::default);

/// Keeps a ceremony (the expired ones dropped meanwhile), and answers its id.
fn keep(pending: Pending) -> ApiResult<String> {
    let id = new_token()?;
    let mut all = PENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let at = now();
    all.retain(|_, p| p.expires_at > at);
    all.insert(id.clone(), pending);
    Ok(id)
}

/// Takes a ceremony (once: an answer is checked against it only once), if it is still waiting.
fn take(id: &str) -> ApiResult<Pending> {
    let mut all = PENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    all.remove(id).filter(|p| p.expires_at > now()).ok_or_else(|| {
        ApiError::BadRequest("This passkey request expired. Try again.".into())
    })
}

/// The origin the page was opened at (its `Origin`, which the same-origin check let through), else the one people
/// open; and the address a passkey is made for (its host, without the port).
fn origin_of(state: &AppState, headers: &HeaderMap) -> (String, String) {
    let origin = headers
        .get(axum::http::header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(|o| o.trim_end_matches('/').to_ascii_lowercase())
        .filter(|o| o.contains("://"))
        .unwrap_or_else(|| state.public_origin.clone());
    let host = origin.split_once("://").map_or("", |(_, rest)| rest);
    // (A host in brackets is an IPv6 address, where no passkey can be made anyway.)
    let rp_id = host.rsplit_once(':').filter(|(h, _)| !h.ends_with(']')).map_or(host, |(h, _)| h).to_owned();
    (origin, rp_id)
}

fn random(bytes: usize) -> ApiResult<String> {
    let mut buffer = vec![0u8; bytes];
    getrandom::fill(&mut buffer).map_err(|_| ApiError::Internal)?;
    Ok(URL_SAFE_NO_PAD.encode(buffer))
}

fn challenge_for(state: &AppState, headers: &HeaderMap, purpose: Purpose) -> ApiResult<(String, Pending)> {
    let (origin, rp_id) = origin_of(state, headers);
    let challenge = random(32)?;
    let pending = Pending { purpose, challenge: challenge.clone(), origin, rp_id, expires_at: now() + CEREMONY_MS };
    Ok((challenge, pending))
}

/// The options to make a passkey for `username` (`handle`, the account's id as the device keeps it), none of
/// `existing` again.
fn creation_options(pending: &Pending, handle: &str, username: &str, display_name: &str, existing: &[String]) -> String {
    json!({
        "rp": {"id": pending.rp_id, "name": "Polybius"},
        "user": {"id": handle, "name": username, "displayName": display_name},
        "challenge": pending.challenge,
        "pubKeyCredParams": ALGORITHMS.iter().map(|alg| json!({"type": "public-key", "alg": alg})).collect::<Vec<_>>(),
        "timeout": CEREMONY_MS,
        "excludeCredentials": existing.iter().map(|id| json!({"type": "public-key", "id": id})).collect::<Vec<_>>(),
        "authenticatorSelection": {"residentKey": "required", "requireResidentKey": true, "userVerification": "required"},
        "attestation": "none",
    })
    .to_string()
}

/// The options to sign with a passkey: any the browser holds for this address, or one of `allowed`.
fn request_options(pending: &Pending, allowed: &[String]) -> String {
    json!({
        "challenge": pending.challenge,
        "rpId": pending.rp_id,
        "timeout": CEREMONY_MS,
        "userVerification": "required",
        "allowCredentials": allowed.iter().map(|id| json!({"type": "public-key", "id": id})).collect::<Vec<_>>(),
    })
    .to_string()
}

// ---- CBOR, as much as WebAuthn needs ---------------------------------------------------------------------------------

/// A CBOR value (RFC 8949), as far as attestation objects and COSE keys go: no floats, tags kept with their value.
#[derive(Clone, Debug, PartialEq)]
enum Cbor {
    Int(i128),
    Bytes(Vec<u8>),
    Text(String),
    Array(Vec<Cbor>),
    Map(Vec<(Cbor, Cbor)>),
    Simple(u8),
}

impl Cbor {
    fn get(&self, key: &Cbor) -> Option<&Cbor> {
        match self {
            Self::Map(pairs) => pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn int_key(&self, key: i128) -> Option<&Cbor> {
        self.get(&Self::Int(key))
    }

    fn text_key(&self, key: &str) -> Option<&Cbor> {
        self.get(&Self::Text(key.to_owned()))
    }

    fn bytes(&self) -> Option<&[u8]> {
        if let Self::Bytes(b) = self { Some(b) } else { None }
    }

    fn int(&self) -> Option<i128> {
        if let Self::Int(i) = self { Some(*i) } else { None }
    }
}

/// Reads one CBOR value from the start of `data`: it and how many bytes it took. Nesting deeper than 16, lengths past
/// the data, indefinite lengths and floats are refused.
fn cbor(data: &[u8]) -> Option<(Cbor, usize)> {
    fn read(data: &[u8], at: &mut usize, depth: u8) -> Option<Cbor> {
        if depth > 16 {
            return None;
        }
        let first = *data.get(*at)?;
        *at += 1;
        let (major, info) = (first >> 5, first & 0x1f);
        let argument = match info {
            0..=23 => u64::from(info),
            24..=27 => {
                let size = 1usize << (info - 24);
                let bytes = data.get(*at..*at + size)?;
                *at += size;
                bytes.iter().fold(0u64, |n, b| (n << 8) | u64::from(*b))
            }
            _ => return None,
        };
        let length = |n: u64| usize::try_from(n).ok();
        Some(match major {
            0 => Cbor::Int(i128::from(argument)),
            1 => Cbor::Int(-1 - i128::from(argument)),
            2 | 3 => {
                let size = length(argument)?;
                let bytes = data.get(*at..at.checked_add(size)?)?.to_vec();
                *at += size;
                if major == 2 { Cbor::Bytes(bytes) } else { Cbor::Text(String::from_utf8(bytes).ok()?) }
            }
            4 => {
                let count = length(argument)?;
                // (Each item takes a byte at least: a count past what is left is a lie.)
                if count > data.len() - *at {
                    return None;
                }
                let mut items = Vec::with_capacity(count);
                for _ in 0..count {
                    items.push(read(data, at, depth + 1)?);
                }
                Cbor::Array(items)
            }
            5 => {
                let count = length(argument)?;
                if count > (data.len() - *at) / 2 {
                    return None;
                }
                let mut pairs = Vec::with_capacity(count);
                for _ in 0..count {
                    let key = read(data, at, depth + 1)?;
                    let value = read(data, at, depth + 1)?;
                    pairs.push((key, value));
                }
                Cbor::Map(pairs)
            }
            6 => read(data, at, depth + 1)?,
            7 if info < 24 => Cbor::Simple(info),
            _ => return None,
        })
    }
    let mut at = 0;
    let value = read(data, &mut at, 0)?;
    Some((value, at))
}

// ---- The authenticator's data, the client's data, and keys ----------------------------------------------------------

/// The authenticator's data (WebAuthn §6.1): the address's hash, its flags, its counter, and, when a passkey is made,
/// its id and public key (as its COSE key's bytes).
#[derive(Debug)]
struct AuthData {
    rp_id_hash: [u8; 32],
    flags: u8,
    sign_count: u32,
    made: Option<(Vec<u8>, Vec<u8>)>,
}

const USER_PRESENT: u8 = 0x01;
const USER_VERIFIED: u8 = 0x04;
const CREDENTIAL_DATA: u8 = 0x40;

fn auth_data(data: &[u8]) -> Option<AuthData> {
    let rp_id_hash: [u8; 32] = data.get(..32)?.try_into().ok()?;
    let flags = *data.get(32)?;
    let sign_count = u32::from_be_bytes(data.get(33..37)?.try_into().ok()?);
    let made = if flags & CREDENTIAL_DATA != 0 {
        // (Its device's model, 16 bytes, is not read: nothing here depends on it.)
        let length = usize::from(u16::from_be_bytes(data.get(53..55)?.try_into().ok()?));
        let id = data.get(55..55 + length)?.to_vec();
        let rest = data.get(55 + length..)?;
        let (_, used) = cbor(rest)?;
        Some((id, rest[..used].to_vec()))
    } else {
        None
    };
    Some(AuthData { rp_id_hash, flags, sign_count, made })
}

/// A passkey's public key, from its COSE key: its algorithm, and the key as `ring` takes it.
enum PublicKey {
    Es256(Vec<u8>),
    EdDsa(Vec<u8>),
    Rs256 { n: Vec<u8>, e: Vec<u8> },
}

fn public_key(cose: &[u8]) -> Option<(i64, PublicKey)> {
    let (key, _) = cbor(cose)?;
    let alg = i64::try_from(key.int_key(3)?.int()?).ok()?;
    let kty = key.int_key(1)?.int()?;
    let found = match (kty, alg) {
        // EC2, P-256: the point uncompressed.
        (2, -7) if key.int_key(-1)?.int()? == 1 => {
            let (x, y) = (key.int_key(-2)?.bytes()?, key.int_key(-3)?.bytes()?);
            if x.len() != 32 || y.len() != 32 {
                return None;
            }
            PublicKey::Es256([&[4u8][..], x, y].concat())
        }
        // OKP, Ed25519.
        (1, -8) if key.int_key(-1)?.int()? == 6 => {
            let x = key.int_key(-2)?.bytes()?;
            if x.len() != 32 {
                return None;
            }
            PublicKey::EdDsa(x.to_vec())
        }
        // RSA.
        (3, -257) => PublicKey::Rs256 { n: key.int_key(-1)?.bytes()?.to_vec(), e: key.int_key(-2)?.bytes()?.to_vec() },
        _ => return None,
    };
    Some((alg, found))
}

/// Whether `signature` over `message` is the key's.
fn verify(key: &PublicKey, message: &[u8], signature: &[u8]) -> bool {
    use ring::signature::{ECDSA_P256_SHA256_ASN1, ED25519, RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents, UnparsedPublicKey};
    match key {
        PublicKey::Es256(point) => UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, point).verify(message, signature).is_ok(),
        PublicKey::EdDsa(x) => UnparsedPublicKey::new(&ED25519, x).verify(message, signature).is_ok(),
        PublicKey::Rs256 { n, e } => {
            RsaPublicKeyComponents { n, e }.verify(&RSA_PKCS1_2048_8192_SHA256, message, signature).is_ok()
        }
    }
}

fn bytes_of(value: &Value, key: &str) -> ApiResult<Vec<u8>> {
    value.get(key).and_then(Value::as_str).and_then(|s| URL_SAFE_NO_PAD.decode(s.trim_end_matches('=')).ok()).ok_or_else(refused)
}

fn refused() -> ApiError {
    ApiError::Forbidden("This passkey was not accepted. Try again.".into())
}

/// Checks the client's data of an answer to `pending` (`kind`: `webauthn.create` or `webauthn.get`).
fn check_client_data(client_data: &[u8], pending: &Pending, kind: &str) -> ApiResult<()> {
    let said: Value = serde_json::from_slice(client_data).map_err(|_| refused())?;
    let field = |name: &str| said.get(name).and_then(Value::as_str).unwrap_or_default();
    let origin = field("origin").trim_end_matches('/').to_ascii_lowercase();
    if field("type") != kind || field("challenge").trim_end_matches('=') != pending.challenge || origin != pending.origin {
        return Err(refused());
    }
    if said.get("crossOrigin").and_then(Value::as_bool) == Some(true) {
        return Err(refused());
    }
    Ok(())
}

fn check_auth_data(data: &AuthData, pending: &Pending) -> ApiResult<()> {
    let expected: [u8; 32] = Sha256::digest(pending.rp_id.as_bytes()).into();
    let present = data.flags & USER_PRESENT != 0 && data.flags & USER_VERIFIED != 0;
    if data.rp_id_hash != expected || !present {
        return Err(refused());
    }
    Ok(())
}

/// A passkey made, as checked: its id, its COSE key and algorithm, and its counter.
#[derive(Debug)]
pub struct Made {
    id: String,
    cose: Vec<u8>,
    alg: i64,
    sign_count: u32,
}

/// Checks the browser's answer to a ceremony that makes a passkey.
fn check_made(credential: &str, pending: &Pending) -> ApiResult<Made> {
    let credential: Value = serde_json::from_str(credential).map_err(|_| refused())?;
    let response = credential.get("response").ok_or_else(refused)?;
    check_client_data(&bytes_of(response, "clientDataJSON")?, pending, "webauthn.create")?;
    let (object, _) = cbor(&bytes_of(response, "attestationObject")?).ok_or_else(refused)?;
    let data = auth_data(object.text_key("authData").and_then(Cbor::bytes).ok_or_else(refused)?).ok_or_else(refused)?;
    check_auth_data(&data, pending)?;
    let (id, cose) = data.made.ok_or_else(refused)?;
    if id.is_empty() || id.len() > 1023 || bytes_of(&credential, "id")? != id {
        return Err(refused());
    }
    let (alg, _) = public_key(&cose).ok_or_else(|| {
        ApiError::BadRequest("This device's passkey uses a kind of key Polybius does not take.".into())
    })?;
    Ok(Made { id: URL_SAFE_NO_PAD.encode(id), cose, alg, sign_count: data.sign_count })
}

/// A passkey as kept.
struct Kept {
    user: Id,
    cose: Vec<u8>,
    sign_count: u32,
}

async fn kept(state: &AppState, id: &str) -> ApiResult<Option<Kept>> {
    let conn = state.accounts.conn().await;
    let mut rows = conn.query("SELECT user_id, public_key, sign_count FROM passkeys WHERE id = ?1", [id]).await?;
    let Some(row) = rows.next().await? else { return Ok(None) };
    let cose: String = row.get(1)?;
    Ok(Some(Kept {
        user: row.id(0)?,
        cose: URL_SAFE_NO_PAD.decode(cose).map_err(|_| ApiError::Internal)?,
        sign_count: u32::try_from(row.get::<i64>(2)?).unwrap_or(0),
    }))
}

/// Checks the browser's answer to a ceremony that signs with a passkey, and notes its use: whose it is.
async fn check_signed(state: &AppState, credential: &str, pending: &Pending) -> ApiResult<Id> {
    let credential: Value = serde_json::from_str(credential).map_err(|_| refused())?;
    let response = credential.get("response").ok_or_else(refused)?;
    let client_data = bytes_of(response, "clientDataJSON")?;
    check_client_data(&client_data, pending, "webauthn.get")?;
    let raw = bytes_of(response, "authenticatorData")?;
    let data = auth_data(&raw).ok_or_else(refused)?;
    check_auth_data(&data, pending)?;
    let id = URL_SAFE_NO_PAD.encode(bytes_of(&credential, "id")?);
    let found = kept(state, &id).await?.ok_or_else(|| {
        ApiError::Forbidden("This passkey is not one of Polybius's any more. Use another, or ask a head for a recovery link.".into())
    })?;
    let (_, key) = public_key(&found.cose).ok_or(ApiError::Internal)?;
    let message = [raw.as_slice(), &Sha256::digest(&client_data)].concat();
    if !verify(&key, &message, &bytes_of(response, "signature")?) {
        return Err(refused());
    }
    // A counter that went back means the passkey was copied off its device: refused. (Passkeys that sync keep 0.)
    if data.sign_count != 0 && data.sign_count <= found.sign_count {
        tracing::warn!("A passkey's counter went back ({} after {}): refused", data.sign_count, found.sign_count);
        return Err(refused());
    }
    state
        .accounts
        .conn()
        .await
        .execute("UPDATE passkeys SET sign_count = ?1, last_used_at = ?2 WHERE id = ?3", (i64::from(data.sign_count), now(), id))
        .await?;
    Ok(found.user)
}

fn clean_name(name: &str) -> String {
    let name: String = name.trim().chars().filter(|c| !c.is_control()).take(MAX_NAME).collect();
    if name.is_empty() { "Passkey".to_owned() } else { name }
}

/// Keeps a passkey made for `user` (`handle`, as the device keeps the account).
async fn keep_made(conn: &turso::Connection, user: Id, handle: &str, made: &Made, name: &str) -> ApiResult<()> {
    conn.execute(
        "INSERT INTO passkeys (id, user_id, user_handle, public_key, alg, sign_count, name, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        (
            made.id.as_str(),
            user,
            handle,
            URL_SAFE_NO_PAD.encode(&made.cose),
            made.alg,
            i64::from(made.sign_count),
            clean_name(name),
            now(),
        ),
    )
    .await
    .map_err(|e| {
        if e.to_string().contains("UNIQUE") {
            ApiError::Conflict("This passkey is kept already.".into())
        } else {
            e.into()
        }
    })?;
    Ok(())
}

/// The ids of `user`'s passkeys, and the handle their devices know the account by (a new one if they have none).
async fn passkeys_of(state: &AppState, user: Id) -> ApiResult<(Vec<String>, String)> {
    let conn = state.accounts.conn().await;
    let mut rows = conn.query("SELECT id, user_handle FROM passkeys WHERE user_id = ?1 ORDER BY created_at", [user]).await?;
    let (mut ids, mut handle) = (Vec::new(), None);
    while let Some(row) = rows.next().await? {
        ids.push(row.get::<String>(0)?);
        handle.get_or_insert(row.get::<String>(1)?);
    }
    Ok((ids, match handle {
        Some(handle) => handle,
        None => random(16)?,
    }))
}

/// Whether `user` has a passkey.
#[cfg(test)]
async fn has_passkey(state: &AppState, user: Id) -> ApiResult<bool> {
    Ok(!passkeys_of(state, user).await?.0.is_empty())
}

// ---- Signing in ------------------------------------------------------------------------------------------------------

/// `POST /api/passkeys/sign-in/start`: begins signing in with a passkey (any the browser holds for this address).
pub async fn sign_in_start(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Json<PasskeyStart>> {
    let (_, pending) = challenge_for(&state, &headers, Purpose::SignIn)?;
    let options = request_options(&pending, &[]);
    Ok(Json(PasskeyStart { ceremony: keep(pending)?, options }))
}

/// `POST /api/passkeys/sign-in/finish`: signs in with the passkey the browser answered with.
pub async fn sign_in_finish(
    State(state): State<AppState>,
    jar: CookieJar,
    Json(answer): Json<PasskeyAnswer>,
) -> ApiResult<(CookieJar, Json<User>)> {
    let pending = take(&answer.ceremony)?;
    if !matches!(pending.purpose, Purpose::SignIn) {
        return Err(refused());
    }
    let id = check_signed(&state, &answer.credential, &pending).await?;
    let user = match crate::auth::user_by_id(&state.db, id).await? {
        Some(user) => user,
        None => crate::accounts::user(&state.accounts, None, id).await?.ok_or(ApiError::Internal)?,
    };
    if user.removed {
        return Err(refused());
    }
    let cookie = crate::auth::open_session(&state, user.id).await?;
    Ok((jar.add(cookie), Json(user)))
}

// ---- Signing up ------------------------------------------------------------------------------------------------------

/// `POST /api/passkeys/sign-up/start`: begins making the passkey of the account a sign-up would make, once what it
/// asks is checked (the invite valid, the username free and well made).
pub async fn sign_up_start(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(form): Json<SignUp>,
) -> ApiResult<Json<PasskeyStart>> {
    let username = crate::auth::clean_username(&form.username)?;
    if crate::accounts::open_invite(&state.accounts, &token_hash(form.invite.trim())).await?.is_none() {
        return Err(ApiError::Forbidden("This invite is not valid: it was used, or it expired.".into()));
    }
    if crate::accounts::username_taken(&state.accounts, &username, None).await? {
        return Err(ApiError::Conflict(
            polybius_protocol::words::words("The username {username} is taken.").with("username", &username),
        ));
    }
    crate::signing::check_sign_up(&form, &username, &state.public_origin)?;
    let display_name = match form.display_name.trim() {
        "" => username.clone(),
        name => name.to_owned(),
    };
    let handle = random(16)?;
    let (_, pending) =
        challenge_for(&state, &headers, Purpose::SignUp { username: username.clone(), handle: handle.clone() })?;
    let options = creation_options(&pending, &handle, &username, &display_name, &[]);
    Ok(Json(PasskeyStart { ceremony: keep(pending)?, options }))
}

/// Checks the passkey a sign-up made (`answer`, for the account `username`): it, and the handle given to it.
pub fn sign_up_passkey(username: &str, answer: &PasskeyAnswer) -> ApiResult<(String, Made)> {
    let pending = take(&answer.ceremony)?;
    let Purpose::SignUp { username: began, handle } = &pending.purpose else { return Err(refused()) };
    if began != username {
        return Err(ApiError::BadRequest("The username changed since the passkey was asked for. Try again.".into()));
    }
    Ok((handle.clone(), check_made(&answer.credential, &pending)?))
}

/// Keeps the passkey a sign-up made, in the transaction that makes its account.
pub async fn keep_sign_up(conn: &turso::Connection, user: Id, handle: &str, made: &Made, name: &str) -> ApiResult<()> {
    keep_made(conn, user, handle, made, name).await
}

// ---- One's own passkeys ----------------------------------------------------------------------------------------------

/// `GET /api/me/passkeys`: one's passkeys, oldest first.
pub async fn list(State(state): State<AppState>, CurrentUser(me): CurrentUser) -> ApiResult<Json<Vec<Passkey>>> {
    let conn = state.accounts.conn().await;
    let mut rows = conn
        .query("SELECT id, name, created_at, last_used_at FROM passkeys WHERE user_id = ?1 ORDER BY created_at", [me.id])
        .await?;
    let mut all = Vec::new();
    while let Some(row) = rows.next().await? {
        all.push(Passkey { id: row.get(0)?, name: row.get(1)?, created_at: row.get(2)?, last_used_at: row.get(3)? });
    }
    Ok(Json(all))
}

/// `POST /api/me/passkeys/start`: begins adding a passkey to one's account (this device's, or a phone's).
pub async fn add_start(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    headers: HeaderMap,
) -> ApiResult<Json<PasskeyStart>> {
    let (ids, handle) = passkeys_of(&state, me.id).await?;
    let (_, pending) =
        challenge_for(&state, &headers, Purpose::Add { user: me.id, handle: handle.clone(), recovery: None })?;
    let options = creation_options(&pending, &handle, &me.username, &me.display_name, &ids);
    Ok(Json(PasskeyStart { ceremony: keep(pending)?, options }))
}

/// `POST /api/me/passkeys/finish`: adds the passkey the browser made.
pub async fn add_finish(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Json(answer): Json<PasskeyAnswer>,
) -> ApiResult<Json<Vec<Passkey>>> {
    let pending = take(&answer.ceremony)?;
    let Purpose::Add { user, handle, recovery: None } = &pending.purpose else { return Err(refused()) };
    if *user != me.id {
        return Err(refused());
    }
    let made = check_made(&answer.credential, &pending)?;
    let conn = state.accounts.conn().await;
    keep_made(&conn, me.id, handle, &made, &answer.name).await?;
    drop(conn);
    list(State(state), CurrentUser(me)).await
}

/// `DELETE /api/me/passkeys/{id}`: removes one of one's passkeys, never the last (no way in would be left).
pub async fn remove(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<Passkey>>> {
    to_completion(async move {
        let _writes = state.writes.lock().await;
        let (ids, _) = passkeys_of(&state, me.id).await?;
        if !ids.contains(&id) {
            return Err(ApiError::NotFound("This passkey is not one of yours.".into()));
        }
        if ids.len() == 1 {
            return Err(ApiError::Conflict("This is your last passkey: add another before removing it.".into()));
        }
        state.accounts.conn().await.execute("DELETE FROM passkeys WHERE id = ?1 AND user_id = ?2", (id.as_str(), me.id)).await?;
        drop(_writes);
        list(State(state), CurrentUser(me)).await
    })
    .await
}

// ---- Recovery ----------------------------------------------------------------------------------------------------------

/// Checks under an already-held connection to `accounts` whether `creator` (a non-agent person) may make or hold a
/// valid recovery link for `target`.
///
/// Accounts, passkeys and server grants are installation-wide, so a non-admin head may never make or use a recovery
/// link for an installation admin, anyone holding a server power, anyone who belongs to any workspace (live or
/// archived) that `creator` does not head, or anyone who belongs to no workspace at all (none of theirs to head).
async fn check_recovery_conn(conn: &turso::Connection, creator: Id, target: Id) -> ApiResult<()> {
    let mut rows = conn.query("SELECT is_agent FROM users WHERE id = ?1", [creator]).await?;
    if rows.next().await?.is_none_or(|row| row.get::<i64>(0).unwrap_or(1) != 0) {
        return Err(ApiError::Forbidden("Only a head may make a recovery link.".into()));
    }
    drop(rows);
    let mut is_admin = false;
    let mut target_has_grant = false;
    let mut rows = conn.query("SELECT user_id, power FROM grants", ()).await?;
    while let Some(row) = rows.next().await? {
        let uid = row.id(0)?;
        let power: String = row.get(1)?;
        if uid == creator && power == crate::access::ADMIN {
            is_admin = true;
        }
        if uid == target {
            target_has_grant = true;
        }
    }
    drop(rows);
    if is_admin {
        return Ok(());
    }
    if target_has_grant {
        return Err(ApiError::Forbidden(
            "Only an admin may make a recovery link for someone with server powers.".into(),
        ));
    }
    let mut my_heads = std::collections::HashSet::new();
    let mut rows = conn.query("SELECT workspace_id, role FROM workspace_members WHERE user_id = ?1", [creator]).await?;
    while let Some(row) = rows.next().await? {
        if crate::accounts::role_of(&row.get::<String>(1)?) == polybius_protocol::Role::Head {
            my_heads.insert(row.id(0)?);
        }
    }
    drop(rows);
    if my_heads.is_empty() {
        return Err(ApiError::Forbidden("Only a head may make a recovery link.".into()));
    }
    let mut rows = conn.query("SELECT workspace_id FROM workspace_members WHERE user_id = ?1", [target]).await?;
    let mut theirs = 0;
    while let Some(row) = rows.next().await? {
        if !my_heads.contains(&row.id(0)?) {
            return Err(ApiError::Forbidden(
                "Only an admin may make a recovery link for someone who belongs to another workspace you do not head."
                    .into(),
            ));
        }
        theirs += 1;
    }
    if theirs == 0 {
        return Err(ApiError::Forbidden(
            "Only an admin may make a recovery link for someone who belongs to no workspace.".into(),
        ));
    }
    Ok(())
}

/// Which parties in `users` `me` (a head of this workspace) may make a recovery link for, matching
/// `check_recovery_conn` (including archived workspaces).
pub(crate) async fn recoverable(state: &AppState, me: &User, users: &[User]) -> ApiResult<std::collections::HashSet<Id>> {
    let grants = crate::access::grants(&state.accounts).await?;
    let is_admin = !me.is_agent && grants.iter().any(|g| g.user_id == me.id && g.power == crate::access::ADMIN);
    if is_admin {
        return Ok(users.iter().filter(|u| !u.is_agent && !u.removed).map(|u| u.id).collect());
    }
    let granted: std::collections::HashSet<Id> = grants.into_iter().map(|g| g.user_id).collect();
    let mut rows = state.accounts.conn().await.query("SELECT user_id, workspace_id, role FROM workspace_members", ()).await?;
    let mut memberships: Vec<(Id, Id, polybius_protocol::Role)> = Vec::new();
    while let Some(row) = rows.next().await? {
        memberships.push((row.id(0)?, row.id(1)?, crate::accounts::role_of(&row.get::<String>(2)?)));
    }
    let my_heads: std::collections::HashSet<Id> = memberships
        .iter()
        .filter(|(uid, _, role)| *uid == me.id && *role == polybius_protocol::Role::Head)
        .map(|(_, wid, _)| *wid)
        .collect();
    let outside: std::collections::HashSet<Id> =
        memberships.iter().filter(|(_, wid, _)| !my_heads.contains(wid)).map(|(uid, _, _)| *uid).collect();
    let inside: std::collections::HashSet<Id> =
        memberships.iter().filter(|(_, wid, _)| my_heads.contains(wid)).map(|(uid, _, _)| *uid).collect();
    Ok(users
        .iter()
        .filter(|u| {
            !u.is_agent && !u.removed && !granted.contains(&u.id) && inside.contains(&u.id) && !outside.contains(&u.id)
        })
        .map(|u| u.id)
        .collect())
}

/// `POST /api/users/{id}/recovery`: a head makes a recovery link for someone of the workspace who lost their passkeys.
/// The link made before for them, if not used, goes.
pub async fn make_recovery(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(user): Path<Id>,
) -> ApiResult<Json<Recovery>> {
    crate::access::require(&polybius_protocol::access::Standing::of(&me), Act::Invite)?;
    let them = crate::auth::user_by_id(&state.db, user)
        .await?
        .filter(|u| !u.is_agent && !u.removed)
        .ok_or_else(|| ApiError::NotFound("This person is not in the workspace.".into()))?;
    let token = new_token()?;
    let created = now();
    let conn = state.accounts.conn().await;
    check_recovery_conn(&conn, me.id, them.id).await?;
    conn.execute("DELETE FROM recoveries WHERE user_id = ?1 AND used_at IS NULL", [them.id]).await?;
    conn.execute(
        "INSERT INTO recoveries (token_hash, user_id, created_by, created_at, expires_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        (token_hash(&token), them.id, me.id, created, created + RECOVERY_MS),
    )
    .await?;
    drop(conn);
    tracing::info!("{} made a recovery link for {}", me.username, them.username);
    Ok(Json(Recovery { token, expires_at: created + RECOVERY_MS }))
}

/// The account a recovery link opens, checked atomically under `conn`: unused, unexpired, and its creator still
/// permitted to recover that account (no server powers or unheaded workspaces acquired since it was made). Every link
/// is made by someone (`make_recovery`): one whose maker is not known opens nothing.
async fn recovery_user_conn(conn: &turso::Connection, hash: &str) -> ApiResult<Option<Id>> {
    let mut rows = conn
        .query(
            "SELECT user_id, created_by FROM recoveries WHERE token_hash = ?1 AND used_at IS NULL AND expires_at > ?2",
            (hash, now()),
        )
        .await?;
    let Some(row) = rows.next().await? else { return Ok(None) };
    let user_id = row.id(0)?;
    let created_by = row.id_if_any(1)?;
    drop(rows);
    let Some(creator) = created_by else { return Ok(None) };
    if check_recovery_conn(conn, creator, user_id).await.is_err() {
        return Ok(None);
    }
    Ok(Some(user_id))
}

/// The account a recovery link opens, if it can still be used.
async fn recovery_user(state: &AppState, token: &str) -> ApiResult<Option<Id>> {
    let conn = state.accounts.conn().await;
    recovery_user_conn(&conn, &token_hash(token.trim())).await
}

/// `GET /api/passkeys/recover/{token}`: whose account a recovery link is for, and whether it can still be used.
pub async fn recovery_info(State(state): State<AppState>, Path(token): Path<String>) -> ApiResult<Json<RecoveryInfo>> {
    let Some(id) = recovery_user(&state, &token).await? else {
        return Ok(Json(RecoveryInfo { username: String::new(), display_name: String::new(), valid: false }));
    };
    let user = crate::accounts::user(&state.accounts, None, id).await?.ok_or(ApiError::Internal)?;
    Ok(Json(RecoveryInfo { username: user.username, display_name: user.display_name, valid: true }))
}

/// `POST /api/passkeys/recover/start`: begins making a new passkey with a recovery link.
pub async fn recover_start(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(form): Json<Recover>,
) -> ApiResult<Json<PasskeyStart>> {
    let id = recovery_user(&state, &form.token)
        .await?
        .ok_or_else(|| ApiError::Forbidden("This recovery link is not valid: it was used, or it expired.".into()))?;
    let user = crate::accounts::user(&state.accounts, None, id).await?.ok_or(ApiError::Internal)?;
    let (ids, handle) = passkeys_of(&state, id).await?;
    let purpose = Purpose::Add { user: id, handle: handle.clone(), recovery: Some(token_hash(form.token.trim())) };
    let (_, pending) = challenge_for(&state, &headers, purpose)?;
    let options = creation_options(&pending, &handle, &user.username, &user.display_name, &ids);
    Ok(Json(PasskeyStart { ceremony: keep(pending)?, options }))
}

/// `POST /api/passkeys/recover/finish`: keeps the passkey made with a recovery link, spends the link, ends every other
/// session of the account, and signs in.
pub async fn recover_finish(
    State(state): State<AppState>,
    jar: CookieJar,
    Json(form): Json<Recover>,
) -> ApiResult<(CookieJar, Json<User>)> {
    let answer = form.answer.ok_or_else(refused)?;
    let pending = take(&answer.ceremony)?;
    let Purpose::Add { user, handle, recovery: Some(hash) } = &pending.purpose else { return Err(refused()) };
    if *hash != token_hash(form.token.trim()) {
        return Err(ApiError::Forbidden("This recovery link is not valid: it was used, or it expired.".into()));
    }
    let made = check_made(&answer.credential, &pending)?;
    let conn = state.accounts.conn().await;
    if recovery_user_conn(&conn, hash).await? != Some(*user) {
        return Err(ApiError::Forbidden("This recovery link is not valid: it was used, or it expired.".into()));
    }
    let spent = conn.execute("UPDATE recoveries SET used_at = ?1 WHERE token_hash = ?2 AND used_at IS NULL", (now(), hash.as_str())).await?;
    if spent == 0 {
        return Err(ApiError::Forbidden("This recovery link is not valid: it was used, or it expired.".into()));
    }
    keep_made(&conn, *user, handle, &made, &answer.name).await?;
    conn.execute("DELETE FROM sessions WHERE user_id = ?1", [*user]).await?;
    drop(conn);
    let me = match crate::auth::user_by_id(&state.db, *user).await? {
        Some(me) => me,
        None => crate::accounts::user(&state.accounts, None, *user).await?.ok_or(ApiError::Internal)?,
    };
    tracing::info!("{} made a new passkey with a recovery link", me.username);
    let cookie = crate::auth::open_session(&state, me.id).await?;
    Ok((jar.add(cookie), Json(me)))
}

/// A device for the tests: it makes passkeys (ES256) and signs with them, as a browser's answer would say.
#[cfg(test)]
pub mod device {
    use super::*;
    use p256::ecdsa::{Signature, SigningKey, signature::Signer};

    pub struct Device {
        pub key: SigningKey,
        pub id: Vec<u8>,
        pub count: u32,
    }

    fn cbor_head(major: u8, n: usize, out: &mut Vec<u8>) {
        let n = n as u64;
        if n < 24 {
            out.push((major << 5) | n as u8);
        } else if n < 256 {
            out.extend([(major << 5) | 24, n as u8]);
        } else {
            out.extend([(major << 5) | 25, (n >> 8) as u8, n as u8]);
        }
    }

    fn cbor_int(i: i64, out: &mut Vec<u8>) {
        if i >= 0 { cbor_head(0, i as usize, out) } else { cbor_head(1, (-1 - i) as usize, out) }
    }

    fn cbor_bytes(b: &[u8], major: u8, out: &mut Vec<u8>) {
        cbor_head(major, b.len(), out);
        out.extend(b);
    }

    impl Device {
        pub fn new(seed: u8) -> Self {
            let key = SigningKey::from_slice(&[seed.max(1); 32]).unwrap();
            Self { key, id: vec![seed; 16], count: 0 }
        }

        pub fn cose(&self) -> Vec<u8> {
            let point = self.key.verifying_key().to_encoded_point(false);
            let mut out = Vec::new();
            cbor_head(5, 5, &mut out);
            for (k, v) in [(1, 2), (3, -7), (-1, 1)] {
                cbor_int(k, &mut out);
                cbor_int(v, &mut out);
            }
            cbor_int(-2, &mut out);
            cbor_bytes(point.x().unwrap(), 2, &mut out);
            cbor_int(-3, &mut out);
            cbor_bytes(point.y().unwrap(), 2, &mut out);
            out
        }

        fn client_data(kind: &str, options: &Value, origin: &str) -> Vec<u8> {
            json!({"type": kind, "challenge": options["challenge"], "origin": origin, "crossOrigin": false})
                .to_string()
                .into_bytes()
        }

        fn auth_data(&self, rp_id: &str, flags: u8, made: bool) -> Vec<u8> {
            let mut data = Sha256::digest(rp_id.as_bytes()).to_vec();
            data.push(flags | if made { CREDENTIAL_DATA } else { 0 });
            data.extend(self.count.to_be_bytes());
            if made {
                data.extend([0u8; 16]);
                data.extend((self.id.len() as u16).to_be_bytes());
                data.extend(&self.id);
                data.extend(self.cose());
            }
            data
        }

        /// The answer to `navigator.credentials.create(options)`, at `origin`.
        pub fn create(&self, options: &str, origin: &str) -> String {
            let options: Value = serde_json::from_str(options).unwrap();
            let rp_id = options["rp"]["id"].as_str().unwrap();
            let auth = self.auth_data(rp_id, USER_PRESENT | USER_VERIFIED, true);
            let mut object = Vec::new();
            cbor_head(5, 3, &mut object);
            cbor_bytes(b"fmt", 3, &mut object);
            cbor_bytes(b"none", 3, &mut object);
            cbor_bytes(b"attStmt", 3, &mut object);
            cbor_head(5, 0, &mut object);
            cbor_bytes(b"authData", 3, &mut object);
            cbor_bytes(&auth, 2, &mut object);
            let b = |x: &[u8]| URL_SAFE_NO_PAD.encode(x);
            json!({
                "id": b(&self.id), "rawId": b(&self.id), "type": "public-key",
                "response": {"clientDataJSON": b(&Self::client_data("webauthn.create", &options, origin)), "attestationObject": b(&object)},
            })
            .to_string()
        }

        /// The answer to `navigator.credentials.get(options)`, at `origin`, with `flags` (present and verified).
        pub fn sign(&mut self, options: &str, origin: &str, flags: u8) -> String {
            let options: Value = serde_json::from_str(options).unwrap();
            let rp_id = options["rpId"].as_str().unwrap();
            let auth = self.auth_data(rp_id, flags, false);
            let client = Self::client_data("webauthn.get", &options, origin);
            let message = [auth.as_slice(), &Sha256::digest(&client)].concat();
            let signature: Signature = self.key.sign(&message);
            let b = |x: &[u8]| URL_SAFE_NO_PAD.encode(x);
            json!({
                "id": b(&self.id), "rawId": b(&self.id), "type": "public-key",
                "response": {"clientDataJSON": b(&client), "authenticatorData": b(&auth), "signature": b(signature.to_der().as_bytes()), "userHandle": null},
            })
            .to_string()
        }

        pub fn present() -> u8 {
            USER_PRESENT | USER_VERIFIED
        }
    }

    /// Gives a sign-up its passkey, made by `device` (as the page does before it sends the form).
    pub async fn passkey_for(state: &AppState, form: &mut SignUp, device: &Device) {
        let started = sign_up_start(State(state.clone()), HeaderMap::new(), Json(form.clone())).await.unwrap().0;
        let credential = device.create(&started.options, &state.public_origin);
        form.passkey = Some(PasskeyAnswer { ceremony: started.ceremony, credential, name: "Test device".into() });
    }
}

#[cfg(test)]
mod tests {
    use super::{device::Device, *};

    #[test]
    fn cbor_reads_what_webauthn_sends_and_refuses_what_lies() {
        // {1: 2, "a": h'0102', -3: [true]}
        let data = [0xa3, 0x01, 0x02, 0x61, b'a', 0x42, 1, 2, 0x22, 0x81, 0xf5];
        let (value, used) = cbor(&data).unwrap();
        assert_eq!(used, data.len());
        assert_eq!(value.int_key(1), Some(&Cbor::Int(2)));
        assert_eq!(value.text_key("a").and_then(Cbor::bytes), Some(&[1u8, 2][..]));
        assert_eq!(value.int_key(-3), Some(&Cbor::Array(vec![Cbor::Simple(21)])));
        // A length past the data, an array claiming more items than bytes, a float, an indefinite length.
        for bad in [&[0x45, 1, 2][..], &[0x9a, 0xff, 0xff, 0xff, 0xff], &[0xfb, 0, 0, 0, 0, 0, 0, 0, 0], &[0x5f]] {
            assert!(cbor(bad).is_none(), "{bad:?}");
        }
        // Nesting past 16 is refused.
        assert!(cbor(&[0x81; 40]).is_none());
    }

    fn pending(purpose: Purpose) -> Pending {
        Pending {
            purpose,
            challenge: "Y2hhbGxlbmdl".into(),
            origin: "https://polybius.example".into(),
            rp_id: "polybius.example".into(),
            expires_at: now() + CEREMONY_MS,
        }
    }

    #[test]
    fn a_passkey_made_is_checked_against_its_ceremony() {
        let device = Device::new(3);
        let p = pending(Purpose::SignUp { username: "ada".into(), handle: "h".into() });
        let options = creation_options(&p, "h", "ada", "Ada", &[]);
        let made = check_made(&device.create(&options, "https://polybius.example"), &p).unwrap();
        assert_eq!(made.id, URL_SAFE_NO_PAD.encode(&device.id));
        assert_eq!(made.alg, -7);
        assert!(matches!(public_key(&made.cose), Some((-7, PublicKey::Es256(point))) if point.len() == 65));
        // Another origin, another challenge, another address: refused.
        assert!(check_made(&device.create(&options, "https://elsewhere.example"), &p).is_err());
        let other = Pending { challenge: "b3RoZXI".into(), ..pending(Purpose::SignIn) };
        assert!(check_made(&device.create(&options, "https://polybius.example"), &other).is_err());
        let moved = Pending { rp_id: "elsewhere.example".into(), ..pending(Purpose::SignIn) };
        let options_there = creation_options(&moved, "h", "ada", "Ada", &[]);
        assert!(check_made(&device.create(&options_there, "https://polybius.example"), &p).is_err());
    }

    async fn workspace(name: &str) -> (AppState, std::path::PathBuf) {
        let data = std::env::temp_dir().join(format!("polybius-passkeys-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        (crate::open_workspace(crate::layout::Layout::within(&data)).await.unwrap(), data)
    }

    async fn signed_up(state: &AppState, username: &str, device: &Device) -> User {
        let invite = crate::auth::create_invite(state, None).await.unwrap();
        let mut form: SignUp = serde_json::from_value(json!({
            "invite": invite.token, "username": username, "display_name": username,
            "commit_name": username, "commit_email": format!("{username}@example.com"),
        }))
        .unwrap();
        device::passkey_for(state, &mut form, device).await;
        crate::auth::sign_up(State(state.clone()), CookieJar::new(), Json(form)).await.unwrap().1.0
    }

    async fn sign_in(state: &AppState, device: &mut Device) -> ApiResult<User> {
        let started = sign_in_start(State(state.clone()), HeaderMap::new()).await?.0;
        let credential = device.sign(&started.options, &state.public_origin, Device::present());
        let answer = PasskeyAnswer { ceremony: started.ceremony, credential, name: String::new() };
        Ok(sign_in_finish(State(state.clone()), CookieJar::new(), Json(answer)).await?.1.0)
    }

    #[tokio::test]
    async fn a_sign_up_naming_another_handle_s_address_here_is_refused_before_anything_is_made() {
        let (state, data) = workspace("sign-up-address").await;
        let host = crate::repos::host_of(&state.public_origin).to_owned();
        let invite = crate::auth::create_invite(&state, None).await.unwrap();
        let mut form: SignUp = serde_json::from_value(json!({
            "invite": invite.token, "username": "ada", "display_name": "Ada",
            "commit_name": "Ada", "commit_email": format!("bo@{host}"), "sign_commits": true, "agents_commit": false,
        }))
        .unwrap();
        // Refused as the ceremony starts.
        let started = sign_up_start(State(state.clone()), HeaderMap::new(), Json(form.clone())).await;
        assert!(matches!(started, Err(ApiError::BadRequest(_))), "{:?}", started.err().map(|e| e.to_string()));
        // And as the account would be made (the form changed since): no account, nothing of it kept.
        form.commit_email = format!("ada@{host}");
        device::passkey_for(&state, &mut form, &Device::new(4)).await;
        let changed = SignUp { commit_email: format!("Bo@{host}"), ..form.clone() };
        let made = crate::auth::sign_up(State(state.clone()), CookieJar::new(), Json(changed)).await;
        assert!(matches!(made, Err(ApiError::BadRequest(_))), "{:?}", made.err().map(|e| e.to_string()));
        assert!(!crate::accounts::username_taken(&state.accounts, "ada", None).await.unwrap());
        // Their own handle's: the account made, with every choice kept.
        let ada = crate::auth::sign_up(State(state.clone()), CookieJar::new(), Json(form)).await.unwrap().1.0;
        let choices = crate::signing::choices(&state, &ada).await;
        assert_eq!(choices.identity, crate::repos::Identity { name: "Ada".into(), address: format!("ada@{host}") });
        assert!(choices.sign && !choices.agents_commit);
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn an_account_made_with_its_passkey_signs_in_with_it() {
        let (state, data) = workspace("sign-in").await;
        let mut phone = Device::new(4);
        let ada = signed_up(&state, "ada", &phone).await;
        assert!(has_passkey(&state, ada.id).await.unwrap());
        assert_eq!(sign_in(&state, &mut phone).await.unwrap().id, ada.id);
        // The counter goes forward: the same count again is a copy, refused.
        phone.count = 5;
        assert!(sign_in(&state, &mut phone).await.is_ok());
        assert!(sign_in(&state, &mut phone).await.is_err());
        phone.count = 6;
        // A device the server never saw, a ceremony answered twice, one answered without the person verified: refused.
        assert!(sign_in(&state, &mut Device::new(5)).await.is_err());
        let started = sign_in_start(State(state.clone()), HeaderMap::new()).await.unwrap().0;
        let credential = phone.sign(&started.options, &state.public_origin, Device::present());
        let answer = PasskeyAnswer { ceremony: started.ceremony, credential, name: String::new() };
        assert!(sign_in_finish(State(state.clone()), CookieJar::new(), Json(answer.clone())).await.is_ok());
        assert!(sign_in_finish(State(state.clone()), CookieJar::new(), Json(answer)).await.is_err());
        let started = sign_in_start(State(state.clone()), HeaderMap::new()).await.unwrap().0;
        phone.count = 9;
        let credential = phone.sign(&started.options, &state.public_origin, USER_PRESENT);
        let answer = PasskeyAnswer { ceremony: started.ceremony, credential, name: String::new() };
        assert!(sign_in_finish(State(state.clone()), CookieJar::new(), Json(answer)).await.is_err());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn passkeys_are_added_and_removed_but_never_the_last() {
        let (state, data) = workspace("add").await;
        // (The account has the passkey it was made with, `Test device`.)
        let ada = signed_up(&state, "ada", &Device::new(4)).await;
        let mut laptop = Device::new(6);
        async fn add(state: &AppState, ada: &User, device: &Device) -> (PasskeyStart, String) {
            let started = add_start(State(state.clone()), CurrentUser(ada.clone()), HeaderMap::new()).await.unwrap().0;
            let credential = device.create(&started.options, &state.public_origin);
            (started, credential)
        }
        let (started, credential) = add(&state, &ada, &laptop).await;
        let answer = PasskeyAnswer { ceremony: started.ceremony, credential, name: " Laptop\u{7} ".into() };
        let listed = add_finish(State(state.clone()), CurrentUser(ada.clone()), Json(answer)).await.unwrap().0;
        assert_eq!(listed.len(), 2);
        assert!(listed.iter().any(|p| p.name == "Laptop"));
        assert_eq!(sign_in(&state, &mut laptop).await.unwrap().id, ada.id);
        // The same device twice: refused (the options name it among those to leave out, too).
        let (started, credential) = add(&state, &ada, &laptop).await;
        assert!(started.options.contains(&URL_SAFE_NO_PAD.encode(&laptop.id)));
        let answer = PasskeyAnswer { ceremony: started.ceremony, credential, name: "Again".into() };
        assert!(matches!(add_finish(State(state.clone()), CurrentUser(ada.clone()), Json(answer)).await, Err(ApiError::Conflict(_))));
        // Another device, then the others removed; never the last.
        let phone = Device::new(7);
        let (started, credential) = add(&state, &ada, &phone).await;
        let answer = PasskeyAnswer { ceremony: started.ceremony, credential, name: "Phone".into() };
        let mut listed = add_finish(State(state.clone()), CurrentUser(ada.clone()), Json(answer)).await.unwrap().0;
        assert_eq!(listed.len(), 3);
        for name in ["Test device", "Laptop"] {
            let id = listed.iter().find(|p| p.name == name).unwrap().id.clone();
            listed = remove(State(state.clone()), CurrentUser(ada.clone()), Path(id)).await.unwrap().0;
        }
        assert_eq!(listed.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Phone"]);
        let last = remove(State(state.clone()), CurrentUser(ada.clone()), Path(listed[0].id.clone())).await;
        assert!(matches!(last, Err(ApiError::Conflict(_))));
        assert!(sign_in(&state, &mut laptop).await.is_err(), "a removed passkey opens nothing");
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn a_recovery_link_makes_one_new_passkey_and_ends_every_other_session() {
        let (state, data) = workspace("recover").await;
        let ada = signed_up(&state, "ada", &Device::new(4)).await;
        let bo = signed_up(&state, "bo", &Device::new(5)).await;
        let bo_session = crate::auth::open_session(&state, bo.id).await.unwrap();
        // Only a head makes one.
        assert!(make_recovery(State(state.clone()), CurrentUser(bo.clone()), Path(ada.id)).await.is_err());
        let link = make_recovery(State(state.clone()), CurrentUser(ada.clone()), Path(bo.id)).await.unwrap().0;
        let info = recovery_info(State(state.clone()), Path(link.token.clone())).await.unwrap().0;
        assert!(info.valid && info.username == "bo");
        let mut new_phone = Device::new(8);
        let started =
            recover_start(State(state.clone()), HeaderMap::new(), Json(Recover { token: link.token.clone(), answer: None })).await.unwrap().0;
        let credential = new_phone.create(&started.options, &state.public_origin);
        let answer = PasskeyAnswer { ceremony: started.ceremony, credential, name: "New phone".into() };
        let form = Recover { token: link.token.clone(), answer: Some(answer.clone()) };
        let (_, Json(me)) = recover_finish(State(state.clone()), CookieJar::new(), Json(form)).await.unwrap();
        assert_eq!(me.id, bo.id);
        assert!(!crate::auth::session_open(&state.accounts, &token_hash(bo_session.value())).await);
        assert_eq!(sign_in(&state, &mut new_phone).await.unwrap().id, bo.id);
        // Once only.
        assert!(!recovery_info(State(state.clone()), Path(link.token.clone())).await.unwrap().0.valid);
        let again = recover_start(State(state.clone()), HeaderMap::new(), Json(Recover { token: link.token, answer: None })).await;
        assert!(again.is_err());
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn only_an_admin_recovers_someone_with_server_powers_or_in_another_workspace() {
        let two = crate::workspaces::tests::two("recover-guard").await;
        // Ada: admin + head of `first` & `second`.
        // Bo: made non-admin head of `first` only.
        // Cy: member of `second`, joined into `first` as a plain member.
        // Dan: plain member of `first` only.
        // Eve: plain member of `first` only, granted `may_update`.
        let ada = crate::auth::user_by_id(&two.first.db, two.ada.id).await.unwrap().unwrap();
        let bo = crate::access::set_head(&two.first, &two.bo, true).await.unwrap();
        let cy = crate::workspaces::join(&two.first, two.cy.id, polybius_protocol::Role::Member).await.unwrap();
        let dan = signed_up(&two.first, "dan", &Device::new(11)).await;
        let eve = signed_up(&two.first, "eve", &Device::new(12)).await;
        crate::access::set_grant(&two.first, eve.id, crate::access::UPDATE, true, Some(ada.id)).await.unwrap();
        let eve = crate::auth::user_by_id(&two.first.db, eve.id).await.unwrap().unwrap();

        // A non-admin head cannot recover an installation admin, an updater, or someone in a workspace they don't head.
        for (who, target) in [("admin", &ada), ("updater", &eve), ("other-workspace", &cy)] {
            let made = make_recovery(State(two.first.clone()), CurrentUser(bo.clone()), Path(target.id)).await;
            assert!(matches!(made, Err(ApiError::Forbidden(_))), "{who} should be refused: {made:?}");
        }
        // A non-admin head CAN recover a plain member who belongs only to workspaces they head.
        assert!(make_recovery(State(two.first.clone()), CurrentUser(bo.clone()), Path(dan.id)).await.is_ok());

        // `GET /api/parties` exposes the exact same `may_recover` rule for the UI.
        let listed_for_bo = crate::parties::list(State(two.first.clone()), CurrentUser(bo.clone())).await.unwrap().0;
        let bo_can = |id| listed_for_bo.iter().find(|p| p.party == id).unwrap().may_recover;
        assert!(!bo_can(ada.id), "non-admin head must not see Recovery link for admin");
        assert!(!bo_can(eve.id), "non-admin head must not see Recovery link for updater");
        assert!(!bo_can(cy.id), "non-admin head must not see Recovery link for member of unheaded workspace");
        assert!(bo_can(dan.id), "non-admin head should see Recovery link for plain single-workspace member");

        // Once Bo also heads `second`, Bo may recover Cy (who holds no server grants).
        crate::workspaces::join(&two.second, bo.id, polybius_protocol::Role::Head).await.unwrap();
        assert!(make_recovery(State(two.first.clone()), CurrentUser(bo.clone()), Path(cy.id)).await.is_ok());
        let listed_for_bo = crate::parties::list(State(two.first.clone()), CurrentUser(bo.clone())).await.unwrap().0;
        assert!(listed_for_bo.iter().find(|p| p.party == cy.id).unwrap().may_recover);

        // Even if `second` is archived, a non-admin head of `first` who does NOT head `second` cannot recover Cy.
        crate::workspaces::join(&two.second, bo.id, polybius_protocol::Role::Member).await.unwrap();
        two.first
            .accounts
            .conn()
            .await
            .execute("UPDATE workspaces SET archived_at = 1 WHERE id = ?1", [two.second.workspace.id])
            .await
            .unwrap();
        assert!(matches!(
            make_recovery(State(two.first.clone()), CurrentUser(bo.clone()), Path(cy.id)).await,
            Err(ApiError::Forbidden(_))
        ));
        let listed_for_bo = crate::parties::list(State(two.first.clone()), CurrentUser(bo.clone())).await.unwrap().0;
        assert!(!listed_for_bo.iter().find(|p| p.party == cy.id).unwrap().may_recover);
        two.first
            .accounts
            .conn()
            .await
            .execute("UPDATE workspaces SET archived_at = NULL WHERE id = ?1", [two.second.workspace.id])
            .await
            .unwrap();

        // A recovery link pre-issued by non-admin head Bo for plain member Dan is invalidated if Dan later receives a
        // server power, joins a workspace Bo does not head, or if Bo loses head status (checked on start AND finish).
        let link = make_recovery(State(two.first.clone()), CurrentUser(bo.clone()), Path(dan.id)).await.unwrap().0;
        let started =
            recover_start(State(two.first.clone()), HeaderMap::new(), Json(Recover { token: link.token.clone(), answer: None }))
                .await
                .unwrap()
                .0;
        crate::access::set_grant(&two.first, dan.id, crate::access::UPDATE, true, Some(ada.id)).await.unwrap();
        assert!(!recovery_info(State(two.first.clone()), Path(link.token.clone())).await.unwrap().0.valid);
        let cred = Device::new(19).create(&started.options, &two.first.public_origin);
        let finish_after_grant = recover_finish(
            State(two.first.clone()),
            CookieJar::new(),
            Json(Recover {
                token: link.token.clone(),
                answer: Some(PasskeyAnswer { ceremony: started.ceremony, credential: cred, name: "Stolen".into() }),
            }),
        )
        .await;
        assert!(matches!(finish_after_grant, Err(ApiError::Forbidden(_))));
        crate::access::set_grant(&two.first, dan.id, crate::access::UPDATE, false, Some(ada.id)).await.unwrap();

        // Pre-issued link is also invalidated when Dan joins `second` (which Bo does not head).
        let link = make_recovery(State(two.first.clone()), CurrentUser(bo.clone()), Path(dan.id)).await.unwrap().0;
        crate::workspaces::join(&two.second, dan.id, polybius_protocol::Role::Member).await.unwrap();
        assert!(!recovery_info(State(two.first.clone()), Path(link.token.clone())).await.unwrap().0.valid);
        assert!(matches!(
            recover_start(State(two.first.clone()), HeaderMap::new(), Json(Recover { token: link.token, answer: None })).await,
            Err(ApiError::Forbidden(_))
        ));

        // Pre-issued link is also rejected atomically on finish if Bo is demoted from head after `recover_start`.
        let frank = signed_up(&two.first, "frank", &Device::new(13)).await;
        let link = make_recovery(State(two.first.clone()), CurrentUser(bo.clone()), Path(frank.id)).await.unwrap().0;
        let started =
            recover_start(State(two.first.clone()), HeaderMap::new(), Json(Recover { token: link.token.clone(), answer: None }))
                .await
                .unwrap()
                .0;
        crate::access::set_head(&two.first, &bo, false).await.unwrap();
        let cred = Device::new(20).create(&started.options, &two.first.public_origin);
        let finish_after_demote = recover_finish(
            State(two.first.clone()),
            CookieJar::new(),
            Json(Recover {
                token: link.token,
                answer: Some(PasskeyAnswer { ceremony: started.ceremony, credential: cred, name: "Stale".into() }),
            }),
        )
        .await;
        assert!(matches!(finish_after_demote, Err(ApiError::Forbidden(_))));

        // Someone who belongs to no workspace is no non-admin head's to recover, and a link made before stops opening.
        let gina = signed_up(&two.first, "gina", &Device::new(14)).await;
        crate::access::set_head(&two.first, &bo, true).await.unwrap();
        let link = make_recovery(State(two.first.clone()), CurrentUser(bo.clone()), Path(gina.id)).await.unwrap().0;
        let out = "DELETE FROM workspace_members WHERE user_id = ?1";
        two.first.accounts.conn().await.execute(out, [gina.id]).await.unwrap();
        assert!(!recovery_info(State(two.first.clone()), Path(link.token.clone())).await.unwrap().0.valid);
        assert!(matches!(
            make_recovery(State(two.first.clone()), CurrentUser(bo.clone()), Path(gina.id)).await,
            Err(ApiError::Forbidden(_))
        ));
        let listed_for_bo = crate::parties::list(State(two.first.clone()), CurrentUser(bo.clone())).await.unwrap().0;
        assert!(listed_for_bo.iter().find(|p| p.party == gina.id).is_none_or(|p| !p.may_recover));
        let link = make_recovery(State(two.first.clone()), CurrentUser(ada.clone()), Path(gina.id)).await.unwrap().0;
        assert!(recovery_info(State(two.first.clone()), Path(link.token.clone())).await.unwrap().0.valid);
        // A link no one made opens nothing.
        let unmade = "UPDATE recoveries SET created_by = NULL WHERE token_hash = ?1";
        two.first.accounts.conn().await.execute(unmade, [token_hash(&link.token)]).await.unwrap();
        assert!(!recovery_info(State(two.first.clone()), Path(link.token.clone())).await.unwrap().0.valid);
        assert!(matches!(
            recover_start(State(two.first.clone()), HeaderMap::new(), Json(Recover { token: link.token, answer: None })).await,
            Err(ApiError::Forbidden(_))
        ));
        crate::workspaces::join(&two.first, gina.id, polybius_protocol::Role::Member).await.unwrap();

        // An installation admin may recover anyone in the workspace (admin, updater, multi-workspace, or plain).
        for target in [&ada, &bo, &cy, &dan, &eve] {
            assert!(make_recovery(State(two.first.clone()), CurrentUser(ada.clone()), Path(target.id)).await.is_ok());
        }
        let listed_for_ada = crate::parties::list(State(two.first.clone()), CurrentUser(ada.clone())).await.unwrap().0;
        for target in [&ada, &bo, &cy, &dan, &eve] {
            assert!(listed_for_ada.iter().find(|p| p.party == target.id).unwrap().may_recover);
        }
    }
}
