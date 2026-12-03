//! Searching memories: BM25 over the memories the agent may recall for whom it works (a few thousand at most, so
//! scored in place, with no index kept and nothing heavy run on the server), and the check that a new fact is close to
//! one already kept.
//!
//! Words are what is left between anything that is not a letter or a digit, lowercased; a word of one letter counts
//! only if it is a digit. A document is a memory's key (its parts as words), a skill's line, its text, and the name
//! and handle of whom it is about.

use std::collections::{HashMap, HashSet};

use polybius_protocol::Id;

/// BM25's two settings: how fast a word's weight saturates as it repeats, and how much a long document is held back.
const K1: f64 = 1.2;
const B: f64 = 0.75;

/// The words of a text, in order (repeated ones too).
pub fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .filter(|w| w.chars().count() > 1 || w.chars().all(|c| c.is_ascii_digit()))
        .collect()
}

/// The documents matching `query`, best first, each with its score (only those with a word of the query; among equal
/// scores, the one listed later first, as documents are listed oldest first).
pub fn rank(query: &str, documents: &[(Id, String)]) -> Vec<(Id, f64)> {
    let terms: HashSet<String> = words(query).into_iter().collect();
    if terms.is_empty() || documents.is_empty() {
        return Vec::new();
    }
    let counted: Vec<(Id, HashMap<String, usize>, usize)> = documents
        .iter()
        .map(|(id, text)| {
            let words = words(text);
            let length = words.len();
            let mut counts = HashMap::new();
            for word in words {
                *counts.entry(word).or_insert(0) += 1;
            }
            (*id, counts, length)
        })
        .collect();
    #[allow(clippy::cast_precision_loss)]
    let n = counted.len() as f64;
    #[allow(clippy::cast_precision_loss)]
    let average = (counted.iter().map(|(_, _, l)| *l).sum::<usize>() as f64 / n).max(1.0);
    let idf: HashMap<&String, f64> = terms
        .iter()
        .map(|term| {
            #[allow(clippy::cast_precision_loss)]
            let df = counted.iter().filter(|(_, counts, _)| counts.contains_key(term)).count() as f64;
            (term, (1.0 + (n - df + 0.5) / (df + 0.5)).ln())
        })
        .collect();
    let mut scored: Vec<(usize, Id, f64)> = counted
        .iter()
        .enumerate()
        .filter_map(|(at, (id, counts, length))| {
            #[allow(clippy::cast_precision_loss)]
            let length = *length as f64;
            let score: f64 = terms
                .iter()
                .filter_map(|term| {
                    #[allow(clippy::cast_precision_loss)]
                    let tf = *counts.get(term)? as f64;
                    Some(idf[term] * tf * (K1 + 1.0) / (tf + K1 * (1.0 - B + B * length / average)))
                })
                .sum();
            (score > 0.0).then_some((at, *id, score))
        })
        .collect();
    scored.sort_by(|a, b| b.2.total_cmp(&a.2).then(b.0.cmp(&a.0)));
    scored.into_iter().map(|(_, id, score)| (id, score)).collect()
}

/// How close two texts are, from 0 to 1: the share of the shorter one's words (each counted once) the other has too.
/// None when either has fewer than two words, or they share fewer than two.
pub fn closeness(a: &str, b: &str) -> Option<f64> {
    let a: HashSet<String> = words(a).into_iter().collect();
    let b: HashSet<String> = words(b).into_iter().collect();
    let shared = a.intersection(&b).count();
    if a.len() < 2 || b.len() < 2 || shared < 2 {
        return None;
    }
    #[allow(clippy::cast_precision_loss)]
    Some(shared as f64 / a.len().min(b.len()) as f64)
}

/// How close a new fact must be to one kept for the agent to be asked whether it replaces it.
pub const CLOSE: f64 = 0.6;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::memory;

    #[test]
    fn words_are_lowercase_and_split_on_anything_else() {
        assert_eq!(words("Bo's release.day: v2, Café Paris!"), ["bo", "release", "day", "v2", "café", "paris"]);
        assert_eq!(words("a 7 b"), ["7"], "single letters drop, single digits stay");
    }

    #[test]
    fn bm25_ranks_the_closest_first_and_rare_words_weigh_more() {
        let documents = vec![
            (memory(1), "The release goes out on Fridays, after the review.".to_owned()),
            (memory(2), "Bo prefers French in direct conversations.".to_owned()),
            (memory(3), "The release notes live in CHANGELOG.md; the release branch is v2.".to_owned()),
            (memory(4), "Cy draws the icons; the icons are Solar, linear style.".to_owned()),
            (memory(5), "Lunch is at noon on Fridays.".to_owned()),
        ];
        let ranked = rank("release branch", &documents);
        assert_eq!(ranked.first().map(|r| r.0), Some(memory(3)), "both words, one of them rare");
        assert_eq!(ranked.iter().map(|r| r.0).collect::<Vec<_>>(), [memory(3), memory(1)]);
        // "fridays" is in two documents, "french" in one: the rarer word decides.
        assert_eq!(rank("French Fridays", &documents).first().map(|r| r.0), Some(memory(2)));
        // A word repeated counts, but saturates.
        assert_eq!(rank("icons", &documents).first().map(|r| r.0), Some(memory(4)));
        assert!(rank("nothing matches this", &documents).is_empty());
        assert!(rank("", &documents).is_empty());
    }

    #[test]
    fn equal_scores_put_the_newest_first() {
        let documents = vec![(memory(1), "deploy on Friday".to_owned()), (memory(2), "deploy on Friday".to_owned())];
        assert_eq!(rank("deploy", &documents).iter().map(|r| r.0).collect::<Vec<_>>(), [memory(2), memory(1)]);
    }

    #[test]
    fn close_facts_share_most_of_their_words() {
        let close = closeness("Bo prefers French", "Bo speaks French at work").unwrap();
        assert!(close >= CLOSE, "{close}");
        assert!(closeness("Bo prefers French", "Cy draws the icons").is_none());
        assert!(closeness("French", "Bo prefers French").is_none(), "one word is too little to tell");
    }
}
