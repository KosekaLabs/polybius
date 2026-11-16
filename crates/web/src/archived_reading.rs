//! Which archived channels an agent may read, in its row of the Agents card (the admin only): none (the default), all
//! of them, or only those picked. It reads them only (their repositories, read only, and their messages), never
//! changes them. Each change is saved at once, and applies from the agent's next piece of work.

use polybius_protocol::{ArchivedAccess, ArchivedChannel, ArchivedReading, Id};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{tr, trf},
    store::Store,
    ui::{Segment, channel_face, icon, segmented},
};

/// The agent `agent`'s reading of the archived channels: none, all or only some, and the channels to pick.
pub fn section(store: Store, agent: Id) -> View {
    let access = create_signal(None::<ArchivedAccess>);
    let archived = create_signal(None::<Vec<ArchivedChannel>>);
    let path = move || format!("/api/agents/{agent}/archived");
    spawn_local(async move {
        match api::get::<ArchivedAccess>(&path()).await {
            Ok(got) if access.is_alive() => access.set(Some(got)),
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
    spawn_local(async move {
        match api::get::<Vec<ArchivedChannel>>("/api/channels/archived").await {
            Ok(got) if archived.is_alive() => archived.set(Some(got)),
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
    // Saved as changed, shown at once; the server's answer (or, if it refuses, what it keeps) follows.
    let save = move |changed: ArchivedAccess| {
        let before = access.get_clone_untracked();
        access.set(Some(changed.clone()));
        spawn_local(async move {
            match api::put::<ArchivedAccess>(&path(), &changed).await {
                Ok(saved) if access.is_alive() => access.set(Some(saved)),
                Ok(_) => {}
                Err(e) => {
                    store.fail(e);
                    if access.is_alive() {
                        access.set(before);
                    }
                }
            }
        });
    };
    let reads = create_selector(move || access.with(|a| a.as_ref().map(|a| a.reads)));
    let pick = move |chosen: ArchivedReading| {
        if let Some(mut changed) = access.get_clone_untracked().filter(|a| a.reads != chosen) {
            changed.reads = chosen;
            save(changed);
        }
    };
    let segments = vec![
        Segment::new(ArchivedReading::None, tr("None")),
        Segment::new(ArchivedReading::All, tr("All")),
        Segment::new(ArchivedReading::Only, tr("Only these")),
    ];
    let choice = segmented(segments, move || reads.get(), pick, "glass-chip", tr("Archived channels it reads"));
    let toggle = move |channel: Id| {
        if let Some(mut changed) = access.get_clone_untracked() {
            if changed.channels.contains(&channel) {
                changed.channels.retain(|c| *c != channel);
            } else {
                changed.channels.push(channel);
            }
            save(changed);
        }
    };
    // The archived channels to pick from, when only some are read.
    let picking = move || {
        if reads.get() != Some(ArchivedReading::Only) {
            return view! {};
        }
        let Some(list) = archived.get_clone() else { return view! { p(class="hint mt-0") { (tr("Loading…")) } } };
        if list.is_empty() {
            return view! { p(class="hint mt-0") { (tr("No channel is archived.")) } };
        }
        let rows = list
            .into_iter()
            .map(|entry| {
                let channel = entry.channel;
                let id = channel.id;
                let name = channel.shown_name().to_owned();
                let chosen = create_selector(move || access.with(|a| a.as_ref().is_some_and(|a| a.channels.contains(&id))));
                let face = channel_face(id, channel.picture, channel.icon.clone(), "h-4 w-4", "h-3 w-3");
                let label = trf("Reads {name}", &[("name", &name)]);
                view! {
                    li {
                        button(
                            r#type="button",
                            class=move || if chosen.get() { "menu-item bg-[var(--hover)]" } else { "menu-item" },
                            aria-pressed=move || chosen.get().to_string(),
                            aria-label=label,
                            on:click=move |_| toggle(id),
                        ) {
                            span(class="channel-badge h-8 w-8") { (face) }
                            span(class="min-w-0 flex-1 truncate font-medium") { (name) }
                            span(class=move || if chosen.get() { "text-accent" } else { "text-transparent" }) { (icon("check-circle", "h-5 w-5")) }
                        }
                    }
                }
            })
            .collect::<Vec<_>>();
        view! { ul(class="space-y-1/5") { (rows) } }
    };
    view! {
        div(class="space-y-1") {
            div(class="setting-row text-sm") {
                span {
                    span(class="block") { (tr("Archived channels it reads")) }
                    span(class="block text-xs text-faint") {
                        (tr("Their repositories, read only, and their messages: never a copy, never a change. When it reads only the channels of the person asking, only your requests get them."))
                    }
                }
                (choice)
            }
            (picking)
        }
    }
}
