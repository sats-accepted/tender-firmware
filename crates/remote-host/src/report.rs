//! Spec 05, The host program: the one line a step's end writes on stdout.

use core::time::Duration;

/// `ok` or `failed`, the step, where the log stood and how long it took, then `rest`.
#[must_use]
pub fn report(verb: &str, at: u64, took: Duration, result: Result<&str, &str>) -> String {
    let millis = took.as_millis();
    let line = match result {
        Ok("") => format!("ok {verb} at={at} ms={millis}"),
        Ok(rest) => format!("ok {verb} at={at} ms={millis} {rest}"),
        Err(cause) => format!("failed {verb} at={at} ms={millis}: {cause}"),
    };
    // A log line or a code's text may hold anything, and a report is one line.
    line.replace(['\n', '\r'], " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_is_one_line() {
        let took = Duration::from_millis(102);
        assert_eq!(
            [
                report("tap", 7, took, Ok("")),
                report("shot", 7, took, Ok("qr=a\nb")),
                report("tap", 7, took, Err("no")),
            ],
            [
                "ok tap at=7 ms=102",
                "ok shot at=7 ms=102 qr=a b",
                "failed tap at=7 ms=102: no",
            ]
        );
    }
}
