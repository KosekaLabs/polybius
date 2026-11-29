//! Markdown, rendered to HTML for messages, notes and a repository's documents. Raw HTML in the source is shown as text,
//! never run (in a repository's document, only its text and its relative images are kept, as GitHub-style READMEs are
//! full of it); links keep only safe schemes; `@username` mentions of people in the workspace are marked; in notes,
//! `[[wiki links]]` open other notes of the folder (or, as `[[#channel/path]]`, another channel's document) and relative
//! images come from it; in a message, a channel's document named as `[[#channel/path]]`, or by its address written out,
//! shows as its chip and opens in place (`doc_links`); in a repository's document,
//! relative links open in the repository and relative images come from it. A fenced code block whose language is known
//! is highlighted, and every code block has a Copy button (and a Run button, for the admin's terminal, when its language
//! is a shell's: `terminal.rs` shows it and acts on both). A time written in UTC shows in the reader's own time
//! (`local_time`).

use polybius_protocol::{Attachment, AttachmentKind, Id, marks};
use pulldown_cmark::{CodeBlockKind, CowStr, Event, LinkType, Options, Parser, Tag, TagEnd, TextMergeStream, html};

use crate::highlight::{self, Lang};

/// Where a note lives, to resolve its links and images; `None` for a message.
pub struct NoteContext<'a> {
    pub channel_id: i64,
    /// The note's own path, `folder/Note.md`.
    pub path: &'a str,
}

/// Where a repository's document is (a README, say), to resolve its relative links and images.
pub struct RepoContext<'a> {
    pub channel_id: i64,
    /// The branch, tag or commit shown.
    pub rev: &'a str,
    /// The folder the document is in (empty at the top).
    pub folder: &'a str,
}

/// What a rendering is for.
#[derive(Clone, Copy)]
enum Context<'a> {
    Message,
    Note(&'a NoteContext<'a>),
    Repo(&'a RepoContext<'a>),
}

pub(crate) fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// Percent-encodes a path for a query string.
pub fn encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~/".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Whether a link target is safe to follow: web and mail links, or a relative path.
fn safe_url(url: &str) -> bool {
    let lower = url.trim().to_lowercase();
    match lower.split_once(':') {
        Some((scheme, _)) if !scheme.contains('/') => matches!(scheme, "http" | "https" | "mailto"),
        _ => true,
    }
}

/// The folder a note is in (`a/b` for `a/b/Note.md`, empty at the top).
fn folder_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

/// A path relative to the note's folder, made relative to the project folder (`..` handled).
fn resolve(base_folder: &str, target: &str) -> String {
    let mut parts: Vec<&str> =
        if target.starts_with('/') { Vec::new() } else { base_folder.split('/').filter(|p| !p.is_empty()).collect() };
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    parts.join("/")
}

/// Splits text on `@username` mentions of known people, marking them.
fn mentions(text: &str, usernames: &[String], out: &mut Vec<Event<'static>>) {
    let mut rest = text;
    let mut plain = String::new();
    while let Some(at) = rest.find('@') {
        let before_ok = at == 0 || !rest[..at].chars().last().is_some_and(|c| c.is_alphanumeric());
        let after = &rest[at + 1..];
        let len = after.find(|c: char| !(c.is_ascii_alphanumeric() || "._-".contains(c))).unwrap_or(after.len());
        let name = after[..len].trim_end_matches('.');
        if before_ok && !name.is_empty() && usernames.iter().any(|u| u.eq_ignore_ascii_case(name)) {
            plain.push_str(&rest[..at]);
            times(&std::mem::take(&mut plain), out);
            out.push(Event::InlineHtml(CowStr::from(format!(r#"<span class="mention">@{}</span>"#, escape(name)))));
            rest = &after[name.len()..];
        } else {
            plain.push_str(&rest[..=at]);
            rest = after;
        }
    }
    plain.push_str(rest);
    times(&plain, out);
}

/// Text, each time it writes in UTC shown in the reader's own time (`local_time`), the time as written in its tooltip.
fn times(text: &str, out: &mut Vec<Event<'static>>) {
    for part in crate::local_time::for_reader(text) {
        match part {
            crate::local_time::Part::Text("") => {}
            crate::local_time::Part::Text(text) => out.push(Event::Text(CowStr::from(text.to_owned()))),
            crate::local_time::Part::Time { written, local, datetime } => out.push(Event::InlineHtml(CowStr::from(format!(
                r#"<time class="local-time" datetime="{}" title="{}">{}</time>"#,
                escape(&datetime),
                escape(written),
                escape(&local)
            )))),
        }
    }
}

/// Where a bare web address in `text` ends: at a space, and without the punctuation that usually follows one (a final
/// full stop, comma or closing bracket that has no opening one in the address).
fn url_end(text: &str) -> usize {
    let mut end = text.find(char::is_whitespace).unwrap_or(text.len());
    while end > 0 {
        let last = text[..end].chars().last().unwrap_or(' ');
        let unbalanced_close = last == ')' && text[..end].matches('(').count() < text[..end].matches(')').count();
        if ".,;:!?'\"".contains(last) || unbalanced_close {
            end -= last.len_utf8();
        } else {
            break;
        }
    }
    end
}

/// Splits text on `[[#channel/path]]` links to a channel's documents, each shown as its chip (`doc_links`); the rest
/// goes on to the web addresses, where one of a channel's documents shows as its chip too.
fn doc_chips(text: &str, usernames: &[String], out: &mut Vec<Event<'static>>) {
    let mut rest = text;
    while let Some(start) = rest.find("[[#") {
        let inside = &rest[start + 2..];
        let found = inside.find("]]").and_then(|end| Some((end, crate::doc_links::parse_wiki(&inside[..end])?)));
        let Some((end, (link, words))) = found else {
            autolinks(&rest[..start + 3], usernames, true, out);
            rest = &rest[start + 3..];
            continue;
        };
        autolinks(&rest[..start], usernames, true, out);
        out.push(Event::InlineHtml(CowStr::from(crate::doc_links::chip_html(&link, words.as_deref()))));
        rest = &inside[end + 2..];
    }
    autolinks(rest, usernames, true, out);
}

/// Splits text on bare web addresses (`https://…`), making them links (as their chips when `chips`, in a message: one
/// of a channel's documents on this server as its own); the rest goes on to the mentions.
fn autolinks(text: &str, usernames: &[String], chips: bool, out: &mut Vec<Event<'static>>) {
    let mut rest = text;
    loop {
        let start = ["https://", "http://"].iter().filter_map(|scheme| rest.find(scheme)).min();
        let Some(start) = start else { break };
        let len = url_end(&rest[start..]);
        if len <= "https://".len() {
            mentions(&rest[..start + len.max(1)], usernames, out);
            rest = &rest[start + len.max(1)..];
            continue;
        }
        mentions(&rest[..start], usernames, out);
        let url = rest[start..start + len].to_owned();
        if let Some(link) = crate::doc_links::from_href(&url).filter(|_| chips) {
            out.push(Event::InlineHtml(CowStr::from(crate::doc_links::chip_html(&link, None))));
            rest = &rest[start + len..];
            continue;
        }
        // In a message, a web address shows as a pill too, never a miniature of the page.
        if chips && safe_url(&url) {
            out.push(Event::InlineHtml(CowStr::from(crate::doc_links::web_chip_html(&url))));
            rest = &rest[start + len..];
            continue;
        }
        out.push(Event::Start(Tag::Link {
            link_type: LinkType::Autolink,
            dest_url: CowStr::from(url.clone()),
            title: CowStr::from(""),
            id: CowStr::from(""),
        }));
        out.push(Event::Text(CowStr::from(url)));
        out.push(Event::End(TagEnd::Link));
        rest = &rest[start + len..];
    }
    mentions(rest, usernames, out);
}

/// A message's files, while its text is rendered: those it places where their marks are (`marks`), each once, as chips,
/// and those it placed so far. Outside a message there are none, and the text is left as it is.
struct Files<'a> {
    list: Option<&'a [Attachment]>,
    placed: Vec<Id>,
    /// The message's conversation and author, for its voice messages to play (none in a live draft).
    from: Option<(Id, Id)>,
    /// Its voice messages are not placed: it is one voice message alone, which shows as its full player.
    voice_apart: bool,
}

impl Files<'_> {
    /// Text where no chip can go (code, a link's words, a picture's description): each placed file by its name.
    fn names<'t>(&self, text: CowStr<'t>) -> CowStr<'t> {
        match self.list {
            Some(list) if marks::has_marks(&text) => {
                CowStr::from(marks::replace(&text, |id| list.iter().find(|a| a.id == id).map(|a| a.name.clone())))
            }
            _ => text,
        }
    }

    /// Text of a paragraph: each file placed in it as its chip (a voice message as its pill; a file the message does
    /// not carry, or one placed already, as nothing), the rest on to the links and mentions (in a message, the channels'
    /// documents it names as their chips first).
    fn text(&mut self, text: &str, usernames: &[String], out: &mut Vec<Event<'static>>) {
        let linked = |text: &str, out: &mut Vec<Event<'static>>| match self.list {
            Some(_) => doc_chips(text, usernames, out),
            None => autolinks(text, usernames, false, out),
        };
        let Some(list) = self.list.filter(|_| marks::has_marks(text)) else {
            linked(text, out);
            return;
        };
        for part in marks::parts(text) {
            match part {
                marks::Part::Text(text) => linked(text, out),
                marks::Part::File(id) => {
                    let file = list.iter().find(|a| a.id == id && !(self.voice_apart && a.kind == AttachmentKind::Voice));
                    if let Some(file) = file.filter(|_| !self.placed.contains(&id)) {
                        self.placed.push(id);
                        let chip = match file.kind {
                            AttachmentKind::Voice => crate::attachments::voice_chip_html(file, self.from),
                            _ => crate::attachments::chip_html(file),
                        };
                        out.push(Event::InlineHtml(CowStr::from(chip)));
                    }
                }
            }
        }
    }
}

