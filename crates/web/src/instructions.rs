//! An `AGENTS.md`, edited in place, the same way wherever it is: the workspace's (in its settings, by its heads: the
//! instructions every agent here follows, before each channel's own) and a channel's (in its details, by whoever may
//! change its files: the instructions for work in that channel, at its repository's root). A text field of code, and
//! below it its Undo and Save, always there, greyed until the text changes.
//!
//! The workspace's may follow Polybius's default rules: a switch says whether it does, the default's text is shown
//! above (read only, kept current by Polybius's updates), and the field holds only the workspace's own rules.

use polybius_protocol::{Id, Instructions, NoteContent, SaveNote};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{api, i18n::tr, store::Store};

/// The file's name, at the root of the workspace's folder or of a channel's repository.
const FILE: &str = "AGENTS.md";

/// What else an editor saves beside its text (the workspace's: whether it follows the default): whether it changed,
/// and how Undo puts it back.
#[derive(Clone, Copy)]
pub(crate) struct Also<C: Fn() -> bool + Copy + 'static, U: Fn() + Copy + 'static> {
    changed: C,
    undo: U,
}

/// Nothing else.
pub(crate) fn nothing_else() -> Also<impl Fn() -> bool + Copy + 'static, impl Fn() + Copy + 'static> {
    Also { changed: || false, undo: || {} }
}

/// The editor (an `AGENTS.md`'s, and an agent's local system prompt's): `label` names its field, `text` as it is typed,
/// `saved` as it was read or last saved (none until read), `also` what else is saved with it, `save` keeps them.
#[allow(clippy::too_many_arguments)]
pub(crate) fn editor(
    label: &'static str,
    text: Signal<String>,
    saved: Signal<Option<String>>,
    locked: bool,
    busy: Signal<bool>,
    also: Also<impl Fn() -> bool + Copy + 'static, impl Fn() + Copy + 'static>,
    placeholder: impl Fn() -> &'static str + 'static,
    save: impl Fn() + Copy + 'static,
) -> View {
    let changed = move || saved.with(|s| s.as_ref().is_some_and(|s| text.with(|t| t != s))) || (also.changed)();
    let foot = if locked {
        view! {}
    } else {
        view! {
            div(class="form-foot") {
                button(r#type="button", class="btn", disabled=move || !changed(), on:click=move |_| {
                    if let Some(s) = saved.get_clone() { text.set(s); }
                    (also.undo)();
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
                aria-label=label,
                "spellcheck"="false",
                readonly=locked,
                disabled=move || saved.with(Option::is_none),
                placeholder=placeholder,
                bind:value=text,
            )
            (foot)
        }
    }
}

/// The workspace's `AGENTS.md`, in its settings (the heads): what every agent here reads first. Whether it begins with
/// Polybius's default rules (shown, read only, while it does), then the workspace's own, in the field. Turned off, the
/// default's text goes into the field, to keep as the workspace's own or change; turned on, the field loses it again.
/// Saved, each session of its agents under way is told to read it again; a change made meanwhile (an agent's proposal
/// approved) is merged in.
pub fn workspace_card(store: Store) -> View {
    let text = create_signal(String::new());
    let saved = create_signal(None::<String>);
    let follows = create_signal(false);
    let followed = create_signal(false);
    let default = create_signal(String::new());
    let busy = create_signal(false);
    let take = move |got: Instructions| {
        text.set(got.content.clone());
        follows.set(got.follows_default.unwrap_or(false));
        followed.set(got.follows_default.unwrap_or(false));
        if let Some(rules) = got.default {
            default.set(rules);
        }
        saved.set(Some(got.content));
    };
    spawn_local(async move {
        match api::get::<Instructions>("/api/space/instructions").await {
            Ok(got) if saved.is_alive() => take(got),
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
    let save = move || {
        let form = Instructions {
            content: text.get_clone(),
            base: saved.get_clone(),
            default: None,
            follows_default: Some(follows.get()),
        };
        busy.set(true);
        spawn_local(async move {
            let done = api::put::<Instructions>("/api/space/instructions", &form).await;
            if !saved.is_alive() {
                return;
            }
            busy.set(false);
            match done {
                Ok(now) => {
                    take(now);
                    store.notice.set(Some(tr("AGENTS.md is saved: the agents read it again.").into()));
                }
                Err(e) => store.fail(e),
            }
        });
    };
    // (The default's text moves into the field as it is turned off, and out of it as it is turned on.)
    let set_follows = move |on: bool| {
        let rules = default.get_clone();
        let rules = rules.trim_end();
        let now = text.get_clone();
        let own = match on {
            true => now.strip_prefix(rules).map_or(now.clone(), |rest| rest.trim_start_matches('\n').to_owned()),
            false if now.trim().is_empty() => format!("{rules}\n"),
            false => format!("{rules}\n\n{now}"),
        };
        text.set(own);
        follows.set(on);
    };
    let also = Also { changed: move || follows.get() != followed.get(), undo: move || follows.set(followed.get_untracked()) };
    let shown = move || {
        follows.get().then(|| {
            view! {
                details(class="space-y-1/2") {
                    summary(class="text-sm cursor-pointer") { (tr("Polybius's default rules")) }
                    textarea(class="field instructions-field", rows="14", aria-label=tr("Polybius's default rules"), readonly=true, "spellcheck"="false", prop:value=move || default.get_clone())
                }
            }
        })
    };
    let placeholder = move || {
        if follows.get() { tr("This workspace's own rules, after the default's, in Markdown…") } else { tr("Instructions for the agents, in Markdown…") }
    };
    let body = view! {
        div(class="space-y-1") {
            ul(class="text-sm") {
                li(class="setting-row py-1/2") {
                    span {
                        span(class="block") { (tr("Begin with Polybius's default rules")) }
                        span(class="block text-xs text-faint") { (tr("General good practice for agents, kept current by Polybius's updates: this workspace's own rules follow them. Turned off, their text becomes the workspace's own, to keep or change.")) }
                    }
                    (crate::ui::switch(move || follows.get(), set_follows, tr("Begin with Polybius's default rules")))
                }
            }
            (shown)
            (editor(FILE, text, saved, false, busy, also, placeholder, save))
        }
    };
    crate::settings::card(
        "AGENTS.md",
        tr("The instructions every agent here follows, before each channel's own. Only the heads see and change them; an agent proposes a change, for a head to approve."),
        body,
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
            (editor(FILE, text, saved, locked, busy, nothing_else(), || tr("Instructions for the agents, in Markdown…"), save))
        }
    }
}
