//! What a published copy leaves out and rewrites: the patterns (written as a `.gitignore`'s, see
//! `polybius_protocol::mirror`), and the address rewrites, with whom each address belongs to.

use std::collections::HashMap;

use polybius_protocol::mirror::{AddressRewrite, GITHUB};

/// The most patterns, rewrites or words a mirror keeps, each.
pub const MAX_ENTRIES: usize = 200;
/// The longest pattern, address or word.
const MAX_LENGTH: usize = 254;

// ---------------------------------------------------------------------------------------------------------------------
// Matching.

/// Whether `text` matches the one-step pattern `pattern`: `*` any run of characters, `?` one, `[…]` one of a set
/// (`[!…]` or `[^…]` one outside it, `a-z` a range in it). `*` and `?` never match `/` when `slash` is false.
pub fn glob(pattern: &str, text: &str, slash: bool) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0, 0);
    // Where the last `*` was, and where in the text it was tried up to.
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        let c = text[t];
        let step = match pattern.get(p) {
            Some('*') => {
                star = Some((p, t));
                p += 1;
                continue;
            }
            Some('?') if slash || c != '/' => Some(p + 1),
            Some('[') => match class(&pattern, p, c) {
                Some((true, end)) if slash || c != '/' => Some(end),
                _ => None,
            },
            Some(&literal) if literal == c => Some(p + 1),
            _ => None,
        };
        match step {
            Some(next) => {
                p = next;
                t += 1;
            }
            None => match star {
                // The last `*` takes one character more, unless it would take a `/` it may not.
                Some((at, from)) if slash || text[from] != '/' => {
                    star = Some((at, from + 1));
                    p = at + 1;
                    t = from + 1;
                }
                _ => return false,
            },
        }
    }
    pattern[p..].iter().all(|c| *c == '*')
}

/// A set `[…]` starting at `at` in `pattern`: whether `c` is in it, and where the pattern goes on after it. None if the
/// set has no end (then `[` is taken as itself, which the caller reads as no match unless the text has it).
fn class(pattern: &[char], at: usize, c: char) -> Option<(bool, usize)> {
    let mut i = at + 1;
    let negated = matches!(pattern.get(i), Some('!' | '^'));
    if negated {
        i += 1;
    }
    let mut found = false;
    let mut first = true;
    while let Some(&p) = pattern.get(i) {
        if p == ']' && !first {
            return Some((found != negated, i + 1));
        }
        first = false;
        if pattern.get(i + 1) == Some(&'-') && pattern.get(i + 2).is_some_and(|e| *e != ']') {
            let end = pattern[i + 2];
            found |= p <= c && c <= end;
            i += 3;
        } else {
            found |= p == c;
            i += 1;
        }
    }
    None
}

/// Whether a step of a pattern opens a set `[…]` it never closes.
fn unclosed_set(step: &str) -> bool {
    let chars: Vec<char> = step.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '[' {
            match class(&chars, i, ' ') {
                Some((_, end)) => i = end,
                None => return true,
            }
        } else {
            i += 1;
        }
    }
    false
}

/// Whether the steps of a pattern match the steps of a path, `**` taking any number of them.
fn steps_match(pattern: &[String], path: &[&str]) -> bool {
    match pattern.split_first() {
        None => path.is_empty(),
        Some((first, rest)) if first == "**" => (0..=path.len()).any(|skip| steps_match(rest, &path[skip..])),
        Some((first, rest)) => {
            path.split_first().is_some_and(|(step, more)| glob(first, step, false) && steps_match(rest, more))
        }
    }
}

/// One pattern, as a `.gitignore` writes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pattern {
    steps: Vec<String>,
    /// Matched from the top (it held a `/` before its end), else against a name at any depth.
    anchored: bool,
    /// Matches folders only (it ended in `/`).
    folders: bool,
}

