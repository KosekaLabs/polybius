//! A party's profile, in a glass dialog over the app (from the button on their sidebar entry, a long press on it, or
//! their direct conversation's header): their picture, name, role, handle, bio and GitHub account; then, for all the
//! projects one shares with them or for one of them, the commits that count as theirs over the last 53 weeks (a
//! calendar, as GitHub draws one) and the time they spent in Polybius (as a phone's screen time): the hours of each of
//! the last 7 days, the hours of the day they are usually here over the last 30, and for a person, how much of it was
//! on a phone and how much on a computer. The server says only what one shares with them; times are in one's own time
//! zone.
//!
//! The charts draw with the theme's tokens only: the calendar's steps go from the surface to the strong accent (one
//! hue, light to dark, or dark to light in a dark mode), the bars are the accent, and a phone's share is the accent on a
//! lighter step of the same ramp for a computer's.

use std::collections::HashMap;

use polybius_protocol::{Id, PartyProfile, Timestamp};
use sycamore::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    parties::{face, role_tag},
    store::Store,
    ui::icon,
};

/// A day, in milliseconds.
pub const DAY_MS: i64 = 86_400_000;
/// How many weeks the calendar shows, the current one last.
pub const WEEKS: i64 = 53;

const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// The day a moment falls on where the person is: days since 1 January 1970 there. `offset` is the time zone's offset
/// then, in minutes behind UTC (as browsers give it: -60 for an hour ahead).
pub fn local_day(at: Timestamp, offset: i64) -> i64 {
    (at - offset * 60_000).div_euclid(DAY_MS)
}

/// The hour of the day a moment falls on where the person is (0 to 23).
pub fn local_hour(at: Timestamp, offset: i64) -> usize {
    usize::try_from((at - offset * 60_000).rem_euclid(DAY_MS) / 3_600_000).unwrap_or(0)
}

/// The day of the week of a day: 0 for Monday, 6 for Sunday (1 January 1970 was a Thursday).
pub fn weekday(day: i64) -> usize {
    usize::try_from((day + 3).rem_euclid(7)).unwrap_or(0)
}

/// The date of a day: its year, its month (1 to 12) and its day of the month (Howard Hinnant's algorithm).
pub fn civil(day: i64) -> (i64, usize, i64) {
    let z = day + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), usize::try_from(m).unwrap_or(1), d)
}

/// A day in words: `Tue 12 Nov`, with its year when it is not this year's (`today`'s).
pub fn day_words(day: i64, today: i64) -> String {
    let (year, month, date) = civil(day);
    let mut words = format!("{} {date} {}", WEEKDAYS[weekday(day)], MONTHS[month - 1]);
    if year != civil(today).0 {
        words.push_str(&format!(" {year}"));
    }
    words
}

/// A date in a few words: `15 Nov`, with its year when it is not this year's.
pub fn date_words(day: i64, today: i64) -> String {
    let (year, month, date) = civil(day);
    if year == civil(today).0 {
        format!("{date} {}", MONTHS[month - 1])
    } else {
        format!("{date} {} {year}", MONTHS[month - 1])
    }
}

/// A number of commits in words.
pub fn commits_words(count: u32) -> String {
    match count {
        0 => "No commits".to_owned(),
        1 => "1 commit".to_owned(),
        n => format!("{n} commits"),
    }
}

/// The calendar's layout: its first day (a Monday, 52 weeks before the current week's), its last (today), and the
/// months named above its columns (each at the first column whose Monday is in it; the first column's only if the next
/// name is far enough not to collide with it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Calendar {
    pub first: i64,
    pub today: i64,
    pub months: Vec<(i64, &'static str)>,
}

impl Calendar {
    pub fn new(today: i64) -> Self {
        let first = today - i64::try_from(weekday(today)).unwrap_or(0) - (WEEKS - 1) * 7;
        let mut months: Vec<(i64, &'static str)> = Vec::new();
        let mut last_month = None;
        for column in 0..WEEKS {
            let (_, month, _) = civil(first + column * 7);
            if last_month != Some(month) {
                months.push((column, MONTHS[month - 1]));
                last_month = Some(month);
            }
        }
        // (A name takes about three columns: the first column's gives way to a month that starts right after it.)
        if months.len() > 1 && months[1].0 < 3 {
            months.remove(0);
        }
        Self { first, today, months }
    }

    /// The days shown, each with its column (its week) and row (its weekday).
    pub fn days(&self) -> impl Iterator<Item = (i64, i64, usize)> + '_ {
        (self.first..=self.today).map(|day| (day, (day - self.first) / 7, weekday(day)))
    }
}

