//! What reading the server never gives: the files that commonly hold secrets, refused whole, and the secrets that may
//! still show in what is read or run, hidden in every answer. All of it is here, in one place.
//!
//! **Refused files**, by where they are and what they are called (the path as given and with its links resolved, both
//! checked): Polybius's own environment file and keys (from the `Layout`), the private folders of a home (`.ssh`,
//! `.gnupg`, `.aws`, `.kube`, `.docker`, `.password-store`, browsers' profiles, keyrings, `.wrangler`), the files of
//! credentials (any name holding `credential` or `secret`, `.netrc`, `.git-credentials`, `.pgpass`, `.npmrc`,
//! `.pypirc`, `auth.json`, tokens' files), keys and certificates' private parts (`*.pem`, `*.key`, `*.p12`, `*.pfx`,
//! `*.jks`, `*.keystore`, `*.ppk`, `*.kdbx`, `*.gpg`, `id_rsa`, `id_ed25519`… but not their `.pub`, names ending in
//! `_key` or `-key`, names holding `privkey` or `private_key`), environment files (`.env`, `.env.*`, `*.env`,
//! `.envrc`), `/etc/shadow` and its kin, WireGuard's and Tailscale's state, and in `/proc` every process's environment,
//! memory, open files, root and working folder. A file holding a private key (`PRIVATE KEY-----`) is refused whatever
//! its name.
//!
//! **Hidden values**, in any answer (a file read, a program's output, `env`): the value of a variable or setting whose
//! name says it is secret (holding `TOKEN`, `SECRET`, `PASSWORD`, `PASSWD`, `PASSPHRASE`, `CREDENTIAL`, `PRIVATE`,
//! `KEY`, `COOKIE`, `AUTHORIZATION`, or a word `AUTH`, `PASS`, `PW` or `DSN`), as `NAME=value`, `NAME: value`,
//! `"name": "value"`, `--name=value` or `--name value`; strings shaped like common tokens (`sk-…`, `ghp_…`,
//! `github_pat_…`, `glpat-…`, `xox…-`, `tskey-…`, `hf_…`, `npm_…`, `AKIA…`, `AIza…`, JWTs); what follows
//! `Authorization:` or `Bearer`; a password in an address (`scheme://user:password@host`); and the body of a private key
//! (`-----BEGIN … PRIVATE KEY-----` to its end). The name stays, the value becomes `[redacted]`. A name only looks like a
//! setting in code when it starts its line, is written in capitals, is quoted, or is directly followed by `=`: so
//! `let key = compute();` stays as it is.

use std::path::{Component, Path, PathBuf};

/// What a hidden value becomes.
pub const REDACTED: &str = "[redacted]";

/// The folders of a home (or anywhere) that hold keys, passwords and sign-ins: never read, never searched.
const PRIVATE_FOLDERS: [&str; 13] = [
    ".ssh",
    ".claude",
    ".gnupg",
    ".aws",
    ".kube",
    ".docker",
    ".password-store",
    ".mozilla",
    "google-chrome",
    "chromium",
    "keyrings",
    ".wrangler",
    ".azure",
];

/// Files that hold credentials, by their whole name (lowercase).
const SECRET_NAMES: [&str; 28] = [
    ".netrc",
    ".bash_history",
    ".zsh_history",
    ".python_history",
    ".psql_history",
    ".mysql_history",
    ".sqlite_history",
    ".node_repl_history",
    ".lesshst",
    "_netrc",
    ".git-credentials",
    ".pgpass",
    ".my.cnf",
    ".npmrc",
    ".pypirc",
    ".boto",
    ".s3cfg",
    ".vault-token",
    ".htpasswd",
    ".envrc",
    ".env",
    "auth.json",
    "token",
    "token.json",
    "tokens.json",
    "hosts.yml",
    "tailscaled.state",
    "environ",
];

/// Files that hold credentials or private keys, by the end of their name (lowercase).
const SECRET_ENDINGS: [&str; 16] = [
    ".pem",
    ".key",
    ".p12",
    ".pfx",
    ".jks",
    ".keystore",
    ".ppk",
    ".kdbx",
    ".gpg",
    ".env",
    "_key",
    "-key",
    "_token",
    "-token",
    ".token",
    ".secret",
];

/// Files that hold credentials or private keys, by a part of their name (lowercase).
const SECRET_PARTS: [&str; 6] = ["credential", "secret", "privkey", "private_key", "private-key", "privatekey"];

