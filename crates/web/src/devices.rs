//! A person's devices (the server's `devices.rs`): each browser they use Polybius in, with its kind (a phone, a laptop
//! or a desktop), its name, how it shows Polybius (its theme as a small ball, with the theme's name and mode) and
//! whether it is open: `Online now`, `Idle`, else `Last active 3 h ago`. Their profile lists them for anyone; the
//! settings list one's own, to rename, to say which kind each is (a browser cannot tell a laptop from a desktop, so a
//! computer starts as a laptop), or to forget (one forgotten comes back if it connects again). A device can be known by
//! several browsers (Safari and the home-screen app on one phone, which the server takes as one device): the settings
//! say which, and a device's menu merges it into another where the server missed it, or splits a browser off one it
//! took wrongly. The device the page runs on is marked "This device". Each list reads the devices again when the server
//! says they changed, when the person's presence changes, and every minute while it shows.

use gloo_timers::callback::Interval;
use polybius_protocol::{
    Appearance, Device, DeviceBrowser, EditDevice, Id, KnownDevice, MergeDevice, Mode, Presence, SplitDevice,
};
use sycamore::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{tr, trf},
    menu::{Choice, Look, menu},
    parties::{clock, device_icon, minutes_since, offset_at, short_span},
    store::Store,
    ui::icon,
};

/// A week, in minutes: from then on, when a device was last used is said by its date.
const WEEK_MINUTES: i64 = 7 * 24 * 60;

/// Whether a device is open, in words: `Online now`, `Idle`, else when it was last used (`Last active just now`, `Last
/// active 3 h ago`, from a week on its date, `Last active on 3 Nov`). `offset` is the time zone's offset, in minutes
/// behind UTC.
pub fn state_words(presence: Presence, last_active: i64, now: f64, offset: i64) -> String {
    match presence {
        Presence::Online => tr("Online now").to_owned(),
        Presence::Idle => tr("Idle").to_owned(),
        Presence::Offline => match minutes_since(now, last_active) {
            0 => tr("Last active just now").to_owned(),
            minutes if minutes < WEEK_MINUTES => trf("Last active {time} ago", &[("time", &short_span(minutes))]),
            _ => {
                #[allow(clippy::cast_possible_truncation)]
                let today = crate::profile::local_day(now as i64, offset);
                let day = crate::profile::local_day(last_active, offset);
                trf("Last active on {day}", &[("day", &crate::profile::date_words(day, today))])
            }
        },
    }
}

/// How a device shows Polybius, in words: its theme's name and its mode, as chosen there (`Clay · Dark`), the system's
/// with what it shows now (`Clay · System, dark`).
pub fn appearance_words(appearance: Appearance) -> String {
    let mode = match appearance.mode {
        Mode::Light => tr("Light"),
        Mode::Dark => tr("Dark"),
        Mode::System if appearance.dark => tr("System, dark"),
        Mode::System => tr("System, light"),
    };
    format!("{} · {mode}", crate::settings::theme_name(appearance.theme))
}

/// A kind of device in a word, in the language shown (the protocol's `Device::label` is English).
pub fn kind_name(kind: Device) -> &'static str {
    match kind {
        Device::Phone => tr("Phone"),
        Device::Laptop => tr("Laptop"),
        Device::Desktop => tr("Desktop"),
    }
}

/// A problem with a device's name, in the language shown: the protocol's sentences (`clean_device_name`, in English)
/// each matched to their own words, any other as it is.
fn name_problem_words(problem: &'static str) -> &'static str {
    known_name_problem(problem).unwrap_or(problem)
}

fn known_name_problem(problem: &str) -> Option<&'static str> {
    Some(match problem {
        "A device needs a name." => tr("A device needs a name."),
        "A device's name is 40 characters at most." => tr("A device's name is 40 characters at most."),
        "A device's name holds no control characters." => tr("A device's name holds no control characters."),
        _ => return None,
    })
}

