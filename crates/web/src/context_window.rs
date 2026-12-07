//! How large an agent's context window is, in its row of the Agents card (the heads only): always a number, any number
//! of thousands of tokens from 100K to 1M, typed, or 50K less or more a press away (said shortly, `i18n::compact`);
//! never "automatic" (2026-11-22). An agent whose window was left automatic shows what that meant (what Claude
//! Code says for its model, else the largest), and it is saved so, chosen. Saved at once. The agent's harness
//! compacts its sessions before the window is full, and the server applies a change at once.
//!
//! Beside it, past how much context its sessions are compacted (`idle_stepper`): any number of thousands of tokens from
//! 100K to 1M (until a head sets it, its harness's: 128K for Antigravity, 256K for Claude Code, 250K for the others), typed, or 50K less or more a press away.

use polybius_protocol::{
    CONTEXT_WINDOW_STEP, ContextWindow, Id, IdleCompact, MAX_CONTEXT_WINDOW, MAX_IDLE_COMPACT, MIN_CONTEXT_WINDOW,
    MIN_IDLE_COMPACT,
};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{compact, tr, trf},
    store::Store,
    ui::icon,
};

/// A window within what may be set, from any number of tokens.
fn within(tokens: u64) -> u64 {
    tokens.clamp(MIN_CONTEXT_WINDOW, MAX_CONTEXT_WINDOW)
}

/// The window typed, in thousands of tokens ("370", "370K", "1M", "0.5M"), within what may be set; none if it is not a
/// number.
fn typed_window(typed: &str) -> Option<u64> {
    let typed = typed.trim().to_ascii_lowercase().replace(',', ".");
    let (number, unit) = match typed.strip_suffix('m') {
        Some(number) => (number.to_owned(), 1_000_000.0),
        None => (typed.strip_suffix('k').unwrap_or(&typed).to_owned(), 1_000.0),
    };
    let value = number.trim().parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.0)?;
    Some(within(((value * unit / 1_000.0).round() as u64) * 1_000))
}

/// The window a step up or down from `tokens`, on the steps (370K goes to 400K or 350K), within what may be set.
fn stepped(tokens: u64, up: bool) -> u64 {
    let below = tokens.saturating_sub(1) / CONTEXT_WINDOW_STEP * CONTEXT_WINDOW_STEP;
    within(if up { (tokens / CONTEXT_WINDOW_STEP + 1) * CONTEXT_WINDOW_STEP } else { below })
}

/// The field's words for a window: its thousands of tokens.
fn in_thousands(tokens: u64) -> String {
    (tokens / 1_000).to_string()
}

