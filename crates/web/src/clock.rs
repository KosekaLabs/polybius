//! The clock one reads times on: 24 hours (`14:05`) or 12 (`2:05 PM`), the same everywhere in the interface (the
//! times of messages, the times written in them, the settings' moments). One's choice, on every device one uses, kept
//! on one's account; Automatic, the language shown's own clock (`crate::i18n::locale`).

use std::cell::Cell;

/// Where this device keeps the choice (the account's, as last heard), for the first paint of the next page.
const CLOCK_KEY: &str = "polybius-clock";

/// What a person chose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Automatic,
    TwentyFour,
    Twelve,
}

impl Choice {
    /// The choice as the account keeps it: `24`, `12`, or empty for the language's own clock.
    pub fn code(self) -> &'static str {
        match self {
            Choice::Automatic => "",
            Choice::TwentyFour => "24",
            Choice::Twelve => "12",
        }
    }

    /// The choice a code means (anything else: Automatic).
    pub fn from_code(code: Option<&str>) -> Choice {
        match code.map(str::trim) {
            Some("24") => Choice::TwentyFour,
            Some("12") => Choice::Twelve,
            _ => Choice::Automatic,
        }
    }
}

thread_local! {
    /// Whether times are read on 12 hours, once known (the choice, or the language's clock).
    static TWELVE: Cell<Option<bool>> = const { Cell::new(None) };
}

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok()?
}

/// The choice kept on this device, Automatic if none.
pub fn chosen() -> Choice {
    Choice::from_code(storage().and_then(|s| s.get_item(CLOCK_KEY).ok().flatten()).as_deref())
}

/// Keeps a choice on this device; the times made from now on follow it.
pub fn keep(choice: Choice) {
    if let Some(s) = storage() {
        let _ = s.set_item(CLOCK_KEY, choice.code());
    }
    TWELVE.with(|t| t.set(None));
}

/// Takes in the account's choice as the workspace loads (made on another device, it is this one's from now on).
pub fn adopt(code: Option<&str>) {
    let choice = Choice::from_code(code);
    if choice != chosen() {
        keep(choice);
    }
}

/// Whether the language shown reads its times on 12 hours (English in the United States), as `Intl` has it.
pub fn language_twelve_hour() -> bool {
    use js_sys::{Array, Intl::DateTimeFormat, Object, Reflect};
    use wasm_bindgen::JsValue;
    let locales = Array::of1(&JsValue::from_str(&crate::i18n::locale()));
    let options = Object::new();
    let _ = Reflect::set(&options, &"hour".into(), &"numeric".into());
    let resolved = DateTimeFormat::new(&locales, &options).resolved_options();
    let cycle = Reflect::get(&resolved, &"hourCycle".into()).ok().and_then(|c| c.as_string());
    match cycle.as_deref() {
        Some("h11" | "h12") => true,
        Some(_) => false,
        // (No hourCycle said: whether it writes an AM or a PM.)
        None => Reflect::get(&resolved, &"hour12".into()).ok().and_then(|h| h.as_bool()).unwrap_or(false),
    }
}

/// Whether times are read on 12 hours: the choice, or the language's clock for Automatic.
pub fn twelve_hour() -> bool {
    if let Some(twelve) = TWELVE.with(Cell::get) {
        return twelve;
    }
    let twelve = match chosen() {
        Choice::TwentyFour => false,
        Choice::Twelve => true,
        Choice::Automatic => language_twelve_hour(),
    };
    TWELVE.with(|t| t.set(Some(twelve)));
    twelve
}

#[cfg(test)]
mod tests {
    use super::Choice;

    #[test]
    fn a_choice_is_kept_by_its_code() {
        for choice in [Choice::Automatic, Choice::TwentyFour, Choice::Twelve] {
            assert_eq!(Choice::from_code(Some(choice.code())), choice);
        }
        assert_eq!(Choice::from_code(None), Choice::Automatic);
        assert_eq!(Choice::from_code(Some("13")), Choice::Automatic);
    }
}
