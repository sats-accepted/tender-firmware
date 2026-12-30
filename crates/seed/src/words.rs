//! Spec 03, Importing: matching typed letters against BIP 39's English list, the letters that
//! continue a word, the last word's checksum-valid candidates, and a phrase's entropy.

use core::fmt;

use bip39::Language;
use bitcoin_hashes::{Hash, sha256};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::{Entropy, TWELVE, TWENTY_FOUR};

/// Words in BIP 39's list (spec 03, External evidence).
pub const LIST: usize = 2048;
/// Letters in the list's longest word (spec 03, External evidence).
pub const LONGEST: usize = 8;
/// The most words a word screen offers (spec 03, Importing).
pub const OFFERED: usize = 4;
/// Bits of the list's position each word carries.
const WORD_BITS: usize = 11;

fn list() -> &'static [&'static str; LIST] {
    Language::English.word_list()
}

/// A word of BIP 39's English list, by its position there. `Debug` hides which.
#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd, Zeroize)]
pub struct Word(u16);

impl Word {
    #[expect(clippy::indexing_slicing, reason = "a Word is below LIST")]
    pub fn text(self) -> &'static str {
        list()[usize::from(self.0)]
    }
}

impl fmt::Debug for Word {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Word(..)")
    }
}

/// A phrase's length in words.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Count {
    Twelve,
    TwentyFour,
}

impl Count {
    pub const fn words(self) -> usize {
        match self {
            Self::Twelve => 12,
            Self::TwentyFour => 24,
        }
    }

    const fn entropy_bytes(self) -> usize {
        match self {
            Self::Twelve => TWELVE,
            Self::TwentyFour => TWENTY_FOUR,
        }
    }

    /// BIP 39's CS = ENT / 32.
    const fn checksum_bits(self) -> usize {
        self.entropy_bytes() * 8 / 32
    }
}

/// A lowercase letter a to z. `Debug` hides which.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Letter(u8);

impl Letter {
    pub fn all() -> impl Iterator<Item = Self> {
        (b'a'..=b'z').map(Self)
    }

    pub fn char(self) -> char {
        char::from(self.0)
    }

    const fn bit(self) -> u32 {
        1 << (self.0 - b'a')
    }
}

impl fmt::Debug for Letter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Letter(..)")
    }
}

/// The letters typed for one word, always the start of a word of the list, so at most
/// [`LONGEST`]. `Debug` shows their count only.
#[derive(Clone, Default, Eq, PartialEq)]
pub struct Letters {
    bytes: [u8; LONGEST],
    len: usize,
}

impl Letters {
    #[expect(clippy::indexing_slicing, reason = "len is at most LONGEST")]
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or_default()
    }

    /// `self` with `letter` appended, or `None` if already at [`LONGEST`].
    fn with(&self, letter: Letter) -> Option<Self> {
        let mut next = self.clone();
        *next.bytes.get_mut(next.len)? = letter.0;
        next.len += 1;
        Some(next)
    }

    #[expect(clippy::indexing_slicing, reason = "len is at most LONGEST")]
    pub fn pop(&mut self) {
        if let Some(len) = self.len.checked_sub(1) {
            self.bytes[len] = 0;
            self.len = len;
        }
    }
}

impl fmt::Debug for Letters {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Letters({})", self.len)
    }
}

/// The letters that continue some word of a pool after the letters typed.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Live(u32);

impl Live {
    pub const fn contains(self, letter: Letter) -> bool {
        self.0 & letter.bit() != 0
    }
}

impl fmt::Debug for Live {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Live({} letters)", self.0.count_ones())
    }
}

/// The words a word screen offers: at most [`OFFERED`], in list order, the rest `None`.
#[derive(Clone, Eq, PartialEq)]
pub struct Offered([Option<Word>; OFFERED]);

impl Offered {
    pub fn iter(&self) -> impl Iterator<Item = Word> + '_ {
        self.0.iter().flatten().copied()
    }
}

impl fmt::Debug for Offered {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Offered({} words)", self.iter().count())
    }
}

/// What a word screen shows for the letters typed (spec 03, Importing). `Debug` hides the count,
/// which narrows down the letters typed.
#[derive(Clone, Eq, PartialEq)]
pub enum Offer {
    /// More words match than it offers, and the letters are not a word of their own.
    Count(usize),
    /// More words match than it offers, and the letters are this word of their own.
    Typed(Word),
    /// Every word that matches.
    Words(Offered),
}