/// A person's devices as a list shows them: read from the server, then again when they change (the server says so),
/// when the person's presence or the devices they are on change, and every minute while the list lives. `None` until
/// the first answer.
fn watch(store: Store, user_id: Id) -> (Signal<Option<Vec<KnownDevice>>>, Signal<Option<String>>) {
    let devices = create_signal(None::<Vec<KnownDevice>>);
    let problem = create_signal(None::<String>);
    let asked = create_signal(0_u32);
    let load = move || {
        let question = asked.get_untracked().wrapping_add(1);
        asked.set(question);
        spawn_local(async move {
            let answer = api::get::<Vec<KnownDevice>>(&format!("/api/parties/{user_id}/devices")).await;
            if !devices.is_alive() || asked.get_untracked() != question {
                return;
            }
            // (Each the same as before, most of the time: nothing that shows it is told of it then.)
            match answer {
                Ok(list) => {
                    if problem.with_untracked(Option::is_some) {
                        problem.set(None);
                    }
                    if devices.with_untracked(|known| known.as_ref() != Some(&list)) {
                        devices.set(Some(list));
                    }
                }
                Err(e) => {
                    if problem.with_untracked(|known| known.as_deref() != Some(e.message.as_str())) {
                        problem.set(Some(e.message));
                    }
                }
            }
        });
    };
    let changed = create_selector(move || {
        let (who, count) = store.devices_changed.get();
        if who == Some(user_id) { count } else { 0 }
    });
    let here = create_selector(move || {
        store.statuses.with(|all| all.get(&user_id).map(|s| (s.presence, s.on.clone())).unwrap_or_default())
    });
    create_effect(move || {
        changed.track();
        here.track();
        load();
    });
    // (Not while the page is hidden, when nothing of it is seen: the first minute after it shows again catches up.)
    let ticker = Interval::new(60_000, move || {
        if devices.is_alive() && web_sys::window().and_then(|w| w.document()).is_some_and(|d| !d.hidden()) {
            load();
        }
    });
    on_cleanup(move || drop(ticker));
    (devices, problem)
}

/// A device's theme, as a small ball in its own palette and in the mode it shows.
fn theme_ball(appearance: Appearance) -> View {
    let shown = if appearance.dark { "dark" } else { "light" };
    view! {
        span(class="swatch swatch-small", data-palette=appearance.theme.id(), data-shown=shown, aria-hidden="true") {
            span(class="ball") { i() i() i() }
        }
    }
}

/// What a device's line under its name says: its theme (a ball, its name and mode) and whether it is open.
fn device_line(device: &KnownDevice, now: ReadSignal<f64>) -> View {
    let (presence, last_active) = (device.presence, device.last_active);
    let state = move || {
        let at = now.get();
        state_words(presence, last_active, at, offset_at(at))
    };
    let (ball, words) = (theme_ball(device.appearance), appearance_words(device.appearance));
    let dot = if presence == Presence::Offline {
        view! {}
    } else {
        let class = if presence == Presence::Online { "device-dot online" } else { "device-dot" };
        view! { span(class=class, aria-hidden="true") }
    };
    view! {
        span(class="flex min-w-0 flex-wrap items-center gap-x-1 gap-y-1/5 text-xs text-muted") {
            span(class="inline-flex min-w-0 items-center gap-1/3") {
                (ball)
                span(class="truncate") { (words) }
            }
            span(class="inline-flex items-center gap-1/3 whitespace-nowrap") { (dot) (state) }
        }
    }
}

/// Whether a device is the one the page runs on: its id, or one of its browsers', is this browser's.
fn is_this_device(device: &KnownDevice) -> bool {
    let Some(here) = crate::live::device_key() else { return false };
    device.key.as_deref() == Some(here.as_str()) || device.browsers.iter().any(|b| b.key == here)
}

/// A browser's name: the product's own (`Safari`, `Chrome`…), or, for Polybius added to the home screen, in words.
pub fn browser_name(browser: &str) -> &'static str {
    match browser {
        "safari" => "Safari",
        "chrome" => "Chrome",
        "firefox" => "Firefox",
        "edge" => "Edge",
        "opera" => "Opera",
        "samsung" => "Samsung Internet",
        "app" => tr("Home-screen app"),
        _ => tr("Another browser"),
    }
}

/// Which browsers a device is known by, in words (`Safari · Home-screen app`), each named once; none for a device of
/// one browser.
pub fn browsers_words(browsers: &[DeviceBrowser]) -> Option<String> {
    if browsers.len() < 2 {
        return None;
    }
    let mut names: Vec<&str> = Vec::new();
    for b in browsers {
        let name = browser_name(&b.browser);
        if !names.contains(&name) {
            names.push(name);
        }
    }
    Some(names.join(" · "))
}