/// The commits of each day, where the person is (`offset` gives the time zone's offset at a moment).
pub fn commits_by_day(commits: &[Timestamp], offset: impl Fn(Timestamp) -> i64) -> HashMap<i64, u32> {
    let mut days = HashMap::new();
    for at in commits {
        *days.entry(local_day(*at, offset(*at))).or_default() += 1;
    }
    days
}

/// What the calendar's darkest step stands for: the busiest days but the busiest tenth (so one day of many commits does
/// not leave all the others pale), at least one commit.
pub fn heat_scale(days: &HashMap<i64, u32>) -> u32 {
    let mut counts: Vec<u32> = days.values().copied().filter(|c| *c > 0).collect();
    if counts.is_empty() {
        return 1;
    }
    counts.sort_unstable();
    let at = (counts.len() * 9).div_ceil(10).saturating_sub(1);
    counts[at].max(1)
}

/// The step a day's commits show in: 0 for none, then 1 to 4 by quarters of the scale.
pub fn heat_level(count: u32, scale: u32) -> u8 {
    if count == 0 {
        return 0;
    }
    let level = (u64::from(count) * 4).div_ceil(u64::from(scale.max(1))).clamp(1, 4);
    u8::try_from(level).unwrap_or(4)
}

/// The seconds of each of the last 7 days, where the person is: the oldest first, today last.
pub fn seconds_by_day(quarters: &[(Timestamp, u32)], today: i64, offset: impl Fn(Timestamp) -> i64) -> [u64; 7] {
    let mut days = [0; 7];
    for (at, seconds) in quarters {
        let back = today - local_day(*at, offset(*at));
        if let Ok(back) = usize::try_from(back)
            && back < 7
        {
            days[6 - back] += u64::from(*seconds);
        }
    }
    days
}

/// The seconds in each hour of the day (where the person is), over the 30 days up to today.
pub fn seconds_by_hour(quarters: &[(Timestamp, u32)], today: i64, offset: impl Fn(Timestamp) -> i64) -> [u64; 24] {
    let mut hours = [0; 24];
    for (at, seconds) in quarters {
        let offset = offset(*at);
        if (0..30).contains(&(today - local_day(*at, offset))) {
            hours[local_hour(*at, offset)] += u64::from(*seconds);
        }
    }
    hours
}

/// A length of time in words: `45 min`, `1 h`, `12 h 30 min` (to the minute, below).
pub fn duration_words(seconds: u64) -> String {
    let minutes = seconds / 60;
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

/// Whole percentages of two shares, adding up to 100 (none when both are nothing).
pub fn percentages(a: u64, b: u64) -> Option<(u64, u64)> {
    let total = a + b;
    if total == 0 {
        return None;
    }
    let first = (a * 100 + total / 2) / total;
    Some((first, 100 - first))
}

/// The top of a time axis that holds `most` seconds, and its step: a round length (a quarter of an hour, half an hour,
/// an hour, two…) taken two to four times.
pub fn time_axis(most: u64) -> (u64, u64) {
    const STEPS: [u64; 8] = [900, 1_800, 3_600, 7_200, 10_800, 14_400, 21_600, 43_200];
    let step = STEPS.iter().copied().find(|step| most <= step * 4).unwrap_or(43_200);
    let top = most.div_ceil(step).max(1) * step;
    (top, step)
}

/// How many of the last 7 days hold records (the days since recording began, today included): what a daily average
/// divides by.
pub fn days_recorded(since_day: Option<i64>, today: i64) -> u64 {
    match since_day {
        Some(day) => u64::try_from((today - day + 1).clamp(1, 7)).unwrap_or(7),
        None => 7,
    }
}

/// An axis length in words, for its labels: `30 min`, `2 h`.
fn axis_words(seconds: u64) -> String {
    if seconds == 0 { "0".to_owned() } else { duration_words(seconds) }
}

// What follows runs in the browser.

/// The time zone's offset at a moment, in minutes behind UTC.
fn offset_at(at: Timestamp) -> i64 {
    #[allow(clippy::cast_precision_loss)]
    let date = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(at as f64));
    #[allow(clippy::cast_possible_truncation)]
    let offset = date.get_timezone_offset().round() as i64;
    offset
}

/// Today, where the person is.
fn today() -> i64 {
    #[allow(clippy::cast_possible_truncation)]
    let now = js_sys::Date::now() as Timestamp;
    local_day(now, offset_at(now))
}

/// A tooltip's text: the value, strong, then what it is of.
fn tip(value: &str, label: &str) -> String {
    format!("{value}\u{1f}{label}")
}

/// The tooltip shown, if any: its value, its label, and where it points (the middle of its mark's top, in pixels from
/// the profile's top left).
#[derive(Clone, Debug, PartialEq)]
struct Tip {
    value: String,
    label: String,
    x: f64,
    y: f64,
}

