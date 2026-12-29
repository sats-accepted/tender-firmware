//! Spec 01, Screens: an error as one line of text, the way the screens and the console show it.

use core::fmt::Write;
use core::ops::ControlFlow;

use crate::boundary::REASON_MAX;
use crate::text;

const CHAIN_MAX_CHARS: usize = 512;

/// The error and its causes, outermost first, joined by ": ", each cut to `REASON_MAX`
/// characters and the whole to `CHAIN_MAX_CHARS`.
#[must_use]
pub fn chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut whole = BoundedWriter::new(CHAIN_MAX_CHARS);
    // A `Break` only ends the walk: what was cut is already marked in `whole`.
    let _ = core::iter::successors(Some(error), |error| error.source())
        .enumerate()
        .try_for_each(|(index, cause)| {
            let mut one = BoundedWriter::new(REASON_MAX);
            one.stream(&cause);
            whole.stream(&if index == 0 { "" } else { ": " });
            whole.stream(&one.finish());
            if whole.room == 0 {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        });
    whole.finish()
}

/// Keeps the first `max` characters written to it, and one more to show there were more.
struct BoundedWriter {
    kept: String,
    max: usize,
    room: usize,
}

impl BoundedWriter {
    const fn new(max: usize) -> Self {
        Self {
            kept: String::new(),
            max,
            room: max.saturating_add(1),
        }
    }

    fn stream(&mut self, value: &impl core::fmt::Display) {
        // `write_str` never fails, so an error is the value's own, and what it wrote stays.
        let _ = write!(self, "{value}");
    }

    /// What was kept, ending in "..." if anything was cut.
    fn finish(&self) -> String {
        text::cut(&self.kept, self.max)
    }
}

impl Write for BoundedWriter {
    fn write_str(&mut self, part: &str) -> core::fmt::Result {
        let room = self.room;
        self.kept
            .extend(part.chars().take(room).inspect(|_| self.room -= 1));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, thiserror::Error)]
    #[error("reading the frame")]
    struct Outer(#[source] std::io::Error);

    #[test]
    fn an_error_reads_outermost_first_with_each_cause_after_it() {
        let error = Outer(std::io::Error::other("cut off"));
        assert_eq!(chain(&error), "reading the frame: cut off");
    }

    /// `part`, `times` over, written one piece at a time.
    #[derive(Debug)]
    struct Repeated {
        part: &'static str,
        times: usize,
    }

    impl core::fmt::Display for Repeated {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            (0..self.times).try_for_each(|_| f.write_str(self.part))
        }
    }

    impl std::error::Error for Repeated {}

    #[derive(Debug, thiserror::Error)]
    #[error("{text}")]
    struct Link {
        text: String,
        #[source]
        source: Option<Box<Link>>,
    }

    fn links(texts: impl DoubleEndedIterator<Item = String>) -> Link {
        texts
            .rev()
            .fold(None, |source, text| Some(Box::new(Link { text, source })))
            .map(|link| *link)
            .expect("at least one link")
    }

    fn cut_x(kept: usize) -> String {
        format!("{}...", "x".repeat(kept))
    }

    #[test]
    fn a_huge_cause_is_cut_without_being_held() {
        let huge = Repeated {
            part: "xxxxxxxxxxxxxxxx",
            times: 1 << 18,
        };
        assert_eq!(chain(&huge), cut_x(REASON_MAX - 3));
        let mut writer = BoundedWriter::new(REASON_MAX);
        writer.stream(&huge);
        assert_eq!(writer.kept.len(), REASON_MAX + 1);
        assert!(writer.kept.capacity() <= 2 * (REASON_MAX + 1));
    }

    #[test]
    fn a_cause_of_the_most_characters_is_whole() {
        let exact = Repeated {
            part: "x",
            times: REASON_MAX,
        };
        assert_eq!(chain(&exact), "x".repeat(REASON_MAX));
        let over = Repeated {
            part: "x",
            times: REASON_MAX + 1,
        };
        assert_eq!(chain(&over), cut_x(REASON_MAX - 3));
        let empty = links([String::new(), "inner".to_owned()].into_iter());
        assert_eq!(chain(&empty), ": inner");
    }

    #[test]
    fn an_oversized_cause_leaves_the_outer_ones_whole() {
        #[derive(Debug, thiserror::Error)]
        #[error("payment record delete")]
        struct Record(#[source] std::io::Error);

        let error = Record(std::io::Error::other("x".repeat(10_000)));
        assert_eq!(
            chain(&error),
            format!("payment record delete: {}", cut_x(REASON_MAX - 3))
        );
        let oversized_outer = links(["x".repeat(10_000), "disk full".to_owned()].into_iter());
        assert_eq!(
            chain(&oversized_outer),
            format!("{}: disk full", cut_x(REASON_MAX - 3))
        );
    }

    #[test]
    fn a_long_chain_is_cut_at_the_chain_limit() {
        let exact = links(
            [
                "a".repeat(158),
                "b".repeat(158),
                "c".repeat(158),
                "d".repeat(32),
            ]
            .into_iter(),
        );
        let exact_text = chain(&exact);
        assert_eq!(exact_text.chars().count(), CHAIN_MAX_CHARS);
        assert!(!exact_text.ends_with("..."));
        let over = links(
            [
                "a".repeat(158),
                "b".repeat(158),
                "c".repeat(158),
                "d".repeat(33),
            ]
            .into_iter(),
        );
        let over_text = chain(&over);
        assert_eq!(over_text.chars().count(), CHAIN_MAX_CHARS);
        assert!(over_text.ends_with("..."));
        let tight = links(
            [
                "a".repeat(158),
                "b".repeat(158),
                "c".repeat(158),
                "d".repeat(31),
                "e".repeat(10),
            ]
            .into_iter(),
        );
        let tight_text = chain(&tight);
        assert_eq!(tight_text.chars().count(), CHAIN_MAX_CHARS);
        assert!(tight_text.ends_with("..."));

        let error = links((0..1_000).map(|_| "x".repeat(100)));
        let text = chain(&error);
        assert_eq!(text.chars().count(), CHAIN_MAX_CHARS);
        let whole = vec!["x".repeat(100); 6].join(": ");
        let kept: String = whole.chars().take(CHAIN_MAX_CHARS - 3).collect();
        assert_eq!(text, format!("{kept}..."));
    }

    #[test]
    fn a_cut_falls_between_multi_byte_characters() {
        let wide = Repeated {
            part: "é₿",
            times: 1_000,
        };
        let text = chain(&wide);
        assert_eq!(text.chars().count(), REASON_MAX);
        assert_eq!(text, format!("{}é...", "é₿".repeat((REASON_MAX - 3) / 2)));
    }
}
