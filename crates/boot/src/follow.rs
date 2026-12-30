//! Spec 01, Screens: what the node does after each try at following the invoice on the screen.

use core::time::Duration;

use tender_fw_ui::{NoPayment, Paid, Reason};

/// The longest wait before the node asks again about a claim in progress (spec 01, Screens).
const LONGEST_WAIT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Followed {
    Claiming,
    Expired,
    Failed(Reason),
    Paid(Paid),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FollowStep {
    Answer(Result<Paid, NoPayment>),
    Retry(Duration),
}

/// `retries` counts the tries before the one that ended as `followed`.
#[must_use]
pub fn follow_step(followed: Followed, retries: u32) -> FollowStep {
    match followed {
        Followed::Claiming => FollowStep::Retry(backoff(retries)),
        Followed::Expired => FollowStep::Answer(Err(NoPayment::Expired)),
        Followed::Failed(reason) => FollowStep::Answer(Err(NoPayment::Node { reason })),
        Followed::Paid(paid) => FollowStep::Answer(Ok(paid)),
    }
}

/// 1 s, doubling with each of `retries` up to [`LONGEST_WAIT`].
fn backoff(retries: u32) -> Duration {
    1_u64.checked_shl(retries).map_or(LONGEST_WAIT, |seconds| {
        Duration::from_secs(seconds).min(LONGEST_WAIT)
    })
}

#[cfg(test)]
mod tests {
    use tender_fw_ui::Msat;

    use super::*;

    #[test]
    fn follow_step_retries_claiming_and_answers_every_end() {
        let paid = Paid::new(Msat(19_800_000), Msat(200_000));
        assert_eq!(
            follow_step(Followed::Claiming, 0),
            FollowStep::Retry(Duration::from_secs(1))
        );
        for (followed, end) in [
            (Followed::Expired, Err(NoPayment::Expired)),
            (
                Followed::Failed("offline".into()),
                Err(NoPayment::Node {
                    reason: "offline".into(),
                }),
            ),
            (Followed::Paid(paid), Ok(paid)),
        ] {
            for retries in [0, 7, u32::MAX] {
                assert_eq!(
                    follow_step(followed.clone(), retries),
                    FollowStep::Answer(end.clone())
                );
            }
        }
    }

    #[test]
    fn the_backoff_doubles_to_30_s_and_stays() {
        let seconds = |retries| backoff(retries).as_secs();
        assert_eq!([0, 1, 2, 3, 4, 5, 6].map(seconds), [1, 2, 4, 8, 16, 30, 30]);
        assert!((5..200).all(|retries| seconds(retries) == 30));
        assert_eq!([u32::MAX - 1, u32::MAX].map(seconds), [30, 30]);
    }
}