/// The tooltip of the mark `element` (or of the mark it is in), placed over it inside `frame`.
fn tip_of(element: &web_sys::Element, frame: &web_sys::Element) -> Option<Tip> {
    let mark = element.closest("[data-tip]").ok().flatten()?;
    let text = mark.get_attribute("data-tip")?;
    let (value, label) = text.split_once('\u{1f}').unwrap_or((text.as_str(), ""));
    let (mark_box, frame_box) = (mark.get_bounding_client_rect(), frame.get_bounding_client_rect());
    // (Kept far enough from the edges for a tooltip of a few words to stay inside.)
    let half = 70.0_f64.min(frame_box.width() / 2.0);
    let x = (mark_box.left() + mark_box.width() / 2.0 - frame_box.left()).clamp(half, frame_box.width() - half);
    Some(Tip { value: value.to_owned(), label: label.to_owned(), x, y: mark_box.top() - frame_box.top() })
}

/// A party's profile, for the dialog.
pub fn party_profile(store: Store, id: Id) -> View {
    let project = create_signal(None::<Id>);
    let profile = create_signal(None::<PartyProfile>);
    let loading = create_signal(true);
    let problem = create_signal(None::<String>);
    let asked = create_signal(0_u32);
    // Asked again whenever the project changes; only the answer to the latest question is kept.
    create_effect(move || {
        let chosen = project.get();
        let question = asked.get_untracked().wrapping_add(1);
        asked.set(question);
        loading.set(true);
        let path = match chosen {
            Some(project) => format!("/api/parties/{id}/profile?project={project}"),
            None => format!("/api/parties/{id}/profile"),
        };
        spawn_local(async move {
            let answer = api::get::<PartyProfile>(&path).await;
            if !profile.is_alive() || asked.get_untracked() != question {
                return;
            }
            loading.set(false);
            match answer {
                Ok(answer) => {
                    problem.set(None);
                    profile.set(Some(answer));
                }
                Err(e) => problem.set(Some(e.message)),
            }
        });
    });
    let shown_tip = create_signal(None::<Tip>);
    let frame = create_node_ref();
    let found = move |target: Option<web_sys::EventTarget>| {
        target.and_then(|t| t.dyn_into::<web_sys::Element>().ok()).zip(frame.try_get()).and_then(|(el, frame)| {
            let frame: web_sys::Element = frame.unchecked_into();
            tip_of(&el, &frame)
        })
    };
    // The pointer shows the tooltip of the mark it is over, and none between marks. A mark focused shows its own; the
    // calendar, focused, shows its selected day's (`calendar_section`).
    let point = move |target: Option<web_sys::EventTarget>| shown_tip.set(found(target));
    let focus = move |target: Option<web_sys::EventTarget>| {
        if let Some(tip) = found(target) {
            shown_tip.set(Some(tip));
        }
    };
    let agent = store.user(id).is_some_and(|u| u.is_agent);
    let figures = move || match profile.get_clone() {
        Some(data) => {
            let calendar = calendar_section(&data, shown_tip, frame);
            let time = time_section(&data, agent);
            let footer = footer(store, &data, agent);
            view! { (calendar) (time) (footer) }
        }
        None => match problem.get_clone() {
            Some(problem) => view! { p(class="text-sm text-record") { (problem) } },
            None => view! { p(class="text-sm text-faint") { "Loading…" } },
        },
    };
    view! {
        div(class="space-y-2") {
            (header(store, id))
            (filter(project, profile))
            div(
                r#ref=frame,
                class=move || if loading.get() && profile.with(Option::is_some) { "profile-figures refreshing" } else { "profile-figures" },
                on:pointerover=move |e: web_sys::PointerEvent| point(e.target()),
                on:pointerleave=move |_| shown_tip.set(None),
                on:focusin=move |e: web_sys::FocusEvent| focus(e.target()),
                on:focusout=move |_| shown_tip.set(None),
            ) {
                (figures)
                (match shown_tip.get_clone() {
                    Some(Tip { value, label, x, y }) => {
                        let style = format!("left:{x}px;top:{y}px");
                        let label = if label.is_empty() { view! {} } else { view! { span(class="text-muted") { (label) } } };
                        view! {
                            div(class="chart-tip", style=style, aria-hidden="true") {
                                span(class="font-semibold text-text") { (value) }
                                (label)
                            }
                        }
                    }
                    None => view! {},
                })
            }
        }
    }
}

