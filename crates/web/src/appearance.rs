//! The theme and the mode: applied to the root element (`data-theme`, `data-mode`), remembered on this device, and kept
//! in step with the system when the mode is `System`. index.html applies the remembered theme before the first paint;
//! this module takes over once the app runs. Each change is told to the server, which keeps how each device shows
//! Polybius for its person's profile (`live.rs`). The fonts are Polybius's own (themes.css), the same for everyone.

use polybius_protocol::{Appearance, Mode, Theme};
use wasm_bindgen::{JsCast, JsValue, closure::Closure};

const THEME_KEY: &str = "polybius-theme";
const MODE_KEY: &str = "polybius-mode";
/// Where an iPhone's status bar sits in the home-screen app, on this device (`ScreenTop`): read by index.html too.
const STATUS_BAR_KEY: &str = "polybius-status-bar";

/// The top of the screen in the app on an iPhone's home screen, as this device asks for it (Settings, Appearance).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScreenTop {
    /// The status bar lies over the app in a dark mode, and sits above it in a light one, where iOS's white clock would
    /// not read (index.html).
    #[default]
    Automatic,
    /// The status bar lies over the app in every mode, with nothing darkening behind it in a light one: a way to see
    /// how iOS really draws its clock over a light app.
    Under,
}

impl ScreenTop {
    /// How it is kept on the device, and set on the root element (`data-status-bar`).
    fn id(self) -> &'static str {
        match self {
            Self::Automatic => "auto",
            Self::Under => "under",
        }
    }

    fn of_id(id: Option<&str>) -> Self {
        if id == Some("under") { Self::Under } else { Self::Automatic }
    }
}

/// The style an iPhone's status bar asks for: over the app (`black-translucent`, drawn in white) or above it
/// (`default`, dark on light).
fn bar_style(dark: bool, top: ScreenTop) -> &'static str {
    if dark || top == ScreenTop::Under { "black-translucent" } else { "default" }
}

/// The top of the screen this device asks for.
pub fn screen_top() -> ScreenTop {
    ScreenTop::of_id(storage().and_then(|s| s.get_item(STATUS_BAR_KEY).ok().flatten()).as_deref())
}

/// Remembers the top of the screen this device asks for, and applies it as far as a page can: iOS takes the status
/// bar's style only as the app opens.
pub fn set_screen_top(top: ScreenTop) {
    if let Some(s) = storage() {
        let _ = match top {
            ScreenTop::Automatic => s.remove_item(STATUS_BAR_KEY),
            ScreenTop::Under => s.set_item(STATUS_BAR_KEY, top.id()),
        };
    }
    let Some(root) = web_sys::window().and_then(|w| w.document()).and_then(|d| d.document_element()) else { return };
    let _ = root.set_attribute("data-status-bar", top.id());
    paint_browser_bar(&root, shows_dark(remembered().1));
}

/// How long a new theme takes to fade in, in milliseconds (themes.css, `--theme-change`).
const THEME_FADE_MS: f64 = 800.0;

/// Runs `change` as a view transition where the browser has them (the page cross-fades into the new theme), else at
/// once (`transition.rs`). In WebKit (Safari, and every browser on an iPhone), a view transition pictures the page
/// without the blurs behind the glass and shows that still picture meanwhile, so the page froze for the fade's length
/// and its headers' blur went: there, the page stays live and its colours themselves fade into the new theme's
/// (`public/ui/theme.js`), the blurs and all.
fn with_transition(change: impl FnOnce() + 'static) {
    if is_webkit() {
        let fade = web_sys::window()
            .and_then(|w| js_sys::Reflect::get(&w, &JsValue::from_str("polybiusTheme")).ok())
            .filter(JsValue::is_object)
            .and_then(|api| js_sys::Reflect::get(&api, &JsValue::from_str("fade")).ok())
            .and_then(|fade| fade.dyn_into::<js_sys::Function>().ok());
        match fade {
            Some(fade) => {
                let apply = wasm_bindgen::closure::Closure::once_into_js(change);
                let _ = fade.call2(&JsValue::NULL, &apply, &JsValue::from_f64(THEME_FADE_MS));
            }
            None => change(),
        }
        return;
    }
    crate::transition::run(crate::transition::Kind::Theme, change);
}

/// Whether the page runs in WebKit: Safari, or any browser on an iPhone or an iPad (Chrome's there says `CriOS`, not
/// `Chrome/`). The browsers built on Chromium say `Chrome/` beside `AppleWebKit`.
fn is_webkit() -> bool {
    web_sys::window().and_then(|w| w.navigator().user_agent().ok()).is_some_and(|agent| webkit_agent(&agent))
}

