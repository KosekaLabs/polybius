//! An agent at work, above the composer: what it is doing now ("Running cargo test") and for how long, or that it waits
//! for another piece of work, with a Stop button for the one who asked and the admins.

use gloo_timers::callback::Interval;
use polybius_protocol::{AgentJob, Id, StopAgent};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{api, store::Store, ui::icon};

/// How long something has been going on: `4:07`, or `1:04:07`.
fn elapsed(ms: f64) -> String {
    #[allow(clippy::cast_possible_truncation)]
    let s = if ms.is_finite() && ms > 0.0 { (ms / 1000.0) as i64 } else { 0 };
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// What a piece of work is doing now, in words.
fn step_of(job: &AgentJob) -> String {
    if job.waiting {
        "Waiting for another job to finish".to_owned()
    } else if job.step.is_empty() {
        "Starting".to_owned()
    } else {
        job.step.clone()
    }
}

/// The agent at work here, if one is: in a conversation, in it or any of its threads; in a thread, in that thread.
pub fn progress(store: Store, channel_id: Id, thread_root: Option<Id>) -> View {
    let now = create_signal(js_sys::Date::now());
    let ticker = Interval::new(1_000, move || {
        if now.is_alive() {
            now.set(js_sys::Date::now());
        }
    });
    on_cleanup(move || drop(ticker));
    // The agent at work here (the conversation, the thread and the agent), and how its work goes, once that is known.
    let here = create_selector(move || {
        store.thinking.with(|t| {
            t.iter()
                .find(|(channel, root, _)| *channel == channel_id && (thread_root.is_none() || *root == thread_root))
                .copied()
        })
    });
    let job = create_selector(move || {
        let (channel, root, agent) = here.get()?;
        // The one working first, then the ones waiting their turn.
        store.jobs.with(|jobs| {
            let here = |j: &&AgentJob| (j.channel_id, j.thread_root, j.user_id) == (channel, root, agent);
            jobs.iter().filter(here).find(|j| !j.waiting).or_else(|| jobs.iter().find(here)).cloned()
        })
    });
    // The chip is made again only when what it is made of changes, not at each step (its step and clock follow).
    let frame = create_selector(move || {
        let (_, root, agent) = here.get()?;
        let asker = job.with(|j| j.as_ref().map(|j| j.asker_id));
        Some((agent, root.is_some() && thread_root.is_none(), asker))
    });
    // Once Stop is pressed, it stays pressed while the work comes to an end (its steps still change meanwhile).
    let stopping = create_signal(false);
    create_effect(move || {
        let gone = frame.with(Option::is_none);
        if gone && stopping.get_untracked() {
            stopping.set(false);
        }
    });
    view! {
        (match frame.get() {
            Some((agent, in_thread, asker)) => chip(store, agent, in_thread, asker, job, now, stopping),
            None => view! {},
        })
    }
}

/// The agent at work, as shown: its picture, where, what it is doing now, for how long, and Stop for those who may
/// (`asker` is who asked, once the work is known; before that, it is only thinking).
fn chip(
    store: Store,
    agent: Id,
    in_thread: bool,
    asker: Option<Id>,
    job: ReadSignal<Option<AgentJob>>,
    now: Signal<f64>,
    stopping: Signal<bool>,
) -> View {
    let name = store.user(agent).map_or_else(|| "The agent".to_owned(), |u| u.display_name);
    let picture = crate::ui::avatar(store, agent, "h-6 w-6 text-[10px]");
    let Some(asker) = asker else {
        let text = if in_thread { format!("{name} is answering in a thread") } else { format!("{name} is thinking") };
        return view! {
            div(class="glass-chip spawn mb-1 flex w-fit items-center gap-1 rounded-full py-1/3 pr-1 pl-1/3", role="status") {
                (picture)
                span(class="text-xs font-medium text-muted") { (text) }
                span(class="thinking-dots", aria-hidden="true") { i() i() i() }
            }
        };
    };
    let who = if in_thread { format!("{name}, in a thread") } else { name };
    let step = move || job.with(|j| j.as_ref().map(step_of).unwrap_or_default());
    let clock = move || {
        #[allow(clippy::cast_precision_loss)]
        let started = job.with(|j| j.as_ref().map(|j| j.started_at as f64));
        started.map(|started| elapsed(now.get() - started)).unwrap_or_default()
    };
    let may_stop = store.me.with_untracked(|me| me.as_ref().is_some_and(|u| u.is_admin || u.id == asker));
    let stop = move |_| {
        let place = job.with_untracked(|j| {
            j.as_ref().map(|j| StopAgent { channel_id: j.channel_id, thread_root: j.thread_root, id: Some(j.id) })
        });
        let Some(place) = place else { return };
        if stopping.get_untracked() {
            return;
        }
        stopping.set(true);
        spawn_local(async move {
            if let Err(e) = api::post::<()>("/api/agent/stop", &place).await {
                store.notice.set(Some(e.message));
                if stopping.is_alive() {
                    stopping.set(false);
                }
            }
        });
    };
    let button = if may_stop {
        let symbol = icon("bold/stop", "h-4 w-4");
        view! {
            button(
                r#type="button",
                class="btn btn-small btn-danger shrink-0",
                aria-label="Stop the work",
                disabled=move || stopping.get(),
                on:click=stop,
            ) {
                (symbol)
                span { (if stopping.get() { "Stopping" } else { "Stop" }) }
            }
        }
    } else {
        view! {}
    };
    view! {
        div(
            class="glass-chip spawn mb-1 flex w-fit max-w-full items-center gap-1 rounded-full py-1/3 pr-1/3 pl-1/3",
            role="status",
        ) {
            (picture)
            div(class="flex min-w-0 flex-col leading-tight") {
                span(class="truncate text-xs font-medium") { (who) }
                span(class="truncate text-xs text-muted", title=step) { (step()) }
            }
            span(class="shrink-0 text-xs tabular-nums text-faint") { (clock()) }
            span(class="thinking-dots shrink-0", aria-hidden="true") { i() i() i() }
            (button)
        }
    }
}
