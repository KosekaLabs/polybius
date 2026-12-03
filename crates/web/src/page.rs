//! A channel's pages (HTML files, `.html`): what the frame showing one is given. A page shows in a frame of its own,
//! sandboxed with only `allow-scripts` and the popups its web links open (`allow-popups`, and
//! `allow-popups-to-escape-sandbox` so the site opened works as in any tab): its scripts run there, in an origin of
//! their own, so they reach neither Polybius's cookies nor its API. It follows Polybius's theme: the frame's document gets the theme's tokens as CSS
//! variables on its root (with `color-scheme`, and the root's `data-theme` and `data-mode`), and gets them again,
//! through a message, whenever the theme or the mode changes. A page written with those variables matches every theme.
//!
//! A page may also read its channel's data folder, read only, as the person viewing it may (the channel's people): its
//! frame is given `polybius.data` (`read`, `json`, `list`), which asks Polybius's own page by a message, and that page
//! reads the file or the folder through the server's routes for the data folder (`serve_data`), and answers. The
//! frame's own origin reaches no route itself, and its requests carry a mark only the page Polybius gave it knows, so
//! anything else shown in its frame later is not answered. Nothing is ever written, and nothing outside the data folder
//! of the channel the page is in is read.
//!
//! A page's links are its own: the frame's document has no address of its own to go to (a link resolves against
//! Polybius's), so a script given with the theme takes their clicks. A link to a place in the page (`#section`) scrolls
//! there, a link to the web (`http://`, `https://`) opens in a new tab, apart from the page and from Polybius
//! (`noopener`, `noreferrer`), and any other link goes nowhere: none ever loads Polybius inside the frame. A page that
//! handles a click itself (cancelling it, or stopping it from going further) keeps it.

use std::{cell::Cell, rc::Rc};

use js_sys::{Function, Object, Reflect};
use polybius_protocol::{DataListing, Id};
use sycamore::prelude::*;
use wasm_bindgen::{JsCast, JsValue, prelude::Closure};
use wasm_bindgen_futures::spawn_local;

use crate::i18n::tr;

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

/// What a page is given to read its channel's data folder, `polybius.data`: `read(path)` answers a file's text,
/// `json(path)` the file read as JSON, `list(path)` what a folder holds (`{entries: [{name, folder, size, modified}],
/// left_out}`, its top when `path` is empty); each a promise, refused with an error saying why. Its requests carry the
/// frame's mark (`TOKEN`), answered by `serve_data`.
const DATA_HELPER: &str = "(()=>{const token=TOKEN,waiting=new Map();let next=0;\
addEventListener(\"message\",(event)=>{const data=event.data;\
if(event.source!==parent||!data||data.polybius!==\"data\")return;\
const found=waiting.get(data.id);if(!found)return;waiting.delete(data.id);clearTimeout(found[2]);\
if(data.ok)found[0](data.value);else found[1](new Error(data.error))});\
const ask=(op,path)=>new Promise((resolve,reject)=>{const id=++next;\
const timer=setTimeout(()=>{waiting.delete(id);reject(new Error(SLOW))},60000);\
waiting.set(id,[resolve,reject,timer]);\
parent.postMessage({polybius:\"data\",token,id,op,path:String(path??\"\")},\"*\")});\
const data=Object.freeze({read:(path)=>ask(\"read\",path),\
json:(path)=>ask(\"read\",path).then((text)=>JSON.parse(text)),list:(path)=>ask(\"list\",path)});\
window.polybius=Object.freeze({data})})()";

