//! An agent's memory in the app (see `polybius_protocol::memory`): in its row of the Agents card, for the heads, where
//! it comes from (Polybius's, or its own file), the import of its old file, its memories to browse, search, correct,
//! pin, forget and decide, the core it would be given for a place and a person, and erasing it whole; in its profile,
//! what it knows of the one looking (their private memories, and those about them), to correct or erase, one or all;
//! and in a channel's settings, the channel's memories (its members read them, its leads change them). The server says,
//! with each memory, what the one looking may do with it.

use polybius_protocol::{
    ChannelKind, Id, Role,
    memory::{
        Audience, DecideMemories, Decided, EditMemory, ForgetMemory, Memory, MemoryCore, MemoryKind, MemoryList,
        MemoryRevision, MemorySource, MemoryStatus,
    },
};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{plural, tr, trf},
    menu::{Choice, Look, menu},
    store::Store,
    ui::{Segment, icon, segmented},
};

/// A kind of memory, in a word.
pub fn kind_word(kind: MemoryKind) -> &'static str {
    match kind {
        MemoryKind::Episode => tr("Episode"),
        MemoryKind::Fact => tr("Fact"),
        MemoryKind::Skill => tr("Skill"),
    }
}

/// A kind of memory's section heading, in the plural.
fn kind_plural(kind: MemoryKind) -> &'static str {
    match kind {
        MemoryKind::Fact => tr("Facts"),
        MemoryKind::Episode => tr("Episodes"),
        MemoryKind::Skill => tr("Skills"),
    }
}

/// The lowercase words a search query looks for (all must match, in any order).
fn search_words(query: &str) -> Vec<String> {
    query.split_whitespace().map(str::to_lowercase).collect()
}

/// Whether `memory` holds every word in `words` (case-insensitively, across its key, summary and text).
fn memory_matches(memory: &Memory, words: &[String]) -> bool {
    if words.is_empty() {
        return true;
    }
    let text = memory.text.to_lowercase();
    let key = memory.key.as_deref().map(str::to_lowercase);
    let summary = memory.summary.as_deref().map(str::to_lowercase);
    words.iter().all(|w| {
        text.contains(w.as_str())
            || key.as_deref().is_some_and(|k| k.contains(w.as_str()))
            || summary.as_deref().is_some_and(|s| s.contains(w.as_str()))
    })
}

/// Memories grouped by kind (Facts, Episodes, Skills), keeping only kinds that have at least one memory.
fn group_by_kind(memories: Vec<Memory>) -> Vec<(MemoryKind, Vec<Memory>)> {
    let mut facts = Vec::new();
    let mut episodes = Vec::new();
    let mut skills = Vec::new();
    for m in memories {
        match m.kind {
            MemoryKind::Fact => facts.push(m),
            MemoryKind::Episode => episodes.push(m),
            MemoryKind::Skill => skills.push(m),
        }
    }
    [(MemoryKind::Fact, facts), (MemoryKind::Episode, episodes), (MemoryKind::Skill, skills)]
        .into_iter()
        .filter(|(_, items)| !items.is_empty())
        .collect()
}

/// Whose a memory is, in words: the workspace's, a channel's, someone's alone, or the agent's own.
fn audience_words(store: Store, memory: &Memory) -> String {
    match memory.audience {
        Audience::Workspace => tr("The workspace").to_owned(),
        Audience::Agent => tr("Its own notes").to_owned(),
        Audience::Channel => match memory.audience_id.and_then(|id| store.channel(id)) {
            Some(channel) => format!("#{}", channel.shown_name()),
            None => tr("A channel").to_owned(),
        },
        Audience::Member => {
            let member = memory.audience_id.and_then(|id| store.user(id));
            match member {
                Some(user) if store.is_me(user.id) => tr("Private to you").to_owned(),
                Some(user) => trf("Private to {name}", &[("name", &user.display_name)]),
                None => tr("Private to someone gone").to_owned(),
            }
        }
    }
}

/// How many memories, in words.
fn memories_words(count: usize) -> String {
    plural(count, "{n} memory", "{n} memories")
}

/// What a head's browse shows: everything kept, one audience's, the proposals or what was forgotten.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Showing {
    Everything,
    Workspace,
    Channels,
    Own,
    Proposed,
    Forgotten,
}

impl Showing {
    const ALL: [Showing; 6] =
        [Showing::Everything, Showing::Workspace, Showing::Channels, Showing::Own, Showing::Proposed, Showing::Forgotten];

    fn words(self) -> &'static str {
        match self {
            Showing::Everything => tr("Everything kept"),
            Showing::Workspace => tr("For the workspace"),
            Showing::Channels => tr("For channels"),
            Showing::Own => tr("Its own notes"),
            Showing::Proposed => tr("Proposals"),
            Showing::Forgotten => tr("Forgotten"),
        }
    }

    /// The query it asks the server: the audience and the state.
    fn query(self) -> (Option<&'static str>, &'static str) {
        match self {
            Showing::Everything => (None, "active"),
            Showing::Workspace => (Some("workspace"), "active"),
            Showing::Channels => (Some("channel"), "active"),
            Showing::Own => (Some("agent"), "active"),
            Showing::Proposed => (None, "proposed"),
            Showing::Forgotten => (None, "forgotten"),
        }
    }
}

/// The address of a head's browse of the agent `agent`'s memory: of `kind` (all if none), as `showing` says, searched
/// for `words`.
fn browse_path(agent: Id, kind: Option<MemoryKind>, showing: Showing, words: &str) -> String {
    let (audience, status) = showing.query();
    let mut path = format!("/api/agents/{agent}/memory?status={status}");
    if let Some(audience) = audience {
        path.push_str(&format!("&audience={audience}"));
    }
    if let Some(kind) = kind {
        path.push_str(&format!("&kind={}", kind.id()));
    }
    if !words.trim().is_empty() {
        path.push_str(&format!("&q={}", crate::markdown::encode(words.trim())));
    }
    path
}

