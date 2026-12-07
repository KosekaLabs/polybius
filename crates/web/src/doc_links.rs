//! Links to a channel's documents, opened in place: a note, a canvas, a page or any file of a channel's folder opens in
//! that channel's files, rendered, rather than downloaded.
//!
//! - **Its address**, to share or to follow: `/?w=<workspace>&c=<channel>&file=<path>`, and `#<heading>` to open a
//!   note at that section. Opened as a page, it opens the document once the workspace is in (and leaves the address).
//! - **In a message**, `[[#channel/path/to/note.md]]` (or `[[#channel/path#Heading]]`, `[[#channel/path|words]]`), or
//!   such an address written out, shows as a chip like a file's, with the document's icon and name; a click opens it
//!   here. In a note, `[[#channel/path]]` is a link that does the same.
//!
//! Only those in the channel see its documents: anyone else (or a channel that is not there) is told they have no
//! access, and shown nothing of it.
//!
//! Links to a message (`/?m=<id>`) and to a ticket (`/?t=<id>`, by its identifier) are followed here too, from a message,
//! a note or a log, or as the page's own address: the message shows in its conversation (`Store::go_to_message`), the
//! ticket in Tickets (`tickets::go_to`).

use std::cell::RefCell;

use polybius_protocol::{Id, Kind, Named};
use sycamore::prelude::*;
use wasm_bindgen::{JsCast, JsValue, prelude::Closure};

use crate::{
    i18n::{tr, trf},
    markdown::{encode, escape},
    store::{Dialog, Store},
};

/// The event a followed link sends to open a document (its address, as the link has it).
const OPEN_DOC_EVENT: &str = "polybius-open-doc";

/// The event a followed link sends to go to a message (its id).
const OPEN_MESSAGE_EVENT: &str = "polybius-open-message";

/// The event a followed link sends to go to a ticket (its identifier).
const OPEN_TICKET_EVENT: &str = "polybius-open-ticket";

/// A document of a channel, as a link names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocLink {
    /// The workspace, by its slug, when the link names one.
    pub workspace: Option<String>,
    /// The channel, by its slug.
    pub channel: String,
    /// The document's path in the channel's folder.
    pub path: String,
    /// A heading of the note to open it at.
    pub heading: Option<String>,
}

thread_local! {
    /// The server's origin as the page sees it (`https://host`), to tell its own addresses written out in full.
    static ORIGIN: RefCell<Option<String>> = const { RefCell::new(None) };
    /// The document refused last (the person is not in its channel), for the dialog that says so.
    static REFUSED: RefCell<Option<DocLink>> = const { RefCell::new(None) };
}

/// The server's origin, once the page knows it.
fn origin() -> Option<String> {
    ORIGIN.with_borrow(Clone::clone)
}

/// Says the server's origin, as the page would (in tests, which have no page).
#[cfg(test)]
pub fn set_origin(origin: &str) {
    ORIGIN.with_borrow_mut(|o| *o = Some(origin.to_owned()));
}

/// Whether a channel's slug could be one: letters, digits and hyphens (and the dots and underscores of older ones).
fn is_slug(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| c.is_alphanumeric() || "-_.".contains(c))
}

/// A path in a channel's folder, as a link may name it: relative, without `.` or `..` parts, without an empty one.
fn clean_path(path: &str) -> Option<String> {
    let path = path.trim().trim_start_matches('/');
    let fine = !path.is_empty() && path.split('/').all(|part| !part.is_empty() && part != "." && part != "..");
    fine.then(|| path.to_owned())
}

/// What `[[…]]` holds in a message or a note, when it names a channel's document: `#channel/path`, then `#Heading`
/// and `|words` if any. Answers the document and the words to show for it.
pub fn parse_wiki(target: &str) -> Option<(DocLink, Option<String>)> {
    let (target, words) = match target.split_once('|') {
        Some((target, words)) => (target, Some(words.trim().to_owned()).filter(|w| !w.is_empty())),
        None => (target, None),
    };
    let (channel, rest) = target.trim().strip_prefix('#')?.split_once('/')?;
    let (path, heading) = match rest.split_once('#') {
        Some((path, heading)) => (path, Some(heading.trim().to_owned()).filter(|h| !h.is_empty())),
        None => (rest, None),
    };
    let channel = channel.trim();
    if !is_slug(channel) {
        return None;
    }
    let link = DocLink { workspace: None, channel: channel.to_lowercase(), path: clean_path(path)?, heading };
    Some((link, words))
}

