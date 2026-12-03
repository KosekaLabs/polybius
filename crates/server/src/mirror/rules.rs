//! What a published copy leaves out and rewrites: the patterns (written as a `.gitignore`'s, see
//! `polybius_protocol::mirror`), the address rewrites, with whom each address belongs to, the text replacements, and
//! what a branch's `.mirror-exempt` lets through the scan.

use std::collections::HashMap;

use polybius_protocol::{
    Id, Timestamp,
    mirror::{AddressRewrite, GITHUB, GITHUB_OF, Replacement},
};

use crate::contributions::Authors;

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
        self.within(path, false)
    }

    /// Whether the file or folder at `path` is matched, itself or through a folder it is in.
    pub fn within(&self, path: &str, folder: bool) -> bool {
        let mut at = 0;
        while let Some(slash) = path[at..].find('/') {
            if self.entry(&path[..at + slash], true) {
                return true;
            }
            at += slash + 1;
        }
        self.entry(path, folder)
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

/// Whether `name` could be a username named by a rewrite's `github:` target.
fn username_like(name: &str) -> bool {
    (1..=64).contains(&name.len()) && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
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

/// Names, by their id, the party of each `github:username` rule that names none (kept before rules named theirs, or
/// naming a username no one had then): whoever has that username now (`parties`: each one's id and username), as such
/// a rule is read until then (see `Rewriter::rewrite`). Whether any changed.
pub fn with_parties(rules: &mut [AddressRewrite], parties: &[(Id, &str)]) -> bool {
    let mut changed = false;
    for rule in rules.iter_mut().filter(|r| r.party.is_none()) {
        let Some(name) = rule.to.strip_prefix(GITHUB_OF) else { continue };
        if let Some((id, _)) = parties.iter().find(|(_, username)| username.eq_ignore_ascii_case(name)) {
            rule.party = Some(*id);
            changed = true;
        }
    }
    changed
}

/// Address rewrites as kept: each pattern an address's (`*@host.example`), each target `github`, `github:username` or
/// an address. A `github:username` names a party by their id (`AddressRewrite::party`), so that it follows them through
/// renames and never names whoever takes their old username. A line given with its party (left as a page showed it) is
/// taken at its word when the rule was kept so, the same pattern naming that party (`before`): it stays as it was kept,
/// however many renames since the page was shown, whatever that party's username is now (a removed agent's, `name~id`,
/// is none anyone could give anew). A rule not kept so is taken at its word only by that party's username now
/// (`parties`: each one's id and username), and only if it is one anyone could give. Any other line (typed, or
/// changed) names whoever has that username now, if anyone.
pub fn clean_rewrites(
    given: &[AddressRewrite],
    before: &[AddressRewrite],
    parties: &[(Id, &str)],
) -> Result<Vec<AddressRewrite>, String> {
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
        let named = to.get(..GITHUB_OF.len()).filter(|p| p.eq_ignore_ascii_case(GITHUB_OF)).map(|_| &to[GITHUB_OF.len()..]);
        let shown = named.zip(rewrite.party).and_then(|(name, party)| {
            if let Some(as_kept) = before.iter().find(|b| b.from == from && b.party == Some(party)) {
                return Some(as_kept.clone());
            }
            let now = parties.iter().any(|(id, username)| *id == party && username.eq_ignore_ascii_case(name));
            let to = format!("{GITHUB_OF}{}", name.to_lowercase());
            (now && username_like(name)).then(|| AddressRewrite { from: from.clone(), to, party: Some(party) })
        });
        if let Some(shown) = shown {
            if !kept.iter().any(|k| k.from == from) {
                kept.push(shown);
            }
            continue;
        }
        if let Some(name) = named {
            if !username_like(name) {
                return Err(format!("{to}: github: is followed by someone's username."));
            }
        } else if !to.eq_ignore_ascii_case(GITHUB) && !address_like(&to) {
            return Err(format!("{to} is not an address, nor github."));
        }
        let to = match named {
            Some(name) => format!("{GITHUB_OF}{}", name.to_lowercase()),
            None if to.eq_ignore_ascii_case(GITHUB) => GITHUB.to_owned(),
            None => to,
        };
        let party = to
            .strip_prefix(GITHUB_OF)
            .and_then(|name| parties.iter().find(|(_, username)| username.eq_ignore_ascii_case(name)).map(|(id, _)| *id));
        if !kept.iter().any(|k| k.from == from) {
            kept.push(AddressRewrite { from, to, party });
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

/// The most a replacement's regular expression may take, compiled.
const REGEX_SIZE: usize = 1 << 20;

/// A replacement's regular expression (its text, escaped, if it is not one).
fn compiled(replacement: &Replacement) -> Result<regex::bytes::Regex, String> {
    let pattern = if replacement.regex { replacement.from.clone() } else { regex::escape(&replacement.from) };
    regex::bytes::RegexBuilder::new(&pattern)
        .size_limit(REGEX_SIZE)
        .build()
        .map_err(|e| format!("{} is not a regular expression Polybius reads: {e}", replacement.from))
}

/// Text replacements as kept: each text or regular expression one Polybius reads, finding something (never the empty
/// text), with no control characters.
pub fn clean_replacements(given: &[Replacement]) -> Result<Vec<Replacement>, String> {
    let mut kept: Vec<Replacement> = Vec::new();
    for replacement in given {
        if replacement.from.trim().is_empty() {
            if replacement.to.trim().is_empty() {
                continue;
            }
            return Err(format!("What becomes {} is not said.", replacement.to));
        }
        let long = |t: &str| t.chars().count() > MAX_LENGTH;
        let control = |t: &str| t.chars().any(char::is_control);
        if long(&replacement.from) || long(&replacement.to) || control(&replacement.from) || control(&replacement.to) {
            return Err(format!(
                "{} is not a replacement Polybius makes (too long, or with control characters).",
                replacement.from
            ));
        }
        if compiled(replacement)?.is_match(b"") {
            return Err(format!("{} would find the empty text everywhere.", replacement.from));
        }
        if !kept.contains(replacement) {
            kept.push(replacement.clone());
        }
    }
    if kept.len() > MAX_ENTRIES {
        return Err(format!("At most {MAX_ENTRIES} replacements."));
    }
    Ok(kept)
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
// Replacements.

/// The text replacements, ready: each a regular expression over bytes, what it becomes, and whether that names its
/// groups (a regular expression's) or is taken as it is.
#[derive(Clone, Debug, Default)]
pub struct Replacer(Vec<(regex::bytes::Regex, Vec<u8>, bool)>);

impl Replacer {
    /// The replacements given (as kept: refused if one cannot be read).
    pub fn new(given: &[Replacement]) -> Result<Self, String> {
        let mut ready = Vec::new();
        for replacement in clean_replacements(given)? {
            ready.push((compiled(&replacement)?, replacement.to.into_bytes(), replacement.regex));
        }
        Ok(Replacer(ready))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// `text` with every replacement made, in order; none if nothing changed.
    pub fn apply(&self, text: &[u8]) -> Option<Vec<u8>> {
        let mut now = std::borrow::Cow::Borrowed(text);
        for (regex, to, groups) in &self.0 {
            let replaced = if *groups {
                regex.replace_all(&now, to.as_slice())
            } else {
                regex.replace_all(&now, regex::bytes::NoExpand(to))
            };
            if let std::borrow::Cow::Owned(changed) = replaced {
                now = std::borrow::Cow::Owned(changed);
            }
        }
        match now {
            std::borrow::Cow::Owned(changed) if changed != text => Some(changed),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// What a branch lets through.

/// What the branches' `.mirror-exempt` lets through the scan (see `polybius_protocol::mirror::EXEMPT_FILE`): files not
/// searched for secrets, and texts (words, addresses, hosts) some files may hold.
#[derive(Clone, Debug, Default)]
pub struct Exempt {
    pub secrets: Patterns,
    /// Each text (a pattern, as a rewrite's address is: `*` any run of characters), in lowercase, with the files that
    /// may hold what it matches.
    texts: Vec<(String, Patterns)>,
}

impl Exempt {
    /// The rules of a `.mirror-exempt` (or of several, one after the other) as they will be shown: trimmed, without
    /// comments, blank lines or what cannot be read, each once, in order.
    pub fn rules(text: &str) -> Vec<String> {
        let mut kept: Vec<String> = Vec::new();
        for line in text.lines().map(str::trim) {
            if Self::read(line).is_some() && !kept.iter().any(|k| k == line) {
                kept.push(line.to_owned());
            }
        }
        kept
    }

    /// One rule: the text a file may hold (none: it is not searched for secrets), and the files it applies to.
    fn read(line: &str) -> Option<(Option<String>, Pattern)> {
        if line.starts_with('#') {
            return None;
        }
        let (text, pattern) = match line.split_once(": ") {
            Some((text, pattern)) if !text.trim().is_empty() => (Some(text.trim().to_lowercase()), pattern),
            _ => (None, line),
        };
        Some((text, Pattern::parse(pattern).ok().flatten()?))
    }

    /// The rules given (as `rules` keeps them).
    pub fn parse(rules: &[String]) -> Self {
        let mut exempt = Exempt::default();
        for (text, pattern) in rules.iter().filter_map(|line| Self::read(line)) {
            match text {
                None => exempt.secrets.0.push(pattern),
                Some(text) => match exempt.texts.iter_mut().find(|(t, _)| *t == text) {
                    Some((_, files)) => files.0.push(pattern),
                    None => exempt.texts.push((text, Patterns(vec![pattern]))),
                },
            }
        }
        exempt
    }

    /// Whether the file at `path` may hold `text` (a word, an address or a host), whatever its case.
    pub fn lets(&self, path: &str, text: &str) -> bool {
        self.lets_at(path, false, text)
    }

    /// Whether the file or folder at `path` may hold `text` (in its name, for a folder).
    pub fn lets_at(&self, path: &str, folder: bool, text: &str) -> bool {
        let lower = text.to_lowercase();
        self.texts.iter().any(|(t, files)| glob(t, &lower, true) && files.within(path, folder))
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Addresses.

/// Someone an address belongs to: their username, and GitHub's address for them if they linked their account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Owner {
    pub username: String,
    pub github: Option<String>,
}

/// Whom the addresses belong to: whose each was when (an address at the server's host is its handle's holder's then,
/// see `contributions::Authors`), and who each party is.
#[derive(Clone, Debug, Default)]
pub struct Owners {
    authors: Authors,
    parties: HashMap<Id, Owner>,
}

impl Owners {
    pub fn new(authors: Authors, parties: HashMap<Id, Owner>) -> Self {
        Owners { authors, parties }
    }

    /// The party whose `address` was at `at`.
    pub fn party(&self, address: &str, at: Timestamp) -> Option<Id> {
        self.authors.party(address, at)
    }

    /// Whose `address` was at `at`.
    fn of(&self, address: &str, at: Timestamp) -> Option<&Owner> {
        self.party(address, at).and_then(|id| self.parties.get(&id))
    }

    /// Who has the username `name` now.
    fn named(&self, name: &str) -> Option<&Owner> {
        self.parties.values().find(|o| o.username.eq_ignore_ascii_case(name))
    }

    /// Everything it knows, in a stable order (what the twins are made from).
    pub fn print(&self) -> Vec<String> {
        let mut owned: Vec<String> = self.parties.iter().map(|(id, o)| format!("{id} {} {:?}", o.username, o.github)).collect();
        owned.sort();
        owned.push(self.authors.print());
        owned
    }
}

/// How the addresses in what is published are rewritten.
#[derive(Clone, Debug, Default)]
pub struct Rewriter {
    rules: Vec<AddressRewrite>,
    fallback: String,
    /// Whom the addresses belong to.
    owners: Owners,
}

impl Rewriter {
    pub fn new(rules: Vec<AddressRewrite>, fallback: String, owners: Owners) -> Self {
        Rewriter { rules, fallback, owners }
    }

    /// The party whose `address` was at `at`.
    pub fn party(&self, address: &str, at: Timestamp) -> Option<Id> {
        self.owners.party(address, at)
    }

    /// Whether `address` is an internal one (a rewrite names it).
    pub fn internal(&self, address: &str) -> bool {
        let lower = address.to_lowercase();
        self.rules.iter().any(|r| glob(&r.from, &lower, true))
    }

    /// The domains the rewrites name, as patterns (`intranet.example`, `*.ts.example`), those naming a host by at least
    /// two of its parts (never `*.*`, which any file's name would match): a host named in a file is internal too.
    pub fn internal_hosts(&self) -> Vec<String> {
        self.rules
            .iter()
            .filter_map(|r| r.from.rsplit_once('@').map(|(_, domain)| domain.to_owned()))
            .filter(|d| d.split(['*', '?']).any(|piece| piece.trim_matches('.').contains('.')))
            .collect()
    }

    /// What `address`, as written at `at`, becomes, if a rewrite names it.
    pub fn rewrite(&self, address: &str, at: Timestamp) -> Option<String> {
        let lower = address.to_lowercase();
        let rule = self.rules.iter().find(|r| glob(&r.from, &lower, true))?;
        // Whose it is: the one the rule names (by their id, else whoever has the username it gives now, until a start
        // names them: see `with_parties`), or the one it belonged to then.
        let named = rule.to.strip_prefix(GITHUB_OF);
        let owner = match (named, rule.party) {
            (Some(_), Some(party)) => self.owners.parties.get(&party),
            (Some(name), None) => self.owners.named(name),
            (None, _) => self.owners.of(&lower, at),
        };
        let user = match (owner, named) {
            (Some(owner), _) => owner.username.clone(),
            (None, Some(name)) => name.to_owned(),
            (None, None) => address.rsplit_once('@').map_or(address, |(l, _)| l).to_owned(),
        };
        let template = if rule.to == GITHUB || named.is_some() {
            match owner.and_then(|o| o.github.clone()) {
                Some(github) => return Some(github),
                None => self.fallback.as_str(),
            }
        } else {
            rule.to.as_str()
        };
        Some(template.replace("{user}", &user))
    }

    /// A commit's author or committer (`Name <address> when zone`), its address rewritten (as it was whose then).
    pub fn person(&self, line: &str) -> String {
        let (Some(open), Some(close)) = (line.rfind(" <"), line.rfind('>')) else { return line.to_owned() };
        if close <= open {
            return line.to_owned();
        }
        // (A line with no time, which git never writes: as at the epoch, so each export of it is the same.)
        let at = crate::work::signed::when(line).unwrap_or_default();
        match self.rewrite(&line[open + 2..close], at) {
            Some(address) => format!("{} <{address}>{}", &line[..open], &line[close + 1..]),
            None => line.to_owned(),
        }
    }

    /// `text`, written at `at`, with the addresses in it rewritten (a message's trailers, say).
    pub fn text(&self, text: &str, at: Timestamp) -> String {
        let mut out = String::with_capacity(text.len());
        let mut last = 0;
        for (start, end) in addresses_in(text) {
            if let Some(new) = self.rewrite(&text[start..end], at) {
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
    use crate::ids::u;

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
        for path in [
            "Base.md",
            "Log.md",
            "sub/Blueprint.md",
            "Development/plan.md",
            "a/Development/b/c.txt",
            "Scratchpad.excalidraw",
            ".polybius/Requests.md",
        ] {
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

    /// Parties (each their id, username and GitHub address, if linked), with who held which handle when.
    fn owners(parties: &[(Id, &str, Option<&str>)], history: &[crate::handle_history::Held]) -> Owners {
        let users: Vec<polybius_protocol::User> = parties
            .iter()
            .map(|(id, username, _)| polybius_protocol::User {
                id: *id,
                username: (*username).into(),
                display_name: (*username).into(),
                role: polybius_protocol::Role::Member,
                is_agent: false,
                avatar: None,
                may_update: false,
                github_login: None,
                github_id: None,
                bio: String::new(),
                removed: false,
            })
            .collect();
        let mut authors = Authors::of(&users, history, "https://host.example");
        let mut by_id = HashMap::new();
        for (id, username, github) in parties {
            if let Some(github) = github {
                authors.add(github, *id);
            }
            by_id.insert(*id, Owner { username: (*username).into(), github: github.map(str::to_owned) });
        }
        Owners::new(authors, by_id)
    }

    #[test]
    fn addresses_are_rewritten_to_github_or_the_fallback() {
        let owners = owners(&[(u(1), "ada", Some("7+ada@users.noreply.github.com")), (u(2), "bo", None)], &[]);
        let rules = clean_rewrites(
            &[
                AddressRewrite { from: "*@HOST.example".into(), to: "GitHub".into(), party: None },
                AddressRewrite { from: "team@*".into(), to: "noreply@example.org".into(), party: None },
            ],
            &[],
            &[],
        )
        .unwrap();
        let rewriter = Rewriter::new(rules, "{user}@users.noreply.invalid".into(), owners);
        assert_eq!(rewriter.rewrite("Ada@host.example", 0).as_deref(), Some("7+ada@users.noreply.github.com"));
        assert_eq!(rewriter.rewrite("bo@host.example", 0).as_deref(), Some("bo@users.noreply.invalid"));
        assert_eq!(rewriter.rewrite("cy@host.example", 0).as_deref(), Some("cy@users.noreply.invalid"));
        assert_eq!(rewriter.rewrite("team@else.example", 0).as_deref(), Some("noreply@example.org"));
        assert_eq!(rewriter.rewrite("ada@example.com", 0), None);
        assert_eq!(
            rewriter.person("Bo B <bo@host.example> 1700000000 +0100"),
            "Bo B <bo@users.noreply.invalid> 1700000000 +0100"
        );
        assert_eq!(
            rewriter.text("feat: x\n\nCo-Authored-By: Cy <cy@host.example>.\nSee ada@example.com.", 0),
            "feat: x\n\nCo-Authored-By: Cy <cy@users.noreply.invalid>.\nSee ada@example.com."
        );
        assert!(rewriter.internal("cy@host.example") && !rewriter.internal("cy@users.noreply.invalid"));
        assert_eq!(rewriter.internal_hosts(), vec!["host.example".to_owned()]);
        for bad in [
            AddressRewrite { from: "nobody".into(), to: GITHUB.into(), party: None },
            AddressRewrite { from: "*@x.example".into(), to: "not an address".into(), party: None },
        ] {
            assert!(clean_rewrites(&[bad], &[], &[]).is_err());
        }
    }

    #[test]
    fn an_address_at_the_host_is_rewritten_as_whose_it_was_then() {
        // Ada (1) was @bo until 1000 s, then @ada; Bo (2) took @bo at 2000 s. Both linked GitHub.
        let held = |user: Id, handle: &str, since: Timestamp, until: Option<Timestamp>| crate::handle_history::Held {
            user,
            handle: handle.into(),
            since,
            until,
            at_creation: since == 0,
            workspace: None,
        };
        let history =
            [held(u(1), "bo", 0, Some(1_000_000)), held(u(1), "ada", 1_000_000, None), held(u(2), "bo", 2_000_000, None)];
        let owners = owners(
            &[(u(1), "ada", Some("7+ada@users.noreply.github.com")), (u(2), "bo", Some("8+bo@users.noreply.github.com"))],
            &history,
        );
        let rule = AddressRewrite { from: "*@host.example".into(), to: "github".into(), party: None };
        let rules = clean_rewrites(&[rule], &[], &[]).unwrap();
        let rewriter = Rewriter::new(rules, "{user}@users.noreply.invalid".into(), owners);
        assert_eq!(rewriter.person("Ada <bo@host.example> 500 +0000"), "Ada <7+ada@users.noreply.github.com> 500 +0000");
        assert_eq!(rewriter.person("Bo <bo@host.example> 2500 +0000"), "Bo <8+bo@users.noreply.github.com> 2500 +0000");
        // After Ada gave it up and before Bo took it: still hers (a session begun before her rename), for good.
        assert_eq!(rewriter.person("X <bo@host.example> 1500 +0000"), "X <7+ada@users.noreply.github.com> 1500 +0000");
        assert_eq!(
            rewriter.text("Co-Authored-By: Ada <bo@host.example>", 500_000),
            "Co-Authored-By: Ada <7+ada@users.noreply.github.com>"
        );
        assert_eq!(
            (rewriter.party("bo@host.example", 500_000), rewriter.party("bo@host.example", 2_500_000)),
            (Some(u(1)), Some(u(2)))
        );
    }

    #[test]
    fn an_agent_s_address_is_rewritten_as_its_own_though_another_workspace_s_agent_shares_it() {
        // This workspace's agent Aria (1) was made @aria at 0, its GitHub linked; another workspace's (9) at 1000 s,
        // under the same handle.
        let agent = |user: i64, workspace: i64, since: Timestamp| crate::handle_history::Held {
            user: u(user),
            handle: "aria".into(),
            since,
            until: None,
            at_creation: true,
            workspace: Some(crate::ids::w(workspace)),
        };
        let history = [agent(1, 1, 0), agent(9, 2, 1_000_000)];
        let owners = owners(&[(u(1), "aria", Some("7+aria@users.noreply.github.com"))], &history);
        let rule = AddressRewrite { from: "*@host.example".into(), to: "github".into(), party: None };
        let rules = clean_rewrites(&[rule], &[], &[]).unwrap();
        let rewriter = Rewriter::new(rules, "{user}@users.noreply.invalid".into(), owners);
        assert_eq!(rewriter.person("Aria <aria@host.example> 1500 +0000"), "Aria <7+aria@users.noreply.github.com> 1500 +0000");
        assert_eq!(rewriter.party("aria@host.example", 1_500_000), Some(u(1)));
    }

    #[test]
    fn a_rewrite_may_name_whose_github_address_it_becomes() {
        let owners = owners(&[(u(1), "ada", Some("7+ada@users.noreply.github.com"))], &[]);
        let rules = clean_rewrites(
            &[
                AddressRewrite { from: "ada@old.example".into(), to: "GitHub:Ada".into(), party: None },
                AddressRewrite { from: "bo@old.example".into(), to: "github:bo".into(), party: None },
            ],
            &[],
            &[(u(1), "ada")],
        )
        .unwrap();
        assert_eq!((rules[0].to.as_str(), rules[0].party), ("github:ada", Some(u(1))));
        assert_eq!(rules[1].party, None);
        let rewriter = Rewriter::new(rules, "{user}@users.noreply.invalid".into(), owners);
        assert_eq!(rewriter.rewrite("Ada@old.example", 0).as_deref(), Some("7+ada@users.noreply.github.com"));
        // Someone with no GitHub account linked, or no one known: the fallback, with the name the rule gives.
        assert_eq!(rewriter.rewrite("bo@old.example", 0).as_deref(), Some("bo@users.noreply.invalid"));
        for bad in ["github:", "github:a b", "github:<x>"] {
            let rule = AddressRewrite { from: "x@y.example".into(), to: bad.into(), party: None };
            assert!(clean_rewrites(&[rule], &[], &[]).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_rewrite_naming_an_agent_since_removed_is_kept_as_it_was() {
        // The agent Aria (3) was @aria when the rule was kept; removed, it is `aria~3`, and the rule is shown so.
        let rule = |to: &str| AddressRewrite { from: "aria@old.example".into(), to: to.into(), party: None };
        let kept = clean_rewrites(&[rule("github:aria")], &[], &[(u(3), "aria")]).unwrap();
        assert_eq!(kept[0].party, Some(u(3)));
        let now = [(u(3), "aria~3")];
        let shown = AddressRewrite { party: Some(u(3)), ..rule("github:aria~3") };
        assert_eq!(clean_rewrites(&[shown], &kept, &now).unwrap(), kept);
        // Given anew (typed), such a name is no username; nor with its party, where no rule was kept so.
        assert!(clean_rewrites(&[rule("github:aria~3")], &kept, &now).is_err());
        assert!(clean_rewrites(&[AddressRewrite { party: Some(u(3)), ..rule("github:aria~3") }], &[], &now).is_err());
        let elsewhere = AddressRewrite { from: "aria@new.example".into(), to: "github:aria~3".into(), party: Some(u(3)) };
        assert!(clean_rewrites(&[elsewhere], &kept, &now).is_err());
    }

    #[test]
    fn a_rewrite_naming_someone_follows_them_through_renames() {
        // Ada (1) was @ada when the rule was kept; she is @adele from 1000 s, and Bo (2), once @bo, took @ada at 2000 s.
        let held = |user: Id, handle: &str, since: Timestamp, until: Option<Timestamp>| crate::handle_history::Held {
            user,
            handle: handle.into(),
            since,
            until,
            at_creation: since == 0,
            workspace: None,
        };
        let history = [
            held(u(1), "ada", 0, Some(1_000_000)),
            held(u(1), "adele", 1_000_000, None),
            held(u(2), "bo", 0, Some(2_000_000)),
            held(u(2), "ada", 2_000_000, None),
        ];
        let (ada_s, bo_s) = ("7+ada@users.noreply.github.com", "8+bo@users.noreply.github.com");
        let owners = owners(&[(u(1), "adele", Some(ada_s)), (u(2), "ada", Some(bo_s))], &history);
        let rule = |to: &str| AddressRewrite { from: "ada@old.example".into(), to: to.into(), party: None };
        let kept = clean_rewrites(&[rule("github:ada")], &[], &[(u(1), "ada"), (u(2), "bo")]).unwrap();
        assert_eq!(kept[0].party, Some(u(1)));
        let now = [(u(1), "adele"), (u(2), "ada")];
        let named = |given: AddressRewrite, before: &[AddressRewrite]| clean_rewrites(&[given], before, &now).unwrap()[0].party;
        let of = |to: &str, party: Id| AddressRewrite { party: Some(party), ..rule(to) };
        // Given back as a page showed it, before her rename or after, it names her still: even from a page left open
        // across a second rename (to @adeline) and Bo taking @adele.
        assert_eq!(named(of("github:ada", u(1)), &kept), Some(u(1)));
        assert_eq!(named(of("github:adele", u(1)), &kept), Some(u(1)));
        let later = [(u(1), "adeline"), (u(2), "adele")];
        assert_eq!(clean_rewrites(&[of("github:adele", u(1))], &kept, &later).unwrap(), kept);
        // A line typed or changed names whoever has the username now: a head typing @ada after Bo took it names Bo, and
        // a username no one has names no one.
        assert_eq!(named(rule("github:ada"), &kept), Some(u(2)));
        assert_eq!(named(rule("github:adele"), &kept), Some(u(1)));
        assert_eq!(named(rule("github:cy"), &kept), None);
        // A party given with a line the server never showed for them is not taken at its word.
        assert_eq!(named(of("github:ada", u(1)), &[]), Some(u(2)));
        assert_eq!(named(of("github:cy", u(1)), &[]), None);
        let fallback = "{user}@users.noreply.invalid".to_owned();
        let rewriter = Rewriter::new(kept, fallback.clone(), owners.clone());
        for at in [500_000, 1_500_000, 2_500_000] {
            assert_eq!(rewriter.rewrite("ada@old.example", at).as_deref(), Some(ada_s), "at {at}");
        }
        // A rule kept before rules named their party names whoever has the username now, as it did then, until a start
        // names them by their id (see `mirror::settle`): from then on, it follows them.
        let mut before = vec![rule("github:ada"), rule("github:cy"), rule("github")];
        let unnamed = Rewriter::new(before.clone(), fallback, owners);
        for at in [500_000, 2_500_000] {
            assert_eq!(unnamed.rewrite("ada@old.example", at).as_deref(), Some(bo_s), "at {at}");
        }
        assert!(with_parties(&mut before, &now));
        assert_eq!(before.iter().map(|r| r.party).collect::<Vec<_>>(), [Some(u(2)), None, None]);
        assert!(!with_parties(&mut before, &now));
    }

    fn replacement(from: &str, to: &str, regex: bool) -> Replacement {
        Replacement { from: from.into(), to: to.into(), regex }
    }

    #[test]
    fn texts_are_replaced_in_order() {
        let replacer = Replacer::new(&[
            replacement("Garden", "Orchard", false),
            replacement(r"(?i)\bgarden(s?)\b", "orchard$1", true),
            replacement("$1.example", "a.example", false),
            replacement("orchard plan", "plan", false),
        ])
        .unwrap();
        assert_eq!(
            replacer.apply(b"The Garden, the gardens, gardening; GARDEN. $1.example\n").as_deref(),
            Some(&b"The Orchard, the orchards, gardening; orchard. a.example\n"[..])
        );
        // Each sees what those before it left.
        assert_eq!(replacer.apply(b"the garden plan").as_deref(), Some(&b"the plan"[..]));
        assert_eq!(replacer.apply(b"nothing here"), None);
        assert!(Replacer::new(&[]).unwrap().is_empty());
        // Not UTF-8: replaced all the same, the rest left as it is.
        assert_eq!(replacer.apply(b"\xffGarden").as_deref(), Some(&b"\xffOrchard"[..]));
        // What is refused: a regular expression that cannot be read, or finds the empty text; a text with a line's end.
        for bad in [replacement("(", "x", true), replacement("a*", "x", true), replacement("a\nb", "x", false)] {
            assert!(clean_replacements(std::slice::from_ref(&bad)).is_err(), "{bad:?}");
        }
        assert!(clean_replacements(&[replacement("", "x", false)]).is_err());
        // Blanks dropped, each once.
        let kept =
            clean_replacements(&[replacement("a", "b", false), replacement(" ", "", false), replacement("a", "b", false)]);
        assert_eq!(kept.unwrap(), [replacement("a", "b", false)]);
    }

    #[test]
    fn a_branch_says_what_the_scan_lets_through() {
        let text = "# Test data: ours\nsrc/keys_test.rs\n\nvendor/\nAtlas: NOTICE\nada@*: SECURITY.md\natlas: docs/\n!bad\nsrc/keys_test.rs\n";
        let rules = Exempt::rules(text);
        assert_eq!(rules, ["src/keys_test.rs", "vendor/", "Atlas: NOTICE", "ada@*: SECURITY.md", "atlas: docs/"]);
        let exempt = Exempt::parse(&rules);
        assert!(exempt.secrets.file("src/keys_test.rs") && exempt.secrets.file("vendor/x/y.js"));
        assert!(!exempt.secrets.file("NOTICE"));
        assert!(exempt.lets("NOTICE", "atlas") && exempt.lets("NOTICE", "ATLAS") && exempt.lets("docs/a/b.md", "atlas"));
        assert!(exempt.lets_at("docs", true, "atlas") && !exempt.lets_at("docs", false, "atlas"));
        assert!(!exempt.lets("README.md", "atlas") && !exempt.lets("NOTICE", "orbit"));
        // A text may be a pattern, as a rewrite's address is.
        assert!(exempt.lets("SECURITY.md", "Ada@Corp.example") && !exempt.lets("SECURITY.md", "bo@corp.example"));
    }

    #[test]
    fn addresses_are_found_in_text() {
        let text = "Mail ada@host.example, or <bo.b+x@sub.host.example>. Not @this or that@.";
        let found: Vec<&str> = addresses_in(text).into_iter().map(|(s, e)| &text[s..e]).collect();
        assert_eq!(found, ["ada@host.example", "bo.b+x@sub.host.example"]);
    }
}
