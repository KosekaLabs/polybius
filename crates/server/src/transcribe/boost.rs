//! Word boosting: the admins' hints (Settings → Transcription), words and phrases to expect (names, product names,
//! jargon, numbers spoken a certain way), weighed while the decoder chooses each token, since the model takes no
//! prompt (Aho-Corasick shallow fusion). A token is raised by `BONUS` for each letter it adds to a hint in progress
//! or keeps of it (those before it still matched after it), `MOST` letters at most: enough for a short hint's close
//! call to go its way, too few for a long word of a hint, or a long hint well under way, to outweigh what the model
//! clearly hears. A token that breaks a match counts nothing, and loses nothing either. The mark that starts a hint's
//! first word weighs nothing: every word starts with it, and a lone one (a token of its own) would otherwise be raised
//! wherever a hint could start. Control tokens (`<unk>`, language tags) are never raised: they only end a word.
//!
//! - **Spelled as the model writes**, not tokenised: each hint is matched letter by letter, whatever its case, on the
//!   pieces of the tokens chosen (`▁` before each word, as the vocabulary marks a word's start), both composed alike
//!   (Unicode's NFC) and with the apostrophes that look alike (’ ‘ ʼ) as the plain one. Any way the decoder cuts a
//!   hint into tokens matches it, and a hint brings as much whichever way it is cut. A hint holding a character no
//!   piece has is left out: the model could never write it (`unspellable`, which the settings refuse it by).
//! - **Whole words**: a hint is complete only where its last word ends (the next letter starts a word, or is neither
//!   letter nor digit). A token that goes on within the word breaks the match, and brings nothing of the letters it
//!   spelled on it: `Sam` raises no `e` after `▁sam`, and `50` no third digit after it.
//! - **An automaton** of the hints' letters (only those the vocabulary has, beside one letter for any other character
//!   of a word and one for any other that ends one): a trie with its failure links worked out into a full table, so
//!   a match that fails goes on as the longest of its ends that starts a hint (`▁100▁100▁000` still finds `▁100▁000`).
//! - **What each token does** from where the matching stands (the node, and how many of the letters that led there
//!   were spelled since a hint was last complete) is worked out once for each place reached, over the whole
//!   vocabulary, as a short list of the tokens that do something; any other token starts over, and brings nothing.
//! - **A token taken for a hint stands only once its word is whole**: one taken for a hint (the model's own best
//!   was another) is on trial until the word of the hint it began ends (the next letter starts a word or is neither
//!   letter nor digit, or the decoding ends). If the model writes something else first, the decoder goes back to it
//!   and takes the next best (`redux::greedy`): a hint never leaves the start of its word (`▁par` of `Parakeet`) where
//!   something else was said (`pas`).
//! - **Nor does it cut a word the model was writing**: one taken only for ending a hint's word the model wrote
//!   itself (a `▁`, a stop, another word), where the model's own best went on within that word, is on trial until the
//!   next token written: if that one goes on as the model's best would have, the decoder goes back the same way. It
//!   stays on its frame meanwhile, whatever duration the model gave, so the rest of the model's word is heard rather
//!   than passed over. So `Sam` never makes `samedi` (`▁sam`, `edi`) `Sam edi`, nor `50` makes `500` `50 0`.
//! - **Going back is bounded**: trials within trials could multiply the work, so a decoding goes back 64 times at
//!   most (`redux::BACKS`), and past that takes the model's own best.
//! - **Whether to write at all is the model's**: when the blank (nothing more at this frame) is its likeliest, it is
//!   taken, as without hints; the hints only choose which token is written, so they never drop a word the model
//!   writes.
//! - **No hints, no change**: the decoder takes its plain best token, as before.

use std::collections::{HashMap, HashSet, VecDeque};

use unicode_normalization::UnicodeNormalization;

