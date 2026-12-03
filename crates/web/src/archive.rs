//! Archiving and deleting channels. In a channel's settings: Archive, for its leads and the heads (it keeps everything,
//! but everyone is taken out of it and no one sees it listed), and Delete, for the heads (for good, its name typed to
//! confirm). In the settings, the heads' Archived channels card: each one is brought back, with only the head who
//! brings it back in it, as its lead, and whom they choose to invite back of those who were in it (none by default),
//! or deleted. The server checks all of it.

use polybius_protocol::{ArchivedChannel, Channel, DeleteChannel, Event, Id, Unarchive};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    channels::person_pill,
    i18n::{plural, tr, trf},
    settings::{around, card},
    store::Store,
    ui::{channel_badge, icon},
};

/// When a channel was archived, in a few words of their own: `archived today`, `archived yesterday`, `archived on
/// Monday 9 November`.
fn archived_when(at: i64) -> String {
    match crate::time::day_of(at) {
        crate::time::Day::Today => tr("archived today").to_owned(),
        crate::time::Day::Yesterday => tr("archived yesterday").to_owned(),
        crate::time::Day::On(day) => trf("archived on {day}", &[("day", &day)]),
    }
}

/// How many people were in an archived channel, in words.
fn people_in_words(count: usize) -> String {
    match count {
        0 => tr("no one was in it").to_owned(),
        n => plural(n, "{n} person was in it", "{n} people were in it"),
    }
}

/// Deleting a channel, once its name is typed as it is shown: `done` follows a deletion.
fn delete_confirmation(
    store: Store,
    id: Id,
    name: String,
    cancel: impl Fn() + Copy + 'static,
    done: impl Fn() + Copy + 'static,
) -> View {
    let typed = create_signal(String::new());
    let busy = create_signal(false);
    let wanted = name.clone();
    let matches = create_selector(move || typed.with(|t| t.trim() == wanted));
    let delete = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        if busy.get() || !matches.get() {
            return;
        }
        busy.set(true);
        let form = DeleteChannel { confirm: typed.get_clone() };
        spawn_local(async move {
            match api::delete_with::<()>(&format!("/api/channels/{id}"), &form).await {
                Ok(()) => {
                    store.apply(Event::ChannelLeft { channel_id: id });
                    done();
                }
                Err(e) => {
                    if busy.is_alive() {
                        busy.set(false);
                    }
                    store.fail(e);
                }
            }
        });
    };
    let placeholder = name.clone();
    let (before, after) =
        around(tr("This deletes {name} for good: its messages, files, drafts and repository, for everyone."), "name");
    view! {
        form(class="space-y-1 rounded bg-[var(--hover)] p-1", on:submit=delete) {
            p(class="text-sm") {
                (before) span(class="font-medium") { (name) } (after)
            }
            p(class="hint mt-0") { (tr("Backups made before today still hold it.")) }
            label(class="block") {
                span(class="label") { (tr("Type its name to confirm")) }
                input(class="field", placeholder=placeholder, autocomplete="off", bind:value=typed)
            }
            div(class="flex justify-end gap-1") {
                button(r#type="button", class="btn", on:click=move |_| cancel()) { (tr("Cancel")) }
                button(r#type="submit", class="btn btn-danger", disabled=move || busy.get() || !matches.get()) {
                    (icon("trash-bin-minimalistic", "h-[18px] w-[18px]"))
                    (if busy.get() { tr("Deleting…") } else { tr("Delete for good") })
                }
            }
        }
    }
}

