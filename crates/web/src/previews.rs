//! The Previews card of the settings: other versions of the interface, each built from a branch `design/<name>` of the
//! source Polybius updates from and served beside the official one (the server's `previews`). Anyone opens one on their
//! device (`/preview/<name>`), and goes back to the official version from here or from the pill at the top of every
//! preview; those who may update build a preview from its branch as it is now, and remove what was built.

use gloo_timers::future::TimeoutFuture;
use polybius_protocol::{PREVIEW_COOKIE, Preview, PreviewState, Previews};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{tr, trf},
    settings::card,
    store::Store,
    ui::icon,
};

/// How often the card asks while a preview is being built, in milliseconds.
const POLL: u32 = 3_000;

/// The preview this device shows, if it shows one (the cookie the server set when it was opened).
fn shown_here() -> Option<String> {
    let document = web_sys::window()?.document()?;
    let cookies = js_sys::Reflect::get(&document, &"cookie".into()).ok()?.as_string()?;
    preview_in(&cookies)
}

/// The preview a page's cookies name, if they name one.
fn preview_in(cookies: &str) -> Option<String> {
    cookies
        .split(';')
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, _)| *name == PREVIEW_COOKIE)
        .map(|(_, value)| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// A commit, short.
fn short(id: &str) -> String {
    id.chars().take(7).collect()
}

/// What a preview is now, in words: being built, failed, built (when, by whom, and whether its branch moved since), or
/// not built yet. (`when` says a moment in words.)
fn state_in_words(preview: &Preview, when: impl Fn(i64) -> String) -> String {
    match (&preview.state, &preview.built) {
        (PreviewState::Building, _) => tr("Building… This takes a few minutes.").to_owned(),
        (PreviewState::Failed { problem }, _) => trf("The last build failed: {problem}", &[("problem", problem)]),
        (PreviewState::Idle, Some(built)) => {
            let when = when(built.at);
            let said = trf(
                "Built {when} by @{who}, from {commit}.",
                &[("when", &when), ("who", &built.by), ("commit", &short(&built.commit))],
            );
            match &preview.tip {
                Some(tip) if *tip != built.commit => {
                    format!("{said} {}", tr("Its branch changed since: build it again to try what is new."))
                }
                None => format!("{said} {}", tr("Its branch is gone.")),
                _ => said,
            }
        }
        (PreviewState::Idle, None) => tr("Not built yet.").to_owned(),
    }
}

/// The Previews card (everyone).
pub fn previews_card(store: Store) -> View {
    let info = create_signal(None::<Previews>);
    let busy = create_signal(false);
    let polling = create_signal(false);
    let here = shown_here();
    let building = |p: &Previews| p.previews.iter().any(|p| p.state == PreviewState::Building);
    // Asks again every few seconds while a preview is being built.
    let follow = move || {
        if polling.get_untracked() {
            return;
        }
        polling.set(true);
        spawn_local(async move {
            loop {
                TimeoutFuture::new(POLL).await;
                if !info.is_alive() {
                    return;
                }
                match api::get::<Previews>("/api/previews").await {
                    Ok(previews) if info.is_alive() => {
                        let done = !building(&previews);
                        info.set(Some(previews));
                        if done {
                            break;
                        }
                    }
                    Ok(_) => return,
                    Err(e) => {
                        store.fail(e);
                        break;
                    }
                }
            }
            if info.is_alive() {
                polling.set(false);
            }
        });
    };
    let show = move |previews: Previews| {
        let follows = building(&previews);
        info.set(Some(previews));
        if follows {
            follow();
        }
    };
    spawn_local(async move {
        match api::get::<Previews>("/api/previews").await {
            Ok(previews) if info.is_alive() => show(previews),
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
    let act = move |name: String, remove: bool| {
        if remove {
            let confirmed = web_sys::window()
                .and_then(|w| {
                    w.confirm_with_message(&trf(
                        "Remove the preview {name}? Its branch stays, and it can be built again.",
                        &[("name", &name)],
                    ))
                    .ok()
                })
                .unwrap_or(false);
            if !confirmed {
                return;
            }
        }
        busy.set(true);
        spawn_local(async move {
            let path = format!("/api/previews/{name}");
            let answer = if remove { api::delete::<Previews>(&path).await } else { api::post::<Previews>(&path, &()).await };
            if !info.is_alive() {
                return;
            }
            busy.set(false);
            match answer {
                Ok(previews) => show(previews),
                Err(e) => store.fail(e),
            }
        });
    };
    let row = move |preview: Preview, may_build: bool, here: Option<String>| {
        let name = preview.name.clone();
        let said = state_in_words(&preview, crate::updates::moment);
        let is_here = here.as_deref() == Some(name.as_str());
        let open = if preview.built.is_some() && !is_here {
            let href = format!("/preview/{name}");
            view! { a(class="btn btn-glass btn-small", href=href) { (icon("eye", "h-4 w-4")) (tr("Open")) } }
        } else if is_here {
            view! { span(class="text-xs font-medium text-accent") { (tr("On this device")) } }
        } else {
            view! {}
        };
        let building = preview.state == PreviewState::Building;
        let manage = if may_build {
            let (to_build, to_remove) = (name.clone(), name.clone());
            let build_label = if preview.built.is_some() { tr("Build again") } else { tr("Build") };
            let remove = if preview.built.is_some() {
                view! {
                    button(r#type="button", class="btn btn-danger btn-small", disabled=move || busy.get() || building, on:click=move |_| act(to_remove.clone(), true)) {
                        (tr("Remove"))
                    }
                }
            } else {
                view! {}
            };
            let buildable = preview.tip.is_some();
            view! {
                button(r#type="button", class="btn btn-glass btn-small", disabled=move || busy.get() || building || !buildable, on:click=move |_| act(to_build.clone(), false)) {
                    (build_label)
                }
                (remove)
            }
        } else {
            view! {}
        };
        let branch = preview.branch.clone();
        view! {
            li(class="space-y-1/3 py-1") {
                // (Where the buttons leave the name too little room, a phone's, they go under it.)
                div(class="flex flex-wrap items-center justify-between gap-1") {
                    span(class="min-w-[10rem] flex-1 leading-tight") {
                        span(class="block truncate font-medium") { (name) }
                        span(class="block truncate font-mono text-xs text-faint") { (branch) }
                    }
                    div(class="flex flex-wrap items-center gap-1/2") { (open) (manage) }
                }
                p(class="text-xs text-muted") { (said) }
            }
        }
    };
    let back = here.clone().map(|name| {
        let said = trf("This device shows the preview {name}.", &[("name", &name)]);
        // (A preview that brings a guided tour of what it changes, public/tour/tour.js, offers it again here.)
        let tour = web_sys::window()
            .is_some_and(|w| js_sys::Reflect::has(&w, &"polybiusTour".into()).unwrap_or(false))
            .then(|| {
                let start = move |_| {
                    if let Some(window) = web_sys::window() {
                        let _ = window.dispatch_event(&web_sys::Event::new("polybius-tour-start").expect("an event"));
                    }
                };
                view! {
                    button(r#type="button", class="btn btn-glass btn-small", on:click=start) {
                        (icon("compass", "h-4 w-4")) (tr("Guided tour"))
                    }
                }
            })
            .unwrap_or_default();
        view! {
            div(class="flex flex-wrap items-center justify-between gap-1 rounded-xl bg-accent/10 p-1 text-sm") {
                span { (said) }
                div(class="flex flex-wrap items-center gap-1/2") {
                    (tour)
                    a(class="btn btn-glass btn-small", href="/preview") { (icon("alt-arrow-left", "h-4 w-4")) (tr("Back to the official version")) }
                }
            }
        }
    });
    let listing = move || match info.get_clone() {
        None => view! { p(class="hint mt-0") { (tr("Looking…")) } },
        Some(previews) => {
            let problem = previews.problem.clone().map(|problem| {
                let said = trf("The source's branches could not be read: {problem}", &[("problem", &problem)]);
                view! { p(class="hint mt-0") { (said) } }
            });
            let problem = problem.unwrap_or_default();
            if previews.previews.is_empty() {
                view! {
                    (problem)
                    p(class="text-sm text-muted") { (tr("No preview yet. Each branch design/<name> of Polybius's source becomes one: ask the agent for Polybius to make one.")) }
                }
            } else {
                let may_build = previews.may_build;
                let rows = previews.previews.into_iter().map(|p| row(p, may_build, here.clone())).collect::<Vec<_>>();
                view! {
                    (problem)
                    ul(class="divide-y divide-border") { (rows) }
                }
            }
        }
    };
    let back = back.unwrap_or_default();
    let content = view! {
        (back)
        div(class="space-y-1") { (listing) }
        p(class="hint") { (tr("Opening a preview changes this device only, until you leave it: the pill at its top brings you back. Your conversations are the real ones: what you send from a preview is sent.")) }
    };
    card(tr("Previews"), tr("Other versions of Polybius's interface, to try before one goes into Polybius."), content)
}

#[cfg(test)]
mod tests {
    use polybius_protocol::PreviewBuild;

    use super::*;

    #[test]
    fn the_cookie_says_which_preview_this_device_shows() {
        assert_eq!(preview_in(""), None);
        assert_eq!(preview_in("theme=dark; polybius-preview=sidebar").as_deref(), Some("sidebar"));
        assert_eq!(preview_in("polybius-preview="), None);
    }

    #[test]
    fn a_preview_says_whether_its_branch_moved() {
        let built = PreviewBuild { commit: "abcdef0123".into(), at: 0, by: "ada".into() };
        let mut preview = Preview {
            name: "sidebar".into(),
            branch: "design/sidebar".into(),
            built: None,
            tip: Some("abcdef0123".into()),
            state: PreviewState::Idle,
            link: None,
        };
        assert_eq!(state_in_words(&preview, |_| "today".to_owned()), "Not built yet.");
        preview.built = Some(built);
        assert!(state_in_words(&preview, |_| "today".to_owned()).starts_with("Built "));
        assert!(!state_in_words(&preview, |_| "today".to_owned()).contains("changed"));
        preview.tip = Some("1234567".into());
        assert!(state_in_words(&preview, |_| "today".to_owned()).ends_with("build it again to try what is new."));
        preview.state = PreviewState::Building;
        assert_eq!(state_in_words(&preview, |_| "today".to_owned()), "Building… This takes a few minutes.");
    }
}
