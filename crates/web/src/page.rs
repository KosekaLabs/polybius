//! A channel's pages (HTML files, `.html`): what the frame showing one is given. A page shows in a frame of its own,
//! sandboxed with only `allow-scripts`: its scripts run there, in an origin of their own, so they reach neither
//! Polybius's cookies nor its API. It follows Polybius's theme: the frame's document gets the theme's tokens as CSS
//! variables on its root (with `color-scheme`, and the root's `data-theme` and `data-mode`), and gets them again,
//! through a message, whenever the theme or the mode changes. A page written with those variables matches every theme.

use js_sys::{Function, Object, Reflect};
use sycamore::prelude::*;
use wasm_bindgen::{JsCast, JsValue, prelude::Closure};

/// The theme's tokens a page is given, by name: the base colours as bare RGB triplets (used as `rgb(var(--text))`, or
/// `rgb(var(--accent) / 0.2)`), then whole values: materials, code colours, type, spaces, roundings and motion.
const TOKENS: &[&str] = &[
    "bg",
    "surface",
    "text",
    "muted",
    "faint",
    "border",
    "accent",
    "accent-soft",
    "record",
    "prompt-text",
    "hover",
    "tint",
    "selection",
    "link",
    "mention",
    "accent-strong",
    "record-soft",
    "ready",
    "warm-border",
    "glass",
    "glass-sheen",
    "glass-rim",
    "glass-shade",
    "glass-edge",
    "glass-light",
    "glass-shadow",
    "glass-lift",
    "code-keyword",
    "code-string",
    "code-comment",
    "code-number",
    "code-function",
    "code-type",
    "code-property",
    "code-meta",
    "font-sans",
    "font-mono",
    "space",
    "space-1-5",
    "space-1-4",
    "space-1-3",
    "space-1-2",
    "space-2",
    "space-3",
    "space-4",
    "space-5",
    "space-6",
    "space-8",
    "radius",
    "ease",
    "ease-out",
    "ease-soft",
    "fast",
    "mid",
    "slow",
];

/// The theme and the mode shown now (`data-theme`, `data-mode` on the app's root), and its tokens as a stylesheet.
fn theme() -> (String, String, String) {
    let root = web_sys::window().and_then(|w| w.document()).and_then(|d| d.document_element());
    let attribute = |name: &str| root.as_ref().and_then(|r| r.get_attribute(name)).unwrap_or_default();
    let (theme, mode) = (attribute("data-theme"), attribute("data-mode"));
    let style = root.as_ref().and_then(|r| web_sys::window()?.get_computed_style(r).ok().flatten());
    let tokens: Vec<(&str, String)> = TOKENS
        .iter()
        .map(|name| {
            let value = style
                .as_ref()
                .and_then(|s| s.get_property_value(&format!("--{name}")).ok())
                .map(|v| v.trim().to_owned())
                .unwrap_or_default();
            (*name, value)
        })
        .collect();
    let origin = web_sys::window().and_then(|w| w.location().origin().ok()).unwrap_or_default();
    let css = stylesheet(&mode, &tokens, &origin);
    (theme, mode, css)
}

/// The stylesheet a page is given: its root's colour scheme and the theme's tokens, Polybius's typefaces, and the type
/// and colour of text by default (without weight: anything the page says of them wins).
fn stylesheet(mode: &str, tokens: &[(&str, String)], origin: &str) -> String {
    let scheme = if mode == "dark" { "dark" } else { "light" };
    let mut css = format!(":root{{color-scheme:{scheme};");
    for (name, value) in tokens.iter().filter(|(_, value)| !value.is_empty()) {
        css.push_str(&format!("--{name}:{value};"));
    }
    css.push('}');
    for (family, file) in [("Geist", "geist"), ("Geist Mono", "geist-mono")] {
        css.push_str(&format!(
            "@font-face{{font-family:\"{family}\";src:url(\"{origin}/fonts/{file}.woff2\") format(\"woff2\");\
             font-weight:100 900;font-style:normal;font-display:swap}}"
        ));
    }
    css.push_str(":where(html){font-family:var(--font-sans,system-ui,sans-serif);color:rgb(var(--text,10 10 10))}");
    // (Nothing in it may close its <style> element.)
    css.replace('<', "\\3c ")
}

