//! An agent's scheduled wake-ups, in its row of the Agents card (the heads only): whether it wakes up on its own, and
//! how often. Each change is saved at once, and the server applies it at once.

use polybius_protocol::{AgentWakeUps, OldId, MAX_WAKE_MINUTES, MIN_WAKE_MINUTES};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{tr, trf},
    store::Store,
    time,
};

/// The intervals offered, in minutes (said by `interval`). Any other number of minutes is typed.
const CHOICES: [i64; 7] = [15, 30, 60, 120, 360, 720, 1440];

/// An interval, shortly: `45 min`, `1 h`, `1 h 30 min`.
pub fn interval(minutes: i64) -> String {
    match (minutes / 60, minutes % 60) {
        (0, m) => trf("{minutes} min", &[("minutes", &m)]),
        (h, 0) => trf("{hours} h", &[("hours", &h)]),
        (h, m) => trf("{hours} h {minutes} min", &[("hours", &h), ("minutes", &m)]),
    }
}

/// A moment, as the settings say it: `9:15 PM`, `yesterday at 9:15 PM`, `on Nov 3 at 9:15 PM`.
pub(crate) fn moment(at: i64) -> String {
    let clock = time::clock(at);
    match time::day_of(at) {
        time::Day::Today => clock,
        time::Day::Yesterday => trf("yesterday at {time}", &[("time", &clock)]),
        time::Day::On(day) => trf("on {day} at {time}", &[("day", &day), ("time", &clock)]),
    }
}

/// When it last woke up and when it next does, in words.
fn when_words(plan: &AgentWakeUps) -> String {
    let last = plan.last.map(moment);
    let next = plan.next.map(moment);
    match (last, next) {
        (Some(last), Some(next)) => trf("Last woke up {last}. Next {next}.", &[("last", &last), ("next", &next)]),
        (None, Some(next)) => trf("Not woken up yet. Next {next}.", &[("next", &next)]),
        (Some(last), None) => trf("Last woke up {last}.", &[("last", &last)]),
        (None, None) => tr("Not woken up yet.").to_owned(),
    }
}