/// The names of SSH's private keys (their `.pub` is public).
const SSH_KEYS: [&str; 6] = ["id_rsa", "id_dsa", "id_ecdsa", "id_ed25519", "id_xmss", "ssh_host_"];

/// What, in `/proc/<process>/`, is that process's own: its environment, memory, open files, root and working folder.
const PROCESS_PRIVATE: [&str; 9] = ["environ", "mem", "fd", "fdinfo", "map_files", "root", "cwd", "pagemap", "auxv"];

/// The system's files of passwords and its programs' secret state, whole.
const SYSTEM_SECRETS: [&str; 9] = [
    "/etc/shadow",
    "/etc/gshadow",
    "/etc/shadow-",
    "/etc/gshadow-",
    "/etc/security/opasswd",
    "/etc/wireguard",
    "/etc/ssl/private",
    "/var/lib/tailscale",
    "/proc/kcore",
];

/// Why the file or folder `path` is never read, if it is not: from its place and its name alone (see the module's
/// notes). `path` is absolute; it is checked as given and, by the caller, with its links resolved.
pub fn secret_path(path: &Path) -> Option<&'static str> {
    if SYSTEM_SECRETS.iter().any(|s| path.starts_with(s)) {
        return Some("is where the system keeps passwords or keys");
    }
    let parts: Vec<String> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    if parts.first().is_some_and(|p| p == "proc") {
        // `/proc/<process>/…`, `/proc/self/…`, and the same for a process's threads (`task/<thread>/…`).
        let private = parts.iter().skip(2).any(|p| PROCESS_PRIVATE.contains(&p.as_str()));
        if private && parts.len() > 2 {
            return Some("is a process's own environment, memory or files");
        }
        return None;
    }
    if parts.iter().any(|p| PRIVATE_FOLDERS.contains(&p.as_str())) {
        return Some("is in a folder that holds keys, passwords or sign-ins");
    }
    // `~/.config/gh` (GitHub's sign-in) and `~/.config/rclone` (remotes' passwords).
    if parts.windows(2).any(|w| w[0] == ".config" && matches!(w[1].as_str(), "gh" | "rclone" | "hub")) {
        return Some("is in a folder that holds keys, passwords or sign-ins");
    }
    let name = parts.last().map(|n| n.to_lowercase()).unwrap_or_default();
    if name.is_empty() {
        return None;
    }
    let public = name.ends_with(".pub");
    if SSH_KEYS.iter().any(|k| name.starts_with(k)) && !public {
        return Some("is a private key");
    }
    if name.starts_with(".env.") || SECRET_NAMES.contains(&name.as_str()) {
        return Some("is a file of credentials or secrets");
    }
    if !public && (SECRET_ENDINGS.iter().any(|e| name.ends_with(e)) || SECRET_PARTS.iter().any(|p| name.contains(p))) {
        return Some("is a file of credentials, secrets or keys");
    }
    None
}

/// Whether `text` (the beginning of a file) holds a private key.
pub fn holds_private_key(text: &[u8]) -> bool {
    const SIGNS: [&[u8]; 2] = [b"PRIVATE KEY-----", b"PRIVATE KEY BLOCK-----"];
    SIGNS.iter().any(|sign| text.windows(sign.len()).any(|w| w == *sign))
}

/// What `grep` is told to leave out as it searches folders: the files and folders `secret_path` refuses, by name, and
/// the folders named in `folders` (the workspace's own and its backups', by their names) and `proc`.
pub fn grep_exclusions(folders: &[PathBuf]) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for folder in PRIVATE_FOLDERS.iter().copied().chain(["proc", "gh", "rclone", "wireguard", "tailscale"]) {
        found.push(format!("--exclude-dir={folder}"));
    }
    for folder in folders {
        if let Some(name) = folder.file_name() {
            found.push(format!("--exclude-dir={}", name.to_string_lossy()));
        }
    }
    let mut files: Vec<String> = SECRET_NAMES.iter().map(|n| (*n).to_owned()).collect();
    files.extend([".env.*".to_owned(), "shadow*".to_owned(), "gshadow*".to_owned()]);
    files.extend(SECRET_ENDINGS.iter().map(|e| format!("*{e}")));
    files.extend(SECRET_PARTS.iter().map(|p| format!("*{p}*")));
    files.extend(SSH_KEYS.iter().map(|k| format!("{k}*")));
    found.extend(files.into_iter().map(|f| format!("--exclude={f}")));
    found
}