fn webkit_agent(agent: &str) -> bool {
    agent.contains("AppleWebKit") && !agent.contains("Chrome/") && !agent.contains("Chromium/")
}
const DARK_QUERY: &str = "(prefers-color-scheme: dark)";

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok().flatten()
}

fn system_is_dark() -> bool {
    web_sys::window().and_then(|w| w.match_media(DARK_QUERY).ok().flatten()).is_some_and(|q| q.matches())
}

/// Whether a mode shows dark now (for `System`, as the system says).
fn shows_dark(mode: Mode) -> bool {
    match mode {
        Mode::Light => false,
        Mode::Dark => true,
        Mode::System => system_is_dark(),
    }
}

/// How this device shows Polybius now: the theme and the mode remembered, and whether it shows dark.
pub fn current() -> Appearance {
    let (theme, mode) = remembered();
    Appearance { theme, mode, dark: shows_dark(mode) }
}

/// The choice remembered on this device, or the defaults (the house style, following the system).
pub fn remembered() -> (Theme, Mode) {
    let get = |key| storage().and_then(|s| s.get_item(key).ok().flatten());
    let theme = get(THEME_KEY).and_then(|id| Theme::of_id(&id)).unwrap_or_default();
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

/// Paints the root element with the theme and the mode, remembers them on this device, and tells the server.
pub fn apply(theme: Theme, mode: Mode) {
    let Some(root) = web_sys::window().and_then(|w| w.document()).and_then(|d| d.document_element()) else {
        return;
    };
    let dark = shows_dark(mode);
    let _ = root.set_attribute("data-theme", theme.id());
    let _ = root.set_attribute("data-mode", if dark { "dark" } else { "light" });
    paint_browser_bar(&root, dark);
    if let Some(s) = storage() {
        let _ = s.set_item(THEME_KEY, theme.id());
        let _ = s.set_item(MODE_KEY, mode.id());
    }
    crate::live::say_appearance(Appearance { theme, mode, dark });
}

/// Gives the browser's (and an installed app's) bar the theme's background, read from the `--bg` token; and an iPhone's
/// status bar its style for the mode, as index.html does as the app opens (over the app in a dark mode, above it in a
/// light one, unless the device asks for it over the app in both: see the meta's comment there). iOS may take the new
/// style only when the app opens again.
fn paint_browser_bar(root: &web_sys::Element, dark: bool) {
    let Some(window) = web_sys::window() else { return };
    let Some(document) = window.document() else { return };
    if let Ok(Some(bar)) = document.query_selector("meta[name=apple-mobile-web-app-status-bar-style]") {
        let _ = bar.set_attribute("content", bar_style(dark, screen_top()));
    }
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
    // (Kept on the device too: index.html paints the page in it before anything else loads, rather than white.)
    if let Some(s) = storage() {
        let _ = s.set_item(BACKGROUND_KEY, &format!("rgb({bg})"));
    }
}

/// Where the theme's background is kept on the device, for the page's first paint (index.html).
const BACKGROUND_KEY: &str = "polybius-bg";

/// Whether iOS draws its own status bar above the app, though the app asked to go under it: the app on an iPhone's home
/// screen, its status bar asked over the app (a dark mode, or "Always under the app"), yet iOS gives the page no room
/// at the top (its safe area there is 0) and the window starts below the status bar. Some versions of iOS do so (WebKit
/// bug 301994, since iOS 26.1), whatever a page asks: then nothing can go under the clock.
pub fn bar_drawn_by_ios() -> bool {
    let Some(window) = web_sys::window() else { return false };
    let Some(document) = window.document() else { return false };
    let standalone = window.match_media("(display-mode: standalone)").ok().flatten().is_some_and(|q| q.matches());
    let asked_under = document
        .query_selector("meta[name=apple-mobile-web-app-status-bar-style]")
        .ok()
        .flatten()
        .and_then(|m| m.get_attribute("content"))
        .is_some_and(|c| c == "black-translucent");
    if !standalone || !asked_under {
        return false;
    }
    // The safe area at the top, as the page's styles see it.
    let Ok(probe) = document.create_element("div") else { return false };
    let _ = probe.set_attribute("style", "position:fixed;top:0;height:env(safe-area-inset-top,0px);visibility:hidden");
    let Some(body) = document.body() else { return false };
    let _ = body.append_child(&probe);
    let inset = probe.get_bounding_client_rect().height();
    probe.remove();
    // (Read as a property: the Screen type is not among web-sys's features here.)
    let screen = js_sys::Reflect::get(&window, &"screen".into())
        .and_then(|s| js_sys::Reflect::get(&s, &"height".into()))
        .ok()
        .and_then(|h| h.as_f64())
        .unwrap_or(0.0);
    let inner = window.inner_height().ok().and_then(|h| h.as_f64()).unwrap_or(0.0);
    let portrait = window.match_media("(orientation: portrait)").ok().flatten().is_some_and(|q| q.matches());
    inset < 1.0 && portrait && screen - inner > 20.0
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

#[cfg(test)]
mod tests {
    #[test]
    fn webkit_is_safari_and_every_iphone_browser_never_chromium() {
        assert!(super::webkit_agent(
            "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1"
        ));
        assert!(super::webkit_agent(
            "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) CriOS/131.0.6778.73 Mobile/15E148 Safari/604.1"
        ));
        assert!(super::webkit_agent(
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Safari/605.1.15"
        ));
        assert!(!super::webkit_agent(
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36"
        ));
        assert!(!super::webkit_agent("Mozilla/5.0 (X11; Linux x86_64; rv:132.0) Gecko/20100101 Firefox/132.0"));
    }

    use super::*;
    use std::collections::BTreeMap;

    const THEMES_CSS: &str = include_str!("../themes.css");

    /// The tokens each `:root` block of themes.css sets, by its selector (comments left out).
    fn blocks() -> BTreeMap<String, BTreeMap<String, String>> {
        let mut css = String::new();
        let mut rest = THEMES_CSS;
        while let Some(start) = rest.find("/*") {
            css.push_str(&rest[..start]);
            rest = rest[start..].find("*/").map_or("", |end| &rest[start + end + 2..]);
        }
        css.push_str(rest);
        let mut blocks = BTreeMap::new();
        for chunk in css.split('}') {
            let Some((selector, body)) = chunk.split_once('{') else { continue };
            let selector = selector.split_whitespace().collect::<Vec<_>>().join(" ");
            let tokens = body
                .split(';')
                .filter_map(|d| d.split_once(':'))
                .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
                .filter(|(k, _)| k.starts_with("--"))
                .collect::<BTreeMap<_, _>>();
            blocks.entry(selector).or_insert_with(BTreeMap::new).extend(tokens);
        }
        blocks
    }

    /// A palette's tokens in a mode: Mono's are the bare `:root`'s, in light.
    fn palette(blocks: &BTreeMap<String, BTreeMap<String, String>>, theme: Theme, dark: bool) -> BTreeMap<String, String> {
        let selector = match (theme, dark) {
            (Theme::Mono, false) => ":root".to_owned(),
            (t, false) => format!(":root[data-theme=\"{}\"]", t.id()),
            (t, true) => format!(":root[data-theme=\"{}\"][data-mode=\"dark\"]", t.id()),
        };
        blocks.get(&selector).cloned().unwrap_or_default()
    }

    /// A bare "r g b" token as a colour.
    fn rgb(value: &str) -> [f64; 3] {
        let parts: Vec<f64> = value.split_whitespace().map(|p| p.parse().unwrap()).collect();
        [parts[0], parts[1], parts[2]]
    }

    /// WCAG's contrast ratio between two colours.
    fn contrast(a: [f64; 3], b: [f64; 3]) -> f64 {
        let luminance = |c: [f64; 3]| {
            let f = |x: f64| {
                let x = x / 255.0;
                if x <= 0.039_28 { x / 12.92 } else { ((x + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * f(c[0]) + 0.7152 * f(c[1]) + 0.0722 * f(c[2])
        };
        let (la, lb) = (luminance(a), luminance(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    #[test]
    fn every_theme_sets_every_token_in_both_modes() {
        let blocks = blocks();
        // Mono's dark block sets every colour of a palette, and nothing else.
        let wanted = palette(&blocks, Theme::Mono, true);
        for token in ["--bg", "--accent", "--accent-soft", "--record", "--ready", "--wash-d", "--code-meta"] {
            assert!(wanted.contains_key(token), "Mono's dark palette lacks {token}");
        }
        for theme in Theme::ALL {
            for dark in [false, true] {
                let tokens = palette(&blocks, theme, dark);
                for token in wanted.keys() {
                    assert!(tokens.contains_key(token), "{} (dark: {dark}) lacks {token}", theme.id());
                }
            }
            // Its ball in the settings, in both modes.
            let ball = format!(".swatch[data-palette=\"{}\"]", theme.id());
            assert!(blocks.contains_key(&ball), "no ball for {}", theme.id());
            let dark = format!(":root[data-mode=\"dark\"] {ball}:not([data-shown=\"light\"]), {ball}[data-shown=\"dark\"]");
            assert!(blocks.contains_key(&dark), "no dark ball for {}", theme.id());
        }
    }

    /// The declarations of the first rule of styles.css with exactly this selector.
    fn rule(css: &str, selector: &str) -> String {
        let start = css.find(&format!("\t{selector} {{")).unwrap_or_else(|| panic!("no rule {selector}"));
        let body = &css[start..];
        body[body.find('{').unwrap() + 1..body.find('}').unwrap()].split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// An `rgb(r g b / a)` colour over an opaque one.
    fn over(colour: &str, ground: [f64; 3]) -> [f64; 3] {
        let inner = colour.trim().strip_prefix("rgb(").and_then(|c| c.strip_suffix(')')).unwrap();
        let (channels, alpha) = inner.split_once('/').map_or((inner, 1.0), |(c, a)| (c, a.trim().parse().unwrap()));
        let top = rgb(channels);
        [0, 1, 2].map(|i| top[i] * alpha + ground[i] * (1.0 - alpha))
    }

    #[test]
    fn the_unread_ring_shows_in_mono() {
        // The ring is the accent, hidden until the entry is unread, and no theme draws it otherwise.
        let css = include_str!("../styles.css");
        let ring = rule(css, ".ring-frame::before");
        assert!(ring.contains("border: 2px solid rgb(var(--accent));") && ring.contains("opacity: 0;"), "{ring}");
        assert_eq!(rule(css, ".side-row.unread .ring-frame::before"), "opacity: 1;");
        for sheet in [css, THEMES_CSS] {
            for line in sheet.lines().filter(|l| l.contains("ring-frame")) {
                assert!(!line.contains("data-theme") && !line.contains("data-mode"), "{line}");
            }
        }
        // In Mono, light and dark, it stands out from the sidebar's glass as from the background and the surface.
        let blocks = blocks();
        for dark in [false, true] {
            let mut tokens = palette(&blocks, Theme::Mono, false);
            if dark {
                tokens.extend(palette(&blocks, Theme::Mono, true));
            }
            let accent = rgb(&tokens["--accent"]);
            let bg = rgb(&tokens["--bg"]);
            for (ground, colour) in
                [("--bg", bg), ("--surface", rgb(&tokens["--surface"])), ("--glass", over(&tokens["--glass"], bg))]
            {
                let ratio = contrast(accent, colour);
                assert!(ratio >= 3.0, "Mono (dark: {dark}): the ring on {ground} is {ratio:.2}");
            }
        }
    }

    #[test]
    fn the_top_of_the_screen_as_asked() {
        // Automatic: over the app in a dark mode only. Under: over it in both.
        assert_eq!(bar_style(true, ScreenTop::Automatic), "black-translucent");
        assert_eq!(bar_style(false, ScreenTop::Automatic), "default");
        assert_eq!(bar_style(false, ScreenTop::Under), "black-translucent");
        assert_eq!(bar_style(true, ScreenTop::Under), "black-translucent");
        // Kept under one key, one value; anything else is the default.
        assert_eq!(ScreenTop::of_id(Some(ScreenTop::Under.id())), ScreenTop::Under);
        assert_eq!(ScreenTop::of_id(Some("auto")), ScreenTop::Automatic);
        assert_eq!(ScreenTop::of_id(Some("other")), ScreenTop::Automatic);
        assert_eq!(ScreenTop::of_id(None), ScreenTop::Automatic);
        // index.html reads the same key and sets the same attribute before the first paint, with the same rule.
        let html = include_str!("../index.html");
        assert!(html.contains(&format!("localStorage.getItem(\"{STATUS_BAR_KEY}\")")), "index.html reads another key");
        assert!(html.contains(&format!("localStorage.getItem(\"{BACKGROUND_KEY}\")")), "index.html paints from another key");
        assert!(html.contains("const under = top === \"under\""), "index.html compares another value");
        assert!(html.contains("dataset.statusBar = under ? \"under\" : \"auto\""));
        assert!(html.contains("bar.content = dark || under ? \"black-translucent\" : \"default\""));
        // Asked for under the app, a light mode does not darken the top of the screen.
        let css = include_str!("../styles.css");
        assert!(css.contains(":root[data-mode=\"light\"]:not([data-status-bar=\"under\"]) body::after {"));
        assert!(!css.contains(":root[data-mode=\"light\"] body::after"));
    }

    #[test]
    fn the_accent_stands_out_on_every_theme() {
        // WCAG AA for a part of the interface (the unread ring, a chosen ball): 3:1 against the background and the
        // surface, in every theme and mode.
        let blocks = blocks();
        for theme in Theme::ALL {
            for dark in [false, true] {
                let mut tokens = palette(&blocks, Theme::Mono, false);
                if dark || theme != Theme::Mono {
                    tokens.extend(palette(&blocks, theme, dark));
                }
                let accent = rgb(&tokens["--accent"]);
                for ground in ["--bg", "--surface"] {
                    let ratio = contrast(accent, rgb(&tokens[ground]));
                    assert!(ratio >= 3.0, "{} (dark: {dark}): accent on {ground} is {ratio:.2}", theme.id());
                }
            }
        }
    }
}