/// The agent `agent`'s wake-ups: its switch, then while they are on how often, and when.
pub fn section(store: Store, agent: OldId) -> View {
    let plan = create_signal(None::<AgentWakeUps>);
    let path = move || format!("/api/agents/{agent}/wake-ups");
    spawn_local(async move {
        match api::get::<AgentWakeUps>(&path()).await {
            Ok(got) if plan.is_alive() => plan.set(Some(got)),
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
    // Saves the wake-ups as changed, shown at once; the server's answer (or, if it refuses, what it keeps) follows.
    let save = move |changed: AgentWakeUps| {
        let before = plan.get_clone_untracked();
        plan.set(Some(changed.clone()));
        spawn_local(async move {
            match api::put::<AgentWakeUps>(&path(), &changed).await {
                Ok(saved) if plan.is_alive() => plan.set(Some(saved)),
                Ok(_) => {}
                Err(e) => {
                    store.fail(e);
                    if plan.is_alive() {
                        plan.set(before);
                    }
                }
            }
        });
    };
    let on = create_selector(move || plan.with(|p| p.as_ref().is_some_and(|p| p.on)));
    let set_on = move |value: bool| {
        if let Some(mut changed) = plan.get_clone_untracked().filter(|p| p.on != value) {
            changed.on = value;
            save(changed);
        }
    };
    let switch = crate::ui::switch(move || on.get(), set_on, tr("Wakes up on its own"));
    let minutes = create_selector(move || plan.with(|p| p.as_ref().map(|p| p.minutes)));
    let when = create_selector(move || plan.with(|p| p.as_ref().map(when_words)));
    let works = create_selector(move || plan.with(|p| p.as_ref().is_none_or(|p| p.works)));
    let loaded = create_selector(move || plan.with(Option::is_some));
    view! {
        div(class="space-y-1") {
            div(class="setting-row text-sm") {
                span {
                    span(class="block") { (tr("Wakes up on its own")) }
                    span(class="block text-xs text-faint") {
                        (tr("Every so often it starts by itself, in a thread of its conversation with you, with your rights, and does what is due by its memory and the workspace's instructions. It writes only when something needs a person."))
                    }
                }
                (switch)
            }
            (if !loaded.get() {
                view! { p(class="hint mt-0") { (tr("Loading…")) } }
            } else if on.get() {
                // (Rebuilt when the interval changes: its control then shows the new one as chosen.)
                match minutes.get() {
                    Some(current) => {
                        let every = every_control(plan, current, save);
                        view! {
                            (every)
                            p(class="hint mt-0") { (when.get_clone().unwrap_or_default()) }
                        }
                    }
                    None => view! {},
                }
            } else {
                view! {}
            })
            (if works.get() {
                view! {}
            } else {
                view! { p(class="hint mt-0") { (tr("This agent does not work here now: its wake-ups wait until it does.")) } }
            })
        }
    }
}

/// How often it wakes up: the intervals offered, then Other (the typed one, named when it is the interval).
fn every_control(plan: Signal<Option<AgentWakeUps>>, current: i64, save: impl Fn(AgentWakeUps) + Copy + 'static) -> View {
    let offered = CHOICES.contains(&current);
    // The typed interval: open when the interval is not one offered, or when "Other" is pressed.
    let typing = create_signal(!offered);
    let typed = create_signal(current.to_string());
    let set = move |minutes: i64| {
        if let Some(mut changed) = plan.get_clone_untracked().filter(|p| p.minutes != minutes) {
            changed.minutes = minutes;
            save(changed);
        }
    };
    let other_words = if offered { tr("Other").to_owned() } else { interval(current) };
    let mut options: Vec<(Option<i64>, String)> = CHOICES.iter().map(|&minutes| (Some(minutes), interval(minutes))).collect();
    options.push((None, other_words));
    let chosen = move || Some(if typing.get() { None } else { Some(current) });
    let pick = move |choice: Option<i64>| match choice {
        Some(minutes) => {
            typing.set(false);
            set(minutes);
        }
        None => typing.set(true),
    };
    // (Eight intervals: a menu on a phone.)
    let every =
        crate::ui::choice(options, chosen, pick, "glass-chip", tr("How often it wakes up"), tr("How often it wakes up"));
    let problem = create_selector(move || {
        typed.with(|t| match t.trim().parse::<i64>() {
            Ok(m) if (MIN_WAKE_MINUTES..=MAX_WAKE_MINUTES).contains(&m) => None,
            _ => Some(tr("From 5 minutes to a week (10,080 minutes).")),
        })
    });
    let set_typed = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        if let Ok(minutes) = typed.get_clone_untracked().trim().parse::<i64>()
            && problem.get_untracked().is_none()
        {
            set(minutes);
        }
    };
    view! {
        div(class="space-y-1/2") {
            (every)
            (if typing.get() {
                view! {
                    form(class="flex items-end gap-1", on:submit=set_typed) {
                        label(class="block w-40") {
                            span(class="label") { (tr("Every, in minutes")) }
                            input(class="field", r#type="number", inputmode="numeric", min=MIN_WAKE_MINUTES.to_string(), max=MAX_WAKE_MINUTES.to_string(), aria-invalid=move || problem.get().is_some().to_string(), bind:value=typed)
                        }
                        button(r#type="submit", class="btn btn-primary h-11", disabled=move || problem.get().is_some()) { (tr("Set")) }
                    }
                    (match problem.get() {
                        Some(problem) => view! { p(class="hint text-record", aria-live="polite") { (problem) } },
                        None => view! {},
                    })
                }
            } else {
                view! {}
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intervals_shortly() {
        assert_eq!(interval(45), "45 min");
        assert_eq!(interval(60), "1 h");
        assert_eq!(interval(90), "1 h 30 min");
        assert_eq!(interval(1440), "24 h");
    }

    #[test]
    fn when_it_wakes_up_in_words() {
        // (Only without times: saying a time needs the browser's clock.)
        let plan = AgentWakeUps { on: true, last: None, next: None, ..AgentWakeUps::default() };
        assert_eq!(when_words(&plan), "Not woken up yet.");
    }
}
