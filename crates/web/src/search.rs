//! Search: the whole workspace, as far as the person may see it, in a view of the main area opened from its own pill in
//! the sidebar (or its shortcut, ⌘K or Ctrl K), as a conversation is from its entry. Its field is where a conversation's
//! message box is, at the bottom (under the thumb on a phone), the same bubble without its buttons; the results show
//! above it as they come, while one types: the messages (and voice messages' transcripts), the files of the channels'
//! repositories, their commits, and the parties and channels, with the words found marked. Its header's filters show one
//! kind alone. A result opens where it is: the conversation at the message (its thread for a reply), the file in its
//! channel's repository, the commit in its history, a party's direct conversation, a channel.

use polybius_protocol::{ChannelKind, FoundCommit, FoundFile, Id, Message, PastSearch, RecentSearches, SearchResults, User};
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

/// Search's own pill in the sidebar, among the permanent ones: right below the Server pill where that one shows, else
/// the first below the workspace's pill; with its shortcut beside its name (⌘K on a Mac, Ctrl K elsewhere, `shortcut`).
pub fn side_pill(store: Store) -> View {
    let current = create_selector(move || store.screen.get() == Screen::Search);
    let keys = shortcut_words();
    let mut pill = crate::ui::SidePill::new("search", "magnifier", tr("Search"), current);
    pill.shortcut = (!keys.is_empty()).then(shortcut_aria);
    pill.end = if keys.is_empty() { view! {} } else { view! { kbd(class="key-hint", aria-hidden="true") { (keys) } } };
    pill.view(move || open(store))
}

/// The shortcut that opens Search, as this device shows it: ⌘K on a Mac, Ctrl K elsewhere; none on a phone or a
/// tablet (no keyboard to press it on).
fn shortcut_words() -> &'static str {
    match crate::record_key::System::here() {
        crate::record_key::System::Mac => "⌘K",
        crate::record_key::System::Touch => "",
        _ => "Ctrl K",
    }
}

/// The same, as a screen reader is told it (`aria-keyshortcuts`).
fn shortcut_aria() -> &'static str {
    if crate::record_key::System::here() == crate::record_key::System::Mac { "Meta+K" } else { "Control+K" }
}

/// Whether a key pressed is Search's shortcut: K with ⌘ on a Mac, with Ctrl elsewhere, and nothing else held. K as
/// the layout writes it (`key`), or, on a layout that writes no Latin letter there (Russian's л), the key where a K
/// stands on a QWERTY one (`code`).
fn is_shortcut(key: &str, code: &str, mac: bool, meta: bool, ctrl: bool, alt: bool, shift: bool) -> bool {
    let k = key.eq_ignore_ascii_case("k") || (code == "KeyK" && !key.chars().all(|c| c.is_ascii_alphabetic()));
    k && !alt && !shift && if mac { meta && !ctrl } else { ctrl && !meta }
}

/// Opens Search from anywhere on its shortcut (`is_shortcut`), even while writing: the browser's own use of it (its
/// address bar's search) gives way. Not while a dialog is open: Search would open behind it.
pub fn shortcut(store: Store) {
    use wasm_bindgen::closure::Closure;
    let mac = crate::record_key::System::here() == crate::record_key::System::Mac;
    let on_key = Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(move |e: web_sys::KeyboardEvent| {
        let pressed = is_shortcut(&e.key(), &e.code(), mac, e.meta_key(), e.ctrl_key(), e.alt_key(), e.shift_key());
        if e.default_prevented() || e.repeat() || !pressed || store.dialog.get_untracked().is_some() {
            return;
        }
        e.prevent_default();
        open(store);
    });
    if let Some(window) = web_sys::window() {
        let _ = window.add_event_listener_with_callback("keydown", on_key.as_ref().unchecked_ref());
    }
    on_key.forget(); // lives as long as the page
}

/// Keeps a search in the person's history (`POST /api/search/history`): every device of theirs is told the history
/// that follows (`Event::SearchHistory`), and this one shows the server's answer, the same, even with its live
/// connection down.
fn keep_search(store: Store, query: String) {
    spawn_local(async move {
        let form = polybius_protocol::KeepSearch { query };
        match api::post::<RecentSearches>("/api/search/history", &form).await {
            Ok(past) => store.set_search_history(past),
            Err(e) => store.fail(e),
        }
    });
}

/// Forgets one of the person's past searches, or all of them (`id`: none).
fn forget_search(store: Store, id: Option<Id>) {
    spawn_local(async move {
        let path = id.map_or_else(|| "/api/search/history".to_owned(), |id| format!("/api/search/history/{id}"));
        match api::delete::<RecentSearches>(&path).await {
            Ok(past) => store.set_search_history(past),
            Err(e) => store.fail(e),
        }
    });
}