impl Pattern {
    /// Reads a pattern; none for a blank line or a comment.
    pub fn parse(raw: &str) -> Result<Option<Pattern>, String> {
        let raw = raw.trim();
        if raw.is_empty() || raw.starts_with('#') {
            return Ok(None);
        }
        if raw.chars().count() > MAX_LENGTH || raw.chars().any(char::is_control) {
            return Err(format!("{raw} is not a pattern Polybius reads (too long, or with control characters)."));
        }
        if raw.starts_with('!') {
            return Err(format!("{raw}: a pattern cannot take back what another left out."));
        }
        let folders = raw.ends_with('/');
        let body = raw.trim_end_matches('/');
        let anchored = body.contains('/');
        let body = body.trim_start_matches('/');
        if body.is_empty() {
            return Err(format!("{raw} names no file or folder."));
        }
        let steps: Vec<String> = body.split('/').map(str::to_owned).collect();
        if steps.iter().any(|s| s.is_empty() || s == "." || s == "..") {
            return Err(format!("{raw}: a pattern's steps are names (no empty step, no . or ..)."));
        }
        if steps.iter().any(|s| unclosed_set(s)) {
            return Err(format!("{raw}: a [ opens a set that never closes."));
        }
        Ok(Some(Pattern { steps, anchored, folders }))
    }

    /// Whether it matches the file or folder at `path` (its steps joined by `/`, from the top).
    pub fn matches(&self, path: &str, folder: bool) -> bool {
        if self.folders && !folder {
            return false;
        }
        if self.anchored {
            let steps: Vec<&str> = path.split('/').collect();
            steps_match(&self.steps, &steps)
        } else {
            let name = path.rsplit('/').next().unwrap_or(path);
            self.steps.len() == 1 && glob(&self.steps[0], name, false)
        }
    }
}

/// Patterns, any of which may match.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Patterns(Vec<Pattern>);

impl Patterns {
    /// Reads patterns given in the settings, refusing the first that cannot be read.
    pub fn parse(given: &[String]) -> Result<Self, String> {
        let mut patterns = Vec::new();
        for raw in given {
            if let Some(pattern) = Pattern::parse(raw)? {
                patterns.push(pattern);
            }
        }
        Ok(Patterns(patterns))
    }

    /// Reads a branch's `.internal`, one pattern a line: a line that cannot be read is left aside (the file is the
    /// project's, not a setting checked as it is saved).
    pub fn from_file(text: &str) -> Self {
        Patterns(text.lines().filter_map(|line| Pattern::parse(line).ok().flatten()).collect())
    }

    /// These patterns and those of `more`.
    pub fn with(&self, more: &Patterns) -> Self {
        Patterns(self.0.iter().chain(&more.0).cloned().collect())
    }

    /// Whether one of them matches the file or folder at `path` itself.
    pub fn entry(&self, path: &str, folder: bool) -> bool {
        self.0.iter().any(|p| p.matches(path, folder))
    }

    /// Whether the file at `path` is matched, itself or through a folder it is in.
    pub fn file(&self, path: &str) -> bool {
        let mut at = 0;
        while let Some(slash) = path[at..].find('/') {
            if self.entry(&path[..at + slash], true) {
                return true;
            }
            at += slash + 1;
        }
        self.entry(path, false)
    }
}

/// Whether the branch `name` is one of those chosen (by name or pattern, matched as a path from the top).
pub fn branch_chosen(patterns: &[String], name: &str) -> bool {
    patterns.iter().any(|raw| {
        let raw = raw.trim().trim_start_matches('/');
        Pattern::parse(&format!("/{raw}")).ok().flatten().is_some_and(|p| p.matches(name, false))
    })
}

// ---------------------------------------------------------------------------------------------------------------------
// Checking what is set.

/// The entries of a list as kept: trimmed, blanks dropped, each once, in order.
fn listed(given: &[String]) -> Vec<String> {
    let mut kept: Vec<String> = Vec::new();
    for entry in given.iter().map(|e| e.trim()).filter(|e| !e.is_empty()) {
        if !kept.iter().any(|k| k == entry) {
            kept.push(entry.to_owned());
        }
    }
    kept
}

/// Patterns as kept, each read once to refuse what cannot be.
pub fn clean_patterns(given: &[String]) -> Result<Vec<String>, String> {
    let kept = listed(given);
    if kept.len() > MAX_ENTRIES {
        return Err(format!("At most {MAX_ENTRIES} patterns."));
    }
    Patterns::parse(&kept)?;
    Ok(kept.into_iter().filter(|p| !p.starts_with('#')).collect())
}

/// Branches as kept: names or patterns git could have.
pub fn clean_branches(given: &[String]) -> Result<Vec<String>, String> {
    let kept = clean_patterns(given)?;
    if let Some(bad) = kept.iter().find(|b| b.starts_with('-') || b.contains("..") || b.contains(['\\', ' ', '~', '^', ':'])) {
        return Err(format!("{bad} is not a branch's name or pattern."));
    }
    Ok(kept)
}

