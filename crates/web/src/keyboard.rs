//! Polybius's own keyboard for the message box on a phone or a tablet (`public/prompt/keyboard.js`): the only one there (the
//! system's is never asked for in it), its layout (the interface's language's, or one chosen) and its
//! haptics as this device asks. It suggests nothing. Kept in the browser's storage under one item that the island reads as
//! it shows; a change here is told to it at once (an event). Besides the message box, every field of text in the
//! app types with it (a terminal's aside). Its keys are buttons named for screen readers.

use serde_json::{Value, json};
use sycamore::prelude::*;

use crate::i18n::tr;

/// The browser storage's item holding the choices (keyboard.js reads it).
const ITEM: &str = "polybius-keyboard";
/// The event that tells the island the choices changed.
const CHANGED: &str = "polybius-keyboard";

/// The keys' layout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Layout {
    /// The interface's language's: AZERTY in French, QWERTY otherwise.
    #[default]
    Automatic,
    Qwerty,
    Azerty,
}

impl Layout {
    const ALL: [Self; 3] = [Self::Automatic, Self::Qwerty, Self::Azerty];

    fn id(self) -> &'static str {
        match self {
            Self::Automatic => "auto",
            Self::Qwerty => "qwerty",
            Self::Azerty => "azerty",
        }
    }
}

/// What this device asks of the keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Prefs {
    pub layout: Layout,
    pub haptics: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self { layout: Layout::default(), haptics: true }
    }
}

impl Prefs {
    /// The choices as kept (JSON), each one missing or unknown at its default.
    fn parse(text: Option<&str>) -> Self {
        let mut prefs = Self::default();
        let Some(Value::Object(given)) = text.and_then(|t| serde_json::from_str::<Value>(t).ok()) else { return prefs };
        if let Some(id) = given.get("layout").and_then(Value::as_str) {
            prefs.layout = Layout::ALL.into_iter().find(|l| l.id() == id).unwrap_or_default();
        }
        if let Some(haptics) = given.get("haptics").and_then(Value::as_bool) {
            prefs.haptics = haptics;
        }
        prefs
    }

    fn kept(self) -> String {
        json!({
            "layout": self.layout.id(),
            "haptics": self.haptics,
        })
        .to_string()
    }
}

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok().flatten()
}

/// What this device asks of the keyboard now.
pub fn prefs() -> Prefs {
    Prefs::parse(storage().and_then(|s| s.get_item(ITEM).ok().flatten()).as_deref())
}

/// Keeps the choices on this device, and tells the island.
fn keep(prefs: Prefs) {
    if let Some(s) = storage() {
        let _ = s.set_item(ITEM, &prefs.kept());
    }
    if let (Some(window), Ok(event)) = (web_sys::window(), web_sys::Event::new(CHANGED)) {
        let _ = window.dispatch_event(&event);
    }
}

/// The keyboard's card in the settings, for this device: on a computer, the key that records a voice message first
/// (`record_key::record_key_controls`).
pub fn keyboard_card() -> View {
    if crate::record_key::System::here() == crate::record_key::System::Touch {
        return crate::settings::card(tr("Keyboard"), tr("Polybius's keyboard, for every field on a phone or a tablet, unless a keyboard is connected. On this device."), keyboard_controls());
    }
    let content = view! { (crate::record_key::record_key_controls()) (keyboard_controls()) };
    crate::settings::card(
        tr("Keyboard"),
        tr("The key that records a voice message, and Polybius's keyboard for a phone or a tablet. On this device."),
        content,
    )
}

/// The keyboard's choices for this device (its layout and its haptics), each applied at once: in its card in the
/// settings, and at sign-up.
pub fn keyboard_controls() -> View {
    let chosen = create_signal(prefs());
    let change = move |f: &dyn Fn(&mut Prefs)| {
        let mut next = chosen.get_untracked();
        f(&mut next);
        chosen.set(next);
        keep(next);
    };
    let set_layout = move |layout: Layout| change(&|p| p.layout = layout);
    let set_haptics = move |haptics: bool| change(&|p| p.haptics = haptics);
    let layouts = vec![
        (Layout::Automatic, tr("Automatic").to_owned()),
        (Layout::Qwerty, "QWERTY".to_owned()),
        (Layout::Azerty, "AZERTY".to_owned()),
    ];
    // (Built before the view, which would otherwise move the list out of a closure.)
    let layout_choice =
        crate::ui::choice(layouts, move || Some(chosen.get().layout), set_layout, "", tr("Layout"), tr("Layout"));
    let content = view! {
        div {
            span(class="label") { (tr("Keyboard layout")) }
            (layout_choice)
            p(class="hint") { (tr("Automatic follows the language of the interface: AZERTY in French, QWERTY in English. Hold a letter for its accents.")) }
        }
        div(class="space-y-1/2") {
            div(class="flex flex-wrap items-center justify-between gap-1") {
                span(class="label mb-0") { (tr("Haptics")) }
                (crate::ui::switch(move || chosen.get().haptics, set_haptics, tr("Haptics")))
            }
            p(class="hint") { (tr("A light tap at each key, where the phone allows it (an iPhone does not let a page do it).")) }
        }
    };
    content
}

