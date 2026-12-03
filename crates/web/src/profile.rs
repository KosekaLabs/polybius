//! A party's profile, in the stage, in one's direct conversation with them (`Pane::Profile`, from the button on their
//! sidebar entry, a long press on it, or their direct conversation's header: `parties::open_profile`): their picture, name, role, handle, bio and GitHub account;
//! a person's devices (each with its theme, `devices.rs`); then, for all the projects one shares with them or for one of them, the
//! commits that count as theirs over the last 53 weeks (a calendar, as GitHub draws one); and the time they spent in
//! Polybius (as a phone's screen time), over a period of its own filter (all time, a year, a quarter, a month or a
//! week, each with arrows to the one before and after): its total and daily average, its bars (by day, week or month),
//! the hours of the day they are usually here, and for a person, how much of it was on a phone, a laptop and a desktop.
//! Their settings follow, and for an agent its browser tabs, and last what it knows of the one looking (`memory.rs`),
//! which may run long. The server says only what one shares with them; times are in one's own time zone.
//!
//! The charts draw with the theme's tokens only: the calendar's steps go from the surface to the strong accent (one
//! hue, light to dark, or dark to light in a dark mode), the bars are the accent, and the devices' shares are the accent
//! for a phone, then softer steps of the same ramp for a laptop and a desktop.

use std::collections::HashMap;

use polybius_protocol::{Channel, ChannelKind, Device, Id, PartyProfile, Role, TimeConnected, Timestamp, User, access};
use sycamore::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{plural, pluralf, tr, trf},
    menu::{Choice, Look, menu},
    parties::{device_word, face, role_tag},
    store::Store,
    ui::icon,
};

/// A day, in milliseconds.
pub const DAY_MS: i64 = 86_400_000;
/// How many weeks the calendar shows, the current one last.
pub const WEEKS: i64 = 53;

#[cfg(test)]
const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

/// A day of the week in short (`Mon`), in the language shown: 0 for Monday, 6 for Sunday.
pub fn weekday_short(weekday: usize) -> &'static str {
    match weekday {
        0 => tr("Mon"),
        1 => tr("Tue"),
        2 => tr("Wed"),
        3 => tr("Thu"),
        4 => tr("Fri"),
        5 => tr("Sat"),
        _ => tr("Sun"),
    }
}

/// A month in short (`Nov`), in the language shown: 1 for January.
pub fn month_short(month: usize) -> &'static str {
    match month {
        1 => tr("Jan"),
        2 => tr("Feb"),
        3 => tr("Mar"),
        4 => tr("Apr"),
        5 => tr("May"),
        6 => tr("Jun"),
        7 => tr("Jul"),
        8 => tr("Aug"),
        9 => tr("Sep"),
        10 => tr("Oct"),
        11 => tr("Nov"),
        _ => tr("Dec"),
    }
}

/// A month's name (`November`), in the language shown, as it reads inside a sentence (French writes it lowercase):
/// 1 for January.
pub fn month_name(month: usize) -> &'static str {
    match month {
        1 => tr("January"),
        2 => tr("February"),
        3 => tr("March"),
        4 => tr("April"),
        5 => tr("May"),
        6 => tr("June"),
        7 => tr("July"),
        8 => tr("August"),
        9 => tr("September"),
        10 => tr("October"),
        11 => tr("November"),
        _ => tr("December"),
    }
}

/// Words that open a label, with a capital (`novembre 2026` is `Novembre 2026` on its own).
fn capitalized(words: &str) -> String {
    let mut letters = words.chars();
    letters.next().map(|first| first.to_uppercase().chain(letters).collect()).unwrap_or_default()
}

/// A month and its year, opening a label: `November 2026`.
fn month_and_year(month: usize, year: i64) -> String {
    capitalized(&trf("{month} {year}", &[("month", &month_name(month)), ("year", &year)]))
}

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

/// A day in words: `Tue 12 Nov`, with its year when it is not this year's (`today`'s), in the language shown.
pub fn day_words(day: i64, today: i64) -> String {
    let (year, month, date) = civil(day);
    let (weekday, month) = (weekday_short(weekday(day)), month_short(month));
    if year == civil(today).0 {
        trf("{weekday} {day} {month}", &[("weekday", &weekday), ("day", &date), ("month", &month)])
    } else {
        trf("{weekday} {day} {month} {year}", &[("weekday", &weekday), ("day", &date), ("month", &month), ("year", &year)])
    }
}

/// A date in a few words: `15 Nov`, with its year when it is not this year's, in the language shown.
pub fn date_words(day: i64, today: i64) -> String {
    let (year, month, date) = civil(day);
    let month = month_short(month);
    if year == civil(today).0 {
        trf("{day} {month}", &[("day", &date), ("month", &month)])
    } else {
        trf("{day} {month} {year}", &[("day", &date), ("month", &month), ("year", &year)])
    }
}

/// A number of commits in words.
pub fn commits_words(count: u32) -> String {
    match count {
        0 => tr("No commits").to_owned(),
        n => plural(n, "{n} commit", "{n} commits"),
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
                months.push((column, month_short(month)));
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

/// A period time connected is shown for, as its filter offers them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Period {
    All,
    Year,
    Quarter,
    Month,
    Week,
}

impl Period {
    pub const ALL: [Self; 5] = [Self::All, Self::Year, Self::Quarter, Self::Month, Self::Week];

    pub fn name(self) -> &'static str {
        match self {
            Self::All => tr("All time"),
            Self::Year => tr("Year"),
            Self::Quarter => tr("Quarter"),
            Self::Month => tr("Month"),
            Self::Week => tr("Week"),
        }
    }

    /// What its arrows say: the period before this one, or after it.
    fn arrow_words(self, earlier: bool) -> &'static str {
        match (self, earlier) {
            (Self::All, true) => tr("Previous period"),
            (Self::All, false) => tr("Next period"),
            (Self::Year, true) => tr("Previous year"),
            (Self::Year, false) => tr("Next year"),
            (Self::Quarter, true) => tr("Previous quarter"),
            (Self::Quarter, false) => tr("Next quarter"),
            (Self::Month, true) => tr("Previous month"),
            (Self::Month, false) => tr("Next month"),
            (Self::Week, true) => tr("Previous week"),
            (Self::Week, false) => tr("Next week"),
        }
    }
}

