//! How many subagents an agent may run at once, in its row of the Agents card (the admin only): a number from 0 to 10,
//! one less or one more a press away, saved at once. The agent is told it at each turn, and Polybius refuses more.

use polybius_protocol::{Id, MAX_SUBAGENTS, SubagentLimit};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{api, i18n::tr, store::Store, ui::icon};

/// The agent `agent`'s limit, with a button for one less and one for one more.
pub fn limit_stepper(store: Store, agent: Id) -> View {
    let max = create_signal(None::<u32>);
    let path = move || format!("/api/agents/{agent}/subagents");
    spawn_local(async move {
        match api::get::<SubagentLimit>(&path()).await {
            Ok(limit) if max.is_alive() => max.set(Some(limit.max)),
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
    // Shown at once, saved; the server's answer (or, if it refuses, what it keeps) follows.
    let set = move |to: u32| {
        let before = max.get_untracked();
        if before == Some(to) || to > MAX_SUBAGENTS {
            return;
        }
        max.set(Some(to));
        spawn_local(async move {
            match api::put::<SubagentLimit>(&path(), &SubagentLimit { max: to }).await {
                Ok(saved) if max.is_alive() => max.set(Some(saved.max)),
                Ok(_) => {}
                Err(e) => {
                    store.fail(e);
                    if max.is_alive() {
                        max.set(before);
                    }
                }
            }
        });
    };
    let less = move |_| {
        if let Some(n) = max.get_untracked().filter(|n| *n > 0) {
            set(n - 1);
        }
    };
    let more = move |_| {
        if let Some(n) = max.get_untracked() {
            set(n + 1);
        }
    };
    let shown = move || max.get().map_or_else(|| "…".to_owned(), |n| n.to_string());
    view! {
        div(class="flex shrink-0 items-center gap-1/2", role="group", aria-label=tr("Subagents at once")) {
            button(r#type="button", class="btn btn-small btn-icon btn-glass", aria-label=tr("One less"), title=tr("One less"), disabled=move || max.get().is_none_or(|n| n == 0), on:click=less) {
                (icon("minus-circle", "h-4 w-4"))
            }
            span(class="w-6 text-center text-sm font-medium tabular-nums", aria-live="polite") { (shown) }
            button(r#type="button", class="btn btn-small btn-icon btn-glass", aria-label=tr("One more"), title=tr("One more"), disabled=move || max.get().is_none_or(|n| n >= MAX_SUBAGENTS), on:click=more) {
                (icon("add-circle", "h-4 w-4"))
            }
        }
    }
}
