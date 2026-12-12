//! Spec 03, The stored seed and Importing: a seed's entropy and words, the letters typed for a
//! word, and the value NVS keeps, over arbitrary entropy, letters and bytes.

use bip39::{Language, Mnemonic};
use emlit_seed::words::{LONGEST, Letter, Letters, OFFERED, Offer, Phrase, Pool, Word};
use emlit_seed::{Backup, Entropy, STORED_MAX, Stored, TWELVE, TWENTY_FOUR, Unreadable, VERSION};
use proptest::prelude::*;

fn entropy() -> impl Strategy<Value = Entropy> {
    prop_oneof![
        any::<[u8; TWELVE]>().prop_map(Entropy::Twelve),
        any::<[u8; TWENTY_FOUR]>().prop_map(Entropy::TwentyFour),
    ]
}

/// A stored value's bytes with one byte changed, cut short, or run long.
fn corrupted(value: Vec<u8>) -> impl Strategy<Value = Vec<u8>> {
    let len = value.len();
    prop_oneof![
        (0..len, any::<u8>()).prop_map({
            let value = value.clone();
            move |(at, byte)| {
                let changed = |(index, &old)| if index == at { byte } else { old };
                value.iter().enumerate().map(changed).collect()
            }
        }),
        (0..len).prop_map({
            let value = value.clone();
            move |cut| value.iter().take(cut).copied().collect()
        }),
        prop::collection::vec(any::<u8>(), 1..=STORED_MAX).prop_map(move |more| [
            value.as_slice(),
            &more
        ]
        .concat()),
    ]
}

fn stored() -> impl Strategy<Value = Stored> {
    (
        prop_oneof![Just(Backup::Acknowledged), Just(Backup::Shown)],
        entropy(),
    )
        .prop_map(|(backup, entropy)| Stored { backup, entropy })
}

/// Letters picked by their place in a to z, each typed if it continues a word of `pool`.
fn typed<'a>(pool: &'a Pool, picks: &'a [usize]) -> impl Iterator<Item = (Letters, Letter)> + 'a {
    picks
        .iter()
        .filter_map(|&pick| Letter::all().nth(pick % 26))
        .scan(Letters::default(), move |letters, letter| {
            let before = letters.clone();
            if let Some(next) = pool.typed(letters, letter) {
                *letters = next;
            }
            Some((before, letter))
        })
}

fn texts(offer: &Offer) -> Vec<&'static str> {
    offer.words().map(Word::text).collect()
}

