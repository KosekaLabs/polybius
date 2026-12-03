//! The Build folders card of the settings (the admin only): what Polybius's own build folders hold now (the agent's
//! build caches and the folder updates build in), the last clean (when, how much it freed, and whether it cleaned the
//! updates' folder, so the next update takes longer), a clean now, and how Polybius cleans them: by itself or not
//! (once a day at a quiet moment, and after each update), after how long unused a piece goes, and how large each
//! folder may grow. Each setting is saved as it is picked.

use polybius_protocol::{BUILD_LIMITS_GB, BUILD_UNUSED_DAYS, BuildClean, BuildFolder, Builds, EditBuilds};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    attachments::size_text,
    i18n::{plural, pluralf, tr, trf},
    menu::{Choice, Look, menu},
    settings::card,
    store::Store,
    ui::icon,
};

/// How many days, in words: weeks and months when they are whole.
fn days_in_words(days: u32) -> String {
    match days {
        d if d % 30 == 0 && d > 0 => plural(d / 30, "{n} month", "{n} months"),
        d if d % 7 == 0 && d > 0 => plural(d / 7, "{n} week", "{n} weeks"),
        d => plural(d, "{n} day", "{n} days"),
    }
}

/// The values a menu offers: those it always does, with the one set now among them if it is not one of them (set
/// elsewhere).
fn offered(always: &[u32], now: u32) -> Vec<u32> {
    let mut values = always.to_vec();
    if !values.contains(&now) {
        values.push(now);
        values.sort_unstable();
    }
    values
}

/// A size limit, in words.
fn gigabytes(gb: u32) -> String {
    trf("{n} GB", &[("n", &gb)])
}

/// What the folders hold, in words.
fn summary(builds: &Builds) -> String {
    match builds.folders.len() {
        0 => tr("No build folder yet.").to_owned(),
        n => pluralf(n, "{size} in {n} folder.", "{size} in {n} folders.", &[("size", &size_text(builds.size))]),
    }
}

/// The last clean, in words: when, what it freed, and whether the next update takes longer for it.
fn last_in_words(last: Option<&BuildClean>) -> String {
    match last {
        None => tr("Not cleaned yet.").to_owned(),
        Some(last) => clean_in_words(&crate::updates::moment(last.at), last),
    }
}

/// A clean, in words, said to have been `when` (`today at 04:10`).
fn clean_in_words(when: &str, last: &BuildClean) -> String {
    let said = if last.freed > 0 {
        trf("Last clean: {when}, {size} freed.", &[("when", &when), ("size", &size_text(last.freed))])
    } else {
        trf("Last clean: {when}, nothing to remove.", &[("when", &when)])
    };
    if last.updates {
        format!("{said} {}", tr("It cleaned the updates' folder too: the next update takes longer."))
    } else {
        said
    }
}

/// One folder's row: its name (and what it is for), where it is, and what it holds.
fn folder_row(folder: &BuildFolder) -> View {
    let name = if folder.updates { tr("Updates").to_owned() } else { folder.name.clone() };
    let path = folder.path.clone();
    let title = path.clone();
    let size = size_text(folder.size);
    view! {
        li(class="flex items-center justify-between gap-1 py-1/2 text-sm") {
            span(class="min-w-0 leading-tight") {
                span(class="block truncate") { (name) }
                span(class="block truncate text-xs text-faint", title=title) { (path) }
            }
            span(class="shrink-0 text-faint tabular-nums") { (size) }
        }
    }
}

/// A setting's row: its name, what it does, and its control.
pub(crate) fn setting(name: &'static str, what: &'static str, control: View) -> View {
    view! {
        li(class="setting-row py-1/2") {
            span {
                span(class="block") { (name) }
                span(class="block text-xs text-faint") { (what) }
            }
            (control)
        }
    }
}

