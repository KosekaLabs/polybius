//! `WebFetch`: a page read straight from the agent's container (decided 2026-11-25), as a plain `GET` with a size
//! limit, its HTML turned into text (its headings, paragraphs, lists and links kept; its scripts and styles left out).

use std::time::Duration;

use serde_json::{Value, json};

use super::{Outcome, text_arg};

/// The most of a page read, and the most of its text given at once (`start` reads on).
const MOST_BYTES: usize = 5 * 1024 * 1024;
const MOST_CHARS: usize = 100_000;

/// The tags whose content is left out of the text.
const DROPPED: [&str; 7] = ["script", "style", "noscript", "svg", "head", "template", "iframe"];
/// The tags that begin a line of their own.
const BLOCKS: [&str; 24] = [
    "p",
    "div",
    "br",
    "li",
    "tr",
    "section",
    "article",
    "header",
    "footer",
    "nav",
    "main",
    "aside",
    "pre",
    "blockquote",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "table",
    "ul",
    "ol",
    "hr",
];

/// `WebFetch`: the page at `url` (http or https), as text, from `start` (a character, 0 by default).
pub async fn fetch(client: &reqwest::Client, input: &Value) -> Outcome {
    let url = match text_arg(input, "url") {
        Ok(url) => url,
        Err(e) => return Outcome::error(e),
    };
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Outcome::error("Only an http:// or https:// address can be fetched.");
    }
    let start = input["start"].as_u64().map_or(0, |s| usize::try_from(s).unwrap_or(0));
    let asked = client
        .get(&url)
        .header("user-agent", concat!("Polybius/", env!("CARGO_PKG_VERSION"), " (agent web fetch)"))
        .header("accept", "text/html,text/plain,application/json,*/*;q=0.5")
        .timeout(Duration::from_secs(60))
        .send()
        .await;
    let mut response = match asked {
        Ok(response) => response,
        Err(e) => return Outcome::error(format!("{url} could not be fetched: {}.", e.without_url())),
    };
    let status = response.status();
    let kind = response.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or_default().to_lowercase();
    let landed = response.url().to_string();
    let mut body: Vec<u8> = Vec::new();
    let mut cut_short = false;
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                body.extend_from_slice(&chunk);
                if body.len() > MOST_BYTES {
                    body.truncate(MOST_BYTES);
                    cut_short = true;
                    break;
                }
            }
            Ok(None) => break,
            Err(e) => return Outcome::error(format!("{url} could not be read whole: {}.", e.without_url())),
        }
    }
    let textual = kind.is_empty() || kind.starts_with("text/") || kind.contains("json") || kind.contains("xml");
    if !textual || body.iter().take(8000).any(|b| *b == 0) {
        return Outcome::error(format!("{url} is not a page of text ({kind}): download it with curl in Bash."));
    }
    let raw = String::from_utf8_lossy(&body);
    let html = kind.contains("html") || (kind.is_empty() && raw.trim_start().starts_with('<'));
    let text = if html { html_to_text(&raw) } else { raw.into_owned() };
    let total = text.chars().count();
    let shown: String = text.chars().skip(start).take(MOST_CHARS).collect();
    let mut out = format!("{landed} ({status})\n\n{shown}");
    if start + MOST_CHARS < total {
        out.push_str(&format!(
            "\n\n(Characters {start} to {} of {total}: read on with `start` {}.)",
            start + MOST_CHARS,
            start + MOST_CHARS
        ));
    }
    if cut_short {
        out.push_str("\n\n(The page was larger than is read: only its first 5 MB.)");
    }
    Outcome { text: out, is_error: !status.is_success(), images: Vec::new() }
}

/// HTML as text: the content of `DROPPED` left out, `BLOCKS` on lines of their own (headings marked with `#`, list
/// items with `-`), links as `[text](address)`, entities decoded, spaces collapsed (but in `pre`).
pub fn html_to_text(html: &str) -> String {
    let mut out = String::new();
    let mut rest = html;
    let mut dropping: Option<String> = None;
    let mut pre = 0usize;
    let mut link: Option<String> = None;
    while !rest.is_empty() {
        let Some(open) = rest.find('<') else {
            if dropping.is_none() {
                push_text(&mut out, rest, pre > 0);
            }
            break;
        };
        if dropping.is_none() {
            push_text(&mut out, &rest[..open], pre > 0);
        }
        rest = &rest[open..];
        if rest.starts_with("<!--") {
            rest = rest.find("-->").map_or("", |end| &rest[end + 3..]);
            continue;
        }
        let Some(close) = rest.find('>') else { break };
        let tag = &rest[1..close];
        rest = &rest[close + 1..];
        let closing = tag.starts_with('/');
        let name: String = tag
            .trim_start_matches('/')
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase();
        if let Some(dropped) = &dropping {
            if closing && *dropped == name {
                dropping = None;
            }
            continue;
        }
        if DROPPED.contains(&name.as_str()) && !closing && !tag.ends_with('/') {
            dropping = Some(name);
            continue;
        }
        if name == "pre" {
            pre = if closing { pre.saturating_sub(1) } else { pre + 1 };
        }
        if BLOCKS.contains(&name.as_str()) {
            new_line(&mut out, !matches!(name.as_str(), "li" | "br" | "tr" | "div"));
            if !closing {
                if let Some(level) = name.strip_prefix('h').and_then(|l| l.parse::<usize>().ok()) {
                    out.push_str(&"#".repeat(level));
                    out.push(' ');
                } else if name == "li" {
                    out.push_str("- ");
                }
            }
        }
        if name == "a" {
            if closing {
                if let Some(href) = link.take() {
                    out.push_str(&format!("]({href})"));
                }
            } else if let Some(href) = attribute(tag, "href").filter(|h| !h.starts_with('#') && !h.starts_with("javascript:")) {
                out.push('[');
                link = Some(href);
            }
        }
    }
    let lines: Vec<&str> = out.lines().map(str::trim_end).collect();
    let mut tidy = String::new();
    let mut blank = 0;
    for line in lines {
        if line.trim().is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        tidy.push_str(line);
        tidy.push('\n');
    }
    tidy.trim().to_owned()
}