/// Asks again for what shows (after a change): the next number of `changed`.
fn bump(changed: Signal<u32>) {
    if changed.is_alive() {
        changed.set(changed.get_untracked().wrapping_add(1));
    }
}

/// Accepts or rejects proposals of the agent `agent`'s, then asks again.
fn decide(store: Store, agent: Id, ids: Vec<Id>, accept: bool, changed: Signal<u32>) {
    if ids.is_empty() {
        return;
    }
    spawn_local(async move {
        match api::post::<Decided>(&format!("/api/agents/{agent}/memory/decide"), &DecideMemories { ids, accept }).await {
            Ok(decided) => {
                let said = match (accept, decided.accepted + decided.rejected) {
                    (_, 0) => tr("Nothing was decided: those were not yours to decide, or no longer proposals.").to_owned(),
                    (true, n) => plural(n, "{n} memory accepted.", "{n} memories accepted."),
                    (false, n) => plural(n, "{n} proposal rejected.", "{n} proposals rejected."),
                };
                store.notice.set(Some(said));
                bump(changed);
            }
            Err(e) => store.fail(e),
        }
    });
}

/// One memory: its kind, its state, its key, whose it is, whom it is about and when it was written; its text; and what
/// the one looking may do with it (accept or reject it, correct it, pin it, see its history, forget or erase it).
fn row(store: Store, memory: Memory, changed: Signal<u32>) -> View {
    let id = memory.id;
    let agent = memory.agent_id;
    let editing = create_signal(false);
    let text = create_signal(memory.text.clone());
    let summary = create_signal(memory.summary.clone().unwrap_or_default());
    let history = create_signal(None::<Vec<MemoryRevision>>);
    let proposed = memory.status == MemoryStatus::Proposed;
    let forgotten = memory.status == MemoryStatus::Forgotten;
    let skill = memory.kind == MemoryKind::Skill;
    let correctable = memory.may_edit && !forgotten && memory.kind != MemoryKind::Episode;
    let pinnable = memory.may_decide && !forgotten && memory.kind == MemoryKind::Fact;
    let pinned = memory.pinned;

    let save = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        let form = EditMemory { text: Some(text.get_clone()), summary: skill.then(|| summary.get_clone()), pinned: None };
        spawn_local(async move {
            match api::patch::<Memory>(&format!("/api/memories/{id}"), &form).await {
                Ok(_) => {
                    if editing.is_alive() {
                        editing.set(false);
                    }
                    bump(changed);
                }
                Err(e) => store.fail(e),
            }
        });
    };
    let pin = move |_| {
        let form = EditMemory { pinned: Some(!pinned), ..EditMemory::default() };
        spawn_local(async move {
            match api::patch::<Memory>(&format!("/api/memories/{id}"), &form).await {
                Ok(_) => bump(changed),
                Err(e) => store.fail(e),
            }
        });
    };
    let forget = move |_| {
        spawn_local(async move {
            match api::post::<Memory>(&format!("/api/memories/{id}/forget"), &ForgetMemory { reason: String::new() }).await {
                Ok(_) => bump(changed),
                Err(e) => store.fail(e),
            }
        });
    };
    let erase = move |_| {
        let question = tr("Erase this memory for good, with its history?");
        if !crate::ui::confirm(question) {
            return;
        }
        spawn_local(async move {
            match api::delete::<()>(&format!("/api/memories/{id}")).await {
                Ok(()) => bump(changed),
                Err(e) => store.fail(e),
            }
        });
    };
    let show_history = move |_| {
        if history.with_untracked(Option::is_some) {
            history.set(None);
            return;
        }
        spawn_local(async move {
            match api::get::<Vec<MemoryRevision>>(&format!("/api/memories/{id}/history")).await {
                Ok(past) if history.is_alive() => history.set(Some(past)),
                Ok(_) => {}
                Err(e) => store.fail(e),
            }
        });
    };

    let kind = kind_word(memory.kind);
    let mut tags = vec![view! { span(class="role-tag") { (kind) } }];
    if proposed {
        tags.push(view! { span(class="role-tag") { (tr("proposed")) } });
    }
    if forgotten {
        tags.push(view! { span(class="role-tag") { (tr("forgotten")) } });
    }
    if pinned {
        tags.push(view! { span(class="inline-flex items-center gap-1/3") { (icon("pin", "h-3.5 w-3.5")) (tr("Pinned")) } });
    }
    if let Some(key) = memory.key.clone().filter(|_| memory.kind != MemoryKind::Episode) {
        tags.push(view! { span(class="break-all font-mono text-[12px]") { (key) } });
    }
    let audience = audience_words(store, &memory);
    tags.push(view! { span { (audience) } });
    if let Some(user) = memory.subject_id.and_then(|s| store.user(s)) {
        let about = if store.is_me(user.id) {
            tr("About you").to_owned()
        } else {
            trf("About {name}", &[("name", &user.display_name)])
        };
        tags.push(view! { span { (about) } });
    }
    let due = memory.due_at.map(|due| trf("Due {when}", &[("when", &crate::code::when(due))]));
    if let Some(due) = due {
        tags.push(view! { span { (due) } });
    }
    let written = crate::code::when(memory.updated_at);
    tags.push(view! { span(class="text-faint") { (written) } });
    let reason = match (&memory.reason, forgotten) {
        (Some(reason), true) => {
            let said = trf("Forgotten: {reason}", &[("reason", reason)]);
            view! { p(class="text-xs text-faint") { (said) } }
        }
        _ => view! {},
    };
    let shown_text = memory.text.clone();
    let shown_summary = memory.summary.clone().filter(|_| skill);
    let revision = memory.revision;
    let (may_decide, may_edit, may_erase) = (memory.may_decide, memory.may_edit, memory.may_erase);

    let mut actions = Vec::new();
    if proposed && may_decide {
        actions.push(view! {
            button(r#type="button", class="btn btn-small btn-glass", on:click=move |_| decide(store, agent, vec![id], true, changed)) {
                (icon("check-circle", "h-4 w-4")) (tr("Accept"))
            }
            button(r#type="button", class="btn btn-small", on:click=move |_| decide(store, agent, vec![id], false, changed)) {
                (icon("close-circle", "h-4 w-4")) (tr("Reject"))
            }
        });
    }
    if correctable {
        actions.push(view! {
            button(r#type="button", class="btn btn-small", on:click=move |_| editing.set(!editing.get())) {
                (icon("pen", "h-4 w-4")) (tr("Correct"))
            }
        });
    }
    if pinnable {
        actions.push(view! {
            button(r#type="button", class="btn btn-small", on:click=pin) {
                (icon("pin", "h-4 w-4")) (if pinned { tr("Unpin") } else { tr("Pin") })
            }
        });
    }
    if revision > 1 {
        actions.push(view! {
            button(r#type="button", class="btn btn-small", aria-pressed=move || history.with(Option::is_some).to_string(), on:click=show_history) {
                (icon("history", "h-4 w-4")) (tr("History"))
            }
        });
    }
    if may_edit && !forgotten && !proposed {
        actions.push(view! {
            button(r#type="button", class="btn btn-small", on:click=forget) {
                (icon("eraser", "h-4 w-4")) (tr("Forget"))
            }
        });
    }
    if may_erase {
        actions.push(view! {
            button(r#type="button", class="btn btn-small btn-danger", on:click=erase) {
                (icon("trash-bin-minimalistic", "h-4 w-4")) (tr("Erase"))
            }
        });
    }
    let actions = if actions.is_empty() {
        view! {}
    } else {
        view! { div(class="flex flex-wrap gap-1/2") { (actions) } }
    };
    let tags = view! { div(class="flex flex-wrap items-center gap-x-1/2 gap-y-1/3 text-xs text-muted") { (tags) } };
    let past = move || match history.get_clone() {
        None => view! {},
        Some(past) if past.is_empty() => view! { p(class="hint mt-0") { (tr("No earlier text.")) } },
        Some(past) => {
            let lines = past
                .into_iter()
                .map(|r| {
                    let by = match r.written_by.and_then(|w| store.user(w)) {
                        _ if r.by_polybius => "Polybius".to_owned(),
                        Some(writer) => writer.display_name,
                        None => String::new(),
                    };
                    let said = if by.is_empty() {
                        crate::code::when(r.written_at)
                    } else {
                        trf("{name}, {when}", &[("name", &by), ("when", &crate::code::when(r.written_at))])
                    };
                    let text = r.text;
                    view! {
                        li(class="space-y-1/5 py-1/2") {
                            p(class="text-xs text-faint") { (said) }
                            p(class="whitespace-pre-line break-words text-sm text-muted") { (text) }
                        }
                    }
                })
                .collect::<Vec<_>>();
            view! { ul(class="divide-y divide-border rounded bg-[var(--hover)] px-1") { (lines) } }
        }
    };
    view! {
        li(class="space-y-1/3 py-1") {
            (tags)
            (if editing.get() {
                view! {
                    form(class="space-y-1/2", on:submit=save) {
                        (if skill {
                            view! { input(class="field", maxlength="200", aria-label=tr("What it is for"), bind:value=summary) }
                        } else {
                            view! {}
                        })
                        textarea(class="field", rows="4", aria-label=tr("The memory"), bind:value=text)
                        div(class="flex justify-end gap-1") {
                            button(r#type="button", class="btn btn-small", on:click=move |_| editing.set(false)) { (tr("Cancel")) }
                            button(r#type="submit", class="btn btn-small btn-primary", disabled=move || text.with(|t| t.trim().is_empty())) { (tr("Save")) }
                        }
                    }
                }
            } else {
                let summary = match shown_summary.clone() {
                    Some(line) => view! { p(class="text-sm font-medium") { (line) } },
                    None => view! {},
                };
                let text = shown_text.clone();
                let class = if skill { "line-clamp-6 whitespace-pre-line break-words text-sm" } else { "whitespace-pre-line break-words text-sm" };
                view! { (summary) p(class=class) { (text) } }
            })
            (reason)
            (actions)
            (past)
        }
    }
}

/// Memories as a list, each with its actions; `empty` when there are none.
fn listed(store: Store, memories: Vec<Memory>, changed: Signal<u32>, empty: &'static str) -> View {
    if memories.is_empty() {
        return view! { p(class="hint mt-0") { (empty) } };
    }
    let rows = memories.into_iter().map(|m| row(store, m, changed)).collect::<Vec<_>>();
    view! { ul(class="divide-y divide-border") { (rows) } }
}

/// Memories grouped into folded sections by kind (Facts, Episodes, Skills), each showing its count and building its
/// rows only once unfolded. Starts unfolded when `unfold` is true (e.g. while searching) or when its kind is in
/// `open_kinds` (kept across refreshes after pinning, editing, or forgetting a row).
fn folded_by_kind(
    store: Store,
    memories: Vec<Memory>,
    changed: Signal<u32>,
    open_kinds: Signal<std::collections::HashSet<MemoryKind>>,
    unfold: bool,
    empty: &'static str,
) -> View {
    if memories.is_empty() {
        return view! { p(class="hint mt-0") { (empty) } };
    }
    let groups = group_by_kind(memories)
        .into_iter()
        .map(|(kind, items)| {
            let open = create_signal(unfold || open_kinds.with_untracked(|s| s.contains(&kind)));
            let count = items.len().to_string();
            let heading = kind_plural(kind);
            let kind_id = kind.id();
            let body = move || {
                if !open.get() {
                    return view! {};
                }
                let list = untrack(|| listed(store, items.clone(), changed, empty));
                view! { div(class="memory-group-body") { (list) } }
            };
            let toggle = move |_| {
                let next = !open.get_untracked();
                open.set(next);
                if !unfold && open_kinds.is_alive() {
                    open_kinds.update(|s| {
                        if next {
                            s.insert(kind);
                        } else {
                            s.remove(&kind);
                        }
                    });
                }
            };
            view! {
                section(class="memory-group", data-memory-kind=kind_id) {
                    button(
                        r#type="button",
                        class="memory-group-toggle",
                        aria-expanded=move || open.get().to_string(),
                        on:click=toggle,
                    ) {
                        span(class=move || if open.get() { "chevron open" } else { "chevron" }, aria-hidden="true") {
                            (icon("alt-arrow-down", "h-4 w-4"))
                        }
                        span(class="min-w-0 flex-1 truncate") { (heading) }
                        span(class="role-tag") { (count) }
                    }
                    (body)
                }
            }
        })
        .collect::<Vec<_>>();
    view! { div(class="memory-groups") { (groups) } }
}

/// A searchable, folded-by-kind list of memories (used in an agent's profile and a channel's settings): `query` stays
/// outside the reactive body so typing never moves focus, and matching groups unfold live while searching.
#[allow(clippy::too_many_arguments)]
fn searchable_list(
    store: Store,
    memories: Vec<Memory>,
    query: Signal<String>,
    open_kinds: Signal<std::collections::HashSet<MemoryKind>>,
    changed: Signal<u32>,
    placeholder: &'static str,
    label: &'static str,
    empty: &'static str,
) -> View {
    if memories.is_empty() {
        return view! { p(class="hint mt-0") { (empty) } };
    }
    let body = move || {
        let trimmed = query.with(|q| q.trim().to_owned());
        let words = search_words(&trimmed);
        let searching = !words.is_empty();
        let shown: Vec<Memory> = if searching {
            memories.iter().filter(|m| memory_matches(m, &words)).cloned().collect()
        } else {
            memories.clone()
        };
        if shown.is_empty() && searching {
            let said = trf("Nothing found for “{words}”.", &[("words", &trimmed)]);
            return view! { p(class="hint mt-0") { (said) } };
        }
        untrack(move || folded_by_kind(store, shown, changed, open_kinds, searching, empty))
    };
    view! {
        div(class="space-y-1") {
            input(
                class="field w-full",
                r#type="search",
                placeholder=placeholder,
                aria-label=label,
                bind:value=query,
            )
            (body)
        }
    }
}

/// The agent `agent`'s memory, in its row of the Agents card (the heads only): where it comes from, its old file's
/// import, and, opened, its memories to browse, the core it would be given, and erasing it whole.
pub fn agent_section(store: Store, agent: Id) -> View {
    let source = create_signal(None::<MemorySource>);
    let open = create_signal(false);
    let source_path = move || format!("/api/agents/{agent}/memory/source");
    let load = move || {
        spawn_local(async move {
            match api::get::<MemorySource>(&source_path()).await {
                Ok(got) if source.is_alive() => source.set(Some(got)),
                Ok(_) => {}
                Err(e) => store.fail(e),
            }
        });
    };
    load();
    // Shown at once, saved; the server's answer follows.
    let set = move |polybius: bool| {
        let Some(before) = source.get_clone_untracked() else { return };
        if before.polybius == polybius {
            return;
        }
        source.set(Some(MemorySource { polybius, ..before.clone() }));
        spawn_local(async move {
            match api::put::<MemorySource>(&source_path(), &MemorySource { polybius, ..MemorySource::default() }).await {
                Ok(saved) if source.is_alive() => source.set(Some(saved)),
                Ok(_) => {}
                Err(e) => {
                    store.fail(e);
                    if source.is_alive() {
                        source.set(Some(before));
                    }
                }
            }
        });
    };
    let import = move |_| {
        let name = store.user(agent).map(|u| u.display_name).unwrap_or_default();
        let question = trf(
            "Import {name}'s old memory file? It runs as one job of {name}'s, the file read only, and all it keeps waits for you to accept it.",
            &[("name", &name)],
        );
        if !crate::ui::confirm(&question) {
            return;
        }
        spawn_local(async move {
            match api::post::<MemorySource>(&format!("/api/agents/{agent}/memory/import"), &()).await {
                Ok(got) if source.is_alive() => source.set(Some(got)),
                Ok(_) => {}
                Err(e) => store.fail(e),
            }
        });
    };
    // While an import runs, where it stands is asked again every few seconds (each answer asks for the next).
    create_effect(move || {
        let running = source.with(|s| s.as_ref().and_then(|s| s.import.as_ref()).is_some_and(|i| i.running));
        if running {
            let timer = gloo_timers::callback::Timeout::new(5_000, move || {
                if source.is_alive() {
                    load();
                }
            });
            timer.forget();
        }
    });
    let segments = vec![Segment::new(true, tr("Polybius's")), Segment::new(false, tr("Its own file"))];
    let choice = segmented(
        segments,
        move || source.with(|s| s.as_ref().map(|s| s.polybius)),
        set,
        "glass-chip shrink-0",
        tr("Where its memory comes from"),
    );
    let import_row = move || {
        let Some(found) = source.get_clone() else { return view! {} };
        let state = match &found.import {
            Some(i) if i.running => trf(
                "Importing… part {part} of {parts}, {proposed} so far.",
                &[
                    ("part", &(i.done + 1).min(i.parts)),
                    ("parts", &i.parts),
                    ("proposed", &memories_words(i.proposed as usize)),
                ],
            ),
            Some(i) => match &i.problem {
                Some(problem) => trf("The last import stopped: {problem}", &[("problem", problem)]),
                None => trf("Imported: {proposed} proposed.", &[("proposed", &memories_words(i.proposed as usize))]),
            },
            None if found.old_file => tr("Its old file was not imported yet.").to_owned(),
            None => return view! {},
        };
        let notes = found.import.as_ref().map(|i| i.notes.clone()).unwrap_or_default();
        let notes = if notes.is_empty() {
            view! {}
        } else {
            let lines =
                notes.into_iter().map(|n| view! { li(class="whitespace-pre-line break-words") { (n) } }).collect::<Vec<_>>();
            view! {
                details(class="text-xs text-muted") {
                    summary(class="cursor-pointer") { (tr("What it left out, and what belongs in a channel's files")) }
                    ul(class="mt-1/2 space-y-1/2") { (lines) }
                }
            }
        };
        let busy = found.import.as_ref().is_some_and(|i| i.running);
        view! {
            div(class="space-y-1/2") {
                div(class="setting-row") {
                    span {
                        span(class="block text-sm") { (tr("Its old memory file")) }
                        span(class="block text-xs text-faint") { (state) }
                    }
                    (if found.old_file && !busy {
                        view! {
                            button(r#type="button", class="btn btn-small btn-glass", on:click=import) {
                                (icon("import", "h-4 w-4")) (tr("Import"))
                            }
                        }
                    } else {
                        view! {}
                    })
                }
                (notes)
            }
        }
    };
    view! {
        div(class="space-y-1") {
            div(class="setting-row") {
                span {
                    span(class="block text-sm") { (tr("Where its memory comes from")) }
                    span(class="block text-xs text-faint") {
                        (tr("Polybius's: each session gets a short core, and it remembers, recalls and forgets with its tools, each memory for its own audience. Its own file: one file it writes itself, which every session reads whole."))
                    }
                }
                (choice)
            }
            (move || {
                let size = source.with(|s| s.as_ref().filter(|s| !s.polybius).and_then(|s| s.own_file));
                match size.filter(|s| *s >= polybius_protocol::memory::LARGE_MEMORY_FILE) {
                    Some(size) => view! {
                        p(class="text-xs text-muted") {
                            (trf(
                                "Its file is {size}, read whole into every session and each of its turns: Polybius's memory would give each session a short core instead.",
                                &[("size", &crate::attachments::size_text(i64::try_from(size).unwrap_or(i64::MAX)))],
                            ))
                        }
                    },
                    None => view! {},
                }
            })
            (import_row)
            (if open.get() {
                untrack(|| browse(store, agent))
            } else {
                view! {}
            })
            button(r#type="button", class="btn btn-small btn-glass w-fit", aria-expanded=move || open.get().to_string(), on:click=move |_| open.set(!open.get())) {
                (icon("brain", "h-4 w-4")) (if open.get() { tr("Close its memory") } else { tr("Open its memory") })
            }
        }
    }
}

/// A head's browse of the agent `agent`'s memory: by kind and by what it shows, searched; the proposals to decide in
/// bulk; how many private memories each person has; the core it would be given; and erasing it whole.
fn browse(store: Store, agent: Id) -> View {
    let kind = create_signal(None::<MemoryKind>);
    let showing = create_signal(Showing::Everything);
    let words = create_signal(String::new());
    let searched = create_signal(String::new());
    let changed = create_signal(0_u32);
    let list = create_signal(None::<MemoryList>);
    let asked = create_signal(0_u32);
    let open_kinds = create_signal(std::collections::HashSet::<MemoryKind>::new());
    create_effect(move || {
        let path = browse_path(agent, kind.get(), showing.get(), &searched.get_clone());
        changed.track();
        let question = asked.get_untracked().wrapping_add(1);
        asked.set(question);
        spawn_local(async move {
            let answer = api::get::<MemoryList>(&path).await;
            if !list.is_alive() || asked.get_untracked() != question {
                return;
            }
            match answer {
                Ok(got) => list.set(Some(got)),
                Err(e) => store.fail(e),
            }
        });
    });
    let search = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        searched.set(words.get_clone());
    };
    let kinds = vec![
        Choice::new(None, tr("Every kind")),
        Choice::new(Some(MemoryKind::Fact), tr("Facts")),
        Choice::new(Some(MemoryKind::Episode), tr("Episodes")),
        Choice::new(Some(MemoryKind::Skill), tr("Skills")),
    ];
    let kind_menu = menu(
        kinds,
        move || Some(kind.get()),
        move |k| kind.set(k),
        Look { name: tr("Kind"), icon: None, placeholder: tr("Every kind"), class: "" },
    );
    let showings = Showing::ALL.iter().map(|s| Choice::new(*s, s.words())).collect();
    let showing_menu = menu(
        showings,
        move || Some(showing.get()),
        move |s| showing.set(s),
        Look { name: tr("Which memories"), icon: None, placeholder: tr("Everything kept"), class: "" },
    );
    let proposed_count = create_selector(move || list.with(|l| l.as_ref().map_or(0, |l| l.proposed)));
    let shown_proposals = move || {
        list.with(|l| {
            l.as_ref()
                .map(|l| {
                    l.memories
                        .iter()
                        .filter(|m| m.status == MemoryStatus::Proposed && m.may_decide)
                        .map(|m| m.id)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
    };
    let bulk = move || {
        let count = proposed_count.get();
        if count == 0 {
            return view! {};
        }
        let on_list = showing.get() == Showing::Proposed;
        let words = plural(count, "{n} proposal waits for you.", "{n} proposals wait for you.");
        view! {
            div(class="flex flex-wrap items-center gap-1 rounded bg-[var(--hover)] p-1 pl-2 text-sm") {
                span(class="min-w-0 flex-1") { (words) }
                (if on_list {
                    view! {
                        button(r#type="button", class="btn btn-small btn-glass", on:click=move |_| decide(store, agent, shown_proposals(), true, changed)) {
                            (icon("check-circle", "h-4 w-4")) (tr("Accept all shown"))
                        }
                        button(r#type="button", class="btn btn-small", on:click=move |_| decide(store, agent, shown_proposals(), false, changed)) {
                            (tr("Reject all shown"))
                        }
                    }
                } else {
                    view! {
                        button(r#type="button", class="btn btn-small btn-glass", on:click=move |_| showing.set(Showing::Proposed)) { (tr("Show them")) }
                    }
                })
            }
        }
    };
    let private = move || {
        let counts = list.with(|l| l.as_ref().map(|l| l.private.clone()).unwrap_or_default());
        if counts.is_empty() {
            return view! {};
        }
        let said = counts
            .iter()
            .map(|c| {
                let name = store.user(c.member_id).map(|u| u.display_name).unwrap_or_else(|| tr("Someone gone").to_owned());
                format!("{name} {}", c.count)
            })
            .collect::<Vec<_>>()
            .join(", ");
        let said = trf("Private to people, which only they see: {counts}.", &[("counts", &said)]);
        view! { p(class="hint mt-0") { (said) } }
    };
    let rows = move || match list.get_clone() {
        None => view! { p(class="hint mt-0") { (tr("Loading…")) } },
        Some(found) => {
            let grouped = kind.get_untracked().is_none();
            let unfold = searched.with_untracked(|s| !s.trim().is_empty()) || showing.get_untracked() == Showing::Proposed;
            untrack(|| {
                if grouped {
                    folded_by_kind(store, found.memories, changed, open_kinds, unfold, tr("Nothing here."))
                } else {
                    listed(store, found.memories, changed, tr("Nothing here."))
                }
            })
        }
    };
    let erase_all = move |_| {
        let name = store.user(agent).map(|u| u.display_name).unwrap_or_default();
        let question =
            trf("Erase everything {name} remembers, people's private memories too? This cannot be undone.", &[("name", &name)]);
        if !crate::ui::confirm(&question) {
            return;
        }
        spawn_local(async move {
            match api::delete::<u32>(&format!("/api/agents/{agent}/memory")).await {
                Ok(n) => {
                    store.notice.set(Some(plural(n, "{n} memory erased.", "{n} memories erased.")));
                    bump(changed);
                }
                Err(e) => store.fail(e),
            }
        });
    };
    view! {
        div(class="space-y-1 rounded bg-[var(--hover)] p-1") {
            div(class="flex flex-wrap items-center gap-1/2") {
                (kind_menu)
                (showing_menu)
            }
            form(class="flex items-center gap-1/2", on:submit=search) {
                input(class="field min-w-0 flex-1", r#type="search", placeholder=tr("Search its memory…"), aria-label=tr("Search its memory"), bind:value=words)
                button(r#type="submit", class="btn btn-icon btn-glass shrink-0", aria-label=tr("Search"), title=tr("Search")) {
                    (icon("magnifier", "h-[18px] w-[18px]"))
                }
            }
            (bulk)
            (private)
            (rows)
            (core_preview(store, agent))
            button(r#type="button", class="btn btn-small btn-danger w-fit", on:click=erase_all) {
                (icon("trash-bin-minimalistic", "h-4 w-4")) (tr("Erase its whole memory"))
            }
        }
    }
}

/// The core the agent `agent` would be given now, for a channel (or none) and a person, shown on asking: a person's
/// private memories show only when it is oneself.
fn core_preview(store: Store, agent: Id) -> View {
    let channel = create_signal(None::<Id>);
    let Some(me) = store.me_id() else { return view! {} };
    let asker = create_signal(me);
    let core = create_signal(None::<MemoryCore>);
    let shown = create_signal(false);
    create_effect(move || {
        let (channel, asker) = (channel.get(), asker.get());
        if !shown.get() {
            return;
        }
        let mut path = format!("/api/agents/{agent}/memory/core?asker={asker}");
        if let Some(channel) = channel {
            path.push_str(&format!("&channel={channel}"));
        }
        spawn_local(async move {
            match api::get::<MemoryCore>(&path).await {
                Ok(got) if core.is_alive() => core.set(Some(got)),
                Ok(_) => {}
                Err(e) => store.fail(e),
            }
        });
    });
    let channels = store.channels.with_untracked(|all| {
        all.iter()
            .filter(|c| c.kind == ChannelKind::Channel)
            .map(|c| (c.id, format!("#{}", c.shown_name())))
            .collect::<Vec<_>>()
    });
    let mut places = vec![Choice::new(None, tr("No conversation"))];
    places.extend(channels.into_iter().map(|(id, name)| Choice::new(Some(id), name)));
    let place_menu = menu(
        places,
        move || Some(channel.get()),
        move |c| channel.set(c),
        Look { name: tr("Where"), icon: Some("hashtag"), placeholder: tr("No conversation"), class: "max-w-full" },
    );
    let people = store.users.with_untracked(|all| {
        all.iter().filter(|u| !u.is_agent).map(|u| (u.id, u.display_name.clone(), u.role)).collect::<Vec<_>>()
    });
    let people = people
        .into_iter()
        .map(|(id, name, role)| {
            let choice = Choice::new(id, name);
            if role == Role::Head { choice.with_detail(tr("head")) } else { choice }
        })
        .collect();
    let asker_menu = menu(
        people,
        move || Some(asker.get()),
        move |a| asker.set(a),
        Look { name: tr("For whom"), icon: Some("user-circle"), placeholder: tr("For whom"), class: "max-w-full" },
    );
    let preview = move || {
        if !shown.get() {
            return view! {};
        }
        let found = core.get_clone();
        let shown_core = match found {
            None => view! { p(class="hint mt-0") { (tr("Loading…")) } },
            Some(core) => {
                let size = plural(core.tokens, "About {n} token.", "About {n} tokens.");
                let text = core.text;
                view! {
                    pre(class="max-h-80 overflow-auto whitespace-pre-wrap break-words rounded bg-[var(--hover)] p-1 font-mono text-[12px]") { (text) }
                    p(class="hint mt-0") { (size) }
                }
            }
        };
        view! { (shown_core) }
    };
    view! {
        div(class="space-y-1/2") {
            div(class="flex flex-wrap items-center gap-1/2") {
                button(r#type="button", class="btn btn-small btn-glass", aria-expanded=move || shown.get().to_string(), on:click=move |_| shown.set(!shown.get())) {
                    (icon("eye", "h-4 w-4")) (if shown.get() { tr("Hide the core") } else { tr("The core it would be given") })
                }
                (place_menu)
                (asker_menu)
            }
            (preview)
        }
    }
}

/// What the agent `agent` knows of the one looking, in its profile: their private memories and those about them, to
/// correct, accept or erase, one or all.
pub fn about_you(store: Store, agent: Id) -> View {
    let list = create_signal(None::<MemoryList>);
    let changed = create_signal(0_u32);
    let query = create_signal(String::new());
    let open_kinds = create_signal(std::collections::HashSet::<MemoryKind>::new());
    create_effect(move || {
        changed.track();
        spawn_local(async move {
            match api::get::<MemoryList>(&format!("/api/agents/{agent}/memory/mine")).await {
                Ok(got) if list.is_alive() => list.set(Some(got)),
                Ok(_) => {}
                Err(e) => store.fail(e),
            }
        });
    });
    let name = store.user(agent).map(|u| u.display_name).unwrap_or_default();
    let title = trf("What {name} knows about you", &[("name", &name)]);
    let forget_all = move |_| {
        let name = store.user(agent).map(|u| u.display_name).unwrap_or_default();
        let question = trf("Have {name} forget everything it knows about you? It is erased for good.", &[("name", &name)]);
        if !crate::ui::confirm(&question) {
            return;
        }
        spawn_local(async move {
            match api::delete::<u32>(&format!("/api/agents/{agent}/memory/mine")).await {
                Ok(n) => {
                    store.notice.set(Some(plural(n, "{n} memory erased.", "{n} memories erased.")));
                    bump(changed);
                }
                Err(e) => store.fail(e),
            }
        });
    };
    let mine = move || match list.get_clone() {
        None => view! { p(class="hint mt-0") { (tr("Loading…")) } },
        Some(found) => {
            let any = !found.memories.is_empty();
            let proposals: Vec<Id> =
                found.memories.iter().filter(|m| m.status == MemoryStatus::Proposed && m.may_decide).map(|m| m.id).collect();
            let bulk = if proposals.is_empty() {
                view! {}
            } else {
                let count = proposals.len();
                let ids = proposals.clone();
                let words = plural(count, "{n} proposal waits for you.", "{n} proposals wait for you.");
                view! {
                    div(class="flex flex-wrap items-center gap-1 rounded bg-[var(--hover)] p-1 pl-2 text-sm") {
                        span(class="min-w-0 flex-1") { (words) }
                        button(r#type="button", class="btn btn-small btn-glass", on:click=move |_| decide(store, agent, ids.clone(), true, changed)) {
                            (icon("check-circle", "h-4 w-4")) (tr("Accept all"))
                        }
                        button(r#type="button", class="btn btn-small", on:click=move |_| decide(store, agent, proposals.clone(), false, changed)) {
                            (tr("Reject all"))
                        }
                    }
                }
            };
            let rows = untrack(|| {
                searchable_list(store, found.memories, query, open_kinds, changed, tr("Search memories…"), tr("Search memories"), tr("Nothing yet."))
            });
            view! {
                (bulk)
                (rows)
                (if any {
                    view! {
                        button(r#type="button", class="btn btn-small btn-danger w-fit", on:click=forget_all) {
                            (icon("trash-bin-minimalistic", "h-4 w-4")) (tr("Forget everything"))
                        }
                    }
                } else {
                    view! {}
                })
            }
        }
    };
    view! {
        section(class="space-y-1") {
            h3(class="text-sm font-semibold") { (title) }
            p(class="text-xs text-muted") {
                (tr("Your private memories, which only you see, and those about you. Correct or erase any of them."))
            }
            (mine)
        }
    }
}

/// A channel's memories, in its settings: its members read them, its leads and the heads change them; shown on asking.
pub fn channel_section(store: Store, channel: Id) -> View {
    let open = create_signal(false);
    let list = create_signal(None::<MemoryList>);
    let changed = create_signal(0_u32);
    let query = create_signal(String::new());
    let open_kinds = create_signal(std::collections::HashSet::<MemoryKind>::new());
    create_effect(move || {
        changed.track();
        if !open.get() {
            return;
        }
        spawn_local(async move {
            match api::get::<MemoryList>(&format!("/api/channels/{channel}/memory")).await {
                Ok(got) if list.is_alive() => list.set(Some(got)),
                Ok(_) => {}
                Err(e) => store.fail(e),
            }
        });
    });
    let rows = move || {
        if !open.get() {
            return view! {};
        }
        match list.get_clone() {
            None => view! { p(class="hint mt-0") { (tr("Loading…")) } },
            Some(found) => {
                let proposals: Vec<(Id, Id)> = found
                    .memories
                    .iter()
                    .filter(|m| m.status == MemoryStatus::Proposed && m.may_decide)
                    .map(|m| (m.agent_id, m.id))
                    .collect();
                let bulk = match proposals.first() {
                    Some((agent, _)) => {
                        let (agent, ids): (Id, Vec<Id>) =
                            (*agent, proposals.iter().filter(|p| p.0 == *agent).map(|p| p.1).collect());
                        let words = plural(ids.len(), "{n} proposal waits for you.", "{n} proposals wait for you.");
                        view! {
                            div(class="flex flex-wrap items-center gap-1 rounded bg-[var(--hover)] p-1 pl-2 text-sm") {
                                span(class="min-w-0 flex-1") { (words) }
                                button(r#type="button", class="btn btn-small btn-glass", on:click=move |_| decide(store, agent, ids.clone(), true, changed)) {
                                    (icon("check-circle", "h-4 w-4")) (tr("Accept all"))
                                }
                            }
                        }
                    }
                    None => view! {},
                };
                let rows = untrack(|| {
                    searchable_list(store, found.memories, query, open_kinds, changed, tr("Search memories…"), tr("Search memories"), tr("Nothing yet."))
                });
                view! { (bulk) (rows) }
            }
        }
    };
    view! {
        div(class="space-y-1") {
            div(class="flex items-center gap-1 rounded bg-[var(--hover)] p-1 pl-2") {
                span(class="channel-badge h-9 w-9") { (icon("brain", "h-[18px] w-[18px]")) }
                div(class="min-w-0 flex-1") {
                    p(class="text-sm font-medium") { (tr("Memory")) }
                    p(class="text-xs text-muted") { (tr("What its agents remember for this channel. Its members read it; its leads correct it.")) }
                }
                button(r#type="button", class="btn btn-small btn-glass", aria-expanded=move || open.get().to_string(), on:click=move |_| open.set(!open.get())) {
                    (if open.get() { tr("Hide") } else { tr("Show") })
                }
            }
            (rows)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_browse_asks_for_what_it_shows() {
        let agent = polybius_protocol::testing::u(4);
        assert_eq!(browse_path(agent, None, Showing::Everything, ""), format!("/api/agents/{agent}/memory?status=active"));
        assert_eq!(
            browse_path(agent, Some(MemoryKind::Fact), Showing::Channels, " release day "),
            format!("/api/agents/{agent}/memory?status=active&audience=channel&kind=fact&q=release%20day")
        );
        assert_eq!(browse_path(agent, None, Showing::Proposed, ""), format!("/api/agents/{agent}/memory?status=proposed"));
        assert_eq!(browse_path(agent, None, Showing::Forgotten, ""), format!("/api/agents/{agent}/memory?status=forgotten"));
    }

    #[test]
    fn kinds_and_choices_have_their_words() {
        assert_eq!(kind_word(MemoryKind::Fact), "Fact");
        assert_eq!((kind_plural(MemoryKind::Fact), kind_plural(MemoryKind::Episode), kind_plural(MemoryKind::Skill)), ("Facts", "Episodes", "Skills"));
        let words: Vec<&str> = Showing::ALL.iter().map(|s| s.words()).collect();
        assert_eq!(words, ["Everything kept", "For the workspace", "For channels", "Its own notes", "Proposals", "Forgotten"]);
        assert_eq!(memories_words(1), "1 memory");
        assert_eq!(memories_words(3), "3 memories");
    }

    fn sample(id: i64, kind: MemoryKind, key: Option<&str>, summary: Option<&str>, text: &str) -> Memory {
        Memory {
            id: polybius_protocol::testing::u(id),
            agent_id: polybius_protocol::testing::u(2),
            kind,
            key: key.map(str::to_owned),
            summary: summary.map(str::to_owned),
            text: text.to_owned(),
            audience: Audience::Member,
            audience_id: Some(polybius_protocol::testing::u(1)),
            subject_id: Some(polybius_protocol::testing::u(1)),
            due_at: None,
            source_channel: None,
            source_thread: None,
            source_message: None,
            asked_by: None,
            written_by: None,
            pinned: false,
            status: MemoryStatus::Active,
            imported: false,
            revision: 1,
            reason: None,
            created_at: 1000,
            updated_at: 1000,
            may_edit: true,
            may_erase: true,
            may_decide: false,
        }
    }

    #[test]
    fn memories_group_by_kind_and_omit_empty_kinds() {
        let grouped = group_by_kind(vec![
            sample(1, MemoryKind::Episode, None, None, "Shipped round 6"),
            sample(2, MemoryKind::Fact, Some("pref.lang"), None, "Prefers concise replies"),
            sample(3, MemoryKind::Episode, None, None, "Reviewed browser glass"),
        ]);
        assert_eq!(grouped.len(), 2);
        assert_eq!(grouped[0].0, MemoryKind::Fact);
        assert_eq!(grouped[0].1.len(), 1);
        assert_eq!(grouped[1].0, MemoryKind::Episode);
        assert_eq!(grouped[1].1.len(), 2);
    }

    #[test]
    fn memory_search_matches_all_words_across_key_summary_and_text() {
        let fact = sample(1, MemoryKind::Fact, Some("release.day"), None, "Releases ship on Fridays.");
        let skill = sample(2, MemoryKind::Skill, Some("ci-run"), Some("Run the full CI suite"), "Use nice -n 19.");
        assert!(memory_matches(&fact, &search_words("")));
        assert!(memory_matches(&fact, &search_words("RELEASE friday")));
        assert!(!memory_matches(&fact, &search_words("release monday")));
        assert!(memory_matches(&skill, &search_words("ci-run nice")));
        assert!(memory_matches(&skill, &search_words("FULL suite")));
        assert!(!memory_matches(&skill, &search_words("friday")));
    }
}