/// Who they are: their picture, name, role and handle, their GitHub account if they linked one, and their bio.
fn header(store: Store, id: Id) -> View {
    let who = create_selector(move || store.user(id));
    view! {
        (match who.get_clone() {
            None => view! { p(class="text-sm text-muted") { "This party is gone." } },
            Some(user) => {
                let github = match user.github_login.clone() {
                    Some(login) => {
                        let href = format!("https://github.com/{login}");
                        view! {
                            a(class="inline-flex items-center gap-1/3 text-sm text-muted hover:text-text hover:underline", href=href, target="_blank", rel="noopener noreferrer") {
                                (icon("link-round", "h-4 w-4"))
                                "github.com/" (login)
                            }
                        }
                    }
                    None => view! {},
                };
                let bio = if user.bio.is_empty() {
                    view! {}
                } else {
                    let bio = user.bio.clone();
                    view! { p(class="whitespace-pre-line break-words text-sm") { (bio) } }
                };
                let picture = face(store, id, "h-16 w-16 text-xl");
                let tag = role_tag(user.role());
                let (name, handle) = (user.display_name, format!("@{}", user.username));
                view! {
                    div(class="flex items-center gap-2") {
                        (picture)
                        div(class="min-w-0 flex-1 space-y-1/5") {
                            div(class="flex min-w-0 items-center gap-1/2") {
                                h3(class="truncate text-lg font-semibold leading-tight tracking-tight") { (name) }
                                (tag)
                            }
                            p(class="truncate text-sm text-muted") { (handle) }
                            (github)
                        }
                    }
                    (bio)
                }
            }
        })
    }
}

/// The one filter above the figures: all the projects shared, or one of them.
fn filter(project: Signal<Option<Id>>, profile: Signal<Option<PartyProfile>>) -> View {
    let projects = create_selector(move || {
        profile.with(|p| p.as_ref().map(|p| p.projects.iter().map(|c| (c.id, c.name.clone())).collect::<Vec<_>>()))
    });
    view! {
        (match projects.get_clone() {
            None => view! {},
            Some(list) => {
                let chosen = project.get_untracked();
                let options: Vec<View> = list
                    .into_iter()
                    .map(|(id, name)| view! { option(value=id.to_string(), selected=chosen == Some(id)) { (name) } })
                    .collect();
                view! {
                    label(class="ref-picker glass-chip max-w-full") {
                        (icon("folder-with-files", "h-4 w-4 shrink-0"))
                        select(aria-label="Project", on:change=move |e| project.set(crate::code::select_value(&e).parse().ok())) {
                            option(value="", selected=chosen.is_none()) { "All projects" }
                            (options)
                        }
                        (icon("alt-arrow-down", "h-3.5 w-3.5 shrink-0 opacity-60"))
                    }
                }
            }
        })
    }
}

/// A section's title, with what it sums up on its right.
fn section_title(title: &'static str, aside: String) -> View {
    view! {
        div(class="flex flex-wrap items-baseline justify-between gap-x-1 gap-y-1/3") {
            h3(class="text-sm font-semibold") { (title) }
            span(class="text-xs text-muted") { (aside) }
        }
    }
}