/// The day of a date: days since 1 January 1970 (Howard Hinnant's algorithm, the inverse of `civil`).
pub fn days_from_civil(year: i64, month: usize, day: i64) -> i64 {
    let month = i64::try_from(month).unwrap_or(1);
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The first day of the month `months` after (before, when negative) the month of `year` and `month`.
fn month_start(year: i64, month: usize, months: i64) -> i64 {
    let index = year * 12 + i64::try_from(month).unwrap_or(1) - 1 + months;
    days_from_civil(index.div_euclid(12), usize::try_from(index.rem_euclid(12) + 1).unwrap_or(1), 1)
}

/// How many days of time connected are kept (the server keeps 400): an "all time" period starts no earlier.
pub const KEPT_DAYS: i64 = 400;

/// The days of the period `back` periods before the current one (today's): its first day, and the day after its last.
/// All time runs from the first day with time (`first`, none: today), within what is kept, through today.
pub fn period_days(period: Period, back: i64, today: i64, first: Option<i64>) -> (i64, i64) {
    let (year, month, _) = civil(today);
    match period {
        Period::All => (first.unwrap_or(today).clamp(today - KEPT_DAYS + 1, today), today + 1),
        Period::Week => {
            let monday = today - i64::try_from(weekday(today)).unwrap_or(0) - 7 * back;
            (monday, monday + 7)
        }
        Period::Month => (month_start(year, month, -back), month_start(year, month, 1 - back)),
        Period::Quarter => {
            let first_month = (month - 1) / 3 * 3 + 1;
            (month_start(year, first_month, -3 * back), month_start(year, first_month, 3 - 3 * back))
        }
        Period::Year => (days_from_civil(year - back, 1, 1), days_from_civil(year - back + 1, 1, 1)),
    }
}

/// A period in words: `9–15 Nov 2026`, `30 Nov – 6 Dec 2026`, `November 2026`, `Q4 2026`, `2026`, `All time`, in the
/// language shown.
pub fn period_words(period: Period, start: i64, end: i64) -> String {
    let (year, month, date) = civil(start);
    match period {
        Period::All => tr("All time").to_owned(),
        Period::Year => year.to_string(),
        Period::Quarter => trf("Q{quarter} {year}", &[("quarter", &((month - 1) / 3 + 1)), ("year", &year)]),
        Period::Month => month_and_year(month, year),
        Period::Week => {
            let (last_year, last_month, last_date) = civil(end - 1);
            let (first_month, last_month_words) = (month_short(month), month_short(last_month));
            if (year, month) == (last_year, last_month) {
                trf(
                    "{first}–{last} {month} {year}",
                    &[("first", &date), ("last", &last_date), ("month", &first_month), ("year", &year)],
                )
            } else if year == last_year {
                trf(
                    "{first} {month} – {last} {last_month} {year}",
                    &[
                        ("first", &date),
                        ("month", &first_month),
                        ("last", &last_date),
                        ("last_month", &last_month_words),
                        ("year", &year),
                    ],
                )
            } else {
                trf(
                    "{first} {month} {year} – {last} {last_month} {last_year}",
                    &[
                        ("first", &date),
                        ("month", &first_month),
                        ("year", &year),
                        ("last", &last_date),
                        ("last_month", &last_month_words),
                        ("last_year", &last_year),
                    ],
                )
            }
        }
    }
}

/// A bar of a period's chart: its days (the first, and the day after its last), its name under the axis (often none, so
/// names do not crowd), and what its tooltip says it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bar {
    pub start: i64,
    pub end: i64,
    pub name: String,
    pub label: String,
}

/// The bars of a period from `start` to `end`: a day each for a week or a month, a week each (from Monday, within the
/// period) for a quarter, a month each for a year or all time.
pub fn bars(period: Period, start: i64, end: i64, today: i64) -> Vec<Bar> {
    let mut bars = Vec::new();
    match period {
        Period::Week | Period::Month => {
            for day in start..end {
                let (_, _, date) = civil(day);
                let name = match period {
                    Period::Week => weekday_short(weekday(day)).to_owned(),
                    _ if matches!(date, 1 | 8 | 15 | 22 | 29) => date.to_string(),
                    _ => String::new(),
                };
                bars.push(Bar { start: day, end: day + 1, name, label: day_words(day, today) });
            }
        }
        Period::Quarter => {
            let mut day = start;
            while day < end {
                let next = (day - i64::try_from(weekday(day)).unwrap_or(0) + 7).min(end);
                let (_, month, date) = civil(day);
                // (Each month named at its first week.)
                let opens = (day..next).find(|d| civil(*d).2 == 1).map(|d| civil(d).1);
                let name = match opens {
                    Some(month) => month_short(month).to_owned(),
                    None if day == start => month_short(month).to_owned(),
                    None => String::new(),
                };
                let (_, last_month, last_date) = civil(next - 1);
                let label = if last_month == month {
                    trf("{first}–{last} {month}", &[("first", &date), ("last", &last_date), ("month", &month_short(month))])
                } else {
                    trf(
                        "{first} {month} – {last} {last_month}",
                        &[
                            ("first", &date),
                            ("month", &month_short(month)),
                            ("last", &last_date),
                            ("last_month", &month_short(last_month)),
                        ],
                    )
                };
                bars.push(Bar { start: day, end: next, name, label });
                day = next;
            }
        }
        Period::Year | Period::All => {
            let (mut year, mut month, _) = civil(start);
            loop {
                let first = days_from_civil(year, month, 1);
                if first >= end {
                    break;
                }
                let next = month_start(year, month, 1);
                // (Its initial, a capital whatever the language writes.)
                let name = capitalized(month_name(month)).chars().next().map(String::from).unwrap_or_default();
                let label = month_and_year(month, year);
                bars.push(Bar { start: first.max(start), end: next.min(end), name, label });
                (year, month, _) = civil(next);
            }
        }
    }
    bars
}