// ---------------------------------------------------------------------------------------------------------------------
// Hiding values.

/// `text` with its likely secrets hidden (see the module's notes).
pub fn redact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    // Inside a private key's body (its lines, or grep's with them, hidden until its end, or a line that is not one).
    let mut in_key = false;
    for line in text.split_inclusive('\n') {
        if in_key {
            if line.contains("-----END") {
                in_key = false;
                out.push_str(line);
                continue;
            }
            if key_line(line) {
                continue;
            }
            in_key = false;
        }
        if line.contains("-----BEGIN") && line.contains("PRIVATE KEY") {
            in_key = !line.contains("-----END");
            out.push_str(line.trim_end_matches('\n'));
            out.push_str(&format!("\n{REDACTED}\n"));
            continue;
        }
        out.push_str(&redact_line(line));
    }
    out
}

/// Whether one line (without its end) holds what is surely a secret: what the scan before a channel's code is
/// published refuses (see `mirror`). Stricter than `redact`, which hides whatever might be one (source code names its
/// keys and tokens on every other line): a private key's start, a token's shape, a password in an address, what follows
/// `Authorization:` or `Bearer`, and the value of a setting named as secret only when the value itself looks like one
/// (a literal of 16 characters or more, letters and digits mixed, in a token's alphabet: never an expression, a
/// variable or a word).
pub fn looks_secret(line: &str) -> bool {
    if line.contains("-----BEGIN") && line.contains("PRIVATE KEY") {
        return true;
    }
    if hide_authorization(&hide_tokens(&hide_address_passwords(line))) != line {
        return true;
    }
    let named = hide_named_values(line);
    named != line && hidden_values(line, &named).into_iter().any(random_looking)
}

/// The values `redacted` (`line` with values hidden) hid, in order.
fn hidden_values<'a>(line: &'a str, redacted: &str) -> Vec<&'a str> {
    let pieces: Vec<&str> = redacted.split(REDACTED).collect();
    let mut values = Vec::new();
    let mut at = pieces[0].len().min(line.len());
    for (i, next) in pieces.iter().enumerate().skip(1) {
        let last = i == pieces.len() - 1;
        let end = if next.is_empty() && last {
            line.len()
        } else if next.is_empty() {
            at
        } else {
            match line.get(at..).and_then(|rest| rest.find(next)) {
                Some(found) => at + found,
                None => break,
            }
        };
        values.push(&line[at..end]);
        at = (end + next.len()).min(line.len());
    }
    values
}

/// Whether a value looks like a secret itself: 16 characters or more once unquoted, letters and digits mixed, only
/// those of tokens and encodings (so never an expression, a variable's use, a path with spaces, or words).
fn random_looking(value: &str) -> bool {
    let value = value.trim().trim_matches(['"', '\'', '`']);
    value.chars().count() >= 16
        && value.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '_' | '-' | '.' | '~'))
        && value.chars().any(|c| c.is_ascii_alphabetic())
        && value.chars().any(|c| c.is_ascii_digit())
}

/// Whether `line` may be a line of a private key's body: base64 alone (after grep's `file:line:` if any), blank, or
/// one of its headers.
fn key_line(line: &str) -> bool {
    let line = line.trim_end();
    let body = line.rsplit(':').next().unwrap_or(line).trim();
    line.contains("Proc-Type:")
        || line.contains("DEK-Info:")
        || body.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '='))
}

/// Whether `line` (after grep's `file:line:` if any) is one long run of base64 mixing capitals, small letters and
/// digits: a key's or a certificate's body, or some other secret encoded.
fn encoded_line(line: &str) -> bool {
    let line = line.trim_end();
    let body = line.rsplit(':').next().unwrap_or(line).trim();
    body.len() >= 60
        && body.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '='))
        && body.chars().any(|c| c.is_ascii_uppercase())
        && body.chars().any(|c| c.is_ascii_lowercase())
        && body.chars().any(|c| c.is_ascii_digit())
}

