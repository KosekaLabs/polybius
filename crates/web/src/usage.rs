//! What an agent's requests to its models took in the last days, in its row of the Agents card (the heads only): the
//! week's figures, a bar a day for the tokens it read (the part read from the model's cache a lighter step of it), and
//! the places (conversations, threads) that took the most. Each turn reads the agent's whole context again, most of it
//! from the cache, so a long session takes more at every turn: this shows which agent takes what, on which days, where,
//! and how much its subagents take. Read once as the settings open. Above them, for an agent working through Claude
//! Code, the Claude account it is signed in with (its address) and that account's usage limits: the 5-hour window and
//! the week's, each with the share used and when it starts again.

use polybius_protocol::{AgentLimits, AgentUsage, Id, UsageDay, UsageLimit, UsagePlace};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{compact, plural, tr, trf},
    store::Store,
};

/// How many days the counts go back, today's included (as the server counts them).
const DAYS: i64 = 7;
/// A day, in milliseconds.
const DAY_MS: i64 = 86_400_000;

/// The agent `agent`'s usage: loading, nothing yet, or its figures, days and places. `harness` is the agent's current
/// harness id (`"claude-code"`, `"codex"`, …): Claude account limits are fetched and shown only for `"claude-code"`.
pub fn section(store: Store, agent: Id, harness: Signal<Option<String>>) -> View {
    let usage = create_signal(None::<AgentUsage>);
    spawn_local(async move {
        match api::get::<AgentUsage>(&format!("/api/agents/{agent}/usage")).await {
            Ok(got) if usage.is_alive() => usage.set(Some(got)),
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
    let shown = move || match usage.get_clone() {
        None => view! { p(class="hint mt-0") { (tr("Loading…")) } },
        Some(usage) if usage.days.iter().all(|d| d.requests == 0) => {
            view! { p(class="hint mt-0") { (tr("No requests in the last 7 days.")) } }
        }
        Some(usage) => usage_view(&usage, today()),
    };
    view! { div(class="agent-usage space-y-2") { (limits_section(agent, harness)) (shown) } }
}

/// The usage limits of the agent's Claude account, as Claude Code reports them: fetched and shown only when the agent
/// works through Claude Code (`harness == Some("claude-code")`), avoiding flicker and 400s for Codex/Antigravity/Polybius.
fn limits_section(agent: Id, harness: Signal<Option<String>>) -> View {
    let limits = create_signal(None::<Result<AgentLimits, ()>>);
    let asked = create_signal(false);
    let epoch = create_signal(0u32);
    create_effect(move || {
        let is_claude = harness.with(|h| h.as_deref() == Some("claude-code"));
        if is_claude && !asked.get_untracked() {
            asked.set(true);
            limits.set(None);
            let mine = epoch.get_untracked().wrapping_add(1);
            epoch.set(mine);
            spawn_local(async move {
                let got = api::get::<AgentLimits>(&format!("/api/agents/{agent}/limits")).await;
                if limits.is_alive() && epoch.get_untracked() == mine {
                    limits.set(Some(got.map_err(|_| ())));
                }
            });
        } else if !is_claude && asked.get_untracked() {
            asked.set(false);
            epoch.set(epoch.get_untracked().wrapping_add(1));
            limits.set(None);
        }
    });
    let shown = move || {
        if !harness.with(|h| h.as_deref() == Some("claude-code")) {
            return view! {};
        }
        match limits.get_clone() {
            None => view! { p(class="hint mt-0") { (tr("Asking Claude Code for its account's limits…")) } },
            Some(Err(())) => view! {},
            Some(Ok(found)) => {
                // (The account it is signed in to, for the heads, beside its usage.)
                let account = match found.account.as_deref() {
                    Some(address) => {
                        let said = trf("Signed in to Claude as {address}.", &[("address", &address)]);
                        view! { p(class="hint mt-0") { (said) } }
                    }
                    None => view! {},
                };
                let limits = if found.limits.is_empty() {
                    let said = found.problem.unwrap_or_default();
                    view! {
                        p(class="hint mt-0") {
                            (tr("Claude Code reports no usage limits for its account."))
                            (if said.is_empty() { String::new() } else { format!(" ({said})") })
                        }
                    }
                } else {
                    let rows: Vec<View> = found.limits.iter().map(limit_row).collect();
                    view! {
                        div(class="space-y-1/2") {
                            div(class="usage-legend") { span { (tr("Limits of its Claude account")) } }
                            div(class="usage-days") { (rows) }
                        }
                    }
                };
                view! { div(class="space-y-1/2") { (account) (limits) } }
            }
        }
    };
    view! { div { (shown) } }
}

/// A window of the account's limit: its name, how much of it is used (a meter, full from 90 %), and when it starts
/// again under it.
fn limit_row(limit: &UsageLimit) -> View {
    let name = match (limit.window.as_str(), limit.model.as_deref()) {
        ("session", _) => tr("5 hours").to_owned(),
        ("week", _) => tr("Week").to_owned(),
        (_, Some(model)) => trf("Week, {model}", &[("model", &model)]),
        (other, None) => other.to_owned(),
    };
    let used = trf("{share} %", &[("share", &limit.used)]);
    let label = trf("{window}: {share} % used", &[("window", &name), ("share", &limit.used)]);
    let fill = if limit.used >= 90 { "meter-fill full" } else { "meter-fill" };
    let style = format!("width:{}%", limit.used.min(100));
    let resets = limit.resets.map_or_else(String::new, |at| trf("Resets {when}", &[("when", &crate::updates::moment(at))]));
    view! {
        span(class="usage-day") { (name) }
        div(class="meter", role="img", aria-label=label) { span(class=fill, style=style) }
        span(class="usage-figure") { (used) }
        span(class="usage-detail") { (resets) }
    }
}

/// Today, in days since 1970 (UTC), by the browser's clock.
fn today() -> i64 {
    #[allow(clippy::cast_possible_truncation)]
    let today = (js_sys::Date::now() / DAY_MS as f64).floor() as i64;
    today
}

/// A day written `2026-11-19`, in days since 1970 (none if it is not one).
fn day_number(day: &str) -> Option<i64> {
    let mut parts = day.split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: i64 = parts.next()?.parse().ok()?;
    let date: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&date) {
        return None;
    }
    // (The Gregorian calendar's count, its years starting in March so that a leap day ends one.)
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let of_era = year - era * 400;
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + date - 1;
    Some(era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468)
}

/// The days shown, the latest first: each of the last `DAYS` up to `today` (or up to the latest the server counted,
/// should the browser's clock be behind), with its counts when it had requests, then any other day the server counted.
fn week(days: &[UsageDay], today: i64) -> Vec<(i64, Option<&UsageDay>)> {
    let counted: Vec<(i64, &UsageDay)> = days.iter().filter_map(|d| Some((day_number(&d.day)?, d))).collect();
    let last = counted.iter().map(|(n, _)| *n).fold(today, i64::max);
    let mut shown: Vec<i64> = (last - DAYS + 1..=last).collect();
    for (n, _) in &counted {
        if !shown.contains(n) {
            shown.push(*n);
        }
    }
    shown.sort_unstable_by(|a, b| b.cmp(a));
    shown.into_iter().map(|n| (n, counted.iter().find(|(m, _)| *m == n).map(|(_, d)| *d))).collect()
}

/// The days' counts added up.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Totals {
    requests: u64,
    read: u64,
    cache_read: u64,
    written: u64,
    subagent_requests: u64,
    subagent_tokens: u64,
}

impl Totals {
    fn of(days: &[UsageDay]) -> Totals {
        days.iter().fold(Totals::default(), |t, d| Totals {
            requests: t.requests.saturating_add(d.requests),
            read: t.read.saturating_add(d.read),
            cache_read: t.cache_read.saturating_add(d.cache_read),
            written: t.written.saturating_add(d.written),
            subagent_requests: t.subagent_requests.saturating_add(d.subagent_requests),
            subagent_tokens: t.subagent_tokens.saturating_add(d.subagent_tokens),
        })
    }

    /// Every token, read and written.
    fn tokens(&self) -> u64 {
        self.read.saturating_add(self.written)
    }
}

/// `part` of `whole`, in whole percents (`93 %`): `<1 %` for a part too small to show as one, and never 100 % while
/// some is left out.
fn share(part: u64, whole: u64) -> String {
    if part == 0 || whole == 0 {
        return trf("{share} %", &[("share", &0)]);
    }
    #[allow(clippy::cast_precision_loss)]
    let percent = part as f64 / whole as f64 * 100.0;
    if percent < 1.0 {
        return tr("<1 %").to_owned();
    }
    let rounded = if part < whole { percent.round().min(99.0) } else { 100.0 };
    trf("{share} %", &[("share", &format!("{rounded:.0}"))])
}

/// How long a bar is, in percents of the longest one.
fn length(value: u64, most: u64) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let length = if most == 0 { 0.0 } else { value as f64 / most as f64 * 100.0 };
    length
}

