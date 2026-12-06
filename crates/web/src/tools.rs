//! The Tools card of the server's settings (the admins only): the tools that come with Polybius, which its agents'
//! containers are given (Node and npm, Wrangler, uv and Python, Rust and trunk; Playwright and Claude Code always,
//! Polybius needing them; Codex and Antigravity once an agent works through one; ffmpeg and Tailscale from the system's packages), each with its version in use and a switch
//! (those always there say so instead), a key for those that take one (sealed on the server, only its hint ever shown
//! again, and used only outside the containers), when their versions were last checked, and an update now.

use polybius_protocol::{EditTool, ToolState, Tools};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{tr, trf},
    settings::card,
    store::Store,
    ui::icon,
};

/// What a tool's key is, in words, for those that take one.
fn key_words(name: &str) -> &'static str {
    match name {
        "node" => tr("A private npm registry's token"),
        "wrangler" => tr("A Cloudflare API token"),
        "python" => tr("A private Python package index's token"),
        "tailscale" => tr("A Tailscale OAuth client's secret"),
        _ => tr("A key"),
    }
}

/// A tool's title, in the person's language where it has words of its own.
fn title(tool: &ToolState) -> String {
    match tool.name.as_str() {
        "node" => tr("Node and npm").to_owned(),
        _ => tool.title.clone(),
    }
}

/// Where a tool stands, in words.
fn standing(tool: &ToolState) -> String {
    match (tool.system, tool.installed, &tool.version) {
        (true, true, _) => tr("From the system's packages").to_owned(),
        (true, false, _) => tr("Not on the system: sudo polybius install adds it").to_owned(),
        (false, _, Some(version)) => trf("Version {version}", &[("version", version)]),
        (false, _, None) => tr("Not installed yet").to_owned(),
    }
}

/// One tool's row: its title and where it stands, its switch (or that it is always on), and its key's field.
fn row(store: Store, info: Signal<Option<Tools>>, tool: ToolState) -> View {
    let name = tool.name.clone();
    let save = move |form: EditTool| {
        spawn_local(async move {
            match api::put::<Tools>("/api/tools", &form).await {
                Ok(tools) if info.is_alive() => info.set(Some(tools)),
                Ok(_) => {}
                Err(e) => store.fail(e),
            }
        });
    };
    let switch = if tool.always {
        view! { span(class="text-xs text-faint") { (tr("Included")) } }
    } else {
        let (name, on) = (name.clone(), tool.on);
        let shown = create_signal(on);
        let set = move |on: bool| {
            shown.set(on);
            save(EditTool { name: name.clone(), on: Some(on), key: None });
        };
        let label = trf("Give the agents {tool}", &[("tool", &title(&tool))]);
        crate::ui::switch(move || shown.get(), set, label)
    };
    let key = if tool.takes_key {
        let typed = create_signal(String::new());
        let name = name.clone();
        let hint = tool.key_hint.clone();
        let submit = move |e: web_sys::SubmitEvent| {
            e.prevent_default();
            let key = typed.get_clone();
            typed.set(String::new());
            save(EditTool { name: name.clone(), on: None, key: Some(key) });
        };
        let placeholder = match &hint {
            Some(hint) => trf("Set ({hint}): type a new one to replace it", &[("hint", hint)]),
            None => key_words(&tool.name).to_owned(),
        };
        view! {
            form(class="flex items-end gap-1", on:submit=submit) {
                label(class="block min-w-0 flex-1") {
                    span(class="label") { (tr("Key")) }
                    input(class="field", r#type="password", autocomplete="off", placeholder=placeholder, bind:value=typed)
                }
                button(r#type="submit", class="btn btn-glass h-11", disabled=move || typed.with(|t| t.trim().is_empty())) {
                    (tr("Save"))
                }
            }
        }
    } else {
        view! {}
    };
    let versions = if tool.versions.len() > 1 {
        let others = tool.versions.iter().filter(|v| Some(*v) != tool.version.as_ref()).cloned().collect::<Vec<_>>();
        let others = others.join(", ");
        view! { p(class="text-xs text-faint") { (trf("Also kept: {versions}", &[("versions", &others)])) } }
    } else {
        view! {}
    };
    let shown_title = title(&tool);
    let said = standing(&tool);
    view! {
        li(class="space-y-1/2 py-1", data-tool=name) {
            div(class="flex items-center justify-between gap-1") {
                div(class="min-w-0") {
                    p(class="text-sm font-medium") { (shown_title) }
                    p(class="text-xs text-muted") { (said) }
                    (versions)
                }
                (switch)
            }
            (key)
        }
    }
}

/// The Tools card.
pub fn tools_card(store: Store) -> View {
    let info = create_signal(None::<Tools>);
    let load = move || {
        spawn_local(async move {
            match api::get::<Tools>("/api/tools").await {
                Ok(tools) if info.is_alive() => info.set(Some(tools)),
                Ok(_) => {}
                Err(e) => store.fail(e),
            }
        });
    };
    load();
    // (While the tools update, the card asks again now and then, until they are done.)
    let follow = move || {
        spawn_local(async move {
            loop {
                gloo_timers::future::TimeoutFuture::new(3_000).await;
                if !info.is_alive() {
                    return;
                }
                match api::get::<Tools>("/api/tools").await {
                    Ok(tools) => {
                        let done = !tools.updating;
                        info.set(Some(tools));
                        if done {
                            return;
                        }
                    }
                    Err(_) => return,
                }
            }
        });
    };
    let update_now = move |_| {
        spawn_local(async move {
            match api::post::<Tools>("/api/tools/update", &()).await {
                Ok(tools) if info.is_alive() => {
                    info.set(Some(tools));
                    follow();
                }
                Ok(_) => {}
                Err(e) => store.fail(e),
            }
        });
    };
    let listing = move || match info.get_clone() {
        None => view! { p(class="hint") { (tr("Looking…")) } },
        Some(tools) => {
            let problem = tools
                .problem
                .clone()
                .map(|p| view! { p(class="merge-note conflict") { (icon("danger-triangle", "h-4 w-4 shrink-0")) (p) } })
                .unwrap_or_default();
            let checked = match tools.checked_at {
                Some(at) => trf("Last checked {moment}.", &[("moment", &crate::updates::moment(at))]),
                None => tr("Not checked since Polybius started.").to_owned(),
            };
            let rows = tools.tools.into_iter().map(|tool| row(store, info, tool)).collect::<Vec<_>>();
            view! {
                (problem)
                ul(class="divide-y divide-border") { (rows) }
                p(class="text-sm text-muted") { (checked) }
            }
        }
    };
    let updating = create_selector(move || info.with(|i| i.as_ref().is_some_and(|i| i.updating)));
    let content = view! {
        p(class="hint") { (tr("What the agents build and run with, installed by Polybius from each tool's own source and checked before use, and kept current: each day, and after each update of Polybius. Turned off, a tool is no longer given to the agents' containers started from then on. A key is used only by Polybius, outside the containers: the agents never see it.")) }
        div(class="space-y-1") {
            (listing)
            button(r#type="button", class="btn btn-glass", disabled=move || updating.get(), on:click=update_now) {
                (icon("refresh", "h-[18px] w-[18px]"))
                (move || if updating.get() { tr("Updating…") } else { tr("Update now") })
            }
        }
    };
    card(tr("Tools"), "", content)
}
