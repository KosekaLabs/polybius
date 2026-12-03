//! The tasks: what people asked to be done, in ranked lists, one per channel (its Tasks, in the stage's toggle) and one
//! for the workspace (what is tied to no channel). The workspace's view (the sidebar's Tasks) shows every list the
//! person sees: the workspace's, then each channel's with tasks. The agents keep them with their tools as they work:
//! every request becomes a task, and they do them in order, the first first.
//!
//! Here a person adds a task (it goes last), opens one to read it whole, edits or drops one they asked for, closes one
//! as done, and, a head (or a channel's lead, in its list), sets the order: dragging a task by its rank
//! (`public/ui/reorder.js`, the list named `tasks:<channel's identifier, or workspace>`), or moving it first. The open
//! tasks of every list they see are kept in the store and read again as any list changes (`Event::TasksChanged`); a
//! list's latest closed ones are read when asked for.
//!
//! Each task shows its identifier, discreetly, at the end of its row: a click copies its link (`/?t=<id>`). Followed, a
//! link opens the workspace's view on the task (`go_to`): its list's card shows, unfolding what was done if the task
//! was closed since, and the task comes into view, lit up a moment.

use std::cell::Cell;

use polybius_protocol::{
    Event, Id, NewTask, Task, TaskChange, TaskOrder, TaskOutcome, TaskState,
    access::Act,
};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{tr, trf},
    store::{Screen, Store},
    ui::icon,
};

/// Reads again the open tasks of every list the person sees (`read_open`), in the background.
pub fn load(store: Store) {
    spawn_local(async move {
        let _ = read_open(store).await;
    });
}

/// Reads again the open tasks of every list the person sees, and answers once the store holds this reading or a later
/// one. Several asked close together: an answer is taken unless one asked after it is in the store already, so an older
/// one arriving last never brings back a task that left.
pub async fn read_open(store: Store) -> api::ApiResult<()> {
    thread_local! {
        static ASKED: Cell<u64> = const { Cell::new(0) };
        // (The reading the store holds.)
        static TAKEN: Cell<u64> = const { Cell::new(0) };
    }
    let asked = ASKED.with(|n| {
        n.set(n.get() + 1);
        n.get()
    });
    let tasks = api::get::<Vec<Task>>("/api/tasks").await?;
    if TAKEN.with(Cell::get) < asked {
        TAKEN.with(|n| n.set(asked));
        store.tasks.set(tasks);
        store.tasks_changed.update(|n| *n += 1);
    }
    Ok(())
}

/// A list changed, wherever it is: the open tasks are read again (and a list's closed ones, where they show).
pub fn heard(store: Store, event: &Event) {
    if matches!(event, Event::TasksChanged { .. }) {
        load(store);
    }
}

/// The task a link led to (`go_to`), until the Tasks show it, and whether what it shows among has been read: the open
/// lists, for a task among them; else its list's latest closed ones (with it pinned among them, `Store::task_pin`).
/// Until then, it is not looked for (`ui::light_up`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub task: Task,
    pub read: bool,
}

/// Follows a link to the task `id` (`/?t=<id>`): the workspace's view opens on it, open or closed, once the open lists
/// are read (a link opening the app comes before them). One that is gone, or in a list the person does not see, is said
/// so, as is one in a channel they are not in, whose card the view does not show. Only the latest link followed is:
/// one followed before it is let go, its task no longer looked for nor kept among the closed ones.
pub fn go_to(store: Store, id: String) {
    thread_local! {
        static FOLLOWED: Cell<u64> = const { Cell::new(0) };
    }
    let this = FOLLOWED.with(|n| {
        n.set(n.get() + 1);
        n.get()
    });
    let latest = move || FOLLOWED.with(Cell::get) == this;
    store.task_target.set(None);
    store.task_pin.set(None);
    spawn_local(async move {
        let found = api::get::<Task>(&format!("/api/tasks/{id}")).await;
        if !latest() {
            return;
        }
        let task = match found {
            Ok(task) => task,
            Err(e) if e.status == 404 => {
                store.notice.set(Some(tr("That task is gone, or in a list you cannot see.").into()));
                return;
            }
            Err(e) => return store.fail(e),
        };
        if task.channel_id.is_some_and(|channel| store.channel(channel).is_none()) {
            store.notice.set(Some(tr("That task is in a channel you are not in: it cannot be shown here.").into()));
            return;
        }
        let read = read_open(store).await;
        if !latest() {
            return;
        }
        if let Err(e) = read {
            return store.fail(e);
        }
        // Among the open lists as read now, or else with its list's closed tasks (`closed_section`): closed since the
        // link was followed, or open again, it is shown where it is now.
        let open = store.tasks.with_untracked(|all| all.iter().any(|t| t.id == task.id));
        if !open {
            store.task_pin.set(Some(task.clone()));
        }
        store.task_target.set(Some(Target { task, read: open }));
        show(store);
    });
}

