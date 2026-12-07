//! The settings: one's profile (picture, name, username, GitHub account), how the commits made for one are made
//! (`commits.rs`), passkeys, the appearance on this device (theme, mode, top of the screen), the keyboard on a phone
//! (`keyboard.rs`), one's devices (`devices.rs`), the workspace (for its heads: its name, invites, its agents and people,
//! its archived channels, the agent), and signing out. The server's own settings (Polybius's updates, who is an admin,
//! its backups, its build folders, its address…) are made here too (`server_section`) but shown in the Server view, for
//! whoever may change them.
//! Each card shows to whoever may use it, by the rules the server checks (`access`). Polybius never asks for an email
//! address, only the address on one's commits, which it suggests.

use polybius_protocol::{
    Address, AgentCode, AgentSetup, AgentSignIn, ArchiveFolder, Backup, Backups, EditAddress, EditAgent, EditBackups,
    EditProfile, EditSpace, Invite, LinkGithub, Mode, Space, Theme, User, access::Act,
};
use sycamore::prelude::*;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::{JsFuture, spawn_local};

use crate::{
    api,
    appearance::{self, ScreenTop},
    i18n::{plural, tr, trf},
    store::{Screen, Store},
    ui::{avatar, icon},
};

/// A theme's name, in the language shown (the protocol's `Theme::name` is English).
pub(crate) fn theme_name(theme: Theme) -> &'static str {
    match theme {
        Theme::Mono => tr("Mono"),
        Theme::Clay => tr("Clay"),
        Theme::Honey => tr("Honey"),
        Theme::Sage => tr("Moss"),
        Theme::Tide => tr("Lagoon"),
        Theme::Heather => tr("Heather"),
        Theme::Rose => tr("Rose"),
    }
}

/// A problem with a bio, in the language shown: the protocol's sentences (`clean_bio`, in English) each matched to
/// their own words, any other as it is.
pub(crate) fn bio_problem_words(problem: &'static str) -> &'static str {
    known_bio_problem(problem).unwrap_or(problem)
}

fn known_bio_problem(problem: &str) -> Option<&'static str> {
    Some(match problem {
        "A bio is 300 characters at most." => tr("A bio is 300 characters at most."),
        "A bio is 5 lines at most." => tr("A bio is 5 lines at most."),
        "A bio holds no control characters." => tr("A bio holds no control characters."),
        _ => return None,
    })
}

/// A sentence with one value shown apart (styled on its own), as `tr` gives it: the words before the value and after
/// it. `words` holds `{name}` once.
pub(crate) fn around(words: &'static str, name: &str) -> (&'static str, &'static str) {
    let mark = format!("{{{name}}}");
    match words.find(&mark) {
        Some(at) => (&words[..at], &words[at + mark.len()..]),
        None => (words, ""),
    }
}

/// A card of the settings: a pane of glass with its title.
pub(crate) fn card(title: &'static str, intro: &'static str, content: View) -> View {
    view! {
        section(class="glass pane space-y-2 p-2 sm:p-2") {
            div(class="space-y-1/3") {
                h2(class="text-lg font-semibold tracking-tight") { (title) }
                (if intro.is_empty() { view! {} } else { view! { p(class="text-sm text-muted") { (intro) } } })
            }
            (content)
        }
    }
}

/// The file picked in an `<input type=file>`'s event.
pub(crate) fn picked_file(e: &web_sys::Event) -> Option<web_sys::File> {
    let input = e.target()?.dyn_into::<web_sys::HtmlInputElement>().ok()?;
    let file = input.files()?.get(0);
    input.set_value("");
    file
}

/// A picture made square and at most 512 px wide, for a profile (a phone's photo is far bigger than needed). Falls back
/// to the picture as it is if the browser cannot draw it.
pub(crate) async fn square_picture(file: &web_sys::File) -> web_sys::Blob {
    async fn shrink(file: &web_sys::File) -> Result<web_sys::Blob, JsValue> {
        let document = web_sys::window().and_then(|w| w.document()).ok_or(JsValue::NULL)?;
        let url = web_sys::Url::create_object_url_with_blob(file)?;
        let image = web_sys::HtmlImageElement::new()?;
        let loaded = js_sys::Promise::new(&mut |resolve, reject| {
            image.set_onload(Some(&resolve));
            image.set_onerror(Some(&reject));
        });
        image.set_src(&url);
        let result = JsFuture::from(loaded).await;
        let _ = web_sys::Url::revoke_object_url(&url);
        result?;
        let (width, height) = (f64::from(image.natural_width()), f64::from(image.natural_height()));
        let side = width.min(height);
        if side <= 0.0 {
            return Err(JsValue::NULL);
        }
        let target = side.min(512.0);
        let canvas = document.create_element("canvas")?.dyn_into::<web_sys::HtmlCanvasElement>()?;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let pixels = target.round() as u32;
        canvas.set_width(pixels);
        canvas.set_height(pixels);
        let context = canvas.get_context("2d")?.ok_or(JsValue::NULL)?.dyn_into::<web_sys::CanvasRenderingContext2d>()?;
        context.draw_image_with_html_image_element_and_sw_and_sh_and_dx_and_dy_and_dw_and_dh(
            &image,
            (width - side) / 2.0,
            (height - side) / 2.0,
            side,
            side,
            0.0,
            0.0,
            target,
            target,
        )?;
        let blob = js_sys::Promise::new(&mut |resolve, _| {
            let callback = Closure::once_into_js(move |blob: JsValue| {
                let _ = resolve.call1(&JsValue::NULL, &blob);
            });
            let _ =
                canvas.to_blob_with_type_and_encoder_options(callback.unchecked_ref(), "image/webp", &JsValue::from_f64(0.9));
        });
        JsFuture::from(blob).await?.dyn_into::<web_sys::Blob>()
    }
    match shrink(file).await {
        Ok(blob) => blob,
        Err(_) => file.clone().into(),
    }
}

fn profile(store: Store) -> View {
    // (Shown once someone is signed in.)
    let Some(me) = store.me.get_clone_untracked() else { return view! {} };
    let id = me.id;
    let display_name = create_signal(me.display_name);
    let username = create_signal(me.username);
    let bio = create_signal(me.bio);
    let has_picture = create_selector(move || store.me.with(|m| m.as_ref().is_some_and(|u| u.avatar.is_some())));
    let saved = create_selector(move || {
        store.me.with(|m| m.as_ref().map(|u| (u.display_name.clone(), u.username.clone(), u.bio.clone())))
    });
    let changed = move || {
        saved.with(|s| {
            s.as_ref().is_some_and(|(n, u, b)| {
                display_name.with(|x| x != n) || username.with(|x| x != u) || bio.with(|x| x.trim() != b)
            })
        })
    };
    let bio_problem = create_selector(move || bio.with(|b| polybius_protocol::clean_bio(b).err().map(bio_problem_words)));
    let uploading = create_signal(false);
    let take = move |user: User| {
        store.apply(polybius_protocol::Event::UserUpdated(user));
    };
    let on_picture = move |e: web_sys::Event| {
        let Some(file) = picked_file(&e) else { return };
        uploading.set(true);
        spawn_local(async move {
            let picture = square_picture(&file).await;
            match api::send_blob::<User>("PUT", "/api/me/avatar", &picture).await {
                Ok(user) => take(user),
                Err(e) => store.fail(e),
            }
            if uploading.is_alive() {
                uploading.set(false);
            }
        });
    };
    let remove_picture = move || {
        spawn_local(async move {
            match api::delete::<User>("/api/me/avatar").await {
                Ok(user) => take(user),
                Err(e) => store.fail(e),
            }
        });
    };
    let save = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        let form = EditProfile {
            display_name: Some(display_name.get_clone()),
            username: Some(username.get_clone()),
            bio: Some(bio.get_clone()),
            ..EditProfile::default()
        };
        spawn_local(async move {
            match api::patch::<User>("/api/me", &form).await {
                Ok(user) => {
                    if display_name.is_alive() {
                        display_name.set(user.display_name.clone());
                        username.set(user.username.clone());
                        bio.set(user.bio.clone());
                    }
                    take(user);
                    store.notice.set(Some(tr("Your profile is saved.").into()));
                }
                Err(e) => store.fail(e),
            }
        });
    };
    let picture = crate::ui::picture_editor(
        avatar(store, id, "h-24 w-24"),
        move || if has_picture.get() { tr("Change the picture").to_string() } else { tr("Add a picture").to_string() },
        move || has_picture.get(),
        move || uploading.get(),
        on_picture,
        remove_picture,
    );
    let content = view! {
        form(class="space-y-1", on:submit=save) {
            div(class="identity") {
                (picture)
                div(class="identity-fields") {
                    div(class="identity-names") {
                        label(class="block min-w-0", title=tr("Shown beside your messages.")) {
                            span(class="label") { (tr("Name")) }
                            input(class="field", autocomplete="name", maxlength="64", bind:value=display_name)
                        }
                        label(class="block min-w-0", title=tr("How people mention you, and how you sign in. Lowercase letters, digits, dots, hyphens and underscores.")) {
                            span(class="label") { (tr("Username")) }
                            // The @ and the name read as one handle: the same type, side by side, in one field.
                            div(class="field handle-field") {
                                span(aria-hidden="true") { "@" }
                                input(autocomplete="username", maxlength="32", autocapitalize="off", bind:value=username)
                            }
                        }
                    }
                    label(class="block") {
                        span(class="label") { (tr("Bio")) }
                        textarea(class="field", rows="3", maxlength="300", placeholder=tr("A few words about you…"), aria-invalid=move || bio_problem.get().is_some().to_string(), bind:value=bio)
                        (match bio_problem.get() {
                            Some(problem) => view! { p(class="hint text-record", aria-live="polite") { (problem) } },
                            None => view! { p(class="hint") { (tr("Shown on your profile, to everyone here. 300 characters and 5 lines at most.")) } },
                        })
                    }
                }
            }
            div(class="form-foot") {
                button(r#type="submit", class="btn btn-primary", disabled=move || !changed() || bio_problem.get().is_some()) { (tr("Save the profile")) }
            }
        }
        (github(store))
        (language_choice(store))
        (clock_choice(store))
    };
    card(tr("Profile"), "", content)
}

