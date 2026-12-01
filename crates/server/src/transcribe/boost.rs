//! Word boosting: the admins' hints (Settings → Transcription), words and phrases to expect (names, product names,
//! jargon, numbers spoken a certain way), weighed while the decoder chooses each token, since the model takes no
//! prompt. A token that spells on a hint in progress is raised by `BONUS` a character it adds; one that breaks a match
//! loses again what the match had been given, unless a hint was completed by then (Aho-Corasick shallow fusion). The
//! mark that starts a word weighs nothing: every word starts with it, and a lone one (a token of its own) would
//! otherwise be raised wherever a hint could start.
//!
//! - **Spelled as the model writes**, not tokenised: each hint is matched letter by letter, whatever its case, on the
//!   pieces of the tokens chosen (`▁` before each word, as the vocabulary marks a word's start). Any way the decoder
//!   cuts a hint into tokens matches it, and a hint brings as much whichever way it is cut.
//! - **An automaton** of the hints' letters: a trie with its failure links worked out into a full table, so a match
//!   that fails goes on as the longest of its ends that starts a hint (`▁100▁100▁000` still finds `▁100▁000`).
//! - **What each token does** from where the matching stands (the node, and how many of its letters are still owed
//!   back if it fails) is worked out once for each place reached, over the whole vocabulary, as a short list of the
//!   tokens that change something; any other token takes back what is owed and starts over.
//! - **Whether to write at all is the model's**: when the blank (nothing more at this frame) is its likeliest, it is
//!   taken, as without hints; the hints only choose which token is written. A match pending never holds the decoder
//!   back from writing what it hears (which would drop words), nor makes it write the rest of a hint early.
//! - **No hints, no change**: the decoder takes its plain best token, as before.

use std::collections::HashMap;

/// What a letter of a hint, spelled on, raises a token's score by (in the joint's logits, which differ from the
/// log-probabilities the model weighs its tokens by only by the same amount for every token). Measured (2026-12-01):
/// on a French interview where the model misheard spoken numbers, hints of them changed nothing at 1, and brought
/// some back from 1.25 (`entre 50 000` for `entre 50%`); with a dozen hints unrelated to what was said, FLEURS (20
/// clips in French and in English) lost nothing at 1.25 (6.7 % WER in French against 6.9 % with none, 6.4 % in
/// English, as with none), and got worse at 1.5 (7.1 and 6.6 %: a word that begins like a hint written for the one
/// said, `poissons` for `boissons`).
pub const BONUS: f32 = 1.25;

/// The mark the vocabulary starts a word with.
const WORD: char = '\u{2581}';

/// Where the matching stands: a node of the automaton, and how many of the letters that led there are owed back if the
/// match fails (none once a hint is completed: those are kept).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct State {
    node: u32,
    owed: u16,
}

/// The hints, made into an automaton over their letters, with the vocabulary's pieces spelled in the same letters.
#[derive(Default)]
pub struct Boost {
    /// The table: for each node and letter, the next node (`width` letters a node; the last letter is any other).
    next: Vec<u32>,
    width: usize,
    /// Each node's weight: the letters of the hint's start it stands for (not counting the marks that start words).
    depth: Vec<u16>,
    /// Which letter is the mark that starts a word (none if no hint has it).
    word: Option<u16>,
    /// Whether a hint ends at the node (itself, or one of its ends).
    ends: Vec<bool>,
    /// Each token's piece, as letters of the table (empty for none).
    pieces: Vec<Vec<u16>>,
    bonus: f32,
}

/// A hint as the model would spell it: lower case, `▁` before each word.
fn spelled(hint: &str) -> Vec<char> {
    hint.split_whitespace().flat_map(|word| std::iter::once(WORD).chain(word.chars().flat_map(char::to_lowercase))).collect()
}