/// A day, as its row names it: `Today`, `Yesterday`, else `Tue, Nov 17` (all in UTC, as the counts are).
fn day_name(day: i64, today: i64) -> String {
    match today - day {
        0 => tr("Today").to_owned(),
        1 => tr("Yesterday").to_owned(),
        _ => crate::time::utc_day(day * DAY_MS + DAY_MS / 2),
    }
}

/// A day's figures besides what it read, in words: `93 % from the cache · 35K written · 412 requests · 200K by
/// subagents` (the last only when its subagents took some).
fn day_words(day: &UsageDay) -> String {
    let mut words = vec![
        trf("{share} from the cache", &[("share", &share(day.cache_read, day.read))]),
        trf("{tokens} written", &[("tokens", &compact(day.written))]),
        plural(day.requests, "{n} request", "{n} requests"),
    ];
    if day.subagent_tokens > 0 {
        words.push(trf("{tokens} by subagents", &[("tokens", &compact(day.subagent_tokens))]));
    }
    words.join(" · ")
}

/// A place, as the agent names it (`@ada`, `#design`), and whether it was a thread there.
fn place_name(place: &UsagePlace) -> String {
    let name = crate::i18n::server(&place.place);
    if place.thread_root.is_some() { trf("{place}, in a thread", &[("place", &name)]) } else { name }
}