/// Whether `text` is shaped like an address (`local@domain`, a `{user}` in it allowed), without what would break a
/// commit's line.
fn address_like(text: &str) -> bool {
    let plain = text.replace("{user}", "user");
    let Some((local, domain)) = plain.rsplit_once('@') else { return false };
    !local.is_empty()
        && !domain.is_empty()
        && plain.chars().count() <= MAX_LENGTH
        && !plain.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | ',' | '"'))
}

/// Address rewrites as kept: each pattern an address's (`*@host.example`), each target `github` or an address.
pub fn clean_rewrites(given: &[AddressRewrite]) -> Result<Vec<AddressRewrite>, String> {
    let mut kept: Vec<AddressRewrite> = Vec::new();
    for rewrite in given {
        let from = rewrite.from.trim().to_lowercase();
        let to = rewrite.to.trim().to_owned();
        if from.is_empty() && to.is_empty() {
            continue;
        }
        if !address_like(&from.replace(['*', '?'], "x")) {
            return Err(format!("{from} is not an address's pattern (say *@host.example)."));
        }
        if !to.eq_ignore_ascii_case(GITHUB) && !address_like(&to) {
            return Err(format!("{to} is not an address, nor github."));
        }
        let to = if to.eq_ignore_ascii_case(GITHUB) { GITHUB.to_owned() } else { to };
        if !kept.iter().any(|k| k.from == from) {
            kept.push(AddressRewrite { from, to });
        }
    }
    if kept.len() > MAX_ENTRIES {
        return Err(format!("At most {MAX_ENTRIES} address rewrites."));
    }
    Ok(kept)
}

/// The fallback address as kept.
pub fn clean_fallback(given: &str) -> Result<String, String> {
    let given = given.trim();
    if address_like(given) { Ok(given.to_owned()) } else { Err(format!("{given} is not an address.")) }
}

/// Words that must not go out, as kept: each a word or a few, lowercase.
pub fn clean_words(given: &[String]) -> Result<Vec<String>, String> {
    let kept: Vec<String> = listed(given).into_iter().map(|w| w.to_lowercase()).collect();
    if kept.len() > MAX_ENTRIES {
        return Err(format!("At most {MAX_ENTRIES} words."));
    }
    if let Some(bad) = kept.iter().find(|w| w.chars().count() > MAX_LENGTH || w.chars().any(char::is_control)) {
        return Err(format!("{bad} is not a word Polybius can look for."));
    }
    let mut unique = Vec::new();
    for word in kept {
        if !unique.contains(&word) {
            unique.push(word);
        }
    }
    Ok(unique)
}

/// A remote's host key as kept: `known_hosts` lines (`host type key`), or nothing.
pub fn clean_host_key(given: &str) -> Result<String, String> {
    let lines: Vec<&str> = given.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).collect();
    for line in &lines {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let typed = fields.get(1).is_some_and(|t| t.starts_with("ssh-") || t.starts_with("ecdsa-") || t.starts_with("sk-"));
        if fields.len() < 3 || !typed || line.chars().any(char::is_control) || line.len() > 16 * 1024 {
            return Err("A host key is a line of known_hosts: the host, the key's type and the key.".into());
        }
    }
    Ok(lines.join("\n"))
}

// ---------------------------------------------------------------------------------------------------------------------
// Addresses.

/// Someone an address belongs to: their username, and GitHub's address for them if they linked their account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Owner {
    pub username: String,
    pub github: Option<String>,
}

/// How the addresses in what is published are rewritten.
#[derive(Clone, Debug, Default)]
pub struct Rewriter {
    rules: Vec<AddressRewrite>,
    fallback: String,
    /// Whom each known address belongs to, by the address in lowercase.
    owners: HashMap<String, Owner>,
}

impl Rewriter {
    pub fn new(rules: Vec<AddressRewrite>, fallback: String, owners: HashMap<String, Owner>) -> Self {
        Rewriter { rules, fallback, owners }
    }

    /// Whether `address` is an internal one (a rewrite names it).
    pub fn internal(&self, address: &str) -> bool {
        let lower = address.to_lowercase();
        self.rules.iter().any(|r| glob(&r.from, &lower, true))
    }

