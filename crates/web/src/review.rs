//! Comments on the lines of a pull request's changes. In its Changes tab, a line's number opens a box under the line
//! to comment on it; the comments written stand under their lines (followed through later commits), or, once their
//! line changed, at the top of their file, on an earlier version. Each is a reply in the pull request's thread, where
//! it shows with the lines it quotes.

use std::rc::Rc;

use polybius_protocol::{FileChange, Id, LineAnchor, LineComment, LineKind, Message, NewAnchor, NewMessage, PatchLine, Side};
use sycamore::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    code::{escape, file_head, when},
    highlight::{self, Highlighter, Lang},
    i18n::{plural, tr, trf},
    store::Store,
    ui::{avatar, icon},
};

/// What a row of a patch shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKind {
    /// Where a hunk begins (`@@ -12,5 +12,7 @@`).
    Hunk,
    Kept,
    Added,
    Removed,
    /// "\ No newline at end of file".
    Note,
}

/// A row of a patch: what it shows, the line's numbers before and after, and the line as the patch writes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub kind: RowKind,
    pub old: Option<i64>,
    pub new: Option<i64>,
    pub text: String,
}

impl Row {
    /// The line a comment on this row is about: an added or kept line in the version after the changes, a removed one
    /// in the version before.
    pub fn spot(&self) -> Option<(Side, i64)> {
        match self.kind {
            RowKind::Added | RowKind::Kept => self.new.map(|n| (Side::New, n)),
            RowKind::Removed => self.old.map(|n| (Side::Old, n)),
            RowKind::Hunk | RowKind::Note => None,
        }
    }

    /// Whether a comment on `line` of `side` stands under this row.
    fn holds(&self, side: Side, line: i64) -> bool {
        match side {
            Side::New => matches!(self.kind, RowKind::Added | RowKind::Kept) && self.new == Some(line),
            Side::Old => matches!(self.kind, RowKind::Removed | RowKind::Kept) && self.old == Some(line),
        }
    }
}

/// A patch's rows, with the numbers of their lines.
pub fn rows(patch: &str) -> Vec<Row> {
    let (mut old, mut new) = (0i64, 0i64);
    let mut rows = Vec::new();
    for line in patch.lines() {
        if let Some(rest) = line.strip_prefix("@@") {
            // "@@ -12,5 +12,7 @@ context"
            let mut numbers = rest.split_whitespace();
            old = numbers.next().and_then(|n| n.trim_start_matches('-').split(',').next()?.parse().ok()).unwrap_or(0);
            new = numbers.next().and_then(|n| n.trim_start_matches('+').split(',').next()?.parse().ok()).unwrap_or(0);
            rows.push(Row { kind: RowKind::Hunk, old: None, new: None, text: line.to_owned() });
            continue;
        }
        let row = match line.as_bytes().first() {
            Some(b'+') => {
                new += 1;
                Row { kind: RowKind::Added, old: None, new: Some(new - 1), text: line.to_owned() }
            }
            Some(b'-') => {
                old += 1;
                Row { kind: RowKind::Removed, old: Some(old - 1), new: None, text: line.to_owned() }
            }
            Some(b'\\') => Row { kind: RowKind::Note, old: None, new: None, text: line.to_owned() },
            _ => {
                old += 1;
                new += 1;
                Row { kind: RowKind::Kept, old: Some(old - 1), new: Some(new - 1), text: line.to_owned() }
            }
        };
        rows.push(row);
    }
    rows
}

