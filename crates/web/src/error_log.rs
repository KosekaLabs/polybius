//! The workspace's error log, in the Server view (those with a terminal on the server): what went wrong, one file a day
//! (`faults` on the server), a day's lines newest first, and the days before a press away. The agents read the same
//! with their `errors` tool.

use serde::Deserialize;
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{plural, tr},
    settings::card,
    store::Store,
    ui::icon,
};

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
struct Day {
    day: String,
    lines: Vec<String>,
    days: Vec<String>,
}

/// The Errors card: the day shown, its lines (newest first), and the days the log has.
pub fn error_log_card(store: Store) -> View {
    let shown = create_signal(None::<Day>);
    let open = move |day: Option<String>| {
        spawn_local(async move {
            let path = day.map_or_else(|| "/api/errors".to_owned(), |d| format!("/api/errors?day={d}"));
            match api::get::<Day>(&path).await {
                Ok(got) if shown.is_alive() => shown.set(Some(got)),
                Ok(_) => {}
                Err(e) => store.fail(e),
            }
        });
    };
    open(None);
    let body = move || {
        let Some(day) = shown.get_clone() else { return view! { p(class="hint") { (tr("Looking…")) } } };
        let count = plural(day.lines.len() as u64, "{n} error", "{n} errors");
        let lines = if day.lines.is_empty() {
            view! { p(class="hint mt-0") { (tr("Nothing went wrong that day.")) } }
        } else {
            let rows = day
                .lines
                .iter()
                .rev()
                .map(|line| {
                    let line = line.trim_start_matches("- ").to_owned();
                    view! { li(class="py-1/2 font-mono text-xs break-words") { (line) } }
                })
                .collect::<Vec<_>>();
            view! { ul(class="max-h-80 divide-y divide-border overflow-y-auto", data-scroll-edges="soft") { (rows) } }
        };
        let days = day
            .days
            .iter()
            .take(14)
            .map(|d| {
                let (d, current) = (d.clone(), *d == day.day);
                let label = d.clone();
                view! {
                    button(
                        r#type="button",
                        class=if current { "btn btn-small btn-glass text-text" } else { "btn btn-small" },
                        aria-pressed=current.to_string(),
                        on:click=move |_| open(Some(d.clone())),
                    ) { (label) }
                }
            })
            .collect::<Vec<_>>();
        view! {
            div(class="flex items-center justify-between gap-1") {
                span(class="text-sm font-medium") { (day.day.clone()) " · " (count) }
                button(r#type="button", class="btn btn-small btn-icon btn-glass", aria-label=tr("Refresh"), title=tr("Refresh"), on:click=move |_| open(Some(shown.with_untracked(|d| d.as_ref().map(|d| d.day.clone()).unwrap_or_default())).filter(|d| !d.is_empty()))) {
                    (icon("refresh", "h-4 w-4"))
                }
            }
            (lines)
            div(class="flex flex-wrap gap-1/3") { (days) }
            p(class="hint") { (tr("Each day in a file of its own, in UTC. The agents read it too, with their errors tool.")) }
        }
    };
    card(tr("Errors"), "", view! { div(class="space-y-1") { (body) } })
}
