//! A note's title is its name: the `#` heading at the top of a Markdown note (under its front matter, if it has any)
//! says the same as its file's name without `.md`. Renaming the note rewrites its title (the server, as it moves it);
//! changing the title renames the note once the person is done editing it (the client). Both sides read and write the
//! title here.

/// The front matter at a note's top (`---` … `---`), as many bytes as it takes with its closing line's end; 0 when it
/// has none.
fn front_matter(text: &str) -> usize {
    let Some(rest) = text.strip_prefix("---\n").or_else(|| text.strip_prefix("---\r\n")) else { return 0 };
    let start = text.len() - rest.len();
    let mut at = start;
    for line in rest.split_inclusive('\n') {
        at += line.len();
        if line.trim_end() == "---" {
            return at;
        }
    }
    0
}

/// Where the title's line is (its start and its end, without its line's end), when the note's first line that says
/// something, under its front matter, is a `#` heading.
fn title_line(text: &str) -> Option<(usize, usize)> {
    let mut at = front_matter(text);
    for line in text[at..].split_inclusive('\n') {
        let bare = line.trim_end_matches(['\n', '\r']);
        if bare.trim().is_empty() {
            at += line.len();
            continue;
        }
        return bare.starts_with("# ").then_some((at, at + bare.len()));
    }
    None
}

/// The note's title: its top `#` heading's text (closing `#`s and spaces left out), none when it has none.
pub fn title(text: &str) -> Option<&str> {
    let (start, end) = title_line(text)?;
    let words = text[start + 2..end].trim().trim_end_matches('#').trim_end();
    (!words.is_empty()).then_some(words)
}

/// The note with `name` as its title: its top `#` heading rewritten, or one put first (under its front matter) when it
/// has none.
pub fn with_title(text: &str, name: &str) -> String {
    match title_line(text) {
        Some((start, end)) => format!("{}# {name}{}", &text[..start], &text[end..]),
        None => {
            let at = front_matter(text);
            let rest = text[at..].trim_start_matches(['\n', '\r']);
            if rest.is_empty() { format!("{}# {name}\n", &text[..at]) } else { format!("{}# {name}\n\n{rest}", &text[..at]) }
        }
    }
}

/// Whether a title can name a note's file: not empty, no `/`, not hidden (a first `.`), no control character, at most
/// 200 bytes.
pub fn names_a_file(title: &str) -> bool {
    !title.is_empty()
        && title.len() <= 200
        && !title.starts_with('.')
        && !title.contains('/')
        && !title.chars().any(char::is_control)
        && title.trim() == title
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_title_is_the_first_heading_under_the_front_matter() {
        assert_eq!(title("# Base\n\nText"), Some("Base"));
        assert_eq!(title("\n\n# Base #\n"), Some("Base"));
        assert_eq!(title("---\ntags: [a]\n---\n\n# Vision\nText"), Some("Vision"));
        assert_eq!(title("Text\n# Late"), None);
        assert_eq!(title("## Section"), None);
        assert_eq!(title("#\n"), None);
        assert_eq!(title(""), None);
    }

    #[test]
    fn a_title_is_rewritten_or_put_first() {
        assert_eq!(with_title("# Old\n\nText\n", "New"), "# New\n\nText\n");
        assert_eq!(with_title("---\na: 1\n---\n# Old\nText", "New"), "---\na: 1\n---\n# New\nText");
        assert_eq!(with_title("Text\n", "New"), "# New\n\nText\n");
        assert_eq!(with_title("---\na: 1\n---\n\nText", "New"), "---\na: 1\n---\n# New\n\nText");
        assert_eq!(with_title("", "New"), "# New\n");
        assert_eq!(with_title("# Old\r\nText", "New"), "# New\r\nText");
    }

    #[test]
    fn only_some_titles_name_a_file() {
        assert!(names_a_file("Phased Versioning"));
        assert!(!names_a_file("a/b"));
        assert!(!names_a_file(".hidden"));
        assert!(!names_a_file(""));
    }
}
