//! Spec 03, Where setup sits in the boot: what Create, Acknowledge and Import do to the seed's
//! slot.

use crate::{Backup, Entropy, Stored};

/// What Create does with the slot it finds.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Create {
    /// The slot is empty: draw a seed and store it, its backup shown.
    Draw,
    /// The slot holds an acknowledged seed, which is never replaced.
    Refused,
    /// The slot holds a seed whose backup is shown: answer with it, drawing nothing.
    Show(Entropy),
}

/// Create over `slot`, whatever word count it asks for.
pub fn create(slot: Option<&Stored>) -> Create {
    match slot {
        None => Create::Draw,
        Some(Stored {
            backup: Backup::Acknowledged,
            ..
        }) => Create::Refused,
        Some(Stored {
            backup: Backup::Shown,
            entropy,
        }) => Create::Show(entropy.clone()),
    }
}

/// Why the slot holds no backup still owed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Unowed {
    Absent,
    Acknowledged,
    /// The slot holds another seed than the one whose backup is confirmed.
    Differs,
}

/// The seed whose backup `slot` still owes, the only one whose words a running board shows.
pub fn owed(slot: Option<&Stored>) -> Result<&Entropy, Unowed> {
    match slot {
        None => Err(Unowed::Absent),
        Some(Stored {
            backup: Backup::Acknowledged,
            ..
        }) => Err(Unowed::Acknowledged),
        Some(Stored {
            backup: Backup::Shown,
            entropy,
        }) => Ok(entropy),
    }
}

/// What to write over `slot` once the words of `entropy` are written down.
pub fn confirm(slot: Option<&Stored>, entropy: &Entropy) -> Result<Stored, Unowed> {
    let held = owed(slot)?;
    if held == entropy {
        Ok(Stored {
            backup: Backup::Acknowledged,
            entropy: entropy.clone(),
        })
    } else {
        Err(Unowed::Differs)
    }
}

/// A request to store a seed with its backup acknowledged, then restart.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Store {
    /// The backup of this seed, which the slot holds shown, is written down.
    Acknowledge(Entropy),
    /// This seed, into an empty slot.
    Import(Entropy),
}

impl Store {
    const fn entropy(&self) -> &Entropy {
        match self {
            Self::Acknowledge(entropy) | Self::Import(entropy) => entropy,
        }
    }
}

/// What a store does with the slot it finds.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Storing {
    /// The slot already holds the seed acknowledged: restart as if it had stored.
    Held,
    Refused(Refusal),
    /// Write this value over the slot, then restart.
    Write(Stored),
}

/// Why a store writes nothing and does not restart.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Refusal {
    /// Acknowledge found no seed.
    Absent,
    /// The slot holds another value, and a seed is never replaced.
    Differs,
}

/// `store` over `slot`, whose seed is never replaced, only its backup acknowledged.
pub fn store(slot: Option<&Stored>, store: &Store) -> Storing {
    let acknowledged = Stored {
        backup: Backup::Acknowledged,
        entropy: store.entropy().clone(),
    };
    match (slot, store) {
        (Some(held), _) if *held == acknowledged => Storing::Held,
        (None, Store::Import(_)) => Storing::Write(acknowledged),
        (
            Some(Stored {
                backup: Backup::Shown,
                entropy,
            }),
            Store::Acknowledge(acknowledging),
        ) if entropy == acknowledging => Storing::Write(acknowledged),
        (None, Store::Acknowledge(_)) => Storing::Refused(Refusal::Absent),
        (Some(_), Store::Acknowledge(_) | Store::Import(_)) => Storing::Refused(Refusal::Differs),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Entropy of BIP 39's published English test vectors, never a real seed (spec 03, Secrets).
    const ZEROS: Entropy = Entropy::Twelve([0; 16]);
    const SEVENS: Entropy = Entropy::TwentyFour([0x7f; 32]);

    const fn shown(entropy: Entropy) -> Stored {
        Stored {
            backup: Backup::Shown,
            entropy,
        }
    }

    const fn acknowledged(entropy: Entropy) -> Stored {
        Stored {
            backup: Backup::Acknowledged,
            entropy,
        }
    }

    #[test]
    fn only_a_shown_seed_owes_its_backup() {
        assert_eq!(owed(None), Err(Unowed::Absent));
        assert_eq!(owed(Some(&acknowledged(ZEROS))), Err(Unowed::Acknowledged));
        assert_eq!(owed(Some(&shown(SEVENS))), Ok(&SEVENS));
    }

    #[test]
    fn a_backup_is_confirmed_only_for_the_seed_that_owes_it() {
        assert_eq!(
            confirm(Some(&shown(ZEROS)), &ZEROS),
            Ok(acknowledged(ZEROS))
        );
        assert_eq!(confirm(Some(&shown(ZEROS)), &SEVENS), Err(Unowed::Differs));
        assert_eq!(
            confirm(Some(&acknowledged(ZEROS)), &ZEROS),
            Err(Unowed::Acknowledged)
        );
        assert_eq!(confirm(None, &ZEROS), Err(Unowed::Absent));
    }

    #[test]
    fn create_draws_only_into_an_empty_slot() {
        assert_eq!(create(None), Create::Draw);
        assert_eq!(create(Some(&acknowledged(ZEROS))), Create::Refused);
    }

    #[test]
    fn create_over_a_shown_seed_answers_with_it_and_draws_nothing() {
        assert_eq!(create(Some(&shown(SEVENS))), Create::Show(SEVENS));
    }

    #[test]
    fn import_writes_into_an_empty_slot_acknowledged() {
        assert_eq!(
            store(None, &Store::Import(ZEROS)),
            Storing::Write(acknowledged(ZEROS))
        );
    }

    #[test]
    fn acknowledge_writes_the_shown_seed_acknowledged() {
        assert_eq!(
            store(Some(&shown(ZEROS)), &Store::Acknowledge(ZEROS)),
            Storing::Write(acknowledged(ZEROS))
        );
    }

    #[test]
    fn a_store_of_the_seed_the_slot_holds_acknowledged_stores_nothing_more_and_restarts() {
        assert_eq!(
            [Store::Acknowledge(ZEROS), Store::Import(ZEROS)]
                .map(|request| store(Some(&acknowledged(ZEROS)), &request)),
            [Storing::Held, Storing::Held]
        );
    }

    #[test]
    fn acknowledge_with_no_seed_stored_is_refused() {
        assert_eq!(
            store(None, &Store::Acknowledge(ZEROS)),
            Storing::Refused(Refusal::Absent)
        );
    }

    #[test]
    fn a_store_over_a_different_value_is_refused() {
        let cases = [
            (shown(ZEROS), Store::Acknowledge(SEVENS)),
            (shown(ZEROS), Store::Import(ZEROS)),
            (shown(ZEROS), Store::Import(SEVENS)),
            (acknowledged(ZEROS), Store::Acknowledge(SEVENS)),
            (acknowledged(ZEROS), Store::Import(SEVENS)),
        ];
        for (held, request) in cases {
            assert_eq!(
                store(Some(&held), &request),
                Storing::Refused(Refusal::Differs),
                "{held:?}, {request:?}"
            );
        }
    }
}
