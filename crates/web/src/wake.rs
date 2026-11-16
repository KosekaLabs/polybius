//! Whether an agent is told when someone comes back online, or downloads a file it sent, in its row of the Agents
//! card: a switch each, on until turned off, saved at once. The server tells it of a person back after 10 minutes or
//! more offline, at most once an hour each, in its direct conversation with them; of a person's first download of a
//! file it sent, once, where it sent it; each for the agent alone.

use polybius_protocol::{AgentDownloads, AgentWake, Id};
use serde::{Serialize, de::DeserializeOwned};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{api, i18n::trf, store::Store};

/// The agent `agent`'s "Tell it when someone comes back online" switch.
pub fn wake_switch(store: Store, agent: Id) -> View {
    let label = move |name: &str| trf("Tell {name} when someone comes back online", &[("name", &name)]);
    agent_switch(store, agent, "wake", |on| AgentWake { on }, |w: &AgentWake| w.on, label)
}

/// The agent `agent`'s "Tell it when someone downloads what it sent" switch.
pub fn downloads_switch(store: Store, agent: Id) -> View {
    let label = move |name: &str| trf("Tell {name} when someone downloads what it sent", &[("name", &name)]);
    agent_switch(store, agent, "downloads", |on| AgentDownloads { on }, |d: &AgentDownloads| d.on, label)
}

/// A switch of the agent `agent`'s, kept at `/api/agents/{agent}/{what}` as `T` (made by `make`, read by `on`),
/// labelled for its name by `label`: shown at once, saved; the server's answer (or, if it refuses, what it keeps)
/// follows.
fn agent_switch<T>(
    store: Store,
    agent: Id,
    what: &'static str,
    make: fn(bool) -> T,
    on: fn(&T) -> bool,
    label: impl Fn(&str) -> String + 'static,
) -> View
where
    T: Clone + Serialize + DeserializeOwned + 'static,
{
    let kept = create_signal(None::<T>);
    let path = move || format!("/api/agents/{agent}/{what}");
    spawn_local(async move {
        match api::get::<T>(&path()).await {
            Ok(got) if kept.is_alive() => kept.set(Some(got)),
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
    let set = move |turned: bool| {
        let Some(before) = kept.get_clone_untracked() else { return };
        if on(&before) == turned {
            return;
        }
        kept.set(Some(make(turned)));
        spawn_local(async move {
            match api::put::<T>(&path(), &make(turned)).await {
                Ok(saved) if kept.is_alive() => kept.set(Some(saved)),
                Ok(_) => {}
                Err(e) => {
                    store.fail(e);
                    if kept.is_alive() {
                        kept.set(Some(before));
                    }
                }
            }
        });
    };
    let label = create_selector(move || store.user(agent).map(|u| label(&u.display_name)).unwrap_or_default());
    crate::ui::switch(move || kept.with(|k| k.as_ref().is_some_and(on)), set, move || label.get_clone())
}