/// What a letter of a hint, spelled on, raises a token's score by (in the joint's logits, which differ from the
/// log-probabilities the model weighs its tokens by only by the same amount for every token), `MOST` letters at most.
/// Measured (2026-12-01): on a stretch of a French interview where the model misheard spoken numbers, hints of them
/// brought them back at every bonus from 1.25 to 2.5 (`entre 50 000` for `entre 50%`), and none was written where it
/// was not said; over the interview's first five minutes (1,124 words), a dozen hints unrelated to what was said
/// changed no word, and none of the tokens taken for a hint that stood had the model's own best more than 1.79 above
/// it. On FLEURS (20 clips in French and in English), those unrelated hints changed no word at 1.25 nor at 1.5
/// (6.9 % WER in French, 6.4 % in English, as with none). The smallest of those tried.
pub const BONUS: f32 = 1.25;

/// The most letters a token's raise counts, those it adds and those before it that it keeps together (a token that
/// breaks the match counts none): `BONUS` times this is the most a hint raises any token by, so a hinted token wins
/// only where the model has it within that of its own best, a close call, however long the hint's word or the hint
/// before it.
const MOST: u16 = 2;

/// The mark the vocabulary starts a word with.
const WORD: char = '\u{2581}';

/// Where the matching stands: a node of the automaton, and how many of the letters that led there were spelled since
/// a hint was last complete (those of a hint complete are its for good; these count only while the match goes on).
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
    /// Whether a word of a hint ends at the node: a hint does, or one goes on there with its next word.
    whole: Vec<bool>,
    /// Whether each letter ends the word before it: the mark that starts a word, or any character neither letter nor
    /// digit.
    boundary: Vec<bool>,
    /// Each token's piece, as letters of the table (empty for none; a control token's, one that ends a word).
    pieces: Vec<Vec<u16>>,
    /// Each token's piece as text, `normal` (empty for none, and for a control token, which writes nothing).
    written: Vec<String>,
    bonus: f32,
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
        let word = letters.get(&WORD).map(|w| usize::from(*w));
        let whole = (0..depth.len())
            .map(|node| ends[node] || (node != 0 && word.is_some_and(|w| Self::child(&next, &depth, width, node, w))))
            .collect();
        let letter = |c: char| letters.get(&c).copied().map_or(if ends_word(c) { ending } else { in_word }, usize::from);
        let written: Vec<String> = vocabulary.iter().map(|piece| if control(piece) { String::new() } else { normal(piece) }).collect();
        let pieces = vocabulary
            .iter()
            .zip(&written)
            .map(|(piece, text)| {
                let spelled: Vec<usize> = if control(piece) { vec![ending] } else { text.chars().map(letter).collect() };
                spelled.into_iter().map(|l| u16::try_from(l).unwrap_or(u16::MAX)).collect()
            })
            .collect();
        Self { next, width, depth, ends, whole, boundary, pieces, written, bonus }
    }

    /// Whether the table's next node from `node` by `letter` is its child in the trie (the match goes on, one letter
    /// longer), not where a failure goes: a failure always ends on a shorter match, so a lighter node.
    fn child(next: &[u32], depth: &[u16], width: usize, node: usize, letter: usize) -> bool {
        let child = next[node * width + letter] as usize;
        child != 0 && depth[child] == depth[node] + u16::from(node != 0)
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

    /// What `token`, from `at`, does to the word of a hint that a token taken for the hint began (`opening`: it is
    /// that token): ends the word (the next letter after it ends a word), goes on with it, or breaks it (a letter the
    /// hint does not go on with; the token that began it may have begun it anywhere in its piece).
    fn carry(&self, at: State, token: usize, opening: bool) -> Carry {
        let mut node = at.node as usize;
        for (i, &letter) in self.pieces.get(token).map_or(&[][..], Vec::as_slice).iter().enumerate() {
            let letter = usize::from(letter);
            if self.whole[node] && self.boundary[letter] && (i > 0 || !opening) {
                return Carry::Whole;
            }
            if !opening && !Self::child(&self.next, &self.depth, self.width, node, letter) {
                return Carry::Broken;
            }
            node = self.next[node * self.width + letter] as usize;
        }
        Carry::Going
    }

    /// What each token does from `at`: the tokens that do something other than start over and bring nothing, each
    /// with what it adds to its score (the letters it adds and those before it that it keeps, `MOST` at most) and
    /// where the matching stands after it. (Neither the blank nor a token that writes nothing, which leave the
    /// matching as it stands, nor a control token, which ends any word but is never raised: after it, the matching
    /// starts over.)
    fn from(&self, at: State, blank: usize) -> Vec<(usize, f32, State)> {
        (0..self.pieces.len())
            .filter(|token| *token != blank && !self.written[*token].is_empty())
            .filter_map(|token| {
                let (after, added, kept) = self.walk(at, token);
                let letters = (added + kept).min(MOST);
                (letters > 0 || after != State::default()).then(|| (token, self.bonus * f32::from(letters), after))
            })
            .collect()
    }

    /// What the model's own best `best` would have written that the token `taken` instead does not, when it goes on
    /// within a word (begins with a letter or a digit): the word `taken` ended, where the model would have gone on.
    fn cut(&self, taken: usize, best: usize) -> Option<&str> {
        let (taken, best) = (self.written.get(taken)?, self.written.get(best)?);
        let shared: usize = taken.chars().zip(best.chars()).take_while(|(a, b)| a == b).map(|(a, _)| a.len_utf8()).sum();
        let rest = &best[shared..];
        rest.chars().next().is_some_and(|c| !ends_word(c)).then_some(rest)
    }

    /// Whether `next`, written after the token `taken` (in place of the model's own best `best`), goes on as `best`
    /// would have, within the word `taken` ended: its piece begins with what `best` would have written beyond `taken`
    /// (`cut`), or is the start of it.
    fn goes_on(&self, taken: usize, best: usize, next: usize) -> bool {
        let next = self.written.get(next).map_or("", String::as_str);
        self.cut(taken, best).is_some_and(|rest| !next.is_empty() && (next.starts_with(rest) || rest.starts_with(next)))
    }
}

