//! The screen before signing in: sign in, or create an account with an invite (a link `/?invite=...` opens the
//! sign-up form). Signing up asks the account (name, username, password) and how the agents' commits for the person
//! are made (the name and address on them, signed or not, in their name or the agent's: see `commits.rs`); and, if they
//! like, their language, theme, picture and GitHub account, each with what it would be anyway. All of it changes in
//! the settings later.

use polybius_protocol::{LinkGithub, SignIn, SignUp, Theme, User};
use sycamore::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api, appearance,
    i18n::{self, Choice, Language, tr, trf},
    store::Store,
};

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

/// A field the person may leave empty, with what it would be then shown in it (`placeholder`, kept current).
fn field_or(
    label: &'static str,
    kind: &'static str,
    value: Signal<String>,
    autocomplete: &'static str,
    placeholder: impl Fn() -> String + 'static,
) -> View {
    view! {
        label(class="block") {
            span(class="label") { (label) }
            input(class="field", r#type=kind, autocomplete=autocomplete, autocapitalize="off", placeholder=placeholder, bind:value=value)
        }
    }
}

/// A switch with its words beside it and a hint under them.
fn switch_row(label: &'static str, hint: &'static str, on: Signal<bool>) -> View {
    view! {
        div(class="space-y-1/2") {
            div(class="flex flex-wrap items-center justify-between gap-1") {
                span(class="label mb-0") { (label) }
                (crate::ui::switch(move || on.get(), move |now| on.set(now), label))
            }
            p(class="hint") { (hint) }
        }
    }
}

/// The host people open Polybius at, which the address Polybius gives a person's commits ends with.
fn host() -> String {
    web_sys::window().and_then(|w| w.location().hostname().ok()).filter(|h| !h.is_empty()).unwrap_or_else(|| "polybius".into())
}

/// What a new account chose besides itself, done once it is made (signed in): its picture and its GitHub account. What
/// fails is said, and the account stays: the settings can do it again.
async fn after_sign_up(store: Store, picture: Option<web_sys::File>, github: String) {
    if let Some(file) = picture {
        let square = crate::settings::square_picture(&file).await;
        if let Err(e) = api::send_blob::<User>("PUT", "/api/me/avatar", &square).await {
            store.fail(e);
        }
    }
    let login = github.trim().trim_start_matches('@').to_owned();
    if !login.is_empty()
        && let Err(e) = api::put::<User>("/api/me/github", &LinkGithub { login }).await
    {
        store.fail(e);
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
    // How the agents' commits for the person are made.
    let commit_name = create_signal(String::new());
    let commit_email = create_signal(String::new());
    let sign_commits = create_signal(true);
    let agents_commit = create_signal(true);
    // What they may choose besides, each as it would be anyway.
    let language = create_signal(i18n::chosen());
    let theme = create_signal(appearance::remembered().0);
    let picture = create_signal(None::<web_sys::File>);
    let github = create_signal(String::new());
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
        // (Whoever signs in lands in their own workspace, not the one this device showed someone before.)
        api::unset_workspace();
        spawn_local(async move {
            let signing_in = !signing_up.get();
            let result = match (signing_up.get(), invite) {
                (true, Some(invite)) => {
                    let form = SignUp {
                        invite,
                        username: username.get_clone(),
                        display_name: display_name.get_clone(),
                        password: password.get_clone(),
                        commit_name: commit_name.get_clone(),
                        commit_email: commit_email.get_clone(),
                        sign_commits: sign_commits.get(),
                        agents_commit: agents_commit.get(),
                        language: language.get().code().to_owned(),
                    };
                    let made = api::post::<User>("/api/users", &form).await;
                    if made.is_ok() {
                        i18n::keep(language.get());
                        after_sign_up(store, picture.get_clone(), github.get_clone()).await;
                    }
                    made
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
                            // Someone with an account who opened an invite joins its workspace, and it opens; else the
                            // workspace replaces this screen.
                            if signing_in
                                && let Some(invite) = invite_in_url()
                                && crate::workspaces::accept(invite).await.is_ok()
                            {
                                return;
                            }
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
                (if signing_up.get() {
                    commits_part(display_name, username, commit_name, commit_email, sign_commits, agents_commit)
                } else {
                    view! {}
                })
                (if signing_up.get() { more_part(language, theme, picture, github) } else { view! {} })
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

/// The sign-up's part on the agents' commits for the person: by whom, signed, in whose name.
fn commits_part(
    display_name: Signal<String>,
    username: Signal<String>,
    commit_name: Signal<String>,
    commit_email: Signal<String>,
    sign_commits: Signal<bool>,
    agents_commit: Signal<bool>,
) -> View {
    // What each field is when left empty: the name shown, and the username at this host.
    let name_then = move || {
        let shown = display_name.get_clone();
        if shown.trim().is_empty() { username.get_clone() } else { shown.trim().to_owned() }
    };
    let email_then = move || {
        let user = username.get_clone();
        let user = if user.trim().is_empty() { tr("username").to_owned() } else { user.trim().to_lowercase() };
        format!("{user}@{}", host())
    };
    view! {
        div(class="space-y-2") {
            div(class="space-y-1/3") {
                h2(class="text-base font-semibold tracking-tight") { (tr("Your commits")) }
                p(class="text-sm text-muted") { (tr("The commits the agents make for you carry these.")) }
            }
            (field_or(tr("Name on commits"), "text", commit_name, "name", name_then))
            (field_or(tr("Address on commits"), "email", commit_email, "email", email_then))
            p(class="hint") {
                (tr("Empty, it is the one shown, or GitHub's own address for you once you link your GitHub account. GitHub verifies a signed commit only if its address is your GitHub account's."))
            }
            (switch_row(
                tr("Sign my commits"),
                tr("Polybius signs them with a key of your own, which you add to GitHub, so GitHub shows them as Verified."),
                sign_commits,
            ))
            (switch_row(
                tr("Let agents commit for me"),
                tr("Off, an agent commits in its own name for you, signed with its own key, and says you asked."),
                agents_commit,
            ))
        }
    }
}

/// The sign-up's part the person may leave as it is: their language (the browser's), their theme (this device's), a
/// picture and their GitHub account (none).
fn more_part(
    language: Signal<Choice>,
    theme: Signal<Theme>,
    picture: Signal<Option<web_sys::File>>,
    github: Signal<String>,
) -> View {
    let mut languages = vec![(Choice::Automatic, tr("Automatic").to_owned())];
    languages.extend(Language::ALL.map(|l| (Choice::Chosen(l), l.name().to_owned())));
    let pick_language = move |choice: Choice| language.set(choice);
    let language_control =
        crate::ui::choice(languages, move || Some(language.get()), pick_language, "", tr("Language"), tr("Language"));
    let themes: Vec<(Theme, String)> = Theme::ALL.iter().map(|t| (*t, crate::settings::theme_name(*t).to_owned())).collect();
    let pick_theme = move |t: Theme| {
        theme.set(t);
        appearance::change(t, appearance::remembered().1);
    };
    let theme_control = crate::ui::choice(themes, move || Some(theme.get()), pick_theme, "", tr("Theme"), tr("Theme"));
    let picker = create_node_ref();
    let on_picture = move |e: web_sys::Event| {
        if let Some(file) = crate::settings::picked_file(&e) {
            picture.set(Some(file));
        }
    };
    let browser = i18n::browser_language().name();
    view! {
        details(class="group space-y-2") {
            summary(class="cursor-pointer select-none text-sm text-muted hover:text-text") { (tr("More, if you like")) }
            div(class="space-y-2 pt-1") {
                div(class="space-y-1/2") {
                    div(class="flex flex-wrap items-center justify-between gap-1") {
                        span(class="label mb-0") { (tr("Language")) }
                        (language_control)
                    }
                    p(class="hint") {
                        (trf("Automatic follows the browser's language ({language} here).", &[("language", &browser)]))
                    }
                }
                div(class="flex flex-wrap items-center justify-between gap-1") {
                    span(class="label mb-0") { (tr("Theme")) }
                    (theme_control)
                }
                div(class="flex flex-wrap items-center justify-between gap-1") {
                    span(class="label mb-0") { (tr("Picture")) }
                    div(class="flex flex-wrap items-center gap-1") {
                        input(r#ref=picker, r#type="file", accept="image/png,image/jpeg,image/gif,image/webp,image/*", class="hidden", on:change=on_picture)
                        (move || match picture.with(|p| p.as_ref().map(web_sys::File::name)) {
                            Some(name) => view! {
                                span(class="max-w-40 truncate text-sm text-muted") { (name) }
                                button(r#type="button", class="btn", on:click=move |_| picture.set(None)) { (tr("Remove")) }
                            },
                            None => view! {},
                        })
                        button(r#type="button", class="btn btn-glass", on:click=move |_| {
                            if let Some(input) = picker.try_get().and_then(|n| n.dyn_into::<web_sys::HtmlElement>().ok()) { input.click(); }
                        }) {
                            (crate::ui::icon("camera-add", "h-[18px] w-[18px]")) (tr("Choose"))
                        }
                    }
                }
                (field_or(tr("GitHub username"), "text", github, "off", || tr("None").to_owned()))
            }
        }
    }
}
