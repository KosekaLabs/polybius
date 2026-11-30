//! A team's own words stay out of Polybius's code: the words in the repository's `.internal-words` (a file its
//! published copy leaves out, see `.internal`) and in `POLYBIUS_INTERNAL_WORDS` (separated by commas) are in no file of
//! its crates or its tools, as a whole word, whatever its case. Where neither is given (in a copy of the published code),
//! the texts given to every installation are still checked for what would name a team anywhere (see `conduct`'s tests).

use std::path::{Path, PathBuf};

/// The repository's top folder.
fn top() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The internal words given, in lowercase, each once.
pub fn words() -> Vec<String> {
    let file = std::fs::read_to_string(top().join(".internal-words")).unwrap_or_default();
    let given = std::env::var("POLYBIUS_INTERNAL_WORDS").unwrap_or_default();
    let mut words: Vec<String> = Vec::new();
    for word in file.lines().filter(|l| !l.trim_start().starts_with('#')).chain(given.split(',')) {
        let word = word.trim().to_lowercase();
        if !word.is_empty() && !words.contains(&word) {
            words.push(word);
        }
    }
    words
}

/// Whether `word` (in lowercase) is in `lower` (a text in lowercase) as a whole word.
pub fn holds(lower: &str, word: &str) -> bool {
    let wordish = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    lower
        .match_indices(word)
        .any(|(at, _)| !wordish(lower[..at].chars().next_back()) && !wordish(lower[at + word.len()..].chars().next()))
}

/// Third-party code kept as it came (bundles and their fonts): not Polybius's own words.
const VENDORED: [&str; 2] = ["crates/web/public/whiteboard/", "crates/web/public/vendor/"];

#[test]
fn the_code_holds_no_internal_word() {
    let words = words();
    if words.is_empty() {
        return;
    }
    let listed = std::process::Command::new("git").arg("-C").arg(top()).args(["ls-files", "-z", "crates", "tools"]).output();
    let Ok(listed) = listed.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()) else {
        eprintln!("git could not list the files: not checked");
        return;
    };
    let mut found = Vec::new();
    for path in listed.split('\0').filter(|p| !p.is_empty() && !VENDORED.iter().any(|v| p.starts_with(v))) {
        let Ok(content) = std::fs::read(top().join(path)) else { continue };
        if content.iter().take(8000).any(|b| *b == 0) {
            continue;
        }
        let text = String::from_utf8_lossy(&content).to_lowercase();
        for (n, line) in text.lines().enumerate() {
            found.extend(words.iter().filter(|w| holds(line, w)).map(|w| format!("{path}:{}: {w}", n + 1)));
        }
        found.extend(words.iter().filter(|w| holds(&path.to_lowercase(), w)).map(|w| format!("{path}: {w} in its name")));
    }
    assert!(found.is_empty(), "internal words in the code:\n{}", found.join("\n"));
}

#[test]
fn words_are_found_whole() {
    assert!(holds("ask atlas.", "atlas") && holds("atlas", "atlas") && holds("/srv/atlas/x", "atlas"));
    assert!(!holds("atlases", "atlas") && !holds("myatlas", "atlas") && !holds("atlas_x", "atlas"));
}