impl Boost {
    /// The automaton of `hints` (empty ones left out) for a model whose tokens' pieces are `vocabulary` (a control token
    /// or a language tag, `<…>`, breaks any match), each letter weighing `bonus`.
    pub fn new(hints: &[String], vocabulary: &[String], bonus: f32) -> Self {
        let hints: Vec<Vec<char>> = hints.iter().map(|h| spelled(h)).filter(|h| !h.is_empty()).collect();
        if hints.is_empty() {
            return Self::default();
        }
        let mut letters: HashMap<char, u16> = HashMap::new();
        for c in hints.iter().flatten() {
            let n = u16::try_from(letters.len()).unwrap_or(u16::MAX);
            letters.entry(*c).or_insert(n);
        }
        let other = u16::try_from(letters.len()).unwrap_or(u16::MAX);
        let width = usize::from(other) + 1;
        // The trie: each node's children by letter (0 is the root, never anyone's child).
        let mut children: Vec<Vec<u32>> = vec![vec![0; width]];
        let (mut depth, mut terminal) = (vec![0_u16], vec![false]);
        for hint in &hints {
            let mut node = 0;
            for c in hint {
                let letter = usize::from(letters[c]);
                if children[node][letter] == 0 {
                    children[node][letter] = u32::try_from(children.len()).unwrap_or(u32::MAX);
                    children.push(vec![0; width]);
                    depth.push(depth[node].saturating_add(u16::from(*c != WORD)));
                    terminal.push(false);
                }
                node = children[node][letter] as usize;
            }
            terminal[node] = true;
        }
        // The full table, breadth first: a letter with no child goes where the node's failure goes with it.
        let nodes = children.len();
        let (mut next, mut fail, mut ends) = (vec![0_u32; nodes * width], vec![0_u32; nodes], terminal.clone());
        let mut queue = std::collections::VecDeque::new();
        for letter in 0..width {
            let child = children[0][letter];
            next[letter] = child;
            if child != 0 {
                queue.push_back(child as usize);
            }
        }
        while let Some(node) = queue.pop_front() {
            ends[node] = terminal[node] || ends[fail[node] as usize];
            for letter in 0..width {
                let child = children[node][letter];
                let fallback = next[fail[node] as usize * width + letter];
                if child == 0 {
                    next[node * width + letter] = fallback;
                } else {
                    next[node * width + letter] = child;
                    fail[child as usize] = fallback;
                    queue.push_back(child as usize);
                }
            }
        }
        let pieces = vocabulary
            .iter()
            .map(|piece| {
                if piece.starts_with('<') && piece.ends_with('>') {
                    return vec![other];
                }
                piece.chars().flat_map(char::to_lowercase).map(|c| letters.get(&c).copied().unwrap_or(other)).collect()
            })
            .collect();
        Self { next, width, depth, word: letters.get(&WORD).copied(), ends, pieces, bonus }
    }

    /// Whether there are no hints.
    pub fn is_empty(&self) -> bool {
        self.next.is_empty()
    }

    /// Where the matching stands after the token `token` from `at`, and the letters it gains (fewer than none when it
    /// takes back what a failed match was given).
    fn walk(&self, mut at: State, token: usize) -> (State, i32) {
        let mut gained = 0;
        for &letter in self.pieces.get(token).map_or(&[][..], Vec::as_slice) {
            let node = self.next[at.node as usize * self.width + usize::from(letter)];
            // (On a child, one more letter is owed, but for a word's mark; on a failure, only those of the end it goes on
            // with stay owed.)
            let owed = (at.owed + u16::from(Some(letter) != self.word)).min(self.depth[node as usize]);
            gained += i32::from(owed) - i32::from(at.owed);
            at = State { node, owed: if self.ends[node as usize] { 0 } else { owed } };
        }
        (at, gained)
    }

    /// What each token does from `at`: the tokens that do something other than take back what is owed and start over,
    /// each with what it adds to its score and where the matching stands after it; and what any other token adds.
    fn from(&self, at: State, blank: usize) -> Moves {
        let otherwise = -self.bonus * f32::from(at.owed);
        let mut listed = Vec::new();
        for token in (0..self.pieces.len()).filter(|t| *t != blank) {
            let (after, gained) = self.walk(at, token);
            #[allow(clippy::cast_precision_loss)]
            let score = self.bonus * gained as f32;
            if after != State::default() || score != otherwise {
                listed.push((token, score, after));
            }
        }
        Moves { otherwise, listed }
    }
}

