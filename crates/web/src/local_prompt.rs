//! An agent's local system prompt, in its settings (the heads only): its own ways, tied to no channel, after the
//! workspace's `AGENTS.md` and each channel's. The same editor as an `AGENTS.md` (see `instructions`), and below it who
//! changed it last, and when: a head here, or the agent itself with its tool. Saved, its session under way is told to
//! read it again.

use polybius_protocol::{OldId, LocalPrompt};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{tr, trf},
    store::Store,
};

/// Who changed it last, and when, in words.
fn last_words(store: Store, by: Option<OldId>, at: Option<i64>) -> String {
    let (Some(by), Some(at)) = (by, at) else { return String::new() };
    let name = store.user(by).map(|u| u.display_name).unwrap_or_else(|| tr("someone gone").to_owned());
    trf("Last changed by {name}, {when}.", &[("name", &name), ("when", &crate::wakeups::moment(at))])
}

/// The agent `agent`'s local system prompt, as a section of its settings.
pub fn section(store: Store, agent: OldId) -> View {
    let text = create_signal(String::new());
    let saved = create_signal(None::<String>);
    let last = create_signal((None::<OldId>, None::<i64>));
    let busy = create_signal(false);
    let path = move || format!("/api/agents/{agent}/local-prompt");
    let take = move |got: LocalPrompt| {
        text.set(got.text.clone());
        last.set((got.changed_by, got.changed_at));
        saved.set(Some(got.text));
    };
    spawn_local(async move {
        match api::get::<LocalPrompt>(&path()).await {
            Ok(got) if saved.is_alive() => take(got),
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
    let save = move || {
        let form = LocalPrompt { text: text.get_clone(), ..LocalPrompt::default() };
        busy.set(true);
        spawn_local(async move {
            let done = api::put::<LocalPrompt>(&path(), &form).await;
            if !saved.is_alive() {
                return;
            }
            busy.set(false);
            match done {
                Ok(now) => {
                    take(now);
                    store.notice.set(Some(tr("The local system prompt is saved: its session reads it again.").into()));
                }
                Err(e) => store.fail(e),
            }
        });
    };
    let placeholder = || tr("Its own ways, in Markdown…");
    view! {
        div(class="space-y-1/2") {
            p(class="hint mt-0") { (tr("Its own ways, tied to no channel, after the workspace's AGENTS.md and each channel's. It reads and changes it itself too; each change is in the workspace's log.")) }
            (crate::instructions::editor(tr("Local system prompt"), text, saved, false, busy, crate::instructions::nothing_else(), placeholder, save))
            p(class="hint", data-e2e="local-prompt-last") { (move || { let (by, at) = last.get(); last_words(store, by, at) }) }
        }
    }
}