/// Adds a text between tags: its entities decoded, its spaces collapsed (unless it is preformatted).
fn push_text(out: &mut String, text: &str, pre: bool) {
    let decoded = decode(text);
    if pre {
        out.push_str(&decoded);
        return;
    }
    for word in decoded.split_whitespace() {
        let joins = out.ends_with(|c: char| c.is_whitespace() || c == '[' || c == '(') || out.is_empty();
        if !joins {
            out.push(' ');
        }
        out.push_str(word);
    }
    if decoded.ends_with(char::is_whitespace) && !out.ends_with(char::is_whitespace) && !decoded.trim().is_empty() {
        out.push(' ');
    }
}

/// Ends the line under way: with a blank line after it (`blank`: a paragraph's end), or not (a list's item, a break).
fn new_line(out: &mut String, blank: bool) {
    let trimmed = out.trim_end_matches(' ').len();
    out.truncate(trimmed);
    if out.is_empty() {
        return;
    }
    if !out.ends_with('\n') {
        out.push('\n');
    }
    if blank && !out.ends_with("\n\n") {
        out.push('\n');
    }
}

/// An attribute's value in a tag's text, if it has it.
fn attribute(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let at = lower.find(&format!("{name}="))? + name.len() + 1;
    let rest = &tag[at..];
    let value = match rest.chars().next()? {
        quote @ ('"' | '\'') => rest[1..].split(quote).next()?,
        _ => rest.split(|c: char| c.is_whitespace() || c == '>').next()?,
    };
    Some(decode(value))
}

/// Decodes HTML's entities (the common named ones, and numbers).
fn decode(text: &str) -> String {
    if !text.contains('&') {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let end = rest.find(';').filter(|e| *e <= 10);
        let Some(end) = end else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let entity = &rest[1..end];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" | "#39" => Some('\''),
            "nbsp" => Some(' '),
            "mdash" => Some('—'),
            "ndash" => Some('–'),
            "hellip" => Some('…'),
            "rsquo" => Some('’'),
            "lsquo" => Some('‘'),
            "ldquo" => Some('“'),
            "rdquo" => Some('”'),
            "copy" => Some('©'),
            _ => entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"))
                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                .or_else(|| entity.strip_prefix('#').and_then(|n| n.parse::<u32>().ok()))
                .and_then(char::from_u32),
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The tool's description and input.
pub fn specs() -> Vec<(&'static str, &'static str, Value)> {
    vec![(
        "WebFetch",
        "Reads a page on the web (http or https) as text: its HTML turned into text, with its links as [text](address); \
         up to 100 000 characters at once (`start` reads on). For a file to keep, download it with curl in Bash.",
        json!({
            "type": "object",
            "properties": {
                "url": { "type": "string" },
                "start": { "type": "integer", "description": "The first character to give, for a long page." },
            },
            "required": ["url"],
        }),
    )]
}

#[cfg(test)]
mod tests {
    use axum::{Router, routing::get};

    use super::*;

    #[test]
    fn html_reads_as_text() {
        let html = "<html><head><title>T</title><style>p{}</style></head><body><h1>Hello &amp; welcome</h1>\
                    <p>A <a href=\"https://example.org/x\">link</a> here.</p><script>alert(1)</script>\
                    <ul><li>one</li><li>two&#33;</li></ul><pre>a  b\n c</pre><!-- no --></body></html>";
        assert_eq!(
            html_to_text(html),
            "# Hello & welcome\n\nA [link](https://example.org/x) here.\n\n- one\n- two!\n\na  b\n c"
        );
        assert_eq!(decode("&lt;x&gt; &#x41; &unknown; & done"), "<x> A &unknown; & done");
    }

    #[tokio::test]
    async fn a_page_is_fetched_as_text() {
        let app = Router::new()
            .route("/page", get(|| async { ([("content-type", "text/html")], "<p>Hi <b>there</b></p>") }))
            .route("/bin", get(|| async { ([("content-type", "application/octet-stream")], vec![0u8, 1, 2]) }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        let client = reqwest::Client::new();
        let page = fetch(&client, &json!({ "url": format!("http://{at}/page") })).await;
        assert!(!page.is_error && page.text.ends_with("Hi there"), "{}", page.text);
        assert!(fetch(&client, &json!({ "url": format!("http://{at}/bin") })).await.is_error);
        assert!(fetch(&client, &json!({ "url": "file:///etc/passwd" })).await.is_error);
        let missing = fetch(&client, &json!({ "url": format!("http://{at}/none") })).await;
        assert!(missing.is_error && missing.text.contains("404"), "{}", missing.text);
    }
}