/// What a token does to the word of a hint that a token taken for the hint began (`Boost::carry`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Carry {
    Whole,
    Going,
    Broken,
}

/// What a token taken for a hint waits on before it stands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Trying {
    /// Nothing: no token taken for a hint is on trial.
    #[default]
    Nothing,
    /// The word of the hint it began, to be whole.
    Word,
    /// The next token written, not to go on as the model's own best (`best`) would have, within the word the token
    /// taken (`token`) ended (`Boost::goes_on`).
    Ending { token: usize, best: usize },
}

/// What a token the decoder took does (`Boosting::took`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Took {
    /// It stands, or goes on with the word of a hint on trial.
    Stands,
    /// Taken for a hint, it is on trial: the decoder keeps where it stood, to go back to.
    Trial,
    /// It breaks what the token on trial waits on: the decoder goes back to that token.
    Broken,
}

/// The hints at work in one decoding: where the matching stands, what a token taken for a hint waits on before it
/// stands, and what each place reached does, worked out once.
pub struct Boosting<'a> {
    boost: &'a Boost,
    blank: usize,
    at: State,
    trying: Trying,
    known: HashMap<State, Vec<(usize, f32, State)>>,
}

/// Where the hints stood, for the decoder to go back to (`Boosting::mark`).
#[derive(Clone, Copy, Debug)]
pub struct Mark {
    at: State,
    trying: Trying,
}

impl<'a> Boosting<'a> {
    pub fn new(boost: &'a Boost, blank: usize) -> Self {
        Self { boost, blank, at: State::default(), trying: Trying::Nothing, known: HashMap::new() }
    }

