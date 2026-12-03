//! How many subagents an agent may run at once, in its row of the Agents card (the admin only): a number from 1 (each
//! task is reviewed by a subagent before it is closed), with no upper limit, typed or stepped (`ui::stepper`), saved at
//! once. The agent is told it at each turn, and Polybius refuses more.

use polybius_protocol::{OldId, MIN_SUBAGENTS, SubagentLimit};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{api, i18n::tr, store::Store};

/// The agent `agent`'s limit, a number that steps by one.
pub fn limit_stepper(store: Store, agent: OldId) -> View {
    let max = create_signal(None::<u32>);
    // What the field shows: the limit, or what is being typed until it is saved.
    let typed = create_signal(String::new());
    let path = move || format!("/api/agents/{agent}/subagents");
    spawn_local(async move {
        match api::get::<SubagentLimit>(&path()).await {
            Ok(limit) if max.is_alive() => {
                max.set(Some(limit.max));
                typed.set(limit.max.to_string());
            }
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
    // Shown at once, saved; the server's answer (or, if it refuses, what it keeps) follows.
    let set = move |to: u32| {
        let before = max.get_untracked();
        if before == Some(to) {
            return;
        }
        max.set(Some(to));
        typed.set(to.to_string());
        spawn_local(async move {
            match api::put::<SubagentLimit>(&path(), &SubagentLimit { max: to }).await {
                Ok(saved) if max.is_alive() => {
                    max.set(Some(saved.max));
                    typed.set(saved.max.to_string());
                }
                Ok(_) => {}
                Err(e) => {
                    store.fail(e);
                    if max.is_alive() {
                        max.set(before);
                        typed.set(before.map(|n| n.to_string()).unwrap_or_default());
                    }
                }
            }
        });
    };
    let step = move |up: bool| match max.get_untracked() {
        Some(n) if up && n < u32::MAX => set(n + 1),
        Some(n) if !up && n > MIN_SUBAGENTS => set(n - 1),
        _ => {}
    };
    // A number typed in the field is saved when it is left or Enter is pressed; anything else puts the limit back.
    let typed_in = move |()| match typed.get_clone_untracked().trim().parse::<u32>() {
        Ok(n) => set(n.max(MIN_SUBAGENTS)),
        Err(_) => typed.set(max.get_untracked().map(|n| n.to_string()).unwrap_or_default()),
    };
    view! {
        (crate::ui::stepper(
            tr("Subagents at once").into(),
            None,
            None,
            (tr("One more").into(), tr("One less").into()),
            typed,
            move || max.get().is_none(),
            move |up| max.get().is_some_and(|n| if up { n < u32::MAX } else { n > MIN_SUBAGENTS }),
            step,
            move || typed_in(()),
        ))
    }
}
