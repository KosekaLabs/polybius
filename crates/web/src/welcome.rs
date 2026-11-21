//! The screen before signing in: sign in with a passkey (or, for an account from before passkeys, with its password,
//! once: it makes its passkey then), create an account with an invite (a link `/?invite=...` opens the sign-up form),
//! or make a new passkey with a recovery link (`/?recover=...`). Signing up asks the account (name, username), how the
//! agents' commits for the person are made (the name and address on them, signed or not, in their name or the
//! agent's: see `commits.rs`), and, if they like, their language, theme, keyboard, picture and GitHub account, each
//! with what it would be anyway, and shows the time zone found; then it makes their passkey, and the account with it.
//! All of it changes in the settings later.

use polybius_protocol::{LinkGithub, PasskeyStart, Recover, RecoveryInfo, SignIn, SignUp, Theme, User};
use sycamore::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api, appearance, passkeys,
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

/// How a field's words start: a name's with capitals, the rest as typed.
fn capitals(autocomplete: &str) -> &'static str {
    if autocomplete == "name" { "words" } else { "off" }
}

/// A field, typed with Polybius's own keyboard on a phone (`data-own-keyboard`, `public/prompt/keyboard.js`).
fn field(label: &'static str, kind: &'static str, value: Signal<String>, autocomplete: &'static str) -> View {
    view! {
        label(class="block") {
            span(class="label") { (label) }
            input(class="field", r#type=kind, autocomplete=autocomplete, autocapitalize=capitals(autocomplete), data-own-keyboard="", bind:value=value)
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
            input(
                class="field",
                r#type=kind,
                autocomplete=autocomplete,
                autocapitalize=capitals(autocomplete),
                placeholder=placeholder,
                data-own-keyboard="",
                bind:value=value,
            )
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

/// The recovery link in the address (`?recover=...`), if any.
fn recovery_in_url() -> Option<String> {
    let search = web_sys::window()?.location().search().ok()?;
    web_sys::UrlSearchParams::new_with_str(&search).ok()?.get("recover").filter(|t| !t.is_empty())
}

/// What the screen asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// Signing in with a passkey.
    SignIn,
    /// Signing in with a password: an account from before, which makes its passkey once in.
    Password,
    /// Making an account with an invite (and its passkey).
    SignUp,
    /// Making a new passkey with a recovery link.
    Recover,
}

#[component]
pub fn Welcome() -> View {
    let store = use_context::<Store>();
    let invite = invite_in_url();
    let recovery = recovery_in_url();
    let step = create_signal(if recovery.is_some() {
        Step::Recover
    } else if invite.is_some() {
        Step::SignUp
    } else {
        Step::SignIn
    });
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
    // Whose account a recovery link is for.
    let recovering = create_signal(None::<RecoveryInfo>);
    if let Some(token) = recovery.clone() {
        spawn_local(async move {
            let found = api::get::<RecoveryInfo>(&format!("/api/passkeys/recover/{}", crate::markdown::encode(&token))).await;
            if recovering.is_alive() {
                match found {
                    Ok(info) => recovering.set(Some(info)),
                    Err(e) => problem.set(Some(e.message)),
                }
            }
        });
    }

    let submit = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        if busy.get() {
            return;
        }
        busy.set(true);
        problem.set(None);
        let invite = invite.clone();
        let recovery = recovery.clone();
        // (Whoever signs in lands in their own workspace, not the one this device showed someone before.)
        api::unset_workspace();
        spawn_local(async move {
            let now = step.get();
            let result = match (now, invite, recovery) {
                (Step::SignUp, Some(invite), _) => {
                    let mut form = SignUp {
                        invite,
                        username: username.get_clone(),
                        display_name: display_name.get_clone(),
                        password: String::new(),
                        commit_name: commit_name.get_clone(),
                        commit_email: commit_email.get_clone(),
                        sign_commits: sign_commits.get(),
                        agents_commit: agents_commit.get(),
                        language: language.get().code().to_owned(),
                        passkey: None,
                    };
                    // The passkey first (what the form asks is checked before it is asked for), then the account.
                    let made = match api::post::<PasskeyStart>("/api/passkeys/sign-up/start", &form).await {
                        Ok(started) => passkeys::make(started).await,
                        Err(e) => Err(e),
                    };
                    match made {
                        Ok(answer) => {
                            form.passkey = Some(answer);
                            let made = api::post::<User>("/api/users", &form).await;
                            if made.is_ok() {
                                i18n::keep(language.get());
                                after_sign_up(store, picture.get_clone(), github.get_clone()).await;
                            }
                            made
                        }
                        Err(e) => Err(e),
                    }
                }
                (Step::Recover, _, Some(token)) => {
                    let started =
                        api::post::<PasskeyStart>("/api/passkeys/recover/start", &Recover { token: token.clone(), answer: None }).await;
                    match started {
                        Ok(started) => match passkeys::make(started).await {
                            Ok(answer) => {
                                let form = Recover { token, answer: Some(answer) };
                                api::post::<User>("/api/passkeys/recover/finish", &form).await
                            }
                            Err(e) => Err(e),
                        },
                        Err(e) => Err(e),
                    }
                }
                (Step::Password, _, _) => {
                    let form = SignIn { username: username.get_clone(), password: password.get_clone() };
                    api::post::<User>("/api/session", &form).await.map_err(|e| {
                        if e.status == 401 {
                            api::ApiError {
                                status: 401,
                                message: tr("The username or the password is wrong, or the account signs in with a passkey now.").into(),
                            }
                        } else {
                            e
                        }
                    })
                }
                _ => passkeys::sign_in().await,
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
                            if matches!(now, Step::SignIn | Step::Password)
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
    let go = move |to: Step| {
        problem.set(None);
        step.set(to);
    };

    view! {
        // (Room under the form for Polybius's own keyboard on a phone, keyboard.css.)
        div(class="app-root flex overflow-y-auto p-[var(--space)]", data-keyboard-room="") {
            // Centred by its own margins, so a form taller than the screen (a small phone, the keyboard up) scrolls
            // from its top rather than losing it above the screen.
            form(class="glass pane spawn m-auto w-full max-w-sm space-y-2 p-2 sm:p-3", on:submit=submit) {
                div(class="space-y-1") {
                    span(class="glass-chip grid h-12 w-12 place-items-center rounded-full") { img(src="/icons/icon.svg", alt="", class="h-6 w-6") }
                    h1(class="text-2xl font-semibold tracking-tight") {
                        (match step.get() {
                            Step::SignUp => tr("Join the workspace"),
                            Step::Recover => tr("Make a new passkey"),
                            Step::SignIn | Step::Password => tr("Sign in to Polybius"),
                        })
                    }
                    (match step.get() {
                        Step::SignUp => view! { p(class="text-sm text-muted") { (tr("You were invited. Choose how you'll appear, then make your passkey: your face, your fingerprint or your device's code opens Polybius, with no password.")) } },
                        Step::SignIn => view! { p(class="text-sm text-muted") { (tr("With your passkey: your face, your fingerprint or your device's code. On a computer without one, your phone can sign in for it.")) } },
                        Step::Password => view! { p(class="text-sm text-muted") { (tr("For an account made before passkeys. Once in, you make your passkey, and the password goes.")) } },
                        Step::Recover => view! {
                            p(class="text-sm text-muted") {
                                (match recovering.get_clone() {
                                    Some(info) if info.valid => trf(
                                        "This link makes a new passkey for {name} (@{username}). Your other devices will be signed out.",
                                        &[("name", &info.display_name), ("username", &info.username)],
                                    ),
                                    Some(_) => tr("This recovery link is not valid: it was used, or it expired. Ask a head of your workspace for another.").to_owned(),
                                    None => tr("One moment…").to_owned(),
                                })
                            }
                        },
                    })
                }
                (match step.get() {
                    Step::SignUp => view! {
                        div(class="space-y-2") {
                            (field(tr("Your name"), "text", display_name, "name"))
                            (field(tr("Username"), "text", username, "username"))
                        }
                    },
                    Step::Password => view! {
                        div(class="space-y-2") {
                            (field(tr("Username"), "text", username, "username"))
                            (field(tr("Password"), "password", password, "current-password"))
                        }
                    },
                    Step::SignIn | Step::Recover => view! {},
                })
                (if step.get() == Step::SignUp {
                    commits_part(display_name, username, commit_name, commit_email, sign_commits, agents_commit)
                } else {
                    view! {}
                })
                (if step.get() == Step::SignUp { more_part(language, theme, picture, github) } else { view! {} })
                (match problem.get_clone() {
                    Some(text) => view! { p(class="rounded bg-[var(--record-soft)] px-2 py-1 text-sm text-record") { (text) } },
                    None => view! {},
                })
                button(
                    r#type="submit",
                    class="btn btn-primary h-11 w-full",
                    disabled=move || busy.get() || (step.get() == Step::Recover && !recovering.with(|r| r.as_ref().is_some_and(|i| i.valid))),
                ) {
                    (if step.get() != Step::Password { crate::ui::icon("key", "h-[18px] w-[18px]") } else { view! {} })
                    (if busy.get() {
                        tr("One moment…")
                    } else {
                        match step.get() {
                            Step::SignUp => tr("Make my passkey and join"),
                            Step::Recover => tr("Make my new passkey"),
                            Step::SignIn => tr("Sign in with a passkey"),
                            Step::Password => tr("Sign in"),
                        }
                    })
                }
                (match step.get() {
                    Step::SignIn => view! {
                        button(r#type="button", class="btn w-full", on:click=move |_| go(Step::Password)) {
                            (tr("My account has a password still"))
                        }
                    },
                    Step::Password => view! {
                        button(r#type="button", class="btn w-full", on:click=move |_| go(Step::SignIn)) { (tr("Sign in with a passkey")) }
                    },
                    Step::SignUp | Step::Recover => view! {},
                })
                (if has_invite {
                    view! {
                        button(
                            r#type="button",
                            class="btn w-full",
                            on:click=move |_| go(if step.get() == Step::SignUp { Step::SignIn } else { Step::SignUp }),
                        ) {
                            (if step.get() == Step::SignUp { tr("I already have an account") } else { tr("Use my invite instead") })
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
    let keyboard = crate::keyboard::keyboard_controls();
    let zone = crate::whereabouts::time_zone().unwrap_or_else(|| tr("Unknown").to_owned());
    view! {
        div(class="space-y-2") {
            div(class="space-y-1/3") {
                h2(class="text-base font-semibold tracking-tight") { (tr("Your settings")) }
                p(class="text-sm text-muted") { (tr("Each applies at once, and changes in the settings later.")) }
            }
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
            (keyboard)
            div(class="space-y-1/2") {
                div(class="flex flex-wrap items-center justify-between gap-1") {
                    span(class="label mb-0") { (tr("Time zone")) }
                    span(class="text-sm") { (zone) }
                }
                p(class="hint") { (tr("Found on this device, and kept current as you travel: every time is shown to you in it, and the agents give theirs in it too.")) }
            }
        }
        details(class="group space-y-2") {
            summary(class="cursor-pointer select-none text-sm text-muted hover:text-text") { (tr("More, if you like")) }
            div(class="space-y-2 pt-1") {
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