    /// The token the decoder takes, given the joint's token logits (the blank's among them), leaving out the hinted
    /// tokens `passed` (taken for a hint at this step before, and gone back on): the blank if it is the likeliest, else
    /// the best of the others, each raised by the letters it adds to a hint. And, if it was taken for a hint, the
    /// model's own best it was taken over.
    pub fn choose(&mut self, logits: &[f32], passed: &[usize]) -> (usize, Option<usize>) {
        let best = super::redux::argmax(logits);
        if self.boost.is_empty() || best == self.blank {
            return (best, None);
        }
        let (boost, blank, at) = (self.boost, self.blank, self.at);
        let listed = self.known.entry(at).or_insert_with(|| boost.from(at, blank));
        let mut chosen = (best, logits[best]);
        for &(token, score, _) in listed.iter() {
            let raised = logits.get(token).map_or(f32::NEG_INFINITY, |l| l + score);
            if raised > chosen.1 && !passed.contains(&token) {
                chosen = (token, raised);
            }
        }
        (chosen.0, (chosen.0 != best).then_some(best))
    }

    /// The decoder took `token` (`over`: for a hint, over the model's own best; the blank, or a token that writes
    /// nothing, leaves the matching and any trial as they stand). It goes on with, ends or breaks what a token on
    /// trial waits on; taken for a hint with none on trial (or as the one that ends it), it is on trial itself until
    /// the word of the hint it began is whole, or, if it began none (it ended a hint's word where the model's own best
    /// went on within it), until the next token written, which must not go on as that best would have.
    pub fn took(&mut self, token: usize, over: Option<usize>) -> Took {
        if self.boost.is_empty() || token == self.blank || self.boost.pieces.get(token).is_none_or(Vec::is_empty) {
            return Took::Stands;
        }
        let (boost, blank, at) = (self.boost, self.blank, self.at);
        let listed = self.known.entry(at).or_insert_with(|| boost.from(at, blank));
        self.at = listed.iter().find(|(t, _, _)| *t == token).map_or(State::default(), |(_, _, after)| *after);
        match self.trying {
            Trying::Word => match boost.carry(at, token, false) {
                Carry::Broken => return Took::Broken,
                Carry::Whole => self.trying = Trying::Nothing,
                Carry::Going => {}
            },
            Trying::Ending { token: taken, best } => {
                if boost.goes_on(taken, best, token) {
                    return Took::Broken;
                }
                self.trying = Trying::Nothing;
            }
            Trying::Nothing => {}
        }
        let Some(best) = over.filter(|_| self.trying == Trying::Nothing) else { return Took::Stands };
        self.trying = if self.at.owed > 0 && boost.carry(at, token, true) != Carry::Whole {
            Trying::Word
        } else if boost.cut(token, best).is_some() {
            Trying::Ending { token, best }
        } else {
            return Took::Stands;
        };
        Took::Trial
    }

    /// Whether a token taken for a hint is on trial.
    pub fn trying(&self) -> bool {
        self.trying != Trying::Nothing
    }

    /// Whether the token on trial waits on the next token written (it ended a hint's word where the model's own best
    /// went on within it): the decoder stays on its frame to hear the rest of the model's word, if it goes on.
    pub fn ending(&self) -> bool {
        matches!(self.trying, Trying::Ending { .. })
    }

    /// Whether the decoding, ended here, lets the token on trial stand: the end ends the word of a hint (and writes
    /// nothing that goes on with another).
    pub fn whole_at_end(&self) -> bool {
        self.trying != Trying::Word || self.boost.whole[self.at.node as usize]
    }

    /// Where the hints stand, to go back to.
    pub fn mark(&self) -> Mark {
        Mark { at: self.at, trying: self.trying }
    }

