//! Moments as the person reads them, in their own time zone and language.

use js_sys::{Date, Object, Reflect};
use polybius_protocol::Timestamp;
use wasm_bindgen::JsValue;

fn date(at: Timestamp) -> Date {
    // Milliseconds since the epoch fit in an f64 exactly for the next 285,000 years.
    #[allow(clippy::cast_precision_loss)]
    Date::new(&JsValue::from_f64(at as f64))
}

fn options(pairs: &[(&str, &str)]) -> JsValue {
    let object = Object::new();
    for (key, value) in pairs {
        let _ = Reflect::set(&object, &JsValue::from_str(key), &JsValue::from_str(value));
    }
    object.into()
}

/// The time of day on the person's clock (`crate::clock`): `14:05`, or `2:05 PM`.
pub fn clock(at: Timestamp) -> String {
    let locale = crate::i18n::locale();
    let (hour, cycle) = if crate::clock::twelve_hour() { ("numeric", "h12") } else { ("2-digit", "h23") };
    date(at)
        .to_locale_time_string_with_options(&locale, &options(&[("hour", hour), ("minute", "2-digit"), ("hourCycle", cycle)]))
        .into()
}

/// Which day a moment fell on, for the person: today, yesterday, or another day in words (`Monday 9 November`, the
/// year added when it is not this one's), so that a sentence can say each its own way.
pub enum Day {
    Today,
    Yesterday,
    On(String),
}

/// The day a moment fell on, for the person.
pub fn day_of(at: Timestamp) -> Day {
    let then = date(at);
    let today = Date::new_0();
    let same_day = |a: &Date, b: &Date| {
        a.get_full_year() == b.get_full_year() && a.get_month() == b.get_month() && a.get_date() == b.get_date()
    };
    if same_day(&then, &today) {
        return Day::Today;
    }
    let yesterday = Date::new(&JsValue::from_f64(today.get_time() - 86_400_000.0));
    if same_day(&then, &yesterday) {
        return Day::Yesterday;
    }
    let mut parts = vec![("weekday", "long"), ("day", "numeric"), ("month", "long")];
    if then.get_full_year() != today.get_full_year() {
        parts.push(("year", "numeric"));
    }
    Day::On(then.to_locale_date_string(&crate::i18n::locale(), &options(&parts)).into())
}

/// The day, for the dividers between days: `Today`, `Yesterday`, or `Monday 9 November`.
pub fn day(at: Timestamp) -> String {
    match day_of(at) {
        Day::Today => crate::i18n::tr("Today").to_owned(),
        Day::Yesterday => crate::i18n::tr("Yesterday").to_owned(),
        Day::On(day) => day,
    }
}

/// Whether two moments fall on the same day, for the person.
pub fn same_day(a: Timestamp, b: Timestamp) -> bool {
    let (a, b) = (date(a), date(b));
    a.get_full_year() == b.get_full_year() && a.get_month() == b.get_month() && a.get_date() == b.get_date()
}

/// The day a moment falls on in UTC, short, for counts kept by UTC day: `Tue, Nov 17` (as the language shown writes it).
pub fn utc_day(at: Timestamp) -> String {
    let parts = [("weekday", "short"), ("day", "numeric"), ("month", "short"), ("timeZone", "UTC")];
    date(at).to_locale_date_string(&crate::i18n::locale(), &options(&parts)).into()
}

/// The day a moment fell on, short, for a note's card: `Today`, `Yesterday`, or `Thu, 4 May 23` (as the language shown
/// writes it).
pub fn short_day(at: Timestamp) -> String {
    match day_of(at) {
        Day::Today => crate::i18n::tr("Today").to_owned(),
        Day::Yesterday => crate::i18n::tr("Yesterday").to_owned(),
        Day::On(_) => {
            let parts = [("weekday", "short"), ("day", "numeric"), ("month", "short"), ("year", "2-digit")];
            date(at).to_locale_date_string(&crate::i18n::locale(), &options(&parts)).into()
        }
    }
}

/// The day a moment fell on, abbreviated, for an open note's bar: `Today`, `Yesterday`, or `Wed, Nov 25` (the year
/// added when it is not this one's; as the language shown writes it).
pub fn abbreviated_day(at: Timestamp) -> String {
    match day_of(at) {
        Day::Today => crate::i18n::tr("Today").to_owned(),
        Day::Yesterday => crate::i18n::tr("Yesterday").to_owned(),
        Day::On(_) => {
            let mut parts = vec![("weekday", "short"), ("day", "numeric"), ("month", "short")];
            if date(at).get_full_year() != Date::new_0().get_full_year() {
                parts.push(("year", "numeric"));
            }
            date(at).to_locale_date_string(&crate::i18n::locale(), &options(&parts)).into()
        }
    }
}