/// What takes a page's link clicks (see the module's notes). Taken first, as the click begins: a link to the web gets
/// `target="_blank"` and `rel="noopener noreferrer"` for that click only (its own back after), and the browser opens it
/// unless the page cancels the click; a `javascript:` link is left to run in the page. Any other link is followed to
/// the click's end: if no handler of the page cancelled it, it is cancelled then, and a link to a place in the page
/// scrolls there (the element with that id, else the link named so, else the top for `#` and `#top`). A handler that
/// stops the click from going further cancels it as well, and scrolls nowhere: it handled it.
const LINKS_HELPER: &str = "(()=>{const web=/^https?:\\/\\//i;let clicked=null;\
const linkOf=(event)=>{const at=event.target,element=at instanceof Element?at:at&&at.parentElement;\
const link=element&&element.closest(\"a[href],area[href]\");if(!link)return null;\
const href=(link.getAttribute(\"href\")||\"\").trim();return/^javascript:/i.test(href)?null:{link,href}};\
const go=(raw)=>{let name=raw;try{name=decodeURIComponent(raw)}catch(error){}\
const target=document.getElementById(name)||document.getElementById(raw)||\
Array.from(document.getElementsByName(name)).find((element)=>element.localName===\"a\");\
if(target)target.scrollIntoView();else if(name===\"\"||name.toLowerCase()===\"top\")window.scrollTo(0,0)};\
const restore=(link,name,value)=>{if(value===null)link.removeAttribute(name);else link.setAttribute(name,value)};\
addEventListener(\"click\",(event)=>{const found=linkOf(event);if(!found)return;const{link,href}=found;\
if(web.test(href)){const target=link.getAttribute(\"target\"),rel=link.getAttribute(\"rel\");\
link.setAttribute(\"target\",\"_blank\");link.setAttribute(\"rel\",\"noopener noreferrer\");\
setTimeout(()=>{restore(link,\"target\",target);restore(link,\"rel\",rel)});return}\
clicked={event,href};const cancel=()=>Event.prototype.preventDefault.call(event);\
for(const name of[\"stopPropagation\",\"stopImmediatePropagation\"]){const own=event[name];\
event[name]=function(){cancel();return own.call(event)}}\
const bubble=Object.getOwnPropertyDescriptor(Event.prototype,\"cancelBubble\");\
if(bubble)Object.defineProperty(event,\"cancelBubble\",{configurable:true,get:()=>bubble.get.call(event),\
set:(value)=>{if(value)cancel();bubble.set.call(event,value)}})},true);\
addEventListener(\"click\",(event)=>{if(!clicked||clicked.event!==event)return;const href=clicked.href;clicked=null;\
if(event.defaultPrevented)return;event.preventDefault();if(href.startsWith(\"#\"))go(href.slice(1))});\
addEventListener(\"auxclick\",(event)=>{const found=linkOf(event);if(found&&!web.test(found.href))event.preventDefault()},true)})()";

/// A new mark for a page's frame (see `serve_data`): not a secret from the page, only from anything else.
pub fn token() -> String {
    let part = || format!("{:013x}", (js_sys::Math::random() * (1u64 << 52) as f64) as u64);
    format!("{}{}", part(), part())
}

/// The page as its frame is given it: with the theme shown now, and what takes the next one, what takes its links'
/// clicks, and the means to read its channel's data folder, its requests marked with `token`.
pub fn srcdoc(html: &str, token: &str) -> String {
    let (theme, mode, css) = theme();
    given(html, &theme, &mode, &css, token, tr("Polybius did not answer in time."))
}

/// `html` as its frame is given it (see `srcdoc`), with the theme `theme` in the mode `mode` (its stylesheet `css`),
/// the frame's mark `token`, and what a reading Polybius does not answer in time says (`slow`).
fn given(html: &str, theme: &str, mode: &str, css: &str, token: &str, slow: &str) -> String {
    let helper = DATA_HELPER.replacen("TOKEN", &script_string(token), 1).replacen("SLOW", &script_string(slow), 1);
    let block = format!(
        "<style data-polybius-theme>{css}</style><script>(()=>{{const root=document.documentElement;\
         root.dataset.theme={theme};root.dataset.mode={mode};addEventListener(\"message\",(event)=>{{\
         const data=event.data;if(event.source!==parent||!data||data.polybius!==\"theme\")return;\
         root.dataset.theme=data.theme;root.dataset.mode=data.mode;\
         const sheet=document.querySelector(\"style[data-polybius-theme]\");if(sheet)sheet.textContent=data.css}})}})();\
         {LINKS_HELPER};{helper}</script>",
        theme = script_string(theme),
        mode = script_string(mode),
    );
    let at = theme_place(html);
    format!("{}{block}{}", &html[..at], &html[at..])
}

/// The most a page reads of one file of its data folder, in bytes: a larger one is refused (the server says so).
pub const READ_LARGEST: u64 = 16 * 1024 * 1024;
/// How many readings one page may have under way at once.
const READS_AT_ONCE: usize = 8;

/// A path in the data folder as a page names it, made plain: its names between single `/`, none of them `.` or `..`
/// (the top is the empty path). Refused when it would go up, or holds what no name may.
fn data_path(raw: &str) -> Result<String, &'static str> {
    if raw.len() > 4096 {
        return Err("long");
    }
    let mut parts = Vec::new();
    for part in raw.split('/').filter(|p| !p.is_empty()) {
        if part == "." || part == ".." || part.contains('\0') {
            return Err("up");
        }
        parts.push(part);
    }
    Ok(parts.join("/"))
}