    /// Back to where the hints stood at `mark`.
    pub fn back(&mut self, mark: Mark) {
        (self.at, self.trying) = (mark.at, mark.trying);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small vocabulary: pieces as the model's (`▁` starts a word), one empty (an id the model has no piece for), the
    /// blank last.
    const PIECES: [&str; 31] = [
        "<unk>", "▁", "1", "0", "5", "6", "▁ans", "▁a", "ns", "▁et", "▁entre", "▁sur", "▁Poly", "bius", "bus", "▁poly",
        ".", "", "▁sam", "edi", "e", "▁grace", "▁hopper", "▁labs", "▁is", "▁p", "▁l", "'", "homme", "▁cafe\u{301}", "",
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
        // `▁sam` brings its letters, then `e` or `edi`, which goes on within the word, breaks the match: it keeps
        // nothing of them, whereas the mark of the next word or a stop keeps them, the hint complete.
        assert_eq!(spell(&boost, &["▁sam", "e"]), (State::default(), vec![3, 0]));
        assert_eq!(spell(&boost, &["▁sam", "edi"]), (State::default(), vec![3, 0]));
        let at = spell(&boost, &["▁sam"]).0;
        assert_eq!([id("e"), id("edi"), id("▁"), id(".")].map(|token| boost.walk(at, token).2), [0, 0, 3, 3]);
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
            assert_eq!(plain.choose(&logits(id(best), id(second), 0.3), &[]), (id(best), None));
            plain.took(id(best), None);
        }
        // A lone `▁`, which could start the hint, is not favoured over another word.
        let boost = hints(&["100 000"]);
        let mut boosted = Boosting::new(&boost, BLANK);
        assert_eq!(boosted.choose(&logits(id("▁et"), id("▁"), 0.3), &[]).0, id("▁et"));
        // With the hint, after `▁100`: `▁` (on to `000`) wins over `▁ans` it was a little below (by two letters, the
        // most a token counts: the one it adds, and one of the three before it it keeps), but not over a token likelier
        // still.
        for piece in ["▁", "1", "0", "0"] {
            boosted.took(id(piece), None);
        }
        assert_eq!(boosted.choose(&logits(id("▁ans"), id("▁"), 0.5), &[]).0, id("▁"));
        assert_eq!(boosted.choose(&logits(id("▁ans"), id("▁"), 1.5), &[]).0, id("▁"));
        assert_eq!(boosted.choose(&logits(id("▁ans"), id("▁"), 2.5), &[]).0, id("▁ans"));
        // Whether to write is the model's: its likeliest blank is taken even where `▁` would go on with the hint (a pause
        // in the middle of it, which leaves the match as it stands), and a token it would rather write than nothing is
        // never held back for the hint.
        assert_eq!(boosted.choose(&logits(BLANK, id("▁"), 0.5), &[]).0, BLANK);
        assert_eq!(boosted.choose(&logits(id("▁ans"), BLANK, 0.5), &[]).0, id("▁ans"));
        // A token that spells nothing leaves the match as it stands, and is never favoured.
        assert!(boost.from(boosted.at, BLANK).iter().all(|(token, _, _)| *token != id("")));
        boosted.took(id(""), None);
        assert_eq!(boosted.choose(&logits(id("▁ans"), id("▁"), 0.5), &[]).0, id("▁"));
        // Once the match is broken, it starts over: no token is favoured any more.
        boosted.took(id("▁ans"), None);
        assert_eq!(boosted.choose(&logits(id("▁et"), id("."), 0.3), &[]).0, id("▁et"));
    }

    #[test]
    fn a_long_hint_under_way_never_outweighs_what_the_model_clearly_hears() {
        let boost = Boost::new(&["Grace Hopper Labs Polybius".to_owned()], &vocabulary(), BONUS);
        let mut boosted = Boosting::new(&boost, BLANK);
        for piece in ["▁grace", "▁hopper", "▁labs"] {
            boosted.took(id(piece), None);
        }
        // `▁is`, 10 above `▁p` (or `▁poly`, which would go on with the hint further), is what was said: what goes on
        // with the hint counts two letters at most, of the 17 before and those it adds.
        assert_eq!(boosted.choose(&logits(id("▁is"), id("▁p"), 10.0), &[]).0, id("▁is"));
        assert_eq!(boosted.choose(&logits(id("▁is"), id("▁poly"), 10.0), &[]).0, id("▁is"));
        // A close call still goes the hint's way.
        assert_eq!(boosted.choose(&logits(id("▁is"), id("▁p"), 1.0), &[]).0, id("▁p"));
    }