impl Offer {
    /// The words offered, in order.
    pub fn words(&self) -> impl Iterator<Item = Word> + '_ {
        let (typed, offered) = match self {
            Self::Count(_) => (None, None),
            Self::Typed(word) => (Some(*word), None),
            Self::Words(offered) => (None, Some(offered)),
        };
        typed
            .into_iter()
            .chain(offered.into_iter().flat_map(Offered::iter))
    }
}

impl fmt::Debug for Offer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Count(_) => f.write_str("Count(..)"),
            Self::Typed(word) => write!(f, "Typed({word:?})"),
            Self::Words(offered) => write!(f, "Words({offered:?})"),
        }
    }
}

/// The words a word screen matches against. `Debug` shows how many only.
#[derive(Clone, Eq, PartialEq)]
pub struct Pool(Kind);

#[derive(Clone, Eq, PartialEq)]
enum Kind {
    All,
    /// The last word's checksum-valid candidates, in list order: 128 for 12 words, 8 for 24.
    Last(Vec<Word>),
}

impl From<&Leading> for Pool {
    /// The candidates for the word after `leading`.
    #[expect(clippy::indexing_slicing, reason = "entropy_bytes <= TWENTY_FOUR")]
    fn from(leading: &Leading) -> Self {
        let count = leading.count();
        let earlier = leading.words();
        let taken = WORD_BITS * earlier.len();
        let free = count.entropy_bytes() * 8 - taken;
        let mut base = [0; TWENTY_FOUR];
        pack(0, bits(earlier), &mut base);
        let candidates = (0..1_u16 << free)
            .map(|tail| {
                let mut bytes = base;
                pack(taken, word_bits(tail, free), &mut bytes);
                let checksum = checksum(&bytes[..count.entropy_bytes()], count);
                Word((tail << count.checksum_bits()) | checksum)
            })
            .collect();
        Self(Kind::Last(candidates))
    }
}

/// Bitmask of first letters present in BIP 39's English list, a to z except x (spec 03, External
/// evidence).
const ALL_FIRST_LETTERS: u32 = ((1_u32 << 26) - 1) & !(1_u32 << (b'x' - b'a'));

/// Range of words starting with `prefix` in a slice sorted in ascending ASCII order.
fn matching_all(words: &[&str], prefix: &str) -> core::ops::Range<usize> {
    let lo = words.partition_point(|&word| word < prefix);
    let len = words.get(lo..).map_or(0, |tail| {
        tail.partition_point(|&word| word.starts_with(prefix))
    });
    lo..lo + len
}

/// Range of words starting with `prefix` in a slice sorted by ascending word text.
fn matching_last(words: &[Word], prefix: &str) -> core::ops::Range<usize> {
    let lo = words.partition_point(|word| word.text() < prefix);
    let len = words.get(lo..).map_or(0, |tail| {
        tail.partition_point(|word| word.text().starts_with(prefix))
    });
    lo..lo + len
}

impl Pool {
    pub const ALL: Self = Self(Kind::All);

    /// `letters` and then `letter`, if a word of the pool begins with them.
    pub fn typed(&self, letters: &Letters, letter: Letter) -> Option<Letters> {
        let next = letters.with(letter)?;
        let prefix = next.as_str();
        let starts = match &self.0 {
            Kind::All => {
                let words = list();
                let lo = words.partition_point(|&word| word < prefix);
                words.get(lo).is_some_and(|word| word.starts_with(prefix))
            }
            Kind::Last(words) => {
                let lo = words.partition_point(|word| word.text() < prefix);
                words
                    .get(lo)
                    .is_some_and(|word| word.text().starts_with(prefix))
            }
        };
        starts.then_some(next)
    }