/// The Build folders card (the admin only).
pub fn builds_card(store: Store) -> View {
    let info = create_signal(None::<Builds>);
    let busy = create_signal(false);
    spawn_local(async move {
        match api::get::<Builds>("/api/builds").await {
            Ok(builds) if info.is_alive() => info.set(Some(builds)),
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
    // Shown at once, saved; the server's answer (or, if it refuses, what it keeps) follows.
    let save = move |form: EditBuilds, shown: Builds| {
        let before = info.get_clone_untracked();
        info.set(Some(shown));
        spawn_local(async move {
            match api::put::<Builds>("/api/builds", &form).await {
                Ok(saved) if info.is_alive() => info.set(Some(saved)),
                Ok(_) => {}
                Err(e) => {
                    store.fail(e);
                    if info.is_alive() {
                        info.set(before);
                    }
                }
            }
        });
    };
    let on = create_selector(move || info.with(|i| i.as_ref().is_some_and(|i| i.on)));
    let set_on = move |value: bool| {
        if let Some(shown) = info.get_clone_untracked().filter(|i| i.on != value) {
            save(EditBuilds { on: Some(value), ..EditBuilds::default() }, Builds { on: value, ..shown });
        }
    };
    let days = create_selector(move || info.with(|i| i.as_ref().map(|i| i.unused_days)));
    let set_days = move |value: u32| {
        if let Some(shown) = info.get_clone_untracked().filter(|i| i.unused_days != value) {
            save(EditBuilds { unused_days: Some(value), ..EditBuilds::default() }, Builds { unused_days: value, ..shown });
        }
    };
    let limit = create_selector(move || info.with(|i| i.as_ref().map(|i| i.limit_gb)));
    let set_limit = move |value: u32| {
        if let Some(shown) = info.get_clone_untracked().filter(|i| i.limit_gb != value) {
            save(EditBuilds { limit_gb: Some(value), ..EditBuilds::default() }, Builds { limit_gb: value, ..shown });
        }
    };
    let clean_now = move |_| {
        busy.set(true);
        spawn_local(async move {
            let cleaned = api::post::<Builds>("/api/builds", &()).await;
            if !info.is_alive() {
                return;
            }
            busy.set(false);
            match cleaned {
                Ok(builds) => info.set(Some(builds)),
                Err(e) => store.fail(e),
            }
        });
    };
    let listing = move || match info.get_clone() {
        None => view! { p(class="hint mt-0") { (tr("Measuring…")) } },
        Some(builds) => {
            let rows = builds.folders.iter().map(folder_row).collect::<Vec<_>>();
            let summary = summary(&builds);
            let last = last_in_words(builds.last.as_ref());
            view! {
                p(class="text-sm text-muted") { (summary) " " (last) }
                ul(class="divide-y divide-border") { (rows) }
            }
        }
    };
    // The menus, each rebuilt only when what it offers changes (not when a value is picked, which would close it).
    let days_offered = create_selector(move || days.get().map(|now| offered(&BUILD_UNUSED_DAYS, now)));
    let days_menu = move || {
        let Some(values) = days_offered.get_clone() else { return view! {} };
        let choices = values.into_iter().map(|v| Choice::new(v, days_in_words(v))).collect();
        let look =
            Look {
                name: tr("Remove what wasn't used for"), icon: Some("calendar-minimalistic"), placeholder: "…", class: ""
            };
        menu(choices, move || days.get(), set_days, look)
    };
    let limit_offered = create_selector(move || limit.get().map(|now| offered(&BUILD_LIMITS_GB, now)));
    let limit_menu = move || {
        let Some(values) = limit_offered.get_clone() else { return view! {} };
        let choices = values.into_iter().map(|v| Choice::new(v, gigabytes(v))).collect();
        let look = Look { name: tr("Keep each folder under"), icon: Some("ssd-round"), placeholder: "…", class: "" };
        menu(choices, move || limit.get(), set_limit, look)
    };
    let switch = crate::ui::switch(move || on.get(), set_on, tr("Clean by itself"));
    // (Each row built before the view that holds them, which would otherwise move them out of itself.)
    let by_itself = setting(tr("Clean by itself"), tr("Once a day at a quiet moment, and after each update."), switch);
    let unused = setting(
        tr("Remove what wasn't used for"),
        tr("Whole pieces of a folder that no build used for that long."),
        view! { (days_menu) },
    );
    let under =
        setting(tr("Keep each folder under"), tr("Over it, what was used least recently goes first."), view! { (limit_menu) });
    let settings = view! {
        ul(class="divide-y divide-border") {
            (by_itself)
            (unused)
            (under)
        }
    };
    let content = view! {
        div(class="space-y-1") {
            (listing)
            button(
                r#type="button",
                class="btn btn-glass",
                disabled=move || busy.get() || info.with(|i| i.as_ref().is_none_or(|i| i.cleaning)),
                on:click=clean_now,
            ) {
                (icon("broom", "h-[18px] w-[18px]"))
                (move || if busy.get() || info.with(|i| i.as_ref().is_some_and(|i| i.cleaning)) { tr("Cleaning…") } else { tr("Clean now") })
            }
        }
        (settings)
        p(class="hint") { (tr("Only Polybius's own build folders: the agent's builds and the updates'. Whole pieces go, never what a build is using, and the next build makes them again.")) }
    };
    card(tr("Build folders"), "", content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_read_as_weeks_and_months_when_whole() {
        let words: Vec<String> = BUILD_UNUSED_DAYS.iter().map(|d| days_in_words(*d)).collect();
        assert_eq!(words, ["3 days", "1 week", "2 weeks", "1 month", "3 months"]);
        assert_eq!(days_in_words(1), "1 day");
        assert_eq!(days_in_words(10), "10 days");
    }

    #[test]
    fn a_value_set_elsewhere_is_offered_too() {
        assert_eq!(offered(&BUILD_LIMITS_GB, 20), [5, 10, 20, 50, 100]);
        assert_eq!(offered(&BUILD_LIMITS_GB, 30), [5, 10, 20, 30, 50, 100]);
        assert_eq!(offered(&BUILD_UNUSED_DAYS, 1), [1, 3, 7, 14, 30, 90]);
        assert_eq!(gigabytes(30), "30 GB");
    }

    #[test]
    fn the_last_clean_says_when_the_next_update_takes_longer() {
        assert_eq!(last_in_words(None), "Not cleaned yet.");
        let clean = BuildClean { at: 0, freed: 0, removed: 0, updates: false, asked: true };
        assert_eq!(clean_in_words("Today 04:10", &clean), "Last clean: Today 04:10, nothing to remove.");
        let clean = BuildClean { freed: 3 * 1024 * 1024 * 1024, removed: 2, updates: true, ..clean };
        assert_eq!(
            clean_in_words("Today 04:10", &clean),
            "Last clean: Today 04:10, 3.0 GB freed. It cleaned the updates' folder too: the next update takes longer."
        );
    }
}