/// Each row's line as HTML, highlighted in the language of the file at `path` if it is known. Each side of the changes
/// is read on its own, so that what a line leaves open (a comment, a long string) carries to the next line of its side.
pub fn cells(rows: &[Row], path: &str) -> Vec<String> {
    let length: usize = rows.iter().map(|row| row.text.len()).sum();
    let Some(lang) = Lang::from_path(path).filter(|_| length <= highlight::MAX_LENGTH) else {
        return rows.iter().map(|row| escape(&row.text)).collect();
    };
    let (mut before, mut after) = (Highlighter::new(lang), Highlighter::new(lang));
    let mut unused = String::new();
    rows.iter()
        .map(|row| {
            // A line's first character says how it changed; the code follows.
            let (mark, line) = row.text.split_at(usize::from(row.text.starts_with([' ', '+', '-'])));
            let mut html = escape(mark);
            match row.kind {
                RowKind::Hunk => {
                    // A hunk starts further on in the file, where nothing is known to be open.
                    (before, after) = (Highlighter::new(lang), Highlighter::new(lang));
                    return escape(&row.text);
                }
                RowKind::Note => return escape(&row.text),
                RowKind::Added => after.line(line, &mut html),
                RowKind::Removed => before.line(line, &mut html),
                RowKind::Kept => {
                    after.line(line, &mut html);
                    unused.clear();
                    before.line(line, &mut unused);
                }
            }
            html
        })
        .collect()
}

/// A row as HTML: its numbers before and after, then its line (`cell`, as HTML). A row that can be commented on carries
/// its index, which a click on its numbers reads.
pub fn row_html(index: usize, row: &Row, commentable: bool, cell: &str) -> String {
    let class = match row.kind {
        RowKind::Hunk => "dl hunk",
        RowKind::Kept => "dl",
        RowKind::Added => "dl add",
        RowKind::Removed => "dl del",
        RowKind::Note => "dl note",
    };
    let number = |n: Option<i64>| n.map(|n| n.to_string()).unwrap_or_default();
    let spot = row.spot().filter(|_| commentable);
    let data = if spot.is_some() { format!(" data-i=\"{index}\"") } else { String::new() };
    // The number of the line a comment would be about opens the box from the keyboard too.
    let number_cell = |side: Side, n: Option<i64>| match spot {
        Some((s, line)) if s == side => {
            let label = match side {
                Side::New => trf("Comment on line {line}", &[("line", &line)]),
                Side::Old => trf("Comment on line {line}, before the changes", &[("line", &line)]),
            };
            format!("<span role=\"button\" tabindex=\"0\" aria-label=\"{}\">{}</span>", escape(&label), number(n))
        }
        _ => format!("<span>{}</span>", number(n)),
    };
    format!(
        "<div class=\"{class}\"{data}>{}{}<span>{cell}</span></div>",
        number_cell(Side::Old, row.old),
        number_cell(Side::New, row.new)
    )
}

/// A patch of the file at `path` as HTML rows (a commit's, where nothing is commented on).
pub fn patch_html(patch: &str, path: &str) -> String {
    let rows = rows(patch);
    let cells = cells(&rows, path);
    rows.iter().zip(&cells).enumerate().map(|(i, (row, cell))| row_html(i, row, false, cell)).collect()
}

/// The lines a comment quotes, of the file at `path`, as rows.
fn quoted_rows(excerpt: &[PatchLine], path: &str) -> String {
    let rows: Vec<Row> = excerpt
        .iter()
        .map(|line| {
            let (kind, mark) = match line.kind {
                LineKind::Kept => (RowKind::Kept, ' '),
                LineKind::Added => (RowKind::Added, '+'),
                LineKind::Removed => (RowKind::Removed, '-'),
            };
            Row { kind, old: line.old, new: line.new, text: format!("{mark}{}", line.text) }
        })
        .collect();
    let cells = cells(&rows, path);
    rows.iter().zip(&cells).enumerate().map(|(i, (row, cell))| row_html(i, row, false, cell)).collect()
}

/// Where a comment is, in words: "line 12 of src/main.rs" (and "before the changes" for a line removed).
pub fn place_words(anchor: &LineAnchor) -> String {
    match anchor.side {
        Side::New => trf("line {line}", &[("line", &anchor.line)]),
        Side::Old => trf("line {line}, before the changes", &[("line", &anchor.line)]),
    }
}

