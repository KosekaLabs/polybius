//! Passkeys, the way into Polybius (the server's `passkeys.rs`): signing in with one, making one (at sign-up, with a
//! recovery link, or another for one's account), confirming it is oneself with one (an admin made), and the card in
//! the settings that lists one's passkeys. The browser's side is `public/ui/passkey.js` (WebAuthn, with JSON text).

use polybius_protocol::{Passkey, PasskeyAnswer, PasskeyStart, User};
use sycamore::prelude::*;
use wasm_bindgen::JsValue;
use wasm_bindgen_futures::{JsFuture, spawn_local};

use crate::{
    api::{self, ApiError, ApiResult},
    i18n::{tr, trf},
    store::Store,
};

fn helper() -> Option<JsValue> {
    let window = web_sys::window()?;
    js_sys::Reflect::get(&window, &JsValue::from_str("polybiusPasskey")).ok().filter(JsValue::is_object)
}

fn call(name: &str, arguments: &[JsValue]) -> Option<JsValue> {
    let helper = helper()?;
    let function: js_sys::Function = js_sys::Reflect::get(&helper, &JsValue::from_str(name)).ok()?.into();
    let arguments: js_sys::Array = arguments.iter().collect();
    function.apply(&helper, &arguments).ok()
}

/// Whether this browser can make and use passkeys here (it needs HTTPS).
pub fn supported() -> bool {
    call("supported", &[]).and_then(|v| v.as_bool()).unwrap_or(false)
}

/// What the person is told when the browser did not make or use a passkey, by what it said.
fn browser_problem(error: &JsValue) -> ApiError {
    let name = js_sys::Reflect::get(error, &JsValue::from_str("name")).ok().and_then(|n| n.as_string()).unwrap_or_default();
    web_sys::console::warn_2(&JsValue::from_str("Passkey:"), error);
    let message = match name.as_str() {
        "NotAllowedError" | "AbortError" => tr("No passkey was used: the request was closed, or it took too long."),
        "InvalidStateError" => tr("This device holds a passkey for this account already."),
        "SecurityError" => tr("Passkeys need Polybius opened at its HTTPS address."),
        "NotSupportedError" => tr("This device cannot make a passkey Polybius takes."),
        _ => tr("The passkey did not work here. Try again, or with another device."),
    };
    // (Status 0: the browser's, not the server's.)
    ApiError { status: 0, message: message.into() }
}

async fn ceremony(name: &str, options: &str) -> ApiResult<String> {
    if !supported() {
        return Err(ApiError { status: 0, message: tr("Passkeys need Polybius opened at its HTTPS address, in a recent browser.").into() });
    }
    let promise = call(name, &[JsValue::from_str(options)]).ok_or_else(|| browser_problem(&JsValue::NULL))?;
    let answer = JsFuture::from(js_sys::Promise::from(promise)).await.map_err(|e| browser_problem(&e))?;
    answer.as_string().ok_or_else(|| browser_problem(&JsValue::NULL))
}

/// The name a passkey made here is shown by: the device and the browser, as the browser says them.
pub fn device_name() -> String {
    let agent = web_sys::window().and_then(|w| w.navigator().user_agent().ok()).unwrap_or_default();
    let device = if agent.contains("iPhone") {
        "iPhone"
    } else if agent.contains("iPad") {
        "iPad"
    } else if agent.contains("Android") {
        "Android"
    } else if agent.contains("Mac OS X") {
        "Mac"
    } else if agent.contains("Windows") {
        "Windows"
    } else if agent.contains("CrOS") {
        "Chromebook"
    } else if agent.contains("Linux") {
        "Linux"
    } else {
        tr("This device")
    };
    let browser = if agent.contains("Edg/") {
        "Edge"
    } else if agent.contains("Firefox/") {
        "Firefox"
    } else if agent.contains("Chrome/") || agent.contains("CriOS/") {
        "Chrome"
    } else if agent.contains("Safari/") {
        "Safari"
    } else {
        ""
    };
    if browser.is_empty() { device.to_owned() } else { format!("{device} · {browser}") }
}

