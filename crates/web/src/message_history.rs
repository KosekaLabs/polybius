//! A message's edits, as those who may read it see them. Polybius keeps every edit (the server's `message_edits`):
//! beside an edited message's text, "(edited)" says in its tooltip when it was last edited (by Polybius, if it made
//! that edit) and how many times, and a click or a tap on it opens its versions, newest first, each with when it took
//! the message's place (`GET /api/messages/{id}/edits`), in a glass dialog over the app.

use polybius_protocol::{Attachment, OldId, Message, MessageHistory, MessageVersion};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{in_context, pluralf, tr, trf},
    store::Store,
};

/// What the tooltip of a message's "(edited)" says: when it was last edited, by Polybius if it made that edit, and how
/// many times (a message edited before Polybius kept edits counts only those kept since, none perhaps). Nothing for a
/// message never edited.
pub fn edited_tip(message: &Message) -> String {
    let Some((at, by_polybius)) = message.last_edit() else { return String::new() };
    let when = crate::reads::when(at);
    let values: &[(&str, &dyn std::fmt::Display)] = &[("when", &when)];
    match (message.edits, by_polybius) {
        (0, _) => trf("Edited {when}", values),
        (n, false) => pluralf(n, "Edited once, {when}", "Edited {n} times, the last {when}", values),
        (n, true) => pluralf(n, "Edited once, by Polybius, {when}", "Edited {n} times, the last by Polybius {when}", values),
    }
}

/// What a version is labelled with: when it was posted (the first, when it is the text as posted), or edited, and by
/// Polybius when it made the edit (as the message's links followed a renamed channel).
fn label(index: usize, version: &MessageVersion, as_posted: bool) -> String {
    let when = crate::reads::when(version.at);
    if index == 0 && as_posted {
        trf("Posted {when}", &[("when", &when)])
    } else if version.by_polybius {
        trf("Edited by Polybius {when}", &[("when", &when)])
    } else {
        trf("Edited {when}", &[("when", &when)])
    }
}

/// The versions of the message `id`, newest first, each with when it took the message's place: what the dialog opened
/// by "(edited)" holds. Its files show where each version placed them.
pub fn versions_view(store: Store, id: OldId) -> View {
    let history = create_signal(None::<MessageHistory>);
    let problem = create_signal(None::<String>);
    spawn_local(async move {
        let answer = api::get::<MessageHistory>(&format!("/api/messages/{id}/edits")).await;
        if !history.is_alive() {
            return;
        }
        match answer {
            Ok(answer) => history.set(Some(answer)),
            Err(e) => problem.set(Some(e.message)),
        }
    });
    let files: Vec<Attachment> = untrack(|| {
        // (As the pane that shows it has it: the conversation's, else the thread's.)
        let files_in = |pane: crate::store::Shown| {
            pane.messages.with(|list| list.iter().find(|m| m.id == id).map(|m| m.attachments.clone()))
        };
        files_in(store.conversation).or_else(|| files_in(store.thread)).unwrap_or_default()
    });
    let usernames: Vec<String> = store.users.with_untracked(|users| users.iter().map(|u| u.username.clone()).collect());
    view! {
        (match history.get_clone() {
            None => match problem.get_clone() {
                Some(problem) => view! { p(class="text-sm text-record") { (problem) } },
                None => view! { p(class="text-sm text-faint") { (tr("Loading…")) } },
            },
            Some(history) => versions_list(&history, &files, &usernames),
        })
    }
}

/// The versions, newest first (the one shown now marked so), and a word when those before the first kept are unknown.
fn versions_list(history: &MessageHistory, files: &[Attachment], usernames: &[String]) -> View {
    let newest = history.versions.len().saturating_sub(1);
    let rows: Vec<View> = history
        .versions
        .iter()
        .enumerate()
        .rev()
        .map(|(index, version)| {
            let label = label(index, version, history.from_posting);
            let (html, _) = crate::markdown::render_message(&version.body, usernames, files, None);
            let now = index == newest;
            let look = if now {
                "message-body break-words text-[15px] leading-relaxed text-text"
            } else {
                "message-body break-words text-[15px] leading-relaxed text-muted"
            };
            let text = if html.is_empty() {
                view! { p(class="text-sm italic text-faint") { (tr("No text")) } }
            } else {
                view! { div(class=look, dangerously_set_inner_html=html) }
            };
            view! {
                li(class="space-y-1/3 py-1") {
                    p(class="flex items-center gap-1/2 text-xs text-faint") {
                        span { (label) }
                        (if now { view! { span(class="role-tag") { (in_context(tr("version|Now"))) } } } else { view! {} })
                    }
                    (text)
                }
            }
        })
        .collect();
    let earlier = if history.from_posting {
        view! {}
    } else {
        view! { p(class="hint pt-1") { (tr("It was edited before Polybius kept edits: its earlier versions are unknown.")) } }
    };
    view! {
        ol(class="divide-y divide-border") { (rows) }
        (earlier)
    }
}
