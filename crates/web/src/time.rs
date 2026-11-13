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

/// The time of day: `14:05` (or `2:05 PM`, as the person's language writes it).
pub fn clock(at: Timestamp) -> String {
    date(at).to_locale_time_string_with_options("default", &options(&[("hour", "numeric"), ("minute", "2-digit")])).into()
}

/// The day, for the dividers between days: `Today`, `Yesterday`, or `Monday 9 November`.
pub fn day(at: Timestamp) -> String {
    let then = date(at);
    let today = Date::new_0();
    let same_day = |a: &Date, b: &Date| {
        a.get_full_year() == b.get_full_year() && a.get_month() == b.get_month() && a.get_date() == b.get_date()
    };
    if same_day(&then, &today) {
        return "Today".into();
    }
    let yesterday = Date::new(&JsValue::from_f64(today.get_time() - 86_400_000.0));
    if same_day(&then, &yesterday) {
        return "Yesterday".into();
    }
    let mut parts = vec![("weekday", "long"), ("day", "numeric"), ("month", "long")];
    if then.get_full_year() != today.get_full_year() {
        parts.push(("year", "numeric"));
    }
    then.to_locale_date_string("default", &options(&parts)).into()
}

/// Whether two moments fall on the same day, for the person.
pub fn same_day(a: Timestamp, b: Timestamp) -> bool {
    let (a, b) = (date(a), date(b));
    a.get_full_year() == b.get_full_year() && a.get_month() == b.get_month() && a.get_date() == b.get_date()
}