    #[test]
    fn a_control_token_is_never_raised_but_ends_a_word() {
        let boost = Boost::new(&["Sam".to_owned(), "Polybius".to_owned()], &vocabulary(), BONUS);
        let mut boosted = Boosting::new(&boost, BLANK);
        // After `▁sam`, `<unk>` would complete the hint as a stop does; it is never raised.
        boosted.took(id("▁sam"), None);
        assert!(boost.from(boosted.at, BLANK).iter().all(|(token, _, _)| *token != id("<unk>")));
        assert_eq!(boosted.choose(&logits(id("edi"), id("<unk>"), 0.5), &[]), (id("edi"), None));
        assert!(boost.from(boosted.at, BLANK).iter().any(|(token, _, _)| *token == id(".")));
        // On trial, it ends the word of the hint as a stop does: whole after `▁polybius`, broken after `▁poly`.
        let start = boosted.mark();
        assert_eq!(boosted.took(id("▁poly"), Some(id("▁p"))), Took::Trial);
        assert!(boosted.trying() && !boosted.ending());
        assert_eq!(boosted.took(id("<unk>"), None), Took::Broken);
        boosted.back(start);
        assert_eq!(boosted.took(id("▁poly"), Some(id("▁p"))), Took::Trial);
        assert_eq!(boosted.took(id("bius"), None), Took::Stands);
        assert_eq!(boosted.took(id("<unk>"), None), Took::Stands);
        assert!(!boosted.trying());
    }

    #[test]
    fn a_hint_never_cuts_a_word_the_model_was_writing() {
        let boost = Boost::new(&["Sam".to_owned(), "50".to_owned()], &vocabulary(), BONUS);
        let mut boosted = Boosting::new(&boost, BLANK);
        // After `▁sam`, which the model wrote itself, `▁` ends the hint: within 2.5 of the model's `edi` (samedi), it
        // is taken over it, and on trial until the next token written.
        assert_eq!(boosted.took(id("▁sam"), None), Took::Stands);
        let at = boosted.mark();
        assert_eq!(boosted.choose(&logits(id("edi"), id("▁"), 0.5), &[]), (id("▁"), Some(id("edi"))));
        assert_eq!(boosted.took(id("▁"), Some(id("edi"))), Took::Trial);
        assert!(boosted.trying() && boosted.ending() && boosted.whole_at_end());
        // The model goes on with its word (`edi`, or its start `e`): broken; passed over, the model's `edi` is taken.
        assert_eq!(boosted.took(BLANK, None), Took::Stands);
        assert_eq!(boosted.took(id("edi"), None), Took::Broken);
        boosted.back(at);
        assert_eq!(boosted.took(id("▁"), Some(id("edi"))), Took::Trial);
        assert_eq!(boosted.took(id("e"), None), Took::Broken);
        boosted.back(at);
        assert_eq!(boosted.choose(&logits(id("edi"), id("▁"), 0.5), &[id("▁")]), (id("edi"), None));
        // Something else after it (`Sam` was said, and the model only misheard its end): it stands. A stop the same.
        assert_eq!(boosted.took(id("▁"), Some(id("edi"))), Took::Trial);
        assert_eq!(boosted.took(id("ns"), None), Took::Stands);
        assert!(!boosted.trying());
        boosted.back(at);
        assert_eq!(boosted.took(id("."), Some(id("e"))), Took::Trial);
        assert_eq!(boosted.took(id("▁is"), None), Took::Stands);
        assert!(!boosted.trying());
        // Where the model's own best ended the word too (another word), nothing was cut: it stands at once.
        boosted.back(at);
        assert_eq!(boosted.took(id("."), Some(id("▁is"))), Took::Stands);
        assert!(!boosted.trying());
        // `50` the same: `▁` or `.` after `▁50` where the model goes on with `0` (500) is gone back on.
        let mut boosted = Boosting::new(&boost, BLANK);
        for piece in ["▁", "5", "0"] {
            boosted.took(id(piece), None);
        }
        let at = boosted.mark();
        let mut close = logits(id("0"), id("▁"), 0.5);
        close[id(".")] = -1.0;
        assert_eq!(boosted.choose(&close, &[]), (id("▁"), Some(id("0"))));
        assert_eq!(boosted.took(id("▁"), Some(id("0"))), Took::Trial);
        assert_eq!(boosted.took(id("0"), None), Took::Broken);
        boosted.back(at);
        assert_eq!(boosted.choose(&close, &[id("▁")]), (id("."), Some(id("0"))));
        assert_eq!(boosted.took(id("."), Some(id("0"))), Took::Trial);
        assert_eq!(boosted.took(id("0"), None), Took::Broken);
        boosted.back(at);
        assert_eq!(boosted.choose(&close, &[id("▁"), id(".")]), (id("0"), None));
        // The decoding ending after it: nothing went on with the word, it stands.
        assert_eq!(boosted.took(id("▁"), Some(id("0"))), Took::Trial);
        assert!(boosted.whole_at_end());
    }