/// Decodes what a query or a fragment percent-encodes (`+` a space, as a form writes it).
fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                match u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("zz"), 16) {
                    Ok(byte) => {
                        out.push(byte);
                        i += 2;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            byte => out.push(byte),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The query of an address of the app, as a link or the page's own address has it, and its fragment: on this server
/// (`origin`, when written out in full) or relative (`/?…`, `?…`).
fn query_of<'a>(url: &'a str, origin: Option<&str>) -> Option<(&'a str, Option<&'a str>)> {
    let url = url.trim();
    let rest = match origin.filter(|o| !o.is_empty()).and_then(|o| url.strip_prefix(o)) {
        Some(rest) => rest,
        None if url.starts_with('/') || url.starts_with('?') => url,
        None => return None,
    };
    let query = rest.strip_prefix('/').unwrap_or(rest).strip_prefix('?')?;
    Some(match query.split_once('#') {
        Some((query, fragment)) => (query, Some(fragment)),
        None => (query, None),
    })
}

/// A document's address, as a link or the page's own address has it (see `query_of`), with `c` and `file` in its
/// query, `w` if it names the workspace, and its fragment the heading.
pub fn parse_address(url: &str, origin: Option<&str>) -> Option<DocLink> {
    let (query, fragment) = query_of(url, origin)?;
    let (mut workspace, mut channel, mut path) = (None, None, None);
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let value = decode(value);
        match key {
            "w" => workspace = Some(value).filter(|v| !v.is_empty()),
            "c" => channel = Some(value),
            "file" => path = Some(value),
            _ => {}
        }
    }
    let channel = channel.filter(|c| is_slug(c))?.to_lowercase();
    let heading = fragment.map(decode).map(|h| h.trim().to_owned()).filter(|h| !h.is_empty());
    Some(DocLink { workspace, channel, path: clean_path(&path?)?, heading })
}

/// A document's address, relative to the server: `/?w=<workspace>&c=<channel>&file=<path>`, then `#<heading>`. The
/// workspace is the link's, else the one the page shows.
pub fn address(link: &DocLink) -> String {
    let workspace = link.workspace.clone().or_else(crate::api::workspace);
    let mut out = String::from("/?");
    if let Some(workspace) = workspace {
        out.push_str(&format!("w={}&", encode(&workspace)));
    }
    out.push_str(&format!("c={}&file={}", encode(&link.channel), encode(&link.path)));
    if let Some(heading) = &link.heading {
        out.push('#');
        out.push_str(&encode(heading));
    }
    out
}

/// A link's address, when it is one of a channel's documents on this server.
pub fn from_href(href: &str) -> Option<DocLink> {
    parse_address(href, origin().as_deref())
}

/// What an address of the app (see `query_of`) names by `name` in its query (`m` a message, `t` a ticket), and the
/// workspace it names (`w`), if any.
fn named_in(url: &str, origin: Option<&str>, name: &str) -> Option<(Option<String>, String)> {
    let (query, _) = query_of(url, origin)?;
    let (mut workspace, mut named) = (None, None);
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        match key {
            "w" => workspace = Some(decode(value)).filter(|v| !v.is_empty()),
            key if key == name => named = Some(decode(value)),
            _ => {}
        }
    }
    Some((workspace, named?))
}

/// A message's address, as a link or the page's own address has it (`/?m=<id>`, `w` if it names the workspace), on
/// this server (`origin`, when written out in full) or relative: the workspace it names, and the message. An old link,
/// naming it by the number it had before identifiers, names the identifier made from that number (`Id::of_number`).
pub fn parse_message_address(url: &str, origin: Option<&str>) -> Option<(Option<String>, Id)> {
    let (workspace, message) = named_in(url, origin, "m")?;
    let message = match Named::parse(&message)? {
        Named::Number(n) if n < 1 => return None,
        named => named.id(Kind::Message),
    };
    Some((workspace, message))
}

