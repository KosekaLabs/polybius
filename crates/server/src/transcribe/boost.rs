//! Word boosting: the admins' hints (Settings → Transcription), words and phrases to expect (names, product names,
//! jargon, numbers spoken a certain way), weighed while the decoder chooses each token, since the model takes no
//! prompt (Aho-Corasick shallow fusion). A token is raised by `BONUS` for each letter it adds to a hint in progress,
//! and for at most `HELD` of the letters before it that it keeps in the match: enough for a short hint's close call
//! to go its way, too few for a long hint well under way to outweigh what the model clearly hears. A token that
//! breaks a match counts nothing, and loses nothing either. The mark that starts a hint's first word weighs nothing:
//! every word starts with it, and a lone one (a token of its own) would otherwise be raised wherever a hint could
//! start.
//!
//! - **Spelled as the model writes**, not tokenised: each hint is matched letter by letter, whatever its case, on the
//!   pieces of the tokens chosen (`▁` before each word, as the vocabulary marks a word's start), both composed alike
//!   (Unicode's NFC) and with the apostrophes that look alike (’ ‘ ʼ) as the plain one. Any way the decoder cuts a
//!   hint into tokens matches it, and a hint brings as much whichever way it is cut. A hint holding a character no
//!   piece has is left out: the model could never write it (`unspellable`, which the settings refuse it by).
//! - **Whole words**: a hint is complete only where its last word ends (the next letter starts a word, or is neither
//!   letter nor digit). A token that goes on within the word breaks the match, and brings nothing of the letters it
//!   spelled on it: `Sam` raises neither `same` nor its token, and `50` no third digit after it.
//! - **An automaton** of the hints' letters (only those the vocabulary has, beside one letter for any other character
//!   of a word and one for any other that ends one): a trie with its failure links worked out into a full table, so
//!   a match that fails goes on as the longest of its ends that starts a hint (`▁100▁100▁000` still finds `▁100▁000`).
//! - **What each token does** from where the matching stands (the node, and how many of the letters that led there
//!   were spelled since a hint was last complete) is worked out once for each place reached, over the whole
//!   vocabulary, as a short list of the tokens that do something; any other token starts over, and brings nothing.
//! - **Whether to write at all is the model's**: when the blank (nothing more at this frame) is its likeliest, it is
//!   taken, as without hints; the hints only choose which token is written, so they never drop a word the model
//!   writes.
//! - **No hints, no change**: the decoder takes its plain best token, as before.

use std::collections::{HashMap, HashSet, VecDeque};

use unicode_normalization::UnicodeNormalization;

/// What a letter of a hint, spelled on, raises a token's score by (in the joint's logits, which differ from the
/// log-probabilities the model weighs its tokens by only by the same amount for every token). Measured (2026-12-01,
/// `HELD` at 2): on a French interview where the model misheard spoken numbers, hints of them brought some back at
/// 1.25 and 1.5 (`entre 50 000` for `entre 50%`), and a phrase of them at 2 was also written where it was not said
/// (counting only the letters a token adds, none held, it took 2.5 to bring any back, and a phrase's first word was
/// then written all over); with a dozen hints unrelated to what was said, FLEURS (20 clips in French and in English)
/// lost nothing at 1.25 (6.7 % WER in French against 6.9 % with none, 6.4 % in English, as with none), and got worse
/// at 1.5 (7.1 and 6.6 %: a word that begins like a hint written for the one said, `poissons` for `boissons`).
pub const BONUS: f32 = 1.25;

/// How many letters of a match under way a token that goes on with it counts beside those it adds itself (a token
/// that breaks the match counts none): enough for a short hint's close call to go its way, too few for a long hint
/// well under way to outweigh what the model clearly hears.
const HELD: u16 = 2;

/// The mark the vocabulary starts a word with.
const WORD: char = '\u{2581}';

/// Where the matching stands: a node of the automaton, and how many of the letters that led there were spelled since
/// a hint was last complete (those of a hint complete are its for good; these are owed back if the match fails).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct State {
    node: u32,
    owed: u16,
}