/// The lines a comment quotes, under the file and the line: in its thread, and among the comments on an earlier
/// version. `open`, if given, makes the head a way to the line in the pull request's changes.
pub fn quote(anchor: &LineAnchor, open: Option<Rc<dyn Fn()>>) -> View {
    let html = quoted_rows(&anchor.excerpt, &anchor.path);
    let path = anchor.path.clone();
    let place = place_words(anchor);
    let head = view! {
        (icon("file-code", "h-4 w-4 flex-none"))
        span(class="min-w-0 truncate font-mono text-[12px]") { (path) }
        span(class="flex-none text-xs text-faint") { (place) }
    };
    let head = match open {
        Some(open) => view! {
            button(r#type="button", class="quote-head", title=tr("Show it in the changes"), on:click=move |_| open()) { (head) }
        },
        None => view! { div(class="quote-head") { (head) } },
    };
    view! {
        div(class="quote") {
            (head)
            div(class="diff quote-lines", dangerously_set_inner_html=html)
        }
    }
}

/// What a pull request's Changes tab shares among its files, for the comments on their lines.
#[derive(Clone, Copy)]
pub struct Review {
    pub store: Store,
    pub channel: Id,
    /// The pull request's card, whose thread holds the comments.
    pub thread: Id,
    /// The changes shown: where the branches part, and the proposed branch's tip.
    pub changes: Signal<(String, String)>,
    /// The comments, placed in those changes.
    pub comments: Signal<Vec<LineComment>>,
    /// The line a comment is being written on: its file (by its path after the changes), its side and its number.
    pub writing: Signal<Option<(String, Side, i64)>>,
    pub draft: Signal<String>,
    pub sending: Signal<bool>,
}

/// Whether a comment is on a file of these changes: one known by `path` after them, `old_path` before.
fn on_file(comment: &LineComment, path: &str, old_path: &str) -> bool {
    comment.message.anchor.as_ref().is_some_and(|a| match a.side {
        Side::New => a.path == path,
        Side::Old => a.path == old_path,
    })
}

/// Whether a comment is on a file of `files` at all.
pub fn on_some_file(comment: &LineComment, files: &[(String, String)]) -> bool {
    files.iter().any(|(path, old_path)| on_file(comment, path, old_path))
}

/// A piece of a file's patch: rows (from, to, its end left out), or the comments under a row.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Piece {
    Rows(usize, usize),
    Talk(usize),
}

/// The pieces of a patch of `count` rows, with comments under the rows `talking` (in order).
fn pieces(count: usize, talking: &[usize]) -> Vec<Piece> {
    let mut pieces = Vec::new();
    let mut from = 0;
    for &row in talking {
        if row >= count {
            continue;
        }
        if row + 1 > from {
            pieces.push(Piece::Rows(from, row + 1));
        }
        pieces.push(Piece::Talk(row));
        from = row + 1;
    }
    if from < count {
        pieces.push(Piece::Rows(from, count));
    }
    pieces
}