/// A ticket's address, as a link or the page's own address has it (`/?t=<id>`, `w` if it names the workspace), on this
/// server (`origin`, when written out in full) or relative: the workspace it names, and the ticket's identifier (letters
/// and digits, in any case, as the server takes it: answered in lowercase).
pub fn parse_ticket_address(url: &str, origin: Option<&str>) -> Option<(Option<String>, String)> {
    let (workspace, ticket) = named_in(url, origin, "t")?;
    let ticket = ticket.to_ascii_lowercase();
    let fine = (1..=32).contains(&ticket.len()) && ticket.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    fine.then_some((workspace, ticket))
}

/// An address relative to the server (`message_address`, `ticket_address`) written out in full, to paste anywhere (as it
/// is, while the page does not know its origin yet).
pub fn absolute(address: &str) -> String {
    match origin() {
        Some(origin) => format!("{origin}{address}"),
        None => address.to_owned(),
    }
}

/// A message's address, relative to the server: `/?w=<workspace>&m=<id>` (the workspace the page shows).
pub fn message_address(id: Id) -> String {
    match crate::api::workspace() {
        Some(workspace) => format!("/?w={}&m={id}", encode(&workspace)),
        None => format!("/?m={id}"),
    }
}

/// A ticket's address, relative to the server: `/?w=<workspace>&t=<id>` (the workspace the page shows).
pub fn ticket_address(id: &str) -> String {
    match crate::api::workspace() {
        Some(workspace) => format!("/?w={}&t={id}", encode(&workspace)),
        None => format!("/?t={id}"),
    }
}

/// Follows a link to a message clicked anywhere (`notes::follow_link`): its conversation shows it here (in another
/// workspace, the page goes there); with Ctrl or ⌘, in a new tab.
pub fn follow_message(href: &str, e: &web_sys::MouseEvent) -> bool {
    let Some((workspace, id)) = parse_message_address(href, origin().as_deref()) else { return false };
    follow_named(href, e, workspace, OPEN_MESSAGE_EVENT, &JsValue::from_str(id.as_str()))
}

/// Follows a link to a ticket clicked anywhere (`notes::follow_link`): Tickets show it here (in another workspace, the
/// page goes there); with Ctrl or ⌘, in a new tab.
pub fn follow_ticket(href: &str, e: &web_sys::MouseEvent) -> bool {
    let Some((workspace, id)) = parse_ticket_address(href, origin().as_deref()) else { return false };
    follow_named(href, e, workspace, OPEN_TICKET_EVENT, &JsValue::from_str(&id))
}

/// Follows a link to what an address names (a message, a ticket), once found to be one: in a new tab with Ctrl or ⌘; in
/// another workspace, the page goes there; here, `event` tells the page, with `detail`.
fn follow_named(href: &str, e: &web_sys::MouseEvent, workspace: Option<String>, event: &str, detail: &JsValue) -> bool {
    let Some(window) = web_sys::window() else { return true };
    if e.ctrl_key() || e.meta_key() {
        let _ = window.open_with_url_and_target_and_features(href, "_blank", "noopener");
        return true;
    }
    if workspace.is_some() && workspace != crate::api::workspace() {
        let _ = window.location().replace(href);
        return true;
    }
    let init = web_sys::CustomEventInit::new();
    init.set_detail(detail);
    if let Ok(event) = web_sys::CustomEvent::new_with_event_init_dict(event, &init) {
        let _ = window.dispatch_event(&event);
    }
    true
}

/// The message named in the page's address (`?m=…`), if any, taken out of it (the workspace stays named): shown once
/// the workspace is in.
pub fn message_in_address() -> Option<Id> {
    let (_, id) = parse_message_address(&web_sys::window()?.location().search().ok()?, None)?;
    forget_in_address("m");
    Some(id)
}

/// The ticket named in the page's address (`?t=…`), if any, taken out of it (the workspace stays named): shown once the
/// workspace is in.
pub fn ticket_in_address() -> Option<String> {
    let (_, id) = parse_ticket_address(&web_sys::window()?.location().search().ok()?, None)?;
    forget_in_address("t");
    Some(id)
}