/// Where the theme goes in a page: just inside its `<head>`, else its `<html>`, else after its doctype, else at its
/// start, so that what the page itself says comes after it, and wins.
fn theme_place(html: &str) -> usize {
    // (Lowered in ASCII only, so every place in it is the same in the page.)
    let lower = html.to_ascii_lowercase();
    let after_tag = |name: &str| {
        let mut from = 0;
        while let Some(found) = lower[from..].find(name) {
            let at = from + found;
            if matches!(lower.as_bytes().get(at + name.len()), Some(b'>' | b' ' | b'\t' | b'\n' | b'\r' | b'/')) {
                return lower[at..].find('>').map(|end| at + end + 1);
            }
            from = at + name.len();
        }
        None
    };
    after_tag("<head").or_else(|| after_tag("<html")).or_else(|| after_tag("<!doctype")).unwrap_or(0)
}

/// A JavaScript string, safe inside a <script> element.
fn script_string(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into()).replace('<', "\\u003c")
}

/// The page as its frame is given it: with the theme shown now, and what takes the next one.
pub fn srcdoc(html: &str) -> String {
    let (theme, mode, css) = theme();
    let block = format!(
        "<style data-polybius-theme>{css}</style><script>(()=>{{const root=document.documentElement;\
         root.dataset.theme={theme};root.dataset.mode={mode};addEventListener(\"message\",(event)=>{{\
         const data=event.data;if(event.source!==parent||!data||data.polybius!==\"theme\")return;\
         root.dataset.theme=data.theme;root.dataset.mode=data.mode;\
         const sheet=document.querySelector(\"style[data-polybius-theme]\");if(sheet)sheet.textContent=data.css}})}})()\
         </script>",
        theme = script_string(&theme),
        mode = script_string(&mode),
    );
    let at = theme_place(html);
    format!("{}{block}{}", &html[..at], &html[at..])
}

/// Sends the theme shown now to the page in `frame`.
fn send_theme(frame: &web_sys::Node) {
    let Ok(window) = Reflect::get(frame, &JsValue::from_str("contentWindow")) else { return };
    if window.is_null() || window.is_undefined() {
        return;
    }
    let (theme, mode, css) = theme();
    let message = Object::new();
    for (key, value) in [("polybius", "theme"), ("theme", &theme), ("mode", &mode), ("css", &css)] {
        let _ = Reflect::set(&message, &JsValue::from_str(key), &JsValue::from_str(value));
    }
    // (The frame's origin is its own, opaque: no address names it. What goes is only the theme.)
    if let Some(post) =
        Reflect::get(&window, &JsValue::from_str("postMessage")).ok().and_then(|f| f.dyn_into::<Function>().ok())
    {
        let _ = post.call2(&window, &message, &JsValue::from_str("*"));
    }
}

/// Keeps the page in `frame` on the theme shown: whenever the theme or the mode changes, it is told the new one. Ends
/// with the scope.
pub fn follow_theme(frame: NodeRef) {
    let Some(root) = web_sys::window().and_then(|w| w.document()).and_then(|d| d.document_element()) else { return };
    let changed = Closure::<dyn FnMut()>::new(move || {
        if let Some(node) = frame.try_get() {
            send_theme(&node);
        }
    });
    let Ok(observer) = web_sys::MutationObserver::new(changed.as_ref().unchecked_ref()) else { return };
    let options = web_sys::MutationObserverInit::new();
    options.set_attributes(true);
    let names = js_sys::Array::of2(&JsValue::from_str("data-theme"), &JsValue::from_str("data-mode"));
    options.set_attribute_filter(&names);
    if observer.observe_with_options(&root, &options).is_err() {
        return;
    }
    on_cleanup(move || {
        observer.disconnect();
        drop(changed);
    });
}