/// A file of a pull request's changes: its name, how it changed, and its patch, with the comments on its lines (and
/// those on an earlier version of it, at its top).
pub fn reviewed_change(review: Review, change: FileChange) -> View {
    let Review { store, comments, writing, .. } = review;
    let rows = Rc::new(change.patch.as_deref().map(rows).unwrap_or_default());
    let open = create_signal(!rows.is_empty() && rows.len() <= 400);
    let earlier_open = create_signal(false);
    let path = change.path.clone();
    let old_path = change.old_path.clone().unwrap_or_else(|| change.path.clone());
    // This file's comments: each with the row it stands under, or none (on an earlier version).
    let placed = {
        let (rows, path, old_path) = (rows.clone(), path.clone(), old_path.clone());
        create_selector(move || {
            comments.with(|all| {
                all.iter()
                    .filter(|c| on_file(c, &path, &old_path))
                    .map(|c| {
                        let side = c.message.anchor.as_ref().map_or(Side::New, |a| a.side);
                        let row = c.line.and_then(|line| rows.iter().position(|r| r.holds(side, line)));
                        (c.message.id, row, c.line.is_some())
                    })
                    .collect::<Vec<(Id, Option<usize>, bool)>>()
            })
        })
    };
    // Those under no row: on a line since changed (an earlier version), or on one the patch does not show.
    let earlier = create_selector(move || {
        placed.with(|p| p.iter().filter(|(_, row, _)| row.is_none()).map(|(id, _, known)| (*id, *known)).collect::<Vec<_>>())
    });
    // The rows comments stand under, with the one being written on.
    let layout = {
        let (rows, path) = (rows.clone(), path.clone());
        create_selector(move || {
            let mut talking: Vec<usize> = placed.with(|p| p.iter().filter_map(|(_, row, _)| *row).collect());
            let written = writing.with(|w| match w {
                Some((file, side, line)) if *file == path => rows.iter().position(|r| r.spot() == Some((*side, *line))),
                _ => None,
            });
            talking.extend(written);
            talking.sort_unstable();
            talking.dedup();
            pieces(rows.len(), &talking)
        })
    };

    // A comment to show, asked for from its thread: this file opens, and the comment scrolls into view.
    create_effect(move || {
        let Some(target) = store.code_focus.get() else { return };
        let Some(row) = placed.with(|p| p.iter().find(|(id, _, _)| *id == target).map(|(_, row, _)| *row)) else {
            return;
        };
        untrack(|| {
            // Set only if they change: setting rebuilds what they show, a comment being written with it.
            if !open.get_untracked() {
                open.set(true);
            }
            if row.is_none() && !earlier_open.get_untracked() {
                earlier_open.set(true);
            }
            store.code_focus.set(None);
        });
        gloo_timers::callback::Timeout::new(80, move || {
            let element =
                web_sys::window().and_then(|w| w.document()).and_then(|d| d.get_element_by_id(&format!("lc-{target}")));
            if let Some(element) = element {
                let options = web_sys::ScrollIntoViewOptions::new();
                options.set_block(web_sys::ScrollLogicalPosition::Center);
                options.set_behavior(web_sys::ScrollBehavior::Smooth);
                element.scroll_into_view_with_scroll_into_view_options(&options);
                // Played again if it played before: taken off, laid out, put back.
                element.class_list().remove_1("flash").ok();
                if let Some(element) = element.dyn_ref::<web_sys::HtmlElement>() {
                    let _ = element.offset_width();
                }
                element.class_list().add_1("flash").ok();
            }
        })
        .forget();
    });

    let count = create_selector(move || placed.with(Vec::len));
    let badge = view! {
        (if count.get() > 0 {
            let n = count.get();
            view! {
                span(class="comment-count", title=plural(n, "{n} comment", "{n} comments")) {
                    (icon("chat-round-line", "h-3.5 w-3.5")) (n.to_string())
                }
            }
        } else {
            view! {}
        })
    };
    let has_patch = !rows.is_empty();
    let head = file_head(&change, open, has_patch, badge);

    let on_click = {
        let (rows, path) = (rows.clone(), path.clone());
        move |e: web_sys::MouseEvent| {
            // Only a line's numbers open the box, so that selecting code stays possible.
            let Some(target) = e.target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) else { return };
            let Ok(Some(number)) = target.closest(".dl[data-i] > span:not(:last-child)") else { return };
            let Some(index) = number.parent_element().and_then(|r| r.get_attribute("data-i")?.parse::<usize>().ok()) else {
                return;
            };
            if let Some((side, line)) = rows.get(index).and_then(Row::spot) {
                writing.set(Some((path.clone(), side, line)));
            }
        }
    };
    let on_key = {
        let (rows, path) = (rows.clone(), path.clone());
        move |e: web_sys::KeyboardEvent| {
            if e.key() != "Enter" && e.key() != " " {
                return;
            }
            let Some(target) = e.target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) else { return };
            if !target.matches(".dl[data-i] > span[role=button]").unwrap_or(false) {
                return;
            }
            let Some(index) = target.parent_element().and_then(|r| r.get_attribute("data-i")?.parse::<usize>().ok()) else {
                return;
            };
            if let Some((side, line)) = rows.get(index).and_then(Row::spot) {
                e.prevent_default();
                writing.set(Some((path.clone(), side, line)));
            }
        }
    };
    let body = {
        let (rows, path, old_path) = (rows.clone(), path.clone(), old_path.clone());
        move || {
            if !open.get() {
                return view! {};
            }
            let (rows, path, old_path) = (rows.clone(), path.clone(), old_path.clone());
            // Highlighted when the file opens.
            let cells = Rc::new(cells(&rows, &path));
            let (on_click, on_key) = (on_click.clone(), on_key.clone());
            view! {
                div(class="diff commentable", on:click=on_click, on:keydown=on_key) {
                    Keyed(
                        list=layout,
                        view=move |piece| match piece {
                            Piece::Rows(from, to) => {
                                let html: String = (from..to).map(|i| row_html(i, &rows[i], true, &cells[i])).collect();
                                view! { div(dangerously_set_inner_html=html) }
                            }
                            Piece::Talk(row) => talk(review, path.clone(), old_path.clone(), rows[row].spot(), row, placed),
                        },
                        key=|piece| piece.clone(),
                    )
                }
            }
        }
    };
    let earlier_view = move || {
        let found = earlier.get_clone();
        // A file without a patch to open (binary, or too long) shows them all the same.
        if found.is_empty() || (has_patch && !open.get()) {
            return view! {};
        }
        let n = found.len();
        let unshown = found.iter().filter(|(_, known)| *known).count();
        let label = match unshown {
            0 => plural(n, "{n} comment on an earlier version", "{n} comments on an earlier version"),
            u if u == n => plural(n, "{n} comment on a line not shown here", "{n} comments on lines not shown here"),
            _ => plural(n, "{n} comment not on the lines shown", "{n} comments not on the lines shown"),
        };
        let ids: Vec<Id> = found.iter().map(|(id, _)| *id).collect();
        view! {
            div(class="earlier") {
                button(r#type="button", class="earlier-toggle", aria-expanded=move || earlier_open.get().to_string(), on:click=move |_| earlier_open.set(!earlier_open.get())) {
                    (icon("history", "h-4 w-4")) (label)
                    span(class=if earlier_open.get() { "chevron open" } else { "chevron" }) { (icon("alt-arrow-down", "h-4 w-4")) }
                }
                (if earlier_open.get() {
                    let shown = ids.iter().map(|id| comment_view(review, *id, true)).collect::<Vec<_>>();
                    view! { div(class="space-y-1 pt-1/3") { (shown) } }
                } else {
                    view! {}
                })
            }
        }
    };
    view! {
        section(class="diff-file") {
            (head)
            (earlier_view)
            (body)
        }
    }
}