/// Opens the workspace's view of every list, read again.
pub fn open(store: Store) {
    load(store);
    show(store);
}

/// Shows the workspace's view of every list (cross-faded, unless the sidebar slides away over it on a phone).
fn show(store: Store) {
    if store.screen.get_untracked() == Screen::Tasks {
        store.sidebar_open.set(false);
    } else if store.sidebar_open.get_untracked() {
        store.screen.set(Screen::Tasks);
        store.sidebar_open.set(false);
    } else {
        crate::ui::cross_fade(move || store.screen.set(Screen::Tasks));
    }
}

/// The key of a list (as the server's `GET /api/tasks?channel=` takes it): its channel's identifier, `workspace` for
/// the workspace's.
fn key(channel: Option<Id>) -> String {
    channel.map_or_else(|| WORKSPACE_LIST.to_owned(), |id| id.to_string())
}

/// The key of the workspace's list (`key`).
const WORKSPACE_LIST: &str = "workspace";

/// The list a key names (`key`): a channel's, or the workspace's (none); none at all for what names no list.
fn list_of_key(key: &str) -> Option<Option<Id>> {
    if key == WORKSPACE_LIST {
        return Some(None);
    }
    Id::parse(key).map(Some)
}

/// Whether the person may add to the list (and close its tasks as done): a channel's, if they may have it changed (in
/// it, or a head); the workspace's, anyone.
fn may_add(store: Store, channel: Option<Id>) -> bool {
    match channel {
        None => true,
        Some(id) => {
            store.may(Act::ReachEveryChannel) || store.channel(id).is_some_and(|c| c.members.iter().any(|m| store.is_me(*m)))
        }
    }
}

/// Whether the person may set the list's order: a head, or (a channel's list) one of its leads.
fn may_rank(store: Store, channel: Option<Id>) -> bool {
    match channel {
        None => store.may(Act::RankTasks),
        Some(id) => store.may_in(Act::RankTasks, id),
    }
}

/// Whether the person may edit or drop `task`: they asked for it, or they may set the order.
fn may_change(store: Store, task: &Task) -> bool {
    store.is_me(task.asked_by) || may_rank(store, task.channel_id)
}

/// The name of whoever `id` is.
fn name(store: Store, id: Id) -> String {
    store.user(id).map(|u| u.display_name).unwrap_or_else(|| tr("someone no longer here").to_owned())
}

/// The sidebar's pill: the workspace's view of the tasks, with how many are open in the lists the person sees.
pub fn side_pill(store: Store) -> View {
    let count = create_selector(move || store.tasks.with(Vec::len));
    let current = create_selector(move || store.screen.get() == Screen::Tasks);
    view! {
        div(class="side-entry tasks-entry") {
            button(
                r#type="button",
                class=move || if current.get() { "row-pill side-row tasks-pill active" } else { "row-pill side-row tasks-pill" },
                aria-current=move || if current.get() { "page" } else { "false" },
                aria-label=move || trf("Tasks: {count}", &[("count", &count.get().to_string())]),
                on:click=move |_| open(store),
            ) {
                span(class="channel-badge tasks-badge h-9 w-9 flex-none") { (icon("checklist-minimalistic", "h-[18px] w-[18px]")) }
                span(class="min-w-0 flex-1 truncate") { (tr("Tasks")) }
                (move || {
                    let n = count.get();
                    if n > 0 { view! { span(class="unread-count tasks-count") { (n.to_string()) } } } else { view! {} }
                })
            }
        }
    }
}

