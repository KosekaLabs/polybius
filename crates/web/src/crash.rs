//! What a bug that stops the app shows. A panic in the app's code (Rust, compiled to WebAssembly) stops it where it
//! was, half-way through an update, and the page then silently takes no more clicks. Instead, a notice says so over
//! everything and offers to reload (what is being written is kept on the device, `keep.rs`), and the panic's words go
//! to the browser's console, with a short form of them on the notice, for whoever fixes it. Made with the page's own
//! calls, never with the app's (which may be what broke), and never panicking itself. What breaks the app other than a
//! panic (its stack exhausted, a trap) shows the same notice, from `public/ui/crash.js`.

use std::cell::Cell;

use wasm_bindgen::prelude::*;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = console, js_name = error)]
    fn console_error(message: &str);
}

/// The most of the panic's words the notice shows (the console has them all).
const SHOWN_CHARS: usize = 240;

/// The panic's words and where it happened, in one line.
pub fn describe(message: Option<&str>, location: Option<(&str, u32)>) -> String {
    let message = message.map(str::trim).filter(|m| !m.is_empty()).unwrap_or("a panic");
    match location {
        Some((file, line)) => format!("{message} ({file}:{line})"),
        None => message.to_owned(),
    }
}

/// At most `most` characters of `text`, cut on a character, with an ellipsis when cut.
pub fn shortened(text: &str, most: usize) -> String {
    if text.chars().count() <= most {
        return text.to_owned();
    }
    let mut cut: String = text.chars().take(most.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// From now on, a panic shows the notice (once) and logs its words.
pub fn show_on_panic() {
    std::panic::set_hook(Box::new(|info| {
        let payload = info.payload();
        let message = payload.downcast_ref::<&str>().copied().or_else(|| payload.downcast_ref::<String>().map(String::as_str));
        let words = describe(message, info.location().map(|l| (l.file(), l.line())));
        console_error(&format!("Polybius stopped: {words}"));
        // A cross-fade under way would keep its picture over the notice.
        crate::transition::drop_running();
        show(&words);
    }));
}

fn show(words: &str) {
    thread_local!(static SHOWN: Cell<bool> = const { Cell::new(false) });
    if SHOWN.try_with(|s| s.replace(true)).unwrap_or(true) {
        return;
    }
    let Some(window) = web_sys::window() else { return };
    let Some(document) = window.document() else { return };
    let Some(body) = document.body() else { return };
    // (Shown already, by `public/ui/crash.js`, which catches what breaks the app other than a panic.)
    if document.query_selector(".crash").ok().flatten().is_some() {
        return;
    }
    let make = |tag: &str, class: &str, text: &str| {
        let element = document.create_element(tag).ok()?;
        element.set_class_name(class);
        if !text.is_empty() {
            element.set_text_content(Some(text));
        }
        Some(element)
    };
    let (Some(notice), Some(said), Some(title), Some(detail), Some(reload)) = (
        make("div", "crash glass", ""),
        make("div", "crash-words", ""),
        make("p", "crash-title", crate::i18n::tr("Polybius hit a bug and stopped responding.")),
        make("p", "crash-detail", &shortened(words, SHOWN_CHARS)),
        make("a", "btn btn-small btn-primary shrink-0", crate::i18n::tr("Reload")),
    ) else {
        return;
    };
    let _ = notice.set_attribute("role", "alert");
    // (A link to the page itself: it reloads without the app's code, which may be what broke.)
    let here = window.location().href().unwrap_or_else(|_| "/".to_owned());
    let _ = reload.set_attribute("href", &here);
    let _ = said.append_child(&title);
    let _ = said.append_child(&detail);
    let _ = notice.append_child(&said);
    let _ = notice.append_child(&reload);
    let _ = body.append_child(&notice);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_words_name_the_place() {
        assert_eq!(describe(Some("signal was disposed"), Some(("src/x.rs", 12))), "signal was disposed (src/x.rs:12)");
        assert_eq!(describe(None, Some(("src/x.rs", 3))), "a panic (src/x.rs:3)");
        assert_eq!(describe(Some("  "), None), "a panic");
    }

    #[test]
    fn long_words_are_cut_on_a_character() {
        assert_eq!(shortened("short", 10), "short");
        assert_eq!(shortened("éééééééééé", 5), "éééé…");
        assert_eq!(shortened("abc", 3), "abc");
    }
}