/// The comments under a row (`spot`: the line it shows), and the box to answer them, or to write the first.
fn talk(
    review: Review,
    path: String,
    old_path: String,
    spot: Option<(Side, i64)>,
    row: usize,
    placed: ReadSignal<Vec<(Id, Option<usize>, bool)>>,
) -> View {
    let Review { writing, .. } = review;
    let ids = create_selector(move || {
        placed.with(|p| p.iter().filter(|(_, at, _)| *at == Some(row)).map(|(id, _, _)| *id).collect::<Vec<Id>>())
    });
    let file = path.clone();
    let is_writing = create_selector(move || {
        writing.with(|w| w.as_ref().is_some_and(|(f, side, line)| *f == file && Some((*side, *line)) == spot))
    });
    let answer = move || {
        if is_writing.get() {
            let Some((side, line)) = spot else { return view! {} };
            return composer(review, path.clone(), old_path.clone(), side, line);
        }
        let Some((side, line)) = spot else { return view! {} };
        let file = path.clone();
        view! {
            button(r#type="button", class="btn btn-small reply-line", on:click=move |_| writing.set(Some((file.clone(), side, line)))) {
                (icon("reply", "h-4 w-4")) (tr("Reply"))
            }
        }
    };
    view! {
        div(class="line-talk") {
            Keyed(list=ids, view=move |id| comment_view(review, id, false), key=|id| *id)
            (answer)
        }
    }
}