/// A repository's file, as the browser asks for it.
fn repo_file(repo: &RepoContext, path: &str) -> String {
    crate::api::ws_path(&format!(
        "/api/channels/{}/repository/blob?rev={}&path={}",
        repo.channel_id,
        encode(repo.rev),
        encode(path)
    ))
}

/// An attribute's value in an HTML tag's text (`img src="x" alt='y'`), if it has it.
fn attribute(tag: &str, name: &str) -> Option<String> {
    // ASCII lowercase keeps every byte where it was, so positions in one are positions in the other.
    let lower = tag.to_ascii_lowercase();
    let mut from = 0;
    while let Some(found) = lower[from..].find(name) {
        let at = from + found;
        from = at + name.len();
        let separated = at > 0 && lower.as_bytes()[at - 1].is_ascii_whitespace();
        let after = lower[from..].trim_start();
        if !separated || !after.starts_with('=') {
            continue;
        }
        let value = tag[tag.len() - after.len() + 1..].trim_start();
        let (quote, body) = match value.chars().next() {
            Some(q @ ('"' | '\'')) => (Some(q), &value[1..]),
            _ => (None, value),
        };
        let end = match quote {
            Some(q) => body.find(q),
            None => body.find(|c: char| c.is_whitespace() || c == '/'),
        }
        .unwrap_or(body.len());
        return Some(body[..end].to_owned());
    }
    None
}

/// The few entities raw HTML in a README uses, as their characters.
fn entities(text: &str) -> String {
    text.replace("&nbsp;", "\u{a0}").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&amp;", "&")
}