/// What a place took, in words: `1.9M read · 60K written · 300 requests · 200K by subagents` (the last only when its
/// subagents took some).
fn place_words(place: &UsagePlace) -> String {
    let mut words = vec![
        trf("{tokens} read", &[("tokens", &compact(place.read))]),
        trf("{tokens} written", &[("tokens", &compact(place.written))]),
        plural(place.requests, "{n} request", "{n} requests"),
    ];
    if place.subagent_tokens > 0 {
        words.push(trf("{tokens} by subagents", &[("tokens", &compact(place.subagent_tokens))]));
    }
    words.join(" · ")
}

/// The usage counted: the week's figures, its days, its places, and what they count.
fn usage_view(usage: &AgentUsage, today: i64) -> View {
    let total = Totals::of(&usage.days);
    let figures = figures(&total);
    let days = days_view(&usage.days, today);
    let places = places_view(&usage.places, total.tokens());
    let mut note = tr(
        "The last 7 days, by UTC day. Each turn reads the agent's whole context again, most of it from the cache: a long session takes more at every turn.",
    )
    .to_owned();
    if total.subagent_requests > 0 {
        let requests = plural(total.subagent_requests, "{n} request", "{n} requests");
        note.push(' ');
        note.push_str(&trf(
            "Its subagents took {tokens} tokens in {requests}, counted in these totals.",
            &[("tokens", &compact(total.subagent_tokens)), ("requests", &requests)],
        ));
    }
    view! {
        div(class="space-y-2") {
            (figures)
            (days)
            (places)
            p(class="hint mt-0") { (note) }
        }
    }
}