    pub fn live(&self, letters: &Letters) -> Live {
        if letters.len >= LONGEST {
            return Live(0);
        }
        let next_at = letters.len;
        match &self.0 {
            Kind::All if next_at == 0 => Live(ALL_FIRST_LETTERS),
            Kind::All => {
                let words = list();
                let range = matching_all(words, letters.as_str());
                Live(
                    words
                        .get(range)
                        .unwrap_or_default()
                        .iter()
                        .filter_map(|word| word.as_bytes().get(next_at).copied())
                        .fold(0, |live, byte| live | Letter(byte).bit()),
                )
            }
            Kind::Last(words) => {
                let range = matching_last(words, letters.as_str());
                Live(
                    words
                        .get(range)
                        .unwrap_or_default()
                        .iter()
                        .filter_map(|word| word.text().as_bytes().get(next_at).copied())
                        .fold(0, |live, byte| live | Letter(byte).bit()),
                )
            }
        }
    }

    pub fn offer(&self, letters: &Letters) -> Offer {
        let typed = letters.as_str();
        match &self.0 {
            Kind::All if typed.is_empty() => Offer::Count(LIST),
            Kind::All => {
                let words = list();
                let range = matching_all(words, typed);
                let count = range.len();
                if count <= OFFERED {
                    let mut offered = [None; OFFERED];
                    offered.iter_mut().zip(range).for_each(|(slot, index)| {
                        *slot = u16::try_from(index).ok().map(Word);
                    });
                    return Offer::Words(Offered(offered));
                }
                if words.get(range.start) == Some(&typed)
                    && let Ok(index) = u16::try_from(range.start)
                {
                    Offer::Typed(Word(index))
                } else {
                    Offer::Count(count)
                }
            }
            Kind::Last(words) => {
                let range = matching_last(words, typed);
                let slice = words.get(range).unwrap_or_default();
                let count = slice.len();
                if count <= OFFERED {
                    let mut offered = [None; OFFERED];
                    offered
                        .iter_mut()
                        .zip(slice.iter().copied())
                        .for_each(|(slot, word)| *slot = Some(word));
                    return Offer::Words(Offered(offered));
                }
                match slice.first().copied().filter(|word| word.text() == typed) {
                    Some(word) => Offer::Typed(word),
                    None => Offer::Count(count),
                }
            }
        }
    }
}

impl fmt::Debug for Pool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Kind::All => f.write_str("Pool(all)"),
            Kind::Last(words) => write!(f, "Pool({} words)", words.len()),
        }
    }
}

/// The words of a phrase typed so far, fewer than all but its last.
#[derive(Clone, Debug, Eq, PartialEq, ZeroizeOnDrop)]
pub struct Partial {
    #[zeroize(skip)]
    count: Count,
    words: Vec<Word>,
}

/// A [`Partial`] after one more word: still partial, or every word but the last.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Progress {
    Leading(Leading),
    Partial(Partial),
}

impl Partial {
    pub const fn new(count: Count) -> Self {
        Self {
            count,
            words: Vec::new(),
        }
    }

    pub const fn count(&self) -> Count {
        self.count
    }

    /// How many words it holds.
    pub const fn typed(&self) -> usize {
        self.words.len()
    }

    pub fn push(mut self, word: Word) -> Progress {
        let count = self.count;
        self.words.push(word);
        let words = core::mem::take(&mut self.words);
        match count {
            Count::Twelve => <[Word; 11]>::try_from(words).map(Leading::Twelve),
            Count::TwentyFour => <[Word; 23]>::try_from(words).map(Leading::TwentyFour),
        }
        .map_or_else(
            |words| Progress::Partial(Self { count, words }),
            Progress::Leading,
        )
    }

    /// Without its last word; none if it holds none.
    pub fn pop(mut self) -> Option<Self> {
        self.words.pop().map(|_| self)
    }
}

/// Every word of a phrase but its last.
#[derive(Clone, Debug, Eq, PartialEq, ZeroizeOnDrop)]
pub enum Leading {
    Twelve([Word; 11]),
    TwentyFour([Word; 23]),
}

impl Leading {
    pub const fn count(&self) -> Count {
        match self {
            Self::Twelve(_) => Count::Twelve,
            Self::TwentyFour(_) => Count::TwentyFour,
        }
    }

    pub const fn words(&self) -> &[Word] {
        match self {
            Self::Twelve(words) => words,
            Self::TwentyFour(words) => words,
        }
    }

