//! What the agents do in one's name (Settings, the card under one's profile): the commits they make for one (the name
//! and address on them, whether Polybius signs them with one's own key, whether the agents commit in one's name, and
//! the public key to add to GitHub as a signing key, copied and rotated), and whether they may write messages in one's
//! name when one asks. The server keeps the private half: it never leaves it.

use polybius_protocol::{CommitSettings, EditCommits};
use sycamore::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{tr, trf},
    settings::card,
    store::Store,
    ui::icon,
};

/// Where GitHub adds a key to one's account.
const GITHUB_NEW_KEY: &str = "https://github.com/settings/ssh/new";

/// A key, shortened for a list: its type and the first characters of its key.
fn short_key(key: &str) -> String {
    let mut parts = key.split_whitespace();
    let kind = parts.next().unwrap_or_default();
    let body: String = parts.next().unwrap_or_default().chars().take(16).collect();
    format!("{kind} {body}…")
}

/// The card: loaded when the settings open.
pub fn commits_card(store: Store) -> View {
    let settings = create_signal(None::<CommitSettings>);
    let name = create_signal(String::new());
    let email = create_signal(String::new());
    // What the two fields held when last saved.
    let saved = create_signal((String::new(), String::new()));
    let confirming = create_signal(false);
    let busy = create_signal(false);

    let take = move |got: CommitSettings| {
        if !settings.is_alive() {
            return;
        }
        name.set(got.name.clone());
        email.set(got.email.clone());
        saved.set((got.name.clone(), got.email.clone()));
        settings.set(Some(got));
    };
    // (What a switch or a new key brings leaves the fields as they are, what is being typed in them included.)
    let keep = move |got: CommitSettings| {
        if settings.is_alive() {
            settings.set(Some(got));
        }
    };
    spawn_local(async move {
        match api::get::<CommitSettings>("/api/me/commits").await {
            Ok(got) => take(got),
            Err(e) => store.fail(e),
        }
    });

    let changed = move || {
        let (n, e) = saved.get_clone();
        name.with(|x| x.trim() != n) || email.with(|x| x.trim() != e)
    };
    // What a field sends: the value given, or nothing (back to the suggested one) when it is the suggested one.
    let sent = |value: String, suggested: &str| if value.trim() == suggested { String::new() } else { value };
    let save = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        let Some(now) = settings.get_clone_untracked() else { return };
        let (old_name, old_email) = saved.get_clone_untracked();
        let (new_name, new_email) = (name.get_clone_untracked(), email.get_clone_untracked());
        let form = EditCommits {
            name: (new_name.trim() != old_name).then(|| sent(new_name, &now.suggested_name)),
            email: (new_email.trim() != old_email).then(|| sent(new_email, &now.suggested_email)),
            ..EditCommits::default()
        };
        spawn_local(async move {
            match api::patch::<CommitSettings>("/api/me/commits", &form).await {
                Ok(got) => {
                    take(got);
                    store.notice.set(Some(tr("How your commits are made is saved.").into()));
                }
                Err(e) => store.fail(e),
            }
        });
    };
    // A switch, saved at once (put back if the server refuses it).
    let switched = move |form: EditCommits| {
        spawn_local(async move {
            match api::patch::<CommitSettings>("/api/me/commits", &form).await {
                Ok(got) => keep(got),
                Err(e) => {
                    store.fail(e);
                    if let Ok(got) = api::get::<CommitSettings>("/api/me/commits").await {
                        keep(got);
                    }
                }
            }
        });
    };
    let set_sign = move |on: bool| {
        if settings.with_untracked(|s| s.as_ref().is_none_or(|s| s.sign == on)) {
            return;
        }
        settings.update(|s| {
            if let Some(s) = s {
                s.sign = on;
            }
        });
        switched(EditCommits { sign: Some(on), ..EditCommits::default() });
    };
    let set_agents = move |on: bool| {
        if settings.with_untracked(|s| s.as_ref().is_none_or(|s| s.agents_commit == on)) {
            return;
        }
        settings.update(|s| {
            if let Some(s) = s {
                s.agents_commit = on;
            }
        });
        switched(EditCommits { agents_commit: Some(on), ..EditCommits::default() });
    };
    let set_writes = move |on: bool| {
        if settings.with_untracked(|s| s.as_ref().is_none_or(|s| s.agents_write == on)) {
            return;
        }
        settings.update(|s| {
            if let Some(s) = s {
                s.agents_write = on;
            }
        });
        switched(EditCommits { agents_write: Some(on), ..EditCommits::default() });
    };
    let rotate = move |_| {
        busy.set(true);
        spawn_local(async move {
            let result = api::post::<CommitSettings>("/api/me/commits/key", &()).await;
            if busy.is_alive() {
                busy.set(false);
                confirming.set(false);
            }
            match result {
                Ok(got) => {
                    keep(got);
                    store.notice.set(Some(tr("You have a new signing key: add it to GitHub.").into()));
                }
                Err(e) => store.fail(e),
            }
        });
    };
    let copy_key = move |_| {
        if let Some(key) = settings.with_untracked(|s| s.as_ref().and_then(|s| s.public_key.clone())) {
            crate::code::copy(store, key, tr("Your public key is copied."));
        }
    };

    // The key, its how-to and its actions; copied out of the settings before the view is built.
    let key_part = move || {
        let (key, problem, retired) = settings.with(|s| match s {
            Some(s) if s.sign => (s.public_key.clone(), s.key_problem.clone(), s.retired_keys.clone()),
            _ => (None, None, Vec::new()),
        });
        let problem = match problem {
            Some(_) => {
                view! { p(class="hint text-record") { (tr("The server could not make your signing key: nothing is signed until it can.")) } }
            }
            None => view! {},
        };
        let key = match key {
            Some(key) => view! {
                div(class="space-y-1/2") {
                    span(class="label") { (tr("Your public signing key")) }
                    // The key in its field, Copy inside it as on a code block; a new key to its left, GitHub to its right.
                    div(class="flex items-center gap-1") {
                        button(
                            r#type="button",
                            class="btn btn-glass btn-icon shrink-0",
                            aria-label=tr("Make a new key"),
                            title=tr("Make a new key"),
                            aria-pressed=move || confirming.get().to_string(),
                            on:click=move |_| confirming.set(!confirming.get_untracked()),
                        ) {
                            (icon("refresh", "h-[18px] w-[18px]"))
                        }
                        div(class="key-field") {
                            input(
                                class="field font-mono text-xs",
                                readonly=true,
                                aria-label=tr("Your public signing key"),
                                value=key,
                                on:focus=|e: web_sys::FocusEvent| {
                                    if let Some(input) = e.target().and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok()) {
                                        input.select();
                                    }
                                },
                            )
                            button(r#type="button", class="code-action", aria-label=tr("Copy"), title=tr("Copy"), on:click=copy_key) {
                                (icon("copy", ""))
                            }
                        }
                        a(class="btn btn-glass shrink-0", href=GITHUB_NEW_KEY, target="_blank", rel="noopener noreferrer") {
                            (icon("square-arrow-right-up", "h-[18px] w-[18px]")) (tr("Open GitHub"))
                        }
                    }
                    p(class="hint") {
                        (tr("Add it to your GitHub account: Settings, SSH and GPG keys, New SSH key, with Signing key as its type."))
                    }
                    (if confirming.get() {
                        view! {
                            div(class="flex flex-wrap gap-1") {
                                button(r#type="button", class="btn btn-danger", disabled=move || busy.get(), on:click=rotate) {
                                    (if busy.get() { tr("Making it…") } else { tr("Make a new key") })
                                }
                                button(r#type="button", class="btn", on:click=move |_| confirming.set(false)) { (tr("Cancel")) }
                            }
                        }
                    } else {
                        view! {}
                    })
                    (if confirming.get() {
                        view! { p(class="hint") { (tr("This key stops signing for good, and GitHub needs the new one. What it signed stays verified.")) } }
                    } else {
                        view! {}
                    })
                }
            },
            None => view! {},
        };
        let retired = if retired.is_empty() {
            view! {}
        } else {
            let rows: Vec<View> = retired
                .into_iter()
                .map(|old| {
                    let when = trf("Retired: {day}", &[("day", &crate::time::day(old.retired_at))]);
                    let short = short_key(&old.key);
                    view! {
                        li(class="flex flex-wrap items-baseline justify-between gap-1/2") {
                            span(class="font-mono text-xs text-muted") { (short) }
                            span(class="text-xs text-faint") { (when) }
                        }
                    }
                })
                .collect();
            view! {
                div(class="space-y-1/3") {
                    span(class="label") { (tr("Keys used before")) }
                    ul(class="space-y-1/3") { (rows) }
                }
            }
        };
        view! { (problem) (key) (retired) }
    };

    // (The form is built once the settings came, from what does not change as one switches: what typed stays.)
    let suggested =
        create_selector(move || settings.with(|s| s.as_ref().map(|s| (s.suggested_name.clone(), s.suggested_email.clone()))));
    let content = view! {
        (move || match suggested.get_clone() {
            None => view! { p(class="text-sm text-muted") { (tr("Loading…")) } },
            Some((name_hint, email_hint)) => {
                view! {
                    form(class="space-y-2", on:submit=save) {
                        label(class="block") {
                            span(class="label") { (tr("Name on commits")) }
                            input(class="field", autocomplete="name", maxlength="64", placeholder=name_hint, bind:value=name)
                        }
                        label(class="block") {
                            span(class="label") { (tr("Address on commits")) }
                            input(class="field", r#type="email", autocomplete="email", autocapitalize="off", maxlength="254", placeholder=email_hint, bind:value=email)
                            p(class="hint") {
                                (tr("GitHub shows a signed commit as Verified only if this address is one of your GitHub account's. Empty, it goes back to the one suggested."))
                            }
                        }
                        (if changed() {
                            view! {
                                div(class="flex justify-end") {
                                    button(r#type="submit", class="btn btn-primary") { (tr("Save")) }
                                }
                            }
                        } else {
                            view! {}
                        })
                    }
                }
            }
        })
        div(class="space-y-1/2") {
            div(class="flex flex-wrap items-center justify-between gap-1") {
                span(class="label mb-0") { (tr("Sign my commits")) }
                (crate::ui::switch(move || settings.with(|s| s.as_ref().is_some_and(|s| s.sign)), set_sign, tr("Sign my commits")))
            }
            p(class="hint") {
                (tr("Polybius signs the commits the agents make for you with a key of your own, as committed by you, so GitHub shows them as Verified."))
            }
        }
        div(class="space-y-1/2") {
            div(class="flex flex-wrap items-center justify-between gap-1") {
                span(class="label mb-0") { (tr("Let agents commit for me")) }
                (crate::ui::switch(move || settings.with(|s| s.as_ref().is_some_and(|s| s.agents_commit)), set_agents, tr("Let agents commit for me")))
            }
            p(class="hint") {
                (tr("Off, an agent commits in its own name for you, signed with its own key, and says you asked."))
            }
        }
        div(class="space-y-1/2") {
            div(class="flex flex-wrap items-center justify-between gap-1") {
                span(class="label mb-0") { (tr("Let agents write messages for me")) }
                (crate::ui::switch(move || settings.with(|s| s.as_ref().is_some_and(|s| s.agents_write)), set_writes, tr("Let agents write messages for me")))
            }
            p(class="hint") {
                (tr("When you ask an agent to write to someone for you, in a channel or a direct conversation, the message goes in your name, marked as written by that agent. Off, an agent writes only as itself."))
            }
        }
        (key_part)
    };
    card(tr("In your name"), tr("What the agents do in your name: the commits they make for you, and the messages they write for you."), content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_shortened_for_the_list() {
        assert_eq!(short_key("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIabc polybius signing ada"), "ssh-ed25519 AAAAC3NzaC1lZDI1…");
        assert_eq!(short_key(""), " …");
    }
}