/// What a reading asked by a page is, if it is one Polybius answers: `read` a file, or `list` a folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reading {
    Read,
    List,
}

impl Reading {
    fn named(op: &str) -> Option<Reading> {
        match op {
            "read" => Some(Reading::Read),
            "list" => Some(Reading::List),
            _ => None,
        }
    }

    /// The server's route for it, in the data folder of `channel`.
    fn url(self, channel: Id, path: &str) -> String {
        let path = crate::markdown::encode(path);
        match self {
            Reading::Read => format!("/api/channels/{channel}/data/file?path={path}&largest={READ_LARGEST}"),
            Reading::List => format!("/api/channels/{channel}/data/list?path={path}"),
        }
    }
}

/// Reads for the page: a file's text, or a folder's listing as a JavaScript value; else the sentence saying why not.
async fn reading(how: Reading, channel: Id, path: &str) -> Result<JsValue, String> {
    let url = how.url(channel, path);
    match how {
        Reading::Read => {
            let bytes = crate::api::get_bytes(&url).await.map_err(|e| e.message)?;
            Ok(JsValue::from_str(&String::from_utf8_lossy(&bytes)))
        }
        Reading::List => {
            let listing = crate::api::get::<DataListing>(&url).await.map_err(|e| e.message)?;
            let json = serde_json::to_string(&listing).map_err(|_| tr("The folder could not be read.").to_owned())?;
            js_sys::JSON::parse(&json).map_err(|_| tr("The folder could not be read.").to_owned())
        }
    }
}

/// Answers the page in `frame` (its window `page`): request `id`, with what was read or why not.
fn answer(page: &JsValue, id: &JsValue, result: Result<JsValue, String>) {
    let message = Object::new();
    let set = |key: &str, value: &JsValue| {
        let _ = Reflect::set(&message, &JsValue::from_str(key), value);
    };
    set("polybius", &JsValue::from_str("data"));
    set("id", id);
    match result {
        Ok(value) => {
            set("ok", &JsValue::TRUE);
            set("value", &value);
        }
        Err(why) => {
            set("ok", &JsValue::FALSE);
            set("error", &JsValue::from_str(&why));
        }
    }
    if let Some(post) = Reflect::get(page, &JsValue::from_str("postMessage")).ok().and_then(|f| f.dyn_into::<Function>().ok()) {
        let _ = post.call2(page, &message, &JsValue::from_str("*"));
    }
}