/// The past searches listed beyond the latest the server tells (`RecentSearches`), asked with "Show more": the older
/// ones, and whether more are kept beyond them. When the latest change (a search kept or forgotten, here or on another
/// device), the older ones listed are asked again (`refresh`), so that none drops out between the two and none
/// forgotten elsewhere stays.
#[derive(Clone, Copy)]
struct Older {
    searches: Signal<Vec<PastSearch>>,
    more: Signal<Option<bool>>,
    /// Counts the askings, so that only the latest one's answer is listed.
    asked: Signal<u32>,
}

impl Older {
    fn new() -> Self {
        Self { searches: create_signal(Vec::new()), more: create_signal(None), asked: create_signal(0) }
    }

    /// What lists: the latest, then the older ones asked for that come after them (listed once), and whether more
    /// follow.
    fn with(self, latest: &RecentSearches) -> (Vec<PastSearch>, bool) {
        let mut all = latest.searches.clone();
        let last = all.last().map(|p| p.searched_at);
        let older = self.searches.get_clone();
        let after = |p: &&PastSearch| last.is_some_and(|last| p.searched_at < last) && !all.iter().any(|q| q.id == p.id);
        let follow: Vec<PastSearch> = older.iter().filter(after).cloned().collect();
        all.extend(follow);
        let more = self.more.get().unwrap_or(latest.more);
        (all, more)
    }

    /// One page of the searches older than `before` (`GET /api/search/history?before=`).
    async fn older_than(before: polybius_protocol::Timestamp) -> api::ApiResult<RecentSearches> {
        api::get::<RecentSearches>(&format!("/api/search/history?before={before}")).await
    }

    /// The next ones, older than the last listed.
    fn show_more(self, store: Store, listed: &[PastSearch]) {
        let Some(before) = listed.last().map(|p| p.searched_at) else { return };
        let ask = self.ask();
        spawn_local(async move {
            match Self::older_than(before).await {
                Ok(page) if self.answers(ask) => {
                    self.searches.update(|o| {
                        o.retain(|p| p.searched_at > before);
                        o.extend(page.searches);
                    });
                    self.more.set(Some(page.more));
                }
                Ok(_) => {}
                Err(e) => store.fail(e),
            }
        });
    }

    /// The older ones listed, asked again after the latest changed: as many as were listed, page after page from the
    /// new latest's last, so that the list stays as long and whole. Nothing to do when none were asked for.
    fn refresh(self, latest: &RecentSearches) {
        let want = self.searches.with_untracked(Vec::len);
        if want == 0 {
            return;
        }
        let ask = self.ask();
        let mut before = latest.searches.last().map(|p| p.searched_at);
        if before.is_none() || !latest.more {
            self.searches.set(Vec::new());
            self.more.set(None);
            return;
        }
        spawn_local(async move {
            let mut found = Vec::new();
            let mut more = true;
            while let (Some(at), true) = (before, more && found.len() < want) {
                // (An asking made since takes over: this one stops; and asked in the background, a failure is not the
                // person's to hear of: the list stays as it was until the next.)
                if !self.answers(ask) {
                    return;
                }
                let Ok(page) = Self::older_than(at).await else { return };
                more = page.more;
                found.extend(page.searches);
                before = found.last().map(|p: &PastSearch| p.searched_at);
            }
            if self.answers(ask) {
                self.searches.set(found);
                self.more.set(Some(more));
            }
        });
    }

    /// A new asking: the answers of those before it are no longer listed.
    fn ask(self) -> u32 {
        let ask = self.asked.get_untracked().wrapping_add(1);
        self.asked.set(ask);
        ask
    }

    /// Whether an asking's answer is still to be listed: the latest one, the view still there.
    fn answers(self, ask: u32) -> bool {
        self.asked.is_alive() && self.asked.get_untracked() == ask
    }

    fn forget(self, id: Option<Id>) {
        match id {
            Some(id) => self.searches.update(|o| o.retain(|p| p.id != id)),
            None => {
                self.ask();
                self.searches.set(Vec::new());
                self.more.set(None);
            }
        }
    }
}