/// The hints, made into an automaton over their letters, with the vocabulary's pieces spelled in the same letters.
#[derive(Default)]
pub struct Boost {
    /// The table: for each node and letter, the next node (`width` letters a node: the hints' own, then any other
    /// character of a word, then any other that ends one).
    next: Vec<u32>,
    width: usize,
    /// Each node's weight: the letters of the hint's start it stands for (not counting the mark that starts it).
    depth: Vec<u16>,
    /// Whether a hint ends at the node (itself, or one of its ends).
    ends: Vec<bool>,
    /// Whether each letter ends the word before it: the mark that starts a word, or any character neither letter nor
    /// digit.
    boundary: Vec<bool>,
    /// Each token's piece, as letters of the table (empty for none).
    pieces: Vec<Vec<u16>>,
    bonus: f32,
    /// How many letters of a match under way a token that goes on with it may count beside its own (`HELD`).
    held: u16,
}

/// Text as hints and pieces are compared: lower case, composed (NFC), its apostrophes the plain one.
fn normal(text: &str) -> String {
    polybius_protocol::clean_hint(text).chars().flat_map(char::to_lowercase).nfc().collect()
}

/// A hint as the model would spell it: `normal`, `▁` before each word.
fn spelled(hint: &str) -> Vec<char> {
    normal(hint).split_whitespace().flat_map(|word| std::iter::once(WORD).chain(word.chars())).collect()
}

/// Whether a piece is a control token or a language tag (`<…>`), which spells nothing and ends any word.
fn control(piece: &str) -> bool {
    piece.starts_with('<') && piece.ends_with('>')
}

/// Whether a character ends the word before it.
fn ends_word(c: char) -> bool {
    c == WORD || !c.is_alphanumeric()
}

/// The characters the model can write: those of its pieces, as `normal` has them.
fn writable(vocabulary: &[String]) -> HashSet<char> {
    vocabulary.iter().filter(|piece| !control(piece)).flat_map(|piece| normal(piece).chars().collect::<Vec<_>>()).collect()
}

/// The first of `hints` that the model whose pieces are `vocabulary` cannot write: one holding a character none of
/// them has (the automaton leaves such a hint out).
pub fn unspellable<'h>(hints: &'h [String], vocabulary: &[String]) -> Option<&'h str> {
    let writable = writable(vocabulary);
    hints.iter().find(|hint| !spelled(hint).iter().all(|c| writable.contains(c))).map(String::as_str)
}

impl Boost {
    /// The automaton of `hints` (empty ones left out, and those the model cannot write) for a model whose tokens'
    /// pieces are `vocabulary`, each letter weighing `bonus`.
    pub fn new(hints: &[String], vocabulary: &[String], bonus: f32) -> Self {
        let writable = writable(vocabulary);
        let hints: Vec<Vec<char>> =
            hints.iter().map(|h| spelled(h)).filter(|h| !h.is_empty() && h.iter().all(|c| writable.contains(c))).collect();
        if hints.is_empty() {
            return Self::default();
        }
        let mut letters: HashMap<char, u16> = HashMap::new();
        for c in hints.iter().flatten() {
            let n = u16::try_from(letters.len()).unwrap_or(u16::MAX);
            letters.entry(*c).or_insert(n);
        }
        let (in_word, ending) = (letters.len(), letters.len() + 1);
        let width = letters.len() + 2;
        let mut boundary = vec![false; width];
        for (c, letter) in &letters {
            boundary[usize::from(*letter)] = ends_word(*c);
        }
        boundary[ending] = true;
        // The trie, straight into the table: each node's row holds its children (0 for none: the root is no one's
        // child), and the rest of it is filled in below.
        let (mut next, mut depth, mut ends) = (vec![0_u32; width], vec![0_u16], vec![false]);
        for hint in &hints {
            let mut node = 0;
            for c in hint {
                let at = node * width + usize::from(letters[c]);
                if next[at] == 0 {
                    next[at] = u32::try_from(depth.len()).unwrap_or(u32::MAX);
                    // (The mark that starts a hint weighs nothing.)
                    depth.push(depth[node].saturating_add(u16::from(node != 0)));
                    ends.push(false);
                    next.resize(next.len() + width, 0);
                }
                node = next[at] as usize;
            }
            ends[node] = true;
        }
        // Breadth first: a letter with no child goes where the node's failure goes with it (each failure, shallower,
        // filled in already).
        let mut fail = vec![0_u32; depth.len()];
        let mut queue: VecDeque<usize> = next[..width].iter().filter(|child| **child != 0).map(|child| *child as usize).collect();
        while let Some(node) = queue.pop_front() {
            let back = fail[node] as usize;
            ends[node] = ends[node] || ends[back];
            for letter in 0..width {
                let fallback = next[back * width + letter];
                let at = node * width + letter;
                match next[at] {
                    0 => next[at] = fallback,
                    child => {
                        fail[child as usize] = fallback;
                        queue.push_back(child as usize);
                    }
                }
            }
        }
        let letter = |c: char| letters.get(&c).copied().map_or(if ends_word(c) { ending } else { in_word }, usize::from);
        let pieces = vocabulary
            .iter()
            .map(|piece| {
                let spelled: Vec<usize> = if control(piece) { vec![ending] } else { normal(piece).chars().map(letter).collect() };
                spelled.into_iter().map(|l| u16::try_from(l).unwrap_or(u16::MAX)).collect()
            })
            .collect();
        Self { next, width, depth, ends, boundary, pieces, bonus, held: HELD }
    }