/// The contribution calendar: a square per day of the last 53 weeks (a column per week, Monday on top), its step by the
/// day's commits, the months above, a legend below. Its squares tell their day and count on hover; the calendar itself
/// takes the keyboard's focus, and the arrows move through its days.
fn calendar_section(data: &PartyProfile, shown_tip: Signal<Option<Tip>>, frame: NodeRef) -> View {
    let today = today();
    let calendar = Calendar::new(today);
    let days = commits_by_day(&data.commits, offset_at);
    let total: u32 = (calendar.first..=calendar.today).map(|d| days.get(&d).copied().unwrap_or(0)).sum();
    let scale = heat_scale(&days);
    let busiest = (calendar.first..=calendar.today)
        .filter_map(|d| days.get(&d).map(|c| (*c, d)))
        .max_by_key(|(count, day)| (*count, -*day));
    let summary = match busiest {
        Some((count, day)) if total > 0 => {
            format!("{} in the last year, the most on {} ({count})", commits_words(total), day_words(day, today))
        }
        _ => "No commits in the last year".to_owned(),
    };
    let cells: Vec<View> = calendar
        .days()
        .map(|(day, column, row)| {
            let count = days.get(&day).copied().unwrap_or(0);
            let style = format!("grid-column:{};grid-row:{}", column + 2, row + 2);
            let text = tip(&commits_words(count), &format!("on {}", day_words(day, today)));
            view! { span(class="heat-cell", style=style, data-level=heat_level(count, scale).to_string(), data-day=day.to_string(), data-tip=text) }
        })
        .collect();
    let months: Vec<View> = calendar
        .months
        .iter()
        .map(|(column, name)| {
            let style = format!("grid-column:{} / span 4;grid-row:1", column + 2);
            view! { span(class="heat-label", style=style, aria-hidden="true") { (*name) } }
        })
        .collect();
    let weekdays: Vec<View> = [(0, "Mon"), (2, "Wed"), (4, "Fri")]
        .into_iter()
        .map(|(row, name)| {
            let style = format!("grid-column:1;grid-row:{}", row + 2);
            view! { span(class="heat-label pr-1/2", style=style, aria-hidden="true") { (name) } }
        })
        .collect();
    let legend: Vec<View> =
        (0..=4).map(|level| view! { span(class="heat-cell heat-key", data-level=level.to_string()) }).collect();
    // The arrows move a selected day (a week left or right, a day up or down), whose square shows its tooltip.
    let selected = create_signal(None::<i64>);
    let grid = create_node_ref();
    // (The squares are drawn once: the one selected is marked on the page itself.)
    let mark = move |day: Option<i64>| {
        let grid = grid.try_get().map(|g| g.unchecked_into::<web_sys::Element>())?;
        if let Ok(Some(before)) = grid.query_selector("[data-selected]") {
            let _ = before.remove_attribute("data-selected");
        }
        let cell = grid.query_selector(&format!("[data-day=\"{}\"]", day?)).ok().flatten()?;
        let _ = cell.set_attribute("data-selected", "");
        Some(cell)
    };
    let show = move |day: i64| {
        selected.set(Some(day));
        let found = mark(Some(day)).zip(frame.try_get()).and_then(|(cell, frame)| tip_of(&cell, &frame.unchecked_into()));
        shown_tip.set(found);
    };
    let (first, last) = (calendar.first, calendar.today);
    let on_key = move |e: web_sys::KeyboardEvent| {
        let step = match e.key().as_str() {
            "ArrowLeft" => -7,
            "ArrowRight" => 7,
            "ArrowUp" => -1,
            "ArrowDown" => 1,
            "Home" => first - last,
            "End" => last - first,
            _ => return,
        };
        e.prevent_default();
        let from = selected.get_untracked().unwrap_or(last);
        show((from + step).clamp(first, last));
    };
    let scroller = create_node_ref();
    // The newest weeks show first where the calendar does not fit.
    on_mount(move || {
        if let Some(scroller) = scroller.try_get().and_then(|n| n.dyn_into::<web_sys::Element>().ok()) {
            scroller.set_scroll_left(scroller.scroll_width());
        }
    });
    let label = summary.clone();
    let title = section_title("Contributions", summary);
    // What the selected day holds, said to a screen reader as the arrows move.
    let said = move || {
        selected.get().map_or_else(String::new, |day| {
            format!("{} on {}", commits_words(days.get(&day).copied().unwrap_or(0)), day_words(day, today))
        })
    };
    view! {
        section(class="space-y-1") {
            (title)
            div(r#ref=scroller, class="heat-scroll") {
                div(
                    r#ref=grid,
                    class="heat",
                    role="img",
                    aria-label=label,
                    tabindex="0",
                    on:keydown=on_key,
                    on:focus=move |_| show(selected.get_untracked().unwrap_or(last)),
                    on:blur=move |_| { selected.set(None); mark(None); shown_tip.set(None); },
                ) {
                    (months)
                    (weekdays)
                    (cells)
                }
            }
            span(class="sr-only", aria-live="polite") { (said) }
            div(class="flex items-center justify-end gap-1/3 text-xs text-faint", aria-hidden="true") {
                "Less" (legend) "More"
            }
        }
    }
}

/// The time they spent in Polybius: this week's hours by day, the hours of the day over 30 days, and for a person, a
/// phone's share and a computer's. Said plainly when there is little or nothing yet.
fn time_section(data: &PartyProfile, agent: bool) -> View {
    let title = if agent { "Time at work" } else { "Time connected" };
    let today = today();
    let time = &data.time;
    let since_day = time.since.map(|at| local_day(at, offset_at(at)));
    let recorded = match since_day {
        Some(day) => format!("Recorded since {}", date_words(day, today)),
        None => "Not recorded yet".to_owned(),
    };
    let quarters = &time.quarters;
    let week = seconds_by_day(quarters, today, offset_at);
    let hours = seconds_by_hour(quarters, today, offset_at);
    let month_total: u64 = hours.iter().sum();
    // Since when it is recorded, only while that is recent.
    let aside = match since_day {
        Some(day) if today - day >= 30 => String::new(),
        _ => recorded,
    };
    let heading = section_title(title, aside);
    if month_total == 0 {
        let empty = if agent { "No time at work recorded yet." } else { "No time connected recorded yet." };
        return view! {
            section(class="space-y-1") {
                (heading)
                p(class="text-sm text-faint") { (empty) }
            }
        };
    }
    let week_total: u64 = week.iter().sum();
    let average = week_total / days_recorded(since_day, today);
    let (week_words, average_words) = (duration_words(week_total), duration_words(average));
    let week = week_chart(week, average, today);
    let hours = hours_chart(hours);
    let devices = if agent {
        view! {}
    } else {
        devices(time.phone, time.computer)
    };
    view! {
        section(class="space-y-2") {
            (heading)
            div(class="flex flex-wrap gap-x-4 gap-y-1") {
                div {
                    p(class="text-xs text-muted") { "Last 7 days" }
                    p(class="text-xl font-semibold tracking-tight") { (week_words) }
                }
                div {
                    p(class="text-xs text-muted") { "Daily average" }
                    p(class="text-xl font-semibold tracking-tight") { (average_words) }
                }
            }
            (week)
            (hours)
            (devices)
        }
    }
}

