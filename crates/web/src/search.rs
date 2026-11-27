//! Search: the whole workspace, as far as the person may see it, in a view of the main area opened from the search
//! button at the end of the sidebar's header, as a conversation is from its entry. Its field is where a conversation's
//! message box is, at the bottom (under the thumb on a phone), the same bubble without its buttons; the results show
//! above it as they come, while one types: the messages (and voice messages' transcripts), the files of the channels'
//! repositories, their commits, and the parties and channels, with the words found marked. Its header's filters show one
//! kind alone. A result opens where it is: the conversation at the message (its thread for a reply), the file in its
//! channel's repository, the commit in its history, a party's direct conversation, a channel.

use polybius_protocol::{ChannelKind, FoundCommit, FoundFile, Id, Message, SearchResults, User};
use sycamore::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{tr, trf},
    store::{CodeView, Screen, Store},
    ui::{Segment, avatar, icon, segmented},
};

/// How long typing pauses before the search is asked, in milliseconds.
const PAUSE_MS: u32 = 220;
/// How many characters of a found text show around the first word found.
const AROUND: usize = 70;

/// The kinds of results, as the header's filters show them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    All,
    Messages,
    Files,
    Commits,
    People,
}

/// The search button of the sidebar's header.
pub fn header_button(store: Store) -> View {
    let current = create_selector(move || store.screen.get() == Screen::Search);
    view! {
        button(
            r#type="button",
            class="btn btn-icon side-action search-button",
            aria-label=tr("Search"),
            title=tr("Search"),
            aria-pressed=move || current.get().to_string(),
            on:click=move |_| open(store),
        ) {
            (icon("magnifier", "h-5 w-5"))
        }
    }
}

/// Opens Search (cross-faded, unless the sidebar slides away over it on a phone), its field ready to type in.
pub fn open(store: Store) {
    if store.screen.get_untracked() == Screen::Search {
        store.sidebar_open.set(false);
    } else if store.sidebar_open.get_untracked() {
        store.screen.set(Screen::Search);
        store.sidebar_open.set(false);
    } else {
        crate::ui::cross_fade(move || store.screen.set(Screen::Search));
    }
    gloo_timers::callback::Timeout::new(60, focus_field).forget();
}

fn focus_field() {
    let field = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.query_selector(".search-field").ok().flatten())
        .and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok());
    if let Some(field) = field {
        let _ = field.focus();
    }
}

/// The words of a search, lowercase, as the server looks for them.
fn words_of(query: &str) -> Vec<String> {
    query.split_whitespace().take(8).map(str::to_lowercase).collect()
}

/// Where each word is in `text` (byte ranges, merged, in order), letters' case aside; none when lowering the text
/// changes its length (the ranges would not fall on it).
fn found_in(text: &str, words: &[String]) -> Vec<(usize, usize)> {
    let lower = text.to_lowercase();
    if lower.len() != text.len() {
        return Vec::new();
    }
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for word in words.iter().filter(|w| !w.is_empty()) {
        let mut from = 0;
        while let Some(at) = lower[from..].find(word.as_str()) {
            let start = from + at;
            ranges.push((start, start + word.len()));
            from = start + word.len();
        }
    }
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (start, end) in ranges {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    merged
}

/// The part of `text` around the first word found (`AROUND` characters before it, the rest after, cut at about
/// `2 × AROUND` more), with an ellipsis where it was cut; on one line.
fn excerpt(text: &str, words: &[String]) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let first = found_in(&text, words).first().map_or(0, |r| r.0);
    let before = text[..first].chars().count();
    let skip = before.saturating_sub(AROUND);
    let shown: String = text.chars().skip(skip).take(AROUND * 3).collect();
    let cut_end = text.chars().count() > skip + AROUND * 3;
    format!("{}{}{}", if skip > 0 { "…" } else { "" }, shown, if cut_end { "…" } else { "" })
}

