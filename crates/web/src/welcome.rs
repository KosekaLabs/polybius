//! The screen before signing in: sign in, or create an account with an invite (a link `/?invite=...` opens the
//! sign-up form).

use polybius_protocol::{SignIn, SignUp, User};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{api, i18n::tr, store::Store};

/// The invite in the address (`?invite=...`), if any.
fn invite_in_url() -> Option<String> {
    let search = web_sys::window()?.location().search().ok()?;
    web_sys::UrlSearchParams::new_with_str(&search).ok()?.get("invite").filter(|i| !i.is_empty())
}

/// Takes the invite out of the address once it is used, so a reload doesn't show the form again.
fn forget_invite() {
    if let Some(history) = web_sys::window().and_then(|w| w.history().ok()) {
        let _ = history.replace_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some("/"));
    }
}

fn field(label: &'static str, kind: &'static str, value: Signal<String>, autocomplete: &'static str) -> View {
    view! {
        label(class="block") {
            span(class="label") { (label) }
            input(class="field", r#type=kind, autocomplete=autocomplete, autocapitalize="off", bind:value=value)
        }
    }
}

#[component]
pub fn Welcome() -> View {
    let store = use_context::<Store>();
    let invite = invite_in_url();
    let signing_up = create_signal(invite.is_some());
    let username = create_signal(String::new());
    let display_name = create_signal(String::new());
    let password = create_signal(String::new());
    let busy = create_signal(false);
    let problem = create_signal(None::<String>);

    let submit = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        if busy.get() {
            return;
        }
        busy.set(true);
        problem.set(None);
        let invite = invite.clone();
        spawn_local(async move {
            let result = match (signing_up.get(), invite) {
                (true, Some(invite)) => {
                    let form = SignUp {
                        invite,
                        username: username.get_clone(),
                        display_name: display_name.get_clone(),
                        password: password.get_clone(),
                        commit_name: String::new(),
                        commit_email: String::new(),
                        sign_commits: true,
                        agents_commit: true,
                        language: String::new(),
                    };
                    api::post::<User>("/api/users", &form).await
                }
                _ => {
                    let form = SignIn { username: username.get_clone(), password: password.get_clone() };
                    api::post::<User>("/api/session", &form).await.map_err(|e| {
                        if e.status == 401 {
                            api::ApiError { status: 401, message: tr("The username or the password is wrong.").into() }
                        } else {
                            e
                        }
                    })
                }
            };
            // The screen may be gone (an earlier sign-in already loaded the workspace).
            if !busy.is_alive() {
                return;
            }
            match result {
                Ok(_) => {
                    // Signed in; but a browser may refuse the session cookie (a secure one on a plain-HTTP address).
                    match api::get::<User>("/api/session").await {
                        Ok(_) => {
                            // The workspace replaces this screen.
                            forget_invite();
                            store.start();
                        }
                        Err(_) if busy.is_alive() => {
                            busy.set(false);
                            problem.set(Some(
                                tr("You are signed in, but this browser did not keep the session. Open Polybius at its \
                                    HTTPS address and sign in there.")
                                .into(),
                            ));
                        }
                        Err(_) => {}
                    }
                }
                Err(e) => {
                    busy.set(false);
                    problem.set(Some(e.message));
                }
            }
        });
    };
    let has_invite = invite_in_url().is_some();

    view! {
        div(class="app-root flex overflow-y-auto p-[var(--space)]") {
            // Centred by its own margins, so a form taller than the screen (a small phone, the keyboard up) scrolls
            // from its top rather than losing it above the screen.
            form(class="glass pane spawn m-auto w-full max-w-sm space-y-2 p-2 sm:p-3", on:submit=submit) {
                div(class="space-y-1") {
                    span(class="glass-chip grid h-12 w-12 place-items-center rounded-full") { img(src="/icons/icon.svg", alt="", class="h-6 w-6") }
                    h1(class="text-2xl font-semibold tracking-tight") {
                        (if signing_up.get() { tr("Join the workspace") } else { tr("Sign in to Polybius") })
                    }
                    (if signing_up.get() {
                        view! { p(class="text-sm text-muted") { (tr("You were invited. Choose how you'll appear and sign in.")) } }
                    } else {
                        view! {}
                    })
                }
                div(class="space-y-2") {
                    (if signing_up.get() {
                        field(tr("Your name"), "text", display_name, "name")
                    } else {
                        view! {}
                    })
                    (field(tr("Username"), "text", username, "username"))
                    (field(
                        tr("Password"),
                        "password",
                        password,
                        if signing_up.get_untracked() { "new-password" } else { "current-password" },
                    ))
                    (if signing_up.get() {
                        view! { p(class="hint") { (tr("At least 10 characters.")) } }
                    } else {
                        view! {}
                    })
                }
                (match problem.get_clone() {
                    Some(text) => view! { p(class="rounded bg-[var(--record-soft)] px-2 py-1 text-sm text-record") { (text) } },
                    None => view! {},
                })
                button(
                    r#type="submit",
                    class="btn btn-primary h-11 w-full",
                    disabled=move || busy.get(),
                ) {
                    (if busy.get() { tr("One moment…") } else if signing_up.get() { tr("Create my account") } else { tr("Sign in") })
                }
                (if has_invite {
                    view! {
                        button(
                            r#type="button",
                            class="btn w-full",
                            on:click=move |_| { problem.set(None); signing_up.set(!signing_up.get()) },
                        ) {
                            (if signing_up.get() { tr("I already have an account") } else { tr("Use my invite instead") })
                        }
                    }
                } else {
                    view! {}
                })
            }
        }
    }
}
