//! Whether an agent is told when someone comes back online, in its row of the Agents card: a switch, on until turned
//! off, saved at once. The server tells it of a person back after 10 minutes or more offline, at most once an hour
//! each, in its direct conversation with them, for the agent alone.

use polybius_protocol::{AgentWake, Id};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{api, i18n::trf, store::Store};

/// The agent `agent`'s "Tell it when someone comes back online" switch.
pub fn wake_switch(store: Store, agent: Id) -> View {
    let wake = create_signal(None::<AgentWake>);
    let path = move || format!("/api/agents/{agent}/wake");
    spawn_local(async move {
        match api::get::<AgentWake>(&path()).await {
            Ok(got) if wake.is_alive() => wake.set(Some(got)),
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
    // Shown at once, saved; the server's answer (or, if it refuses, what it keeps) follows.
    let set = move |on: bool| {
        let Some(before) = wake.get_untracked() else { return };
        if before.on == on {
            return;
        }
        wake.set(Some(AgentWake { on }));
        spawn_local(async move {
            match api::put::<AgentWake>(&path(), &AgentWake { on }).await {
                Ok(saved) if wake.is_alive() => wake.set(Some(saved)),
                Ok(_) => {}
                Err(e) => {
                    store.fail(e);
                    if wake.is_alive() {
                        wake.set(Some(before));
                    }
                }
            }
        });
    };
    let label = create_selector(move || {
        store
            .user(agent)
            .map(|u| trf("Tell {name} when someone comes back online", &[("name", &u.display_name)]))
            .unwrap_or_default()
    });
    crate::ui::switch(move || wake.with(|w| w.is_some_and(|w| w.on)), set, move || label.get_clone())
}
