//! How large an agent's context window is, in its row of the Agents card (the heads only): automatic (what Claude Code
//! says for its model, else what the model's name says), or 250K, 500K or 1M tokens (said shortly, `i18n::compact`),
//! picked from a menu and saved at once (a window kept from before that is no longer offered shows as itself). The server rolls the agent's sessions over before the window is full, and
//! applies a change at once.

use polybius_protocol::{CONTEXT_WINDOWS, ContextWindow, Id};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{compact, tr, trf},
    menu::{Choice, Look, menu},
    store::Store,
};

/// The choices: automatic (what it means now, once known), then each window offered, and the one kept if it no longer
/// is (set before the windows offered changed, or through the API).
fn choices(automatic: u64, kept: Option<u64>) -> Vec<Choice<Option<u64>>> {
    let automatic = match automatic {
        0 => tr("Automatic").to_owned(),
        tokens => trf("Automatic ({tokens})", &[("tokens", &compact(tokens))]),
    };
    std::iter::once(Choice::new(None, automatic))
        .chain(windows(kept).into_iter().map(|tokens| Choice::new(Some(tokens), compact(tokens))))
        .collect()
}

/// The windows to offer, smallest first: those of the settings, and `kept` if it is not one of them.
fn windows(kept: Option<u64>) -> Vec<u64> {
    let mut windows = CONTEXT_WINDOWS.to_vec();
    if let Some(kept) = kept.filter(|k| !windows.contains(k)) {
        windows.push(kept);
        windows.sort_unstable();
    }
    windows
}

/// The agent `agent`'s context window, as a menu.
pub fn window_menu(store: Store, agent: Id) -> View {
    let window = create_signal(None::<Option<u64>>);
    let automatic = create_signal(0_u64);
    let path = move || format!("/api/agents/{agent}/context-window");
    spawn_local(async move {
        match api::get::<ContextWindow>(&path()).await {
            Ok(got) if window.is_alive() => {
                window.set(Some(got.tokens));
                automatic.set(got.automatic);
            }
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
    // Shown at once, saved; the server's answer (or, if it refuses, what it keeps) follows.
    let set = move |tokens: Option<u64>| {
        let before = window.get_untracked();
        if before == Some(tokens) {
            return;
        }
        window.set(Some(tokens));
        spawn_local(async move {
            match api::put::<ContextWindow>(&path(), &ContextWindow { tokens, automatic: 0 }).await {
                Ok(saved) if window.is_alive() => window.set(Some(saved.tokens)),
                Ok(_) => {}
                Err(e) => {
                    store.fail(e);
                    if window.is_alive() {
                        window.set(before);
                    }
                }
            }
        });
    };
    // (Built again only when what automatic means is known, never as the choice changes.)
    view! {
        (move || {
            let look = Look { name: tr("Context window"), icon: Some("brain"), placeholder: "…", class: "" };
            let kept = window.get_untracked().flatten();
            menu(choices(automatic.get(), kept), move || window.get(), set, look)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_window_offered_has_its_words() {
        let words = |kept| choices(0, kept).into_iter().map(|c| c.label).collect::<Vec<String>>();
        assert_eq!(words(None), ["Automatic", "250K", "500K", "1M"]);
        assert_eq!(words(Some(500_000)), ["Automatic", "250K", "500K", "1M"]);
        // A window kept from before, no longer offered, is still shown, in its place.
        assert_eq!(words(Some(200_000)), ["Automatic", "200K", "250K", "500K", "1M"]);
        assert_eq!(choices(1_000_000, None)[0].label, "Automatic (1M)");
        assert_eq!(choices(0, None)[0].value, None);
    }
}
