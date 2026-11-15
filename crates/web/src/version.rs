//! Which version the web client runs, against the server's. A deploy builds both from one commit, and the client keeps
//! it from its build; the server says its own with the workspace, read each time the live connection opens (so after a
//! deploy's or a rollback's restart), and at `GET /api/version`, asked every few minutes and when the page comes back in
//! front (for a page that stays connected through a change). While the two differ, a small pill at the top says
//! "Polybius was updated", with Reload: it covers nothing of the conversation, cannot be dismissed, and goes once they
//! match, after a reload in practice (what is being written reaches the server first, and survives it). A local build,
//! or a server a deploy did not build, is `dev`, which never counts as a difference.

use std::cell::Cell;

use polybius_protocol::Version;
use sycamore::prelude::*;
use wasm_bindgen::{JsCast, closure::Closure};
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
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

/// Whether a version names a commit: not `dev`, and not unknown.
fn known(version: &str) -> bool {
    let version = version.trim();
    !version.is_empty() && !version.eq_ignore_ascii_case("dev") && !version.eq_ignore_ascii_case("unknown")
}

/// Whether the client should be reloaded: both versions name a commit, and not the same one.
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

/// "Polybius was updated", with Reload, at the top while the client and the server are not the same version.
pub fn pill(store: Store) -> View {
    let outdated = create_selector(move || {
        store.phase.get() == Phase::Ready && store.server_version.with(|server| mismatch(BUILT_FROM, server.as_deref()))
    });
    view! {
        (if outdated.get() {
            view! {
                div(class="glass fixed inset-x-0 top-[calc(env(safe-area-inset-top)+var(--space-1-2))] z-[85] mx-auto flex w-max max-w-[calc(100vw_-_2*var(--space))] items-center gap-1/2 rounded-full py-1/4 pl-1 pr-1/4 text-sm text-text", role="status") {
                    span(class="truncate") { "Polybius was updated" }
                    button(r#type="button", class="btn btn-small btn-primary shrink-0", on:click=|_| {
                        // What is being written reaches the server first (a change waiting its turn goes now, and has
                        // a moment to leave before the page does).
                        crate::drafts::flush_all(true);
                        gloo_timers::callback::Timeout::new(200, || {
                            if let Some(window) = web_sys::window() {
                                let _ = window.location().reload();
                            }
                        })
                        .forget();
                    }) {
                        (icon("restart", "h-4 w-4"))
                        "Reload"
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
