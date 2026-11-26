//! Spec 01, Screens: an error as one line of text, the way the screens and the console show it.

/// The error and its causes, outermost first, joined by ": ".
#[must_use]
pub fn chain(error: &(dyn std::error::Error + 'static)) -> String {
    core::iter::successors(Some(error), |error| error.source())
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(": ")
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
}
