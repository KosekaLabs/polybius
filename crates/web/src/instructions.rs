//! An `AGENTS.md`, edited in place, the same way wherever it is: the workspace's (in its settings, by its heads: the
//! instructions every agent here follows, before each channel's own) and a channel's (in its details, by whoever may
//! change its files: the instructions for work in that channel, at its repository's root). A text field of code, and
//! below it its Undo and Save, always there, greyed until the text changes.

use polybius_protocol::{Id, Instructions, NoteContent, SaveNote};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{api, i18n::tr, store::Store};

/// The file's name, at the root of the workspace's folder or of a channel's repository.
const FILE: &str = "AGENTS.md";

/// The editor: `text` as it is typed, `saved` as it was read or last saved (none until read), `save` keeps `text`.
fn editor(text: Signal<String>, saved: Signal<Option<String>>, locked: bool, busy: Signal<bool>, save: impl Fn() + Copy + 'static) -> View {
    let changed = move || saved.with(|s| s.as_ref().is_some_and(|s| text.with(|t| t != s)));
    let foot = if locked {
        view! {}
    } else {
        view! {
            div(class="form-foot") {
                button(r#type="button", class="btn", disabled=move || !changed(), on:click=move |_| {
                    if let Some(s) = saved.get_clone() { text.set(s); }
                }) { (tr("Undo")) }
                button(r#type="submit", class="btn btn-primary", disabled=move || !changed() || busy.get()) { (tr("Save")) }
            }
        }
    };
    view! {
        form(class="space-y-1", on:submit=move |e: web_sys::SubmitEvent| { e.prevent_default(); save(); }) {
            textarea(
                class="field instructions-field",
                rows="14",
                aria-label=FILE,
                "spellcheck"="false",
                readonly=locked,
                disabled=move || saved.with(Option::is_none),
                placeholder=tr("Instructions for the agents, in Markdown…"),
                bind:value=text,
            )
            (foot)
        }
    }
}

/// The workspace's `AGENTS.md`, in its settings (the heads): what every agent here reads first. Saved, each session of
/// its agents under way is told to read it again; a change made meanwhile (an agent's proposal approved) is merged in.
pub fn workspace_card(store: Store) -> View {
    let text = create_signal(String::new());
    let saved = create_signal(None::<String>);
    let busy = create_signal(false);
    spawn_local(async move {
        match api::get::<Instructions>("/api/space/instructions").await {
            Ok(got) if saved.is_alive() => {
                text.set(got.content.clone());
                saved.set(Some(got.content));
            }
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
    let save = move || {
        let form = Instructions { content: text.get_clone(), base: saved.get_clone() };
        busy.set(true);
        spawn_local(async move {
            let done = api::put::<Instructions>("/api/space/instructions", &form).await;
            if !saved.is_alive() {
                return;
            }
            busy.set(false);
            match done {
                Ok(now) => {
                    text.set(now.content.clone());
                    saved.set(Some(now.content));
                    store.notice.set(Some(tr("AGENTS.md is saved: the agents read it again.").into()));
                }
                Err(e) => store.fail(e),
            }
        });
    };
    crate::settings::card(
        "AGENTS.md",
        tr("The instructions every agent here follows, before each channel's own. Only the heads see and change them; an agent proposes a change, for a head to approve."),
        editor(text, saved, false, busy, save),
    )
}

/// A channel's `AGENTS.md` (at its repository's root), in its details: shown to everyone in it, changed by whoever may
/// change its files (`locked` otherwise). Saved as its files are (committed once quiet).
pub fn channel_section(store: Store, id: Id, locked: bool) -> View {
    let text = create_signal(String::new());
    let saved = create_signal(None::<String>);
    let version = create_signal(None::<String>);
    let busy = create_signal(false);
    let path = move || format!("/api/channels/{id}/note?path={FILE}");
    spawn_local(async move {
        match api::get::<NoteContent>(&path()).await {
            Ok(got) if saved.is_alive() => {
                text.set(got.content.clone());
                version.set(Some(got.version));
                saved.set(Some(got.content));
            }
            Ok(_) => {}
            // (None yet: it is made by the first save.)
            Err(e) if e.status == 404 => {
                if saved.is_alive() {
                    saved.set(Some(String::new()));
                }
            }
            Err(e) => store.fail(e),
        }
    });
    let save = move || {
        let base_version = version.get_clone();
        let form = SaveNote { content: text.get_clone(), create: base_version.is_none(), base_version };
        busy.set(true);
        spawn_local(async move {
            let done = api::put::<NoteContent>(&path(), &form).await;
            if !saved.is_alive() {
                return;
            }
            busy.set(false);
            match done {
                Ok(now) => {
                    version.set(Some(now.version));
                    saved.set(Some(now.content));
                }
                Err(e) => store.fail(e),
            }
        });
    };
    view! {
        div {
            span(class="label") { "AGENTS.md" }
            p(class="hint mt-0 mb-1/2") { (tr("The instructions agents follow for work in this channel, after the workspace's. Kept at its repository's root.")) }
            (editor(text, saved, locked, busy, save))
        }
    }
}
