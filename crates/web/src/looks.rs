//! An agent's scheduled looks, in its row of the Agents card (the admin only): whether it looks in on channels on its
//! own, and how often at each. Each change is saved at once, and the server applies it at once.

use polybius_protocol::{AgentLooks, ChannelKind, Id, MAX_LOOK_MINUTES, MIN_LOOK_MINUTES, ScheduledLook};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{tr, trf},
    store::Store,
    time,
    ui::{channel_face, icon},
};

/// The intervals offered, in minutes (said by `interval`). Any other number of minutes is typed.
const CHOICES: [i64; 7] = [15, 30, 60, 120, 360, 720, 1440];
/// The interval a channel just added starts at.
const FIRST_INTERVAL: i64 = polybius_protocol::DEFAULT_LOOK_MINUTES;

/// An interval, shortly: `45 min`, `1 h`, `1 h 30 min`.
pub fn interval(minutes: i64) -> String {
    match (minutes / 60, minutes % 60) {
        (0, m) => trf("{minutes} min", &[("minutes", &m)]),
        (h, 0) => trf("{hours} h", &[("hours", &h)]),
        (h, m) => trf("{hours} h {minutes} min", &[("hours", &h), ("minutes", &m)]),
    }
}

/// When a look last started, in words.
fn last_words(last: Option<i64>) -> String {
    match last {
        None => tr("No look yet").to_owned(),
        Some(at) => {
            let clock = time::clock(at);
            match time::day_of(at) {
                time::Day::Today => trf("Last look at {time}", &[("time", &clock)]),
                time::Day::Yesterday => trf("Last look yesterday at {time}", &[("time", &clock)]),
                time::Day::On(day) => trf("Last look on {day} at {time}", &[("day", &day), ("time", &clock)]),
            }
        }
    }
}