    /// The phrase of these words and then `last`.
    pub fn with(self, last: Word) -> Phrase {
        let word = |words: &[Word], at: usize| words.get(at).copied().unwrap_or(last);
        match self {
            Self::Twelve(words) => Phrase::Twelve(core::array::from_fn(|at| word(&words, at))),
            Self::TwentyFour(words) => {
                Phrase::TwentyFour(core::array::from_fn(|at| word(&words, at)))
            }
        }
    }

    /// Without its last word.
    pub fn back(self) -> Partial {
        let count = self.count();
        let mut words = self.words().to_vec();
        words.pop();
        Partial { count, words }
    }
}

/// Every word of a phrase, whether or not its checksum holds.
#[derive(Clone, Debug, Eq, PartialEq, ZeroizeOnDrop)]
pub enum Phrase {
    Twelve([Word; 12]),
    TwentyFour([Word; 24]),
}

/// A word's place in the [`Phrase`] that gave it, so within that phrase.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct At(usize);

impl At {
    pub const fn index(self) -> usize {
        self.0
    }
}

impl Phrase {
    pub const fn count(&self) -> Count {
        match self {
            Self::Twelve(_) => Count::Twelve,
            Self::TwentyFour(_) => Count::TwentyFour,
        }
    }

    pub const fn words(&self) -> &[Word] {
        match self {
            Self::Twelve(words) => words,
            Self::TwentyFour(words) => words,
        }
    }

    /// The place `index`, if the phrase has a word there.
    pub const fn at(&self, index: usize) -> Option<At> {
        if index < self.words().len() {
            Some(At(index))
        } else {
            None
        }
    }

    /// Puts `word` at `at`, a place this phrase gave.
    #[expect(
        clippy::indexing_slicing,
        reason = "callers pass an At this phrase gave"
    )]
    pub fn replace(&mut self, at: At, word: Word) {
        match self {
            Self::Twelve(words) => words[at.0] = word,
            Self::TwentyFour(words) => words[at.0] = word,
        }
    }

    /// The pool the word at `at` matches against: all, or for the last word its candidates
    /// after the others.
    pub fn pool(&self, at: At) -> Pool {
        if at.0 + 1 < self.words().len() {
            return Pool::ALL;
        }
        let leading = match *self {
            Self::Twelve([leading @ .., _]) => Leading::Twelve(leading),
            Self::TwentyFour([leading @ .., _]) => Leading::TwentyFour(leading),
        };
        Pool::from(&leading)
    }
}

/// A phrase whose checksum does not hold.
#[derive(Debug, Eq, PartialEq, thiserror::Error)]
#[error("the phrase's checksum does not hold: a word is wrong")]
pub struct Checksum;

impl TryFrom<&Phrase> for Entropy {
    type Error = Checksum;

    fn try_from(phrase: &Phrase) -> Result<Self, Self::Error> {
        match phrase {
            Phrase::Twelve(words) => {
                let mut bytes = [0; TWELVE + 1];
                pack(0, bits(words), &mut bytes);
                let [entropy @ .., written] = bytes;
                verify(&entropy, written, Count::Twelve).map(|()| Self::Twelve(entropy))
            }
            Phrase::TwentyFour(words) => {
                let mut bytes = [0; TWENTY_FOUR + 1];
                pack(0, bits(words), &mut bytes);
                let [entropy @ .., written] = bytes;
                verify(&entropy, written, Count::TwentyFour).map(|()| Self::TwentyFour(entropy))
            }
        }
    }
}

impl From<&Entropy> for Count {
    fn from(entropy: &Entropy) -> Self {
        match entropy {
            Entropy::Twelve(_) => Self::Twelve,
            Entropy::TwentyFour(_) => Self::TwentyFour,
        }
    }
}

impl From<&Entropy> for Phrase {
    /// BIP 39's words for `entropy`: its bits, then its checksum's, 11 to a word.
    fn from(entropy: &Entropy) -> Self {
        let count = Count::from(entropy);
        let bytes = entropy.reveal();
        let written = checksum(bytes, count) << (8 - count.checksum_bits());
        let byte = |at: usize| bytes.get(at).map_or(written, |&byte| u16::from(byte));
        let bit = |at: usize| byte(at / 8) >> (7 - at % 8) & 1;
        let word = |word: usize| {
            Word((0..WORD_BITS).fold(0, |value, at| value << 1 | bit(word * WORD_BITS + at)))
        };
        match count {
            Count::Twelve => Self::Twelve(core::array::from_fn(word)),
            Count::TwentyFour => Self::TwentyFour(core::array::from_fn(word)),
        }
    }
}

