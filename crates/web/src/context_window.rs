//! How large an agent's context window is, in its row of the Agents card (the heads only): automatic (what Claude Code
//! says for its model, else what the model's name says), or chosen: any number of thousands of tokens from 100K to 1M,
//! typed, or 50K less or more a press away (said shortly, `i18n::compact`). Saved at once. The server rolls the
//! agent's sessions over before the window is full, and applies a change at once.
//!
//! Beside it, where its sessions roll over once idle (`idle_stepper`): any number of thousands of tokens from 100K to
//! 1M (250K until a head sets it), typed, or 50K less or more a press away.

use polybius_protocol::{
    CONTEXT_WINDOW_STEP, ContextWindow, Id, IdleRollover, MAX_CONTEXT_WINDOW, MAX_IDLE_ROLLOVER, MIN_CONTEXT_WINDOW,
    MIN_IDLE_ROLLOVER,
};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{compact, tr, trf},
    menu::{Choice, Look, menu},
    store::Store,
    ui::icon,
};

/// The menu's choices: automatic (what it means now, once known), or a window chosen.
fn choices(automatic: u64) -> Vec<Choice<bool>> {
    let automatic = match automatic {
        0 => tr("Automatic").to_owned(),
        tokens => trf("Automatic ({tokens})", &[("tokens", &compact(tokens))]),
    };
    vec![Choice::new(false, automatic), Choice::new(true, tr("Chosen"))]
}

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

/// The agent `agent`'s context window: the menu, and the window chosen beside it.
pub fn window_menu(store: Store, agent: Id) -> View {
    let window = create_signal(None::<Option<u64>>);
    let automatic = create_signal(0_u64);
    // What the field shows: the window chosen, or what is being typed until it is saved.
    let typed = create_signal(String::new());
    let path = move || format!("/api/agents/{agent}/context-window");
    spawn_local(async move {
        match api::get::<ContextWindow>(&path()).await {
            Ok(got) if window.is_alive() => {
                window.set(Some(got.tokens));
                automatic.set(got.automatic);
                typed.set(got.tokens.map(in_thousands).unwrap_or_default());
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
    // Choosing starts from what automatic means now (the largest window, while it is not known).
    let pick = move |chosen: bool| match chosen {
        false => set(None),
        true if window.get_untracked().flatten().is_none() => {
            let from = match automatic.get_untracked() {
                0 => MAX_CONTEXT_WINDOW,
                tokens => tokens,
            };
            set(Some(within(from)));
        }
        true => {}
    };
    let chosen = move || window.get().flatten();
    let step = move |up: bool| {
        if let Some(tokens) = window.get_untracked().flatten() {
            set(Some(stepped(tokens, up)));
        }
    };
    // A window typed is saved when the field is left or Enter is pressed; anything else puts the window back.
    let typed_in = move |_| match typed_window(&typed.get_clone_untracked()) {
        Some(tokens) => set(Some(tokens)),
        None => typed.set(window.get_untracked().flatten().map(in_thousands).unwrap_or_default()),
    };
    // (The menu is built again only when what automatic means is known, never as the choice changes.)
    view! {
        div(class="flex shrink-0 flex-wrap items-center justify-end gap-1") {
            (move || {
                let look = Look { name: tr("Context window"), icon: Some("brain"), placeholder: "…", class: "" };
                menu(choices(automatic.get()), move || window.get().map(|w| w.is_some()), pick, look)
            })
            (move || if chosen().is_some() {
                view! {
                    div(class="flex items-center gap-1/2", role="group", aria-label=tr("Context window, in thousands of tokens")) {
                        button(r#type="button", class="btn btn-small btn-icon btn-glass", aria-label=tr("50K less"), title=tr("50K less"), disabled=move || chosen().is_none_or(|t| t <= MIN_CONTEXT_WINDOW), on:click=move |_| step(false)) {
                            (icon("minus-circle", "h-4 w-4"))
                        }
                        input(class="field w-16 px-1 text-center tabular-nums", r#type="text", inputmode="numeric", aria-label=tr("Context window, in thousands of tokens"), title=trf("From {min} to {max}", &[("min", &compact(MIN_CONTEXT_WINDOW)), ("max", &compact(MAX_CONTEXT_WINDOW))]), bind:value=typed, on:change=typed_in)
                        span(class="text-sm text-muted") { (tr("K")) }
                        button(r#type="button", class="btn btn-small btn-icon btn-glass", aria-label=tr("50K more"), title=tr("50K more"), disabled=move || chosen().is_none_or(|t| t >= MAX_CONTEXT_WINDOW), on:click=move |_| step(true)) {
                            (icon("add-circle", "h-4 w-4"))
                        }
                    }
                }
            } else {
                view! {}
            })
        }
    }
}

/// Where the agent `agent`'s sessions roll over once idle, in thousands of tokens: a field between 50K less and more.
pub fn idle_stepper(store: Store, agent: Id) -> View {
    let mark = create_signal(None::<u64>);
    // What the field shows: the mark, or what is being typed until it is saved.
    let typed = create_signal(String::new());
    let path = move || format!("/api/agents/{agent}/idle-rollover");
    let within = |tokens: u64| tokens.clamp(MIN_IDLE_ROLLOVER, MAX_IDLE_ROLLOVER);
    spawn_local(async move {
        match api::get::<IdleRollover>(&path()).await {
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
            match api::put::<IdleRollover>(&path(), &IdleRollover { tokens }).await {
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
    let typed_in = move |_| match typed_window(&typed.get_clone_untracked()) {
        Some(tokens) => set(within(tokens)),
        None => typed.set(mark.get_untracked().map(in_thousands).unwrap_or_default()),
    };
    let label = tr("Rolls over once idle, in thousands of tokens");
    view! {
        div(class="flex shrink-0 items-center gap-1/2", role="group", aria-label=label) {
            button(r#type="button", class="btn btn-small btn-icon btn-glass", aria-label=tr("50K less"), title=tr("50K less"), disabled=move || mark.get().is_none_or(|t| t <= MIN_IDLE_ROLLOVER), on:click=move |_| step(false)) {
                (icon("minus-circle", "h-4 w-4"))
            }
            input(class="field w-16 px-1 text-center tabular-nums", r#type="text", inputmode="numeric", aria-label=label, title=trf("From {min} to {max}", &[("min", &compact(MIN_IDLE_ROLLOVER)), ("max", &compact(MAX_IDLE_ROLLOVER))]), disabled=move || mark.get().is_none(), bind:value=typed, on:change=typed_in)
            span(class="text-sm text-muted") { (tr("K")) }
            button(r#type="button", class="btn btn-small btn-icon btn-glass", aria-label=tr("50K more"), title=tr("50K more"), disabled=move || mark.get().is_none_or(|t| t >= MAX_IDLE_ROLLOVER), on:click=move |_| step(true)) {
                (icon("add-circle", "h-4 w-4"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_menu_says_automatic_or_chosen() {
        let words = |automatic| choices(automatic).into_iter().map(|c| c.label).collect::<Vec<String>>();
        assert_eq!(words(0), ["Automatic", "Chosen"]);
        assert_eq!(words(1_000_000), ["Automatic (1M)", "Chosen"]);
        assert_eq!(choices(0)[0].value, false);
    }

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