/// The seconds of each bar, from the period's buckets, where the person is (`offset` gives the time zone's offset at
/// a moment).
pub fn seconds_by_bar(buckets: &[(Timestamp, u32)], bars: &[Bar], offset: impl Fn(Timestamp) -> i64) -> Vec<u64> {
    let mut seconds = vec![0; bars.len()];
    for (at, s) in buckets {
        let day = local_day(*at, offset(*at));
        if let Some(i) = bars.iter().position(|b| (b.start..b.end).contains(&day)) {
            seconds[i] += u64::from(*s);
        }
    }
    seconds
}

/// The seconds in each hour of the day (where the person is), over the period's buckets.
pub fn seconds_by_hour(buckets: &[(Timestamp, u32)], offset: impl Fn(Timestamp) -> i64) -> [u64; 24] {
    let mut hours = [0; 24];
    for (at, seconds) in buckets {
        hours[local_hour(*at, offset(*at))] += u64::from(*seconds);
    }
    hours
}

/// How many days of a period a daily average divides by: those from its start (or from when recording began, if
/// later) to its end (or through today, if sooner), one at least.
pub fn days_counted(start: i64, end: i64, today: i64, since_day: Option<i64>) -> u64 {
    let from = since_day.map_or(start, |since| start.max(since));
    u64::try_from((end.min(today + 1) - from).max(1)).unwrap_or(1)
}

/// A length of time in words: `45 min`, `1 h`, `12 h 30 min` (to the minute, below), in the language shown.
pub fn duration_words(seconds: u64) -> String {
    let minutes = seconds / 60;
    match (minutes / 60, minutes % 60) {
        (0, m) => trf("{n} min", &[("n", &m)]),
        (h, 0) => trf("{n} h", &[("n", &h)]),
        (h, m) => trf("{hours} h {minutes} min", &[("hours", &h), ("minutes", &m)]),
    }
}

/// Whole percentages of some shares, adding up to 100 (none when all are nothing): each rounded down, then the points
/// left go to the largest remainders (the first of equal ones).
pub fn percentages(shares: &[u64]) -> Option<Vec<u64>> {
    let total: u64 = shares.iter().sum();
    if total == 0 {
        return None;
    }
    let mut whole: Vec<u64> = shares.iter().map(|s| s * 100 / total).collect();
    let mut order: Vec<usize> = (0..shares.len()).collect();
    order.sort_by_key(|i| std::cmp::Reverse(shares[*i] * 100 % total));
    let left = 100 - whole.iter().sum::<u64>();
    for i in order.into_iter().take(usize::try_from(left).unwrap_or(0)) {
        whole[i] += 1;
    }
    Some(whole)
}

/// The top of a time axis that holds `most` seconds, and its step: a round length (a quarter of an hour, half an hour,
/// an hour, two…) taken two to four times.
pub fn time_axis(most: u64) -> (u64, u64) {
    const STEPS: [u64; 8] = [900, 1_800, 3_600, 7_200, 10_800, 14_400, 21_600, 43_200];
    let step = STEPS.iter().copied().find(|step| most <= step * 4).unwrap_or(43_200);
    let top = most.div_ceil(step).max(1) * step;
    (top, step)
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

/// A party's profile, for the stage.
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
        Some(data) => calendar_section(&data, shown_tip, frame),
        None => match problem.get_clone() {
            Some(problem) => view! { p(class="text-sm text-record") { (problem) } },
            None => view! { p(class="text-sm text-faint") { (tr("Loading…")) } },
        },
    };
    // Time connected has its own filter (a period), so it is built once, apart from the projects' figures.
    let since = create_signal(None::<Timestamp>);
    let time = time_section(id, agent, since);
    let about = move || match profile.get_clone() {
        Some(data) => footer(store, &data, since.get(), agent),
        None => view! {},
    };
    // What an agent knows of the one looking (shown last).
    let known = if agent {
        crate::memory::about_you(store, id)
    } else {
        view! {}
    };
    // What they are in the other workspaces both are in.
    let other_workspaces = move || {
        let said =
            profile.with(|p| p.as_ref().map(|p| elsewhere(&p.workspaces, api::workspace().as_deref())).unwrap_or_default());
        if said.is_empty() {
            view! {}
        } else {
            view! { p(class="text-sm text-muted") { (said) } }
        }
    };
    view! {
        div(class="space-y-2") {
            (header(store, id))
            (other_workspaces)
            (crate::devices::devices_section(store, id))
            (filter(project, profile))
            div(
                r#ref=frame,
                class="profile-figures",
                on:pointerover=move |e: web_sys::PointerEvent| point(e.target()),
                on:pointerleave=move |_| shown_tip.set(None),
                on:focusin=move |e: web_sys::FocusEvent| focus(e.target()),
                on:focusout=move |_| shown_tip.set(None),
            ) {
                // (The commits fade while another project's load; the time does not depend on it.)
                div(class=move || if loading.get() && profile.with(Option::is_some) { "opacity-[0.55] transition-opacity duration-200" } else { "transition-opacity duration-200" }) {
                    (figures)
                }
                (time)
                (about)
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
            (crate::manage::party_settings(store, id))
            // An agent's tabs, then what it knows of the one looking, last: its memories may run long, and its figures
            // and its settings come first.
            (if agent { crate::browser_tabs::tabs_section(store, id) } else { view! {} })
            (known)
        }
    }
}

