//! Which version the web client runs, against the one the server serves. A deploy builds both from one commit and puts
//! them in place together, at its restart; the client keeps the commit from its build, and the server says the commit
//! of the web client it serves (as the deploy stamped it) with the workspace, read each time the live connection opens
//! (so after a deploy's or a rollback's restart), and at `GET /api/version`, asked every few minutes and when the page
//! comes back in front (for a page that stays connected through a change). So the two differ only when a reload brings
//! the client the server serves. While they do, a small pill at the top says "Polybius was updated", with Reload: it
//! covers nothing of the conversation, sits as far from the top of the window as the sidebar does, cannot be dismissed,
//! and goes once they match, after a reload in practice (what is being written reaches the server first, and survives
//! it). A local build, or a client a deploy did not build, is `dev`, which never counts as a difference.

use std::cell::Cell;

use futures_util::future::select;
use polybius_protocol::Version;
use sycamore::prelude::*;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::{JsFuture, spawn_local};

use crate::{
    api,
    i18n::tr,
    store::{Phase, Store},
    ui::icon,
};

/// The commit this client was built from (a deploy's build says it), else `dev`.
pub const BUILT_FROM: &str = match option_env!("POLYBIUS_COMMIT") {
    Some(commit) => commit,
    None => "dev",
};

/// How often the server's version is asked, besides when the live connection opens, in milliseconds.
const CHECK_MS: u32 = 5 * 60 * 1000;
/// How long a reload waits for the service worker to update, at most, in milliseconds.
const UPDATE_MS: u32 = 3000;

/// Whether a version names a commit: not `dev`, and not unknown.
fn known(version: &str) -> bool {
    let version = version.trim();
    !version.is_empty() && !version.eq_ignore_ascii_case("dev") && !version.eq_ignore_ascii_case("unknown")
}

/// Whether the client should be reloaded: both versions (this client's, and the one the server serves) name a commit,
/// and not the same one.
pub fn mismatch(client: &str, server: Option<&str>) -> bool {
    match server {
        Some(server) if known(client) && known(server) => !client.trim().eq_ignore_ascii_case(server.trim()),
        _ => false,
    }
}

/// Asks the server's version every few minutes, and whenever the page comes back in front (started once).
pub fn watch(store: Store) {
    thread_local!(static WATCHING: Cell<bool> = const { Cell::new(false) });
    if WATCHING.with(|w| w.replace(true)) {
        return;
    }
    let ask = move || {
        if store.phase.get_untracked() != Phase::Ready {
            return;
        }
        spawn_local(async move {
            if let Ok(Version { commit }) = api::get::<Version>("/api/version").await {
                store.server_version.set(Some(commit));
            }
        });
    };
    gloo_timers::callback::Interval::new(CHECK_MS, ask).forget();
    let Some(document) = web_sys::window().and_then(|w| w.document()) else { return };
    let on_change = Closure::<dyn FnMut()>::new(move || {
        if web_sys::window().and_then(|w| w.document()).is_some_and(|d| !d.hidden()) {
            ask();
        }
    });
    let _ = document.add_event_listener_with_callback("visibilitychange", on_change.as_ref().unchecked_ref());
    on_change.forget(); // lives as long as the page
}

/// Reloads the page, past every cache: the service worker is asked to update first (a new one takes over at once, and
/// it keeps no copies), then the page is asked again (the server has it checked each time). A browser without a
/// service worker just reloads.
fn reload() {
    spawn_local(async {
        let Some(window) = web_sys::window() else { return };
        let there = |value: &JsValue| !value.is_undefined() && !value.is_null();
        let get = |on: &JsValue, name: &str| js_sys::Reflect::get(on, &JsValue::from_str(name)).ok().filter(there);
        // (Looked up, not called blindly: an insecure page has no service workers.)
        let call = |on: &JsValue, name: &str| {
            let method = get(on, name)?.dyn_into::<js_sys::Function>().ok()?;
            method.call0(on).ok()?.dyn_into::<js_sys::Promise>().ok()
        };
        let updated = async {
            let registration = match get(&window.navigator(), "serviceWorker").and_then(|c| call(&c, "getRegistration")) {
                Some(asked) => JsFuture::from(asked).await.ok().filter(there),
                None => None,
            };
            if let Some(update) = registration.and_then(|r| call(&r, "update")) {
                let _ = JsFuture::from(update).await;
            }
        };
        let _ = select(Box::pin(updated), Box::pin(gloo_timers::future::TimeoutFuture::new(UPDATE_MS))).await;
        let _ = window.location().reload();
    });
}

/// "Polybius was updated", with Reload, at the top while this client is not the one the server serves.
pub fn pill(store: Store) -> View {
    let outdated = create_selector(move || {
        store.phase.get() == Phase::Ready && store.server_version.with(|server| mismatch(BUILT_FROM, server.as_deref()))
    });
    view! {
        (if outdated.get() {
            view! {
                // (As far from the top of the window as the sidebar, the phone's safe area added the same way.)
                div(class="update-pill glass spawn fixed inset-x-0 top-[calc(var(--space)+env(safe-area-inset-top,0px))] z-[85] mx-auto flex w-max max-w-[calc(100vw_-_2*var(--space))] items-center gap-1/2 rounded-full py-1/4 pl-1 pr-1/4 text-sm text-text", role="status") {
                    span(class="truncate") { (tr("Polybius was updated")) }
                    button(r#type="button", class="btn btn-small btn-primary shrink-0", on:click=|_| {
                        // What is being written reaches the server first (a change waiting its turn goes now, and has
                        // a moment to leave before the page does).
                        crate::drafts::flush_all(true);
                        gloo_timers::callback::Timeout::new(200, reload).forget();
                    }) {
                        (icon("restart", "h-4 w-4"))
                        (tr("Reload"))
                    }
                }
            }
        } else {
            view! {}
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: &str = "0123456789abcdef0123456789abcdef01234567";
    const TWO: &str = "89abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn only_two_known_commits_that_differ_ask_for_a_reload() {
        assert!(mismatch(ONE, Some(TWO)));
        assert!(!mismatch(ONE, Some(ONE)));
        assert!(!mismatch(ONE, Some(&ONE.to_uppercase())));
        // The served client's commit as its stamp names it, a line of its own.
        assert!(!mismatch(ONE, Some(&format!("{ONE}\n"))));
        assert!(mismatch(ONE, Some(&format!("{TWO}\n"))));
        // `dev` or unknown on either side: no false alarm.
        assert!(!mismatch("dev", Some(TWO)));
        assert!(!mismatch(ONE, Some("dev")));
        assert!(!mismatch(ONE, Some("DEV")));
        assert!(!mismatch(ONE, Some("")));
        assert!(!mismatch(ONE, Some("unknown")));
        assert!(!mismatch(ONE, None));
        assert!(!mismatch("", Some(TWO)));
        assert!(!mismatch("dev", Some("dev")));
    }

    #[test]
    fn a_local_build_is_dev() {
        // (A test is not built by a deploy.)
        assert_eq!(BUILT_FROM, "dev");
        assert!(!mismatch(BUILT_FROM, Some(TWO)));
    }
}