/// A path as written in a link (`User%20Guide.md`), as the file is named (`User Guide.md`).
fn decoded(path: &str) -> String {
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if bytes[i] == b'%'
            && let (Some(Some(high)), Some(Some(low))) = (bytes.get(i + 1).map(|b| hex(*b)), bytes.get(i + 2).map(|b| hex(*b)))
        {
            #[allow(clippy::cast_possible_truncation)]
            out.push((high * 16 + low) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A relative path in a repository's document, as the repository names it: without its query or fragment
/// (`?raw=true`, `#readme`), percent-escapes read, resolved from the document's folder.
fn repo_path(repo: &RepoContext, target: &str) -> String {
    resolve(repo.folder, &decoded(target.split(['?', '#']).next().unwrap_or_default()))
}

/// The tags that make a new line where they are dropped.
const BLOCK_TAGS: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "br",
    "center",
    "dd",
    "details",
    "div",
    "dl",
    "dt",
    "figcaption",
    "figure",
    "footer",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hr",
    "li",
    "nav",
    "ol",
    "p",
    "picture",
    "pre",
    "section",
    "summary",
    "table",
    "td",
    "th",
    "tr",
    "ul",
];

/// Raw HTML in a repository's document (a whole HTML block, or one inline tag): its text, its images that come from
/// the repository, and a line break where a block's tag was; no tag of it is kept, nor what comments, scripts and
/// styles hold.
fn html_text(raw: &str, repo: &RepoContext, inline: bool, out: &mut Vec<Event<'static>>) {
    let first = out.len();
    // Whether the last thing written is a break (or nothing yet, in a block): no break goes after one.
    let mut broke = !inline;
    let mut rest = raw;
    while let Some(start) = rest.find('<') {
        let text = &rest[..start];
        if !text.trim().is_empty() {
            out.push(Event::Text(CowStr::from(entities(text))));
            broke = false;
        }
        if rest[start..].starts_with("<!--") {
            rest = rest[start + 4..].split_once("-->").map_or("", |(_, tail)| tail);
            continue;
        }
        let Some(length) = rest[start..].find('>') else {
            rest = &rest[start..];
            break;
        };
        let tag = &rest[start + 1..start + length];
        let name = tag
            .trim_start_matches('/')
            .split(|c: char| c.is_ascii_whitespace() || c == '/')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let closing = tag.starts_with('/');
        // What a script or a style holds is not text to read.
        if !closing && (name == "script" || name == "style") {
            let end = format!("</{name}");
            let after = &rest[start + length + 1..];
            rest = match after.to_ascii_lowercase().find(&end) {
                Some(at) => after[at..].split_once('>').map_or("", |(_, tail)| tail),
                None => "",
            };
            continue;
        }
        if name == "img"
            && !closing
            && let Some(src) = attribute(tag, "src").filter(|src| !src.contains(':') && !src.starts_with("//"))
        {
            out.push(Event::Start(Tag::Image {
                link_type: LinkType::Inline,
                dest_url: CowStr::from(repo_file(repo, &repo_path(repo, &src))),
                title: CowStr::from(""),
                id: CowStr::from(""),
            }));
            if let Some(alt) = attribute(tag, "alt").filter(|alt| !alt.is_empty()) {
                out.push(Event::Text(CowStr::from(entities(&alt))));
            }
            out.push(Event::End(TagEnd::Image));
            broke = false;
        } else if BLOCK_TAGS.contains(&name.as_str()) && !broke {
            out.push(Event::HardBreak);
            broke = true;
        }
        rest = &rest[start + length + 1..];
    }
    if !rest.trim().is_empty() {
        out.push(Event::Text(CowStr::from(entities(rest))));
    }
    // A block ends without a break of its own.
    if !inline && out.len() > first && matches!(out.last(), Some(Event::HardBreak)) {
        out.pop();
    }
}

/// The languages of code blocks that may be run in a terminal.
pub fn runnable(lang: &str) -> bool {
    matches!(lang, "sh" | "bash" | "shell" | "zsh" | "console" | "terminal" | "shell-session")
}

/// The programs a line of commands commonly starts with, for a block whose language is not written (see `as_commands`).
const COMMANDS: &str = "apt apt-get brew bun cargo cat cd chmod chown cp curl docker dnf echo export find git go grep \
                        journalctl kill ln ls make mkdir mv nano nice node npm npx pacman pip pip3 pnpm podman polybius \
                        python python3 rm rmdir rsync rustup scp sed snap ssh sudo systemctl tail tailscale tar touch trunk \
                        uv vim wget which yarn";

/// The language a block written without one may be run in, if it reads as commands: every line a comment, a
/// command a console's `$ ` prompt comes before (`console`), or one that starts with a program commonly run from a
/// shell, a path to one (`./x`, `~/x`, `/x`) or a variable set for it (`NAME=value x`); and at least one command, a
/// few dozen lines at most. Otherwise none: code in some language, a program's output, a listing.
fn as_commands(code: &str) -> Option<&'static str> {
    let lines: Vec<&str> = code.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    if lines.len() > 40 {
        return None;
    }
    let (mut commands, mut prompted) = (0, false);
    for line in lines {
        let line = match line.strip_prefix("$ ") {
            Some(rest) => {
                prompted = true;
                rest.trim_start()
            }
            None if line.starts_with('#') => continue,
            None => line,
        };
        // (Variables set before the program are passed over.)
        let program = line
            .split_whitespace()
            .find(|word| {
                !word
                    .split_once('=')
                    .is_some_and(|(name, _)| !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
            })
            .unwrap_or_default();
        let path = ["./", "~/", "/"].iter().any(|p| program.starts_with(p)) && program.len() > 2;
        // (A line of code in some language ends as code does.)
        if !(COMMANDS.split_whitespace().any(|c| c == program) || path) || line.ends_with(';') || line.ends_with('{') {
            return None;
        }
        commands += 1;
    }
    (commands > 0).then_some(if prompted { "console" } else { "sh" })
}

/// A button of a code block's actions: what it does (`data-code`), its label (in the language shown) and its Solar icon.
fn code_action(action: &str, label: &str, glyph: &str, extra: &str) -> String {
    let label = escape(label);
    format!(
        "<button type=\"button\" class=\"code-action{extra}\" data-code=\"{action}\" aria-label=\"{label}\" title=\"{label}\">\
         <span class=\"icon\" style=\"--i:url(/icons/solar/linear/{glyph}.svg)\" aria-hidden=\"true\"></span></button>"
    )
}

/// A code block: highlighted when its language is known, escaped whole, with its actions. `info` is what follows the
/// opening fence (none for an indented block).
fn code_block(info: Option<&str>, code: &str) -> String {
    let lang = info.and_then(Lang::from_tag);
    let class = match (lang, info.and_then(|i| i.split(' ').next()).filter(|w| !w.is_empty())) {
        (Some(lang), _) => format!(" class=\"language-{}\"", lang.name()),
        (None, Some(word)) => format!(" class=\"language-{}\"", escape(word)),
        (None, None) => String::new(),
    };
    // The language as written, for Run (a console's prompts are left out).
    let tag = info
        .and_then(|i| i.split(|c: char| c.is_whitespace() || c == ',' || c == '{').next())
        .map(str::to_ascii_lowercase)
        .filter(|t| !t.is_empty());
    // (A block written without a language may still be commands, to be run as a shell's.)
    let tag = tag.or_else(|| info.is_none_or(|i| i.trim().is_empty()).then(|| as_commands(code)).flatten().map(str::to_owned));
    let mut actions = code_action("copy", crate::i18n::tr("Copy"), "copy", "");
    if tag.as_deref().is_some_and(runnable) {
        actions.push_str(&code_action("run", crate::i18n::tr("Run in a terminal"), "play", " code-run"));
    }
    let data = tag.map(|t| format!(" data-lang=\"{}\"", escape(&t))).unwrap_or_default();
    // A block of one line has its buttons the height of its line, so they sit centred on it (see `.one-line`).
    let one_line = if code.trim_end_matches('\n').contains('\n') { "" } else { " one-line" };
    // Its spans are the highlighter's own, and every character of the code in them is escaped.
    format!(
        "<div class=\"code-block{one_line}\"{data}><pre><code{class}>{}</code></pre><div class=\"code-actions\">{actions}</div></div>\n",
        highlight::to_html(code, lang)
    )
}

/// The commands a code block runs: its text, or for a console's (`console`, `shell-session`) the lines after a `$ ` or
/// `# ` prompt, without it (all of it if no line has one).
pub fn commands(lang: &str, code: &str) -> String {
    let code = code.trim_end_matches('\n');
    if !matches!(lang, "console" | "shell-session") {
        return code.to_owned();
    }
    let prompted: Vec<&str> =
        code.lines().filter_map(|line| line.strip_prefix("$ ").or_else(|| line.strip_prefix("# "))).collect();
    if prompted.is_empty() { code.to_owned() } else { prompted.join("\n") }
}

/// Gives the paragraph, heading or item being written (the last opened in `events`) a line's place (`rich.rs`).
fn place_block(events: &mut [Event<'static>], class: String) {
    if class.is_empty() {
        return;
    }
    let Some(start) = events.iter_mut().rev().find(|e| matches!(e, Event::Start(Tag::Paragraph | Tag::Heading { .. } | Tag::Item))) else {
        return;
    };
    *start = match std::mem::replace(start, Event::SoftBreak) {
        Event::Start(Tag::Heading { level, id, mut classes, attrs }) => {
            classes.push(CowStr::from(class));
            Event::Start(Tag::Heading { level, id, classes, attrs })
        }
        Event::Start(Tag::Item) => Event::Html(CowStr::from(format!(r#"<li class="{class}">"#))),
        _ => Event::Html(CowStr::from(format!(r#"<p class="{class}">"#))),
    };
}

/// Renders Markdown to HTML that is safe to put in the page.
pub fn render(source: &str, usernames: &[String], note: Option<&NoteContext>) -> String {
    let mut files = Files { list: None, placed: Vec::new(), from: None, voice_apart: false };
    render_in(source, usernames, note.map_or(Context::Message, Context::Note), &mut files)
}

/// Renders a message's text to HTML that is safe to put in the page, each of its `files` placed in it as a chip where
/// its mark is (in a paragraph: in code, a link's words or a picture's description, by its name). Also says which
/// files it placed: the others show after the text. A voice message placed shows as its pill, which plays (`from`: the
/// message's conversation and author); a message that is one voice message alone places none (its full player shows).
pub fn render_message(source: &str, usernames: &[String], files: &[Attachment], from: Option<(Id, Id)>) -> (String, Vec<Id>) {
    let voice_apart = only_voice(source, files);
    let mut files = Files { list: Some(files), placed: Vec::new(), from, voice_apart };
    let html = render_in(source, usernames, Context::Message, &mut files);
    (html, files.placed)
}

/// Whether a message's text is one voice message's mark alone (and space).
fn only_voice(source: &str, files: &[Attachment]) -> bool {
    let parts = marks::parts(source);
    let mut voices = 0;
    for part in parts {
        match part {
            marks::Part::Text(text) if text.trim().is_empty() => {}
            marks::Part::File(id) if files.iter().any(|a| a.id == id && a.kind == AttachmentKind::Voice) => voices += 1,
            _ => return false,
        }
    }
    voices == 1
}

/// How many empty lines come before each block at the top of `source` (its paragraphs, lists, quotes, code blocks,
/// rules…, in order), as written: between the last line of the block before it that holds something and its own first.
fn blank_lines_before_blocks(source: &str, options: Options) -> Vec<usize> {
    let line_of = |at: usize| source.as_bytes()[..at.min(source.len())].iter().filter(|b| **b == b'\n').count();
    let mut gaps = Vec::new();
    let mut depth = 0usize;
    let mut last_line: Option<usize> = None;
    let mut open: Option<usize> = None;
    for (event, range) in Parser::new_ext(source, options).into_offset_iter() {
        let top = depth == 0;
        match &event {
            Event::Start(_) => depth += 1,
            Event::End(_) => depth = depth.saturating_sub(1),
            _ => {}
        }
        if top && matches!(event, Event::Start(_) | Event::Rule) {
            let first = line_of(range.start);
            gaps.push(last_line.map_or(0, |last| first.saturating_sub(last + 1)));
            open = Some(range.start);
        }
        // (A block's end: its last line that holds something, its trailing empty lines left out.)
        if depth == 0 && matches!(event, Event::End(_) | Event::Rule) {
            let start = open.take().unwrap_or(range.start);
            let text = &source[start.min(source.len())..range.end.min(source.len())];
            let filled = start + text.trim_end().len();
            last_line = Some(line_of(filled.saturating_sub(1).max(start)));
        }
    }
    gaps
}

/// Renders a repository's Markdown document (its README, say) to HTML that is safe to put in the page.
pub fn render_repo(source: &str, repo: &RepoContext) -> String {
    let mut files = Files { list: None, placed: Vec::new(), from: None, voice_apart: false };
    render_in(source, &[], Context::Repo(repo), &mut files)
}

fn render_in(source: &str, usernames: &[String], context: Context, files: &mut Files) -> String {
    let note = match context {
        Context::Note(note) => Some(note),
        _ => None,
    };
    let repo = match context {
        Context::Repo(repo) => Some(repo),
        _ => None,
    };
    let mut options = Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS;
    if note.is_some() {
        options |= Options::ENABLE_WIKILINKS;
    }
    // A note's formatting beyond Markdown (`rich.rs`), read as it renders; none in a repository's document.
    let marked;
    let source = if repo.is_none() {
        marked = crate::rich::for_rendering(source);
        marked.as_str()
    } else {
        source
    };
    // The tags that close the spans open now.
    let mut closing: Vec<String> = Vec::new();
    let mut events: Vec<Event<'static>> = Vec::new();
    let mut in_code = 0usize;
    let mut in_link = 0usize;
    let mut in_image = 0usize;
    // In a repository's document, an HTML block's lines, gathered to be read as one.
    let mut html_block: Option<String> = None;
    // A code block: what follows its fence (none when indented) and its code, gathered to be rendered whole.
    let mut code: Option<(Option<String>, String)> = None;
    // How deep in quotes: the outermost one is wrapped with its Copy button.
    let mut quotes = 0usize;
    // A message shows as it was written (`as_typed`): a line break is one, and empty lines beyond the first are kept.
    let as_typed = files.list.is_some();
    let gaps = if as_typed { blank_lines_before_blocks(source, options) } else { Vec::new() };
    let (mut depth, mut block) = (0usize, 0usize);
    for event in TextMergeStream::new(Parser::new_ext(source, options)) {
        if depth == 0 && matches!(event, Event::Start(_) | Event::Rule) {
            if let Some(&blank) = gaps.get(block)
                && blank > 1
            {
                events.push(Event::Html(CowStr::from(format!(
                    "<div class=\"blank-lines\" style=\"--lines:{}\" aria-hidden=\"true\"></div>\n",
                    blank - 1
                ))));
            }
            block += 1;
        }
        match event {
            Event::Start(_) => depth += 1,
            Event::End(_) => depth = depth.saturating_sub(1),
            _ => {}
        }
        match event {
            Event::SoftBreak if as_typed && in_code == 0 => events.push(Event::HardBreak),
            Event::Start(Tag::HtmlBlock) if repo.is_some() => html_block = Some(String::new()),
            Event::End(TagEnd::HtmlBlock) if repo.is_some() => {
                let (Some(block), Some(repo)) = (html_block.take(), repo) else { continue };
                let mut inside = Vec::new();
                html_text(&block, repo, false, &mut inside);
                if !inside.is_empty() {
                    events.push(Event::Start(Tag::Paragraph));
                    events.extend(inside);
                    events.push(Event::End(TagEnd::Paragraph));
                }
            }
            Event::Html(raw) if html_block.is_some() => {
                if let Some(block) = html_block.as_mut() {
                    block.push_str(&raw);
                }
            }
            Event::Html(raw) | Event::InlineHtml(raw) => match repo {
                Some(repo) => html_text(&raw, repo, true, &mut events),
                None => events.push(Event::Text(CowStr::from(files.names(raw).into_string()))),
            },
            Event::Start(Tag::CodeBlock(kind)) => {
                in_code += 1;
                let info = match kind {
                    CodeBlockKind::Fenced(info) => Some(info.into_string()),
                    CodeBlockKind::Indented => None,
                };
                code = Some((info, String::new()));
            }
            Event::End(TagEnd::CodeBlock) => {
                in_code = in_code.saturating_sub(1);
                if let Some((info, text)) = code.take() {
                    events.push(Event::Html(CowStr::from(code_block(info.as_deref(), &text))));
                }
            }
            Event::Text(text) if code.is_some() => {
                let text = files.names(text);
                if let Some((_, gathered)) = code.as_mut() {
                    gathered.push_str(&text);
                }
            }
            Event::Text(text) if in_code == 0 => {
                for piece in crate::rich::pieces(&text) {
                    match piece {
                        crate::rich::Piece::Words(words) if in_link == 0 && in_image == 0 => files.text(words, usernames, &mut events),
                        crate::rich::Piece::Words(words) => mentions(&files.names(CowStr::from(words.to_owned())), usernames, &mut events),
                        crate::rich::Piece::Open(open, close) => {
                            events.push(Event::InlineHtml(CowStr::from(open)));
                            closing.push(close);
                        }
                        crate::rich::Piece::Close => {
                            if let Some(close) = closing.pop() {
                                events.push(Event::InlineHtml(CowStr::from(close)));
                            }
                        }
                        crate::rich::Piece::Place(class) => place_block(&mut events, class),
                    }
                }
            }
            // (A block ends with every span in it closed.)
            Event::End(end @ (TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::Item | TagEnd::TableCell)) => {
                while let Some(close) = closing.pop() {
                    events.push(Event::InlineHtml(CowStr::from(close)));
                }
                events.push(Event::End(end));
            }
            Event::Code(text) => events.push(Event::Code(CowStr::from(files.names(text).into_string()))),
            Event::End(TagEnd::Image) => {
                in_image = in_image.saturating_sub(1);
                events.push(Event::End(TagEnd::Image));
            }
            Event::End(TagEnd::Link) => {
                in_link = in_link.saturating_sub(1);
                events.push(Event::End(TagEnd::Link));
            }
            Event::Start(Tag::Link { link_type, dest_url, title, id }) => {
                let url = match (link_type, note) {
                    // Another channel's document (`[[#channel/path]]`): its address, which opens it in place.
                    (LinkType::WikiLink { .. }, Some(_)) if let Some((link, _)) = crate::doc_links::parse_wiki(&dest_url) => {
                        crate::doc_links::address(&link)
                    }
                    (LinkType::WikiLink { .. }, Some(note)) => {
                        let target = dest_url.split('|').next().unwrap_or_default().trim();
                        // `[[Note]]` means `Note.md`; a name with its own extension (`[[plan.excalidraw]]`) stays.
                        let has_extension = target.rsplit('/').next().is_some_and(|name| name.contains('.'));
                        let target = if has_extension { target.to_owned() } else { format!("{target}.md") };
                        format!("#note:{}", encode(&resolve(folder_of(note.path), &target)))
                    }
                    // An email address stays one (the page writes its mailto:).
                    (LinkType::Email, _) => dest_url.into_string(),
                    // In a repository, a relative link opens what it names there; an anchor in the page goes nowhere.
                    _ if repo.is_some() && dest_url.starts_with('#') => "#".to_owned(),
                    _ if let Some(repo) = repo
                        && !dest_url.contains(':') =>
                    {
                        let target = dest_url.split(['#', '?']).next().unwrap_or_default();
                        let folder_link = if target.ends_with('/') { "/" } else { "" };
                        format!("#code:{}{folder_link}", encode(&repo_path(repo, target)))
                    }
                    _ if safe_url(&dest_url) => dest_url.into_string(),
                    _ => "#".to_owned(),
                };
                // A wiki link becomes a plain link; any other keeps its type (an email autolink keeps its mailto:).
                in_link += 1;
                let link_type = if matches!(link_type, LinkType::WikiLink { .. }) { LinkType::Inline } else { link_type };
                events.push(Event::Start(Tag::Link {
                    link_type,
                    dest_url: CowStr::from(url),
                    title: CowStr::from(title.into_string()),
                    id: CowStr::from(id.into_string()),
                }));
            }
            Event::Start(Tag::Image { link_type, dest_url, title, id }) => {
                let url = match (note, repo) {
                    (Some(note), _) if !dest_url.contains(':') => crate::api::ws_path(&format!(
                        "/api/channels/{}/raw?path={}",
                        note.channel_id,
                        encode(&resolve(folder_of(note.path), &dest_url))
                    )),
                    (_, Some(repo)) if !dest_url.contains(':') => repo_file(repo, &repo_path(repo, &dest_url)),
                    _ if safe_url(&dest_url) => dest_url.into_string(),
                    _ => String::new(),
                };
                in_image += 1;
                events.push(Event::Start(Tag::Image {
                    link_type,
                    dest_url: CowStr::from(url),
                    title: CowStr::from(title.into_string()),
                    id: CowStr::from(id.into_string()),
                }));
            }
            Event::Start(Tag::BlockQuote(kind)) => {
                if quotes == 0 {
                    events.push(Event::Html(CowStr::from("<div class=\"quote-block\">")));
                }
                quotes += 1;
                events.push(Event::Start(Tag::BlockQuote(kind)));
            }
            Event::End(TagEnd::BlockQuote(kind)) => {
                events.push(Event::End(TagEnd::BlockQuote(kind)));
                quotes = quotes.saturating_sub(1);
                if quotes == 0 {
                    let copy = code_action("copy", crate::i18n::tr("Copy"), "copy", "");
                    events.push(Event::Html(CowStr::from(format!("<div class=\"code-actions\">{copy}</div></div>\n"))));
                }
            }
            other => events.push(other.into_static()),
        }
    }
    lead_miniatures(&mut events);
    let mut out = String::new();
    html::push_html(&mut out, events.into_iter());
    out
}

/// Marks each miniature (a picture's, a video's, a page's) that leads its line, nothing before it there but other such
/// miniatures: it stands at the line's start as a block of lines, the text after it beside it, line under line, then
/// under it once past its foot (styles.css, `a.file-chip.lead`), as in the message box (prompt.css, `pbx-lead`).
fn lead_miniatures(events: &mut [Event<'static>]) {
    const CHIP: &str = r#"<a class="file-chip" "#;
    let mut leads = false;
    for event in events.iter_mut() {
        match event {
            Event::Start(Tag::Paragraph | Tag::Item | Tag::TableCell | Tag::Heading { .. })
            | Event::End(TagEnd::Paragraph | TagEnd::Item | TagEnd::TableCell | TagEnd::Heading(_))
            | Event::HardBreak
            | Event::SoftBreak => leads = true,
            Event::Start(Tag::Emphasis | Tag::Strong | Tag::Strikethrough)
            | Event::End(TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough) => {}
            Event::Text(text) if text.trim().is_empty() => {}
            Event::InlineHtml(html)
                if leads && html.starts_with(CHIP) && (html.contains(" data-image=") || html.contains(" data-page=")) =>
            {
                *html = CowStr::from(html.replacen(CHIP, r#"<a class="file-chip lead" "#, 1));
            }
            _ => leads = false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_note_s_formatting_shows_as_its_tags_and_its_lines_places() {
        let html = render(
            "## {align=center} Plan\n\n**Bold** and [under]{u color=red} [*big*]{size=24}\n\n- [ ] {indent=1} [buy]{mark=yellow} milk\n\n`[x]{u}`",
            &[],
            None,
        );
        assert!(html.contains(r#"<h2 class="rich-align-center">Plan</h2>"#), "{html}");
        assert!(html.contains("<strong>Bold</strong>"), "{html}");
        assert!(html.contains(r#"<span class="rich rich-color-red"><u>under</u></span>"#), "{html}");
        assert!(html.contains(r#"<span class="rich " style="font-size:24px"><em>big</em></span>"#), "{html}");
        assert!(html.contains(r#"<li class="rich-indent-1">"#) && html.contains(r#"<span class="rich rich-mark-yellow">buy</span> milk"#), "{html}");
        assert!(html.contains("<code>[x]{u}</code>"), "{html}");
        // Braces that are no marks are text, and a span never runs past its line.
        let html = render("[a]{b c} and {x} [b]{u", &[], None);
        assert!(html.contains("[a]{b c} and {x} [b]{u"), "{html}");
    }

    #[test]
    fn files_placed_in_a_message_show_as_chips_where_they_sit() {
        use polybius_protocol::marks::mark;
        let file = |id: Id, name: &str, kind: AttachmentKind| Attachment {
            id,
            name: name.into(),
            mime: String::new(),
            size: 2048,
            kind,
            duration_ms: None,
            transcript: None,
        };
        let files = [
            file(1, "plan.png", AttachmentKind::Image),
            file(2, "notes.pdf", AttachmentKind::File),
            file(3, "voice.webm", AttachmentKind::Voice),
            file(4, "\"><b>x.txt", AttachmentKind::File),
        ];
        let (html, placed) = render_message(&format!("Look at {} and tell me.", mark(1)), &[], &files, None);
        assert_eq!(placed, vec![1]);
        assert!(html.starts_with(r#"<p>Look at <a class="file-chip" href="/api/files/1" target="_blank""#), "{html}");
        assert!(html.contains(r#"data-type="PNG""#) && html.ends_with("</a> and tell me.</p>\n"), "{html}");
        // In code, by its name and not placed; a voice message as its pill, which plays from its message; one of a
        // file it does not carry shows nothing; placed twice, a file shows once.
        let body = format!("`{}` {} {} {} {}", mark(2), mark(3), mark(9), mark(1), mark(1));
        let (html, placed) = render_message(&body, &[], &files, Some((7, 8)));
        assert_eq!(placed, vec![3, 1]);
        assert!(html.contains("<code>notes.pdf</code>"), "{html}");
        assert_eq!(html.matches(r#"class="file-chip""#).count(), 1);
        assert!(
            html.contains(
                r#"<span class="voice-chip" role="group" data-voice="3" data-ms="0" data-channel="7" data-author="8""#
            ),
            "{html}"
        );
        assert!(!html.contains('\u{FFFC}'));
        // A message that is one voice message alone places none: its full player shows.
        let (html, placed) = render_message(&format!(" {} ", mark(3)), &[], &files, None);
        assert!(placed.is_empty() && !html.contains("voice-chip"), "{html}");
        // A file to download says so, and its name is escaped.
        let (html, _) = render_message(&mark(4), &[], &files, None);
        assert!(html.contains(r#"download="&quot;&gt;&lt;b&gt;x.txt""#) && !html.contains("<b>"), "{html}");
        assert!(html.contains(r#"href="/api/files/4?download=1""#), "{html}");
        // Outside a message, the text is left as it is.
        assert!(render(&format!("a{}", mark(1)), &[], None).contains('\u{FFFC}'));
    }

    #[test]
    fn a_channel_s_documents_named_in_a_message_show_as_chips() {
        crate::doc_links::set_origin("https://chat.example.com");
        let (html, _) = render_message(
            "See [[#garden/Base.md]] and [[#hq/Log.md#Today|the log]], `[[#hq/Log.md]]`, [[Plain]] and [[#hq/../x.md]].",
            &[],
            &[],
            None,
        );
        assert_eq!(html.matches(r#"<a class="doc-chip""#).count(), 2, "{html}");
        assert!(html.contains(r#"href="/?c=garden&amp;file=Base.md""#), "{html}");
        assert!(html.contains(r#"href="/?c=hq&amp;file=Log.md#Today""#) && html.contains(">the log</span>"), "{html}");
        // In code, and what names no channel's document, stay as written.
        assert!(html.contains("<code>[[#hq/Log.md]]</code>") && html.contains("[[Plain]] and [[#hq/../x.md]]."), "{html}");
        // A document's address written out shows as its chip; any other address as its web chip.
        let (html, _) = render_message(
            "Open https://chat.example.com/?w=team&c=hq&file=Plans%2FNext.md, or https://example.com/?c=hq&file=x.md.",
            &[],
            &[],
            None,
        );
        assert!(html.contains(r#"<a class="doc-chip" href="/?w=team&amp;c=hq&amp;file=Plans/Next.md""#), "{html}");
        assert!(html.contains(r#"<a class="doc-chip" href="https://example.com/?c=hq&amp;file=x.md" "#), "{html}");
        assert!(html.contains(">example.com/?c=hq&amp;file=x.md</span>"), "{html}");
        // Outside a message, no chips; in a note, `[[#channel/path]]` is a link to it.
        assert!(!render("[[#garden/Base.md]]", &[], None).contains("doc-chip"));
        let note = NoteContext { channel_id: 1, path: "docs/Plan.md" };
        let html = render("Read [[#hq/Log.md#Today]] and [[Other]].", &[], Some(&note));
        assert!(html.contains(r##"<a href="/?c=hq&amp;file=Log.md#Today">"##), "{html}");
        assert!(html.contains(r##"href="#note:docs/Other.md""##), "{html}");
    }

    #[test]
    fn a_message_shows_its_lines_as_written() {
        let message = |text: &str| render_message(text, &[], &[], None).0;
        assert_eq!(message("one\ntwo"), "<p>one<br />\ntwo</p>\n");
        assert_eq!(message("one\n\ntwo"), "<p>one</p>\n<p>two</p>\n");
        let html = message("  one\n\n\n\ntwo\n\n\n- a\n- b\n\n\n```\nx\n\n\ny\n```\n\n");
        assert!(html.starts_with("<p>one</p>\n<div class=\"blank-lines\" style=\"--lines:2\""), "{html}");
        assert_eq!(html.matches("blank-lines").count(), 3, "{html}");
        assert!(html.contains("<code>x\n\n\ny\n</code>"), "{html}");
        // A document is Markdown as it is: one paragraph, empty lines collapsed.
        assert_eq!(render("one\ntwo\n\n\n\nthree", &[], None), "<p>one\ntwo</p>\n<p>three</p>\n");
    }

    #[test]
    fn a_quote_has_its_copy_button_once() {
        let html = render("> one\n> > two\n\nafter", &[], None);
        assert!(html.starts_with("<div class=\"quote-block\">\n<blockquote>\n<p>one</p>"), "{html}");
        assert_eq!(html.matches("quote-block").count(), 1, "{html}");
        assert_eq!(html.matches("data-code=\"copy\"").count(), 1, "{html}");
        assert!(html.contains("</blockquote>\n<div class=\"code-actions\">") && html.ends_with("<p>after</p>\n"), "{html}");
    }

    #[test]
    fn raw_html_is_text() {
        let html = render("<script>alert(1)</script> hi", &[], None);
        assert!(!html.contains("<script>"));
        assert!(html.contains("&lt;script&gt;"));
    }

    /// What every code block ends with: its Copy button.
    const COPY: &str = "<div class=\"code-actions\"><button type=\"button\" class=\"code-action\" data-code=\"copy\" \
                        aria-label=\"Copy\" title=\"Copy\"><span class=\"icon\" \
                        style=\"--i:url(/icons/solar/linear/copy.svg)\" aria-hidden=\"true\"></span></button>";

    #[test]
    fn code_blocks_are_highlighted_and_escaped() {
        let html = render("```rust\nlet s = \"</code><script>alert(1)</script>\";\n```", &[], None);
        assert!(html.starts_with(
            r#"<div class="code-block one-line" data-lang="rust"><pre><code class="language-rust"><span class="hl-keyword">let</span>"#
        ));
        assert!(html.contains("&lt;/code&gt;&lt;script&gt;") && !html.contains("<script>"));
        assert!(html.ends_with(&format!("</code></pre>{COPY}</div></div>\n")));
        // An unknown language, or none, stays plain; each has its Copy button, and none can be run.
        assert_eq!(
            render("```Nothing\" x\n<b>\n```", &[], None),
            format!(
                "<div class=\"code-block one-line\" data-lang=\"nothing&quot;\"><pre><code class=\"language-Nothing&quot;\">&lt;b&gt;\n\
                 </code></pre>{COPY}</div></div>\n"
            )
        );
        assert_eq!(
            render("    let x;\n", &[], None),
            format!("<div class=\"code-block one-line\"><pre><code>let x;\n</code></pre>{COPY}</div></div>\n")
        );
        // A block of several lines keeps its buttons in its corner.
        assert!(render("```\nx\ny\n```", &[], None).starts_with("<div class=\"code-block\"><pre>"));
    }

    #[test]
    fn shell_blocks_can_be_run() {
        for lang in ["sh", "bash", "shell", "zsh", "console", "terminal", "shell-session", "Bash"] {
            let html = render(&format!("```{lang}\nls\n```"), &[], None);
            // Run alone: it offers the terminals itself (no chevron beside it).
            assert!(html.contains(r#"data-code="run""#) && !html.contains("data-code=\"choose\""), "{lang}");
            assert!(html.contains(&format!(r#"data-lang="{}""#, lang.to_ascii_lowercase())));
        }
        for source in [
            "```rust\nfn x() {}\n```",
            "```powershell\nls\n```",
            "```\nlet x = 1;\n```",
            "```\nfile.txt\nnotes/\n```",
            "```\ncd {\n```",
            "```\n# only a comment\n```",
            "```\nsudo apt update\nHit:1 http://archive.example.com\n```",
        ] {
            assert!(!render(source, &[], None).contains("data-code=\"run\""), "{source}");
        }
        // A block written without a language runs if it reads as commands: as a shell's, or a console's with prompts.
        for (source, lang) in [
            ("```\nls\n```", "sh"),
            ("    ls\n", "sh"),
            ("```\n# update\nsudo ~/.polybius/bin/polybius link\nrm ~/.local/bin/polybius\n```", "sh"),
            ("```\nRUST_LOG=debug ./target/release/x --port 3\n```", "sh"),
            ("```\n$ cd /srv\n$ ls\n```", "console"),
        ] {
            let html = render(source, &[], None);
            assert!(html.contains(r#"data-code="run""#) && html.contains(&format!(r#"data-lang="{lang}""#)), "{source}");
        }
        // A console's commands are the lines after its prompts; any other block's, all of it.
        assert_eq!(commands("console", "$ cd /srv\nfile.txt\n# systemctl restart x\n$\n"), "cd /srv\nsystemctl restart x");
        assert_eq!(commands("shell-session", "ls -la\n"), "ls -la");
        assert_eq!(
            commands("bash", "sudo apt update\n# a comment\nsudo apt upgrade\n"),
            "sudo apt update\n# a comment\nsudo apt upgrade"
        );
    }

    #[test]
    fn unsafe_links_are_dropped() {
        let html = render("[x](javascript:alert(1))", &[], None);
        assert!(!html.contains("javascript:"));
    }

    #[test]
    fn bare_addresses_are_links() {
        let html = render("see https://github.com/KosekaLabs/polybius/pull/12, and (https://example.com).", &[], None);
        assert!(html.contains(r#"<a href="https://github.com/KosekaLabs/polybius/pull/12">"#));
        assert!(html.contains(r#"<a href="https://example.com">https://example.com</a>)."#));
        // Not inside code, nor inside a link that already has its text.
        let code = render("`https://example.com`", &[], None);
        assert!(!code.contains("<a "));
        let link = render("[the site](https://example.com)", &[], None);
        assert_eq!(link.matches("<a ").count(), 1);
        // Underscores and tildes do not cut an address short.
        let wiki =
            render("https://en.wikipedia.org/wiki/Rust_(programming_language) and https://example.com/~user/a_b", &[], None);
        assert!(wiki.contains(r#"href="https://en.wikipedia.org/wiki/Rust_(programming_language)""#));
        assert!(wiki.contains(r#"href="https://example.com/~user/a_b""#));
    }

    #[test]
    fn email_autolinks_keep_mailto() {
        let html = render("write to <team@example.com>", &[], None);
        assert!(html.contains(r#"href="mailto:team@example.com""#));
    }

    #[test]
    fn mentions_are_marked() {
        let html = render("hi @ada and @nobody, mail a@ada.com", &["ada".into()], None);
        assert!(html.contains(r#"<span class="mention">@ada</span> and @nobody"#));
        assert!(html.contains("a@ada.com"));
    }

    #[test]
    fn a_readme_keeps_the_text_and_the_images_of_its_html() {
        let repo = RepoContext { channel_id: 5, rev: "dev", folder: "docs" };
        let html = render_repo(
            "<div align=\"center\"><img src=\"../img/logo.svg\" alt=\"Logo\"> <script>alert(1)</script></div>\n\n\
             <a href=\"https://x\"><img src=\"https://img.shields.io/x\" alt=\"badge\"></a>\n\n\
             See [the guide](guide.md#start), [the code](../src/), [a site](https://example.com) and [here](#usage).\n",
            &repo,
        );
        assert!(!html.contains("<script>") && !html.contains("<div") && !html.contains("alert"));
        assert!(html.contains(r#"src="/api/channels/5/repository/blob?rev=dev&amp;path=img/logo.svg""#));
        assert!(!html.contains("shields.io"));
        assert!(html.contains(r##"href="#code:docs/guide.md""##));
        assert!(html.contains(r##"href="#code:src/""##));
        assert!(html.contains(r#"href="https://example.com""#));
        assert!(html.contains(r##"href="#">here"##));
    }

    #[test]
    fn a_readme_reads_html_blocks_whole() {
        let repo = RepoContext { channel_id: 5, rev: "dev", folder: "" };
        let html = render_repo(
            "<!--\n  hidden notes\n-->\n<h1 align=\"center\">\n  Title\n</h1>\n<p>Intro</p>\n<img\n  src=\"docs/shot%201.png?raw=true\"\n  alt=\"Shot\" />\n<style>\nbody { color: red }\n</style>\n\n\
             Mail <security@example.com>, read [the guide](docs/User%20Guide.md), see ![x](img/a.png#gh-dark-mode-only).\n",
            &repo,
        );
        assert!(!html.contains("hidden notes") && !html.contains("&lt;!--") && !html.contains("color: red"));
        assert!(html.contains("Title") && html.contains("<br />") && html.contains("Intro"));
        assert!(html.contains(r#"src="/api/channels/5/repository/blob?rev=dev&amp;path=docs/shot%201.png""#));
        assert!(html.contains(r#"href="mailto:security@example.com""#));
        assert!(html.contains(r##"href="#code:docs/User%20Guide.md""##));
        assert!(html.contains(r#"path=img/a.png""#));
    }

    #[test]
    fn wiki_links_resolve_in_the_folder() {
        let note = NoteContext { channel_id: 1, path: "docs/Plan.md" };
        let html = render("see [[Ideas]], [[../Base|the base]] and [[Board.excalidraw]]", &[], Some(&note));
        assert!(html.contains("#note:docs/Ideas.md"));
        assert!(html.contains("#note:Base.md"));
        assert!(html.contains("#note:docs/Board.excalidraw"));
    }
}