    /// The domains the rewrites name, as patterns (`mainframe.example`, `*.ts.example`), those naming a host by at least
    /// two of its parts (never `*.*`, which any file's name would match): a host named in a file is internal too.
    pub fn internal_hosts(&self) -> Vec<String> {
        self.rules
            .iter()
            .filter_map(|r| r.from.rsplit_once('@').map(|(_, domain)| domain.to_owned()))
            .filter(|d| d.split(['*', '?']).any(|piece| piece.trim_matches('.').contains('.')))
            .collect()
    }

    /// What `address` becomes, if a rewrite names it.
    pub fn rewrite(&self, address: &str) -> Option<String> {
        let lower = address.to_lowercase();
        let rule = self.rules.iter().find(|r| glob(&r.from, &lower, true))?;
        let owner = self.owners.get(&lower);
        let user =
            owner.map_or_else(|| address.rsplit_once('@').map_or(address, |(l, _)| l).to_owned(), |o| o.username.clone());
        let template = if rule.to == GITHUB {
            match owner.and_then(|o| o.github.clone()) {
                Some(github) => return Some(github),
                None => self.fallback.as_str(),
            }
        } else {
            rule.to.as_str()
        };
        Some(template.replace("{user}", &user))
    }

    /// A commit's author or committer (`Name <address> when zone`), its address rewritten.
    pub fn person(&self, line: &str) -> String {
        let (Some(open), Some(close)) = (line.rfind(" <"), line.rfind('>')) else { return line.to_owned() };
        if close <= open {
            return line.to_owned();
        }
        match self.rewrite(&line[open + 2..close]) {
            Some(address) => format!("{} <{address}>{}", &line[..open], &line[close + 1..]),
            None => line.to_owned(),
        }
    }

    /// `text` with the addresses in it rewritten (a message's trailers, say).
    pub fn text(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut last = 0;
        for (start, end) in addresses_in(text) {
            if let Some(new) = self.rewrite(&text[start..end]) {
                out.push_str(&text[last..start]);
                out.push_str(&new);
                last = end;
            }
        }
        out.push_str(&text[last..]);
        out
    }
}