/// Takes `name` out of the page's address, leaving the rest.
fn forget_in_address(name: &str) {
    let Some(window) = web_sys::window() else { return };
    if let Ok(href) = window.location().href()
        && let Ok(url) = web_sys::Url::new(&href)
    {
        url.search_params().delete(name);
        if let Ok(history) = window.history() {
            let _ = history.replace_state_with_url(&JsValue::NULL, "", Some(&url.href()));
        }
    }
}

/// What a document is, by its name: its icon.
fn icon_of(path: &str) -> &'static str {
    match path.rsplit_once('.').map(|(_, ext)| ext.to_ascii_lowercase()).as_deref() {
        Some("md") => "document-text",
        Some("excalidraw") => "pen-new-square",
        Some("pdf") => "file-text",
        Some("html" | "htm") => "window-frame",
        _ => "file",
    }
}

/// A document's name as a chip shows it: its file's name, without the ending of a note, a canvas or a page.
fn name_of(path: &str) -> &str {
    let name = path.rsplit_once('/').map_or(path, |(_, name)| name);
    let lower = name.to_ascii_lowercase();
    [".md", ".excalidraw", ".html", ".htm"]
        .iter()
        .find(|ending| lower.ends_with(*ending) && lower.len() > ending.len())
        .map_or(name, |ending| &name[..name.len() - ending.len()])
}

/// A document's chip in a message's text: a pill, as a file's, with its icon and its name (or the words given) and its
/// heading, never a miniature of it; pointed at, it says where it is.
pub fn chip_html(link: &DocLink, words: Option<&str>) -> String {
    let shown = match (words, &link.heading) {
        (Some(words), _) => words.to_owned(),
        (None, Some(heading)) => format!("{} › {heading}", name_of(&link.path)),
        (None, None) => name_of(&link.path).to_owned(),
    };
    let place = match &link.heading {
        Some(heading) => format!("#{}/{}#{heading}", link.channel, link.path),
        None => format!("#{}/{}", link.channel, link.path),
    };
    pill_html(&address(link), &place, icon_of(&link.path), &shown, "")
}

/// A web address's chip in a message's text: the same pill, with the web's icon and the address, short (its site and
/// path, without its scheme), opening in a new tab; pointed at, it says the whole address.
pub fn web_chip_html(url: &str) -> String {
    let short = url.split_once("://").map_or(url, |(_, rest)| rest).trim_end_matches('/');
    let short = short.strip_prefix("www.").unwrap_or(short);
    pill_html(url, url, "global", short, r#" target="_blank" rel="noopener noreferrer""#)
}

/// The pill of a link in a message's text (`a.doc-chip`): its icon, then its name.
fn pill_html(href: &str, title: &str, icon: &str, shown: &str, more: &str) -> String {
    format!(
        r#"<a class="doc-chip" href="{href}" title="{title}"{more}><span class="file-chip-face" aria-hidden="true"><span class="icon" style="--i:url({icon})"></span></span><span class="doc-chip-name">{shown}</span></a>"#,
        href = escape(href),
        title = escape(title),
        icon = crate::ui::icon_url(icon),
        shown = escape(shown),
    )
}

/// Follows a link to a document clicked anywhere (`notes::follow_link`): it opens here; with Ctrl or ⌘, in a new tab.
pub fn follow(href: &str, e: &web_sys::MouseEvent) -> bool {
    if from_href(href).is_none() {
        return false;
    }
    let Some(window) = web_sys::window() else { return true };
    if e.ctrl_key() || e.meta_key() {
        let _ = window.open_with_url_and_target_and_features(href, "_blank", "noopener");
        return true;
    }
    let init = web_sys::CustomEventInit::new();
    init.set_detail(&JsValue::from_str(href));
    if let Ok(event) = web_sys::CustomEvent::new_with_event_init_dict(OPEN_DOC_EVENT, &init) {
        let _ = window.dispatch_event(&event);
    }
    true
}

/// Listens for the documents' links followed in the page, and learns the server's origin to tell its addresses.
pub fn listen(store: Store) {
    let Some(window) = web_sys::window() else { return };
    if let Ok(origin) = window.location().origin() {
        ORIGIN.with_borrow_mut(|o| *o = Some(origin));
    }
    let on_open = Closure::<dyn FnMut(web_sys::CustomEvent)>::new(move |e: web_sys::CustomEvent| {
        let Some(link) = e.detail().as_string().and_then(|href| from_href(&href)) else { return };
        open(store, link);
    });
    let _ = window.add_event_listener_with_callback(OPEN_DOC_EVENT, on_open.as_ref().unchecked_ref());
    on_open.forget(); // lives as long as the page
    let on_message = Closure::<dyn FnMut(web_sys::CustomEvent)>::new(move |e: web_sys::CustomEvent| {
        let Some(id) = e.detail().as_string().and_then(|id| Id::parse(&id)) else { return };
        store.go_to_message(id);
    });
    let _ = window.add_event_listener_with_callback(OPEN_MESSAGE_EVENT, on_message.as_ref().unchecked_ref());
    on_message.forget(); // lives as long as the page
    let on_ticket = Closure::<dyn FnMut(web_sys::CustomEvent)>::new(move |e: web_sys::CustomEvent| {
        let Some(id) = e.detail().as_string() else { return };
        crate::tickets::go_to(store, id);
    });
    let _ = window.add_event_listener_with_callback(OPEN_TICKET_EVENT, on_ticket.as_ref().unchecked_ref());
    on_ticket.forget(); // lives as long as the page
}

/// A document's link followed: in another workspace, the page goes there (and opens it); here, it opens.
pub fn open(store: Store, link: DocLink) {
    if link.workspace.is_some() && link.workspace != crate::api::workspace() {
        if let Some(window) = web_sys::window() {
            let _ = window.location().replace(&address(&link));
        }
        return;
    }
    open_here(store, link);
}

/// The channel of a document, by its id, when the person is in it.
pub fn channel_of(store: Store, link: &DocLink) -> Option<polybius_protocol::Id> {
    store.channels.with_untracked(|channels| {
        channels
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(&link.channel) && c.members.iter().any(|m| store.is_me(*m)))
            .map(|c| c.id)
    })
}