/// The week's figures, in a row: requests, tokens read, the share read from the cache, tokens written, and the
/// subagents' share of all.
fn figures(total: &Totals) -> View {
    let figures = [
        (tr("Requests"), compact(total.requests)),
        (tr("Tokens read"), compact(total.read)),
        (tr("Read from the cache"), share(total.cache_read, total.read)),
        (tr("Tokens written"), compact(total.written)),
        (tr("By subagents"), share(total.subagent_tokens, total.tokens())),
    ];
    let figures: Vec<View> = figures
        .into_iter()
        .map(|(name, value)| {
            view! {
                div {
                    dt(class="text-xs text-muted") { (name) }
                    dd(class="usage-total") { (value) }
                }
            }
        })
        .collect();
    view! { dl(class="usage-figures") { (figures) } }
}

/// A bar a day for the tokens read, the latest day first, each with its figures beside and under it.
fn days_view(days: &[UsageDay], today: i64) -> View {
    let week = week(days, today);
    let most = week.iter().filter_map(|(_, d)| d.map(|d| d.read)).max().unwrap_or(0);
    let rows: Vec<View> = week.into_iter().map(|(n, day)| day_row(n, day, most, today)).collect();
    view! {
        div(class="space-y-1/2") {
            div(class="usage-legend", aria-hidden="true") {
                span { (tr("Tokens read each day")) }
                span(class="inline-flex items-center gap-1/3") { span(class="usage-key fresh") span { (tr("Uncached")) } }
                span(class="inline-flex items-center gap-1/3") { span(class="usage-key cached") span { (tr("From the cache")) } }
            }
            div(class="usage-days") { (rows) }
        }
    }
}

/// A day's row: its name, its bar (read anew from the baseline, then read from the cache) and what it read, with its
/// other figures under the bar; a day without requests only its name and a faint 0.
fn day_row(n: i64, day: Option<&UsageDay>, most: u64, today: i64) -> View {
    let name = day_name(n, today);
    let class = if n == today { "usage-day today" } else { "usage-day" };
    let Some(day) = day.filter(|d| d.requests > 0) else {
        return view! {
            span(class=class) { (name) }
            span(class="usage-track")
            span(class="usage-figure none") { "0" }
        };
    };
    let fresh = day.read.saturating_sub(day.cache_read);
    let cached = day.read.min(day.cache_read);
    let label = trf(
        "{day}: {read} tokens read, {share} from the cache",
        &[("day", &name), ("read", &compact(day.read)), ("share", &share(cached, day.read))],
    );
    let bar_style = format!("width:{:.2}%", length(day.read, most));
    let part = |tokens: u64, class: &'static str| {
        if tokens == 0 {
            view! {}
        } else {
            let style = format!("flex-grow:{:.2}", length(tokens, day.read));
            view! { span(class=class, style=style) }
        }
    };
    let (fresh, cached) = (part(fresh, "usage-part fresh"), part(cached, "usage-part cached"));
    let read = compact(day.read);
    let words = day_words(day);
    view! {
        span(class=class) { (name) }
        span(class="usage-track", role="img", aria-label=label) {
            span(class="usage-bar", style=bar_style) { (fresh) (cached) }
        }
        span(class="usage-figure") { (read) }
        span(class="usage-detail") { (words) }
    }
}

