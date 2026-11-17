//! The Agents' conduct card of the settings (the admins only): the rules every agent of this Polybius gets first, before
//! its workspace's own instructions, in every workspace. Polybius's default, read here as it is; the admins' own text,
//! written in the editor and saved; or none. Which one is given is saved as it is picked; the text when Save is pressed.
//! Reset to the default forgets the admins' text, once confirmed. It applies from each agent's next session.

use polybius_protocol::{AgentConduct, ConductMode, EditConduct, MAX_CONDUCT};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::tr,
    settings::card,
    store::Store,
    ui::{Segment, segmented},
};

const PATH: &str = "/api/conduct";

/// Whether there is something to reset: a text of the admins' own, or another choice than the default.
fn resettable(conduct: &AgentConduct) -> bool {
    conduct.mode != ConductMode::Default || conduct.text != conduct.default
}

/// The Agents' conduct card (the admins only).
pub fn conduct_card(store: Store) -> View {
    let info = create_signal(None::<AgentConduct>);
    // What the editor holds: the admins' text as last saved, and what is typed over it.
    let text = create_signal(String::new());
    let busy = create_signal(false);
    let took = move |conduct: AgentConduct| {
        text.set(conduct.text.clone());
        info.set(Some(conduct));
    };
    spawn_local(async move {
        match api::get::<AgentConduct>(PATH).await {
            Ok(conduct) if info.is_alive() => took(conduct),
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
    // Which text is given: shown at once, saved; the server's answer (or, if it refuses, what it keeps) follows. What is
    // typed and not saved yet stays in the editor.
    let mode = create_selector(move || info.with(|i| i.as_ref().map(|i| i.mode)));
    let pick = move |chosen: ConductMode| {
        let Some(before) = info.get_clone_untracked().filter(|i| i.mode != chosen) else { return };
        info.set(Some(AgentConduct { mode: chosen, ..before.clone() }));
        spawn_local(async move {
            let form = EditConduct { mode: Some(chosen), text: None };
            match api::put::<AgentConduct>(PATH, &form).await {
                Ok(saved) if info.is_alive() => info.set(Some(saved)),
                Ok(_) => {}
                Err(e) => {
                    store.fail(e);
                    if info.is_alive() {
                        info.set(Some(before));
                    }
                }
            }
        });
    };
    let save = move |_| {
        busy.set(true);
        let form = EditConduct { mode: Some(ConductMode::Edited), text: Some(text.get_clone_untracked()) };
        spawn_local(async move {
            let saved = api::put::<AgentConduct>(PATH, &form).await;
            if !info.is_alive() {
                return;
            }
            busy.set(false);
            match saved {
                Ok(conduct) => took(conduct),
                Err(e) => store.fail(e),
            }
        });
    };
    let reset = move |_| {
        let question = tr("Reset the agents' conduct to the default? The text written here is forgotten.");
        if busy.get_untracked() || !web_sys::window().and_then(|w| w.confirm_with_message(question).ok()).unwrap_or(false) {
            return;
        }
        busy.set(true);
        spawn_local(async move {
            let reset = api::delete::<AgentConduct>(PATH).await;
            if !info.is_alive() {
                return;
            }
            busy.set(false);
            match reset {
                Ok(conduct) => took(conduct),
                Err(e) => store.fail(e),
            }
        });
    };
    let segments = vec![
        Segment::new(ConductMode::Default, tr("Use the default")),
        Segment::new(ConductMode::Edited, tr("Edit")),
        Segment::new(ConductMode::Off, tr("No conduct")),
    ];
    let choice = segmented(segments, move || mode.get(), pick, "glass-chip shrink-0", tr("Agents' conduct"));
    let changed = create_selector(move || info.with(|i| i.as_ref().is_some_and(|i| text.with(|t| *t != i.text))));
    let can_reset = create_selector(move || info.with(|i| i.as_ref().is_some_and(resettable)));
    // The editor: the default, to read, while it is given; the admins' own, to write, while they edit; nothing when
    // there is none.
    let editor = move || match mode.get() {
        None => view! { p(class="hint mt-0") { (tr("Loading…")) } },
        Some(ConductMode::Off) => view! { p(class="text-sm text-muted") { (tr("The agents get no conduct text.")) } },
        Some(ConductMode::Default) => {
            let default = info.with_untracked(|i| i.as_ref().map(|i| i.default.clone()).unwrap_or_default());
            view! {
                textarea(class="field font-mono text-sm", rows="14", readonly=true, aria-label=tr("Polybius's default conduct")) {
                    (default)
                }
            }
        }
        Some(ConductMode::Edited) => view! {
            textarea(
                class="field font-mono text-sm",
                rows="14",
                maxlength=MAX_CONDUCT.to_string(),
                aria-label=tr("The agents' conduct"),
                bind:value=text,
            )
            div(class="flex flex-wrap items-center gap-1") {
                button(r#type="button", class="btn btn-primary", disabled=move || busy.get() || !changed.get(), on:click=save) {
                    (if busy.get() { tr("Saving…") } else { tr("Save") })
                }
            }
        },
    };
    let reset_button = move || {
        if can_reset.get() {
            view! {
                button(r#type="button", class="btn", disabled=move || busy.get(), on:click=reset) { (tr("Reset to the default")) }
            }
        } else {
            view! {}
        }
    };
    let content = view! {
        div(class="space-y-1") {
            div(class="flex flex-wrap items-center justify-between gap-1") {
                (choice)
                (reset_button)
            }
            (editor)
            p(class="hint") { (tr("It applies from each agent's next session.")) }
        }
    };
    card(
        tr("Agents' conduct"),
        tr("The rules every agent gets first, before its workspace's own instructions, in every workspace here."),
        content,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_change_from_the_default_can_be_reset() {
        let default = AgentConduct { mode: ConductMode::Default, text: "Rules.".into(), default: "Rules.".into() };
        assert!(!resettable(&default));
        assert!(resettable(&AgentConduct { mode: ConductMode::Off, ..default.clone() }));
        assert!(resettable(&AgentConduct { mode: ConductMode::Edited, ..default.clone() }));
        // Back on the default with a text of their own kept: resetting forgets it.
        assert!(resettable(&AgentConduct { text: "Mine.".into(), ..default }));
    }
}