/// Opens a document in this workspace: its channel, then the document in its files, at its heading. Someone not in
/// the channel (or a channel not there) is told they have no access, and shown nothing of it.
pub fn open_here(store: Store, link: DocLink) {
    let Some(channel) = channel_of(store, &link) else {
        REFUSED.with_borrow_mut(|refused| *refused = Some(link));
        store.dialog.set(Some(Dialog::NoAccess));
        return;
    };
    store.open(channel);
    crate::notes::open_in_files(store, &link.path);
    if let Some(heading) = link.heading {
        to_heading(store, link.path, heading);
    }
}

/// A heading as it is compared: its letters and digits in lowercase, one hyphen for each run of anything else (so
/// `My plan` and `my-plan` are the same).
fn slugged(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_owned()
}

/// Brings the note's heading into view once the note shows (it loads after it opens), as long as it is still open:
/// looked for every tenth of a second, for five seconds at most.
fn to_heading(store: Store, path: String, heading: String) {
    look_for_heading(store, path, slugged(&heading), 0);
}

fn look_for_heading(store: Store, path: String, wanted: String, tries: u32) {
    gloo_timers::callback::Timeout::new(100, move || {
        if !store.open_path.with_untracked(|p| p.as_deref() == Some(path.as_str())) {
            return;
        }
        let Some(element) = find_heading(&wanted) else {
            if tries < 50 {
                look_for_heading(store, path, wanted, tries + 1);
            }
            return;
        };
        let options = web_sys::ScrollIntoViewOptions::new();
        options.set_block(web_sys::ScrollLogicalPosition::Start);
        let reduced = crate::ui::reduced_motion();
        options.set_behavior(if reduced { web_sys::ScrollBehavior::Auto } else { web_sys::ScrollBehavior::Smooth });
        element.scroll_into_view_with_scroll_into_view_options(&options);
    })
    .forget();
}

/// The open note's heading that reads as `wanted` (see `slugged`), if it shows.
fn find_heading(wanted: &str) -> Option<web_sys::Element> {
    let document = web_sys::window()?.document()?;
    let headings = document.query_selector_all(".note-body :is(h1, h2, h3, h4, h5, h6)").ok()?;
    (0..headings.length())
        .filter_map(|i| headings.item(i)?.dyn_into::<web_sys::Element>().ok())
        .find(|h| slugged(&h.text_content().unwrap_or_default()) == wanted)
}

