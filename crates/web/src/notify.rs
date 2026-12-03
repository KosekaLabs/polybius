//! Notifications on this device: turning them on and off (through `public/ui/push.js`, the browser's side of Web
//! Push), giving the server this device's subscription again after a sign-in, and opening the conversation a tapped
//! notification came from.

use polybius_protocol::{Id, Kind, Named, PushEndpoint, PushKey, PushSubscription};
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::JsFuture;

use crate::{api, i18n::tr, store::Store};

/// What notifications are on this device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// The browser has none (or an iPhone not running Polybius from the Home Screen).
    Unsupported,
    /// Refused in the browser's settings.
    Blocked,
    Off,
    On,
}

/// Calls a function of `window.polybiusPush` and waits for its promise.
async fn call(name: &str, args: &[JsValue]) -> Result<JsValue, String> {
    let helper = web_sys::window()
        .and_then(|w| js_sys::Reflect::get(&w, &JsValue::from_str("polybiusPush")).ok())
        .filter(JsValue::is_object)
        .ok_or("unsupported")?;
    let function = js_sys::Reflect::get(&helper, &JsValue::from_str(name))
        .ok()
        .and_then(|f| f.dyn_into::<js_sys::Function>().ok())
        .ok_or("unsupported")?;
    let args: js_sys::Array = args.iter().collect();
    let result = function.apply(&helper, &args).map_err(|e| message_of(&e))?;
    match result.dyn_into::<js_sys::Promise>() {
        Ok(promise) => JsFuture::from(promise).await.map_err(|e| message_of(&e)),
        Err(value) => Ok(value),
    }
}

fn message_of(error: &JsValue) -> String {
    js_sys::Reflect::get(error, &JsValue::from_str("message")).ok().and_then(|m| m.as_string()).unwrap_or_default()
}

fn subscription_of(value: &JsValue) -> Option<PushSubscription> {
    let field = |name: &str| js_sys::Reflect::get(value, &JsValue::from_str(name)).ok().and_then(|v| v.as_string());
    Some(PushSubscription { endpoint: field("endpoint")?, p256dh: field("p256dh")?, auth: field("auth")? })
}

/// Whether an iPhone or iPad must first add Polybius to its Home Screen.
pub async fn needs_home_screen() -> bool {
    call("needsHomeScreen", &[]).await.ok().and_then(|v| v.as_bool()).unwrap_or(false)
}

pub async fn status() -> Status {
    match call("status", &[]).await.ok().and_then(|v| v.as_string()).as_deref() {
        Some("on") => Status::On,
        Some("off") => Status::Off,
        Some("blocked") => Status::Blocked,
        _ => Status::Unsupported,
    }
}

/// Asks for permission, subscribes this device and gives the server its subscription.
pub async fn enable() -> Result<(), String> {
    let key = api::get::<PushKey>("/api/push").await.map_err(|e| e.message)?;
    let value = call("enable", &[JsValue::from_str(&key.public_key)]).await.map_err(|e| match e.as_str() {
        "blocked" => tr("Notifications are blocked for Polybius in this browser's settings.").to_owned(),
        "dismissed" => tr("Notifications were not allowed.").to_owned(),
        "no-worker" | "unsupported" => tr("This browser cannot show notifications from Polybius.").to_owned(),
        _ => tr("Notifications could not be turned on. Try again.").to_owned(),
    })?;
    let subscription = subscription_of(&value).ok_or(tr("Notifications could not be turned on. Try again."))?;
    api::post::<()>("/api/push/subscriptions", &subscription).await.map_err(|e| e.message)
}

/// Unsubscribes this device, and tells the server.
pub async fn disable() -> Result<(), String> {
    let endpoint = call("disable", &[]).await.map_err(|_| tr("Notifications could not be turned off.").to_owned())?;
    if let Some(endpoint) = endpoint.as_string() {
        api::delete_with::<()>("/api/push/subscriptions", &PushEndpoint { endpoint }).await.map_err(|e| e.message)?;
    }
    Ok(())
}

/// Gives the server this device's subscription again, if it has one: it may have been made by someone else signed in
/// here before, or forgotten by the server.
pub async fn sync() {
    if let Ok(value) = call("current", &[]).await
        && let Some(subscription) = subscription_of(&value)
    {
        let _ = api::post::<()>("/api/push/subscriptions", &subscription).await;
    }
}

/// What a notification names of `kind` (its conversation, its thread): by its identifier, or, in one shown before
/// identifiers, by its old number (as text in an address, as a number in what the service worker passes on), which
/// names the identifier made from it.
fn named(value: &JsValue, kind: Kind) -> Option<Id> {
    let named = match value.as_string() {
        Some(text) => Named::parse(&text)?,
        #[allow(clippy::cast_possible_truncation)]
        None => Named::Number(value.as_f64().filter(|n| n.fract() == 0.0)? as i64),
    };
    Some(named.id(kind))
}

/// The conversation (and thread) a notification opened the app on (`/?open=…&thread=…`), taken out of the address.
pub fn opened_from_address() -> Option<(Id, Option<Id>)> {
    let window = web_sys::window()?;
    let search = window.location().search().ok()?;
    let params = web_sys::UrlSearchParams::new_with_str(&search).ok()?;
    let channel = named(&JsValue::from_str(&params.get("open")?), Kind::Channel)?;
    let thread = params.get("thread").and_then(|t| named(&JsValue::from_str(&t), Kind::Message));
    if let Ok(history) = window.history() {
        // (The workspace stays named.)
        let kept = crate::api::workspace().map_or_else(|| "/".to_owned(), |w| format!("/?w={}", crate::markdown::encode(&w)));
        let _ = history.replace_state_with_url(&JsValue::NULL, "", Some(&kept));
    }
    Some((channel, thread))
}

/// Opens the conversation of a notification tapped while Polybius was already open (the service worker says which).
pub fn listen_for_taps(store: Store) {
    let Some(container) = web_sys::window().map(|w| w.navigator().service_worker()) else { return };
    let on_message = Closure::<dyn FnMut(web_sys::MessageEvent)>::new(move |e: web_sys::MessageEvent| {
        let data = e.data();
        let field = |name: &str| js_sys::Reflect::get(&data, &JsValue::from_str(name)).ok();
        if field("type").and_then(|t| t.as_string()).as_deref() != Some("open") {
            return;
        }
        let id = |name: &str| field(name).and_then(|v| named(&v, Kind::Channel));
        let thread = field("thread").and_then(|t| named(&t, Kind::Message));
        // A notification from another workspace: the page goes there, on its conversation.
        if let Some(workspace) = field("workspace").and_then(|w| w.as_string())
            && crate::api::workspace().is_some_and(|shown| shown != workspace)
            && let Some(window) = web_sys::window()
        {
            let mut url = format!("/?w={}", crate::markdown::encode(&workspace));
            if let Some(channel) = id("channel") {
                url.push_str(&format!("&open={channel}"));
                if let Some(thread) = thread {
                    url.push_str(&format!("&thread={thread}"));
                }
            }
            let _ = window.location().replace(&url);
            return;
        }
        if let Some(channel) = id("channel").filter(|c| store.channel(*c).is_some()) {
            store.open(channel);
            if let Some(thread) = thread {
                store.open_thread(thread);
            }
        }
    });
    let _ = container.add_event_listener_with_callback("message", on_message.as_ref().unchecked_ref());
    on_message.forget(); // lives as long as the page
}