/// `text` with the words found marked.
fn marked(text: &str, words: &[String]) -> View {
    let mut parts: Vec<View> = Vec::new();
    let mut at = 0;
    for (start, end) in found_in(text, words) {
        if start > at {
            let plain = text[at..start].to_owned();
            parts.push(view! { (plain) });
        }
        let found = text[start..end].to_owned();
        parts.push(view! { mark(class="search-mark") { (found) } });
        at = end;
    }
    if at < text.len() {
        let rest = text[at..].to_owned();
        parts.push(view! { (rest) });
    }
    View::from(parts)
}

/// Opens the conversation holding `message`, at it (its thread, for a reply): once it shows, it is scrolled to the
/// middle and lit a moment. Older messages are loaded until it is there, if it is older than the first page.
pub(crate) fn open_message(store: Store, message: &Message) {
    let (channel, id, root) = (message.channel_id, message.id, message.thread_root);
    store.open(channel);
    if let Some(root) = root {
        store.open_thread(root);
    }
    let target = root.map_or(id, |_| id);
    let tries = std::rc::Rc::new(std::cell::Cell::new(0_u32));
    let interval = std::rc::Rc::new(std::cell::RefCell::new(None::<gloo_timers::callback::Interval>));
    let held = interval.clone();
    *interval.borrow_mut() = Some(gloo_timers::callback::Interval::new(150, move || {
        tries.set(tries.get() + 1);
        let found = web_sys::window()
            .and_then(|w| w.document())
            .and_then(|d| d.query_selector(&format!("[data-message=\"{target}\"]")).ok().flatten());
        if let Some(row) = found {
            let options = web_sys::ScrollIntoViewOptions::new();
            options.set_block(web_sys::ScrollLogicalPosition::Center);
            options.set_behavior(web_sys::ScrollBehavior::Smooth);
            row.scroll_into_view_with_scroll_into_view_options(&options);
            let _ = row.class_list().add_1("msg-found");
            let lit = row.clone();
            gloo_timers::callback::Timeout::new(2200, move || {
                let _ = lit.class_list().remove_1("msg-found");
            })
            .forget();
            held.borrow_mut().take();
            return;
        }
        // Not there yet: older messages, once the first page is in, while there are any.
        if root.is_none() && tries.get().is_multiple_of(4) && store.conversation.more_before.get_untracked() {
            store.load_older();
        }
        if tries.get() > 80 {
            held.borrow_mut().take();
        }
    }));
}

/// Opens a file of a channel's repository, in the channel's Repo.
fn open_file(store: Store, file: &FoundFile) {
    store.open(file.channel_id);
    crate::notes::open_in_files(store, &file.path);
}

/// Opens a commit in its channel's history.
fn open_commit(store: Store, found: &FoundCommit) {
    store.open(found.channel_id);
    store.code_rev.set(None);
    store.code.set(CodeView::Commit { id: found.commit.id.clone() });
    crate::code::show_in_files(store);
}