/// The hours of each of the last 7 days: a column per day on recessive gridlines, the axis's round lengths on the
/// right, the daily average as a line, today's name in full ink.
fn week_chart(week: [u64; 7], average: u64, today: i64) -> View {
    let most = week.iter().copied().max().unwrap_or(0).max(average);
    let (top, step) = time_axis(most);
    #[allow(clippy::cast_precision_loss)]
    let height = |seconds: u64| seconds as f64 / top as f64 * 100.0;
    let grid: Vec<View> = (0..=top / step)
        .map(|i| {
            let at = i * step;
            let style = format!("bottom:{}%", height(at));
            // (A length too close to the average's line gives way to its label.)
            let words = if at.abs_diff(average) * 10 < top && average > 0 { String::new() } else { axis_words(at) };
            view! {
                div(class="chart-grid", style=style) {
                    span(class="chart-tick") { (words) }
                }
            }
        })
        .collect();
    let bars: Vec<View> = week
        .iter()
        .enumerate()
        .map(|(i, seconds)| {
            let day = today - 6 + i64::try_from(i).unwrap_or(0);
            let text = tip(&duration_words(*seconds), &day_words(day, today));
            let label = format!("{}: {}", day_words(day, today), duration_words(*seconds));
            let style = format!("height:{}%", height(*seconds));
            view! {
                div(class="chart-slot", data-tip=text, aria-label=label, role="img", tabindex="0") {
                    span(class="chart-bar", style=style)
                }
            }
        })
        .collect();
    let names: Vec<View> = (0..7)
        .map(|i| {
            let day = today - 6 + i;
            let class = if day == today { "font-medium text-text" } else { "" };
            view! { span(class=class) { (WEEKDAYS[weekday(day)]) } }
        })
        .collect();
    let average_style = format!("bottom:{}%", height(average));
    view! {
        div {
            div(class="week-chart") {
                (grid)
                div(class="chart-average", style=average_style, aria-hidden="true") {
                    span(class="chart-tick") { "avg" }
                }
                div(class="chart-bars") { (bars) }
            }
            div(class="chart-names") { (names) }
        }
    }
}

/// The hours of the day they are usually here: 24 small columns, each its share of their time over 30 days.
fn hours_chart(hours: [u64; 24]) -> View {
    let total: u64 = hours.iter().sum();
    let most = hours.iter().copied().max().unwrap_or(0).max(1);
    let columns: Vec<View> = hours
        .iter()
        .enumerate()
        .map(|(hour, seconds)| {
            #[allow(clippy::cast_precision_loss)]
            let (share, height) = (*seconds as f64 / total.max(1) as f64 * 100.0, *seconds as f64 / most as f64 * 100.0);
            let share = if *seconds > 0 && share < 1.0 { "<1 %".to_owned() } else { format!("{share:.0} %") };
            let span = format!("{hour:02}:00–{:02}:00", (hour + 1) % 24);
            let text = tip(&share, &format!("{span}, of their time"));
            let label = format!("{span}: {share}");
            let style = format!("height:{height}%");
            view! {
                div(class="chart-slot", data-tip=text, aria-label=label, role="img") {
                    span(class="chart-bar thin", style=style)
                }
            }
        })
        .collect();
    let marks: Vec<View> = ["00", "06", "12", "18"].into_iter().map(|mark| view! { span { (mark) } }).collect();
    view! {
        div(class="space-y-1/2") {
            p(class="text-xs text-muted") { "Hours of the day, last 30 days" }
            div(class="hours-chart") { (columns) }
            div(class="hours-axis", aria-hidden="true") { (marks) }
        }
    }
}