/// "This device", beside the name of the device the page runs on.
fn this_device(device: &KnownDevice) -> View {
    if is_this_device(device) {
        view! { span(class="role-tag cap-tag") { (tr("This device")) } }
    } else {
        view! {}
    }
}

/// A person's devices, on their profile: each with its kind's icon, its name, its theme and whether it is open. Nothing
/// for an agent, which has none.
pub fn devices_section(store: Store, user_id: Id) -> View {
    if store.user(user_id).is_some_and(|u| u.is_agent) {
        return view! {};
    }
    let (devices, problem) = watch(store, user_id);
    let now = clock();
    let rows = move || match devices.get_clone() {
        None => match problem.get_clone() {
            Some(problem) => view! { p(class="text-sm text-record") { (problem) } },
            None => view! { p(class="text-sm text-faint") { (tr("Loading…")) } },
        },
        Some(list) if list.is_empty() => view! { p(class="text-sm text-faint") { (tr("No device yet.")) } },
        Some(list) => {
            let rows: Vec<View> = list
                .into_iter()
                .map(|device| {
                    let line = device_line(&device, now);
                    let mark = this_device(&device);
                    view! {
                        li(class="flex items-center gap-1 py-1/2") {
                            span(class="device-kind", title=kind_name(device.kind)) { (icon(device_icon(device.kind), "h-5 w-5")) }
                            div(class="min-w-0 flex-1 space-y-1/5") {
                                span(class="flex min-w-0 items-center gap-1/2 text-sm font-medium") {
                                    span(class="truncate") { (device.name.clone()) }
                                    (mark)
                                }
                                (line)
                            }
                        }
                    }
                })
                .collect();
            view! { ul(class="divide-y divide-border") { (rows) } }
        }
    };
    view! {
        section(class="space-y-1/2") {
            h3(class="text-sm font-semibold") { (tr("Devices")) }
            (rows)
        }
    }
}