/// The agent `agent`'s scheduled looks: its switch, each channel with its interval, and the channels to add.
pub fn section(store: Store, agent: Id) -> View {
    let plan = create_signal(None::<AgentLooks>);
    let path = move || format!("/api/agents/{agent}/looks");
    {
        spawn_local(async move {
            match api::get::<AgentLooks>(&path()).await {
                Ok(got) if plan.is_alive() => plan.set(Some(got)),
                Ok(_) => {}
                Err(e) => store.fail(e),
            }
        });
    }
    // Saves the looks as changed, shown at once; the server's answer (or, if it refuses, what it keeps) follows.
    let save = move |changed: AgentLooks| {
        let before = plan.get_clone_untracked();
        plan.set(Some(changed.clone()));
        spawn_local(async move {
            match api::put::<AgentLooks>(&path(), &changed).await {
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
    let switch = crate::ui::switch(move || on.get(), set_on, tr("Looks in on its own"));
    let looks = create_selector(move || plan.with(|p| p.as_ref().map(|p| p.looks.clone()).unwrap_or_default()));
    let rows = move || {
        let list = looks.get_clone();
        if list.is_empty() {
            return view! { p(class="hint mt-0") { (tr("It looks in on no channel yet.")) } };
        }
        let rows = list.into_iter().map(|look| look_row(store, plan, look, save)).collect::<Vec<_>>();
        view! { ul(class="space-y-1") { (rows) } }
    };
    // The channels it does not look in on yet, a tap away (never a direct conversation, nor an archived channel).
    let addable = create_selector(move || {
        let taken: Vec<Id> = looks.with(|l| l.iter().map(|l| l.channel_id).collect());
        store.channels.with(|all| {
            all.iter()
                .filter(|c| c.kind == ChannelKind::Channel && c.archived_at.is_none() && !taken.contains(&c.id))
                .map(|c| (c.id, c.shown_name().to_owned(), c.picture, c.icon.clone()))
                .collect::<Vec<_>>()
        })
    });
    let add = move |channel_id: Id| {
        if let Some(mut changed) = plan.get_clone_untracked() {
            changed.looks.push(ScheduledLook { channel_id, minutes: FIRST_INTERVAL, last: None });
            save(changed);
        }
    };
    let adding = move || {
        let list = addable.get_clone();
        if list.is_empty() {
            return view! {};
        }
        let chips = list
            .into_iter()
            .map(|(id, name, picture, icon_name)| {
                let label = trf("Look in on {name} too", &[("name", &name)]);
                let face = channel_face(id, picture, icon_name, "h-3.5 w-3.5", "h-2.5 w-2.5");
                view! {
                    li {
                        button(r#type="button", class="glass-chip inline-flex max-w-full items-center gap-1/3 rounded-full py-1/5 pl-1/2 pr-1 text-xs", aria-label=label, on:click=move |_| add(id)) {
                            (icon("add-circle", "h-3.5 w-3.5 shrink-0 opacity-70"))
                            (face)
                            span(class="truncate") { (name) }
                        }
                    }
                }
            })
            .collect::<Vec<_>>();
        view! {
            div {
                span(class="label") { (tr("Add a channel")) }
                ul(class="flex flex-wrap gap-1/2") { (chips) }
            }
        }
    };
    let works = create_selector(move || plan.with(|p| p.as_ref().is_none_or(|p| p.works)));
    view! {
        div(class="space-y-1") {
            div(class="setting-row text-sm") {
                span {
                    span(class="block") { (tr("Looks in on its own")) }
                    span(class="block text-xs text-faint") {
                        (tr("In a thread of its own in each channel, with your rights. It posts only when something needs a person."))
                    }
                }
                (switch)
            }
            (if plan.with(Option::is_none) {
                view! { p(class="hint mt-0") { (tr("Loading…")) } }
            } else if on.get() {
                view! { (rows()) (adding()) }
            } else {
                view! {}
            })
            (if works.get() {
                view! {}
            } else {
                view! { p(class="hint mt-0") { (tr("This agent does not work here now: its looks wait until it does.")) } }
            })
        }
    }
}

/// A channel the agent looks in on: its name, its last look, its interval (one offered, or typed), and a way to stop.
fn look_row(
    store: Store,
    plan: Signal<Option<AgentLooks>>,
    look: ScheduledLook,
    save: impl Fn(AgentLooks) + Copy + 'static,
) -> View {
    let channel_id = look.channel_id;
    let channel = store.channel(channel_id);
    let name = channel.as_ref().map_or_else(|| tr("A channel").to_owned(), |c| c.shown_name().to_owned());
    let face = channel_face(
        channel_id,
        channel.as_ref().and_then(|c| c.picture),
        channel.as_ref().and_then(|c| c.icon.clone()),
        "h-6 w-6",
        "h-3.5 w-3.5",
    );
    let current = look.minutes;
    let offered = CHOICES.contains(&current);
    // The typed interval: open when the interval is not one offered, or when "Other" is pressed.
    let typing = create_signal(!offered);
    let typed = create_signal(current.to_string());
    let set = move |minutes: i64| {
        let Some(mut changed) = plan.get_clone_untracked() else { return };
        let Some(look) = changed.looks.iter_mut().find(|l| l.channel_id == channel_id && l.minutes != minutes) else {
            return;
        };
        look.minutes = minutes;
        save(changed);
    };
    let remove = move |_| {
        if let Some(mut changed) = plan.get_clone_untracked() {
            changed.looks.retain(|l| l.channel_id != channel_id);
            save(changed);
        }
    };
    // One control: the intervals offered, then Other (the typed one, named when it is the interval).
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
    let every = crate::ui::choice(
        options,
        chosen,
        pick,
        "glass-chip",
        trf("How often it looks in on {name}", &[("name", &name)]),
        tr("How often it looks in"),
    );
    let problem = create_selector(move || {
        typed.with(|t| match t.trim().parse::<i64>() {
            Ok(m) if (MIN_LOOK_MINUTES..=MAX_LOOK_MINUTES).contains(&m) => None,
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
    let remove_label = trf("Stop looking in on {name}", &[("name", &name)]);
    let remove_title = remove_label.clone();
    view! {
        li(class="space-y-1/2") {
            div(class="flex items-center gap-1/2 text-sm") {
                (face)
                span(class="min-w-0 flex-1 leading-tight") {
                    span(class="block truncate font-medium") { (name) }
                    span(class="block truncate text-xs text-faint") { (last_words(look.last)) }
                }
                button(r#type="button", class="btn btn-icon btn-danger h-6 w-6", title=remove_title, aria-label=remove_label, on:click=remove) {
                    (icon("close-circle", "h-4 w-4"))
                }
            }
            (every)
            (if typing.get() {
                view! {
                    form(class="flex items-end gap-1", on:submit=set_typed) {
                        label(class="block w-40") {
                            span(class="label") { (tr("Every, in minutes")) }
                            input(class="field", r#type="number", inputmode="numeric", min=MIN_LOOK_MINUTES.to_string(), max=MAX_LOOK_MINUTES.to_string(), aria-invalid=move || problem.get().is_some().to_string(), bind:value=typed)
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
}