/// Archive (its leads and the heads) and Delete (the heads, `may_delete`), at the end of a channel's settings.
pub fn channel_actions(store: Store, id: Id, may_delete: bool) -> View {
    let deleting = create_signal(false);
    let busy = create_signal(false);
    let name = move || store.channel(id).map(|c| c.shown_name().to_owned()).unwrap_or_default();
    let archive = move |_| {
        let name = name();
        let question = trf(
            "Archive {name}? Everyone is taken out of it, you included, and no one sees it listed. It keeps its messages, files and repository, and a head brings it back from Settings → Archived channels.",
            &[("name", &name)],
        );
        if busy.get() || !web_sys::window().and_then(|w| w.confirm_with_message(&question).ok()).unwrap_or(false) {
            return;
        }
        busy.set(true);
        spawn_local(async move {
            match api::post::<()>(&format!("/api/channels/{id}/archive"), &()).await {
                Ok(()) => {
                    store.apply(Event::ChannelLeft { channel_id: id });
                    store.notice.set(Some(trf(
                        "{name} is archived. A head brings it back from Settings → Archived channels.",
                        &[("name", &name)],
                    )));
                }
                Err(e) => store.fail(e),
            }
            if busy.is_alive() {
                busy.set(false);
            }
        });
    };
    view! {
        div(class="space-y-1") {
            span(class="label mb-0") { (if may_delete { tr("Archive or delete") } else { tr("Archive") }) }
            div(class="flex items-center gap-1 rounded bg-[var(--hover)] p-1 pl-2") {
                span(class="channel-badge h-9 w-9") { (icon("archive-down-minimalistic", "h-[18px] w-[18px]")) }
                div(class="min-w-0 flex-1") {
                    p(class="text-sm font-medium") { (tr("Archive")) }
                    p(class="text-xs text-muted") { (tr("It keeps everything, but everyone is taken out of it and no one sees it listed, until a head brings it back.")) }
                }
                button(r#type="button", class="btn btn-small btn-glass", disabled=move || busy.get(), on:click=archive) { (tr("Archive")) }
            }
            (if may_delete {
                view! {
                    div(class="flex items-center gap-1 rounded bg-[var(--hover)] p-1 pl-2") {
                        span(class="channel-badge h-9 w-9") { (icon("trash-bin-minimalistic", "h-[18px] w-[18px]")) }
                        div(class="min-w-0 flex-1") {
                            p(class="text-sm font-medium") { (tr("Delete")) }
                            p(class="text-xs text-muted") { (tr("For good: its messages, files and repository go.")) }
                        }
                        button(r#type="button", class="btn btn-small btn-danger", aria-expanded=move || deleting.get().to_string(), on:click=move |_| deleting.set(!deleting.get())) { (tr("Delete…")) }
                    }
                }
            } else {
                view! {}
            })
            (if deleting.get() && may_delete {
                let done = move || store.notice.set(Some(tr("The channel is deleted.").into()));
                untrack(|| delete_confirmation(store, id, name(), move || deleting.set(false), done))
            } else {
                view! {}
            })
        }
    }
}

/// What an archived channel's row shows below it: nothing, the step that brings it back, or its deletion.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Closed,
    BringingBack,
    Deleting,
}

/// Bringing an archived channel back: the people who were in it (the head bringing it back aside), none chosen at first, and one
/// choice for all of them.
fn bring_back(
    store: Store,
    entry: &ArchivedChannel,
    step: Signal<Step>,
    archived: Signal<Option<Vec<ArchivedChannel>>>,
) -> View {
    let id = entry.channel.id;
    let name = entry.channel.shown_name().to_owned();
    let former: Vec<Id> = entry
        .former_members
        .iter()
        .map(|f| f.user_id)
        .filter(|user| !store.is_me(*user) && store.user(*user).is_some())
        .collect();
    let chosen = create_signal(Vec::<Id>::new());
    let busy = create_signal(false);
    let everyone = former.clone();
    let all = create_selector(move || !everyone.is_empty() && chosen.with(|c| everyone.iter().all(|u| c.contains(u))));
    let everyone = former.clone();
    let toggle_all = move || chosen.set(if all.get_untracked() { Vec::new() } else { everyone.clone() });
    let pills: Vec<View> = former
        .iter()
        .map(|user| {
            let user = *user;
            person_pill(
                store,
                user,
                move || chosen.with(|c| c.contains(&user)),
                move || {
                    chosen.update(|c| match c.iter().position(|u| *u == user) {
                        Some(i) => {
                            c.remove(i);
                        }
                        None => c.push(user),
                    });
                },
            )
        })
        .collect();
    let submit = move |_| {
        if busy.get() {
            return;
        }
        busy.set(true);
        let form = Unarchive { reinvite: chosen.get_clone() };
        let name = name.clone();
        spawn_local(async move {
            match api::post::<Channel>(&format!("/api/channels/{id}/unarchive"), &form).await {
                Ok(channel) => {
                    store.apply(Event::ChannelUpdated(channel));
                    if archived.is_alive() {
                        archived.update(|list| list.iter_mut().for_each(|l| l.retain(|a| a.channel.id != id)));
                    }
                    store.notice.set(Some(trf("{name} is back, in your sidebar.", &[("name", &name)])));
                }
                Err(e) => {
                    if busy.is_alive() {
                        busy.set(false);
                    }
                    store.fail(e);
                }
            }
        });
    };
    let choices = if former.is_empty() {
        view! { p(class="hint mt-0") { (tr("No one else was in it.")) } }
    } else {
        view! {
            div(class="space-y-1/5") {
                button(
                    r#type="button",
                    class=move || if all.get() { "menu-item bg-[var(--hover)]" } else { "menu-item" },
                    aria-pressed=move || all.get().to_string(),
                    on:click=move |_| toggle_all(),
                ) {
                    span(class="channel-badge h-8 w-8") { (icon("users-group-rounded", "h-4 w-4")) }
                    span(class="min-w-0 flex-1 truncate font-medium") { (tr("All of them")) }
                    span(class=move || if all.get() { "text-accent" } else { "text-transparent" }) { (icon("check-circle", "h-5 w-5")) }
                }
                (pills)
            }
        }
    };
    view! {
        div(class="space-y-1 rounded bg-[var(--hover)] p-1") {
            p(class="text-sm") { (tr("It comes back with only you in it. Invite back whom you want of those who were in it:")) }
            (choices)
            div(class="flex justify-end gap-1") {
                button(r#type="button", class="btn", on:click=move |_| step.set(Step::Closed)) { (tr("Cancel")) }
                button(r#type="button", class="btn btn-primary", disabled=move || busy.get(), on:click=submit) {
                    (move || match (busy.get(), chosen.with(Vec::len)) {
                        (true, _) => tr("Bringing it back…").to_owned(),
                        (false, 0) => tr("Bring it back").to_owned(),
                        (false, n) => plural(n, "Bring it back, with {n} person", "Bring it back, with {n} people"),
                    })
                }
            }
        }
    }
}

/// One archived channel: its icon, names, when it was archived and how many were in it, with Bring back and Delete.
fn archived_row(store: Store, entry: ArchivedChannel, archived: Signal<Option<Vec<ArchivedChannel>>>) -> View {
    let step = create_signal(Step::Closed);
    let id = entry.channel.id;
    let name = entry.channel.shown_name().to_owned();
    let about = format!(
        "#{} · {} · {}",
        entry.channel.name,
        archived_when(entry.channel.archived_at.unwrap_or_default()),
        people_in_words(entry.former_members.len())
    );
    let open = move |wanted: Step| step.set(if step.get_untracked() == wanted { Step::Closed } else { wanted });
    let delete_label = trf("Delete {name}", &[("name", &name)]);
    let delete_title = delete_label.clone();
    let shown = name.clone();
    // (An archived channel's picture is shown to no one: no one is in it.)
    let badge = channel_badge(entry.channel.icon.clone(), "h-10 w-10", "h-5 w-5");
    view! {
        li(class="space-y-1 py-2 first:pt-0 last:pb-0") {
            div(class="flex items-center gap-1") {
                (badge)
                span(class="min-w-0 flex-1 leading-tight") {
                    span(class="block truncate font-medium") { (shown) }
                    span(class="block truncate text-xs text-faint") { (about) }
                }
                button(
                    r#type="button",
                    class="btn btn-small btn-glass shrink-0",
                    aria-expanded=move || (step.get() == Step::BringingBack).to_string(),
                    on:click=move |_| open(Step::BringingBack),
                ) {
                    (icon("archive-up-minimalistic", "h-4 w-4")) (tr("Bring back"))
                }
                button(
                    r#type="button",
                    class="btn btn-icon btn-small btn-danger shrink-0",
                    aria-label=delete_label,
                    title=delete_title,
                    aria-expanded=move || (step.get() == Step::Deleting).to_string(),
                    on:click=move |_| open(Step::Deleting),
                ) {
                    (icon("trash-bin-minimalistic", "h-4 w-4"))
                }
            }
            (match step.get() {
                Step::Closed => view! {},
                Step::BringingBack => untrack(|| bring_back(store, &entry, step, archived)),
                Step::Deleting => {
                    let name = name.clone();
                    let done = move || {
                        if archived.is_alive() {
                            archived.update(|list| list.iter_mut().for_each(|l| l.retain(|a| a.channel.id != id)));
                        }
                        store.notice.set(Some(tr("The channel is deleted.").into()));
                    };
                    untrack(|| delete_confirmation(store, id, name, move || step.set(Step::Closed), done))
                }
            })
        }
    }
}

/// The archived channels (the heads only), the latest archived first, each brought back or deleted from here.
pub fn archived_card(store: Store) -> View {
    let archived = create_signal(None::<Vec<ArchivedChannel>>);
    let load = move || {
        spawn_local(async move {
            match api::get::<Vec<ArchivedChannel>>("/api/channels/archived").await {
                Ok(list) if archived.is_alive() => archived.set(Some(list)),
                Ok(_) => {}
                Err(e) => store.fail(e),
            }
        });
    };
    // Read again whenever one is archived, brought back or deleted, here or elsewhere.
    create_effect(move || {
        store.archived_version.track();
        load();
    });
    let entries = create_selector(move || archived.get_clone().unwrap_or_default());
    let content = view! {
        (match archived.with(|a| a.as_ref().map(Vec::is_empty)) {
            None => view! { p(class="hint") { (tr("Looking…")) } },
            Some(true) => view! { p(class="hint") { (tr("No channel is archived. Archive one from its settings: it keeps everything, out of everyone's sight.")) } },
            Some(false) => view! {},
        })
        ul(class="divide-y divide-border") {
            Keyed(
                list=entries,
                view=move |entry| archived_row(store, entry, archived),
                key=|entry| (entry.channel.id, entry.channel.archived_at),
            )
        }
    };
    card(
        tr("Archived channels"),
        tr(
            "Only the heads see this. An archived channel keeps its messages, files and repository; brought back, only you are in it at first, as its lead.",
        ),
        content,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_people_who_were_in_it_are_counted_in_words() {
        assert_eq!(people_in_words(0), "no one was in it");
        assert_eq!(people_in_words(1), "1 person was in it");
        assert_eq!(people_in_words(4), "4 people were in it");
    }
}