/// The workspace's view: the workspace's list, then each channel's with open tasks (or a task a link led to), in the
/// sidebar's order. The task a link led to comes into view, lit up (`go_to`).
#[component]
pub fn TasksView() -> View {
    let store = use_context::<Store>();
    let channels = create_memo(move || {
        let order = store.channels.with(|all| all.iter().map(|c| c.id).collect::<Vec<_>>());
        let with_tasks: std::collections::HashSet<Id> = store.tasks.with(|t| t.iter().filter_map(|t| t.channel_id).collect());
        // (The channel of the task a link led to shows too, open tasks or not, while that task is looked for or kept
        // among its closed ones: no longer once the link's job is done.)
        let led = store.task_target.with(|t| t.as_ref().and_then(|t| t.task.channel_id));
        let pinned = store.task_pin.with(|t| t.as_ref().and_then(|t| t.channel_id));
        order.into_iter().filter(|id| with_tasks.contains(id) || [led, pinned].contains(&Some(*id))).collect::<Vec<_>>()
    });
    let page = create_node_ref();
    let missing = Some(tr("That task could not be shown here."));
    let (key, read, scroll) = (|t: &Target| t.task.id.clone(), |t: &Target| t.read, web_sys::ScrollBehavior::Smooth);
    crate::ui::light_up(store.task_target, page, "data-task", key, read, missing, scroll);
    view! {
        section(class="tasks-page relative h-full") {
            header(class="main-head absolute inset-x-0 top-0 z-30 pl-[var(--edge-left,var(--space))] pr-[var(--edge-right,var(--space))] pb-1/3", data-size-var="--header-height", data-size-var-on=".main-area") {
                div(class="flex h-[var(--entry-height)] w-full items-center gap-1 pl-1/3") {
                    (crate::ui::channel_badge(Some("checklist-minimalistic".to_owned()), "h-9 w-9 flex-none", "h-[18px] w-[18px]"))
                    h1(class="min-w-0 flex-1 truncate px-1/3 text-[15px] font-semibold leading-tight tracking-tight") { (tr("Tasks")) }
                }
            }
            div(
                r#ref=page,
                class="absolute inset-0 overflow-y-auto overflow-x-hidden pl-[var(--edge-left,var(--space))] pr-[var(--edge-right,var(--space))]",
                style="padding-top: calc(var(--header-height, 64px) + var(--header-ramp)); padding-bottom: calc(var(--stage-foot, var(--composer-height, 90px)) + var(--composer-ramp));",
            ) {
                div(class="mx-auto w-full max-w-[60rem] space-y-[var(--space)] py-1") {
                    section(class="glass pane tasks-pane p-2") {
                        h2(class="tasks-heading") { (tr("The workspace")) }
                        p(class="tasks-about") { (tr("What is tied to no channel.")) }
                        (task_list(store, None, true))
                    }
                    Keyed(
                        list=channels,
                        view=move |id| {
                            let title = store.channel(id).map(|c| store.title(&c)).unwrap_or_default();
                            view! {
                                section(class="glass pane tasks-pane p-2") {
                                    div(class="tasks-heading-row") {
                                        h2(class="tasks-heading") { (title) }
                                        button(
                                            r#type="button",
                                            class="btn btn-ghost waiting-open",
                                            on:click=move |_| open_in_channel(store, id),
                                        ) {
                                            (icon("arrow-right-up", "h-4 w-4"))
                                            span { (tr("Open in the channel")) }
                                        }
                                    }
                                    (task_list(store, Some(id), true))
                                }
                            }
                        },
                        key=|id| *id,
                    )
                }
            }
        }
    }
}

/// Opens a channel's own Tasks.
fn open_in_channel(store: Store, id: Id) {
    crate::ui::cross_fade(move || {
        store.open(id);
        store.pane.set(crate::store::Pane::Tasks);
        store.screen.set(Screen::Chat);
    });
}

/// A channel's Tasks, in its stage: its list, then its latest closed tasks.
pub fn channel_pane(store: Store, id: Id) -> View {
    view! {
        div(class="mx-auto w-full max-w-2xl") {
            section(class="glass pane tasks-pane p-2") {
                h2(class="tasks-heading") { (tr("Tasks")) }
                (task_list(store, Some(id), false))
            }
        }
    }
}

