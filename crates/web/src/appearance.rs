//! The theme and the mode: applied to the root element (`data-theme`, `data-mode`), remembered on this device, and kept
//! in step with the system when the mode is `System`. index.html applies the remembered theme before the first paint;
//! this module takes over once the app runs. The fonts are Polybius's own (themes.css), the same for everyone.

use polybius_protocol::{Mode, Theme};
use wasm_bindgen::{JsCast, JsValue, closure::Closure};

const THEME_KEY: &str = "polybius-theme";
const MODE_KEY: &str = "polybius-mode";

/// Runs `change` as a view transition where the browser has them (the page cross-fades into the new theme), else at
/// once.
fn with_transition(change: impl FnOnce() + 'static) {
    let document = web_sys::window().and_then(|w| w.document());
    let start = document
        .as_ref()
        .and_then(|d| js_sys::Reflect::get(d, &JsValue::from_str("startViewTransition")).ok())
        .and_then(|f| f.dyn_into::<js_sys::Function>().ok());
    match (document, start) {
        (Some(document), Some(start)) => {
            let callback = Closure::once_into_js(change);
            let _ = start.call1(&document, &callback);
        }
        _ => change(),
    }
}
const DARK_QUERY: &str = "(prefers-color-scheme: dark)";

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok().flatten()
}

fn system_is_dark() -> bool {
    web_sys::window().and_then(|w| w.match_media(DARK_QUERY).ok().flatten()).is_some_and(|q| q.matches())
}

/// The choice remembered on this device, or the defaults (the house style, following the system).
pub fn remembered() -> (Theme, Mode) {
    let get = |key| storage().and_then(|s| s.get_item(key).ok().flatten());
    // The default theme was called "koseka" before it was "mono"; a device that chose it keeps it.
    let theme = get(THEME_KEY)
        .map(|id| if id == "koseka" { "mono".to_owned() } else { id })
        .and_then(|id| Theme::ALL.into_iter().find(|t| t.id() == id))
        .unwrap_or_default();
    let mode = match get(MODE_KEY).as_deref() {
        Some("light") => Mode::Light,
        Some("dark") => Mode::Dark,
        _ => Mode::System,
    };
    (theme, mode)
}

/// Changes the theme or the mode, cross-fading into it.
pub fn change(theme: Theme, mode: Mode) {
    with_transition(move || apply(theme, mode));
}

/// Paints the root element with the theme and the mode, and remembers them on this device.
pub fn apply(theme: Theme, mode: Mode) {
    let Some(root) = web_sys::window().and_then(|w| w.document()).and_then(|d| d.document_element()) else {
        return;
    };
    let dark = match mode {
        Mode::Light => false,
        Mode::Dark => true,
        Mode::System => system_is_dark(),
    };
    let _ = root.set_attribute("data-theme", theme.id());
    let _ = root.set_attribute("data-mode", if dark { "dark" } else { "light" });
    paint_browser_bar(&root);
    if let Some(s) = storage() {
        let _ = s.set_item(THEME_KEY, theme.id());
        let _ = s.set_item(
            MODE_KEY,
            match mode {
                Mode::System => "system",
                Mode::Light => "light",
                Mode::Dark => "dark",
            },
        );
    }
}

/// Gives the browser's (and an installed app's) bar the theme's background, read from the `--bg` token.
fn paint_browser_bar(root: &web_sys::Element) {
    let Some(window) = web_sys::window() else { return };
    let Some(document) = window.document() else { return };
    let Some(bg) = window
        .get_computed_style(root)
        .ok()
        .flatten()
        .and_then(|style| style.get_property_value("--bg").ok())
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
    else {
        return;
    };
    let meta = match document.query_selector("meta[name=theme-color]").ok().flatten() {
        Some(meta) => meta,
        None => {
            let Ok(meta) = document.create_element("meta") else { return };
            let _ = meta.set_attribute("name", "theme-color");
            if let Some(head) = document.head() {
                let _ = head.append_child(&meta);
            }
            meta
        }
    };
    let _ = meta.set_attribute("content", &format!("rgb({bg})"));
}

/// Repaints when the system switches between light and dark, as long as the mode remembered is `System`.
pub fn follow_system() {
    let Some(query) = web_sys::window().and_then(|w| w.match_media(DARK_QUERY).ok().flatten()) else {
        return;
    };
    let on_change = Closure::<dyn FnMut()>::new(|| {
        let (theme, mode) = remembered();
        if mode == Mode::System {
            apply(theme, mode);
        }
    });
    let _ = query.add_event_listener_with_callback("change", on_change.as_ref().unchecked_ref());
    on_change.forget(); // lives as long as the page
}

/// Registers the service worker that makes the app installable (public/sw.js).
pub fn register_service_worker() {
    if let Some(window) = web_sys::window() {
        let _ = window.navigator().service_worker().register("/sw.js");
    }
}