    #[test]
    fn a_token_taken_for_a_hint_stands_only_once_the_word_it_began_is_whole() {
        let boost = Boost::new(&["Sam".to_owned(), "Polybius".to_owned(), "entre 50".to_owned()], &vocabulary(), BONUS);
        let mut boosted = Boosting::new(&boost, BLANK);
        let start = boosted.mark();
        // Taken for the hint, `▁sam` is on trial: a letter that goes on within the word breaks it (the decoder goes
        // back), the start of another word makes it whole; so does the end of the decoding.
        assert_eq!(boosted.choose(&logits(id("▁ans"), id("▁sam"), 0.5), &[]), (id("▁sam"), Some(id("▁ans"))));
        assert_eq!(boosted.took(id("▁sam"), Some(id("▁ans"))), Took::Trial);
        assert!(boosted.trying() && !boosted.ending() && boosted.whole_at_end());
        assert_eq!(boosted.took(id("e"), None), Took::Broken);
        boosted.back(start);
        assert_eq!(boosted.took(id("▁sam"), Some(id("▁ans"))), Took::Trial);
        assert_eq!(boosted.took(id("▁ans"), None), Took::Stands);
        assert!(!boosted.trying());
        // Gone back on, it is passed over at that step: the model's own best is taken.
        boosted.back(start);
        assert_eq!(boosted.choose(&logits(id("▁ans"), id("▁sam"), 0.5), &[id("▁sam")]), (id("▁ans"), None));
        // A word cut into tokens is whole only at its end, whatever comes after.
        assert_eq!(boosted.took(id("▁poly"), Some(id("▁p"))), Took::Trial);
        assert!(boosted.trying() && !boosted.whole_at_end());
        assert_eq!(boosted.took(id("bus"), None), Took::Broken);
        boosted.back(start);
        assert_eq!(boosted.took(id("▁poly"), Some(id("▁p"))), Took::Trial);
        assert_eq!(boosted.took(id("bius"), None), Took::Stands);
        assert!(boosted.trying());
        assert_eq!(boosted.took(id("."), None), Took::Stands);
        assert!(!boosted.trying());
        // In a phrase, each word: `▁entre` stands once it ends, whatever comes after it.
        boosted.back(start);
        assert_eq!(boosted.took(id("▁entre"), Some(id("▁et"))), Took::Trial);
        assert_eq!(boosted.took(id("▁"), None), Took::Stands);
        assert!(!boosted.trying());
        // A token taken for a hint while another is on trial, going on with its word, is not on trial of its own;
        // one that ends that word, taken for a hint where the model went on within it, is (`a_hint_never_cuts…`).
        boosted.back(start);
        assert_eq!(boosted.took(id("▁poly"), Some(id("▁p"))), Took::Trial);
        assert_eq!(boosted.took(id("bius"), Some(id("bus"))), Took::Stands);
        assert_eq!(boosted.took(id("."), Some(id("e"))), Took::Trial);
        assert_eq!(boosted.took(id("e"), None), Took::Broken);
        // A token the model chose itself is never on trial.
        boosted.back(start);
        assert_eq!(boosted.took(id("▁poly"), None), Took::Stands);
        assert!(!boosted.trying());
        assert_eq!(boosted.took(id("bus"), None), Took::Stands);
    }
}