/// A list: the box to add a task (for those who may), its open tasks in order (dragged by their ranks, for those who
/// may set the order), then, when asked for, its latest closed ones. Each row is kept by its task's identifier and
/// reads its task from the store, so a change elsewhere (another list, another task) leaves an open task and its edit
/// as they are. In the workspace's view (`linked`), it shows the closed task a link led to (`go_to`) among the others;
/// a channel's own pane leaves links to the workspace's view.
fn task_list(store: Store, channel: Option<Id>, linked: bool) -> View {
    let list_key = key(channel);
    let ids = create_selector(move || {
        store.tasks.with(|all| all.iter().filter(|t| t.channel_id == channel).map(|t| t.id.clone()).collect::<Vec<_>>())
    });
    let ranks = create_selector(move || may_rank(store, channel));
    let open_id = create_signal(None::<String>);
    view! {
        div(class="tasks-list-wrap") {
            (if may_add(store, channel) { add_box(store, channel) } else { view! {} })
            (move || if ids.with(Vec::is_empty) {
                view! { p(class="tasks-empty") { (tr("Nothing to do here.")) } }
            } else {
                view! {}
            })
            ol(
                class="tasks-list",
                data-reorder=format!("tasks:{list_key}"),
                data-reorder-drag=move || ranks.get().then_some(""),
            ) {
                Keyed(list=ids, view=move |id| row(store, id, open_id), key=|id| id.clone())
            }
            (closed_section(store, channel, linked))
        }
    }
}

/// The box that adds a task to the list, last: its title, and what it is in full when the person opens it.
fn add_box(store: Store, channel: Option<Id>) -> View {
    let title = create_signal(String::new());
    let text = create_signal(String::new());
    let more = create_signal(false);
    let busy = create_signal(false);
    let add = move || {
        let given = title.get_clone_untracked();
        if given.trim().is_empty() || busy.get_untracked() {
            return;
        }
        busy.set(true);
        let form = NewTask { channel_id: channel, title: given, text: text.get_clone_untracked(), rank: None };
        spawn_local(async move {
            match api::post::<Task>("/api/tasks", &form).await {
                Ok(task) => {
                    store.tasks.update(|all| {
                        if !all.iter().any(|t| t.id == task.id) {
                            all.push(task);
                        }
                    });
                    // (The box may be gone meanwhile: another pane, another channel.)
                    if title.is_alive() {
                        title.set(String::new());
                        text.set(String::new());
                        more.set(false);
                    }
                }
                Err(e) => store.fail(e),
            }
            if busy.is_alive() {
                busy.set(false);
            }
        });
    };
    view! {
        form(class="tasks-add", on:submit=move |e: web_sys::SubmitEvent| {
            e.prevent_default();
            add();
        }) {
            div(class="tasks-add-line") {
                input(
                    class="field",
                    maxlength="200",
                    placeholder=tr("Add a task…"),
                    aria-label=tr("A new task"),
                    bind:value=title,
                )
                button(
                    r#type="button",
                    class="btn btn-icon",
                    title=tr("Say more"),
                    aria-label=tr("Say more"),
                    aria-pressed=move || more.get().to_string(),
                    on:click=move |_| more.set(!more.get_untracked()),
                ) { (icon("pen", "h-4 w-4")) }
                button(r#type="submit", class="btn btn-primary", disabled=move || busy.get() || title.with(|t| t.trim().is_empty())) {
                    (tr("Add"))
                }
            }
            (move || if more.get() {
                view! {
                    textarea(class="field tasks-add-text", rows="4", maxlength="16000", placeholder=tr("What is asked, in full…"), bind:value=text)
                }
            } else {
                view! {}
            })
        }
    }
}

/// Where a task stands, in words.
fn state_words(store: Store, task: &Task) -> Option<String> {
    match task.state {
        TaskState::Open => None,
        TaskState::UnderWay => Some(match task.agent_id {
            Some(agent) => trf("Under way: {name}", &[("name", &name(store, agent))]),
            None => tr("Under way").to_owned(),
        }),
        TaskState::Waiting => Some(trf("Waiting on {what}", &[("what", &task.waiting_on)])),
    }
}