/// What the tokens do from one place (`Boost::from`).
struct Moves {
    otherwise: f32,
    listed: Vec<(usize, f32, State)>,
}

/// The hints at work in one decoding: where the matching stands, and what each place reached does, worked out once.
pub struct Boosting<'a> {
    boost: &'a Boost,
    blank: usize,
    at: State,
    known: HashMap<State, Moves>,
}

impl<'a> Boosting<'a> {
    pub fn new(boost: &'a Boost, blank: usize) -> Self {
        Self { boost, blank, at: State::default(), known: HashMap::new() }
    }

    /// The token the decoder takes, given the joint's token logits (the blank's among them): the blank if it is the
    /// likeliest, else the best of the others, each raised by what it does to the hints.
    pub fn choose(&mut self, logits: &[f32]) -> usize {
        let best = super::redux::argmax(logits);
        if self.boost.is_empty() || best == self.blank {
            return best;
        }
        let (boost, blank, at) = (self.boost, self.blank, self.at);
        let moves = self.known.entry(at).or_insert_with(|| boost.from(at, blank));
        // (Every token not listed adds `otherwise`, and no listed one less: what the listed add beyond it is all that
        // tells the tokens apart.)
        let mut chosen = (best, logits[best]);
        for &(token, score, _) in &moves.listed {
            let raised = logits.get(token).map_or(f32::NEG_INFINITY, |l| l + score - moves.otherwise);
            if raised > chosen.1 {
                chosen = (token, raised);
            }
        }
        chosen.0
    }