/// Makes a passkey with the options a ceremony began with: the answer to give back.
pub async fn make(started: PasskeyStart) -> ApiResult<PasskeyAnswer> {
    let credential = ceremony("create", &started.options).await?;
    Ok(PasskeyAnswer { ceremony: started.ceremony, credential, name: device_name() })
}

/// Signs with a passkey for the options a ceremony began with: the answer to give back.
pub async fn sign(started: PasskeyStart) -> ApiResult<PasskeyAnswer> {
    let credential = ceremony("get", &started.options).await?;
    Ok(PasskeyAnswer { ceremony: started.ceremony, credential, name: String::new() })
}

/// Signs in with a passkey (any the browser holds for this address, or a phone's).
pub async fn sign_in() -> ApiResult<User> {
    let started = api::post::<PasskeyStart>("/api/passkeys/sign-in/start", &()).await?;
    let answer = sign(started).await?;
    api::post::<User>("/api/passkeys/sign-in/finish", &answer).await
}

/// Adds a passkey made here to one's account: one's passkeys then.
pub async fn add() -> ApiResult<Vec<Passkey>> {
    let started = api::post::<PasskeyStart>("/api/me/passkeys/start", &()).await?;
    let answer = make(started).await?;
    api::post::<Vec<Passkey>>("/api/me/passkeys/finish", &answer).await
}

/// One of one's passkeys, confirming it is oneself (an admin made, say).
pub async fn confirm() -> ApiResult<PasskeyAnswer> {
    let started = api::post::<PasskeyStart>("/api/me/passkeys/confirm", &()).await?;
    sign(started).await
}

/// The day a moment fell on, inside a sentence: `today`, `yesterday`, or `Monday 9 November`.
fn day_in_sentence(at: polybius_protocol::Timestamp) -> String {
    let day = crate::time::day(at);
    if day == tr("Today") || day == tr("Yesterday") { day.to_lowercase() } else { day }
}