proptest! {
    #[test]
    fn entropy_gives_bip39s_words_and_its_words_give_it_back(entropy in entropy()) {
        let phrase = Phrase::from(&entropy);
        let words = phrase.words().iter().map(|word| word.text()).collect::<Vec<_>>();
        let mnemonic = Mnemonic::from_entropy_in(Language::English, entropy.reveal())
            .map_err(|error| TestCaseError::fail(format!("{error:?}")))?;
        prop_assert_eq!(words, mnemonic.words().collect::<Vec<_>>());
        prop_assert_eq!(Entropy::try_from(&phrase), Ok(entropy));
    }

    #[test]
    fn a_phrase_with_a_word_changed_never_gives_the_same_entropy(
        entropy in entropy(),
        other in entropy(),
        at: usize,
        from: usize,
    ) {
        let mut phrase = Phrase::from(&entropy);
        let words = Phrase::from(&other).words().to_vec();
        let word = words[from % words.len()];
        let at = phrase.at(at % phrase.words().len()).ok_or_else(|| TestCaseError::fail("no place"))?;
        prop_assume!(phrase.words()[at.index()] != word);
        phrase.replace(at, word);
        prop_assert_ne!(Entropy::try_from(&phrase), Ok(entropy));
    }

    #[test]
    fn typed_letters_always_start_a_word_and_type_only_where_one_continues(
        picks in prop::collection::vec(0..26_usize, 0..16),
    ) {
        for (letters, letter) in typed(&Pool::ALL, &picks) {
            let next = Pool::ALL.typed(&letters, letter);
            prop_assert_eq!(next.is_some(), Pool::ALL.live(&letters).contains(letter));
            if let Some(next) = next {
                prop_assert_eq!(next.as_str(), format!("{}{}", letters.as_str(), letter.char()));
                prop_assert!(next.as_str().len() <= LONGEST);
            }
            let offer = Pool::ALL.offer(&letters);
            match &offer {
                Offer::Count(count) => prop_assert!(*count > OFFERED),
                Offer::Typed(word) => prop_assert_eq!(word.text(), letters.as_str()),
                Offer::Words(_) => prop_assert!((1..=OFFERED).contains(&texts(&offer).len())),
            }
            prop_assert!(texts(&offer).iter().all(|text| text.starts_with(letters.as_str())));
            prop_assert_eq!(format!("{letters:?}"), format!("Letters({})", letters.as_str().len()));
        }
    }

    #[test]
    fn every_last_word_offered_completes_a_phrase_whose_checksum_holds(
        entropy in entropy(),
        picks in prop::collection::vec(0..26_usize, 0..8),
    ) {
        let phrase = Phrase::from(&entropy);
        let last = phrase.at(phrase.words().len() - 1).ok_or_else(|| TestCaseError::fail("no last place"))?;
        let pool = phrase.pool(last);
        let letters = typed(&pool, &picks).last().map_or_else(Letters::default, |(letters, letter)| {
            pool.typed(&letters, letter).unwrap_or(letters)
        });
        let offer = pool.offer(&letters);
        for word in offer.words() {
            let mut completed = phrase.clone();
            completed.replace(last, word);
            prop_assert!(Entropy::try_from(&completed).is_ok());
        }
        let written = phrase.words()[last.index()];
        let mut typing = written.text().bytes().filter_map(|byte| Letter::all().find(|letter| letter.char() == char::from(byte)));
        let typed = typing.try_fold(Letters::default(), |letters, letter| pool.typed(&letters, letter));
        prop_assert!(typed.is_some());
    }

    #[test]
    fn entropy_debug_shows_its_word_count_only(entropy in entropy()) {
        prop_assert_eq!(format!("{entropy:?}"), format!("Entropy({} words)", entropy.words()));
    }

    #[test]
    fn a_stored_seed_reads_back_as_written(stored in stored()) {
        let bytes = Vec::from(&stored);
        prop_assert!(bytes.len() <= STORED_MAX);
        prop_assert_eq!(Stored::try_from(bytes.as_slice()), Ok(stored));
    }

    #[test]
    fn a_stored_value_reads_only_as_the_seed_that_writes_it(
        bytes in prop_oneof![
            prop::collection::vec(any::<u8>(), 0..=2 * STORED_MAX),
            stored().prop_flat_map(|stored| corrupted(Vec::from(&stored))),
        ],
    ) {
        match Stored::try_from(bytes.as_slice()) {
            Ok(stored) => prop_assert_eq!(Vec::from(&stored), bytes),
            Err(Unreadable::Long { len }) => prop_assert!(len == bytes.len() && len > STORED_MAX),
            Err(_) => prop_assert!(bytes.len() <= STORED_MAX),
        }
    }

    /// Spec 03: it names "the length and any version it read, never the contents".
    #[test]
    fn an_unreadable_value_is_named_by_its_length_version_and_backup_byte_alone(
        stored in stored(),
        version in prop_oneof![Just(VERSION), any::<u8>()],
        backup in prop_oneof![0..=2_u8, any::<u8>()],
        cut in prop_oneof![Just(STORED_MAX), 0..=STORED_MAX],
        filler: u8,
    ) {
        let written = Vec::from(&stored);
        let header = [version, backup];
        let mut bytes = written.clone();
        bytes.truncate(cut.min(written.len()));
        bytes.iter_mut().zip(header).for_each(|(byte, value)| *byte = value);
        let refilled = bytes
            .iter()
            .enumerate()
            .map(|(at, &byte)| if at < header.len() { byte } else { filler })
            .collect::<Vec<_>>();
        let read = Stored::try_from(bytes.as_slice());
        prop_assert_eq!(read.is_ok(), Stored::try_from(refilled.as_slice()).is_ok());
        if let (Err(error), Err(again)) = (read, Stored::try_from(refilled.as_slice())) {
            prop_assert_eq!(&error, &again);
            let text = error.to_string();
            prop_assert!(text.contains(&format!("{} bytes", bytes.len())), "{text}");
            if bytes.first().is_some_and(|&found| found != VERSION) {
                prop_assert!(matches!(error, Unreadable::Version { .. }), "{error:?}");
            }
        }
    }
}