/// The document named in the page's address (`?c=…&file=…`), if any: opened once the workspace is in.
pub fn in_address() -> Option<DocLink> {
    let location = web_sys::window()?.location();
    let address = format!("{}{}", location.search().ok()?, location.hash().ok()?);
    parse_address(&address, None)
}

/// Takes the document out of the page's address (the workspace stays named), once it is opened.
pub fn forget_address() {
    let Some(window) = web_sys::window() else { return };
    let Ok(href) = window.location().href() else { return };
    let Ok(url) = web_sys::Url::new(&href) else { return };
    url.search_params().delete("c");
    url.search_params().delete("file");
    url.set_hash("");
    if let Ok(history) = window.history() {
        let _ = history.replace_state_with_url(&JsValue::NULL, "", Some(&url.href()));
    }
}

/// What the dialog says when a document's link is followed by someone not in its channel: that they have no access,
/// and what to do; nothing of the document.
pub fn no_access(store: Store) -> View {
    let refused = REFUSED.with_borrow(Clone::clone);
    let (channel, name) = refused.map(|l| (l.channel.clone(), name_of(&l.path).to_owned())).unwrap_or_default();
    let said = trf("{name} is in #{channel}, and you are not in that channel.", &[("name", &name), ("channel", &channel)]);
    view! {
        div(class="flex flex-col items-center gap-1 py-1 text-center") {
            (crate::ui::icon("lock", "h-8 w-8 text-muted"))
            p(class="text-sm text-text") { (said) }
            p(class="text-sm text-muted") { (tr("Ask someone in it to add you, then open the link again.")) }
            button(r#type="button", class="btn btn-small mt-1/2", on:click=move |_| store.dialog.set(None)) { (tr("Close")) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(channel: &str, path: &str, heading: Option<&str>) -> DocLink {
        DocLink { workspace: None, channel: channel.into(), path: path.into(), heading: heading.map(Into::into) }
    }

    #[test]
    fn a_message_s_address_names_it_on_this_server_only() {
        let origin = Some("https://polybius.example");
        let old = |n| Id::of_number(Kind::Message, n);
        assert_eq!(parse_message_address("/?m=4942", None), Some((None, old(4942))));
        assert_eq!(parse_message_address("?w=team&m=12", None), Some((Some("team".into()), old(12))));
        assert_eq!(parse_message_address("https://polybius.example/?m=7", origin), Some((None, old(7))));
        let id = Id::parse("k3j9x0aq2m7b").unwrap();
        assert_eq!(parse_message_address("/?m=K3J9X0AQ2M7B", None), Some((None, id)));
        assert_eq!(parse_message_address("https://elsewhere.example/?m=7", origin), None);
        assert_eq!(parse_message_address("/?m=nope", None), None);
        assert_eq!(parse_message_address("/?c=hq&file=Base.md", None), None);
        assert_eq!(parse_message_address("/?m=0", None), None);
        assert_eq!(parse_message_address("/?t=k3j9x0aq2m7b", None), None);
    }

    #[test]
    fn a_ticket_s_address_names_it_by_its_identifier_on_this_server_only() {
        let origin = Some("https://polybius.example");
        let (here, in_team) = (Some((None, "k3j9x0aq2m7b".into())), Some((Some("team".into()), "k3j9x0aq2m7b".into())));
        assert_eq!(parse_ticket_address("/?t=k3j9x0aq2m7b", None), here);
        assert_eq!(parse_ticket_address("?w=team&t=k3j9x0aq2m7b", None), in_team);
        assert_eq!(parse_ticket_address("https://polybius.example/?t=k3j9x0aq2m7b#x", origin), here);
        assert_eq!(parse_ticket_address("https://elsewhere.example/?t=k3j9x0aq2m7b", origin), None);
        // In any case, as the server takes it.
        assert_eq!(parse_ticket_address("/?t=K3J9x0AQ2M7B", None), here);
        assert_eq!(parse_ticket_address("https://polybius.example/?w=team&t=K3J9X0AQ2M7B", origin), in_team);
        for not_one in ["/?t=", "/?t=É3J9", "/?t=a%20b", "/?t=a-b", "/?m=4942", "/?c=hq&file=Base.md", "t=k3j9x0aq2m7b"] {
            assert_eq!(parse_ticket_address(not_one, None), None, "{not_one}");
        }
    }

    #[test]
    fn a_wiki_link_names_a_channel_s_document() {
        assert_eq!(parse_wiki("#garden/Base.md"), Some((link("garden", "Base.md", None), None)));
        assert_eq!(
            parse_wiki("#Polybius/docs/Open questions.md#The plan"),
            Some((link("polybius", "docs/Open questions.md", Some("The plan")), None))
        );
        assert_eq!(parse_wiki("#hq/Log.md|the log"), Some((link("hq", "Log.md", None), Some("the log".into()))));
        assert_eq!(parse_wiki("#hq/Log.md#"), Some((link("hq", "Log.md", None), None)));
        // Not a channel's document: no channel, no path, a path that climbs out, a channel's name that cannot be one.
        for target in ["Base", "#garden", "#garden/", "garden/Base.md", "#garden/../x.md", "#gar den/Base.md", "#/Base.md"] {
            assert_eq!(parse_wiki(target), None, "{target}");
        }
    }

    #[test]
    fn an_address_names_a_channel_s_document_on_this_server_only() {
        let origin = Some("https://chat.example.com");
        let full = "https://chat.example.com/?w=team&c=garden&file=notes%2FOpen%20questions%2014-17.md#Q%2015";
        assert_eq!(
            parse_address(full, origin),
            Some(DocLink {
                workspace: Some("team".into()),
                channel: "garden".into(),
                path: "notes/Open questions 14-17.md".into(),
                heading: Some("Q 15".into()),
            })
        );
        assert_eq!(parse_address("/?c=hq&file=Log.md", None), Some(link("hq", "Log.md", None)));
        assert_eq!(parse_address("?file=a+b.md&c=hq", origin), Some(link("hq", "a b.md", None)));
        // Elsewhere, or without a channel or a document, or one that climbs out: not one.
        for url in [
            "https://elsewhere.example/?c=hq&file=Log.md",
            "https://chat.example.com/?c=hq",
            "https://chat.example.com/?file=Log.md",
            "/?c=hq&file=../x",
            "/files?c=hq&file=Log.md",
            "mailto:a@example.com",
        ] {
            assert_eq!(parse_address(url, origin), None, "{url}");
        }
        // Its own address reads back as itself.
        let own = link("hq", "Plans/A & B.md", Some("Next steps"));
        assert_eq!(parse_address(&address(&own), None), Some(own));
    }

    #[test]
    fn a_document_s_chip_shows_its_name_and_says_where_it_is() {
        let html = chip_html(&link("garden", "Development/Ada & Bo.md", Some("Plan")), None);
        assert!(html.starts_with(r#"<a class="doc-chip" href="/?c=garden&amp;file=Development/Ada%20%26%20Bo.md#Plan""#));
        // A pill, never a miniature of the document.
        assert!(!html.contains("data-page") && !html.contains("file-page"), "{html}");
        assert!(html.contains(r##"title="#garden/Development/Ada &amp; Bo.md#Plan""##), "{html}");
        assert!(
            html.contains("document-text.svg") && html.contains(r#"<span class="doc-chip-name">Ada &amp; Bo › Plan</span>"#)
        );
        let canvas = chip_html(&link("hq", "Scratchpad.excalidraw", None), Some("<the board>"));
        assert!(canvas.contains("pen-new-square.svg") && canvas.contains("&lt;the board&gt;"), "{canvas}");
        assert_eq!(slugged("My Plan, again!"), "my-plan-again");
    }

    #[test]
    fn a_web_address_s_chip_shows_it_short_and_opens_apart() {
        let html = web_chip_html("https://www.example.com/docs/a&b/");
        assert!(html.starts_with(r#"<a class="doc-chip" href="https://www.example.com/docs/a&amp;b/" title="https://www.example.com/docs/a&amp;b/" target="_blank" rel="noopener noreferrer">"#), "{html}");
        assert!(html.contains("global.svg") && html.contains(r#"<span class="doc-chip-name">example.com/docs/a&amp;b</span>"#), "{html}");
    }
}