/// The card in the settings: one's passkeys (each with when it was made and last used), a button to add one made on
/// this device (or a phone's), and each one's to remove it, never the last.
pub fn passkeys_card(store: Store) -> View {
    let keys = create_signal(None::<Vec<Passkey>>);
    let busy = create_signal(false);
    spawn_local(async move {
        match api::get::<Vec<Passkey>>("/api/me/passkeys").await {
            Ok(found) if keys.is_alive() => keys.set(Some(found)),
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
    let add_one = move |_| {
        if busy.get() {
            return;
        }
        busy.set(true);
        spawn_local(async move {
            let result = add().await;
            if !busy.is_alive() {
                return;
            }
            busy.set(false);
            match result {
                Ok(found) => {
                    keys.set(Some(found));
                    store.notice.set(Some(tr("Your passkey is made. You sign in with it from now on.").into()));
                }
                Err(e) => store.fail(e),
            }
        });
    };
    let remove_one = move |key: Passkey| {
        let asked = trf("Remove the passkey {name}? It will no longer open your account.", &[("name", &key.name)]);
        if !web_sys::window().and_then(|w| w.confirm_with_message(&asked).ok()).unwrap_or(false) {
            return;
        }
        spawn_local(async move {
            match api::delete::<Vec<Passkey>>(&format!("/api/me/passkeys/{}", crate::markdown::encode(&key.id))).await {
                Ok(found) if keys.is_alive() => keys.set(Some(found)),
                Ok(_) => {}
                Err(e) => store.fail(e),
            }
        });
    };
    let content = view! {
        div(class="space-y-1") {
            (move || match keys.get_clone() {
                None => view! { p(class="hint") { (tr("Loading…")) } },
                Some(list) if list.is_empty() => view! {
                    p(class="text-sm") { (tr("Your account has no passkey yet: make one now. Once it is made, your password goes, and you sign in with the passkey.")) }
                },
                Some(list) => {
                    let last = list.len() == 1;
                    list.into_iter()
                        .map(|key| {
                            let made = day_in_sentence(key.created_at);
                            let used = key.last_used_at.map(day_in_sentence);
                            let said = match used {
                                Some(used) => trf("Made {made}, last used {used}", &[("made", &made), ("used", &used)]),
                                None => trf("Made {made}", &[("made", &made)]),
                            };
                            let name = key.name.clone();
                            view! {
                                div(class="setting-row") {
                                    div(class="min-w-0") {
                                        p(class="truncate font-medium") { (name) }
                                        p(class="hint mt-0") { (said) }
                                    }
                                    (if last {
                                        view! {}
                                    } else {
                                        let key = key.clone();
                                        view! { button(r#type="button", class="btn", on:click=move |_| remove_one(key.clone())) { (tr("Remove")) } }
                                    })
                                }
                            }
                        })
                        .collect::<Vec<_>>()
                        .into()
                }
            })
            div(class="setting-row") {
                p(class="hint mt-0") { (tr("Add one on each device you use. A phone nearby can make one for a computer, through its QR code.")) }
                button(r#type="button", class="btn btn-primary", disabled=move || busy.get(), on:click=add_one) {
                    (crate::ui::icon("key", "h-[18px] w-[18px]")) (if busy.get() { tr("One moment…") } else { tr("Add a passkey") })
                }
            }
        }
    };
    crate::settings::card(tr("Passkeys"), tr("How you sign in: with your face, your fingerprint or your device's code."), content)
}

/// Over the workspace, for an account from before passkeys (signed in with its password): it makes its passkey now,
/// and its password goes. Where this browser cannot make one (a plain-HTTP address), it says where to, and lets the
/// person go on meanwhile.
#[component]
pub fn MakePasskey() -> View {
    let store = use_context::<Store>();
    let needed = create_signal(false);
    let busy = create_signal(false);
    let problem = create_signal(None::<String>);
    spawn_local(async move {
        if let Ok(list) = api::get::<Vec<Passkey>>("/api/me/passkeys").await
            && list.is_empty()
            && needed.is_alive()
        {
            needed.set(true);
        }
    });
    let can = supported();
    let make_one = move |_| {
        if busy.get() {
            return;
        }
        busy.set(true);
        problem.set(None);
        spawn_local(async move {
            let result = add().await;
            if !busy.is_alive() {
                return;
            }
            busy.set(false);
            match result {
                Ok(_) => {
                    needed.set(false);
                    store.notice.set(Some(tr("Your passkey is made, and your password is gone. You sign in with the passkey from now on.").into()));
                }
                Err(e) => problem.set(Some(e.message)),
            }
        });
    };
    view! {
        (move || if needed.get() {
            view! {
                div(class="fixed inset-0 z-[90] grid place-items-center overflow-y-auto bg-[rgb(0_0_0/0.25)] p-[var(--space)] backdrop-blur-md", role="dialog", aria-modal="true") {
                    div(class="glass pane spawn w-full max-w-sm space-y-2 p-2 sm:p-3") {
                        span(class="glass-chip grid h-12 w-12 place-items-center rounded-full") { (crate::ui::icon("key", "h-6 w-6")) }
                        h2(class="text-2xl font-semibold tracking-tight") { (tr("Make your passkey")) }
                        p(class="text-sm text-muted") {
                            (tr("Polybius now signs in with passkeys only: your face, your fingerprint or your device's code, and nothing to remember. Once yours is made, your password goes."))
                        }
                        (match problem.get_clone() {
                            Some(text) => view! { p(class="rounded bg-[var(--record-soft)] px-2 py-1 text-sm text-record") { (text) } },
                            None => view! {},
                        })
                        (if can {
                            view! {
                                button(r#type="button", class="btn btn-primary h-11 w-full", disabled=move || busy.get(), on:click=make_one) {
                                    (crate::ui::icon("key", "h-[18px] w-[18px]")) (if busy.get() { tr("One moment…") } else { tr("Make my passkey") })
                                }
                                // (Should it fail here, the person is not locked out of their workspace meanwhile.)
                                (if problem.with(Option::is_some) {
                                    view! { button(r#type="button", class="btn w-full", on:click=move |_| needed.set(false)) { (tr("Not now")) } }
                                } else {
                                    view! {}
                                })
                            }
                        } else {
                            view! {
                                p(class="text-sm") { (tr("This page cannot make one: open Polybius at its HTTPS address to make it.")) }
                                button(r#type="button", class="btn w-full", on:click=move |_| needed.set(false)) { (tr("Not now")) }
                            }
                        })
                    }
                }
            }
        } else {
            view! {}
        })
    }
}