/// Whether a variable's or setting's name says its value is secret.
pub fn secret_name(name: &str) -> bool {
    let upper = name.to_uppercase();
    const PARTS: [&str; 11] = [
        "TOKEN",
        "SECRET",
        "PASSWORD",
        "PASSWD",
        "PASSPHRASE",
        "CREDENTIAL",
        "PRIVATE",
        "KEY",
        "COOKIE",
        "AUTHORIZATION",
        "APIKEY",
    ];
    const WORDS: [&str; 4] = ["AUTH", "PASS", "PW", "DSN"];
    PARTS.iter().any(|p| upper.contains(p)) || upper.split(['_', '-', '.']).any(|w| WORDS.contains(&w))
}

/// The prefixes of common tokens, each with the least number of characters after it.
const TOKEN_PREFIXES: [(&str, usize); 20] = [
    ("sk-", 16),
    ("sk_live_", 12),
    ("sk_test_", 12),
    ("rk_live_", 12),
    ("ghp_", 20),
    ("gho_", 20),
    ("ghu_", 20),
    ("ghs_", 20),
    ("ghr_", 20),
    ("github_pat_", 20),
    ("glpat-", 16),
    ("xoxb-", 10),
    ("xoxp-", 10),
    ("xoxa-", 10),
    ("xoxr-", 10),
    ("xoxs-", 10),
    ("xapp-", 10),
    ("tskey-", 10),
    ("hf_", 20),
    ("npm_", 20),
];

/// Characters a token is made of.
fn token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-')
}

/// Characters a variable's or setting's name is made of.
fn name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')
}

/// Where a value ends, in `rest` (it starts there): a quoted value at its closing quote, else at a space or a sign
/// that ends a value. Answers the value's length in bytes, its quotes included.
fn value_end(rest: &str) -> usize {
    let mut chars = rest.char_indices();
    match chars.next() {
        Some((_, quote @ ('"' | '\''))) => {
            for (at, c) in chars {
                if c == quote {
                    return at + 1;
                }
            }
            rest.len()
        }
        _ => {
            // (What is hidden already is one piece.)
            let mut at = 0;
            while let Some(c) = rest[at..].chars().next() {
                if rest[at..].starts_with(REDACTED) {
                    at += REDACTED.len();
                    continue;
                }
                if c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | '&' | ')' | ']' | '}' | '<' | '>') {
                    break;
                }
                at += c.len_utf8();
            }
            at
        }
    }
}

/// One line with its likely secrets hidden (a private key's body aside, see `redact`).
fn redact_line(line: &str) -> String {
    if encoded_line(line) {
        let body = line.trim_end().rsplit(':').next().unwrap_or(line).trim();
        let kept = &line[..line.find(body).unwrap_or(0)];
        let end = if line.ends_with('\n') { "\n" } else { "" };
        return format!("{kept}{REDACTED}{end}");
    }
    let line = hide_address_passwords(line);
    let line = hide_tokens(&line);
    let line = hide_authorization(&line);
    hide_named_values(&line)
}

