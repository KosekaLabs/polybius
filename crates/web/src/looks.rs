//! An agent's scheduled looks, in its row of the Agents card (the admin only): whether it looks in on channels on its
//! own, and how often at each. Each change is saved at once, and the server applies it at once.

use polybius_protocol::{AgentLooks, ChannelKind, Id, MAX_LOOK_MINUTES, MIN_LOOK_MINUTES, ScheduledLook};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    store::Store,
    time,
    ui::{channel_face, icon},
};

/// The intervals offered, in minutes, with their words. Any other number of minutes is typed.
const CHOICES: [(i64, &str); 7] =
    [(15, "15 min"), (30, "30 min"), (60, "1 h"), (120, "2 h"), (360, "6 h"), (720, "12 h"), (1440, "24 h")];
/// The interval a channel just added starts at.
const FIRST_INTERVAL: i64 = 60;

/// An interval, shortly: `45 min`, `1 h`, `1 h 30 min`.
pub fn interval(minutes: i64) -> String {
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

/// When a look last started, in words.
fn last_words(last: Option<i64>) -> String {
    match last {
        None => "No look yet".to_owned(),
        Some(at) => match time::day(at).as_str() {
            "Today" => format!("Last look at {}", time::clock(at)),
            "Yesterday" => format!("Last look yesterday at {}", time::clock(at)),
            day => format!("Last look on {day} at {}", time::clock(at)),
        },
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
    let switch = view! {
        div(class="segmented glass-chip shrink-0", role="group", aria-label="Looks in on its own") {
            button(r#type="button", class="segment", aria-pressed=move || on.get().to_string(), on:click=move |_| set_on(true)) { "On" }
            button(r#type="button", class="segment", aria-pressed=move || (!on.get()).to_string(), on:click=move |_| set_on(false)) { "Off" }
        }
    };
    let looks = create_selector(move || plan.with(|p| p.as_ref().map(|p| p.looks.clone()).unwrap_or_default()));
    let rows = move || {
        let list = looks.get_clone();
        if list.is_empty() {
            return view! { p(class="hint mt-0") { "It looks in on no channel yet." } };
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
                let label = format!("Look in on {name} too");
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
                span(class="label") { "Add a channel" }
                ul(class="flex flex-wrap gap-1/2") { (chips) }
            }
        }
    };
    let works = create_selector(move || plan.with(|p| p.as_ref().is_none_or(|p| p.works)));
    view! {
        div(class="space-y-1") {
            div(class="flex flex-wrap items-center justify-between gap-x-1 gap-y-1/2 text-sm") {
                span(class="min-w-0 flex-1") {
                    span(class="block") { "Looks in on its own" }
                    span(class="block text-xs text-faint") {
                        "In a thread of its own in each channel, with your rights. It posts only when something needs a person."
                    }
                }
                (switch)
            }
            (if plan.with(Option::is_none) {
                view! { p(class="hint mt-0") { "Loading…" } }
            } else if on.get() {
                view! { (rows()) (adding()) }
            } else {
                view! {}
            })
            (if works.get() {
                view! {}
            } else {
                view! { p(class="hint mt-0") { "This agent does not work here now: its looks wait until it does." } }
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
    let name = channel.as_ref().map_or_else(|| "A channel".to_owned(), |c| c.shown_name().to_owned());
    let face = channel_face(
        channel_id,
        channel.as_ref().and_then(|c| c.picture),
        channel.as_ref().and_then(|c| c.icon.clone()),
        "h-6 w-6",
        "h-3.5 w-3.5",
    );
    let current = look.minutes;
    let offered = CHOICES.iter().any(|(m, _)| *m == current);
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
    let choices = CHOICES
        .iter()
        .map(|&(minutes, words)| {
            view! {
                button(r#type="button", class="segment glass-chip", aria-pressed=move || (minutes == current && !typing.get()).to_string(), on:click=move |_| { typing.set(false); set(minutes) }) { (words) }
            }
        })
        .collect::<Vec<_>>();
    let other_words = if offered { "Other".to_owned() } else { interval(current) };
    let problem = create_selector(move || {
        typed.with(|t| match t.trim().parse::<i64>() {
            Ok(m) if (MIN_LOOK_MINUTES..=MAX_LOOK_MINUTES).contains(&m) => None,
            _ => Some("From 5 minutes to a week (10,080 minutes)."),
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
    let remove_label = format!("Stop looking in on {name}");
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
            div(class="flex flex-wrap gap-1/3", role="group", aria-label="Every") {
                (choices)
                button(r#type="button", class="segment glass-chip", aria-pressed=move || typing.get().to_string(), on:click=move |_| typing.set(true)) { (other_words.clone()) }
            }
            (if typing.get() {
                view! {
                    form(class="flex items-end gap-1", on:submit=set_typed) {
                        label(class="block w-40") {
                            span(class="label") { "Every, in minutes" }
                            input(class="field", r#type="number", inputmode="numeric", min=MIN_LOOK_MINUTES.to_string(), max=MAX_LOOK_MINUTES.to_string(), aria-invalid=move || problem.get().is_some().to_string(), bind:value=typed)
                        }
                        button(r#type="submit", class="btn btn-primary h-11", disabled=move || problem.get().is_some()) { "Set" }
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