/// The class of a task's state, as its row shows it.
fn state_class(state: TaskState) -> &'static str {
    match state {
        TaskState::Open => "tasks-state",
        TaskState::UnderWay => "tasks-state under-way",
        TaskState::Waiting => "tasks-state waiting",
    }
}

/// Who asked for a task, and when.
fn asked_words(store: Store, task: &Task) -> String {
    let when = format!("{} {}", crate::time::day(task.created_at), crate::time::clock(task.created_at));
    trf("Asked by {name}, {when}", &[("name", &name(store, task.asked_by)), ("when", &when)])
}

/// A task's identifier, at the end of its row: discreet, and a click copies the task's link (`/?t=<id>`), which opens
/// it from anywhere (`go_to`).
fn id_pill(store: Store, id: String) -> View {
    let label = id.clone();
    let link = move || crate::doc_links::absolute(&crate::doc_links::task_address(&id));
    crate::code::copy_pill(store, "sha tasks-id", label, "link-minimalistic-2", tr("Copy the task's link"), tr("Link copied"), link)
}

/// A task of the list, `id`, as the store has it now: its rank (by which it is dragged), its title, where it stands
/// and its identifier; opened, what it is in full and what one may do with it.
fn row(store: Store, id: String, open_id: Signal<Option<String>>) -> View {
    let task = {
        let id = id.clone();
        create_selector(move || store.tasks.with(|all| all.iter().find(|t| t.id == id).cloned()))
    };
    let opened = {
        let id = id.clone();
        create_selector(move || open_id.with(|open| open.as_ref() == Some(&id)))
    };
    let rank = move || task.with(|t| t.as_ref().map(|t| t.rank.to_string()).unwrap_or_default());
    let rank_said = move || trf("Rank {rank}", &[("rank", &rank())]);
    let title = move || task.with(|t| t.as_ref().map(|t| t.title.clone()).unwrap_or_default());
    let asked = move || task.with(|t| t.as_ref().map(|t| asked_words(store, t)).unwrap_or_default());
    let state = move || task.with(|t| t.as_ref().and_then(|t| state_words(store, t).map(|words| (state_class(t.state), words))));
    let patched = move || task.with(|t| t.as_ref().is_some_and(|t| t.patch.is_some()));
    let pill = id_pill(store, id.clone());
    let reorder_id = id.clone();
    view! {
        li(class=move || if opened.get() { "tasks-row open" } else { "tasks-row" }, data-reorder-id=reorder_id, data-task=id) {
            div(class="tasks-row-line") {
                span(class="tasks-rank", data-reorder-handle="", aria-label=rank_said) { (rank) }
                button(
                    r#type="button",
                    class="tasks-title",
                    aria-expanded=move || opened.get().to_string(),
                    on:click=move |_| open_id.set(if opened.get_untracked() {
                        None
                    } else {
                        task.with_untracked(|t| t.as_ref().map(|t| t.id.clone()))
                    }),
                ) {
                    span(class="tasks-title-text") { (title) }
                    span(class="search-meta") {
                        (move || match state() {
                            Some((class, words)) => view! { span(class=class) { (words) } },
                            None => view! {},
                        })
                        (move || if patched() {
                            view! { span(class="tasks-state patched") { (tr("Patched for now")) } }
                        } else {
                            view! {}
                        })
                        span { (asked) }
                    }
                }
                (pill)
            }
            (move || if opened.get() { untrack(|| details(store, task)) } else { view! {} })
        }
    }
}

