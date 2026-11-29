//! The screen before signing in: sign in with a passkey, create an account with an invite (a link `/?invite=...` opens
//! the sign-up form), or make a new passkey with a recovery link (`/?recover=...`). Signing up asks the account (name,
//! username), how the agents' commits for the person are made (the name and address on them, signed or not, in their
//! name or the agent's: see `commits.rs`), and, if they like, their language, theme, keyboard, picture and GitHub
//! account, each with what it would be anyway, and shows the time zone found; then it makes their passkey, and the
//! account with it. All of it changes in the settings later.

use polybius_protocol::{LinkGithub, PasskeyStart, Recover, RecoveryInfo, SignUp, Theme, User};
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

/// A field the person must fill in.
fn field(label: &'static str, kind: &'static str, value: Signal<String>, autocomplete: &'static str) -> View {
    view! {
        label(class="block") {
            span(class="label") { (label) }
            input(class="field", r#type=kind, required=true, autocomplete=autocomplete, autocapitalize=capitals(autocomplete), bind:value=value)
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
    /// Making an account with an invite (and its passkey).
    SignUp,
    /// Making a new passkey with a recovery link.
    Recover,
}

/// The sign-up's parts, one shown at a time in its card, in order: who the person is, their commits, their settings
/// (the last makes the passkey).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    You,
    Commits,
    Settings,
}

impl Part {
    const ALL: [Part; 3] = [Part::You, Part::Commits, Part::Settings];

    fn index(self) -> usize {
        Part::ALL.iter().position(|p| *p == self).unwrap_or(0)
    }

    fn name(self) -> &'static str {
        match self {
            Part::You => tr("You"),
            Part::Commits => tr("Commits"),
            Part::Settings => tr("Settings"),
        }
    }

    fn next(self) -> Option<Part> {
        Part::ALL.get(self.index() + 1).copied()
    }

    fn previous(self) -> Option<Part> {
        self.index().checked_sub(1).map(|i| Part::ALL[i])
    }
}

/// Whether every field in `part` (its element) is filled as it must be; if not, the first that is not says why, and
/// takes the focus (`report`).
fn part_valid(part: Option<web_sys::Element>, report: bool) -> bool {
    let Some(fields) = part.and_then(|p| p.query_selector_all("input").ok()) else { return true };
    for i in 0..fields.length() {
        if let Some(input) = fields.item(i).and_then(|n| n.dyn_into::<web_sys::HtmlInputElement>().ok())
            && !input.check_validity()
        {
            if report {
                input.report_validity();
            }
            return false;
        }
    }
    true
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
    // The sign-up's part shown, and each part's element (its fields checked before going on).
    let part = create_signal(Part::You);
    let part_refs = [create_node_ref(), create_node_ref(), create_node_ref()];
    let part_element = move |p: Part| part_refs[p.index()].try_get().and_then(|n| n.dyn_into::<web_sys::Element>().ok());
    // To another part: going on only once the parts before it are filled as they must be (the first that is not shown,
    // and why).
    // (A part not filled as it must be shown, and why, once it is in sight.)
    let show_unfilled = move |upto: usize| {
        let Some(p) = Part::ALL.into_iter().take(upto).find(|p| !part_valid(part_element(*p), false)) else { return false };
        part.set(p);
        gloo_timers::callback::Timeout::new(0, move || {
            part_valid(part_element(p), true);
        })
        .forget();
        true
    };
    let go_to = move |to: Part| {
        if show_unfilled(to.index()) {
            return;
        }
        problem.set(None);
        part.set(to);
    };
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
        // Signing up, Enter (or the card's button) goes on to the next part; the last makes the passkey, once every
        // part is filled as it must be.
        if step.get() == Step::SignUp {
            let now = part.get();
            if let Some(next) = now.next() {
                go_to(next);
                return;
            }
            if show_unfilled(Part::ALL.len()) {
                return;
            }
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
                            if now == Step::SignIn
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

    let signing_up = move || step.get() == Step::SignUp;
    // The way to the other screen an invite opens: right under the card's words, the first thing seen, so that someone
    // who has an account never fills in the form first.
    let other_way = move || {
        if !has_invite {
            return view! {};
        }
        view! {
            button(
                r#type="button",
                class="btn btn-glass w-full",
                data-other-way="",
                on:click=move |_| go(if step.get() == Step::SignUp { Step::SignIn } else { Step::SignUp }),
            ) {
                (if step.get() == Step::SignUp {
                    view! { (crate::ui::icon("login-2", "h-[18px] w-[18px]")) (tr("I already have an account")) }
                } else {
                    view! { (crate::ui::icon("user-plus-rounded", "h-[18px] w-[18px]")) (tr("Use my invite instead")) }
                })
            }
        }
    };
    // The sign-up's parts, as a segmented control: where the person is, and a way back (or on, once filled).
    let parts_control = move || {
        let segments = Part::ALL.into_iter().map(|p| crate::ui::Segment::new(p, p.name())).collect();
        crate::ui::segmented(segments, move || Some(part.get()), go_to, "glass-chip w-full", tr("Steps"))
    };
    let shown = move |p: Part| move || part.get() != p;
    let back = move |_| {
        if let Some(previous) = part.get().previous() {
            problem.set(None);
            part.set(previous);
        }
    };

    view! {
        // (Room under the form for Polybius's own keyboard on a phone, keyboard.css.)
        div(class="app-root flex overflow-y-auto p-[var(--space)]", data-keyboard-room="") {
            // Centred by its own margins, so a form taller than the screen (a small phone, the keyboard up) scrolls
            // from its top rather than losing it above the screen. Signing up, a card as wide as a computer allows, in
            // parts, one at a time; signing in, a narrower one.
            form(
                class=move || if signing_up() {
                    "glass pane spawn welcome-card m-auto w-full max-w-sm space-y-2 p-2 sm:max-w-xl sm:p-3"
                } else {
                    "glass pane spawn welcome-card m-auto w-full max-w-sm space-y-2 p-2 sm:max-w-md sm:p-3"
                },
                novalidate=true,
                on:submit=submit,
            ) {
                div(class="space-y-1") {
                    span(class="glass-chip grid h-12 w-12 place-items-center rounded-full") { img(src="/icons/mark.svg", alt="", class="polybius-mark h-6 w-6") }
                    h1(class="text-2xl font-semibold tracking-tight") {
                        (match step.get() {
                            Step::SignUp => tr("Join the workspace"),
                            Step::Recover => tr("Make a new passkey"),
                            Step::SignIn => tr("Sign in to Polybius"),
                        })
                    }
                    (match step.get() {
                        Step::SignUp => view! { p(class="text-sm text-muted") { (tr("You were invited. Choose how you'll appear, then make your passkey: your face, your fingerprint or your device's code opens Polybius, with no password.")) } },
                        Step::SignIn => view! { p(class="text-sm text-muted") { (tr("With your passkey: your face, your fingerprint or your device's code. On a computer without one, your phone can sign in for it.")) } },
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
                (other_way())
                (if signing_up() {
                    view! {
                        (parts_control())
                        div(r#ref=part_refs[0], class="space-y-2", hidden=shown(Part::You)) {
                            (field(tr("Your name"), "text", display_name, "name"))
                            (field(tr("Username"), "text", username, "username"))
                        }
                        div(r#ref=part_refs[1], class="space-y-2", hidden=shown(Part::Commits)) {
                            (commits_part(display_name, commit_name, commit_email, sign_commits, agents_commit))
                        }
                        div(r#ref=part_refs[2], class="space-y-2", hidden=shown(Part::Settings)) {
                            (more_part(language, theme, picture, github))
                        }
                    }
                } else {
                    view! {}
                })
                (match problem.get_clone() {
                    Some(text) => view! { p(class="rounded bg-[var(--record-soft)] px-2 py-1 text-sm text-record") { (text) } },
                    None => view! {},
                })
                div(class="flex gap-1") {
                    (if signing_up() {
                        view! {
                            button(
                                r#type="button",
                                class="btn btn-glass h-11 shrink-0",
                                data-back="",
                                hidden=move || part.get() == Part::You,
                                aria-label=tr("Back"),
                                on:click=back,
                            ) {
                                (crate::ui::icon("arrow-left", "h-[18px] w-[18px]"))
                            }
                        }
                    } else {
                        view! {}
                    })
                    button(
                        r#type="submit",
                        class="btn btn-primary h-11 min-w-0 flex-1",
                        disabled=move || busy.get() || (step.get() == Step::Recover && !recovering.with(|r| r.as_ref().is_some_and(|i| i.valid))),
                    ) {
                        (if busy.get() {
                            view! { (crate::ui::icon("key", "h-[18px] w-[18px]")) (tr("One moment…")) }
                        } else {
                            match step.get() {
                                Step::SignUp if part.get().next().is_some() => view! {
                                    (tr("Next")) (crate::ui::icon("arrow-right", "h-[18px] w-[18px]"))
                                },
                                Step::SignUp => view! { (crate::ui::icon("key", "h-[18px] w-[18px]")) (tr("Make my passkey and join")) },
                                Step::Recover => view! { (crate::ui::icon("key", "h-[18px] w-[18px]")) (tr("Make my new passkey")) },
                                Step::SignIn => view! { (crate::ui::icon("key", "h-[18px] w-[18px]")) (tr("Sign in with a passkey")) },
                            }
                        })
                    }
                }
            }
        }
    }
}

/// The sign-up's part on the agents' commits for the person: the name and the address they carry (both required; the
/// name follows the one shown until it is changed), signed, in whose name.
fn commits_part(
    display_name: Signal<String>,
    commit_name: Signal<String>,
    commit_email: Signal<String>,
    sign_commits: Signal<bool>,
    agents_commit: Signal<bool>,
) -> View {
    // (The name on commits is the one shown until the person writes another.)
    let followed = create_signal(display_name.get_clone_untracked());
    create_effect(move || {
        let shown = display_name.get_clone();
        if commit_name.with_untracked(|name| *name == followed.get_clone_untracked()) {
            commit_name.set(shown.clone());
        }
        followed.set(shown);
    });
    let required = |label: &'static str, kind: &'static str, value: Signal<String>, name: &'static str, example: &'static str| {
        view! {
            label(class="block") {
                span(class="label") { (label) }
                input(
                    class="field",
                    r#type=kind,
                    name=name,
                    required=true,
                    autocomplete=if kind == "email" { "email" } else { "off" },
                    autocapitalize=if kind == "email" { "off" } else { "words" },
                    placeholder=example,
                    bind:value=value,
                )
            }
        }
    };
    view! {
        div(class="space-y-2") {
            div(class="space-y-1/3") {
                h2(class="text-base font-semibold tracking-tight") { (tr("Your commits")) }
                p(class="text-sm text-muted") { (tr("The commits the agents make for you carry these.")) }
            }
            (required(tr("Name on commits"), "text", commit_name, "commit-name", "Ada Lovelace"))
            (required(tr("Address on commits"), "email", commit_email, "commit-email", "ada@example.com"))
            p(class="hint") {
                (tr("Both are required. The address need not receive mail, but GitHub verifies a signed commit only if its address is your GitHub account's."))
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