/// What they run, as the one looking may know it: "Head of Atlas · Lead of #Design, #Plans", the workspace by its
/// name and the channels by theirs, only those the one looking is in (`channels`). Empty when they run nothing.
pub(crate) fn runs(user: &User, space: &str, channels: &[Channel]) -> String {
    let mut said = Vec::new();
    if access::workspace_role(user) == Role::Head {
        said.push(if space.trim().is_empty() {
            tr("Head of the workspace").to_owned()
        } else {
            trf("Head of {workspace}", &[("workspace", &space.trim())])
        });
    }
    let led: Vec<String> = channels
        .iter()
        .filter(|c| c.kind == ChannelKind::Channel && access::role_in(user, Some(c)) == Role::Lead)
        .map(|c| format!("#{}", c.shown_name()))
        .collect();
    if !led.is_empty() {
        said.push(trf("Lead of {channels}", &[("channels", &led.join(", "))]));
    }
    said.join(" · ")
}

/// What they are in the workspaces both are in, but the one shown (`here`): "Head of Lab · Member of Ops (Lead of
/// #Plans)". Empty when they share no other.
pub(crate) fn elsewhere(shared: &[polybius_protocol::SharedWorkspace], here: Option<&str>) -> String {
    shared
        .iter()
        .filter(|w| Some(w.slug.as_str()) != here)
        .map(|w| {
            let workspace = w.name.trim();
            let role = match w.role {
                Role::Head => trf("Head of {workspace}", &[("workspace", &workspace)]),
                Role::Agent => trf("Agent of {workspace}", &[("workspace", &workspace)]),
                Role::Lead | Role::Member => trf("Member of {workspace}", &[("workspace", &workspace)]),
            };
            if w.leads.is_empty() {
                role
            } else {
                let led: Vec<String> = w.leads.iter().map(|c| format!("#{c}")).collect();
                format!("{role} ({})", trf("Lead of {channels}", &[("channels", &led.join(", "))]))
            }
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Who they are: their picture, name, role and handle, what they run, their GitHub account if they linked one, and
/// their bio.
fn header(store: Store, id: Id) -> View {
    let who = create_selector(move || store.user(id));
    let running = create_selector(move || {
        let space = store.space.with(|s| s.name.clone());
        let channels = store.channels.get_clone();
        store.user(id).map(|user| runs(&user, &space, &channels)).unwrap_or_default()
    });
    view! {
        (match who.get_clone() {
            None => view! { p(class="text-sm text-muted") { (tr("This party is gone.")) } },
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
                let tag = role_tag(polybius_protocol::access::workspace_role(&user));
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
                            (if running.with(String::is_empty) {
                                view! {}
                            } else {
                                view! { p(class="text-sm text-muted") { (running.get_clone()) } }
                            })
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
                let mut choices = vec![Choice::new(None, tr("All projects"))];
                choices.extend(list.into_iter().map(|(id, name)| Choice::new(Some(id), name)));
                let look =
                    Look { name: tr("Project"), icon: Some("folder-with-files"), placeholder: tr("All projects"), class: "max-w-full" };
                menu(choices, move || Some(project.get()), move |chosen| project.set(chosen), look)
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
        Some((count, day)) if total > 0 => pluralf(
            total,
            "{n} commit in the last year, the most on {day} ({count})",
            "{n} commits in the last year, the most on {day} ({count})",
            &[("day", &day_words(day, today)), ("count", &count)],
        ),
        _ => tr("No commits in the last year").to_owned(),
    };
    let cells: Vec<View> = calendar
        .days()
        .map(|(day, column, row)| {
            let count = days.get(&day).copied().unwrap_or(0);
            let style = format!("grid-column:{};grid-row:{}", column + 2, row + 2);
            let text = tip(&commits_words(count), &trf("on {day}", &[("day", &day_words(day, today))]));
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
    let weekdays: Vec<View> = [0, 2, 4]
        .into_iter()
        .map(|row| {
            let name = weekday_short(row);
            let style = format!("grid-column:1;grid-row:{}", row + 2);
            view! { span(class="heat-label heat-day pr-1/2", style=style, aria-hidden="true") { (name) } }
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
    let title = section_title(tr("Contributions"), summary);
    // What the selected day holds, said to a screen reader as the arrows move.
    let said = move || {
        selected.get().map_or_else(String::new, |day| {
            let (count, day) = (days.get(&day).copied().unwrap_or(0), day_words(day, today));
            match count {
                0 => trf("No commits on {day}", &[("day", &day)]),
                n => pluralf(n, "{n} commit on {day}", "{n} commits on {day}", &[("day", &day)]),
            }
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
                (tr("Less")) (legend) (tr("More"))
            }
        }
    }
}

/// The time zone's offset where a day starts, in minutes behind UTC (near enough: a change of time falls at night).
fn local_midnight(day: i64) -> Timestamp {
    day * DAY_MS + offset_at(day * DAY_MS) * 60_000
}

/// The time they spent in Polybius, over a period of its own filter (all time, a year, a quarter, a month or a week,
/// each with arrows to the one before and after): its total and daily average, its bars, the hours of the day, and for a
/// person, the shares of a phone, a laptop and a desktop. Projects do not filter it. When recording began is said when the period
/// starts before. `since` follows when recording began, for the footer.
fn time_section(id: Id, agent: bool, since: Signal<Option<Timestamp>>) -> View {
    let period = create_signal(Period::Week);
    let back = create_signal(0_i64);
    let data = create_signal(None::<TimeConnected>);
    let loading = create_signal(true);
    let problem = create_signal(None::<String>);
    let asked = create_signal(0_u32);
    // Asked again whenever the period changes; only the answer to the latest question is kept. All time asks for all
    // that is kept, and starts where their time does.
    create_effect(move || {
        let (chosen, back) = (period.get(), back.get());
        let today = today();
        let (start, end) = match chosen {
            Period::All => (today - KEPT_DAYS + 1, today + 1),
            _ => period_days(chosen, back, today, None),
        };
        let path = format!("/api/parties/{id}/time?from={}&to={}", local_midnight(start), local_midnight(end));
        let question = asked.get_untracked().wrapping_add(1);
        asked.set(question);
        loading.set(true);
        spawn_local(async move {
            let answer = api::get::<TimeConnected>(&path).await;
            if !data.is_alive() || asked.get_untracked() != question {
                return;
            }
            loading.set(false);
            match answer {
                Ok(answer) => {
                    problem.set(None);
                    since.set(answer.since);
                    data.set(Some(answer));
                }
                Err(e) => problem.set(Some(e.message)),
            }
        });
    });
    let title = if agent { tr("Time at work") } else { tr("Time connected") };
    // (A menu on a phone, where five periods do not fit side by side.)
    let picker = crate::ui::choice(
        Period::ALL.iter().map(|p| (*p, p.name().to_owned())).collect(),
        move || Some(period.get()),
        move |chosen| {
            back.set(0);
            period.set(chosen);
        },
        "glass-chip",
        tr("Period"),
        tr("Period"),
    );
    // Where the period stands, and how far the arrows go: never past now, nor before their first time.
    let today = today();
    let first_day = move || data.with(|d| d.as_ref().and_then(|d| d.first.or(d.since))).map(|at| local_day(at, offset_at(at)));
    let days = move || period_days(period.get(), back.get(), today, first_day());
    let may_go_back = move || period.get() != Period::All && first_day().is_some_and(|first| days().0 > first);
    let may_go_on = move || period.get() != Period::All && back.get() > 0;
    let arrow = move |earlier: bool| {
        let glyph = if earlier { "alt-arrow-left" } else { "alt-arrow-right" };
        let label = move || period.get().arrow_words(earlier);
        let allowed = move || if earlier { may_go_back() } else { may_go_on() };
        view! {
            button(
                r#type="button",
                class="btn btn-small btn-icon btn-glass shrink-0",
                aria-label=label,
                title=label,
                disabled=move || !allowed(),
                on:click=move |_| if allowed() { back.update(|b| *b += if earlier { 1 } else { -1 }) },
            ) { (icon(glyph, "h-4 w-4")) }
        }
    };
    let words = move || {
        let (start, end) = days();
        period_words(period.get(), start, end)
    };
    let figures = move || {
        let Some(time) = data.get_clone() else {
            return match problem.get_clone() {
                Some(problem) => view! { p(class="text-sm text-record") { (problem) } },
                None => view! { p(class="text-sm text-faint") { (tr("Loading…")) } },
            };
        };
        untrack(|| time_figures(&time, period.get_untracked(), days(), today, agent))
    };
    view! {
        section(class="space-y-1") {
            h3(class="text-sm font-semibold") { (title) }
            (picker)
            div(class="flex items-center gap-1") {
                (arrow(true))
                p(class="min-w-0 flex-1 truncate text-center text-sm font-medium tabular-nums", aria-live="polite") { (words) }
                (arrow(false))
            }
            div(class=move || if loading.get() && data.with(Option::is_some) { "space-y-2 pt-1/2 opacity-[0.55] transition-opacity duration-200" } else { "space-y-2 pt-1/2 transition-opacity duration-200" }) {
                (figures)
            }
        }
    }
}

/// What a period of time connected shows: when recording began if the period starts before, its total and daily
/// average, its bars, the hours of the day, and for a person, the devices.
fn time_figures(time: &TimeConnected, period: Period, (start, end): (i64, i64), today: i64, agent: bool) -> View {
    let since_day = time.since.map(|at| local_day(at, offset_at(at)));
    // (With nothing recorded yet, the empty period says so.)
    let recorded = match since_day {
        Some(day) if start < day && period != Period::All => {
            Some(trf("Recording began on {day}: nothing before it is counted.", &[("day", &date_words(day, today))]))
        }
        _ => None,
    };
    let recorded = match recorded {
        Some(words) => view! { p(class="hint mt-0") { (words) } },
        None => view! {},
    };
    let bars = bars(period, start, end, today);
    let seconds = seconds_by_bar(&time.buckets, &bars, offset_at);
    let total: u64 = seconds.iter().sum();
    if total == 0 {
        let empty = match (agent, time.first) {
            (true, None) => tr("No time at work recorded yet."),
            (false, None) => tr("No time connected recorded yet."),
            (true, Some(_)) => tr("No time at work in this period."),
            (false, Some(_)) => tr("No time connected in this period."),
        };
        return view! {
            (recorded)
            p(class="text-sm text-faint") { (empty) }
        };
    }
    let average = total / days_counted(start, end, today, since_day);
    let (total_words, average_words) = (duration_words(total), duration_words(average));
    // A line for the daily average only where each bar is a day.
    let daily = matches!(period, Period::Week | Period::Month);
    let chart = bars_chart(&bars, &seconds, daily.then_some(average), today);
    let hours = hours_chart(seconds_by_hour(&time.buckets, offset_at));
    let devices = if agent {
        view! {}
    } else {
        devices_split(time)
    };
    view! {
        (recorded)
        div(class="flex flex-wrap gap-x-4 gap-y-1") {
            div {
                p(class="text-xs text-muted") { (tr("Total")) }
                p(class="text-xl font-semibold tracking-tight") { (total_words) }
            }
            div {
                p(class="text-xs text-muted") { (tr("Daily average")) }
                p(class="text-xl font-semibold tracking-tight") { (average_words) }
            }
        }
        (chart)
        (hours)
        (devices)
    }
}

/// A period's bars: a column per bar on recessive gridlines, the axis's round lengths on the right, the daily average as
/// a line where each bar is a day, the bar holding today named in full ink. Many bars draw thinner, and only a few of
/// them are named.
fn bars_chart(bars: &[Bar], seconds: &[u64], average: Option<u64>, today: i64) -> View {
    let most = seconds.iter().copied().max().unwrap_or(0).max(average.unwrap_or(0));
    let (top, step) = time_axis(most);
    #[allow(clippy::cast_precision_loss)]
    let height = |seconds: u64| seconds as f64 / top as f64 * 100.0;
    let shown_average = average.unwrap_or(0);
    let grid: Vec<View> = (0..=top / step)
        .map(|i| {
            let at = i * step;
            let style = format!("bottom:{}%", height(at));
            // (A length too close to the average's line gives way to its label.)
            let words = if at.abs_diff(shown_average) * 10 < top && shown_average > 0 { String::new() } else { axis_words(at) };
            view! {
                div(class="chart-grid", style=style) {
                    span(class="chart-tick") { (words) }
                }
            }
        })
        .collect();
    let many = bars.len() > 14;
    let columns: Vec<View> = bars
        .iter()
        .zip(seconds)
        .map(|(bar, seconds)| {
            let text = tip(&duration_words(*seconds), &bar.label);
            let label = trf("{when}: {time}", &[("when", &bar.label), ("time", &duration_words(*seconds))]);
            let style = format!("height:{}%", height(*seconds));
            let class = if many { "chart-bar thin" } else { "chart-bar" };
            // (Many bars are pointed at, not each a stop of the keyboard.)
            let stop = if many { None } else { Some("0") };
            view! {
                div(class="chart-slot", data-tip=text, aria-label=label, role="img", tabindex=stop) {
                    span(class=class, style=style)
                }
            }
        })
        .collect();
    let names: Vec<View> = bars
        .iter()
        .map(|bar| {
            let class = if (bar.start..bar.end).contains(&today) {
                "whitespace-nowrap font-medium text-text"
            } else {
                "whitespace-nowrap"
            };
            let name = bar.name.clone();
            view! { span(class=class) { (name) } }
        })
        .collect();
    let names_style = format!("grid-template-columns:repeat({},minmax(0,1fr))", bars.len().max(1));
    let average_line = match average.filter(|a| *a > 0) {
        Some(average) => {
            let style = format!("bottom:{}%", height(average));
            view! {
                div(class="chart-average", style=style, aria-hidden="true") {
                    span(class="chart-tick") { (tr("avg")) }
                }
            }
        }
        None => view! {},
    };
    view! {
        div {
            div(class="week-chart") {
                (grid)
                (average_line)
                div(class="chart-bars") { (columns) }
            }
            div(class="chart-names", style=names_style) { (names) }
        }
    }
}

/// The hours of the day they are usually here: 24 small columns, each its share of their time in the period.
fn hours_chart(hours: [u64; 24]) -> View {
    let total: u64 = hours.iter().sum();
    let most = hours.iter().copied().max().unwrap_or(0).max(1);
    let columns: Vec<View> = hours
        .iter()
        .enumerate()
        .map(|(hour, seconds)| {
            #[allow(clippy::cast_precision_loss)]
            let (share, height) = (*seconds as f64 / total.max(1) as f64 * 100.0, *seconds as f64 / most as f64 * 100.0);
            let share = if *seconds > 0 && share < 1.0 {
                tr("<1 %").to_owned()
            } else {
                trf("{share} %", &[("share", &format!("{share:.0}"))])
            };
            let span = format!("{hour:02}:00–{:02}:00", (hour + 1) % 24);
            let text = tip(&share, &trf("{hours}, of their time", &[("hours", &span)]));
            let label = trf("{when}: {time}", &[("when", &span), ("time", &share)]);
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
            p(class="text-xs text-muted") { (tr("Hours of the day")) }
            div(class="hours-chart") { (columns) }
            div(class="hours-axis", aria-hidden="true") { (marks) }
        }
    }
}

/// How much of their time in the period was on a phone, a laptop and a desktop: a thin bar split in as many parts, each
/// named and counted under it (a kind they never used is left out).
fn devices_split(time: &TimeConnected) -> View {
    let seconds = [time.phone, time.laptop, time.desktop];
    let Some(shares) = percentages(&seconds) else { return view! {} };
    let kinds: Vec<(Device, u64)> =
        Device::ALL.into_iter().zip(shares).zip(seconds).filter(|(_, s)| *s > 0).map(|(share, _)| share).collect();
    let label = kinds
        .iter()
        .map(|(kind, share)| trf("{device} {share} %", &[("device", &device_word(*kind)), ("share", share)]))
        .collect::<Vec<_>>()
        .join(", ");
    let parts: Vec<View> = kinds
        .iter()
        .map(|(kind, share)| {
            let (class, style) = (format!("split-part {}", kind.as_str()), format!("flex-grow:{}", (*share).max(1)));
            view! { span(class=class, style=style) }
        })
        .collect();
    let keys: Vec<View> = kinds
        .iter()
        .map(|(kind, share)| {
            let (class, label) = (format!("split-key {}", kind.as_str()), device_word(*kind));
            let share = trf("{share} %", &[("share", share)]);
            view! {
                span(class="inline-flex items-center gap-1/3") {
                    span(class=class)
                    span(class="text-muted") { (label) }
                    span(class="font-medium tabular-nums") { (share) }
                }
            }
        })
        .collect();
    view! {
        div(class="space-y-1/2") {
            p(class="text-xs text-muted") { (tr("Devices")) }
            div(class="split-bar", role="img", aria-label=label) { (parts) }
            div(class="flex flex-wrap justify-between gap-x-2 gap-y-1/3 text-xs", aria-hidden="true") { (keys) }
        }
    }
}

/// What the profile measures, and what the one looking may see of it.
fn footer(store: Store, data: &PartyProfile, since: Option<Timestamp>, agent: bool) -> View {
    let since = since.map(|at| date_words(local_day(at, offset_at(at)), today()));
    let commits = if agent {
        tr("Commits count those it committed, on each project's main branch.")
    } else {
        tr("Commits count those they wrote or asked for (Asked-by), on each project's main branch.")
    };
    let time = match (agent, since) {
        (true, Some(since)) => trf("Time at work is the time its turns ran, recorded since {day}.", &[("day", &since)]),
        (true, None) => tr("Time at work is the time its turns run.").to_owned(),
        (false, Some(since)) => trf(
            "Time connected is the time a Polybius page of theirs was open and in front of them, used or not, on a phone, \
             a laptop or a desktop, recorded since {day}.",
            &[("day", &since)],
        ),
        (false, None) => tr("Time connected is the time a Polybius page of theirs is open and in front of them.").to_owned(),
    };
    let scope = if store.may(access::Act::ReachEveryChannel) {
        tr("As a head, you see all of their projects and conversations.")
    } else if store.is_me(data.party) {
        tr("Others see only what they share with you.")
    } else {
        tr("Only the projects and conversations you share with them count.")
    };
    let filters = tr("The project chosen filters only the commits.");
    view! { p(class="hint border-t border-border pt-1") { (commits) " " (time) " " (filters) " " (scope) } }
}

#[cfg(test)]
mod tests {
    use super::*;
    use polybius_protocol::testing::u;

    #[test]
    fn a_profile_says_what_they_run_as_far_as_one_shares_it() {
        let user = |n: i64, role: Role| User {
            id: u(n),
            username: format!("u{n}"),
            display_name: format!("U{n}"),
            role,
            is_agent: role == Role::Agent,
            avatar: None,
            may_update: false,
            github_login: None,
            github_id: None,
            bio: String::new(),
            removed: false,
        };
        let channel = |n: i64, name: &str, members: &[i64], leads: &[i64]| Channel {
            id: polybius_protocol::testing::c(n),
            kind: ChannelKind::Channel,
            name: name.to_lowercase(),
            display_name: name.to_owned(),
            topic: String::new(),
            members: members.iter().copied().map(u).collect(),
            icon: None,
            created_by: u(1),
            repository: None,
            leads: leads.iter().copied().map(u).collect(),
            picture: None,
            archived_at: None,
            versioning: Default::default(),
        };
        // (Only the channels the one looking is in are given.)
        let mine =
            [channel(1, "Design", &[1, 2], &[1, 2]), channel(2, "Plans", &[1, 2], &[2]), channel(3, "Ops", &[1, 3], &[1])];
        assert_eq!(runs(&user(1, Role::Head), "Atlas", &mine), "Head of Atlas · Lead of #Design, #Ops");
        assert_eq!(runs(&user(2, Role::Member), "Atlas", &mine), "Lead of #Design, #Plans");
        assert_eq!(runs(&user(3, Role::Member), "Atlas", &mine), "");
        assert_eq!(runs(&user(4, Role::Head), "", &[]), "Head of the workspace");
        assert_eq!(runs(&user(5, Role::Agent), "Atlas", &mine), "");
        // The other workspaces both are in, the one shown left out.
        let shared = |slug: &str, name: &str, role, leads: &[&str]| polybius_protocol::SharedWorkspace {
            slug: slug.into(),
            name: name.into(),
            role,
            leads: leads.iter().map(|l| (*l).to_owned()).collect(),
        };
        let both = [shared("atlas", "Atlas", Role::Head, &[]), shared("lab", "Lab", Role::Member, &["Plans"])];
        assert_eq!(elsewhere(&both, Some("atlas")), "Member of Lab (Lead of #Plans)");
        assert_eq!(elsewhere(&both, None), "Head of Atlas · Member of Lab (Lead of #Plans)");
        assert_eq!(elsewhere(&both[..1], Some("atlas")), "");
    }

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
    fn time_by_bar_and_by_hour() {
        let at = |day: i64, hour: i64| day * DAY_MS + hour * 3_600_000;
        let buckets = [
            (at(NOV_15, 9), 900),
            (at(NOV_15, 9) + 900_000, 600),
            (at(NOV_15 - 1, 23), 300),
            (at(NOV_15 - 6, 12), 60),
            (at(NOV_15 - 7, 12), 7_200),
        ];
        // This week, Monday 9 to Sunday 15 November: in UTC, and an hour ahead (yesterday's 23:00 is today's midnight).
        let (start, end) = period_days(Period::Week, 0, NOV_15, None);
        let week = bars(Period::Week, start, end, NOV_15);
        assert_eq!(seconds_by_bar(&buckets, &week, |_| 0), [60, 0, 0, 0, 0, 300, 1_500]);
        assert_eq!(seconds_by_bar(&buckets, &week, |_| -60), [60, 0, 0, 0, 0, 0, 1_800]);
        let hours = seconds_by_hour(&buckets, |_| 0);
        assert_eq!((hours[9], hours[12], hours[23]), (1_500, 7_260, 300));
    }

    #[test]
    fn periods_and_their_words() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2026, 11, 15), NOV_15);
        assert_eq!(days_from_civil(2024, 2, 29), days_from_civil(2024, 3, 1) - 1);
        let words = |period, back| {
            let (start, end) = period_days(period, back, NOV_15, None);
            period_words(period, start, end)
        };
        // This week (Sunday the 15th ends it), the one before, and one across months and years.
        assert_eq!(words(Period::Week, 0), "9–15 Nov 2026");
        assert_eq!(words(Period::Week, 1), "2–8 Nov 2026");
        assert_eq!(words(Period::Week, 2), "26 Oct – 1 Nov 2026");
        assert_eq!(words(Period::Week, 45), "29 Dec 2025 – 4 Jan 2026");
        assert_eq!(words(Period::Month, 0), "November 2026");
        assert_eq!(words(Period::Month, 11), "December 2025");
        assert_eq!(words(Period::Month, 12), "November 2025");
        assert_eq!(words(Period::Quarter, 0), "Q4 2026");
        assert_eq!(words(Period::Quarter, 4), "Q4 2025");
        assert_eq!(words(Period::Year, 1), "2025");
        assert_eq!(words(Period::All, 0), "All time");
        // Their days.
        assert_eq!(period_days(Period::Month, 0, NOV_15, None), (days_from_civil(2026, 11, 1), days_from_civil(2026, 12, 1)));
        assert_eq!(period_days(Period::Quarter, 0, NOV_15, None), (days_from_civil(2026, 10, 1), days_from_civil(2027, 1, 1)));
        assert_eq!(period_days(Period::Year, 0, NOV_15, None), (days_from_civil(2026, 1, 1), days_from_civil(2027, 1, 1)));
        // All time from the first day with time, never further back than what is kept, through today.
        assert_eq!(period_days(Period::All, 0, NOV_15, Some(NOV_15 - 10)), (NOV_15 - 10, NOV_15 + 1));
        assert_eq!(period_days(Period::All, 0, NOV_15, Some(NOV_15 - 900)), (NOV_15 - KEPT_DAYS + 1, NOV_15 + 1));
        assert_eq!(period_days(Period::All, 0, NOV_15, None), (NOV_15, NOV_15 + 1));
    }

    #[test]
    fn each_period_has_its_bars() {
        let bars_of = |period, back| {
            let (start, end) = period_days(period, back, NOV_15, None);
            bars(period, start, end, NOV_15)
        };
        let week = bars_of(Period::Week, 0);
        assert_eq!(week.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(), WEEKDAYS);
        let month = bars_of(Period::Month, 0);
        assert_eq!(month.len(), 30);
        assert_eq!(
            month.iter().filter(|b| !b.name.is_empty()).map(|b| b.name.as_str()).collect::<Vec<_>>(),
            ["1", "8", "15", "22", "29"]
        );
        // A quarter by weeks from Monday, the first and last cut at its ends, each month named at its first week.
        let quarter = bars_of(Period::Quarter, 0);
        assert_eq!(quarter.len(), 14);
        assert_eq!(quarter[0].start, days_from_civil(2026, 10, 1));
        assert_eq!(quarter[0].end, days_from_civil(2026, 10, 5));
        assert_eq!(quarter[0].label, "1–4 Oct");
        assert_eq!(quarter.last().unwrap().end, days_from_civil(2027, 1, 1));
        assert_eq!(
            quarter.iter().filter(|b| !b.name.is_empty()).map(|b| b.name.as_str()).collect::<Vec<_>>(),
            ["Oct", "Nov", "Dec"]
        );
        assert!(quarter.windows(2).all(|w| w[0].end == w[1].start));
        let year = bars_of(Period::Year, 0);
        assert_eq!(year.len(), 12);
        assert_eq!((year[0].name.as_str(), year[0].label.as_str()), ("J", "January 2026"));
        // All time: a month each, from the first day's month, the first cut at that day.
        let (start, end) = period_days(Period::All, 0, NOV_15, Some(days_from_civil(2026, 9, 20)));
        let all = bars(Period::All, start, end, NOV_15);
        assert_eq!(
            all.iter().map(|b| b.label.as_str()).collect::<Vec<_>>(),
            ["September 2026", "October 2026", "November 2026"]
        );
        assert_eq!((all[0].start, all[2].end), (days_from_civil(2026, 9, 20), NOV_15 + 1));
        // A daily average counts the days from recording on, through today.
        let (start, end) = period_days(Period::Week, 0, NOV_15, None);
        assert_eq!(days_counted(start, end, NOV_15, None), 7);
        assert_eq!(days_counted(start, end, NOV_15, Some(NOV_15 - 2)), 3);
        assert_eq!(days_counted(start, end, NOV_15 - 3, None), 4);
        assert_eq!(days_counted(start, end, NOV_15, Some(NOV_15 + 9)), 1);
    }

    #[test]
    fn lengths_shares_and_axes() {
        assert_eq!(duration_words(0), "0 min");
        assert_eq!(duration_words(59), "0 min");
        assert_eq!(duration_words(45 * 60), "45 min");
        assert_eq!(duration_words(3_600), "1 h");
        assert_eq!(duration_words(12 * 3_600 + 30 * 60 + 20), "12 h 30 min");
        assert_eq!(percentages(&[1, 4]), Some(vec![20, 80]));
        assert_eq!(percentages(&[1, 2]), Some(vec![33, 67]));
        assert_eq!(percentages(&[0, 9]), Some(vec![0, 100]));
        assert_eq!(percentages(&[0, 0]), None);
        assert_eq!(percentages(&[1, 1, 1]), Some(vec![34, 33, 33]));
        assert_eq!(percentages(&[2, 1, 7]), Some(vec![20, 10, 70]));
        assert_eq!(percentages(&[0, 0, 3]), Some(vec![0, 0, 100]));
        // Round lengths, two to four steps.
        assert_eq!(time_axis(0), (900, 900));
        assert_eq!(time_axis(20 * 60), (1_800, 900));
        assert_eq!(time_axis(50 * 60), (3_600, 900));
        assert_eq!(time_axis(100 * 60), (7_200, 1_800));
        assert_eq!(time_axis(5 * 3_600), (6 * 3_600, 3_600 * 2));
        assert_eq!(time_axis(23 * 3_600), (24 * 3_600, 6 * 3_600));
    }
}
