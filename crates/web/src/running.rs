//! What an agent runs apart from its turns, under its work in the Agents card (the heads only): its commands in the
//! background of its sessions and its jobs, each with what it is for, where and for how long, and a Stop for each. Asked
//! again every few seconds while the card is in sight, and at once after a stop.

use gloo_timers::callback::Interval;
use polybius_protocol::{Id, Running, RunningKind, StopRunning};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{tr, trf},
    store::{Screen, Store},
    ui::icon,
};

/// How often the list is asked again while in sight, in milliseconds.
const EVERY_MS: u32 = 10_000;

/// How long something has run, in words: `under a minute`, `for 12 min`, `for 3 h 5 min`.
fn for_how_long(since: i64, now: i64) -> String {
    let seconds = u64::try_from((now - since).max(0) / 1000).unwrap_or_default();
    if seconds < 60 {
        tr("for under a minute").to_owned()
    } else {
        trf("for {time}", &[("time", &crate::profile::duration_words(seconds))])
    }
}

/// Where it runs, in words: its conversation (in a thread, when it is one).
fn place_words(running: &Running) -> String {
    let place = if running.place.is_empty() { tr("a conversation").to_owned() } else { running.place.clone() };
    if running.thread.is_some() { trf("{place}, in a thread", &[("place", &place)]) } else { place }
}

/// The list of what `agent` runs, with a Stop for each.
pub fn running_list(store: Store, agent: Id) -> View {
    let list = create_signal(None::<Vec<Running>>);
    let stopping = create_signal(Vec::<String>::new());
    let node = create_node_ref();
    let path = move || format!("/api/agents/{agent}/running");
    let ask = move || {
        spawn_local(async move {
            if let Ok(got) = api::get::<Vec<Running>>(&path()).await
                && list.is_alive()
                && list.with_untracked(|known| known.as_ref() != Some(&got))
            {
                list.set(Some(got));
            }
        });
    };
    ask();
    let ticker = Interval::new(EVERY_MS, move || {
        if list.is_alive() && store.screen.get_untracked() == Screen::WorkspaceSettings && crate::ui::in_sight(node) {
            ask();
        }
    });
    on_cleanup(move || drop(ticker));
    let stop = move |running: Running| {
        let key = format!("{:?}-{}", running.kind, running.id);
        if stopping.with_untracked(|s| s.contains(&key)) {
            return;
        }
        stopping.update(|s| s.push(key.clone()));
        let form =
            StopRunning { kind: running.kind, id: running.id.clone(), channel_id: running.channel_id, thread: running.thread };
        spawn_local(async move {
            let answer = api::post::<Vec<Running>>(&format!("/api/agents/{agent}/running/stop"), &form).await;
            if !list.is_alive() {
                return;
            }
            stopping.update(|s| s.retain(|k| *k != key));
            match answer {
                Ok(now) => list.set(Some(now)),
                Err(e) => {
                    store.fail(e);
                    ask();
                }
            }
        });
    };
    let rows = move || {
        let Some(all) = list.get_clone() else { return view! {} };
        if all.is_empty() {
            return view! { p(class="hint py-1/2") { (tr("Nothing runs in the background.")) } };
        }
        let now = js_sys::Date::now() as i64;
        all.into_iter()
            .map(|running| {
                let key = format!("{:?}-{}", running.kind, running.id);
                let busy = create_selector(move || stopping.with(|s| s.contains(&key)));
                let (glyph, kind) = match running.kind {
                    RunningKind::Command => ("programming", tr("Command")),
                    RunningKind::Job => ("clock-circle", tr("Job")),
                };
                let detail = format!("{kind} · {} · {}", place_words(&running), for_how_long(running.since, now));
                let what = running.what.clone();
                let label = trf("Stop {what}", &[("what", &what)]);
                let on_stop = move |_| stop(running.clone());
                view! {
                    li(class="setting-row py-1/2") {
                        span(class="flex min-w-0 items-start gap-1") {
                            (icon(glyph, "mt-1/2 h-4 w-4 shrink-0 text-muted"))
                            span(class="min-w-0") {
                                span(class="block truncate") { (what) }
                                span(class="block text-xs text-faint") { (detail) }
                            }
                        }
                        button(r#type="button", class="btn btn-small btn-danger shrink-0", aria-label=label, disabled=move || busy.get(), on:click=on_stop) {
                            (if busy.get() { tr("Stopping…") } else { tr("Stop") })
                        }
                    }
                }
            })
            .collect::<Vec<View>>()
            .into()
    };
    view! {
        div(r#ref=node) {
            span(class="label mb-0") { (tr("What runs")) }
            ul(class="divide-y divide-border text-sm") { (rows) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn how_long_and_where_in_words() {
        assert_eq!(for_how_long(0, 30_000), "for under a minute");
        assert_eq!(for_how_long(0, 12 * 60_000), "for 12 min");
        assert_eq!(for_how_long(0, 185 * 60_000), "for 3 h 5 min");
        let running = |place: &str, thread| Running {
            kind: RunningKind::Command,
            id: "b1".into(),
            what: "Run the tests".into(),
            channel_id: polybius_protocol::testing::c(1),
            thread,
            place: place.into(),
            since: 0,
        };
        assert_eq!(place_words(&running("#design", None)), "#design");
        assert_eq!(place_words(&running("@ada", Some(polybius_protocol::testing::m(4)))), "@ada, in a thread");
        assert_eq!(place_words(&running("", None)), "a conversation");
    }
}