/// The places that took the most, the most first: each one's share of all the tokens, and what it took.
fn places_view(places: &[UsagePlace], tokens: u64) -> View {
    if places.is_empty() {
        return view! {};
    }
    let rows: Vec<View> = places
        .iter()
        .map(|place| {
            let name = place_name(place);
            let part = share(place.read.saturating_add(place.written), tokens);
            let words = place_words(place);
            view! {
                li(class="py-1/2 first:pt-0 last:pb-0") {
                    div(class="flex items-baseline gap-1 text-sm") {
                        span(class="min-w-0 flex-1 truncate") { (name) }
                        span(class="usage-figure") { (part) }
                    }
                    p(class="text-xs text-muted") { (words) }
                }
            }
        })
        .collect();
    view! {
        div(class="space-y-1/2") {
            p(class="text-xs text-muted") { (tr("Where it took the most")) }
            ul(class="divide-y divide-border") { (rows) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(day: &str, read: u64) -> UsageDay {
        UsageDay { day: day.to_owned(), requests: 1, read, ..UsageDay::default() }
    }

    #[test]
    fn days_by_their_number() {
        assert_eq!(day_number("1970-01-01"), Some(0));
        assert_eq!(day_number("1969-12-31"), Some(-1));
        assert_eq!(day_number("2000-02-29"), Some(11_016));
        assert_eq!(day_number("2026-11-19"), Some(20_776));
        assert_eq!(day_number("2026-13-01"), None);
        assert_eq!(day_number("2026-11-19T00"), None);
        assert_eq!(day_number("today"), None);
    }

    #[test]
    fn the_week_runs_back_from_today_with_every_day() {
        let today = 20_776;
        let days = [day("2026-11-17", 5), day("2026-11-19", 9)];
        let week = week(&days, today);
        let numbers: Vec<i64> = week.iter().map(|(n, _)| *n).collect();
        assert_eq!(numbers, (20_770..=20_776).rev().collect::<Vec<_>>());
        assert_eq!(week[0].1.map(|d| d.read), Some(9));
        assert!(week[1].1.is_none());
        assert_eq!(week[2].1.map(|d| d.read), Some(5));
    }

    #[test]
    fn a_day_the_browser_has_not_reached_yet_still_shows() {
        // (The browser's clock a day behind the server's.)
        let days = [day("2026-11-20", 3), day("2026-11-10", 1)];
        let week = week(&days, 20_776);
        assert_eq!(week.first().map(|(n, _)| *n), Some(20_777));
        assert_eq!(week.len(), 8);
        assert_eq!(week.last().map(|(n, d)| (*n, d.map(|d| d.read))), Some((20_767, Some(1))));
    }

    #[test]
    fn totals_add_the_days_up() {
        let days = [
            UsageDay {
                requests: 2,
                read: 1_000,
                cache_read: 900,
                written: 50,
                subagent_requests: 1,
                subagent_tokens: 300,
                ..UsageDay::default()
            },
            UsageDay { requests: 3, read: 2_000, cache_read: 1_500, written: 70, ..UsageDay::default() },
        ];
        let total = Totals::of(&days);
        assert_eq!((total.requests, total.read, total.cache_read, total.written), (5, 3_000, 2_400, 120));
        assert_eq!((total.subagent_requests, total.subagent_tokens, total.tokens()), (1, 300, 3_120));
    }

    #[test]
    fn shares_in_whole_percents() {
        assert_eq!(share(93, 100), "93 %");
        assert_eq!(share(0, 100), "0 %");
        assert_eq!(share(5, 0), "0 %");
        assert_eq!(share(1, 1_000), "<1 %");
        assert_eq!(share(999, 1_000), "99 %");
        assert_eq!(share(7, 7), "100 %");
    }

    #[test]
    fn bars_against_the_longest() {
        assert!((length(50, 200) - 25.0).abs() < 1e-9);
        assert!((length(200, 200) - 100.0).abs() < 1e-9);
        assert!(length(0, 0).abs() < 1e-9);
    }

    #[test]
    fn what_a_day_and_a_place_took_in_words() {
        let one = UsageDay {
            day: "2026-11-19".to_owned(),
            requests: 412,
            read: 1_200_000,
            cache_read: 1_116_000,
            written: 35_000,
            subagent_requests: 0,
            subagent_tokens: 0,
        };
        assert_eq!(day_words(&one), "93 % from the cache · 35K written · 412 requests");
        let busy = UsageDay { subagent_requests: 4, subagent_tokens: 200_000, ..one };
        assert_eq!(day_words(&busy), "93 % from the cache · 35K written · 412 requests · 200K by subagents");
        let place = UsagePlace {
            place: "@ada".to_owned(),
            channel_id: polybius_protocol::testing::c(3),
            thread_root: Some(polybius_protocol::testing::m(7)),
            requests: 1,
            read: 1_900_000,
            written: 60_000,
            subagent_tokens: 0,
        };
        assert_eq!(place_name(&place), "@ada, in a thread");
        assert_eq!(place_words(&place), "1.9M read · 60K written · 1 request");
        assert_eq!(place_name(&UsagePlace { place: "#design".to_owned(), thread_root: None, ..place }), "#design");
    }
}