/// Whether `written`, the byte after the entropy, starts with the entropy's checksum.
fn verify(entropy: &[u8], written: u8, count: Count) -> Result<(), Checksum> {
    (u16::from(written >> (8 - count.checksum_bits())) == checksum(entropy, count))
        .then_some(())
        .ok_or(Checksum)
}

/// Each word's 11 bits of list position, most significant first.
fn bits(words: &[Word]) -> impl Iterator<Item = bool> + '_ {
    words.iter().flat_map(|word| word_bits(word.0, WORD_BITS))
}

/// The low `bits` bits of `value`, most significant first.
fn word_bits(value: u16, bits: usize) -> impl Iterator<Item = bool> {
    (0..bits).rev().map(move |bit| value >> bit & 1 == 1)
}

/// Sets the bits that are set, most significant first, from bit `start` of `bytes`.
fn pack(start: usize, bits: impl Iterator<Item = bool>, bytes: &mut [u8]) {
    bits.enumerate()
        .filter(|&(_, set)| set)
        .for_each(|(at, _)| {
            let at = start + at;
            if let Some(byte) = bytes.get_mut(at / 8) {
                *byte |= 0x80 >> (at % 8);
            }
        });
}

/// BIP 39's checksum: the first ENT / 32 bits of the entropy's SHA-256.
fn checksum(entropy: &[u8], count: Count) -> u16 {
    let first = sha256::Hash::hash(entropy).to_byte_array()[0];
    u16::from(first >> (8 - count.checksum_bits()))
}

#[cfg(test)]
mod tests {
    use super::*;

    enum PoolWords<'a> {
        All(core::ops::Range<usize>),
        Last(core::slice::Iter<'a, Word>),
    }

    impl Iterator for PoolWords<'_> {
        type Item = Word;