/// The view.
#[component]
pub fn SearchView() -> View {
    let store = use_context::<Store>();
    let query = create_signal(String::new());
    let kind = create_signal(Kind::All);
    let results = create_signal(None::<SearchResults>);
    let searching = create_signal(false);
    // The latest search asked: an answer to an earlier one is let go.
    let asked = create_signal(0_u32);
    let pause = std::rc::Rc::new(std::cell::RefCell::new(None::<gloo_timers::callback::Timeout>));

    let ask = move |text: String| {
        let n = asked.get_untracked() + 1;
        asked.set(n);
        if words_of(&text).is_empty() {
            results.set(None);
            searching.set(false);
            return;
        }
        searching.set(true);
        spawn_local(async move {
            let encoded: String = js_sys::encode_uri_component(text.trim()).into();
            let answer = api::get::<SearchResults>(&format!("/api/search?q={encoded}")).await;
            if asked.get_untracked() != n {
                return;
            }
            searching.set(false);
            match answer {
                Ok(found) => results.set(Some(found)),
                Err(e) => store.fail(e),
            }
        });
    };
    let on_input = move |e: web_sys::Event| {
        let Some(field) = e.target().and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok()) else { return };
        let text = field.value();
        query.set(text.clone());
        let ask = ask;
        *pause.borrow_mut() = Some(gloo_timers::callback::Timeout::new(PAUSE_MS, move || ask(text)));
    };
    let on_key = move |e: web_sys::KeyboardEvent| {
        if e.key() == "Escape" {
            crate::ui::cross_fade(move || store.screen.set(Screen::Chat));
        }
    };

    let words = create_memo(move || query.with(|q| words_of(q)));
    // The parties and the channels, from the page: a name, a handle or a topic holding every word.
    let parties = create_memo(move || {
        let words = words.get_clone();
        if words.is_empty() {
            return Vec::<User>::new();
        }
        store.users.with(|users| {
            users
                .iter()
                .filter(|u| {
                    let said = format!("{} {}", u.display_name, u.username).to_lowercase();
                    words.iter().all(|w| said.contains(w.as_str()))
                })
                .take(12)
                .cloned()
                .collect()
        })
    });
    let channels = create_memo(move || {
        let words = words.get_clone();
        if words.is_empty() {
            return Vec::new();
        }
        let me = store.me_id();
        store.channels.with(|channels| {
            channels
                .iter()
                .filter(|c| c.kind == ChannelKind::Channel && c.members.contains(&me))
                .filter(|c| {
                    let said = format!("{} {} {}", c.display_name, c.name, c.topic).to_lowercase();
                    words.iter().all(|w| said.contains(w.as_str()))
                })
                .take(12)
                .cloned()
                .collect::<Vec<_>>()
        })
    });

    let shows = move |of: Kind| kind.get() == Kind::All || kind.get() == of;
    let place_of = move |channel: Id| {
        store.channel(channel).map(|c| store.title(&c)).unwrap_or_default()
    };

    // The filters, in the header.
    let filters = {
        let segments = [
            (Kind::All, tr("Everything")),
            (Kind::Messages, tr("Messages")),
            (Kind::Files, tr("Files")),
            (Kind::Commits, tr("Commits")),
            (Kind::People, tr("People")),
        ]
        .into_iter()
        .map(|(value, label)| Segment::new(value, view! { (label) }).named(label))
        .collect::<Vec<_>>();
        segmented(segments, move || Some(kind.get()), move |k| kind.set(k), "glass-chip shrink-0", tr("Show"))
    };

    let message_rows = move || {
        let found = results.with(|r| r.as_ref().map(|r| r.messages.clone()).unwrap_or_default());
        let words = words.get_clone();
        View::from(
            found
                .into_iter()
                .map(|m| {
                    let body = crate::i18n::body_of(&m);
                    let transcript = m.attachments.iter().filter_map(|a| a.transcript.clone()).collect::<Vec<_>>().join(" ");
                    let all = if transcript.is_empty() { body } else { format!("{body} {transcript}") };
                    let text = marked(&excerpt(&all, &words), &words);
                    let author = store
                        .users
                        .with_untracked(|u| u.iter().find(|u| u.id == m.author_id).map(|u| u.display_name.clone()))
                        .unwrap_or_default();
                    let place = place_of(m.channel_id);
                    let when = format!("{} {}", crate::time::day(m.created_at), crate::time::clock(m.created_at));
                    let picture = avatar(store, m.author_id, "h-8 w-8 text-xs");
                    let opened = m.clone();
                    view! {
                        button(r#type="button", class="search-row", on:click=move |_| open_message(store, &opened)) {
                            span(class="flex-none") { (picture) }
                            span(class="min-w-0 flex-1") {
                                span(class="search-meta") {
                                    span(class="font-medium text-text") { (author) }
                                    span { (place) }
                                    span { (when) }
                                }
                                span(class="search-text") { (text) }
                            }
                        }
                    }
                })
                .collect::<Vec<_>>(),
        )
    };
    let file_rows = move || {
        let found = results.with(|r| r.as_ref().map(|r| r.files.clone()).unwrap_or_default());
        let words = words.get_clone();
        View::from(
            found
                .into_iter()
                .map(|f| {
                    let place = place_of(f.channel_id);
                    let path = marked(&f.path, &words);
                    let line = match f.text.clone() {
                        Some(text) => {
                            let number = f.line.map(|n| format!("{n}  ")).unwrap_or_default();
                            let text = marked(&excerpt(&text, &words), &words);
                            view! { span(class="search-text font-mono text-[13px]") { (number) (text) } }
                        }
                        None => view! {},
                    };
                    let glyph = icon("document-text", "h-[18px] w-[18px]");
                    let opened = f.clone();
                    view! {
                        button(r#type="button", class="search-row", on:click=move |_| open_file(store, &opened)) {
                            span(class="search-glyph") { (glyph) }
                            span(class="min-w-0 flex-1") {
                                span(class="search-meta") {
                                    span(class="truncate font-medium text-text") { (path) }
                                    span { (place) }
                                }
                                (line)
                            }
                        }
                    }
                })
                .collect::<Vec<_>>(),
        )
    };
    let commit_rows = move || {
        let found = results.with(|r| r.as_ref().map(|r| r.commits.clone()).unwrap_or_default());
        let words = words.get_clone();
        View::from(
            found
                .into_iter()
                .map(|c| {
                    let place = place_of(c.channel_id);
                    let short: String = c.commit.id.chars().take(7).collect();
                    let when = crate::time::day(c.commit.time);
                    let summary = marked(&c.commit.summary, &words);
                    let author = c.commit.author.clone();
                    let glyph = icon("branching-paths-up", "h-[18px] w-[18px]");
                    let opened = c.clone();
                    view! {
                        button(r#type="button", class="search-row", on:click=move |_| open_commit(store, &opened)) {
                            span(class="search-glyph") { (glyph) }
                            span(class="min-w-0 flex-1") {
                                span(class="search-meta") {
                                    span(class="font-mono") { (short) }
                                    span { (author) }
                                    span { (place) }
                                    span { (when) }
                                }
                                span(class="search-text") { (summary) }
                            }
                        }
                    }
                })
                .collect::<Vec<_>>(),
        )
    };
    let people_rows = move || {
        let words = words.get_clone();
        let mut rows: Vec<View> = parties
            .get_clone()
            .into_iter()
            .map(|u| {
                let id = u.id;
                let name = marked(&u.display_name, &words);
                let handle = marked(&format!("@{}", u.username), &words);
                let picture = avatar(store, id, "h-8 w-8 text-xs");
                view! {
                    button(r#type="button", class="search-row", on:click=move |_| crate::parties::open_direct(store, id)) {
                        span(class="flex-none") { (picture) }
                        span(class="min-w-0 flex-1") {
                            span(class="search-text font-medium text-text") { (name) }
                            span(class="search-meta") { span { (handle) } }
                        }
                    }
                }
            })
            .collect();
        rows.extend(channels.get_clone().into_iter().map(|c| {
            let id = c.id;
            let name = marked(&format!("#{}", c.name), &words);
            let topic = marked(&c.topic, &words);
            let badge = crate::ui::channel_badge(c.icon.clone(), "h-8 w-8", "h-4 w-4");
            view! {
                button(r#type="button", class="search-row", on:click=move |_| store.open(id)) {
                    span(class="flex-none") { (badge) }
                    span(class="min-w-0 flex-1") {
                        span(class="search-text font-medium text-text") { (name) }
                        span(class="search-meta") { span(class="truncate") { (topic) } }
                    }
                }
            }
        }));
        View::from(rows)
    };

    let counts = move || {
        let r = results.with(|r| r.as_ref().map(|r| (r.messages.len(), r.files.len(), r.commits.len())));
        let (m, f, c) = r.unwrap_or_default();
        (m, f, c, parties.with(Vec::len) + channels.with(Vec::len))
    };
    let section = move |of: Kind, title: &'static str, count: usize, rows: View| {
        if !shows(of) || count == 0 {
            return view! {};
        }
        view! {
            section(class="search-section") {
                h2(class="section-label px-1") { (title) " " span(class="font-normal text-faint") { (count.to_string()) } }
                div(class="space-y-1/5") { (rows) }
            }
        }
    };
    let body = move || {
        if words.with(Vec::is_empty) {
            return view! {
                div(class="search-empty") {
                    (icon("magnifier", "h-8 w-8"))
                    p { (tr("Search messages, files, commits, people and channels.")) }
                }
            };
        }
        let (m, f, c, p) = counts();
        let none = results.with(Option::is_some) && !searching.get() && m + f + c + p == 0;
        if none {
            let q = query.get_clone();
            return view! {
                div(class="search-empty") {
                    (icon("magnifier", "h-8 w-8"))
                    p { (trf("Nothing found for “{words}”.", &[("words", &q.trim())])) }
                }
            };
        }
        view! {
            (section(Kind::People, tr("People and channels"), p, untrack(people_rows)))
            (section(Kind::Messages, tr("Messages"), m, untrack(message_rows)))
            (section(Kind::Files, tr("Files"), f, untrack(file_rows)))
            (section(Kind::Commits, tr("Commits"), c, untrack(commit_rows)))
        }
    };

    view! {
        section(class="search-page relative h-full") {
            div(class="menu-blur upper", data-blur="to top", aria-hidden="true")
            header(class="main-head absolute inset-x-0 top-0 z-30 pl-[var(--edge-left,var(--space))] pr-[var(--edge-right,var(--space))] pb-1/3", data-size-var="--header-height") {
                div(class="flex h-[var(--entry-height)] w-full items-center gap-1 pl-1/3") {
                    (crate::ui::channel_badge(Some("magnifier".to_owned()), "h-9 w-9 flex-none", "h-[18px] w-[18px]"))
                    h1(class="min-w-0 flex-1 truncate px-1/3 text-[15px] font-semibold leading-tight tracking-tight") { (tr("Search")) }
                    div(class="search-filters") { (filters) }
                }
            }
            div(
                class="absolute inset-0 overflow-y-auto overflow-x-hidden pl-[var(--edge-left,var(--space))] pr-[var(--edge-right,var(--space))]",
                style="padding-top: calc(var(--header-height, 64px) + var(--header-ramp)); padding-bottom: calc(var(--composer-height, 90px) + var(--composer-ramp) + var(--keyboard-lift, 0px));",
                aria-live="polite",
            ) {
                div(class="mx-auto w-full max-w-[60rem] space-y-[var(--space)] py-1") { (body) }
            }
            div(class="menu-blur lower", data-blur="to bottom", aria-hidden="true")
            div(
                class="composer-zone absolute inset-x-0 bottom-0 z-10 pl-[var(--edge-left,var(--space))] pr-[var(--edge-right,var(--space))]",
                data-size-var="--composer-height",
            ) {
                div(class="mx-auto w-full max-w-[60rem]") {
                    div(class="draft-bubble search-bubble px-1 pt-1") {
                        input(
                            r#type="search",
                            class="search-field",
                            placeholder=tr("Search the workspace"),
                            aria-label=tr("Search the workspace"),
                            autocomplete="off",
                            enterkeyhint="search",
                            on:input=on_input,
                            on:keydown=on_key,
                        )
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_words_found_are_marked_whatever_their_case() {
        let words = words_of("Release DAY");
        assert_eq!(found_in("The release day is Friday", &words), [(4, 11), (12, 15), (22, 25)]);
        assert_eq!(found_in("dayday", &["day".to_owned()]), [(0, 6)]);
        assert!(found_in("nothing here", &words).is_empty());
    }

    #[test]
    fn an_excerpt_shows_the_words_found() {
        let long = format!("{} needle {}", "a ".repeat(200), "b ".repeat(200));
        let shown = excerpt(&long, &["needle".to_owned()]);
        assert!(shown.starts_with('…') && shown.ends_with('…') && shown.contains("needle"), "{shown}");
        assert_eq!(excerpt("short   text", &["text".to_owned()]), "short text");
    }
}