/// How much of their time was on a phone, and how much on a computer, over 30 days: a thin bar split in two, named and
/// counted beside it.
fn devices(phone: u64, computer: u64) -> View {
    let Some((on_phone, on_computer)) = percentages(phone, computer) else { return view! {} };
    let label = format!("Phone {on_phone} %, computer {on_computer} %, over the last 30 days");
    let (phone_style, computer_style) = (format!("flex-grow:{on_phone}"), format!("flex-grow:{on_computer}"));
    view! {
        div(class="space-y-1/2") {
            p(class="text-xs text-muted") { "Devices, last 30 days" }
            div(class="split-bar", role="img", aria-label=label) {
                (if on_phone > 0 { view! { span(class="split-part phone", style=phone_style) } } else { view! {} })
                (if on_computer > 0 { view! { span(class="split-part computer", style=computer_style) } } else { view! {} })
            }
            div(class="flex justify-between gap-1 text-xs", aria-hidden="true") {
                span(class="inline-flex items-center gap-1/3") {
                    span(class="split-key phone")
                    span(class="text-muted") { "Phone" }
                    span(class="font-medium tabular-nums") { (format!("{on_phone} %")) }
                }
                span(class="inline-flex items-center gap-1/3") {
                    span(class="split-key computer")
                    span(class="text-muted") { "Computer" }
                    span(class="font-medium tabular-nums") { (format!("{on_computer} %")) }
                }
            }
        }
    }
}