        fn next(&mut self) -> Option<Self::Item> {
            match self {
                Self::All(range) => range
                    .next()
                    .and_then(|index| u16::try_from(index).ok().map(Word)),
                Self::Last(words) => words.next().copied(),
            }
        }
    }

    fn pool_words(pool: &Pool) -> PoolWords<'_> {
        match &pool.0 {
            Kind::All => PoolWords::All(0..LIST),
            Kind::Last(words) => PoolWords::Last(words.iter()),
        }
    }

    fn pool_matching<'a>(pool: &'a Pool, letters: &Letters) -> PoolWords<'a> {
        let prefix = letters.as_str();
        match &pool.0 {
            Kind::All => PoolWords::All(matching_all(list(), prefix)),
            Kind::Last(words) => {
                let range = matching_last(words, prefix);
                PoolWords::Last(words.get(range).unwrap_or_default().iter())
            }
        }
    }

    fn word(text: &str) -> Option<Word> {
        pool_words(&Pool::ALL).find(|word| word.text() == text)
    }

    /// Empty if any word is not in the list, so a typo fails the test that uses it.
    fn phrase(text: &str) -> Vec<Word> {
        text.split(' ')
            .map(word)
            .collect::<Option<_>>()
            .unwrap_or_default()
    }

    fn letters(text: &str) -> Letters {
        text.bytes()
            .try_fold(Letters::default(), |letters, byte| {
                Pool::ALL.typed(&letters, Letter(byte))
            })
            .unwrap_or_default()
    }

    fn texts(offer: &Offer) -> Vec<&'static str> {
        offer.words().map(Word::text).collect()
    }

    /// None unless every word is in the list and there are 12 or 24.
    fn full(text: &str) -> Option<Phrase> {
        let words = phrase(text);
        <[Word; 12]>::try_from(words.as_slice())
            .map(Phrase::Twelve)
            .or_else(|_| <[Word; 24]>::try_from(words.as_slice()).map(Phrase::TwentyFour))
            .ok()
    }

    fn last(phrase: &Phrase) -> Pool {
        phrase
            .at(phrase.words().len() - 1)
            .map_or(Pool::ALL, |at| phrase.pool(at))
    }

    fn candidates(pool: &Pool) -> &[Word] {
        match pool {
            Pool(Kind::Last(words)) => words,
            Pool(Kind::All) => &[],
        }
    }

    /// BIP 39's published English test vectors, never a real seed (spec 03, Secrets).
    const ZEROS_12: &str = "abandon abandon abandon abandon abandon abandon abandon abandon \
                            abandon abandon abandon about";
    const SEVENS_12: &str =
        "legal winner thank year wave sausage worth useful legal winner thank yellow";
    const ZEROS_24: &str = "abandon abandon abandon abandon abandon abandon abandon abandon \
                            abandon abandon abandon abandon abandon abandon abandon abandon \
                            abandon abandon abandon abandon abandon abandon abandon art";

    #[test]
    fn a_phrase_whose_checksum_holds_gives_its_entropy() {
        let entropy = |text| full(text).map(|phrase| Entropy::try_from(&phrase));
        assert_eq!(entropy(ZEROS_12), Some(Ok(Entropy::Twelve([0; TWELVE]))));
        assert_eq!(
            entropy(SEVENS_12),
            Some(Ok(Entropy::Twelve([0x7f; TWELVE])))
        );
        assert_eq!(
            entropy(ZEROS_24),
            Some(Ok(Entropy::TwentyFour([0; TWENTY_FOUR])))
        );
    }

    #[test]
    fn an_entropy_gives_the_phrase_that_gives_it() {
        let cases = [
            (Entropy::Twelve([0; TWELVE]), ZEROS_12),
            (Entropy::Twelve([0x7f; TWELVE]), SEVENS_12),
            (Entropy::TwentyFour([0; TWENTY_FOUR]), ZEROS_24),
        ];
        for (entropy, text) in cases {
            assert_eq!(Some(Phrase::from(&entropy)), full(text), "{entropy:?}");
        }
    }

    #[test]
    fn a_phrase_with_a_wrong_word_is_refused() {
        let wrong = full(&ZEROS_12.replacen("abandon", "ability", 1));
        assert_eq!(
            wrong.map(|wrong| Entropy::try_from(&wrong)),
            Some(Err(Checksum))
        );
    }

    #[test]
    fn the_last_word_has_128_candidates_of_12_and_8_of_24_the_written_one_among_them() {
        for (text, count) in [(ZEROS_12, 128), (SEVENS_12, 128), (ZEROS_24, 8)] {
            let phrase = full(text);
            let pool = phrase.as_ref().map_or(Pool::ALL, last);
            let candidates = candidates(&pool);
            assert_eq!(candidates.len(), count);
            let written = phrase.as_ref().and_then(|phrase| phrase.words().last());
            assert!(written.is_some_and(|last| candidates.contains(last)));
            assert!(candidates.is_sorted());
            let at = phrase
                .as_ref()
                .and_then(|phrase| phrase.at(phrase.words().len() - 1));
            assert!(candidates.iter().all(|&candidate| {
                phrase.clone().zip(at).is_some_and(|(mut tried, at)| {
                    tried.replace(at, candidate);
                    Entropy::try_from(&tried).is_ok()
                })
            }));
        }
    }

    #[test]
    fn a_partial_phrase_leads_once_all_but_its_last_word_are_typed() {
        let words = phrase(ZEROS_24);
        let typed = |taken: usize| {
            words.iter().take(taken).fold(
                Progress::Partial(Partial::new(Count::TwentyFour)),
                |progress, &word| match progress {
                    Progress::Partial(partial) => partial.push(word),
                    Progress::Leading(_) => progress,
                },
            )
        };
        assert!(matches!(typed(22), Progress::Partial(partial) if partial.typed() == 22));
        let leading = match typed(23) {
            Progress::Leading(leading) => Some(leading),
            Progress::Partial(_) => None,
        };
        assert_eq!(leading.as_ref().map(Leading::words), words.get(..23));
        assert_eq!(
            leading.clone().map(|leading| leading.back().typed()),
            Some(22)
        );
        assert_eq!(
            leading
                .zip(words.last())
                .map(|(leading, &last)| leading.with(last)),
            full(ZEROS_24)
        );
    }

    #[test]
    fn only_the_last_place_matches_against_the_candidates() {
        let phrase = full(ZEROS_12);
        let pool = |index| {
            phrase
                .as_ref()
                .and_then(|phrase| phrase.at(index).map(|at| phrase.pool(at)))
        };
        assert_eq!(pool(0), Some(Pool::ALL));
        assert_eq!(pool(10), Some(Pool::ALL));
        assert_eq!(
            pool(11).as_ref().map(candidates).map(<[Word]>::len),
            Some(128)
        );
        assert_eq!(pool(12), None);
    }

    #[test]
    fn four_or_fewer_matches_are_offered_in_list_order() {
        assert_eq!(texts(&Pool::ALL.offer(&letters("zo"))), ["zone", "zoo"]);
        assert_eq!(
            texts(&Pool::ALL.offer(&letters("abs"))),
            ["absent", "absorb", "abstract", "absurd"]
        );
    }

    #[test]
    fn more_matches_show_their_count_unless_the_letters_are_a_word() {
        assert_eq!(Pool::ALL.offer(&Letters::default()), Offer::Count(LIST));
        assert_eq!(Pool::ALL.offer(&letters("ab")), Offer::Count(10));
        assert!(matches!(Pool::ALL.offer(&letters("can")), Offer::Typed(_)));
        assert_eq!(texts(&Pool::ALL.offer(&letters("can"))), ["can"]);
        assert_eq!(texts(&Pool::ALL.offer(&letters("act"))), ["act"]);
    }

    #[test]
    fn a_word_typed_among_more_matches_is_not_a_single_match() {
        assert!(matches!(Pool::ALL.offer(&letters("can")), Offer::Typed(_)));
        assert!(matches!(
            Pool::ALL.offer(&letters("canc")),
            Offer::Words(offered) if offered.iter().count() == 1
        ));
    }

    #[test]
    fn only_letters_that_continue_a_word_are_live() {
        let live = |text: &str| -> String {
            let live = Pool::ALL.live(&letters(text));
            Letter::all()
                .filter(|&letter| live.contains(letter))
                .map(Letter::char)
                .collect()
        };
        assert_eq!(live(""), "abcdefghijklmnopqrstuvwyz");
        assert_eq!(live("zo"), "no");
        assert_eq!(live("zoo"), "");
    }

    #[test]
    fn the_last_words_live_letters_come_from_its_candidates_only() {
        let pool = full(ZEROS_24).map_or(Pool::ALL, |phrase| last(&phrase));
        let live = pool.live(&Letters::default());
        let starts: String = Letter::all()
            .filter(|&letter| live.contains(letter))
            .map(Letter::char)
            .collect();
        let mut firsts: Vec<char> = candidates(&pool)
            .iter()
            .filter_map(|word| word.text().chars().next())
            .collect();
        firsts.dedup();
        assert_eq!(starts, firsts.into_iter().collect::<String>());
    }

    #[test]
    fn four_letters_identify_every_word() {
        assert!(pool_words(&Pool::ALL).all(|word| {
            let text = word.text();
            let prefix = letters(text.get(..4).unwrap_or(text));
            pool_matching(&Pool::ALL, &prefix).count() == 1 || text.len() < 4
        }));
    }

    #[test]
    fn no_letter_continues_a_whole_word_so_letters_never_overfill() {
        assert!(pool_words(&Pool::ALL).all(|word| {
            let typed = letters(word.text());
            typed.as_str() == word.text() && Pool::ALL.live(&typed) == Live(0)
                || word.text().len() < LONGEST
        }));
    }

    #[test]
    fn a_letter_types_only_where_a_word_continues_with_it() {
        let o = Letter(b'o');
        assert_eq!(Pool::ALL.typed(&letters("zo"), o), Some(letters("zoo")));
        assert_eq!(letters("zoo").as_str(), "zoo");
        assert_eq!(Pool::ALL.typed(&letters("zoo"), o), None);
        assert_eq!(Pool::ALL.typed(&Letters::default(), Letter(b'x')), None);
        let mut typed = letters("abcdefg");
        assert_eq!(typed.as_str(), "");
        typed = letters("abstract");
        typed.pop();
        assert_eq!(typed.as_str(), "abstrac");
    }

    #[test]
    fn letters_and_offers_equal_by_what_they_hold() {
        let mut typed = letters("ab");
        typed.pop();
        assert_eq!(typed, letters("a"));
        let alone = Pool::ALL.offer(&letters("can"));
        assert_eq!(alone, word("can").map_or(Offer::Count(0), Offer::Typed));
    }

    #[test]
    fn debug_shows_no_word_and_no_letter() {
        let shown = format!(
            "{:?} {:?} {:?} {:?} {:?} {:?}",
            word("zoo"),
            letters("zo"),
            Pool::ALL.offer(&letters("zo")),
            Pool::ALL.offer(&letters("ab")),
            Pool::ALL.offer(&letters("can")),
            Pool::ALL.live(&letters("zo"))
        );
        assert_eq!(
            shown,
            "Some(Word(..)) Letters(2) Words(Offered(2 words)) Count(..) Typed(Word(..)) \
             Live(2 letters)"
        );
    }

    #[test]
    fn word_list_is_strictly_sorted_lowercase_ascii() {
        let words = list();
        assert!(words.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(
            words
                .iter()
                .all(|word| !word.is_empty() && word.bytes().all(|b| b.is_ascii_lowercase()))
        );
    }

    fn linear_offer(pool: &Pool, letters: &Letters) -> Offer {
        let mut offered = [None; OFFERED];
        let typed = letters.as_str();
        let (count, exact) = pool_words(pool)
            .filter(|word| word.text().starts_with(typed))
            .fold((0, None), |(count, exact), word| {
                if let Some(slot) = offered.get_mut(count) {
                    *slot = Some(word);
                }
                let exact = exact.or_else(|| (word.text() == typed).then_some(word));
                (count + 1, exact)
            });
        if count <= OFFERED {
            return Offer::Words(Offered(offered));
        }
        match exact {
            None => Offer::Count(count),
            Some(word) => Offer::Typed(word),
        }
    }

    fn linear_live(pool: &Pool, letters: &Letters) -> Live {
        let typed = letters.as_str();
        Live(
            pool_words(pool)
                .filter(|word| word.text().starts_with(typed))
                .filter_map(|word| word.text().as_bytes().get(letters.len).copied())
                .fold(0, |live, byte| live | Letter(byte).bit()),
        )
    }

    fn linear_typed(pool: &Pool, letters: &Letters, letter: Letter) -> Option<Letters> {
        let typed = letters.as_str();
        pool_words(pool)
            .filter(|word| word.text().starts_with(typed))
            .find(|word| word.text().as_bytes().get(letters.len) == Some(&letter.0))
            .and_then(|_| letters.with(letter))
    }

    #[test]
    fn binary_search_matches_linear_scan_across_all_prefixes_and_last_pools() {
        let check_pool = |pool: &Pool, check_typed_all: bool| {
            let empty = Letters::default();
            assert_eq!(pool.offer(&empty), linear_offer(pool, &empty));
            assert_eq!(pool.live(&empty), linear_live(pool, &empty));
            for letter in Letter::all() {
                assert_eq!(
                    pool.typed(&empty, letter),
                    linear_typed(pool, &empty, letter)
                );
            }
            let mut seen = std::collections::BTreeSet::new();
            for word in pool_words(pool) {
                let text = word.text();
                for len in 1..=text.len() {
                    let Some(prefix) = text.get(..len) else {
                        continue;
                    };
                    if !seen.insert(prefix) {
                        continue;
                    }
                    let typed = letters(prefix);
                    assert_eq!(pool.offer(&typed), linear_offer(pool, &typed), "{prefix}");
                    assert_eq!(pool.live(&typed), linear_live(pool, &typed), "{prefix}");
                    let fast_matches: Vec<Word> = pool_matching(pool, &typed).collect();
                    let slow_matches: Vec<Word> = pool_words(pool)
                        .filter(|w| w.text().starts_with(prefix))
                        .collect();
                    assert_eq!(fast_matches, slow_matches, "{prefix}");
                    if check_typed_all || len <= 2 {
                        for letter in Letter::all() {
                            assert_eq!(
                                pool.typed(&typed, letter),
                                linear_typed(pool, &typed, letter),
                                "{prefix}+{:?}",
                                letter.char()
                            );
                        }
                    }
                }
            }
        };

        check_pool(&Pool::ALL, false);
        for text in [ZEROS_12, SEVENS_12, ZEROS_24] {
            let phrase = full(text).unwrap();
            let pool = last(&phrase);
            check_pool(&pool, true);
        }
    }
}