/// A new page's first version: a title, and styles written with the theme's tokens, saying how.
pub fn starter(title: &str) -> String {
    let title = title.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
    format!(
        r#"<!doctype html>
<html lang="en">
	<head>
		<meta charset="utf-8" />
		<meta name="viewport" content="width=device-width, initial-scale=1" />
		<title>{title}</title>
		<!--
			Polybius shows this page in a frame of its own: its scripts run there, apart from Polybius.
			The page follows Polybius's theme. Its root holds the theme's colours as CSS variables, kept up to date when
			the theme or the mode changes: the base colours as RGB values, used as rgb(var(--text)) or
			rgb(var(--accent) / 0.2) (--bg, --surface, --text, --muted, --faint, --border, --accent, --accent-soft,
			--record), and whole values (--link, --hover, --glass, --glass-edge, --font-sans, --font-mono, --space,
			--radius...). The root also says data-theme and data-mode (light or dark).
		-->
		<style>
			body {{
				margin: 0;
				padding: var(--space-3);
				font-family: var(--font-sans);
				color: rgb(var(--text));
				line-height: 1.5;
			}}

			h1 {{
				margin: 0 0 var(--space-2);
				font-size: 1.5rem;
				letter-spacing: -0.01em;
			}}

			.card {{
				padding: var(--space-2);
				border-radius: var(--radius);
				background: var(--glass);
				box-shadow: 0 0 0 1px var(--glass-edge);
			}}

			.muted {{
				color: rgb(var(--muted));
			}}

			a {{
				color: var(--link);
			}}
		</style>
	</head>
	<body>
		<h1>{title}</h1>
		<div class="card">
			<p>A page of this channel.</p>
			<p class="muted">Write it in Code. It follows the theme.</p>
		</div>
	</body>
</html>
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_theme_goes_first_in_the_head() {
        let page = "<!DOCTYPE html>\n<html lang=\"en\">\n<HEAD>\n<title>x</title></head><body><header>h</header></body>";
        assert_eq!(&page[..theme_place(page)], "<!DOCTYPE html>\n<html lang=\"en\">\n<HEAD>");
        // A <header> is no <head>; without a head, inside the html element; without either, after the doctype.
        let no_head = "<html><body><header>h</header></body></html>";
        assert_eq!(&no_head[..theme_place(no_head)], "<html>");
        let bare = "<!doctype html><p>Hi</p>";
        assert_eq!(&bare[..theme_place(bare)], "<!doctype html>");
        assert_eq!(theme_place("<p>Hi</p>"), 0);
        assert_eq!(theme_place("<head data-x=\"1\">é"), "<head data-x=\"1\">".len());
    }

    #[test]
    fn the_stylesheet_holds_the_tokens_and_cannot_close() {
        let css = stylesheet(
            "dark",
            &[("bg", "8 8 8".into()), ("faint", String::new()), ("x", "</style>".into())],
            "https://p.example",
        );
        assert!(css.starts_with(":root{color-scheme:dark;--bg:8 8 8;"));
        assert!(!css.contains("--faint"), "a token with no value is left out");
        assert!(css.contains("url(\"https://p.example/fonts/geist.woff2\")"));
        assert!(!css.contains('<'));
        assert!(stylesheet("light", &[], "").starts_with(":root{color-scheme:light;}"));
    }

    #[test]
    fn script_strings_stay_inside_their_script() {
        assert_eq!(script_string("mono"), "\"mono\"");
        assert!(!script_string("</script><b>").contains('<'));
    }

    #[test]
    fn a_new_page_is_titled_safely() {
        let page = starter("Q&A <3");
        assert!(page.contains("<title>Q&amp;A &lt;3</title>"));
        assert!(page.contains("<h1>Q&amp;A &lt;3</h1>"));
        assert!(page.starts_with("<!doctype html>"));
        assert!(page.contains("rgb(var(--text))"));
    }
}