/// Where the addresses in `text` are, as byte ranges (`local@domain.part`).
pub fn addresses_in(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let local = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'%' | b'+' | b'-');
    let domain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-');
    let mut found = Vec::new();
    let mut from = 0;
    for (at, _) in text.match_indices('@') {
        if at < from {
            continue;
        }
        let mut start = at;
        while start > from && local(bytes[start - 1]) {
            start -= 1;
        }
        let mut end = at + 1;
        while end < bytes.len() && domain(bytes[end]) {
            end += 1;
        }
        // (A sentence's full stop after it is not part of it.)
        while end > at + 1 && bytes[end - 1] == b'.' {
            end -= 1;
        }
        while start < at && bytes[start] == b'.' {
            start += 1;
        }
        if start < at && end > at + 1 {
            found.push((start, end));
            from = end;
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patterns(list: &[&str]) -> Patterns {
        Patterns::parse(&list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>()).unwrap()
    }

    #[test]
    fn globs_match_as_a_gitignore_does() {
        assert!(glob("*.md", "Log.md", false));
        assert!(!glob("*.md", "docs/Log.md", false));
        assert!(glob("*", "docs/Log.md", true));
        assert!(glob("v[0-9]*", "v12", false));
        assert!(!glob("v[0-9]*", "very", false));
        assert!(glob("[!a]x", "bx", false) && !glob("[!a]x", "ax", false));
        assert!(glob("a?c", "abc", false) && !glob("a?c", "a/c", false));
        assert!(glob("*@host.example", "ada@host.example", true));
        assert!(!glob("*@host.example", "ada@host.example.org", true));
        assert!(glob("**", "", false) && glob("a*b*c", "aXbYbZc", false));
    }

    #[test]
    fn the_default_notes_are_left_out_at_any_depth() {
        let notes = patterns(&polybius_protocol::mirror::DEFAULT_EXCLUDE);
        for path in
            ["Base.md", "Log.md", "sub/Blueprint.md", "Development/plan.md", "a/Development/b/c.txt", "Scratchpad.excalidraw"]
        {
            assert!(notes.file(path), "{path}");
        }
        for path in ["README.md", "src/Base.rs", "Development.md", "docs/Logbook.md", "excalidraw.js"] {
            assert!(!notes.file(path), "{path}");
        }
        // A folder pattern matches folders only.
        assert!(notes.entry("Development", true) && !notes.entry("Development", false));
    }

    #[test]
    fn anchored_patterns_start_at_the_top() {
        let some = patterns(&["/Base.md", "docs/team/*.md", "notes/**/draft.md", "build/"]);
        assert!(some.file("Base.md") && !some.file("x/Base.md"));
        assert!(some.file("docs/team/plan.md") && !some.file("docs/team/sub/plan.md") && !some.file("x/docs/team/a.md"));
        assert!(some.file("notes/draft.md") && some.file("notes/a/b/draft.md"));
        assert!(some.file("build/x/y") && some.file("src/build/out.o"));
        for bad in ["!keep.md", "a//b", "../x", "/", "[abc"] {
            assert!(Pattern::parse(bad).is_err(), "{bad}");
        }
        assert_eq!(Pattern::parse("  # a comment").unwrap(), None);
        // A branch's `.internal` keeps what it can read.
        let file = Patterns::from_file("# ours\nsecret-plans/\n!bad\n\n*.private\n");
        assert!(file.file("secret-plans/a.md") && file.file("x.private") && !file.file("bad"));
    }

    #[test]
    fn branches_are_chosen_by_name_or_pattern() {
        let chosen: Vec<String> = polybius_protocol::mirror::DEFAULT_BRANCHES.iter().map(|s| (*s).to_owned()).collect();
        for name in ["dev", "v1", "v12"] {
            assert!(branch_chosen(&chosen, name), "{name}");
        }
        for name in ["main", "very", "claude/stopped-1", "dev2", "x/dev"] {
            assert!(!branch_chosen(&chosen, name), "{name}");
        }
        assert!(clean_branches(&["release/*".into()]).is_ok());
        assert!(clean_branches(&["a..b".into()]).is_err() && clean_branches(&["-x".into()]).is_err());
    }

    #[test]
    fn addresses_are_rewritten_to_github_or_the_fallback() {
        let owners = HashMap::from([
            (
                "ada@host.example".to_owned(),
                Owner { username: "ada".into(), github: Some("7+ada@users.noreply.github.com".into()) },
            ),
            ("bo@host.example".to_owned(), Owner { username: "bo".into(), github: None }),
        ]);
        let rules = clean_rewrites(&[
            AddressRewrite { from: "*@HOST.example".into(), to: "GitHub".into() },
            AddressRewrite { from: "team@*".into(), to: "noreply@example.org".into() },
        ])
        .unwrap();
        let rewriter = Rewriter::new(rules, "{user}@users.noreply.invalid".into(), owners);
        assert_eq!(rewriter.rewrite("Ada@host.example").as_deref(), Some("7+ada@users.noreply.github.com"));
        assert_eq!(rewriter.rewrite("bo@host.example").as_deref(), Some("bo@users.noreply.invalid"));
        assert_eq!(rewriter.rewrite("cy@host.example").as_deref(), Some("cy@users.noreply.invalid"));
        assert_eq!(rewriter.rewrite("team@else.example").as_deref(), Some("noreply@example.org"));
        assert_eq!(rewriter.rewrite("ada@example.com"), None);
        assert_eq!(
            rewriter.person("Bo B <bo@host.example> 1700000000 +0100"),
            "Bo B <bo@users.noreply.invalid> 1700000000 +0100"
        );
        assert_eq!(
            rewriter.text("feat: x\n\nCo-Authored-By: Cy <cy@host.example>.\nSee ada@example.com."),
            "feat: x\n\nCo-Authored-By: Cy <cy@users.noreply.invalid>.\nSee ada@example.com."
        );
        assert!(rewriter.internal("cy@host.example") && !rewriter.internal("cy@users.noreply.invalid"));
        assert_eq!(rewriter.internal_hosts(), vec!["host.example".to_owned()]);
        for bad in [
            AddressRewrite { from: "nobody".into(), to: GITHUB.into() },
            AddressRewrite { from: "*@x.example".into(), to: "not an address".into() },
        ] {
            assert!(clean_rewrites(&[bad]).is_err());
        }
    }

    #[test]
    fn addresses_are_found_in_text() {
        let text = "Mail ada@host.example, or <bo.b+x@sub.host.example>. Not @this or that@.";
        let found: Vec<&str> = addresses_in(text).into_iter().map(|(s, e)| &text[s..e]).collect();
        assert_eq!(found, ["ada@host.example", "bo.b+x@sub.host.example"]);
    }
}