/// A comment, as its line shows it (`quoted`: with the lines it quotes, for one on an earlier version).
fn comment_view(review: Review, id: Id, quoted: bool) -> View {
    let Review { store, comments, .. } = review;
    let message =
        create_selector(move || comments.with(|all| all.iter().find(|c| c.message.id == id).map(|c| c.message.clone())));
    let usernames: Vec<String> = store.users.with_untracked(|users| users.iter().map(|u| u.username.clone()).collect());
    let shown = move || {
        let Some(message) = message.get_clone() else { return view! {} };
        let name = store.user(message.author_id).map_or_else(|| tr("Someone").to_owned(), |u| u.display_name);
        let at = when(message.created_at);
        let at = if message.edited_at.is_some() { trf("{time} (edited)", &[("time", &at)]) } else { at };
        // (Its files show as chips, those it placed where they sit and the others after its text.)
        let (mut html, placed) = crate::markdown::render_message(
            &message.body,
            &usernames,
            &message.attachments,
            Some((message.channel_id, message.author_id)),
        );
        let left: Vec<_> = message
            .attachments
            .iter()
            .filter(|a| a.kind != polybius_protocol::AttachmentKind::Voice && !placed.contains(&a.id))
            .cloned()
            .collect();
        if !left.is_empty() {
            html.push_str(&format!("<p>{}</p>", crate::attachments::chips_html(&left)));
        }
        let quote_view = match (&message.anchor, quoted) {
            (Some(anchor), true) => quote(anchor, None),
            _ => view! {},
        };
        let picture = avatar(store, message.author_id, "h-7 w-7 text-[10px]");
        let tag = crate::parties::role_tag_in(store, message.author_id, Some(message.channel_id));
        view! {
            div(class="line-comment", id=format!("lc-{id}")) {
                div(class="flex-none") { (picture) }
                div(class="min-w-0 flex-1") {
                    p(class="flex flex-wrap items-baseline gap-x-1") {
                        span(class="inline-flex min-w-0 items-center gap-1/2") {
                            span(class="text-[13px] font-semibold text-text") { (name) }
                            (tag)
                        }
                        span(class="text-xs text-faint") { (at) }
                    }
                    (quote_view)
                    div(class="message-body break-words text-[14px] leading-relaxed text-text", dangerously_set_inner_html=html, on:click=crate::notes::follow_link)
                }
            }
        }
    };
    view! { (shown) }
}

