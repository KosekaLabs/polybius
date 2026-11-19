//! Tells the server where the person is, for their time (`PUT /api/me/whereabouts`): the time zone the device is set
//! to, as the connection opens and each time the page shows again (a laptop carried to another zone); and where the
//! device is, if the person lets Polybius know (the browser asks them once, then remembers), at most once an hour.
//! Agents then say every time in the person's own time, and know where they are when the person asks.

use js_sys::{Function, Object, Reflect};
use polybius_protocol::Whereabouts;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::spawn_local;

/// How often a device's place is asked again, in milliseconds.
const PLACE_EVERY: f64 = 3_600_000.0;

thread_local! {
    /// What was said last: the time zone, and when the place was.
    static SAID: std::cell::RefCell<(String, f64)> = const { std::cell::RefCell::new((String::new(), 0.0)) };
}

/// The device's time zone, by its IANA name (`Europe/Brussels`), as the browser has it.
pub fn time_zone() -> Option<String> {
    let format = js_sys::Intl::DateTimeFormat::new(&js_sys::Array::new(), &Object::new());
    let options = format.resolved_options();
    Reflect::get(&options, &JsValue::from_str("timeZone")).ok()?.as_string().filter(|z| !z.is_empty())
}

fn send(said: Whereabouts) {
    spawn_local(async move {
        let _ = crate::api::put::<Whereabouts>("/api/me/whereabouts", &said).await;
    });
}

/// Says the time zone if it changed, and asks the place if an hour went by.
fn tell() {
    let zone = time_zone().unwrap_or_default();
    let now = js_sys::Date::now();
    let (zone_changed, place_due) = SAID.with(|said| {
        let said = said.borrow();
        (said.0 != zone, now - said.1 >= PLACE_EVERY)
    });
    if zone_changed && !zone.is_empty() {
        SAID.with(|said| said.borrow_mut().0.clone_from(&zone));
        send(Whereabouts { time_zone: Some(zone), ..Default::default() });
    }
    if place_due {
        SAID.with(|said| said.borrow_mut().1 = now);
        ask_place();
    }
}

/// Asks the browser where the device is (it asks the person the first time): said if they let it, forgotten if not.
fn ask_place() {
    let Some(window) = web_sys::window() else { return };
    let navigator = window.navigator();
    let Ok(geolocation) = Reflect::get(&navigator, &JsValue::from_str("geolocation")) else { return };
    if geolocation.is_undefined() || geolocation.is_null() {
        return;
    }
    let Ok(get) = Reflect::get(&geolocation, &JsValue::from_str("getCurrentPosition")) else { return };
    let Ok(get) = get.dyn_into::<Function>() else { return };
    let found = Closure::once_into_js(move |position: JsValue| {
        let coords = Reflect::get(&position, &JsValue::from_str("coords")).unwrap_or(JsValue::UNDEFINED);
        let number = |name: &str| Reflect::get(&coords, &JsValue::from_str(name)).ok().and_then(|v| v.as_f64());
        if let (Some(latitude), Some(longitude)) = (number("latitude"), number("longitude")) {
            send(Whereabouts {
                latitude: Some(latitude),
                longitude: Some(longitude),
                accuracy: number("accuracy"),
                ..Default::default()
            });
        }
    });
    let refused = Closure::once_into_js(move |error: JsValue| {
        // (1: the person said no, or the browser may not ask. A place not found this time is kept as it was.)
        let code = Reflect::get(&error, &JsValue::from_str("code")).ok().and_then(|c| c.as_f64());
        if code == Some(1.0) {
            send(Whereabouts { no_location: true, ..Default::default() });
        }
    });
    let options = Object::new();
    // About a kilometre is enough: no need for the device's most precise (and costly) reading.
    let _ = Reflect::set(&options, &JsValue::from_str("enableHighAccuracy"), &JsValue::FALSE);
    let _ = Reflect::set(&options, &JsValue::from_str("maximumAge"), &JsValue::from_f64(PLACE_EVERY));
    let _ = Reflect::set(&options, &JsValue::from_str("timeout"), &JsValue::from_f64(30_000.0));
    let _ = get.call3(&geolocation, &found, &refused, &options);
}

/// Tells the server where the person is now, and again each time the page shows (listening once for the page's life).
pub fn watch() {
    thread_local!(static LISTENING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    // (Each connection says the zone again: another person may have signed in on this page.)
    SAID.with(|said| said.borrow_mut().0.clear());
    tell();
    if LISTENING.with(|l| l.replace(true)) {
        return;
    }
    let Some(document) = web_sys::window().and_then(|w| w.document()) else { return };
    let on_change = Closure::<dyn FnMut()>::new(|| {
        if web_sys::window().and_then(|w| w.document()).is_some_and(|d| !d.hidden()) {
            tell();
        }
    });
    let _ = document.add_event_listener_with_callback("visibilitychange", on_change.as_ref().unchecked_ref());
    on_change.forget(); // lives as long as the page
}