#[cfg(test)]
mod tests {
    use super::*;

    const ISLAND: &str = include_str!("../public/prompt/keyboard.js");

    #[test]
    fn the_choices_read_back() {
        assert_eq!(Prefs::parse(None), Prefs::default());
        assert!(Prefs::default().haptics);
        let chosen = Prefs { layout: Layout::Azerty, haptics: false };
        assert_eq!(Prefs::parse(Some(&chosen.kept())), chosen);
        // What cannot be read is the default, field by field.
        assert_eq!(Prefs::parse(Some("not json")), Prefs::default());
        assert_eq!(Prefs::parse(Some("[1, 2]")), Prefs::default());
        let partly = Prefs::parse(Some(r#"{"layout": "dvorak", "haptics": 3}"#));
        assert_eq!(partly, Prefs::default());
    }

    #[test]
    fn the_island_reads_what_is_kept_here() {
        // The same item, the same event, the same words for each choice and the same defaults.
        assert!(ISLAND.contains(&format!("const KEY = \"{ITEM}\"")));
        assert!(ISLAND.contains(&format!("const CHANGED = \"{CHANGED}\"")));
        let layouts = Layout::ALL.map(|l| format!("\"{}\"", l.id())).join(", ");
        assert!(ISLAND.contains(&format!("const LAYOUT_CHOICES = [{layouts}]")), "{layouts}");
        let d = Prefs::default();
        assert!(ISLAND.contains(&format!("const DEFAULTS = {{layout: \"{}\", haptics: {}}}", d.layout.id(), d.haptics)));
        // The only keyboard in the message box, on a touch screen, unless a keyboard plugged in types.
        assert!(ISLAND.contains("const wanted = () => onTouchScreen() && !hardKeys()\n"));
        // Nothing suggested: no words asked of the conversation or of the server.
        assert!(!ISLAND.contains("suggestions") && !ISLAND.contains("corpus"));
    }

    /// It came up and went down too abruptly: its curve was already at speed in its first frame.
    #[test]
    fn the_keyboard_moves_quickly_and_from_rest() {
        let themes = include_str!("../themes.css");
        let value = |name: &str| {
            let (_, rest) = themes.split_once(name).expect("the token");
            rest.split_once(';').expect("its end").0.trim().to_owned()
        };
        let slide: f64 = value("--keyboard-slide:").trim_end_matches('s').parse().expect("seconds");
        assert!((0.25..=0.4).contains(&slide), "quick, and long enough to be seen: {slide}");
        let curve = value("--keyboard-curve:");
        let points: Vec<f64> = curve
            .trim_start_matches("cubic-bezier(")
            .trim_end_matches(')')
            .split(',')
            .map(|n| n.trim().parse().expect("a number"))
            .collect();
        assert_eq!(points.len(), 4);
        assert!(points[0] > 0.0 && points[1] == 0.0, "it starts from rest: {curve}");
        assert!(points[2] < 1.0 && points[3] == 1.0, "and settles softly: {curve}");
    }

    #[test]
    fn the_page_loads_the_island_and_makes_way_for_it() {
        let html = include_str!("../index.html");
        assert!(html.contains(r#"<script type="module" src="/prompt/keyboard.js"></script>"#));
        assert!(html.contains("window.polybiusOwnKeyboard") && html.contains("window.polybiusFit = fit"));
        assert!(ISLAND.contains("window.polybiusOwnKeyboard = px") && ISLAND.contains("window.polybiusFit()"));
        // It lies over the app, which keeps the whole window; the message box rises onto it (the root's classes and
        // the room it covers, read by the style sheets).
        assert!(!html.contains("seen - own"));
        let themes = include_str!("../themes.css");
        let styles = include_str!("../styles.css");
        assert!(ISLAND.contains(r#"root.style.setProperty("--own-keyboard""#));
        // (The layout's change first, the slides from the next frame.)
        assert!(
            ISLAND.contains(r#"root.classList.add("own-keyboard")"#)
                && ISLAND.contains(r#"root.classList.add("own-keyboard-up")"#)
        );
        assert!(themes.contains(":root.own-keyboard-up {") && themes.contains("--keyboard-slide:"));
        assert!(styles.contains(":root.own-keyboard .composer-zone {"));
        // The message box asks for it, and for no keyboard of the system's while it shows.
        let prompt = include_str!("../public/prompt/prompt.js");
        assert!(prompt.contains(r#"editor.setAttribute("inputmode", "none")"#));
        assert!(prompt.contains(r#"listen(window, "polybius-keyboard", applyInputMode)"#));
    }
}