/// The box to write a comment on `line` of `side`: sent as a reply in the pull request's thread, anchored there.
fn composer(review: Review, path: String, old_path: String, side: Side, line: i64) -> View {
    let Review { store, channel, thread, changes, comments, writing, draft, sending } = review;
    let field = create_node_ref();
    let file = path.clone();
    let send: Rc<dyn Fn()> = Rc::new(move || {
        let body = draft.get_clone_untracked();
        if body.trim().is_empty() || sending.get_untracked() {
            return;
        }
        let (base, head) = changes.get_clone_untracked();
        let anchor_path = match side {
            Side::New => file.clone(),
            Side::Old => old_path.clone(),
        };
        let form = NewMessage {
            body: body.clone(),
            thread_root: Some(thread),
            attachments: Vec::new(),
            anchor: Some(NewAnchor { base, head, path: anchor_path, side, line }),
        };
        let spot = (file.clone(), side, line);
        sending.set(true);
        spawn_local(async move {
            let posted = api::post::<Message>(&format!("/api/channels/{channel}/messages"), &form).await;
            if !sending.is_alive() {
                return;
            }
            sending.set(false);
            match posted {
                Ok(message) => {
                    // Shown at once; the comments read again (it arrives live) place it for good.
                    comments.update(|all| {
                        if !all.iter().any(|c| c.message.id == message.id) {
                            all.push(LineComment { message, line: Some(line) });
                        }
                    });
                    if draft.with_untracked(|d| *d == body) {
                        draft.set(String::new());
                    }
                    if writing.with_untracked(|w| w.as_ref() == Some(&spot)) {
                        writing.set(None);
                    }
                }
                Err(e) => {
                    // The changes moved on: they are read again.
                    if e.status == 409 {
                        store.code_version.update(|v| *v += 1);
                    }
                    store.fail(e);
                }
            }
        });
    });
    let on_key = {
        let send = send.clone();
        move |e: web_sys::KeyboardEvent| {
            if e.key() == "Enter" && (e.meta_key() || e.ctrl_key()) && !e.is_composing() {
                e.prevent_default();
                send();
            } else if e.key() == "Escape" {
                writing.set(None);
            }
        }
    };
    on_mount(move || {
        if let Some(field) = field.try_get().and_then(|n| n.dyn_into::<web_sys::HtmlElement>().ok()) {
            let _ = field.focus();
        }
    });
    let placeholder = match side {
        Side::New => trf("Comment on line {line}…", &[("line", &line)]),
        Side::Old => trf("Comment on line {line}, before the changes…", &[("line", &line)]),
    };
    let cancel = move |_| {
        writing.set(None);
        draft.set(String::new());
    };
    view! {
        div(class="line-composer") {
            textarea(r#ref=field, class="field text-[14px]", rows="3", placeholder=placeholder, aria-label=tr("Your comment"), bind:value=draft, on:keydown=on_key)
            div(class="flex items-center justify-end gap-1") {
                span(class="mr-auto hidden text-xs text-faint sm:inline") { (tr("⌘ or Ctrl + Enter sends")) }
                button(r#type="button", class="btn btn-small", on:click=cancel) { (tr("Cancel")) }
                button(r#type="button", class="btn btn-small btn-primary", disabled=move || sending.get() || draft.with(|d| d.trim().is_empty()), on:click=move |_| send()) {
                    (tr("Comment"))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_are_highlighted_side_by_side() {
        let found = rows("@@ -1,3 +1,3 @@\n /* a\n-<b> */\n+<c>\n d */ x\n");
        let html = cells(&found, "src/lib.rs");
        assert_eq!(html[0], "@@ -1,3 +1,3 @@");
        assert_eq!(html[1], " <span class=\"hl-comment\">/* a</span>");
        // The comment is closed in the version before, and goes on in the one after.
        assert_eq!(html[2], "-<span class=\"hl-comment\">&lt;b&gt; */</span>");
        assert_eq!(html[3], "+<span class=\"hl-comment\">&lt;c&gt;</span>");
        assert_eq!(html[4], " <span class=\"hl-comment\">d */</span> x");
        // A file in no language known stays plain, escaped.
        assert_eq!(cells(&found, "notes.txt")[2], "-&lt;b&gt; */");
    }

    #[test]
    fn rows_number_their_lines() {
        let found = rows("@@ -1,3 +1,3 @@\n a\n-b\n+c\n d\n\\ No newline at end of file\n");
        let kinds: Vec<RowKind> = found.iter().map(|r| r.kind).collect();
        assert_eq!(kinds, [RowKind::Hunk, RowKind::Kept, RowKind::Removed, RowKind::Added, RowKind::Kept, RowKind::Note]);
        assert_eq!(found[2].spot(), Some((Side::Old, 2)));
        assert_eq!(found[3].spot(), Some((Side::New, 2)));
        assert_eq!(found[4].spot(), Some((Side::New, 3)));
        assert!(found[4].holds(Side::Old, 3));
        assert_eq!(found[0].spot(), None);
    }

    #[test]
    fn comments_split_the_rows() {
        assert_eq!(pieces(5, &[]), [Piece::Rows(0, 5)]);
        assert_eq!(pieces(5, &[1, 4]), [Piece::Rows(0, 2), Piece::Talk(1), Piece::Rows(2, 5), Piece::Talk(4)]);
        assert_eq!(
            pieces(3, &[0, 1]),
            [Piece::Rows(0, 1), Piece::Talk(0), Piece::Rows(1, 2), Piece::Talk(1), Piece::Rows(2, 3)]
        );
        assert_eq!(pieces(2, &[7]), [Piece::Rows(0, 2)]);
    }
}