    /// The decoder took `token` (never the blank, which spells nothing and leaves a match as it stands).
    pub fn took(&mut self, token: usize) {
        if self.boost.is_empty() {
            return;
        }
        let (boost, blank, at) = (self.boost, self.blank, self.at);
        let moves = self.known.entry(at).or_insert_with(|| boost.from(at, blank));
        self.at = moves.listed.iter().find(|(t, _, _)| *t == token).map_or(State::default(), |(_, _, after)| *after);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small vocabulary: pieces as the model's (`▁` starts a word), the blank last.
    fn vocabulary() -> Vec<String> {
        ["<unk>", "▁", "1", "0", "5", "6", "▁ans", "▁a", "ns", "▁et", "▁entre", "▁sur", "▁Poly", "bius", "bus", "▁poly", "."]
            .iter()
            .map(|p| (*p).to_owned())
            .chain(std::iter::once(String::new()))
            .collect()
    }

    fn id(piece: &str) -> usize {
        vocabulary().iter().position(|p| p == piece).unwrap()
    }

    /// The letters gained by spelling `pieces` one after another from the start.
    fn spell(boost: &Boost, pieces: &[&str]) -> (State, i32) {
        pieces.iter().fold((State::default(), 0), |(at, total), piece| {
            let (after, gained) = boost.walk(at, id(piece));
            (after, total + gained)
        })
    }

    fn hints(list: &[&str]) -> Boost {
        Boost::new(&list.iter().map(|h| (*h).to_owned()).collect::<Vec<_>>(), &vocabulary(), 1.0)
    }

    #[test]
    fn a_hint_is_spelled_as_the_model_writes_whatever_its_case_and_spaces() {
        assert_eq!(spelled("  Entre 50\u{a0}000 "), "▁entre▁50▁000".chars().collect::<Vec<_>>());
        assert!(spelled(" \n ").is_empty());
        assert!(hints(&[" ", ""]).is_empty());
        assert!(!hints(&["Polybius"]).is_empty());
    }

    #[test]
    fn a_hint_brings_as_much_however_it_is_cut_and_keeps_it_once_whole() {
        let boost = hints(&["Polybius", "100 000"]);
        // Each letter spelled on brings one, in any case, but a word's `▁` none; whole, the match is kept (nothing owed).
        for cut in [&["▁Poly", "bius"][..], &["▁poly", "bius"], &["▁", "1", "0", "0", "▁", "0", "0", "0"]] {
            let (at, gained) = spell(&boost, cut);
            let letters = cut.concat().chars().filter(|c| *c != WORD).count();
            assert_eq!((at.owed, gained), (0, letters as i32), "{cut:?}");
        }
        // Half way, what it was given is owed.
        assert_eq!(spell(&boost, &["▁", "1", "0"]).0.owed, 2);
        assert_eq!(spell(&boost, &["▁"]), (State { node: boost.next[usize::from(boost.word.unwrap())], owed: 0 }, 0));
        // A match broken takes back what it was given: nothing gained in all.
        assert_eq!(spell(&boost, &["▁Poly", "bus"]), (State::default(), 0));
        assert_eq!(spell(&boost, &["▁", "1", "0", "0", "▁ans"]), (State::default(), 0));
        // What has nothing to do with a hint brings nothing.
        assert_eq!(spell(&boost, &["▁et", "▁sur", "."]), (State::default(), 0));
    }

    #[test]
    fn a_match_that_fails_goes_on_with_its_longest_end_that_starts_a_hint() {
        let boost = hints(&["100 000"]);
        // `▁100▁100▁000`: the second `▁100` starts the match again, which then ends whole.
        let (at, gained) = spell(&boost, &["▁", "1", "0", "0", "▁", "1", "0", "0", "▁", "0", "0", "0"]);
        assert_eq!((at.owed, gained), (0, 6));
        // A hint within another: the shorter, ended, is kept even when the longer fails after it.
        let boost = hints(&["entre 50 000 et 60 000", "50 000"]);
        let (at, gained) = spell(&boost, &["▁entre", "▁", "5", "0", "▁", "0", "0", "0", "▁sur"]);
        assert_eq!(at, State::default());
        assert_eq!(gained, 10, "`▁entre▁50▁000` kept once `▁50▁000` ended in it");
    }

    #[test]
    fn the_decoder_takes_a_hinted_token_only_just_less_likely_and_no_hints_change_nothing() {
        let vocabulary = vocabulary();
        let blank = vocabulary.len() - 1;
        let logits = |best: &str, second: &str, margin: f32| {
            let mut l = vec![-10.0_f32; vocabulary.len()];
            l[id(best)] = 0.0;
            l[id(second)] = -margin;
            l
        };
        // No hints: the plain best token, every time, whatever was taken before.
        let none = Boost::default();
        let mut plain = Boosting::new(&none, blank);
        for (best, second) in [("▁ans", "▁"), ("bus", "bius"), ("▁et", ".")] {
            assert_eq!(plain.choose(&logits(best, second, 0.3)), id(best));
            plain.took(id(best));
        }
        // A lone `▁`, which could start the hint, is not favoured over another word.
        let boost = Boost::new(&["100 000".to_owned()], &vocabulary, 1.0);
        let mut boosted = Boosting::new(&boost, blank);
        assert_eq!(boosted.choose(&logits("▁et", "▁", 0.3)), id("▁et"));
        // With the hint, after `▁100`: `▁` (on to `000`) wins over `▁ans` it was a little below, but not over a token
        // far likelier.
        for piece in ["▁", "1", "0", "0"] {
            boosted.took(id(piece));
        }
        assert_eq!(boosted.choose(&logits("▁ans", "▁", 1.5)), id("▁"));
        assert_eq!(boosted.choose(&logits("▁ans", "▁", 8.0)), id("▁ans"));
        // Whether to write is the model's: its likeliest blank is taken even where `▁` would go on with the hint (a pause
        // in the middle of it, which leaves the match as it stands), and a token it would rather write than nothing is
        // never held back for the hint.
        assert_eq!(boosted.choose(&logits(&vocabulary[blank], "▁", 0.5)), blank);
        assert_eq!(boosted.choose(&logits("▁ans", &vocabulary[blank], 0.5)), id("▁ans"));
        // Once the match is broken, it starts over: no token is favoured any more.
        boosted.took(id("▁ans"));
        assert_eq!(boosted.choose(&logits("▁et", ".", 0.3)), id("▁et"));
    }
}