/// Answers the page in `frame`, of the channel `channel`, when it asks to read its data folder (`polybius.data`): only
/// the page shown in that frame, only with the mark it was given (`token`), only inside that channel's data folder, read
/// only, `READS_AT_ONCE` at a time; the server then reads as the person viewing it, who must be in the channel. Ends with
/// the scope.
pub fn serve_data(frame: NodeRef, channel: Id, token: String) {
    let Some(window) = web_sys::window() else { return };
    let under_way = Rc::new(Cell::new(0usize));
    let asked = Closure::<dyn FnMut(web_sys::MessageEvent)>::new(move |event: web_sys::MessageEvent| {
        let Some(node) = frame.try_get() else { return };
        let Ok(page) = Reflect::get(&node, &JsValue::from_str("contentWindow")) else { return };
        if page.is_null() || page.is_undefined() || !event.source().is_some_and(|source| Object::is(&source, &page)) {
            return;
        }
        let data = event.data();
        if !data.is_object() {
            return;
        }
        let text = |name: &str| Reflect::get(&data, &JsValue::from_str(name)).ok().and_then(|v| v.as_string());
        if text("polybius").as_deref() != Some("data") || text("token").as_deref() != Some(token.as_str()) {
            return;
        }
        let id = Reflect::get(&data, &JsValue::from_str("id")).unwrap_or(JsValue::NULL);
        let Some(how) = text("op").as_deref().and_then(Reading::named) else {
            answer(&page, &id, Err(tr("A page can only read or list its channel's data folder.").to_owned()));
            return;
        };
        let Ok(path) = data_path(&text("path").unwrap_or_default()) else {
            answer(&page, &id, Err(tr("A page reads only inside its channel's data folder.").to_owned()));
            return;
        };
        if under_way.get() >= READS_AT_ONCE {
            answer(&page, &id, Err(tr("Too many readings at once. Wait for one to end.").to_owned()));
            return;
        }
        under_way.set(under_way.get() + 1);
        let under_way = under_way.clone();
        spawn_local(async move {
            let result = reading(how, channel, &path).await;
            under_way.set(under_way.get() - 1);
            answer(&page, &id, result);
        });
    });
    if window.add_event_listener_with_callback("message", asked.as_ref().unchecked_ref()).is_err() {
        return;
    }
    on_cleanup(move || {
        let _ = window.remove_event_listener_with_callback("message", asked.as_ref().unchecked_ref());
        drop(asked);
    });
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
			It may read its channel's data folder, read only, as the person viewing it may: each of these answers a
			promise: await polybius.data.read("runs/log.txt") (a file's text), polybius.data.json("state.json") (a file
			read as JSON), polybius.data.list("runs") (a folder's entries: name, folder, size, modified).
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
    fn a_page_reads_only_inside_its_data_folder() {
        assert_eq!(data_path(""), Ok(String::new()));
        assert_eq!(data_path("/tests//state/programme.json"), Ok("tests/state/programme.json".into()));
        assert_eq!(data_path("runs/b3/"), Ok("runs/b3".into()));
        for up in ["..", "runs/../..", "./x", "a/./b", "a\0b", "x".repeat(5000).as_str()] {
            assert!(data_path(up).is_err(), "{up:?}");
        }
        assert_eq!(Reading::named("read"), Some(Reading::Read));
        assert_eq!(Reading::named("write"), None);
        let channel = polybius_protocol::testing::c(2);
        assert_eq!(
            Reading::Read.url(channel, "audit/loop runs/curve.json"),
            format!("/api/channels/{channel}/data/file?path=audit/loop%20runs/curve.json&largest={READ_LARGEST}")
        );
        assert_eq!(Reading::List.url(channel, ""), format!("/api/channels/{channel}/data/list?path="));
    }

    #[test]
    fn the_data_helper_is_marked_and_stays_inside_its_script() {
        let helper = DATA_HELPER.replacen("TOKEN", &script_string("</script>"), 1).replacen("SLOW", &script_string("x"), 1);
        assert!(!helper.contains('<'));
        assert!(!helper.contains("TOKEN") && !helper.contains("SLOW"));
        assert!(helper.contains("window.polybius=Object.freeze({data})"));
    }

    #[test]
    fn a_page_is_given_what_takes_its_links_before_its_own_scripts() {
        let page = "<!doctype html><html><head><script>mine()</script></head><body><a href=\"#end\">End</a></body></html>";
        let given = given(page, "sand", "dark", ":root{}", "t0k", "Slow.");
        let (before, after) = given.split_once("<head>").unwrap();
        assert_eq!(before, "<!doctype html><html>");
        // One script of Polybius's, first in the head: the theme, the links, then the data folder; the page after it.
        let ours = after.split_once("<script>mine()").unwrap().0;
        assert_eq!(ours.matches("<script>").count(), 1);
        assert_eq!(ours.matches("</script>").count(), 1);
        assert!(ours.contains(LINKS_HELPER) && ours.contains("window.polybius=Object.freeze({data})"));
        assert!(ours.find(LINKS_HELPER) < ours.find("window.polybius"));
        assert!(ours.contains("root.dataset.theme=\"sand\"") && ours.contains("\"t0k\"") && ours.contains("\"Slow.\""));
        assert!(given.ends_with("<a href=\"#end\">End</a></body></html>"), "the page itself is untouched");
    }

    #[test]
    fn links_go_to_their_place_in_the_page_or_a_new_tab_and_never_load_polybius() {
        // Nothing in it may close its <script> element.
        assert!(!LINKS_HELPER.contains('<'));
        // Clicks are taken first, as they begin; middle clicks too.
        assert!(LINKS_HELPER.contains("addEventListener(\"click\",(event)=>{const found=linkOf(event)"));
        assert!(LINKS_HELPER.contains("},true);") && LINKS_HELPER.contains("addEventListener(\"auxclick\""));
        // Web links (http and https only) open in a new tab, apart from the page; others are cancelled.
        assert!(LINKS_HELPER.starts_with("(()=>{const web=/^https?:\\/\\//i;"));
        assert!(LINKS_HELPER.contains("\"target\",\"_blank\"") && LINKS_HELPER.contains("\"noopener noreferrer\""));
        assert!(LINKS_HELPER.contains("event.preventDefault();if(href.startsWith(\"#\"))go(href.slice(1))"));
        // A page that handles the click itself keeps it.
        assert!(LINKS_HELPER.contains("if(event.defaultPrevented)return;"));
        assert!(
            LINKS_HELPER.contains("\"stopPropagation\",\"stopImmediatePropagation\"") && LINKS_HELPER.contains("cancelBubble")
        );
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
