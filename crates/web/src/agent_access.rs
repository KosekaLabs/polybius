//! What the admin lets an agent reach beyond its own folders, in its row of the Agents card (the admin only): the
//! server's graphics cards. Each change is saved at once, and applies from the agent's next piece of work.

use polybius_protocol::{AgentGpu, Id};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{api, store::Store};

/// The agent `agent`'s "Graphics cards" switch, with a word when the server has none.
pub fn gpu_switch(store: Store, agent: Id) -> View {
    let gpu = create_signal(None::<AgentGpu>);
    let path = move || format!("/api/agents/{agent}/gpu");
    spawn_local(async move {
        match api::get::<AgentGpu>(&path()).await {
            Ok(got) if gpu.is_alive() => gpu.set(Some(got)),
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
    // Shown at once, saved; the server's answer (or, if it refuses, what it keeps) follows.
    let set = move |on: bool| {
        let Some(before) = gpu.get_untracked() else { return };
        if before.on == on {
            return;
        }
        gpu.set(Some(AgentGpu { on, ..before }));
        spawn_local(async move {
            match api::put::<AgentGpu>(&path(), &AgentGpu { on, found: before.found }).await {
                Ok(saved) if gpu.is_alive() => gpu.set(Some(saved)),
                Ok(_) => {}
                Err(e) => {
                    store.fail(e);
                    if gpu.is_alive() {
                        gpu.set(Some(before));
                    }
                }
            }
        });
    };
    let label = create_selector(move || {
        store.user(agent).map(|u| format!("{} may use the graphics cards", u.display_name)).unwrap_or_default()
    });
    let none_found = create_selector(move || gpu.with(|g| g.is_some_and(|g| !g.found)));
    let switch = crate::ui::switch(move || gpu.with(|g| g.is_some_and(|g| g.on)), set, move || label.get_clone());
    view! {
        div(class="flex items-center gap-1") {
            (if none_found.get() { view! { span(class="text-xs text-faint") { "None found" } } } else { view! {} })
            (switch)
        }
    }
}