/// An open task in full, as the store has it now (`task`): its text, and what the person may do with it. Its own
/// signals may be gone by the time the server answers (the task left the list, or the row was closed): each is set only
/// while it lives.
fn details(store: Store, task: ReadSignal<Option<Task>>) -> View {
    let editing = create_signal(false);
    let title = create_signal(String::new());
    let text = create_signal(String::new());
    let busy = create_signal(false);
    let exists = create_selector(move || task.with(Option::is_some));
    let change = move |form: TaskChange| {
        let Some(id) = task.with_untracked(|t| t.as_ref().map(|t| t.id.clone())) else { return };
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        // (A task moved changes the others' ranks too: the list is read again.)
        let moved = form.rank.is_some();
        spawn_local(async move {
            match api::patch::<Task>(&format!("/api/tasks/{id}"), &form).await {
                Ok(changed) => {
                    store.tasks.update(|all| {
                        if changed.outcome.is_some() {
                            all.retain(|t| t.id != changed.id);
                        } else if let Some(t) = all.iter_mut().find(|t| t.id == changed.id) {
                            *t = changed;
                        }
                    });
                    if moved {
                        load(store);
                    }
                    if editing.is_alive() {
                        editing.set(false);
                    }
                }
                Err(e) => store.fail(e),
            }
            if busy.is_alive() {
                busy.set(false);
            }
        });
    };
    let usernames: Vec<String> = store.users.with_untracked(|us| us.iter().map(|u| u.username.clone()).collect());
    view! {
        div(class="tasks-details") {
            // (The form follows only whether it is edited and the task is still there: a change of the task meanwhile
            // never rebuilds it under the person's hands.)
            (move || {
                if !exists.get() {
                    return view! {};
                }
                if editing.get() {
                    return view! {
                        form(class="tasks-edit", on:submit=move |e: web_sys::SubmitEvent| {
                            e.prevent_default();
                            change(TaskChange {
                                title: Some(title.get_clone_untracked()),
                                text: Some(text.get_clone_untracked()),
                                ..TaskChange::default()
                            });
                        }) {
                            input(class="field", maxlength="200", aria-label=tr("The task's title"), bind:value=title)
                            textarea(class="field tasks-add-text", rows="6", maxlength="16000", aria-label=tr("What is asked, in full"), bind:value=text)
                            div(class="tasks-actions") {
                                button(r#type="submit", class="btn btn-small btn-primary", disabled=move || busy.get()) { (tr("Save")) }
                                button(r#type="button", class="btn btn-small btn-glass", on:click=move |_| editing.set(false)) { (tr("Cancel")) }
                            }
                        }
                    };
                }
                let usernames = usernames.clone();
                view! { (move || {
                let Some(now) = task.get_clone() else { return view! {} };
                let html = crate::markdown::render(&now.text, &usernames, None);
                let has_text = !now.text.trim().is_empty();
                let changes = may_change(store, &now);
                let ranks = may_rank(store, now.channel_id) && now.rank > 1;
                let closes = may_add(store, now.channel_id);
                let message = now.message_id;
                let added_by = (now.added_by != now.asked_by).then(|| trf("Put in by {name}", &[("name", &name(store, now.added_by))]));
                let (old_title, old_text) = (now.title.clone(), now.text.clone());
                let patch = now.patch.as_ref().map(|p| (p.landed.clone(), p.final_solution.clone()));
                view! {
                    (if has_text {
                        view! {
                            div(
                                class="message-body tasks-text",
                                dangerously_set_inner_html=html,
                                on:click=crate::notes::follow_link,
                            )
                        }
                    } else {
                        view! {}
                    })
                    (match added_by {
                        Some(words) => view! { p(class="search-meta") { (words) } },
                        None => view! {},
                    })
                    (match patch {
                        Some((landed, final_solution)) => view! {
                            div(class="tasks-patch") {
                                p { (trf("For now: {what}", &[("what", &landed)])) }
                                p { (trf("The final solution, still to come: {what}", &[("what", &final_solution)])) }
                            }
                        },
                        None => view! {},
                    })
                    div(class="tasks-actions") {
                        (if closes {
                            view! {
                                button(
                                    r#type="button",
                                    class="btn btn-small btn-primary",
                                    disabled=move || busy.get(),
                                    on:click=move |_| {
                                        change(TaskChange { close: Some(TaskOutcome::Done), ..TaskChange::default() });
                                    },
                                ) {
                                    (icon("check-circle", "h-4 w-4"))
                                    span { (tr("Done")) }
                                }
                            }
                        } else {
                            view! {}
                        })
                        (if ranks {
                            view! {
                                button(
                                    r#type="button",
                                    class="btn btn-small btn-glass",
                                    disabled=move || busy.get(),
                                    on:click=move |_| {
                                        crate::ui::before_reorder();
                                        change(TaskChange { rank: Some(1), ..TaskChange::default() });
                                    },
                                ) {
                                    (icon("double-alt-arrow-up", "h-4 w-4"))
                                    span { (tr("Move first")) }
                                }
                            }
                        } else {
                            view! {}
                        })
                        (if changes {
                            let (old_title, old_text) = (old_title.clone(), old_text.clone());
                            view! {
                                button(r#type="button", class="btn btn-small btn-glass", on:click=move |_| {
                                    title.set(old_title.clone());
                                    text.set(old_text.clone());
                                    editing.set(true);
                                }) {
                                    (icon("pen", "h-4 w-4"))
                                    span { (tr("Edit")) }
                                }
                                button(
                                    r#type="button",
                                    class="btn btn-small btn-danger",
                                    disabled=move || busy.get(),
                                    on:click=move |_| {
                                        change(TaskChange { close: Some(TaskOutcome::Dropped), ..TaskChange::default() });
                                    },
                                ) {
                                    (icon("close-circle", "h-4 w-4"))
                                    span { (tr("Drop")) }
                                }
                            }
                        } else {
                            view! {}
                        })
                        (match message {
                            Some(at) => view! {
                                button(r#type="button", class="btn btn-ghost waiting-open", on:click=move |_| store.go_to_message(at)) {
                                    (icon("arrow-right-up", "h-4 w-4"))
                                    span { (tr("Where it was asked")) }
                                }
                            },
                            None => view! {},
                        })
                    }
                }
                }) }
            })
        }
    }
}

/// The list's latest closed tasks, read when the person asks for them (and again as the list changes while they show).
/// In the workspace's view (`linked`), also as a link leads to one of them (`go_to`): that one is kept among them
/// (`Store::task_pin`), even when it closed before the latest, put in its place by when it closed, until the person
/// folds them or follows another link.
fn closed_section(store: Store, channel: Option<Id>, linked: bool) -> View {
    let shown = create_signal(false);
    // (As read, and the reading asked last: only its answer is taken.)
    let latest = create_signal(None::<Vec<Task>>);
    let asked = create_signal(0u32);
    // (Whether the closed task a link led to is this list's, kept among its closed ones.)
    let pinned_here = move |t: &Option<Task>| linked && t.as_ref().is_some_and(|t| t.channel_id == channel);
    let closed = create_memo(move || {
        let found = latest.get_clone()?;
        let pinned = store.task_pin.with(|t| t.clone().filter(|_| pinned_here(t)));
        Some(with_pinned(store, found, pinned))
    });
    // (Whether the task a link led to waits for this list's closed ones to be read.)
    let led_here = move |t: &Option<Target>| linked && t.as_ref().is_some_and(|t| !t.read && t.task.channel_id == channel);
    let read = move || {
        let request = asked.get_untracked() + 1;
        asked.set(request);
        let path = format!("/api/tasks?channel={}&closed=true", key(channel));
        spawn_local(async move {
            let found = api::get::<Vec<Task>>(&path).await;
            if !asked.is_alive() || asked.get_untracked() != request {
                return;
            }
            // (The task a link led here, if it waits for this reading: it is looked for once read, or let go.)
            let led = store.task_target.with_untracked(led_here);
            match found {
                Ok(found) => {
                    latest.set(Some(found));
                    if led {
                        store.task_target.update(|t| {
                            if let Some(t) = t {
                                t.read = true;
                            }
                        });
                    }
                }
                Err(e) => {
                    if led {
                        store.task_target.set(None);
                    }
                    store.fail(e);
                }
            }
        });
    };
    create_effect(move || {
        store.tasks_changed.track();
        if untrack(|| shown.get()) {
            read();
        }
    });
    create_effect(move || {
        if store.task_target.with(led_here) {
            untrack(|| {
                if !shown.get() {
                    shown.set(true);
                }
                read();
            });
        }
    });
    let body = move || {
        if !shown.get() {
            return view! {};
        }
        match closed.get_clone() {
            None => view! { p(class="tasks-empty") { (tr("Loading…")) } },
            Some(found) if found.is_empty() => view! { p(class="tasks-empty") { (tr("Nothing done here yet.")) } },
            Some(found) => View::from(
                found
                    .into_iter()
                    .map(|task| {
                        let by = task.closed_by.map(|id| name(store, id)).unwrap_or_default();
                        let when = task.closed_at.map(|at| format!("{} {}", crate::time::day(at), crate::time::clock(at))).unwrap_or_default();
                        let said: [(&str, &dyn std::fmt::Display); 2] = [("name", &by), ("when", &when)];
                        let meta = match task.outcome {
                            Some(TaskOutcome::Dropped) => trf("Dropped by {name}, {when}", &said),
                            _ => trf("Done by {name}, {when}", &said),
                        };
                        let note = if task.note.is_empty() {
                            view! {}
                        } else {
                            let said = task.note.clone();
                            view! { span(class="tasks-note") { (said) } }
                        };
                        let title = task.title.clone();
                        let pill = id_pill(store, task.id.clone());
                        view! {
                            li(class="tasks-row closed", data-task=task.id) {
                                div(class="tasks-row-line") {
                                    div(class="tasks-title") {
                                        span(class="tasks-title-text") { (title) }
                                        span(class="search-meta") { span { (meta) } }
                                        (note)
                                    }
                                    (pill)
                                }
                            }
                        }
                    })
                    .collect::<Vec<_>>(),
            ),
        }
    };
    view! {
        div(class="tasks-closed") {
            button(
                r#type="button",
                class="btn btn-small btn-glass tasks-closed-toggle",
                aria-expanded=move || shown.get().to_string(),
                on:click=move |_| {
                    let now = !shown.get_untracked();
                    shown.set(now);
                    if now {
                        read();
                    } else if store.task_pin.with_untracked(pinned_here) {
                        store.task_pin.set(None);
                    }
                },
            ) {
                (icon("checklist", "h-4 w-4"))
                span { (move || if shown.get() { tr("Hide what was done") } else { tr("What was done lately") }) }
            }
            ol(class="tasks-list") { (body) }
        }
    }
}

/// A list's latest closed tasks as read (`found`, the latest first), with the closed task a link led to (`pinned`) in
/// its place by when it closed, if it is not among them; not if it is open again.
fn with_pinned(store: Store, mut found: Vec<Task>, pinned: Option<Task>) -> Vec<Task> {
    let Some(pinned) = pinned else { return found };
    let open_again = store.tasks.with_untracked(|open| open.iter().any(|t| t.id == pinned.id));
    if !open_again && !found.iter().any(|t| t.id == pinned.id) {
        let at = found.iter().position(|t| t.closed_at < pinned.closed_at).unwrap_or(found.len());
        found.insert(at, pinned);
    }
    found
}

/// The new order of a list a head (or lead) dragged a task in (`reorder.js`): it shows at once and goes to the server,
/// which tells everyone. `list` is the list's name (`tasks:<key>`), `ids` its tasks' identifiers in their new order.
pub fn reordered(store: Store, list: &str, ids: Vec<String>) {
    let Some(channel) = list.strip_prefix("tasks:").and_then(list_of_key) else { return };
    if !untrack(|| may_rank(store, channel)) {
        return;
    }
    crate::ui::before_reorder();
    store.tasks.update(|all| {
        let (mut these, others): (Vec<Task>, Vec<Task>) = all.drain(..).partition(|t| t.channel_id == channel);
        these.sort_by_key(|t| ids.iter().position(|id| *id == t.id).unwrap_or(usize::MAX));
        for (index, task) in these.iter_mut().enumerate() {
            task.rank = u32::try_from(index + 1).unwrap_or(u32::MAX);
        }
        *all = others;
        all.extend(these);
    });
    let form = TaskOrder { channel_id: channel, ids };
    spawn_local(async move {
        if let Err(e) = api::put::<Vec<Task>>("/api/tasks/order", &form).await {
            store.fail(e);
            load(store);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_ids::c;

    #[test]
    fn a_list_is_named_by_its_channel_or_as_the_workspaces() {
        assert_eq!(key(None), "workspace");
        assert_eq!(key(Some(c(4))), c(4).to_string());
        for list in [None, Some(c(4))] {
            assert_eq!(list_of_key(&key(list)), Some(list));
        }
        assert_eq!(list_of_key("0"), None);
        assert_eq!(list_of_key("nope"), None);
    }
}