/// The person's past searches, the latest first, while the field is empty: each made again with a press, or forgotten
/// with its cross; Clear forgets them all, once confirmed. The latest are listed (`RECENT_SEARCHES`), and "Show more"
/// lists the next.
fn history(store: Store, past: Vec<PastSearch>, more: bool, older: Older, again: impl Fn(String) + Copy + 'static) -> View {
    let rows = past
        .iter()
        .cloned()
        .map(|p| {
            let (id, query) = (p.id, p.query);
            let chosen = query.clone();
            let label = trf("Forget “{words}”", &[("words", &query)]);
            let tip = label.clone();
            view! {
                div(class="search-past") {
                    button(r#type="button", class="search-row", on:click=move |_| again(chosen.clone())) {
                        span(class="search-glyph") { (icon("history", "h-[18px] w-[18px]")) }
                        span(class="search-text min-w-0 flex-1 truncate") { (query) }
                    }
                    button(
                        r#type="button",
                        class="btn btn-icon btn-small search-forget",
                        aria-label=label,
                        title=tip,
                        on:click=move |_| {
                            older.forget(Some(id));
                            forget_search(store, Some(id));
                        },
                    ) { (icon("close", "h-4 w-4")) }
                }
            }
        })
        .collect::<Vec<_>>();
    let rows = View::from(rows);
    let show_more = if more {
        view! {
            button(r#type="button", class="btn btn-small mt-1", on:click=move |_| older.show_more(store, &past)) {
                (tr("Show more"))
            }
        }
    } else {
        view! {}
    };
    view! {
        section(class="search-section") {
            div(class="flex items-center justify-between gap-1 px-1") {
                h2(class="section-label") { (tr("Recent searches")) }
                button(r#type="button", class="btn btn-small", aria-label=tr("Clear recent searches"), on:click=move |_| {
                    // (Kept until forgotten, they are not all forgotten on a slip: asked first.)
                    let question = tr("Forget every recent search, on all your devices?");
                    if !crate::ui::confirm(question) {
                        return;
                    }
                    older.forget(None);
                    forget_search(store, None);
                }) { (tr("Clear")) }
            }
            div(class="space-y-1/5") { (rows) }
            (show_more)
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
    let field = create_node_ref();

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
    // What was typed last: a pause ended asks only if nothing came after it (more typing, or a past search chosen).
    let typed = create_signal(0_u32);
    let on_input = move |e: web_sys::Event| {
        let Some(field) = e.target().and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok()) else { return };
        let text = field.value();
        query.set(text.clone());
        let n = typed.get_untracked().wrapping_add(1);
        typed.set(n);
        let ask = ask;
        *pause.borrow_mut() = Some(gloo_timers::callback::Timeout::new(PAUSE_MS, move || {
            if typed.get_untracked() == n {
                ask(text);
            }
        }));
    };
    // A search is kept in the person's history once it served: Enter pressed in the field, or a result opened.
    let keep = move || {
        let text = query.get_clone_untracked();
        if !words_of(&text).is_empty() {
            keep_search(store, text);
        }
    };
    let on_key = move |e: web_sys::KeyboardEvent| {
        if e.key() == "Escape" {
            crate::ui::cross_fade(move || store.screen.set(Screen::Chat));
        } else if e.key() == "Enter" && !e.is_composing() {
            keep();
        }
    };
    // A past search, chosen again: in the field, and asked at once (what was typed before and still waited for its
    // pause, the field emptied a moment ago say, is let go: its answer would take the place of this one's).
    let again = move |text: String| {
        typed.update(|n| *n = n.wrapping_add(1));
        if let Some(input) = field.try_get().and_then(|n| n.dyn_into::<web_sys::HtmlInputElement>().ok()) {
            input.set_value(&text);
            let _ = input.focus();
        }
        query.set(text.clone());
        ask(text.clone());
        keep_search(store, text);
    };

    let older = Older::new();
    create_effect(move || {
        store.search_history_told.track();
        untrack(|| older.refresh(&store.search_history.get_clone()));
    });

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
        store.channels.with(|channels| {
            channels
                .iter()
                .filter(|c| c.kind == ChannelKind::Channel && c.members.iter().any(|m| store.is_me(*m)))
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
        // (Icons alone, as every header's toggle: each named in its tooltip and for screen readers.)
        let segments = [
            (Kind::All, "layers-minimalistic", tr("Everything")),
            (Kind::Messages, "chat-round-line", tr("Messages")),
            (Kind::Files, "document-text", tr("Files")),
            (Kind::Commits, "branching-paths-up", tr("Commits")),
            (Kind::People, "users-group-rounded", tr("People and channels")),
        ]
        .into_iter()
        .map(|(value, glyph, label)| Segment::new(value, icon(glyph, "h-5 w-5")).named(label).with_tip(label))
        .collect::<Vec<_>>();
        segmented(segments, move || Some(kind.get()), move |k| kind.set(k), "segmented-glass segmented-icons shrink-0", tr("Show"))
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
                    let picture = avatar(store, m.author_id, "h-8 w-8");
                    let opened = m.clone();
                    view! {
                        button(r#type="button", class="search-row", on:click=move |_| { keep(); open_message(store, &opened) }) {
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
                        button(r#type="button", class="search-row", on:click=move |_| { keep(); open_file(store, &opened) }) {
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
                        button(r#type="button", class="search-row", on:click=move |_| { keep(); open_commit(store, &opened) }) {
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
                let picture = avatar(store, id, "h-8 w-8");
                view! {
                    button(r#type="button", class="search-row", on:click=move |_| { keep(); crate::parties::open_direct(store, id) }) {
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
                button(r#type="button", class="search-row", on:click=move |_| { keep(); store.open(id) }) {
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
    // What a screen reader is told as results come: how many were found (the rows themselves are not read out at each
    // change, nor the past searches listed while the field is empty).
    let said = move || {
        if words.with(Vec::is_empty) || searching.get() || results.with(Option::is_none) {
            return String::new();
        }
        let (m, f, c, p) = counts();
        match m + f + c + p {
            0 => trf("Nothing found for “{words}”.", &[("words", &query.get_clone().trim())]),
            n => crate::i18n::plural(n, "{n} result found.", "{n} results found."),
        }
    };
    let body = move || {
        if words.with(Vec::is_empty) {
            let latest = store.search_history.get_clone();
            if latest.searches.is_empty() {
                return view! {
                    div(class="search-empty") {
                        (icon("magnifier", "h-8 w-8"))
                        p { (tr("Search messages, files, commits, people and channels.")) }
                    }
                };
            }
            let (past, more) = older.with(&latest);
            return history(store, past, more, older, again);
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
            header(class="main-head absolute inset-x-0 top-0 z-30 pl-[var(--edge-left,var(--space))] pr-[var(--edge-right,var(--space))] pb-1/3", data-size-var="--header-height", data-size-var-on=".main-area") {
                div(class="flex h-[var(--entry-height)] w-full items-center gap-1 pl-1/3") {
                    (crate::ui::channel_badge(Some("magnifier".to_owned()), "h-9 w-9 flex-none", "h-[18px] w-[18px]"))
                    h1(class="min-w-0 flex-1 truncate px-1/3 text-[15px] font-semibold leading-tight tracking-tight") { (tr("Search")) }
                    div(class="search-filters") { (filters) }
                }
            }
            div(
                class="glass-page absolute inset-0 overflow-y-auto overflow-x-hidden overscroll-contain pl-[var(--edge-left,var(--space))] pr-[var(--edge-right,var(--space))]",
                style="padding-top: calc(var(--header-height, 64px) + var(--blur-distance)); padding-bottom: calc(var(--composer-height, 90px) + var(--blur-distance) + var(--keyboard-lift, 0px));",
            ) {
                p(class="sr-only", aria-live="polite") { (said) }
                div(class="mx-auto w-full max-w-[60rem] space-y-2 py-1") { (body) }
            }
            div(
                class="composer-zone absolute inset-x-0 bottom-0 z-10 pl-[var(--edge-left,var(--space))] pr-[var(--edge-right,var(--space))]",
                data-size-var="--composer-height",
                data-size-var-on=".main-area",
            ) {
                div(class="mx-auto w-full max-w-[60rem]") {
                    div(class="draft-bubble search-bubble px-1 pt-1") {
                        input(
                            r#ref=field,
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
    fn search_opens_on_command_k_on_a_mac_and_control_k_elsewhere() {
        // (key, mac, meta, ctrl, alt, shift)
        assert!(is_shortcut("k", "KeyK", true, true, false, false, false));
        assert!(is_shortcut("K", "KeyK", false, false, true, false, false));
        assert!(!is_shortcut("k", "KeyK", true, false, true, false, false), "Ctrl K on a Mac is the line's end");
        assert!(!is_shortcut("k", "KeyK", false, true, false, false, false));
        assert!(!is_shortcut("k", "KeyK", false, false, true, false, true), "Ctrl Shift K is another");
        assert!(!is_shortcut("k", "KeyK", false, false, true, true, false));
        assert!(!is_shortcut("j", "KeyJ", false, false, true, false, false));
        // A layout with no Latin letter there: the key's place; one with another Latin letter there (Dvorak's T): that one.
        assert!(is_shortcut("л", "KeyK", false, false, true, false, false));
        assert!(!is_shortcut("t", "KeyK", false, false, true, false, false));
    }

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