    /// Whether there are no hints.
    pub fn is_empty(&self) -> bool {
        self.next.is_empty()
    }

    /// Where the matching stands after the token `token` from `at`, the letters it adds itself (those it spells on a
    /// hint that are still part of a match after it, or of a hint it completed), and how many of those spelled before
    /// it it keeps (still owed after it, or kept for good by a hint it completed).
    fn walk(&self, mut at: State, token: usize) -> (State, u16, u16) {
        let (mut own, mut before) = (0_u16, at.owed);
        let (mut own_kept, mut before_kept) = (0_u16, 0_u16);
        for &letter in self.pieces.get(token).map_or(&[][..], Vec::as_slice) {
            let letter = usize::from(letter);
            // A hint complete, its last word ended: what was spelled of it is its for good.
            if self.ends[at.node as usize] && self.boundary[letter] {
                (own_kept, before_kept) = (own_kept + own, before_kept + before);
                (own, before, at.owed) = (0, 0, 0);
            }
            let node = self.next[at.node as usize * self.width + letter];
            // (On a child, one letter more; on a failure, only those of the end it goes on with, which drops the
            // earliest: those before the token first.)
            let owed = (at.owed + 1).min(self.depth[node as usize]);
            if owed > at.owed {
                own += 1;
            } else {
                own = own.min(owed);
                before = owed - own;
            }
            at = State { node, owed };
        }
        (at, own_kept + own, before_kept + before)
    }

    /// What each token does from `at`: the tokens that do something other than start over and bring nothing, each
    /// with what it adds to its score (the letters it adds, and up to `held` of those before it that it keeps) and
    /// where the matching stands after it. (Neither the blank nor a token that spells nothing, which leave the matching
    /// as it stands.)
    fn from(&self, at: State, blank: usize) -> Vec<(usize, f32, State)> {
        (0..self.pieces.len())
            .filter(|token| *token != blank && !self.pieces[*token].is_empty())
            .filter_map(|token| {
                let (after, added, kept) = self.walk(at, token);
                let letters = added + kept.min(self.held);
                (letters > 0 || after != State::default()).then(|| (token, self.bonus * f32::from(letters), after))
            })
            .collect()
    }
}

/// The hints at work in one decoding: where the matching stands, and what each place reached does, worked out once.
pub struct Boosting<'a> {
    boost: &'a Boost,
    blank: usize,
    at: State,
    known: HashMap<State, Vec<(usize, f32, State)>>,
}

impl<'a> Boosting<'a> {
    pub fn new(boost: &'a Boost, blank: usize) -> Self {
        Self { boost, blank, at: State::default(), known: HashMap::new() }
    }

