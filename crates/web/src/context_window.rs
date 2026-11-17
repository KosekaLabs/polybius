//! How large an agent's context window is, in its row of the Agents card (the heads only): automatic (what Claude Code
//! says for its model, else what the model's name says), or 200,000, 500,000 or 1,000,000 tokens, picked from a menu and
//! saved at once. The server rolls the agent's sessions over before the window is full, and applies a change at once.

use polybius_protocol::{CONTEXT_WINDOWS, ContextWindow, Id};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{decimal, tr, trf},
    menu::{Choice, Look, menu},
    store::Store,
};

/// A number of tokens with the language's thousands separator: `1,000,000` in English, `1 000 000` in French.
fn grouped(tokens: u64) -> String {
    // (A language that writes decimals with a comma groups thousands with a narrow space.)
    let separator = if decimal(0.5, 1).contains(',') { '\u{202F}' } else { ',' };
    let digits = tokens.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(separator);
        }
        out.push(c);
    }
    out
}

/// The choices: automatic (what it means now, once known), then each window offered.
fn choices(automatic: u64) -> Vec<Choice<Option<u64>>> {
    let automatic = match automatic {
        0 => tr("Automatic").to_owned(),
        tokens => trf("Automatic ({tokens})", &[("tokens", &grouped(tokens))]),
    };
    std::iter::once(Choice::new(None, automatic))
        .chain(
            CONTEXT_WINDOWS
                .iter()
                .map(|tokens| Choice::new(Some(*tokens), trf("{tokens} tokens", &[("tokens", &grouped(*tokens))]))),
        )
        .collect()
}

/// The agent `agent`'s context window, as a menu.
pub fn window_menu(store: Store, agent: Id) -> View {
    let window = create_signal(None::<Option<u64>>);
    let automatic = create_signal(0_u64);
    let path = move || format!("/api/agents/{agent}/context-window");
    spawn_local(async move {
        match api::get::<ContextWindow>(&path()).await {
            Ok(got) if window.is_alive() => {
                automatic.set(got.automatic);
                window.set(Some(got.tokens));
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
            menu(choices(automatic.get()), move || window.get(), set, look)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_window_offered_has_its_words() {
        let words: Vec<String> = choices(0).into_iter().map(|c| c.label).collect();
        assert_eq!(words, ["Automatic", "200,000 tokens", "500,000 tokens", "1,000,000 tokens"]);
        assert_eq!(choices(1_000_000)[0].label, "Automatic (1,000,000)");
        assert_eq!(choices(0)[0].value, None);
    }
}