/// What the profile measures, and what the one looking may see of it.
fn footer(store: Store, data: &PartyProfile, agent: bool) -> View {
    let since = data.time.since.map(|at| date_words(local_day(at, offset_at(at)), today()));
    let commits = if agent {
        "Commits count those it committed, on each project's main branch."
    } else {
        "Commits count those they wrote or asked for (Asked-by), on each project's main branch."
    };
    let time = match (agent, since) {
        (true, Some(since)) => format!("Time at work is the time its turns ran, recorded since {since}."),
        (true, None) => "Time at work is the time its turns run.".to_owned(),
        (false, Some(since)) => format!(
            "Time connected is the time a Polybius page of theirs was open and in front of them, used or not, on a phone or a computer, recorded since {since}."
        ),
        (false, None) => "Time connected is the time a Polybius page of theirs is open and in front of them.".to_owned(),
    };
    let scope = if store.is_admin() {
        "As the admin, you see all of their projects and conversations."
    } else if store.me_id() == data.party {
        "Others see only what they share with you."
    } else {
        "Only the projects and conversations you share with them count."
    };
    view! { p(class="hint border-t border-border pt-1") { (commits) " " (time) " " (scope) } }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 15 November 2026, a Sunday.
    const NOV_15: i64 = 20_772;

    #[test]
    fn days_and_dates() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(weekday(0), 3);
        assert_eq!(civil(NOV_15), (2026, 11, 15));
        assert_eq!(weekday(NOV_15), 6);
        assert_eq!(day_words(NOV_15 - 3, NOV_15), "Thu 12 Nov");
        assert_eq!(day_words(NOV_15 - 365, NOV_15), "Sat 15 Nov 2025");
        assert_eq!(date_words(NOV_15, NOV_15), "15 Nov");
        assert_eq!(date_words(NOV_15 - 365, NOV_15), "15 Nov 2025");
        // A moment late in the evening in UTC is the next day an hour ahead (offset -60), the same day behind.
        let late = NOV_15 * DAY_MS + 23 * 3_600_000 + 30 * 60_000;
        assert_eq!(local_day(late, -60), NOV_15 + 1);
        assert_eq!(local_day(late, 300), NOV_15);
        assert_eq!(local_hour(late, -60), 0);
        assert_eq!(local_hour(late, 0), 23);
        // Half an hour off counts too.
        assert_eq!(local_hour(late, -330), 5);
    }

    #[test]
    fn the_calendar_is_53_weeks_monday_first() {
        let calendar = Calendar::new(NOV_15);
        // It starts on a Monday 52 weeks before this week's, and ends today, a Sunday, at the bottom of the last column.
        assert_eq!(weekday(calendar.first), 0);
        assert_eq!(calendar.today - calendar.first, 52 * 7 + 6);
        let days: Vec<(i64, i64, usize)> = calendar.days().collect();
        assert_eq!(days.len(), 53 * 7);
        assert_eq!(days[0], (calendar.first, 0, 0));
        assert_eq!(*days.last().unwrap(), (NOV_15, 52, 6));
        // Midweek, the last column stops at today.
        let wednesday = Calendar::new(NOV_15 - 4);
        assert_eq!(wednesday.days().last(), Some((NOV_15 - 4, 52, 2)));
        assert_eq!(wednesday.days().count(), 52 * 7 + 3);
        // Each month named at the first week whose Monday is in it, the first column's too when the next name is three
        // columns away or more (here a year ago's November, from Monday 10 November 2025, then December from the 1st).
        let names: Vec<&str> = calendar.months.iter().map(|(_, name)| *name).collect();
        assert_eq!(names, ["Nov", "Dec", "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov"]);
        assert_eq!(calendar.months[..2], [(0, "Nov"), (3, "Dec")]);
        for (column, _) in &calendar.months[1..] {
            let (_, _, date) = civil(calendar.first + column * 7);
            assert!(date <= 7, "{column}");
        }
        let columns: Vec<i64> = calendar.months.iter().map(|(c, _)| *c).collect();
        assert!(columns.windows(2).all(|w| w[1] - w[0] >= 3));
        // Where the next month starts sooner, the first column's name gives way.
        let squeezed = Calendar::new(NOV_15 + 7);
        assert_eq!(squeezed.months[0], (2, "Dec"));
    }

    #[test]
    fn commits_fall_on_their_local_day() {
        let late = NOV_15 * DAY_MS + 23 * 3_600_000;
        let days = commits_by_day(&[late, late + 1, NOV_15 * DAY_MS], |_| -120);
        assert_eq!(days.get(&(NOV_15 + 1)), Some(&2));
        assert_eq!(days.get(&NOV_15), Some(&1));
    }

    #[test]
    fn the_steps_of_the_calendar() {
        // None is the empty step; the rest by quarters of the scale, never beyond the darkest.
        assert_eq!(heat_level(0, 8), 0);
        assert_eq!([1, 2, 3, 4, 5, 6, 8, 20].map(|c| heat_level(c, 8)), [1, 1, 2, 2, 3, 3, 4, 4]);
        // With a scale of one or two, a single commit is already strong.
        assert_eq!(heat_level(1, 1), 4);
        assert_eq!(heat_level(1, 2), 2);
        // The scale leaves out the busiest tenth: one day of 50 commits among days of 1 to 4 does not pale them.
        let mut days: HashMap<i64, u32> = (0..19).map(|d| (d, u32::try_from(d % 4 + 1).unwrap())).collect();
        days.insert(99, 50);
        assert_eq!(heat_scale(&days), 4);
        assert_eq!(heat_level(4, heat_scale(&days)), 4);
        assert_eq!(heat_level(50, heat_scale(&days)), 4);
        assert_eq!(heat_scale(&HashMap::new()), 1);
        assert_eq!(heat_scale(&HashMap::from([(1, 3)])), 3);
    }

    #[test]
    fn time_by_day_and_by_hour() {
        let at = |day: i64, hour: i64| day * DAY_MS + hour * 3_600_000;
        let quarters = [
            (at(NOV_15, 9), 900),
            (at(NOV_15, 9) + 900_000, 600),
            (at(NOV_15 - 1, 23), 300),
            (at(NOV_15 - 6, 12), 60),
            (at(NOV_15 - 7, 12), 7_200),
            (at(NOV_15 - 40, 12), 7_200),
        ];
        // In UTC: today last, a week ago left out.
        assert_eq!(seconds_by_day(&quarters, NOV_15, |_| 0), [60, 0, 0, 0, 0, 300, 1_500]);
        // An hour ahead, yesterday's 23:00 is today's midnight.
        assert_eq!(seconds_by_day(&quarters, NOV_15, |_| -60), [60, 0, 0, 0, 0, 0, 1_800]);
        let hours = seconds_by_hour(&quarters, NOV_15, |_| 0);
        assert_eq!((hours[9], hours[12], hours[23]), (1_500, 7_260, 300));
        // Forty days ago is outside the 30.
        assert_eq!(hours.iter().sum::<u64>(), 1_500 + 7_260 + 300);
    }

    #[test]
    fn lengths_shares_and_axes() {
        assert_eq!(duration_words(0), "0 min");
        assert_eq!(duration_words(59), "0 min");
        assert_eq!(duration_words(45 * 60), "45 min");
        assert_eq!(duration_words(3_600), "1 h");
        assert_eq!(duration_words(12 * 3_600 + 30 * 60 + 20), "12 h 30 min");
        assert_eq!(percentages(1, 4), Some((20, 80)));
        assert_eq!(percentages(1, 2), Some((33, 67)));
        assert_eq!(percentages(0, 9), Some((0, 100)));
        assert_eq!(percentages(0, 0), None);
        // Round lengths, two to four steps.
        assert_eq!(time_axis(0), (900, 900));
        assert_eq!(time_axis(20 * 60), (1_800, 900));
        assert_eq!(time_axis(50 * 60), (3_600, 900));
        assert_eq!(time_axis(100 * 60), (7_200, 1_800));
        assert_eq!(time_axis(5 * 3_600), (6 * 3_600, 3_600 * 2));
        assert_eq!(time_axis(23 * 3_600), (24 * 3_600, 6 * 3_600));
        // A daily average divides by the days recorded this week.
        assert_eq!(days_recorded(Some(NOV_15), NOV_15), 1);
        assert_eq!(days_recorded(Some(NOV_15 - 2), NOV_15), 3);
        assert_eq!(days_recorded(Some(NOV_15 - 100), NOV_15), 7);
        assert_eq!(days_recorded(None, NOV_15), 7);
    }
}