/// Changes one of one's devices (its name, or its kind), and shows the answer at once.
fn edit(store: Store, devices: Signal<Option<Vec<KnownDevice>>>, id: Id, form: EditDevice) {
    spawn_local(async move {
        match api::patch::<KnownDevice>(&format!("/api/me/devices/{id}"), &form).await {
            Ok(changed) if devices.is_alive() => devices.update(|list| {
                for device in list.iter_mut().flatten().filter(|d| d.id == changed.id) {
                    *device = changed.clone();
                }
            }),
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
}

/// One of one's devices, in the settings: its kind's icon, its name (a pencil renames it), its theme and whether it is
/// open; its kind to choose, and, for another than this one, a button to forget it.
fn own_row(store: Store, devices: Signal<Option<Vec<KnownDevice>>>, device: &KnownDevice, now: ReadSignal<f64>) -> View {
    let id = device.id;
    let renaming = create_signal(false);
    let name = create_signal(device.name.clone());
    let mine = is_this_device(device);
    // (What changes as the list is read again: its kind, its theme, whether it is open.)
    let current = create_selector(move || devices.with(|list| list.iter().flatten().find(|d| d.id == id).cloned()));
    let kind = create_selector(move || current.with(|d| d.as_ref().map_or(Device::Laptop, |d| d.kind)));
    // (The name as kept, to go back to.)
    let kept = create_signal(device.name.clone());
    let save = move || {
        // (A field losing the focus as its row goes says so after the row's state has gone.)
        if !renaming.is_alive() || !renaming.get_untracked() {
            return;
        }
        renaming.set(false);
        let typed = name.get_clone_untracked();
        match polybius_protocol::clean_device_name(&typed) {
            Ok(clean) if clean != kept.get_clone_untracked() => {
                name.set(clean.clone());
                kept.set(clean.clone());
                edit(store, devices, id, EditDevice { name: Some(clean), kind: None });
            }
            Ok(clean) => name.set(clean),
            Err(problem) => {
                name.set(kept.get_clone_untracked());
                store.notice.set(Some(name_problem_words(problem).to_owned()));
            }
        }
    };
    let title = move || {
        if renaming.get() {
            // (Focused as it shows, its words chosen, so typing replaces them.)
            let field = create_node_ref();
            on_mount(move || {
                if let Some(field) = field.try_get().and_then(|n| n.dyn_into::<web_sys::HtmlInputElement>().ok()) {
                    let _ = field.focus();
                    field.select();
                }
            });
            view! {
                input(
                    r#ref=field,
                    class="field h-8 min-w-0 flex-1 px-1",
                    maxlength=polybius_protocol::MAX_DEVICE_NAME.to_string(),
                    aria-label=tr("Device name"),
                    bind:value=name,
                    on:blur=move |_| save(),
                    on:keydown=move |e: web_sys::KeyboardEvent| match e.key().as_str() {
                        "Enter" => { e.prevent_default(); save(); }
                        "Escape" => { e.prevent_default(); name.set(kept.get_clone_untracked()); renaming.set(false); }
                        _ => {}
                    },
                )
            }
        } else {
            let shown = name.get_clone();
            let mark = if mine {
                view! { span(class="role-tag cap-tag") { (tr("This device")) } }
            } else {
                view! {}
            };
            view! {
                span(class="truncate") { (shown) }
                (mark)
                button(
                    r#type="button",
                    class="btn btn-small btn-icon shrink-0",
                    aria-label=tr("Rename"),
                    title=tr("Rename"),
                    on:click=move |_| renaming.set(true),
                ) { (icon("pen", "h-4 w-4")) }
            }
        }
    };
    let choices: Vec<Choice<Device>> =
        Device::ALL.into_iter().map(|k| Choice::new(k, kind_name(k)).with_icon(device_icon(k))).collect();
    let kinds = menu(
        choices,
        move || Some(kind.get()),
        move |chosen| edit(store, devices, id, EditDevice { name: None, kind: Some(chosen) }),
        Look { name: tr("Kind of device"), icon: None, placeholder: tr("Kind"), class: "" },
    );
    // (Made from a copy: a view made inside a signal's `with` makes its own reactive parts while the signal is held,
    // which panics, and with it the whole page stopped.)
    let line = move || current.get_clone().map(|d| device_line(&d, now)).unwrap_or_default();
    let known_by = move || match current.get_clone().and_then(|d| browsers_words(&d.browsers)) {
        Some(words) => view! { span(class="block truncate text-xs text-faint") { (words) } },
        None => view! {},
    };
    let more = device_menu(store, devices, id, mine);
    view! {
        li(class="flex flex-wrap items-center gap-x-1 gap-y-1/2 py-1") {
            span(class="device-kind", title=move || kind_name(kind.get())) { (move || icon(device_icon(kind.get()), "h-5 w-5")) }
            div(class="min-w-0 flex-1 basis-48 space-y-1/5") {
                span(class="flex min-w-0 items-center gap-1/2 text-sm font-medium") { (title) }
                (line)
                (known_by)
            }
            div(class="flex shrink-0 items-center gap-1/2") {
                (kinds)
                (more)
            }
        }
    }
}

/// What a device's menu does: merge it into another of one's devices, or split one of its browsers off.
#[derive(Clone)]
enum DeviceAction {
    MergeInto(Id),
    SplitOff(String),
    Forget,
}

/// A device's menu, in the settings (shown only while it has something to offer): "Merge into…" each other device of
/// one's own, where the server did not see they are one; for a device known by several browsers, "Split off" each of
/// them, where it took one for this device wrongly; and, for another device than this one, "Forget" it (in the menu, so
/// that every row's buttons stand in line). Each asks first, then shows the answer at once.
fn device_menu(store: Store, devices: Signal<Option<Vec<KnownDevice>>>, id: Id, mine: bool) -> View {
    let open = create_signal(None::<web_sys::Element>);
    let offers = create_selector(move || {
        devices.with(|list| {
            let list = list.as_deref().unwrap_or_default();
            !mine || list.len() > 1 || list.iter().any(|d| d.id == id && d.browsers.len() > 1)
        })
    });
    let act = move |action: DeviceAction| {
        let list = devices.get_clone_untracked().unwrap_or_default();
        let Some(device) = list.iter().find(|d| d.id == id).cloned() else { return };
        let confirmed =
            |question: String| web_sys::window().and_then(|w| w.confirm_with_message(&question).ok()).unwrap_or(false);
        match action {
            DeviceAction::MergeInto(into) => {
                let Some(target) = list.iter().find(|d| d.id == into) else { return };
                let question = trf(
                    "Merge {name} into {target}? They become one device, named {target}, with the browsers of both.",
                    &[("name", &device.name), ("target", &target.name)],
                );
                if !confirmed(question) {
                    return;
                }
                spawn_local(async move {
                    match api::post::<KnownDevice>(&format!("/api/me/devices/{id}/merge"), &MergeDevice { into }).await {
                        Ok(merged) if devices.is_alive() => devices.update(|list| {
                            if let Some(list) = list {
                                list.retain(|d| d.id != id);
                                for d in list.iter_mut().filter(|d| d.id == merged.id) {
                                    *d = merged.clone();
                                }
                            }
                        }),
                        Ok(_) => {}
                        Err(e) => store.fail(e),
                    }
                });
            }
            DeviceAction::Forget => {
                let question = trf("Forget {name}? It comes back if it connects again.", &[("name", &device.name)]);
                if !confirmed(question) {
                    return;
                }
                spawn_local(async move {
                    match api::delete::<()>(&format!("/api/me/devices/{id}")).await {
                        Ok(()) if devices.is_alive() => devices.update(|list| {
                            if let Some(list) = list {
                                list.retain(|d| d.id != id);
                            }
                        }),
                        Ok(()) => {}
                        Err(e) => store.fail(e),
                    }
                });
            }
            DeviceAction::SplitOff(key) => {
                let browser =
                    device.browsers.iter().find(|b| b.key == key).map(|b| browser_name(&b.browser)).unwrap_or_default();
                let question = trf(
                    "Split {browser} off {name}? It becomes a device of its own, which you can rename.",
                    &[("browser", &browser), ("name", &device.name)],
                );
                if !confirmed(question) {
                    return;
                }
                spawn_local(async move {
                    match api::post::<KnownDevice>(&format!("/api/me/devices/{id}/split"), &SplitDevice { key: key.clone() })
                        .await
                    {
                        Ok(apart) if devices.is_alive() => devices.update(|list| {
                            if let Some(list) = list {
                                for d in list.iter_mut().filter(|d| d.id == id) {
                                    d.browsers.retain(|b| b.key != key);
                                }
                                list.push(apart.clone());
                            }
                        }),
                        Ok(_) => {}
                        Err(e) => store.fail(e),
                    }
                });
            }
        }
    };
    let list = move || {
        open.get_clone().map_or_else(
            || view! {},
            |button| {
                let all = devices.get_clone_untracked().unwrap_or_default();
                let mut choices: Vec<Choice<DeviceAction>> = all
                    .iter()
                    .filter(|d| d.id != id)
                    .map(|d| {
                        Choice::new(DeviceAction::MergeInto(d.id), d.name.clone())
                            .with_icon(device_icon(d.kind))
                            .with_detail(kind_name(d.kind))
                            .under(tr("Merge into…"))
                    })
                    .collect();
                let browsers = all.iter().find(|d| d.id == id).map(|d| d.browsers.clone()).unwrap_or_default();
                if browsers.len() > 1 {
                    let now = js_sys::Date::now();
                    choices.extend(browsers.into_iter().map(|b| {
                        let seen = state_words(Presence::Offline, b.last_seen, now, offset_at(now));
                        Choice::new(DeviceAction::SplitOff(b.key), browser_name(&b.browser))
                            .with_icon("scissors")
                            .with_detail(seen)
                            .under(tr("Split off"))
                    }));
                }
                if !mine {
                    choices.push(Choice::new(DeviceAction::Forget, tr("Forget this device")).with_icon("trash-bin-minimalistic"));
                }
                crate::menu::anchored(button, tr("Device actions"), choices, 0, act, move || open.set(None))
            },
        )
    };
    let show = move |e: web_sys::MouseEvent| {
        let Some(button) = e.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) else { return };
        open.set(Some(button));
    };
    view! {
        (if offers.get() {
            view! {
                button(
                    r#type="button",
                    class="btn btn-small btn-icon shrink-0",
                    aria-haspopup="menu",
                    aria-expanded=move || open.with(Option::is_some).to_string(),
                    aria-label=tr("Device actions"),
                    title=tr("Device actions"),
                    on:click=show,
                ) { (icon("menu-dots", "h-4 w-4")) }
            }
        } else {
            view! {}
        })
        (list)
    }
}

/// One's devices, in the settings: each browser one uses Polybius in, to rename, to say which kind it is, or to forget.
pub fn devices_card(store: Store) -> View {
    let Some(me) = store.me_id() else { return view! {} };
    let (devices, problem) = watch(store, me);
    let now = clock();
    // (Rebuilt only when which devices there are changes, so a name being typed stays.)
    let ids = create_selector(move || devices.with(|list| list.as_ref().map(|l| l.iter().map(|d| d.id).collect::<Vec<_>>())));
    let rows = move || match ids.get_clone() {
        None => match problem.get_clone() {
            Some(problem) => view! { p(class="text-sm text-record") { (problem) } },
            None => view! { p(class="text-sm text-faint") { (tr("Loading…")) } },
        },
        Some(list) if list.is_empty() => view! { p(class="text-sm text-faint") { (tr("No device yet.")) } },
        Some(_) => {
            let list = devices.get_clone_untracked().unwrap_or_default();
            let rows: Vec<View> = list.iter().map(|device| own_row(store, devices, device, now)).collect();
            view! { ul(class="divide-y divide-border") { (rows) } }
        }
    };
    crate::settings::card(
        tr("Devices"),
        tr("Each device you use Polybius on, with its browsers and the theme it shows. Your profile lists them for everyone."),
        view! { (rows) },
    )
}

#[cfg(test)]
mod tests {
    use polybius_protocol::Theme;

    use super::*;

    #[test]
    fn a_device_in_words() {
        let now = 1_800_000_000_000.0;
        #[allow(clippy::cast_possible_truncation)]
        let before = |minutes: f64| (now - minutes * 60_000.0) as i64;
        assert_eq!(state_words(Presence::Online, before(0.0), now, 0), "Online now");
        assert_eq!(state_words(Presence::Idle, before(20.0), now, 0), "Idle");
        assert_eq!(state_words(Presence::Offline, before(0.5), now, 0), "Last active just now");
        assert_eq!(state_words(Presence::Offline, before(180.0), now, 0), "Last active 3 h ago");
        assert_eq!(state_words(Presence::Offline, before(3.0 * 24.0 * 60.0), now, 0), "Last active 3 days ago");
        assert!(state_words(Presence::Offline, before(10.0 * 24.0 * 60.0), now, 0).starts_with("Last active on "));

        let shown = |theme, mode, dark| appearance_words(Appearance { theme, mode, dark });
        assert_eq!(shown(Theme::Clay, Mode::Dark, true), "Clay · Dark");
        assert_eq!(shown(Theme::Mono, Mode::Light, false), "Mono · Light");
        assert_eq!(shown(Theme::Sage, Mode::System, true), "Moss · System, dark");
        assert_eq!(shown(Theme::Rose, Mode::System, false), "Rose · System, light");
    }

    #[test]
    fn the_browsers_of_a_device_in_words() {
        let seen = |browser: &str| DeviceBrowser {
            key: format!("{browser}-key"),
            browser: browser.into(),
            first_seen: 0,
            last_seen: 0,
        };
        // One browser: nothing to say.
        assert_eq!(browsers_words(&[seen("safari")]), None);
        // Each named once, in the order given (the one used last first).
        assert_eq!(browsers_words(&[seen("app"), seen("safari"), seen("app")]).as_deref(), Some("Home-screen app · Safari"));
        assert_eq!(browsers_words(&[seen("samsung"), seen("")]).as_deref(), Some("Samsung Internet · Another browser"));
    }

    #[test]
    fn every_problem_with_a_name_has_its_words() {
        // The protocol's sentences, each matched (a sentence it changes would show untranslated).
        let long = "x".repeat(41);
        for name in ["", long.as_str(), "a\u{7}b"] {
            let problem = polybius_protocol::clean_device_name(name).unwrap_err();
            assert_eq!(known_name_problem(problem), Some(problem), "{problem:?}");
        }
    }
}