    /// The token the decoder takes, given the joint's token logits (the blank's among them): the blank if it is the
    /// likeliest, else the best of the others, each raised by the letters it adds to a hint.
    pub fn choose(&mut self, logits: &[f32]) -> usize {
        let best = super::redux::argmax(logits);
        if self.boost.is_empty() || best == self.blank {
            return best;
        }
        let (boost, blank, at) = (self.boost, self.blank, self.at);
        let listed = self.known.entry(at).or_insert_with(|| boost.from(at, blank));
        let mut chosen = (best, logits[best]);
        for &(token, score, _) in listed.iter() {
            let raised = logits.get(token).map_or(f32::NEG_INFINITY, |l| l + score);
            if raised > chosen.1 {
                chosen = (token, raised);
            }
        }
        chosen.0
    }

    /// The decoder took `token` (the blank, or a token that spells nothing, leaves a match as it stands).
    pub fn took(&mut self, token: usize) {
        if self.boost.is_empty() || token == self.blank || self.boost.pieces.get(token).is_none_or(Vec::is_empty) {
            return;
        }
        let (boost, blank, at) = (self.boost, self.blank, self.at);
        let listed = self.known.entry(at).or_insert_with(|| boost.from(at, blank));
        self.at = listed.iter().find(|(t, _, _)| *t == token).map_or(State::default(), |(_, _, after)| *after);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small vocabulary: pieces as the model's (`▁` starts a word), one empty (an id the model has no piece for), the
    /// blank last.
    const PIECES: [&str; 31] = [
        "<unk>", "▁", "1", "0", "5", "6", "▁ans", "▁a", "ns", "▁et", "▁entre", "▁sur", "▁Poly", "bius", "bus", "▁poly",
        ".", "", "▁same", "▁Sam", "e", "▁grace", "▁hopper", "▁labs", "▁is", "▁p", "▁l", "'", "homme", "▁cafe\u{301}", "",
    ];

    fn vocabulary() -> Vec<String> {
        PIECES.iter().map(|p| (*p).to_owned()).collect()
    }

    const BLANK: usize = PIECES.len() - 1;

    fn id(piece: &str) -> usize {
        PIECES.iter().position(|p| *p == piece).unwrap()
    }

    /// Where `pieces`, spelled one after another from the start, leave the matching, and the letters each adds.
    fn spell(boost: &Boost, pieces: &[&str]) -> (State, Vec<u16>) {
        pieces.iter().fold((State::default(), Vec::new()), |(at, mut added), piece| {
            let (after, adds, _) = boost.walk(at, id(piece));
            added.push(adds);
            (after, added)
        })
    }

    fn hints(list: &[&str]) -> Boost {
        Boost::new(&list.iter().map(|h| (*h).to_owned()).collect::<Vec<_>>(), &vocabulary(), 1.0)
    }

    /// Logits where `best` is the likeliest token and `second` `margin` below it, the others far below.
    fn logits(best: usize, second: usize, margin: f32) -> Vec<f32> {
        let mut l = vec![-30.0_f32; PIECES.len()];
        l[best] = 0.0;
        l[second] = -margin;
        l
    }

    #[test]
    fn a_hint_is_spelled_as_the_model_writes_whatever_its_case_spaces_accents_and_apostrophes() {
        assert_eq!(spelled("  Entre 50\u{a0}000 "), "▁entre▁50▁000".chars().collect::<Vec<_>>());
        assert_eq!(spelled("L’Homme"), spelled("l'homme"));
        assert_eq!(spelled("Cafe\u{301}"), "▁caf\u{e9}".chars().collect::<Vec<_>>());
        assert!(spelled(" \n ").is_empty());
        assert!(hints(&[" ", ""]).is_empty());
        assert!(!hints(&["Polybius"]).is_empty());
        // Pieces are read the same way: a hint written composed matches a piece decomposed, and ’ matches '.
        let boost = hints(&["Café", "L’homme"]);
        assert_eq!(spell(&boost, &["▁cafe\u{301}"]).1, [4]);
        assert_eq!(spell(&boost, &["▁l", "'", "homme"]).1, [1, 1, 5]);
    }

    #[test]
    fn a_hint_the_model_cannot_write_is_left_out_and_said() {
        let list = |l: &[&str]| l.iter().map(|h| (*h).to_owned()).collect::<Vec<_>>();
        // (No piece has a `z`, nor a `ü`.)
        assert_eq!(unspellable(&list(&["Polybius", "Zoo", "Café"]), &vocabulary()), Some("Zoo"));
        assert_eq!(unspellable(&list(&["Polybius", "Café", "l'homme"]), &vocabulary()), None);
        assert!(hints(&["Zoo", "Müller"]).is_empty());
        // The letters are the hints' own, beside the two for any other character.
        let boost = hints(&["Zoo", "100"]);
        assert_eq!(boost.width, ['▁', '1', '0'].len() + 2);
    }

    #[test]
    fn a_hint_brings_as_much_however_it_is_cut() {
        let boost = hints(&["Polybius", "100 000"]);
        // Each letter spelled on brings one, in any case and the word's mark within a hint too, but not the one that
        // starts it.
        for cut in [&["▁Poly", "bius"][..], &["▁poly", "bius"], &["▁", "1", "0", "0", "▁", "0", "0", "0"]] {
            let (at, added) = spell(&boost, cut);
            let letters = cut.concat().chars().count() - 1;
            assert_eq!((usize::from(at.owed), added.iter().map(|a| usize::from(*a)).sum()), (letters, letters), "{cut:?}");
        }
        assert_eq!(spell(&boost, &["▁"]).1, [0]);
        assert_eq!(spell(&boost, &["▁", "1", "0"]).0.owed, 2);
        // A match broken starts over: the token that breaks it brings nothing, nor loses anything.
        assert_eq!(spell(&boost, &["▁Poly", "bus"]), (State::default(), vec![4, 0]));
        assert_eq!(spell(&boost, &["▁", "1", "0", "0", "▁ans"]), (State::default(), vec![0, 1, 1, 1, 0]));
        // What has nothing to do with a hint brings nothing.
        assert_eq!(spell(&boost, &["▁et", "▁sur", "."]), (State::default(), vec![0, 0, 0]));
    }

    #[test]
    fn a_hint_is_complete_only_where_its_last_word_ends() {
        let boost = hints(&["Sam", "50", "50 000"]);
        // `▁same` goes on within the word: nothing, whereas `▁sam` then `e` brings its letters, then breaks.
        assert_eq!(spell(&boost, &["▁same"]), (State::default(), vec![0]));
        assert_eq!(spell(&boost, &["▁Sam", "e"]), (State::default(), vec![3, 0]));
        // `50` then a digit is `500`: no hint; then the mark of a word, or a stop, ends it: the hint is kept (nothing
        // owed any more), and `▁` goes on with `50 000`.
        assert_eq!(spell(&boost, &["▁", "5", "0", "0"]).0, State::default());
        let (at, added) = spell(&boost, &["▁", "5", "0", "▁"]);
        assert_eq!((at.owed, added), (1, vec![0, 1, 1, 1]));
        assert_eq!(spell(&boost, &["▁", "5", "0", "."]), (State::default(), vec![0, 1, 1, 0]));
        // What a token keeps of the letters before it: all of a match it goes on with, or completes by ending its word
        // (whatever it goes on to), and none of one it breaks.
        let at = spell(&boost, &["▁", "5"]).0;
        assert_eq!([id("0"), id("6"), id("▁ans")].map(|token| boost.walk(at, token).2), [1, 0, 0]);
        let at = spell(&boost, &["▁", "5", "0"]).0;
        assert_eq!([id("▁"), id("."), id("▁ans"), id("0")].map(|token| boost.walk(at, token).2), [2, 2, 2, 0]);
    }

    #[test]
    fn a_match_that_fails_goes_on_with_its_longest_end_that_starts_a_hint() {
        let boost = hints(&["100 000"]);
        // `▁100▁100▁000`: the second `▁100` starts the match again (its `1` brings nothing, the first one's own), which
        // then ends whole.
        let (at, added) = spell(&boost, &["▁", "1", "0", "0", "▁", "1", "0", "0", "▁", "0", "0", "0"]);
        assert!(boost.ends[at.node as usize]);
        assert_eq!((at.owed, added), (7, vec![0, 1, 1, 1, 1, 0, 1, 1, 1, 1, 1, 1]));
        // A hint within another: the shorter, complete, is kept even when the longer fails after it.
        let boost = hints(&["entre 50 000 et 60 000", "50 000"]);
        let (at, added) = spell(&boost, &["▁entre", "▁", "5", "0", "▁", "0", "0", "0", "▁sur"]);
        assert_eq!((at, added), (State::default(), vec![5, 1, 1, 1, 1, 1, 1, 1, 0]));
    }

    #[test]
    fn the_decoder_takes_a_hinted_token_only_just_less_likely_and_no_hints_change_nothing() {
        // No hints: the plain best token, every time, whatever was taken before.
        let none = Boost::default();
        let mut plain = Boosting::new(&none, BLANK);
        for (best, second) in [("▁ans", "▁"), ("bus", "bius"), ("▁et", ".")] {
            assert_eq!(plain.choose(&logits(id(best), id(second), 0.3)), id(best));
            plain.took(id(best));
        }
        // A lone `▁`, which could start the hint, is not favoured over another word.
        let boost = hints(&["100 000"]);
        let mut boosted = Boosting::new(&boost, BLANK);
        assert_eq!(boosted.choose(&logits(id("▁et"), id("▁"), 0.3)), id("▁et"));
        // With the hint, after `▁100`: `▁` (on to `000`) wins over `▁ans` it was a little below (by the letter it adds,
        // and two of the three before it), but not over a token likelier still.
        for piece in ["▁", "1", "0", "0"] {
            boosted.took(id(piece));
        }
        assert_eq!(boosted.choose(&logits(id("▁ans"), id("▁"), 0.5)), id("▁"));
        assert_eq!(boosted.choose(&logits(id("▁ans"), id("▁"), 2.5)), id("▁"));
        assert_eq!(boosted.choose(&logits(id("▁ans"), id("▁"), 3.5)), id("▁ans"));
        // Whether to write is the model's: its likeliest blank is taken even where `▁` would go on with the hint (a pause
        // in the middle of it, which leaves the match as it stands), and a token it would rather write than nothing is
        // never held back for the hint.
        assert_eq!(boosted.choose(&logits(BLANK, id("▁"), 0.5)), BLANK);
        assert_eq!(boosted.choose(&logits(id("▁ans"), BLANK, 0.5)), id("▁ans"));
        // A token that spells nothing leaves the match as it stands, and is never favoured.
        assert!(boost.from(boosted.at, BLANK).iter().all(|(token, _, _)| *token != id("")));
        boosted.took(id(""));
        assert_eq!(boosted.choose(&logits(id("▁ans"), id("▁"), 0.5)), id("▁"));
        // Once the match is broken, it starts over: no token is favoured any more.
        boosted.took(id("▁ans"));
        assert_eq!(boosted.choose(&logits(id("▁et"), id("."), 0.3)), id("▁et"));
    }

    #[test]
    fn a_long_hint_under_way_never_outweighs_what_the_model_clearly_hears() {
        let boost = Boost::new(&["Grace Hopper Labs Polybius".to_owned()], &vocabulary(), BONUS);
        let mut boosted = Boosting::new(&boost, BLANK);
        for piece in ["▁grace", "▁hopper", "▁labs"] {
            boosted.took(id(piece));
        }
        // `▁is`, 10 above `▁p` (or `▁poly`, which would go on with the hint further), is what was said: what goes on
        // with the hint counts the letters it adds, and only two of the 17 before.
        assert_eq!(boosted.choose(&logits(id("▁is"), id("▁p"), 10.0)), id("▁is"));
        assert_eq!(boosted.choose(&logits(id("▁is"), id("▁poly"), 10.0)), id("▁is"));
        // A close call still goes the hint's way.
        assert_eq!(boosted.choose(&logits(id("▁is"), id("▁p"), 1.0)), id("▁p"));
    }

    #[test]
    fn a_hint_raises_neither_a_longer_word_nor_its_token() {
        let boost = Boost::new(&["Sam".to_owned()], &vocabulary(), BONUS);
        let mut boosted = Boosting::new(&boost, BLANK);
        assert_eq!(boosted.choose(&logits(id("▁ans"), id("▁same"), 0.5)), id("▁ans"));
        assert_eq!(boosted.choose(&logits(id("▁ans"), id("▁Sam"), 0.5)), id("▁Sam"));
    }
}