/// One's GitHub account: linked by its username (the server looks it up on GitHub), shown as a link to the account so
/// one can check it is theirs, and unlinked.
fn github(store: Store) -> View {
    let linked = create_selector(move || store.me.with(|m| m.as_ref().and_then(|u| u.github_login.clone())));
    let asking = create_signal(false);
    let login = create_signal(String::new());
    let busy = create_signal(false);
    let take = move |user: User| {
        store.apply(polybius_protocol::Event::UserUpdated(user));
    };
    let link = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        let form = LinkGithub { login: login.with(|l| l.trim().to_owned()) };
        if form.login.is_empty() || busy.get_untracked() {
            return;
        }
        busy.set(true);
        spawn_local(async move {
            let result = api::put::<User>("/api/me/github", &form).await;
            if busy.is_alive() {
                busy.set(false);
            }
            match result {
                Ok(user) => {
                    if asking.is_alive() {
                        asking.set(false);
                        login.set(String::new());
                    }
                    take(user);
                }
                Err(e) => store.fail(e),
            }
        });
    };
    let unlink = move |_| {
        busy.set(true);
        spawn_local(async move {
            let result = api::delete::<User>("/api/me/github").await;
            if busy.is_alive() {
                busy.set(false);
            }
            match result {
                Ok(user) => take(user),
                Err(e) => store.fail(e),
            }
        });
    };
    let cancel = move || {
        asking.set(false);
        login.set(String::new());
    };
    view! {
        div {
            span(class="label") { "GitHub" }
            p(class="hint") { (tr("Your commits, and those made at your request, will show as yours on GitHub.")) }
            div(class="flex flex-wrap items-center gap-1") {
                (match linked.get_clone() {
                    Some(name) => {
                        let href = format!("https://github.com/{name}");
                        view! {
                            div(class="flex flex-wrap items-center gap-1") {
                                a(class="text-sm font-medium hover:underline", href=href, target="_blank", rel="noopener noreferrer") { "@" (name) }
                                button(r#type="button", class="btn btn-danger", disabled=busy.get(), on:click=unlink) { (tr("Unlink")) }
                            }
                        }
                    }
                    None if asking.get() => view! {},
                    None => view! {
                        button(r#type="button", class="btn btn-glass", on:click=move |_| asking.set(true)) { (tr("Link GitHub")) }
                    },
                })
            }
            (if asking.get() && linked.with(Option::is_none) { github_field(login, busy, link, cancel) } else { view! {} })
        }
    }
}

/// The field one gives one's GitHub username in (focused when it shows; Enter links, Escape closes it).
fn github_field(
    login: Signal<String>,
    busy: Signal<bool>,
    link: impl Fn(web_sys::SubmitEvent) + 'static,
    cancel: impl Fn() + Copy + 'static,
) -> View {
    let field = create_node_ref();
    on_mount(move || {
        if let Some(field) = field.try_get().and_then(|n| n.dyn_into::<web_sys::HtmlElement>().ok()) {
            let _ = field.focus();
        }
    });
    let on_key = move |e: web_sys::KeyboardEvent| {
        if e.key() == "Escape" {
            cancel();
        }
    };
    view! {
        form(class="flex items-center gap-1", on:submit=link) {
            div(class="field handle-field min-w-0 flex-1") {
                span(aria-hidden="true") { "@" }
                input(r#ref=field, aria-label=tr("GitHub username"), placeholder=tr("username"), maxlength="39", autocapitalize="off", autocomplete="off", bind:value=login, on:keydown=on_key)
            }
            button(r#type="submit", class="btn btn-primary h-11", disabled=move || busy.get() || login.with(|l| l.trim().is_empty())) {
                (if busy.get() { tr("Linking…") } else { tr("Link") })
            }
            button(r#type="button", class="btn h-11", on:click=move |_| cancel()) { (tr("Cancel")) }
        }
    }
}

/// A language in the settings' menu: one the interface speaks, or one it will (shown, tagged, not chosen).
#[derive(Clone, Copy, PartialEq)]
enum LanguagePick {
    Have(crate::i18n::Choice),
    Soon,
}

/// Languages the interface does not speak yet, each named in itself: shown in the menu, tagged "Not available yet".
const LANGUAGES_TO_COME: [&str; 7] = ["Deutsch", "Español", "Italiano", "Nederlands", "Português", "中文", "日本語"];

/// The language of the interface, on every device one uses: the browser's (Automatic), or one chosen, each named in
/// itself, in a menu: Automatic, a line, English, a line, then the others in alphabetical order (those to come tagged,
/// not chosen). A choice is kept on one's account, then the page reloads in it (and opens the settings again).
fn language_choice(store: Store) -> View {
    use crate::{
        i18n::{self, Choice, Language},
        menu::{Choice as Row, Look, menu},
    };
    let picked = create_signal(i18n::chosen());
    let choose = move |pick: LanguagePick| {
        let LanguagePick::Have(choice) = pick else { return };
        let before = picked.get_untracked();
        if choice == before {
            return;
        }
        picked.set(choice);
        let form = EditProfile { language: Some(choice.code().to_owned()), ..EditProfile::default() };
        spawn_local(async move {
            match api::patch::<User>("/api/me", &form).await {
                Ok(_) => {
                    i18n::keep(choice);
                    i18n::reload_for_language();
                }
                Err(e) => {
                    if picked.is_alive() {
                        picked.set(before);
                    }
                    store.fail(e);
                }
            }
        });
    };
    let mut others: Vec<Row<LanguagePick>> = Language::ALL
        .into_iter()
        .filter(|l| *l != Language::English)
        .map(|l| Row::new(LanguagePick::Have(Choice::Chosen(l)), l.name()))
        .chain(LANGUAGES_TO_COME.into_iter().map(|name| Row::new(LanguagePick::Soon, name).with_detail(tr("Not available yet"))))
        .collect();
    others.sort_by_key(|row| row.label.to_lowercase());
    let mut rows = vec![
        Row::new(LanguagePick::Have(Choice::Automatic), tr("Automatic")),
        Row::new(LanguagePick::Have(Choice::Chosen(Language::English)), Language::English.name()).under(""),
    ];
    rows.extend(others.into_iter().map(|row| row.under(" ")));
    let browser = i18n::browser_language().name();
    let control = menu(
        rows,
        move || Some(LanguagePick::Have(picked.get())),
        choose,
        Look { name: tr("Language"), icon: Some("global"), placeholder: tr("Language"), class: "" },
    );
    view! {
        div {
            span(class="label") { (tr("Language")) }
            p(class="hint") {
                (trf("On every device you use. Automatic follows the browser's language ({language} here).", &[("language", &browser)]))
            }
            div { (control) }
        }
    }
}

/// The clock one reads times on, on every device one uses: the language's own (Automatic), 24 hours or 12, in a menu.
/// A choice is kept on one's account, then the page reloads with it (and opens the settings again): every time shown,
/// the messages' and those written in them, follows it.
fn clock_choice(store: Store) -> View {
    use crate::{
        clock::{self, Choice},
        menu::{Choice as Row, Look, menu},
    };
    let picked = create_signal(clock::chosen());
    let choose = move |choice: Choice| {
        let before = picked.get_untracked();
        if choice == before {
            return;
        }
        picked.set(choice);
        let form = EditProfile { clock: Some(choice.code().to_owned()), ..EditProfile::default() };
        spawn_local(async move {
            match api::patch::<User>("/api/me", &form).await {
                Ok(_) => {
                    clock::keep(choice);
                    crate::i18n::reload_for_language();
                }
                Err(e) => {
                    if picked.is_alive() {
                        picked.set(before);
                    }
                    store.fail(e);
                }
            }
        });
    };
    let rows = vec![
        Row::new(Choice::Automatic, tr("Automatic")),
        Row::new(Choice::TwentyFour, tr("24 hours")).with_detail("14:05").under(""),
        Row::new(Choice::Twelve, tr("12 hours")).with_detail("2:05 PM").under(""),
    ];
    let own = if clock::language_twelve_hour() { tr("12 hours") } else { tr("24 hours") };
    let control = menu(
        rows,
        move || Some(picked.get()),
        choose,
        Look { name: tr("Clock"), icon: Some("clock-circle"), placeholder: tr("Clock"), class: "" },
    );
    view! {
        div {
            span(class="label") { (tr("Clock")) }
            p(class="hint") {
                (trf("Every time shown, on every device you use. Automatic follows the language ({clock} here).", &[("clock", &own)]))
            }
            div { (control) }
        }
    }
}

/// How the test notification went, for each of the person's devices.
fn tested_words(tested: &polybius_protocol::PushTested) -> String {
    let mut said = Vec::new();
    match tested.accepted {
        0 => {}
        n => said.push(plural(
            n,
            "Handed to {n} device: if it did not show, the device held it back (its notification settings for Polybius, or Focus).",
            "Handed to {n} devices: where it did not show, the device held it back (its notification settings for Polybius, or Focus).",
        )),
    }
    if tested.gone > 0 {
        said.push(plural(
            tested.gone,
            "{n} device was no longer subscribed: turn notifications off and on again there.",
            "{n} devices were no longer subscribed: turn notifications off and on again there.",
        ));
    }
    if !tested.refused.is_empty() {
        said.push(trf("Refused by the push service: {why}.", &[("why", &tested.refused.join("; "))]));
    }
    if tested.unreachable > 0 {
        said.push(plural(tested.unreachable, "{n} push service could not be reached.", "{n} push services could not be reached."));
    }
    if said.is_empty() {
        return tr("No device of yours is subscribed on the server: turn notifications off and on again on this device.").to_owned();
    }
    said.join(" ")
}

fn notifications_card(store: Store) -> View {
    use crate::notify::{self, Status};
    let status = create_signal(None::<Status>);
    let home_screen = create_signal(false);
    let busy = create_signal(false);
    let refresh = move || {
        spawn_local(async move {
            let now = notify::status().await;
            let needs_home_screen = notify::needs_home_screen().await;
            if status.is_alive() {
                status.set(Some(now));
                home_screen.set(needs_home_screen);
            }
        });
    };
    refresh();
    let turn_on = move |_| {
        busy.set(true);
        spawn_local(async move {
            if let Err(problem) = notify::enable().await {
                store.notice.set(Some(problem));
            }
            if busy.is_alive() {
                busy.set(false);
                refresh();
            }
        });
    };
    let turn_off = move |_| {
        busy.set(true);
        spawn_local(async move {
            if let Err(problem) = notify::disable().await {
                store.notice.set(Some(problem));
            }
            if busy.is_alive() {
                busy.set(false);
                refresh();
            }
        });
    };
    let testing = create_signal(false);
    let test = move |_| {
        testing.set(true);
        store.notice.set(Some(tr("A test notification leaves in 5 seconds: leave Polybius to see it (no banner shows for the app in front).").into()));
        spawn_local(async move {
            let answer = api::post::<polybius_protocol::PushTested>("/api/push/test", &()).await;
            if testing.is_alive() {
                testing.set(false);
            }
            match answer {
                Ok(tested) => store.notice.set(Some(tested_words(&tested))),
                Err(e) => store.fail(e),
            }
        });
    };
    let content = view! {
        (match status.get() {
            None => view! { p(class="text-sm text-faint") { (tr("Checking this device…")) } },
            Some(Status::Unsupported) if home_screen.get() => view! {
                p(class="text-sm text-muted") {
                    (tr("On an iPhone or iPad, add Polybius to the Home Screen first (Share, then Add to Home Screen), open it from there, and turn notifications on here."))
                }
            },
            Some(Status::Unsupported) => view! { p(class="text-sm text-muted") { (tr("This browser cannot show notifications.")) } },
            Some(Status::Blocked) => view! {
                p(class="text-sm text-muted") { (tr("Notifications are blocked for Polybius in this browser's settings. Allow them there, then come back.")) }
            },
            Some(Status::Off) => view! {
                div(class="flex flex-wrap items-center justify-between gap-1") {
                    p(class="text-sm text-muted") { (tr("Off on this device.")) }
                    button(r#type="button", class="btn btn-primary", disabled=move || busy.get(), on:click=turn_on) {
                        (icon("bell", "h-[18px] w-[18px]")) (tr("Turn on notifications"))
                    }
                }
            },
            Some(Status::On) => view! {
                div(class="flex flex-wrap items-center justify-between gap-1") {
                    p(class="flex items-center gap-1 text-sm text-text") { span(class="dot live") (tr("On for this device")) }
                    div(class="flex flex-wrap gap-1") {
                        button(r#type="button", class="btn btn-glass", disabled=move || testing.get(), on:click=test) { (tr("Send a test")) }
                        button(r#type="button", class="btn", disabled=move || busy.get(), on:click=turn_off) { (tr("Turn off")) }
                    }
                }
            },
        })
        p(class="hint") {
            (tr("Every message of a direct conversation, and any message that mentions you in a channel, reaches your devices when Polybius is not open in front of you."))
        }
    };
    card(tr("Notifications"), "", content)
}

fn appearance_card() -> View {
    let (theme0, mode0) = appearance::remembered();
    let theme = create_signal(theme0);
    let mode = create_signal(mode0);
    let pick_theme = move |t: Theme| {
        theme.set(t);
        appearance::change(t, mode.get_untracked());
    };
    let pick_mode = move |m: Mode| {
        mode.set(m);
        appearance::change(theme.get_untracked(), m);
    };
    let top = create_signal(appearance::screen_top());
    let pick_top = move |t: ScreenTop| {
        top.set(t);
        appearance::set_screen_top(t);
    };
    let content = view! {
        div {
            span(class="label") { (tr("Theme")) }
            div(class="flex flex-wrap gap-2") {
                (Theme::ALL.iter().map(|t| {
                    let t = *t;
                    view! {
                        button(
                            r#type="button",
                            class="flex flex-col items-center gap-1/2",
                            aria-pressed=move || (theme.get() == t).to_string(),
                            on:click=move |_| pick_theme(t),
                        ) {
                            span(class="swatch", data-palette=t.id(), data-chosen=move || (theme.get() == t).to_string()) {
                                span(class="ball") { i() i() i() }
                            }
                            span(class=move || if theme.get() == t { "text-xs font-medium text-text" } else { "text-xs text-muted" }) { (theme_name(t)) }
                        }
                    }
                }).collect::<Vec<_>>())
            }
        }
        div {
            span(class="label") { (tr("Mode")) }
            (crate::ui::segmented(
                [(Mode::System, tr("System"), "monitor"), (Mode::Light, tr("Light"), "sun"), (Mode::Dark, tr("Dark"), "moon")]
                    .into_iter()
                    .map(|(m, name, glyph)| crate::ui::Segment::new(m, view! { (icon(glyph, "h-4 w-4")) (name) }))
                    .collect(),
                move || Some(mode.get()),
                pick_mode,
                "",
                tr("Mode"),
            ))
        }
        // For the app on an iPhone's home screen (index.html): shown everywhere, since a page cannot tell for sure
        // where it will be opened from.
        div {
            span(class="label") { (tr("Top of the screen")) }
            (crate::ui::choice(
                vec![(ScreenTop::Automatic, tr("Automatic").to_owned()), (ScreenTop::Under, tr("Always under the app").to_owned())],
                move || Some(top.get()),
                pick_top,
                "",
                tr("Top of the screen"),
                tr("Top of the screen"),
            ))
            p(class="hint") {
                (tr("For the app on an iPhone's home screen, on this device. Automatic: the app goes under the status bar in a dark mode only. Always under the app: in a light mode too, to see how iOS draws the clock there. Close the app and open it again for a change to apply."))
            }
            (if crate::appearance::bar_drawn_by_ios() {
                view! {
                    p(class="hint text-text") {
                        (tr("On this device, iOS draws its status bar above the app, whatever is chosen here: nothing can go under the clock. Some versions of iOS do this to every home-screen app (since iOS 26.1)."))
                    }
                }
            } else {
                view! {}
            })
        }
    };
    card(tr("Appearance"), "", content)
}

/// The workspace's icon, in its card (the heads): added, changed or removed (`ui::picture_editor`). A picture is made
/// square, as a profile picture is.
fn space_icon(store: Store) -> View {
    let has_icon = create_selector(move || store.space.with(|s| s.icon.is_some()));
    let uploading = create_signal(false);
    let take = move |space: Space| store.apply(polybius_protocol::Event::SpaceUpdated(space));
    let on_picture = move |e: web_sys::Event| {
        let Some(file) = picked_file(&e) else { return };
        uploading.set(true);
        spawn_local(async move {
            let picture = square_picture(&file).await;
            match api::send_blob::<Space>("PUT", "/api/space/icon", &picture).await {
                Ok(space) => take(space),
                Err(e) => store.fail(e),
            }
            if uploading.is_alive() {
                uploading.set(false);
            }
        });
    };
    let remove = move || {
        spawn_local(async move {
            match api::delete::<Space>("/api/space/icon").await {
                Ok(space) => take(space),
                Err(e) => store.fail(e),
            }
        });
    };
    crate::ui::picture_editor(
        crate::ui::workspace_icon(store, "h-24 w-24", "h-12 w-12"),
        move || if has_icon.get() { tr("Change the icon").to_string() } else { tr("Add an icon").to_string() },
        move || has_icon.get(),
        move || uploading.get(),
        on_picture,
        remove,
    )
}

fn space_card(store: Store) -> View {
    let name = create_signal(store.space.with_untracked(|s| s.name.clone()));
    let invite_link = create_signal(None::<String>);
    let saved = create_selector(move || store.space.with(|s| s.name.clone()));
    let rename = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        let form = EditSpace { name: Some(name.get_clone()), ..EditSpace::default() };
        spawn_local(async move {
            match api::patch::<Space>("/api/space", &form).await {
                Ok(space) => store.apply(polybius_protocol::Event::SpaceUpdated(space)),
                Err(e) => store.fail(e),
            }
        });
    };
    // The branch a new repository starts on.
    let branch = create_signal(store.space.with_untracked(|s| s.default_branch.clone()));
    let saved_branch = create_selector(move || store.space.with(|s| s.default_branch.clone()));
    let set_branch = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        let form = EditSpace { default_branch: Some(branch.get_clone().trim().to_owned()), ..EditSpace::default() };
        spawn_local(async move {
            match api::patch::<Space>("/api/space", &form).await {
                Ok(space) => {
                    if branch.is_alive() {
                        branch.set(space.default_branch.clone());
                    }
                    store.apply(polybius_protocol::Event::SpaceUpdated(space));
                }
                Err(e) => store.fail(e),
            }
        });
    };
    let create_invite = move |_| {
        spawn_local(async move {
            match api::post::<Invite>("/api/invites", &()).await {
                Ok(invite) if invite_link.is_alive() => {
                    let origin = web_sys::window().and_then(|w| w.location().origin().ok()).unwrap_or_default();
                    invite_link.set(Some(format!("{origin}/?invite={}", invite.token)));
                }
                Ok(_) => {}
                Err(e) => store.fail(e),
            }
        });
    };
    let content = view! {
        form(class="identity", on:submit=rename) {
            (space_icon(store))
            div(class="identity-fields") {
                label(class="block") {
                    span(class="label") { (tr("Name")) }
                    div(class="flex items-center gap-1") {
                        input(class="field min-w-0 flex-1", maxlength="64", bind:value=name)
                        button(r#type="submit", class="btn btn-primary h-11", disabled=move || name.with(|n| saved.with(|s| n == s || n.trim().is_empty()))) { (tr("Rename")) }
                    }
                }
                p(class="hint") { (tr("Shown at the top of everyone's sidebar. A picture is cropped to a square; without one, a workspace icon shows.")) }
            }
        }
        div {
            span(class="label") { (tr("Default branch")) }
            p(class="hint") { (tr("The branch a new channel's repository starts on. Each repository keeps its own main branch: an imported project keeps the one it had.")) }
            form(class="flex items-center gap-1", on:submit=set_branch) {
                input(class="field min-w-0 flex-1", aria-label=tr("Default branch"), maxlength="100", autocapitalize="off", autocomplete="off", "spellcheck"="false", bind:value=branch)
                button(r#type="submit", class="btn btn-primary h-11", disabled=move || !branch.with(|b| saved_branch.with(|s| b.trim() != s && !b.trim().is_empty()))) { (tr("Save")) }
            }
        }
        div {
            span(class="label") { (tr("Invite someone")) }
            div(class="flex flex-wrap items-center gap-1") {
                button(r#type="button", class="btn btn-glass", on:click=create_invite) { (icon("link", "h-[18px] w-[18px]")) (tr("Create an invite link")) }
            }
            (match invite_link.get_clone() {
                Some(link) => {
                    let copied = link.clone();
                    view! {
                        div(class="mt-1 flex items-center gap-1") {
                            input(
                                class="field min-w-0 flex-1 text-sm",
                                readonly=true,
                                value=link,
                                on:focus=|e: web_sys::FocusEvent| {
                                    if let Some(input) = e.target().and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok()) {
                                        input.select();
                                    }
                                },
                            )
                            button(
                                r#type="button",
                                class="btn btn-glass h-11 shrink-0",
                                on:click=move |_| crate::code::copy(store, copied.clone(), tr("The invite link is copied.")),
                            ) { (icon("copy", "h-[18px] w-[18px]")) (tr("Copy")) }
                        }
                    }
                }
                None => view! {},
            })
            p(class="hint") { (tr("A link creates one account and expires after seven days. A newcomer joins no channel: add them to the channels they need.")) }
        }
    };
    card(tr("Workspace"), tr("Only the heads see this."), content)
}

/// The server's backups (admins): where they go, how many are kept, the last ones, and one made now.
fn backups_card(store: Store) -> View {
    let info = create_signal(None::<Backups>);
    let folder = create_signal(String::new());
    let keep = create_signal(String::new());
    let busy = create_signal(false);
    let show = move |backups: Backups| {
        folder.set(backups.folder.clone().unwrap_or_default());
        keep.set(backups.keep.to_string());
        info.set(Some(backups));
    };
    spawn_local(async move {
        match api::get::<Backups>("/api/backups").await {
            Ok(backups) if info.is_alive() => show(backups),
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
    let save = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        let form = EditBackups { folder: Some(folder.get_clone()), keep: keep.with(|k| k.trim().parse().ok()) };
        spawn_local(async move {
            match api::put::<Backups>("/api/backups", &form).await {
                Ok(backups) if info.is_alive() => show(backups),
                Ok(_) => {}
                Err(e) => store.fail(e),
            }
        });
    };
    let back_up_now = move |_| {
        busy.set(true);
        spawn_local(async move {
            let made = api::post::<Backup>("/api/backups", &()).await;
            let listed = api::get::<Backups>("/api/backups").await;
            if !info.is_alive() {
                return;
            }
            busy.set(false);
            if let Err(e) = made {
                store.fail(e);
            }
            if let Ok(backups) = listed {
                show(backups);
            }
        });
    };
    let changed = move || {
        info.with(|i| {
            i.as_ref().is_some_and(|i| {
                folder.with(|f| f.trim() != i.folder.as_deref().unwrap_or_default())
                    || keep.with(|k| k.trim() != i.keep.to_string())
            })
        })
    };
    let listing = move || match info.get_clone() {
        None => view! { p(class="hint") { (tr("Looking…")) } },
        Some(backups) => {
            let problem = backups
                .problem
                .clone()
                .map(|p| view! { p(class="merge-note conflict") { (icon("danger-triangle", "h-4 w-4 shrink-0")) (p) } })
                .unwrap_or_default();
            let rows = backups
                .backups
                .iter()
                .take(5)
                .map(|b| {
                    let when = format!("{} {}", crate::time::day(b.made_at), crate::time::clock(b.made_at));
                    let size = crate::attachments::size_text(b.size);
                    view! {
                        li(class="flex items-center justify-between gap-1 py-1/2 text-sm") {
                            span { (when) }
                            span(class="text-faint") { (size) }
                        }
                    }
                })
                .collect::<Vec<_>>();
            let summary = match (&backups.folder, backups.backups.len()) {
                (None, _) => tr("No backups: choose a folder for them.").to_owned(),
                (Some(_), 0) => tr("None yet.").to_owned(),
                (Some(_), n) => plural(n, "{n} backup.", "{n} backups, the latest first."),
            };
            view! {
                (problem)
                p(class="text-sm text-muted") { (summary) }
                ul(class="divide-y divide-border") { (rows) }
            }
        }
    };
    let content = view! {
        form(class="space-y-1", on:submit=save) {
            p(class="hint") { (tr("A copy of the whole workspace, once a day: its conversations, files and repositories. Unchanged files are shared between copies, so each takes little room. A full path on the server, to a folder of Polybius's own, empty at first (polybius in your backups' folder, say); leave it empty for no backups.")) }
            label(class="block") {
                span(class="label") { (tr("Folder")) }
                input(class="field", placeholder="/var/backups/polybius", bind:value=folder)
            }
            div(class="flex items-end gap-1") {
                label(class="block w-28") {
                    span(class="label") { (tr("Keep")) }
                    input(class="field", r#type="number", min="1", max="365", bind:value=keep)
                }
                button(r#type="submit", class="btn btn-primary h-11", disabled=move || !changed()) { (tr("Save")) }
            }
        }
        div(class="space-y-1") {
            (listing)
            button(
                r#type="button",
                class="btn btn-glass",
                disabled=move || busy.get() || info.with(|i| i.as_ref().is_none_or(|i| i.folder.is_none())),
                on:click=back_up_now,
            ) {
                (icon("archive-down-minimalistic", "h-[18px] w-[18px]"))
                (move || if busy.get() { tr("Backing up…") } else { tr("Back up now") })
            }
        }
    };
    card(tr("Backups"), "", content)
}

/// Where the archive is (admins): the folder of Polybius's own that files and folders taken out of the channels'
/// repositories are kept in.
fn archive_card(store: Store) -> View {
    let info = create_signal(None::<ArchiveFolder>);
    let folder = create_signal(String::new());
    let show = move |got: ArchiveFolder| {
        folder.set(got.folder.clone().unwrap_or_default());
        info.set(Some(got));
    };
    spawn_local(async move {
        match api::get::<ArchiveFolder>("/api/archive-folder").await {
            Ok(got) if info.is_alive() => show(got),
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
    let save = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        let form = ArchiveFolder { folder: Some(folder.get_clone()) };
        spawn_local(async move {
            match api::put::<ArchiveFolder>("/api/archive-folder", &form).await {
                Ok(got) if info.is_alive() => show(got),
                Ok(_) => {}
                Err(e) => store.fail(e),
            }
        });
    };
    let changed = move || {
        info.with(|i| i.as_ref().is_some_and(|i| folder.with(|f| f.trim() != i.folder.as_deref().unwrap_or_default())))
    };
    let content = view! {
        form(class="space-y-1", on:submit=save) {
            p(class="hint") { (tr("Where files and folders archived from a channel's repository are kept, outside the workspace: by workspace, channel and moment, each with who archived it. A full path on the server, to a folder of Polybius's own, empty at first (polybius in your archives' folder, say); leave it empty for no archive.")) }
            div(class="flex items-end gap-1") {
                label(class="block min-w-0 flex-1") {
                    span(class="label") { (tr("Folder")) }
                    input(class="field", placeholder="/archive/polybius", bind:value=folder)
                }
                button(r#type="submit", class="btn btn-primary h-11", disabled=move || !changed()) { (tr("Save")) }
            }
        }
    };
    card(tr("Archive"), "", content)
}

/// An agent's setup, in its row of the Agents card (heads; signing it in to its harness's account, admins): the
/// harness it works through (Polybius's own, with a model of an API: its provider, its key and its model, set up here;
/// or Claude Code, Codex or Antigravity, with its maker's account), the model it answers with and how hard it thinks,
/// and whether it can work in the workspace.
pub(crate) fn agent_setup(store: Store, id: polybius_protocol::Id, harness: Signal<Option<String>>) -> View {
    let path = move |rest: &str| format!("/api/agents/{id}/{rest}");
    let info = create_signal(None::<AgentSetup>);
    let model_text = create_signal(String::new());
    // Through an API: the models its provider lists (for the provider as it was set up when asked last), offered as the
    // model is typed, and those its harness cannot speak with yet, shown apart; its address and its key, as typed.
    let listed = create_signal(Vec::<polybius_protocol::Choice>::new());
    let unspoken = create_signal(Vec::<polybius_protocol::UnspokenModel>::new());
    let listed_for = create_signal(None::<String>);
    let listing_problem = create_signal(None::<String>);
    let url_text = create_signal(String::new());
    let key_text = create_signal(String::new());
    // Signing in: the account's page once it is given (with Codex's code to enter there), the code pasted from it, and
    // whether a step is on its way.
    let page = create_signal(None::<AgentSignIn>);
    let code = create_signal(String::new());
    let busy = create_signal(false);
    let start = move |_| {
        busy.set(true);
        spawn_local(async move {
            let started = api::post::<AgentSignIn>(&path("sign-in"), &()).await;
            if !busy.is_alive() {
                return;
            }
            busy.set(false);
            match started {
                Ok(sign_in) => {
                    code.set(String::new());
                    page.set(Some(sign_in));
                }
                Err(e) => store.fail(e),
            }
        });
    };
    let finish = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        let form = AgentCode { code: code.get_clone() };
        busy.set(true);
        spawn_local(async move {
            let finished = api::post::<AgentSetup>(&path("sign-in/code"), &form).await;
            if !busy.is_alive() {
                return;
            }
            busy.set(false);
            match finished {
                Ok(setup) => {
                    page.set(None);
                    code.set(String::new());
                    info.set(Some(setup));
                }
                Err(e) => store.fail(e),
            }
        });
    };
    let cancel = move |_| {
        page.set(None);
        spawn_local(async move {
            let _ = api::delete::<()>(&path("sign-in")).await;
        });
    };
    let sign_out = move |_| {
        busy.set(true);
        spawn_local(async move {
            let done = api::post::<AgentSetup>(&path("sign-out"), &()).await;
            if !busy.is_alive() {
                return;
            }
            busy.set(false);
            match done {
                Ok(setup) => info.set(Some(setup)),
                Err(e) => store.fail(e),
            }
        });
    };
    // (The account's name, as the setup says it for every agent that signs in: Claude's, ChatGPT's for Codex, Google's
    // for Antigravity.)
    let account = move || info.with(|i| i.as_ref().and_then(|i| i.account.clone())).unwrap_or_default();
    let signing = move || match page.get_clone() {
        // Codex: a code to enter on OpenAI's page, then Finish once it is.
        Some(AgentSignIn { url, code: Some(given) }) => view! {
            form(class="space-y-1", on:submit=finish) {
                p(class="text-sm") { (tr("Open OpenAI's page, sign in with the ChatGPT account this agent is to use, and enter this code there; then finish here.")) }
                p(class="text-lg font-semibold tracking-widest select-all") { (given) }
                div(class="flex flex-wrap items-center gap-1/2") {
                    a(class="btn btn-glass w-fit", href=url, target="_blank", rel="noopener") {
                        (icon("square-arrow-right-up", "h-[18px] w-[18px]")) (tr("Open OpenAI's page"))
                    }
                    button(r#type="submit", class="btn btn-primary", disabled=move || busy.get()) {
                        (move || if busy.get() { tr("Signing in…") } else { tr("Finish") })
                    }
                    button(r#type="button", class="btn", on:click=cancel) { (tr("Cancel")) }
                }
            }
        },
        Some(AgentSignIn { url, code: None }) => {
            let name = account();
            let how = trf("Sign in on {account}'s page with the account this agent is to use; it then gives a code to paste here.", &[("account", &name)]);
            let open = trf("Open {account}'s page", &[("account", &name)]);
            view! {
                form(class="space-y-1", on:submit=finish) {
                    p(class="text-sm") { (how) }
                    a(class="btn btn-glass w-fit", href=url, target="_blank", rel="noopener") {
                        (icon("square-arrow-right-up", "h-[18px] w-[18px]")) (open)
                    }
                    div(class="flex items-end gap-1/2") {
                        label(class="block min-w-0 flex-1") {
                            span(class="label") { (tr("Code")) }
                            input(class="field", autocomplete="off", bind:value=code)
                        }
                        button(r#type="submit", class="btn btn-primary h-11", disabled=move || busy.get() || code.with(|c| c.trim().is_empty())) {
                            (move || if busy.get() { tr("Signing in…") } else { tr("Finish") })
                        }
                        button(r#type="button", class="btn h-11", on:click=cancel) { (tr("Cancel")) }
                    }
                }
            }
        }
        None => view! {},
    };
    spawn_local(async move {
        match api::get::<AgentSetup>(&path("setup")).await {
            Ok(setup) if info.is_alive() => {
                model_text.set(setup.model.clone().unwrap_or_default());
                url_text.set(setup.provider_url.clone().unwrap_or_default());
                if harness.is_alive() {
                    harness.set(Some(setup.harness.clone()));
                }
                info.set(Some(setup));
            }
            // No agent in this workspace: the card says so.
            Ok(_) | Err(_) => {}
        }
    });
    let choose = move |form: EditAgent| {
        let switched_harness = form.harness.is_some();
        if switched_harness {
            page.set(None);
            code.set(String::new());
        }
        spawn_local(async move {
            match api::put::<AgentSetup>(&path("setup"), &form).await {
                Ok(setup) if info.is_alive() => {
                    model_text.set(setup.model.clone().unwrap_or_default());
                    url_text.set(setup.provider_url.clone().unwrap_or_default());
                    key_text.set(String::new());
                    if switched_harness {
                        page.set(None);
                        code.set(String::new());
                    }
                    if harness.is_alive() {
                        harness.set(Some(setup.harness.clone()));
                    }
                    info.set(Some(setup));
                }
                Ok(_) => {}
                Err(e) => store.fail(e),
            }
        });
    };
    // One segment per choice (a menu on a phone), the current one chosen; `make` says what choosing one changes.
    let chips = move |choices: Vec<polybius_protocol::Choice>,
                      current: Option<String>,
                      make: fn(String) -> EditAgent,
                      name: &'static str| {
        // (Each choice's name is the server's, in the language shown when it is one of Polybius's phrases.)
        let options = choices.into_iter().map(|choice| (choice.id, crate::i18n::server(&choice.label))).collect();
        crate::ui::choice(options, move || current.clone(), move |id| choose(make(id)), "", name, name)
    };
    let body = move || match info.get_clone() {
        None => {
            view! { p(class="text-sm text-muted") { (tr("No agent is set up in this workspace (POLYBIUS_AGENT on the server).")) } }
        }
        Some(setup) => {
            let (name, username, backend) = (&setup.name, &setup.username, &setup.backend);
            let status = match &setup.problem {
                None => trf(
                    "{name} (@{username}) answers through {backend}, and works in the workspace when asked.",
                    &[("name", name), ("username", username), ("backend", backend)],
                ),
                // (The problem is the server's, in its words.)
                Some(problem) => trf(
                    "{name} (@{username}) answers through {backend}, and only talks: {problem}.",
                    &[("name", name), ("username", username), ("backend", backend), ("problem", problem)],
                ),
            };
            let through_api = setup.harness == "polybius";
            let lists_models =
                (through_api && setup.provider_kind.is_some()) || (setup.harness == "antigravity" && setup.signed_in);
            // Its provider's or harness's models, asked once for each setup.
            let set_up = format!(
                "{}|{}|{}|{}|{}",
                setup.harness,
                setup.signed_in,
                setup.provider_kind.as_deref().unwrap_or_default(),
                setup.provider_url.as_deref().unwrap_or_default(),
                setup.key_hint.as_deref().unwrap_or_default()
            );
            if lists_models && listed_for.get_clone_untracked().as_ref() != Some(&set_up) {
                listed_for.set(Some(set_up.clone()));
                listed.set(Vec::new());
                unspoken.set(Vec::new());
                listing_problem.set(None);
                spawn_local(async move {
                    let answer = api::get::<polybius_protocol::ProviderModels>(&path("models")).await;
                    if !listed.is_alive() || listed_for.get_clone_untracked().as_deref() != Some(set_up.as_str()) {
                        return;
                    }
                    match answer {
                        Ok(models) => {
                            listed.set(models.models);
                            unspoken.set(models.unspoken);
                            listing_problem.set(models.problem);
                        }
                        Err(e) => store.fail(e),
                    }
                });
            } else if !lists_models && listed_for.get_clone_untracked().is_some() {
                listed_for.set(None);
                listed.set(Vec::new());
                unspoken.set(Vec::new());
                listing_problem.set(None);
            }
            let models = if setup.models.is_empty() {
                // Any model the backend (or the provider) knows, written out; a provider's own are offered as one types.
                let offered = move || {
                    listed.get_clone().into_iter().map(|m| view! { option(value=m.id) { (m.label) } }).collect::<Vec<_>>()
                };
                // (Its provider's models that are not offered, each with why: the APIs they speak, none of them one
                // Polybius's harness speaks yet.)
                let spoken = move || {
                    let models = unspoken.get_clone();
                    if !through_api || models.is_empty() {
                        return view! {};
                    }
                    let each: Vec<String> = models
                        .iter()
                        .map(|m| trf("{model} (not yet spoken: {apis})", &[("model", &m.label), ("apis", &m.apis.join(", "))]))
                        .collect();
                    let said = trf(
                        "Not offered, as Polybius's harness does not speak their APIs yet: {models}.",
                        &[("models", &each.join(", "))],
                    );
                    view! { p(class="hint") { (said) } }
                };
                let problem = move || match listing_problem.get_clone() {
                    Some(problem) if lists_models => {
                        // (The problem is the server's, in its words.)
                        let said = trf("Its models could not be listed: {problem}.", &[("problem", &problem)]);
                        view! { p(class="hint") { (said) } }
                    }
                    _ => view! {},
                };
                view! {
                    form(class="flex items-end gap-1/2", on:submit=move |e: web_sys::SubmitEvent| {
                        e.prevent_default();
                        choose(EditAgent { model: Some(model_text.get_clone()), ..EditAgent::default() });
                    }) {
                        label(class="block min-w-0 flex-1") {
                            input(class="field", placeholder=tr("The model's name…"), list="agent-models", autocomplete="off", bind:value=model_text)
                            datalist(id="agent-models") { (offered) }
                        }
                        button(r#type="submit", class="btn btn-primary h-11") { (tr("Use this model")) }
                    }
                    (problem)
                    (spoken)
                }
            } else {
                let list = chips(
                    setup.models.clone(),
                    setup.model.clone(),
                    |id| EditAgent { model: Some(id), ..EditAgent::default() },
                    tr("Model"),
                );
                view! { div(class="flex flex-wrap gap-1/2") { (list) } }
            };
            // (A model or an effort chosen that its account no longer offers: the server says so, in its words.)
            let outdated = match setup.outdated.clone() {
                Some(said) => view! { p(class="hint") { (crate::i18n::said(&said)) } },
                None => view! {},
            };
            // The harnesses it can work through: Polybius's own, with an API; Claude Code, Codex and Antigravity, with their
            // makers' accounts.
            let harnesses = if setup.harnesses.is_empty() {
                view! {}
            } else {
                let choices = setup
                    .harnesses
                    .iter()
                    .map(|h| polybius_protocol::Choice { id: h.id.clone(), label: harness_label(&h.id, &h.label) })
                    .collect();
                let list = chips(
                    choices,
                    Some(setup.harness.clone()),
                    |id| EditAgent { harness: Some(id), ..EditAgent::default() },
                    tr("Harness"),
                );
                view! {
                    div {
                        span(class="label") { (tr("Harness")) }
                        div(class="flex flex-wrap items-center gap-1/2") { (list) }
                        p(class="hint") { (tr("What it works through on the server: Polybius's own harness, with a model of an API (its provider, key and model, set up here); Claude Code, with its Claude subscription; Codex, with its ChatGPT account; or Antigravity, with its Google account.")) }
                    }
                }
            };
            // Through an API, its own provider: the kind, its address (for a kind without one of its own), its key.
            let provider = if through_api {
                let kinds = setup
                    .provider_kinds
                    .iter()
                    .map(|k| polybius_protocol::Choice { id: k.id.clone(), label: k.label.clone() })
                    .collect();
                let list = chips(
                    kinds,
                    setup.provider_kind.clone(),
                    |id| EditAgent { provider_kind: Some(id), ..EditAgent::default() },
                    tr("Provider"),
                );
                let kind = setup.provider_kinds.iter().find(|k| Some(&k.id) == setup.provider_kind.as_ref()).cloned();
                let own_address = kind.as_ref().is_some_and(|k| k.url.is_none() || k.url != setup.provider_url);
                let address = if own_address {
                    view! {
                        form(class="flex items-end gap-1/2", on:submit=move |e: web_sys::SubmitEvent| {
                            e.prevent_default();
                            choose(EditAgent { provider_url: Some(url_text.get_clone()), ..EditAgent::default() });
                        }) {
                            label(class="block min-w-0 flex-1") {
                                span(class="label") { (tr("Address")) }
                                input(class="field", placeholder="https://…/v1", autocomplete="off", bind:value=url_text)
                            }
                            button(r#type="submit", class="btn h-11") { (tr("Save")) }
                        }
                    }
                } else {
                    view! {}
                };
                let key = if kind.is_some() {
                    let placeholder = match &setup.key_hint {
                        Some(hint) => trf("Its key is set ({hint}): paste another to change it", &[("hint", hint)]),
                        None => tr("Its API key…").to_owned(),
                    };
                    view! {
                        form(class="flex items-end gap-1/2", on:submit=move |e: web_sys::SubmitEvent| {
                            e.prevent_default();
                            choose(EditAgent { key: Some(key_text.get_clone()), ..EditAgent::default() });
                        }) {
                            label(class="block min-w-0 flex-1") {
                                span(class="label") { (tr("API key")) }
                                input(class="field", r#type="password", placeholder=placeholder, autocomplete="off", bind:value=key_text)
                            }
                            button(r#type="submit", class="btn btn-primary h-11", disabled=move || key_text.with(|k| k.trim().is_empty())) { (tr("Save")) }
                        }
                    }
                } else {
                    view! {}
                };
                view! {
                    div(class="space-y-1") {
                        div {
                            span(class="label") { (tr("Provider")) }
                            div(class="flex flex-wrap gap-1/2") { (list) }
                        }
                        (address)
                        (key)
                        p(class="hint") { (tr("Its key is sealed on the server and never shown again. Its harness reaches the provider through Polybius: the key never enters its container.")) }
                    }
                }
            } else {
                view! {}
            };
            let efforts = if setup.efforts.is_empty() {
                view! {}
            } else {
                let list = chips(
                    setup.efforts.clone(),
                    setup.effort.clone(),
                    |id| EditAgent { effort: Some(id), ..EditAgent::default() },
                    tr("Intelligence"),
                );
                view! {
                    div {
                        span(class="label") { (tr("Intelligence")) }
                        div(class="flex flex-wrap gap-1/2") { (list) }
                        p(class="hint") { (tr("How hard it thinks before it answers or acts: more is slower, and better at hard problems.")) }
                    }
                }
            };
            // (Its harness's account (Claude, ChatGPT, Google) is the server's: an admin signs it in or out.)
            let account = if !store.may_untracked(Act::SignInAgent) {
                view! {}
            } else if setup.can_sign_in {
                view! {
                    div(class="space-y-1") {
                        (if page.with(Option::is_none) {
                            view! {
                                button(r#type="button", class="btn btn-primary w-fit", disabled=move || busy.get(), on:click=start) {
                                    (icon("login-3", "h-[18px] w-[18px]"))
                                    (move || if busy.get() {
                                        trf("Opening {account}'s page…", &[("account", &account())])
                                    } else {
                                        trf("Sign in to {account}", &[("account", &account())])
                                    })
                                }
                            }
                        } else {
                            view! {}
                        })
                        (signing)
                    }
                }
            } else if setup.signed_in && setup.account.is_some() {
                let signed = trf("Signed in to {account} on its own.", &[("account", &account())]);
                let out = setup.can_sign_out;
                view! {
                    div(class="flex flex-wrap items-center gap-1/2") {
                        span(class="text-sm text-muted") { (signed) }
                        (if out {
                            view! { button(r#type="button", class="btn btn-small", disabled=move || busy.get(), on:click=sign_out) { (tr("Sign out")) } }
                        } else {
                            view! {}
                        })
                    }
                }
            } else {
                view! {}
            };
            view! {
                p(class="text-sm text-muted") { (status) }
                (account)
                (harnesses)
                (provider)
                div {
                    span(class="label") { (tr("Model")) }
                    (models)
                    (outdated)
                }
                (efforts)
            }
        }
    };
    view! { div(class="space-y-2") { (body) } }
}

/// A harness an agent can work through, as people read it (`label`, the server's, for one this version does not name).
pub fn harness_label(id: &str, label: &str) -> String {
    match id {
        "polybius" => tr("Polybius (an API)").to_owned(),
        "claude-code" => tr("Claude Code (a subscription)").to_owned(),
        "codex" => tr("Codex (a ChatGPT account)").to_owned(),
        "antigravity" => tr("Antigravity (a Google account)").to_owned(),
        _ => label.to_owned(),
    }
}

/// Where people open Polybius (admins): its address, and its port, which can change.
fn address_card(store: Store) -> View {
    let info = create_signal(None::<Address>);
    let port = create_signal(String::new());
    let moving = create_signal(false);
    spawn_local(async move {
        match api::get::<Address>("/api/address").await {
            Ok(address) if info.is_alive() => {
                port.set(address.port.to_string());
                info.set(Some(address));
            }
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
    let save = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        let Ok(number) = port.with(|p| p.trim().parse::<u16>()) else {
            store.fail(api::ApiError::new(400, tr("A port is a number from 1 to 65535.")));
            return;
        };
        moving.set(true);
        spawn_local(async move {
            match api::put::<Address>("/api/address", &EditAddress { port: number }).await {
                // Polybius is elsewhere now: the page follows, still signed in (the answer gave this session's cookie
                // under the name the new address gives it, `address::edit`).
                Ok(address) => {
                    if let Some(window) = web_sys::window() {
                        let _ = window.location().replace(&address.url);
                    }
                }
                Err(e) => {
                    if moving.is_alive() {
                        moving.set(false);
                    }
                    store.fail(e);
                }
            }
        });
    };
    let changed = move || info.with(|i| i.as_ref().is_some_and(|i| port.with(|p| p.trim() != i.port.to_string())));
    let address = move || info.with(|i| i.as_ref().map(|i| i.url.clone()).unwrap_or_default());
    let how = move || {
        info.with(|i| match i {
            Some(i) if i.through_tailscale => tr("Tailscale serves Polybius on this port, over HTTPS, to the team's devices."),
            Some(_) => tr("Polybius listens on this port itself."),
            None => "",
        })
    };
    let (before, after) = around(tr("People open {address}"), "address");
    let content = view! {
        p(class="text-sm") {
            span(class="text-muted") { (before) }
            span(class="font-medium break-all") { (address) }
            span(class="text-muted") { (after) }
        }
        form(class="flex items-end gap-1", on:submit=save) {
            label(class="block w-32") {
                span(class="label") { (tr("Port")) }
                input(class="field", r#type="number", min="1", max="65535", bind:value=port)
            }
            button(r#type="submit", class="btn btn-primary h-11", disabled=move || moving.get() || !changed()) {
                (if moving.get() { tr("Moving…") } else { tr("Move") })
            }
        }
        p(class="hint") { (how) " " (tr("Moving it moves everyone: open links and installed apps then need the new address.")) }
    };
    card(tr("Address"), "", content)
}

/// What the server's part of the settings is for: whoever may do one of them sees it.
pub(crate) const SERVER_ACTS: [Act; 12] = [
    Act::Update,
    Act::CreateWorkspace,
    Act::GrantAdmin,
    Act::SetBackups,
    Act::SetArchive,
    Act::CleanBuilds,
    Act::SetTranscription,
    Act::SetTools,
    Act::SetAgentsAtOnce,
    Act::SetAddress,
    Act::GiveAgentServerAccess,
    Act::UseTerminal,
];

/// The server's part of the settings, its title over the cards one may use (`powers`: whether one may do each of
/// `SERVER_ACTS`); nothing if none.
pub(crate) fn server_section(store: Store, powers: &[bool]) -> View {
    let may = |act: Act| SERVER_ACTS.iter().position(|a| *a == act).is_some_and(|i| powers.get(i) == Some(&true));
    if !powers.iter().any(|on| *on) {
        return view! {};
    }
    let shown = |on: bool, card: &dyn Fn() -> View| if on { card() } else { view! {} };
    let updates = shown(may(Act::Update), &|| {
        let card = crate::updates::updates_card(store);
        view! { div(id=crate::updates::UPDATES, class="scroll-mt-[calc(var(--header-height,64px)+var(--space))]") { (card) } }
    });
    let cards = vec![
        updates,
        shown(may(Act::CreateWorkspace), &|| crate::workspaces::workspaces_card(store)),
        shown(may(Act::GrantAdmin), &|| crate::manage::admins_card(store)),
        shown(may(Act::SetBackups), &|| backups_card(store)),
        shown(may(Act::SetArchive), &|| archive_card(store)),
        shown(may(Act::CleanBuilds), &|| crate::builds::builds_card(store)),
        shown(may(Act::SetTranscription), &|| crate::transcription::transcription_card(store)),
        shown(may(Act::SetTools), &|| crate::tools::tools_card(store)),
        shown(may(Act::SetAgentsAtOnce), &|| crate::places::places_card(store)),
        shown(may(Act::SetAddress), &|| address_card(store)),
        shown(may(Act::GiveAgentServerAccess), &|| crate::manage::agents_server_card(store)),
        shown(may(Act::UseTerminal), &|| crate::error_log::error_log_card(store)),
    ];
    view! { (cards) }
}

/// Whether the person may do something in the server's settings (shown in the Server view, `server.rs`).
pub(crate) fn has_server_settings(store: Store) -> bool {
    SERVER_ACTS.iter().any(|act| store.may(*act))
}

/// What the workspace's settings are for: whoever may do one of them (a head) sees them, and their gear.
const WORKSPACE_ACTS: [Act; 5] = [Act::EditWorkspace, Act::SetMirror, Act::ManageAgent, Act::SeeParties, Act::SeeArchived];

/// Whether the person sees the workspace's settings (a head).
pub(crate) fn has_workspace_settings(store: Store) -> bool {
    WORKSPACE_ACTS.iter().any(|act| store.may(*act))
}

/// The workspace's gear, at the end of its pill at the top of the sidebar, always shown: for whoever sees its settings
/// (a head), as one's own gear ends one's own pill at the bottom. It opens them (cross-faded, unless the sidebar slides
/// away over them on a phone), and closes them when pressed again.
pub fn workspace_button(store: Store) -> View {
    let has = create_selector(move || has_workspace_settings(store));
    let current = create_selector(move || store.screen.get() == Screen::WorkspaceSettings);
    // (Pressed again while they show, it closes them, back to the conversation.)
    let open = move |_| {
        if store.sidebar_open.get_untracked() {
            store.screen.set(Screen::WorkspaceSettings);
            store.sidebar_open.set(false);
        } else if store.screen.get_untracked() == Screen::WorkspaceSettings {
            crate::ui::cross_fade(move || store.screen.set(Screen::Chat));
        } else {
            crate::ui::cross_fade(move || store.screen.set(Screen::WorkspaceSettings));
        }
    };
    view! {
        (if has.get() {
            view! {
                button(
                    r#type="button",
                    class="btn btn-icon side-action settings-button workspace-gear",
                    aria-label=tr("Workspace settings"),
                    title=tr("Workspace settings"),
                    aria-pressed=move || current.get().to_string(),
                    on:click=open,
                ) {
                    (icon("settings-minimalistic", "h-5 w-5"))
                }
            }
        } else {
            view! {}
        })
    }
}

/// The workspace's settings, its heads': the workspace itself, how its code is published, its agents, its people and
/// its archived channels, each for whoever may change it.
#[component]
pub fn WorkspaceSettings() -> View {
    let store = use_context::<Store>();
    // Built once here, where nothing is tracked: a card read inside the view would be rebuilt whenever what it read
    // changed (the space), losing what is being typed in it.
    let may = move |act| store.may_untracked(act);
    let shown = |on: bool, card: &dyn Fn() -> View| if on { card() } else { view! {} };
    let cards = vec![
        shown(may(Act::EditWorkspace), &|| space_card(store)),
        shown(may(Act::SetMirror), &|| crate::mirror::workspace_card(store)),
        shown(may(Act::EditWorkspace), &|| crate::instructions::workspace_card(store)),
        shown(may(Act::SeeParties) || may(Act::ManageAgent), &|| crate::manage::parties_card(store)),
        shown(may(Act::SeeArchived), &|| crate::archive::archived_card(store)),
    ];
    view! {
        section(class="settings-page relative h-full") {
            header(class="main-head absolute inset-x-0 top-0 z-30 pl-[var(--edge-left,var(--space))] pr-[var(--edge-right,var(--space))] pb-1/3", data-size-var="--header-height", data-size-var-on=".main-area") {
                div(class="mx-auto flex h-[var(--entry-height)] w-full max-w-2xl items-center gap-1") {
                    h1(class="flex-1 pl-1/3 text-xl font-semibold tracking-tight") { (tr("Workspace settings")) }
                    button(r#type="button", class="btn btn-glass", on:click=move |_| crate::ui::cross_fade(move || store.screen.set(Screen::Chat))) {
                        (icon("close-circle", "h-[18px] w-[18px]")) (tr("Close"))
                    }
                }
            }
            div(
                class="glass-page absolute inset-0 overflow-y-auto overflow-x-hidden overscroll-contain pl-[var(--edge-left,var(--space))] pr-[var(--edge-right,var(--space))]",
                style="padding-top: calc(var(--header-height, 64px) + var(--blur-distance)); padding-bottom: calc(var(--stage-foot, var(--composer-height, 90px)) + var(--blur-distance));",
            ) {
                div(class="mx-auto w-full max-w-2xl space-y-[var(--space)]") { (cards) }
            }
        }
    }
}

#[component]
pub fn Settings() -> View {
    let store = use_context::<Store>();
    let sign_out = move |_| {
        spawn_local(async move {
            let _ = api::delete::<()>("/api/session").await;
            // A fresh page drops everything the signed-in person had loaded, the live connection included.
            if let Some(window) = web_sys::window() {
                let _ = window.location().reload();
            }
        });
    };
    // Every device of theirs, this one too: each asks them to sign in again, and gets no notification until it has.
    let sign_out_everywhere = move |_| {
        let confirmed = crate::ui::confirm(tr(
            "Sign out of every device, this one too? Each will ask you to sign in again, and get no notification until it has.",
        ));
        if !confirmed {
            return;
        }
        spawn_local(async move {
            match api::delete::<()>("/api/sessions").await {
                Ok(()) => {
                    if let Some(window) = web_sys::window() {
                        let _ = window.location().reload();
                    }
                }
                Err(e) => store.fail(e),
            }
        });
    };
    // Built once here, where nothing is tracked: a card read inside the view would be rebuilt whenever what it read
    // changed (the profile), losing what is being typed in it.
    let profile_card = profile(store);
    let commits = crate::commits::commits_card(store);
    let appearance = appearance_card();
    let keyboard = crate::keyboard::keyboard_card();
    let suggestions = crate::suggestions::own_card(store);
    let devices = crate::devices::devices_card(store);
    let notifications = notifications_card(store);
    let passkeys_card = crate::passkeys::passkeys_card(store);
    // One's own settings only: the workspace's are on a page of their own (`WorkspaceSettings`), the server's in the
    // Server view, a channel's in its dialog.
    // One's handle, as it reads in a message: kept current when the username changes.
    let handle = move || store.me.with(|m| m.as_ref().map(|u| format!("@{}", u.username)).unwrap_or_default());
    let (signed_before, signed_after) = around(tr("Signed in as {handle}"), "handle");

    // (Nothing in it is selected by a long press or a drag but what is typed in its fields: `.settings-page`.)
    view! {
        section(class="settings-page relative h-full") {
            header(class="main-head absolute inset-x-0 top-0 z-30 pl-[var(--edge-left,var(--space))] pr-[var(--edge-right,var(--space))] pb-1/3", data-size-var="--header-height", data-size-var-on=".main-area") {
                div(class="mx-auto flex h-[var(--entry-height)] w-full max-w-2xl items-center gap-1") {
                    h1(class="flex-1 pl-1/3 text-xl font-semibold tracking-tight") { (tr("Settings")) }
                    button(r#type="button", class="btn btn-glass", on:click=move |_| crate::ui::cross_fade(move || store.screen.set(Screen::Chat))) {
                        (icon("close-circle", "h-[18px] w-[18px]")) (tr("Close"))
                    }
                }
            }
            // (A page of glass panes that scroll: theirs is glass without a blur of its own, `.glass-page`.)
            div(
                class="glass-page absolute inset-0 overflow-y-auto overflow-x-hidden overscroll-contain pl-[var(--edge-left,var(--space))] pr-[var(--edge-right,var(--space))]",
                style="padding-top: calc(var(--header-height, 64px) + var(--blur-distance)); padding-bottom: calc(var(--stage-foot, var(--composer-height, 90px)) + var(--blur-distance));",
            ) {
                div(class="mx-auto w-full max-w-2xl space-y-[var(--space)]") {
                    (profile_card)
                    (commits)
                    (appearance)
                    (keyboard)
                    (suggestions)
                    (devices)
                    (notifications)
                    (passkeys_card)
                    section(class="glass pane flex items-center justify-between gap-1 p-2 sm:p-2") {
                        div {
                            h2(class="text-lg font-semibold tracking-tight") { (tr("Account")) }
                            p(class="text-sm text-muted") {
                                (signed_before) span(class="whitespace-nowrap text-text") { (handle()) } (signed_after)
                            }
                        }
                        div(class="flex flex-wrap items-center justify-end gap-1") {
                            button(r#type="button", class="btn btn-glass", on:click=sign_out_everywhere) {
                                (icon("logout-3", "h-[18px] w-[18px]")) (tr("Sign out everywhere"))
                            }
                            button(r#type="button", class="btn btn-danger", on:click=sign_out) { (icon("logout-2", "h-[18px] w-[18px]")) (tr("Sign out")) }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_problem_with_a_bio_has_its_words() {
        // The protocol's sentences, each matched (a sentence it changes would show untranslated).
        for bio in ["x".repeat(301), "a\nb\nc\nd\ne\nf".to_owned(), "a\u{7}b".to_owned()] {
            let problem = polybius_protocol::clean_bio(&bio).unwrap_err();
            assert_eq!(known_bio_problem(problem), Some(problem), "{problem:?}");
        }
    }

    #[test]
    fn the_server_view_is_for_admins_and_those_they_grant_a_power() {
        // (Each act is the installation's, which only an admin holds or grants, and none is publishing, the one a head
        // shares: so a head who is no admin, and holds no power granted, never sees the Server pill. The protocol's
        // `the_installation_takes_a_power` checks the other half.)
        use polybius_protocol::access::Scope;
        for act in SERVER_ACTS.into_iter().chain([Act::WatchServer]) {
            assert_eq!(act.scope(), Scope::Installation, "{act:?}");
            assert_ne!(act, Act::AllowMirror);
        }
    }

    #[test]
    fn a_value_shown_apart_splits_its_sentence() {
        assert_eq!(around(tr("People open {address}"), "address"), ("People open ", ""));
        assert_eq!(around(tr("Signed in as {handle}"), "handle"), ("Signed in as ", ""));
    }
}