/// The agent `agent`'s context window: its thousands of tokens, a step less or more beside them.
pub fn window_menu(store: Store, agent: Id) -> View {
    let window = create_signal(None::<Option<u64>>);
    let automatic = create_signal(0_u64);
    let choose_automatic = create_signal(false);
    // What the field shows: the window chosen, or what is being typed until it is saved.
    let typed = create_signal(String::new());
    let path = move || format!("/api/agents/{agent}/context-window");
    spawn_local(async move {
        match api::get::<ContextWindow>(&path()).await {
            Ok(got) if window.is_alive() => {
                window.set(Some(got.tokens));
                automatic.set(got.automatic);
                typed.set(got.tokens.map(in_thousands).unwrap_or_default());
                // (Left automatic: what that means now becomes its window, chosen.)
                if got.tokens.is_none() {
                    choose_automatic.set(true);
                }
            }
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
    // Shown at once, saved; the server's answer (or, if it refuses, what it keeps) follows.
    let set = move |tokens: Option<u64>| {
        let before = window.get_untracked();
        let shown = move |tokens: Option<u64>| {
            if let Some(tokens) = tokens {
                typed.set(in_thousands(tokens));
            }
        };
        shown(tokens);
        if before == Some(tokens) {
            return;
        }
        window.set(Some(tokens));
        spawn_local(async move {
            match api::put::<ContextWindow>(&path(), &ContextWindow { tokens, automatic: 0 }).await {
                Ok(saved) if window.is_alive() => {
                    window.set(Some(saved.tokens));
                    shown(saved.tokens);
                }
                Ok(_) => {}
                Err(e) => {
                    store.fail(e);
                    if window.is_alive() {
                        window.set(before);
                        shown(before.flatten());
                    }
                }
            }
        });
    };
    create_effect(move || {
        if choose_automatic.get() {
            let from = match automatic.get_untracked() {
                0 => MAX_CONTEXT_WINDOW,
                tokens => tokens,
            };
            set(Some(within(from)));
        }
    });
    let chosen = move || window.get().flatten();
    let step = move |up: bool| {
        if let Some(tokens) = window.get_untracked().flatten() {
            set(Some(stepped(tokens, up)));
        }
    };
    // A window typed is saved when the field is left or Enter is pressed; anything else puts the window back.
    let typed_in = move |()| match typed_window(&typed.get_clone_untracked()) {
        Some(tokens) => set(Some(tokens)),
        None => typed.set(window.get_untracked().flatten().map(in_thousands).unwrap_or_default()),
    };
    view! {
        div(class="flex shrink-0 flex-wrap items-center justify-end gap-1") {
            (move || if chosen().is_some() {
                view! {
                    div(class="flex items-center gap-1") {
                        span(class="inline-flex items-center text-sm text-muted", title=tr("Context window")) {
                            (icon("brain", "h-4 w-4"))
                        }
                        (crate::ui::stepper(
                            tr("Context window, in thousands of tokens").into(),
                            Some(trf("From {min} to {max}", &[("min", &compact(MIN_CONTEXT_WINDOW)), ("max", &compact(MAX_CONTEXT_WINDOW))])),
                            Some(tr("K").into()),
                            (tr("50K more").into(), tr("50K less").into()),
                            typed,
                            || false,
                            move |up| chosen().is_some_and(|t| if up { t < MAX_CONTEXT_WINDOW } else { t > MIN_CONTEXT_WINDOW }),
                            step,
                            move || typed_in(()),
                        ))
                    }
                }
            } else {
                view! {}
            })
        }
    }
}

/// Past how much context the agent `agent`'s sessions are compacted, in thousands of tokens: a field between 50K less
/// and more.
pub fn idle_stepper(store: Store, agent: Id) -> View {
    let mark = create_signal(None::<u64>);
    // What the field shows: the mark, or what is being typed until it is saved.
    let typed = create_signal(String::new());
    let path = move || format!("/api/agents/{agent}/idle-compact");
    let within = |tokens: u64| tokens.clamp(MIN_IDLE_COMPACT, MAX_IDLE_COMPACT);
    spawn_local(async move {
        match api::get::<IdleCompact>(&path()).await {
            Ok(got) if mark.is_alive() => {
                mark.set(Some(got.tokens));
                typed.set(in_thousands(got.tokens));
            }
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
    // Shown at once, saved; the server's answer (or, if it refuses, what it keeps) follows.
    let set = move |tokens: u64| {
        let before = mark.get_untracked();
        typed.set(in_thousands(tokens));
        if before == Some(tokens) {
            return;
        }
        mark.set(Some(tokens));
        spawn_local(async move {
            match api::put::<IdleCompact>(&path(), &IdleCompact { tokens }).await {
                Ok(saved) if mark.is_alive() => {
                    mark.set(Some(saved.tokens));
                    typed.set(in_thousands(saved.tokens));
                }
                Ok(_) => {}
                Err(e) => {
                    store.fail(e);
                    if mark.is_alive() {
                        mark.set(before);
                        typed.set(before.map(in_thousands).unwrap_or_default());
                    }
                }
            }
        });
    };
    let step = move |up: bool| {
        if let Some(tokens) = mark.get_untracked() {
            set(within(stepped(tokens, up)));
        }
    };
    // A mark typed is saved when the field is left or Enter is pressed; anything else puts the mark back.
    let typed_in = move |()| match typed_window(&typed.get_clone_untracked()) {
        Some(tokens) => set(within(tokens)),
        None => typed.set(mark.get_untracked().map(in_thousands).unwrap_or_default()),
    };
    let label = tr("Compacted past, in thousands of tokens");
    view! {
        (crate::ui::stepper(
            label.into(),
            Some(trf("From {min} to {max}", &[("min", &compact(MIN_IDLE_COMPACT)), ("max", &compact(MAX_IDLE_COMPACT))])),
            Some(tr("K").into()),
            (tr("50K more").into(), tr("50K less").into()),
            typed,
            move || mark.get().is_none(),
            move |up| mark.get().is_some_and(|t| if up { t < MAX_IDLE_COMPACT } else { t > MIN_IDLE_COMPACT }),
            step,
            move || typed_in(()),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_window_from_100k_to_1m_may_be_typed() {
        assert_eq!(typed_window("370"), Some(370_000));
        assert_eq!(typed_window(" 370K "), Some(370_000));
        assert_eq!(typed_window("0.5M"), Some(500_000));
        assert_eq!(typed_window("1m"), Some(1_000_000));
        assert_eq!(typed_window("2,5"), Some(100_000), "within what may be set");
        assert_eq!(typed_window("4000"), Some(1_000_000));
        assert_eq!(typed_window("123.4"), Some(123_000));
        assert_eq!(typed_window("abc"), None);
        assert_eq!(typed_window(""), None);
        assert_eq!(typed_window("-5"), None);
        assert_eq!(in_thousands(370_000), "370");
    }

    #[test]
    fn a_step_lands_on_the_steps() {
        assert_eq!((stepped(370_000, true), stepped(370_000, false)), (400_000, 350_000));
        assert_eq!((stepped(400_000, true), stepped(400_000, false)), (450_000, 350_000));
        assert_eq!((stepped(100_000, false), stepped(1_000_000, true)), (100_000, 1_000_000));
    }
}