/// `scheme://user:password@host` → `scheme://user:[redacted]@host`.
fn hide_address_passwords(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(at) = rest.find("://") {
        let (before, after) = rest.split_at(at + 3);
        out.push_str(before);
        let end = after.find(|c: char| c.is_whitespace() || matches!(c, '/' | '"' | '\'' | '>' | ')')).unwrap_or(after.len());
        let authority = &after[..end];
        match authority.rfind('@').and_then(|a| authority[..a].find(':').map(|c| (c, a))) {
            Some((colon, at)) if at > colon + 1 => {
                out.push_str(&authority[..=colon]);
                out.push_str(REDACTED);
                out.push_str(&authority[at..]);
            }
            _ => out.push_str(authority),
        }
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

/// Strings shaped like common tokens (their prefix kept), JWTs and AWS's and Google's keys.
fn hide_tokens(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut String| {
        out.push_str(&hidden_token(word));
        word.clear();
    };
    for c in line.chars() {
        if token_char(c) || c == '.' {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            out.push(c);
        }
    }
    flush(&mut word, &mut out);
    out
}

/// A word, hidden if it is a token (see `hide_tokens`).
fn hidden_token(word: &str) -> String {
    // (A token ends a sentence with a full stop as well: it is kept outside.)
    let (body, dots) = word.split_at(word.trim_end_matches('.').len());
    for (prefix, least) in TOKEN_PREFIXES {
        if let Some(rest) = body.strip_prefix(prefix)
            && rest.len() >= least
            && rest.chars().all(token_char)
            && rest.chars().any(|c| c.is_ascii_digit())
        {
            return format!("{prefix}{REDACTED}{dots}");
        }
    }
    let upper_digits = |s: &str| s.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
    if body.len() == 20 && (body.starts_with("AKIA") || body.starts_with("ASIA")) && upper_digits(body) {
        return format!("{}{REDACTED}{dots}", &body[..4]);
    }
    if body.len() == 39 && body.starts_with("AIza") && body.chars().all(token_char) {
        return format!("AIza{REDACTED}{dots}");
    }
    // A JWT: three parts in base64url, the first a JSON object's beginning.
    let parts: Vec<&str> = body.split('.').collect();
    if parts.len() == 3 && parts[0].starts_with("eyJ") && parts.iter().all(|p| p.len() >= 10 && p.chars().all(token_char)) {
        return format!("{REDACTED}{dots}");
    }
    word.to_owned()
}

/// What follows `Authorization:` (to the end of its value) or `Bearer `/`Basic ` (a long word).
fn hide_authorization(line: &str) -> String {
    let lower = line.to_lowercase();
    // (Lowercasing keeps the byte positions of ASCII words.)
    if lower.len() != line.len() {
        return line.to_owned();
    }
    let mut out = String::with_capacity(line.len());
    let mut at = 0;
    while at < line.len() {
        let next = ["authorization:", "bearer ", "basic "]
            .iter()
            .filter_map(|sign| lower[at..].find(sign).map(|found| (at + found, sign.len())))
            .min_by_key(|(found, _)| *found);
        let Some((found, sign)) = next else { break };
        let start = found + sign;
        out.push_str(&line[at..start]);
        let spaces = line[start..].len() - line[start..].trim_start().len();
        let value_at = start + spaces;
        let rest = &line[value_at..];
        let len = if lower[found..].starts_with("authorization:") {
            // The whole value, its scheme too (`Bearer …`), to the line's end or its closing quote.
            rest.find(['"', '\'', '\n', '\r']).unwrap_or(rest.len())
        } else {
            let word = rest.find(|c: char| !(token_char(c) || matches!(c, '.' | '+' | '/' | '=' | '~'))).unwrap_or(rest.len());
            if word >= 16 { word } else { 0 }
        };
        out.push_str(&line[start..value_at]);
        if len > 0 && !rest[..len].trim().is_empty() {
            out.push_str(REDACTED);
        }
        // (An unhidden short word is copied as it is.)
        if len == 0 {
            at = value_at;
            continue;
        }
        at = value_at + len;
    }
    out.push_str(&line[at.min(line.len())..]);
    out
}

/// The values of variables and settings whose names say they are secret (see the module's notes).
fn hide_named_values(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut at = 0;
    let bytes = line.as_bytes();
    // Where the line's first word starts (after its indentation, a list's dash, `export ` or the like).
    let first = line.len() - line.trim_start().len();
    while at < line.len() {
        let c = line[at..].chars().next().unwrap_or(' ');
        // A name starts here when the character before is not part of one.
        let starts = name_char(c) && (at == 0 || !name_char(line[..at].chars().next_back().unwrap_or(' ')));
        if !starts {
            out.push(c);
            at += c.len_utf8();
            continue;
        }
        let len = line[at..].find(|c: char| !name_char(c)).unwrap_or(line.len() - at);
        let raw = &line[at..at + len];
        let name = raw.trim_start_matches(['-', '.']);
        let end = at + len;
        out.push_str(raw);
        at = end;
        if name.is_empty() || !secret_name(name) || name.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let quoted = at > raw.len() && matches!(bytes.get(end - raw.len() - 1), Some(b'"' | b'\'')) && {
            matches!(bytes.get(end), Some(b'"' | b'\''))
        };
        let capitals = name.chars().any(|c| c.is_ascii_uppercase()) && !name.chars().any(|c| c.is_ascii_lowercase());
        let leads = end - raw.len() == first
            || line[..end - raw.len()].trim_end().ends_with(['-', ':', '{', ',', '['])
            || line[first..end - raw.len()].trim() == "export";
        let flag = raw.starts_with('-');
        // What comes between the name and its value: a closing quote, spaces, then `=` or `:`, then spaces.
        let mut sep = end;
        if quoted {
            sep += 1;
        }
        let gap = line[sep..].len() - line[sep..].trim_start_matches([' ', '\t']).len();
        let after_gap = sep + gap;
        let sign = line[after_gap..].chars().next();
        let tight = gap == 0 && !quoted;
        let value_start = match sign {
            Some('=') if tight || capitals || quoted || leads || flag => Some(after_gap + 1),
            Some(':') if !line[after_gap..].starts_with("::") && (capitals || quoted || leads) => Some(after_gap + 1),
            // `--password hunter2`, as a command line has it.
            Some(c) if flag && gap > 0 && c != '-' && c != '=' && c != ':' => Some(after_gap),
            _ => None,
        };
        let Some(value_start) = value_start else { continue };
        let spaces = line[value_start..].len() - line[value_start..].trim_start_matches([' ', '\t']).len();
        let value_at = value_start + spaces;
        let value_len = value_end(&line[value_at..]);
        let value = &line[value_at..value_at + value_len];
        let empty = value.trim_matches(['"', '\'']).is_empty() || value.contains(REDACTED);
        out.push_str(&line[end..value_at]);
        if !empty && value_len > 0 {
            match value.chars().next() {
                Some(q @ ('"' | '\'')) => {
                    out.push(q);
                    out.push_str(REDACTED);
                    if value.len() > 1 && value.ends_with(q) {
                        out.push(q);
                    }
                }
                _ => out.push_str(REDACTED),
            }
        } else {
            out.push_str(value);
        }
        at = value_at + value_len;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(path: &str) -> bool {
        secret_path(Path::new(path)).is_some()
    }

    #[test]
    fn files_that_hold_secrets_are_refused() {
        for path in [
            "/home/sam/.ssh/id_ed25519",
            "/home/sam/.claude/.credentials.json",
            "/home/sam/.claude/projects/-home-sam/talk.jsonl",
            "/home/sam/.bash_history",
            "/home/sam/.zsh_history",
            "/home/sam/.ssh/config",
            "/home/sam/.ssh",
            "/root/.gnupg/private-keys-v1.d/x",
            "/home/sam/.config/gh/hosts.yml",
            "/home/sam/.config/gcloud/credentials.db",
            "/home/sam/.config/some/app/credentials.json",
            "/home/sam/.claude/.credentials.json",
            "/home/sam/.aws/credentials",
            "/home/sam/.docker/config.json",
            "/srv/site/.env",
            "/srv/site/.env.production",
            "/srv/site/prod.env",
            "/srv/site/.envrc",
            "/home/sam/.netrc",
            "/home/sam/.git-credentials",
            "/home/sam/.pgpass",
            "/etc/shadow",
            "/etc/gshadow",
            "/etc/ssl/private/site.pem",
            "/etc/letsencrypt/live/site/privkey.pem",
            "/etc/ssh/ssh_host_ed25519_key",
            "/srv/certs/server.key",
            "/srv/certs/bundle.p12",
            "/home/sam/keys/deploy_key",
            "/home/sam/keys/signing-key",
            "/home/sam/id_rsa",
            "/srv/app/client_secret.json",
            "/srv/app/secrets.yaml",
            "/proc/self/environ",
            "/proc/1234/environ",
            "/proc/1234/task/1235/environ",
            "/proc/1234/root/etc/hostname",
            "/proc/1234/fd/3",
            "/proc/1234/cwd",
            "/proc/1234/mem",
            "/proc/kcore",
            "/etc/wireguard/wg0.conf",
            "/var/lib/tailscale/tailscaled.state",
            "/srv/app/.vault-token",
        ] {
            assert!(refused(path), "{path} is refused");
        }
        for path in [
            "/home/sam/.ssh.txt",
            "/home/sam/.ssh_notes/readme",
            "/etc/ssh/ssh_host_ed25519_key.pub",
            "/home/sam/id_rsa.pub",
            "/etc/hostname",
            "/etc/passwd",
            "/var/log/syslog",
            "/proc/meminfo",
            "/proc/1234/status",
            "/proc/1234/cmdline",
            "/proc/self/status",
            "/srv/models/tokenizer.json",
            "/srv/code/src/id_map.rs",
            "/srv/code/src/keyboard.rs",
            "/srv/code/README.md",
            "/home/sam/.config/app/settings.toml",
            "/home/sam/environment.md",
            "/",
        ] {
            assert!(!refused(path), "{path} is read");
        }
    }

    #[test]
    fn a_private_key_is_found_by_what_it_holds() {
        assert!(holds_private_key(b"x\n-----BEGIN OPENSSH PRIVATE KEY-----\nb3Bl\n"));
        assert!(holds_private_key(b"-----BEGIN RSA PRIVATE KEY-----"));
        assert!(holds_private_key(b"-----BEGIN PGP PRIVATE KEY BLOCK-----"));
        assert!(!holds_private_key(b"-----BEGIN CERTIFICATE-----\nMIIB\n"));
        assert!(!holds_private_key(b"ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI sam@laptop"));
    }

    #[test]
    fn grep_leaves_out_what_is_refused() {
        let excluded = grep_exclusions(&[PathBuf::from("/home/sam/polybius-data"), PathBuf::from("/srv/backups")]);
        for wanted in [
            "--exclude-dir=.ssh",
            "--exclude-dir=.gnupg",
            "--exclude-dir=proc",
            "--exclude-dir=polybius-data",
            "--exclude-dir=backups",
            "--exclude=*.pem",
            "--exclude=*.key",
            "--exclude=.env",
            "--exclude=.env.*",
            "--exclude=*credential*",
            "--exclude=id_rsa*",
            "--exclude=environ",
            "--exclude=shadow*",
        ] {
            assert!(excluded.iter().any(|e| e == wanted), "{wanted}");
        }
    }

    #[test]
    fn secret_names_are_known() {
        for name in [
            "GITHUB_TOKEN",
            "API_KEY",
            "apiKey",
            "AWS_SECRET_ACCESS_KEY",
            "DB_PASSWORD",
            "PGPASSWORD",
            "DB_PASS",
            "SMTP_PW",
            "SENTRY_DSN",
            "X_AUTH",
            "client_secret",
            "PrivateKey",
            "session-cookie",
            "Authorization",
        ] {
            assert!(secret_name(name), "{name}");
        }
        for name in ["PATH", "HOME", "GIT_AUTHOR_NAME", "PASSTHROUGH", "LANG", "USER", "XDG_RUNTIME_DIR", "PWD"] {
            assert!(!secret_name(name), "{name}");
        }
    }

    #[test]
    fn named_values_are_hidden_with_their_names_kept() {
        let cases = [
            ("GITHUB_TOKEN=ghx123abc", "GITHUB_TOKEN=[redacted]"),
            ("export API_KEY=\"abc def\"", "export API_KEY=\"[redacted]\""),
            (
                "Environment=PATH=/usr/bin DB_PASSWORD=hunter2 MODE=fast",
                "Environment=PATH=/usr/bin DB_PASSWORD=[redacted] MODE=fast",
            ),
            ("password: hunter2", "password: [redacted]"),
            ("  token = \"abc\"", "  token = \"[redacted]\""),
            ("{\"api_key\": \"abc123\", \"name\": \"x\"}", "{\"api_key\": \"[redacted]\", \"name\": \"x\"}"),
            ("\"Env\": [\"SECRET_KEY=xyz\", \"PATH=/bin\"]", "\"Env\": [\"SECRET_KEY=[redacted]\", \"PATH=/bin\"]"),
            ("run --password=hunter2 --verbose", "run --password=[redacted] --verbose"),
            ("run --token abc123 --verbose", "run --token [redacted] --verbose"),
            ("https://x.test/?a=1&access_token=abc&b=2", "https://x.test/?a=1&access_token=[redacted]&b=2"),
            ("- AUTH: abc", "- AUTH: [redacted]"),
        ];
        for (given, hidden) in cases {
            assert_eq!(redact(given), hidden, "{given}");
        }
        // Code keeps its names and what they are set to; prose keeps its words; empty values stay empty.
        for kept in [
            "    let key = compute();",
            "fn token(&self) -> Token {",
            "The key was not found.",
            "PASSWORD=",
            "PATH=/usr/bin:/bin",
            "GIT_AUTHOR_NAME=Sam",
            "use crate::keys::Keyring;",
            "match key {",
        ] {
            assert_eq!(redact(kept), kept, "{kept}");
        }
    }

    #[test]
    fn token_shapes_and_authorizations_are_hidden() {
        let cases = [
            ("key sk-ant-api03-abcDEF1234567890xyz here", "key sk-[redacted] here"),
            ("ghp_abcdefghijklmnopqrstuvwxyz0123456789", "ghp_[redacted]"),
            ("github_pat_11ABCDEFG0123456789_abcdefghijklmnop", "github_pat_[redacted]"),
            ("slack xoxb-1234567890-abcdefghij.", "slack xoxb-[redacted]."),
            ("auth key tskey-auth-k123456789abcdef", "auth key tskey-[redacted]"),
            ("AKIAABCDEFGHIJKLMNOP", "AKIA[redacted]"),
            (
                "jwt eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U ok",
                "jwt [redacted] ok",
            ),
            ("Authorization: Bearer abc.def.ghi", "Authorization: [redacted]"),
            ("-H 'Authorization: token abc'", "-H 'Authorization: [redacted]'"),
            ("curl -H Bearer abcdefghijklmnop1234", "curl -H Bearer [redacted]"),
            ("git clone https://sam:hunter2@example.com/x.git", "git clone https://sam:[redacted]@example.com/x.git"),
            ("postgres://app:pw%40x@db:5432/app", "postgres://app:[redacted]@db:5432/app"),
            ("GITHUB_TOKEN=ghp_abcdefghijklmnopqrstuvwxyz0123456789 x", "GITHUB_TOKEN=ghp_[redacted] x"),
            ("data:MIIEowIBAAKCAQEAu1SU1LfVLPHCozMxH2Mo4lgOEePzNm0tRgeLezV1ffOl9nYv0oAB2", "data:[redacted]"),
        ];
        for (given, hidden) in cases {
            assert_eq!(redact(given), hidden, "{given}");
        }
        for kept in [
            "sk-learn is a library",
            "https://example.com/path",
            "ssh://git@example.com/x.git",
            "the basic idea",
            "a bearer bond",
            "commit 4b825dc642cb6eb9a060e54bf8d69288fbee4904",
        ] {
            assert_eq!(redact(kept), kept, "{kept}");
        }
    }

    #[test]
    fn a_private_keys_body_is_hidden() {
        let shown = redact(
            "before\n-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXk\nAAAA\n-----END OPENSSH PRIVATE KEY-----\nafter\n",
        );
        assert_eq!(
            shown,
            "before\n-----BEGIN OPENSSH PRIVATE KEY-----\n[redacted]\n-----END OPENSSH PRIVATE KEY-----\nafter\n"
        );
        // grep's lines carry the file's name, which changes nothing.
        let grepped = redact("/srv/a:-----BEGIN RSA PRIVATE KEY-----\n/srv/a:MIIEow\n/srv/a:-----END RSA PRIVATE KEY-----\n");
        assert!(!grepped.contains("MIIEow"), "{grepped}");
        // A key cut short (grep matched its first line only) hides nothing after it but its own lines.
        let cut = redact(
            "/srv/a:2:-----BEGIN RSA PRIVATE KEY-----\n/srv/a:3:MIIEow+/x=\n/srv/b:1:password = x\n/srv/c:4:hello there\n",
        );
        assert_eq!(
            cut,
            "/srv/a:2:-----BEGIN RSA PRIVATE KEY-----\n[redacted]\n/srv/b:1:password = [redacted]\n/srv/c:4:hello there\n"
        );
    }
    #[test]
    fn a_scan_takes_only_what_is_surely_a_secret() {
        for secret in [
            "-----BEGIN OPENSSH PRIVATE KEY-----",
            "export GITHUB_TOKEN=ghp_abcdefghijklmnopqrstuvwxyz0123456789",
            "url = \"https://ada:hunter2@example.com/x\"",
            "Authorization: Bearer abcdefghijklmnopqrstuvwxyz012345",
            "API_KEY=\"q8Zt2LmN4pXr7VbK9sQw\"",
            "  \"secret\": \"0123456789abcdef0123\",",
        ] {
            assert!(looks_secret(secret), "{secret}");
        }
        for code in [
            "  key-duplicates: {}",
            "cookie = \"0.18\"",
            "          GITHUB_TOKEN: ${{ secrets.GITHUB_TOKEN }}",
            "\t--pkb-key: rgb(var(--surface));",
            "\t\"Keyboard\": \"Clavier\",",
            "\t\t\t\tconst KEYBOARD_MS = 1000",
            "    tokens: Option<u64>,",
            "    Ok(Json(ContextWindow { tokens: setting(&state, agent.id).await }))",
            "let key = compute();",
            "PASSWORD=",
        ] {
            assert!(!looks_secret(code), "{code}");
        }
    }
}
