//! Spec 00, Boundaries & constraints: fails a firmware image with a stack frame of emlit's past its
//! limit, from its dumped `.stack_sizes` section, named by the argument, and `nm`'s symbols on
//! stdin.

use std::io::BufRead;
use std::path::PathBuf;
use std::process::ExitCode;

use tender_fw_frames::{Allowed, Malformed, NoneOfEmlits, Report, Rules, Sizes, Unreadable, check};

const RULES: Rules = Rules {
    // An eighth of the main task's stack and of the UI thread's.
    limit: 2 * 1024,
    allowed: &[
        Allowed {
            function: "tender_fw_esp32p4::bring_up",
            limit: 3 * 1024,
            reason: "the boot's steps inline into one frame, on main's 16 KiB",
        },
        Allowed {
            function: "tender_fw_esp32p4::node::run",
            limit: 3 * 1024 + 512,
            reason: "the node's start and serve loop, on its own 160 KiB",
        },
        Allowed {
            function: "tender_fw_esp32p4::start_ui::{closure#0}",
            limit: 3 * 1024 + 512,
            reason: "the UI's loop, the outermost frame of its own 16 KiB",
        },
    ],
};

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("no .stack_sizes file named")]
    NoSection,
    #[error("reading {}", path.display())]
    Section {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    Malformed(#[from] Malformed),
    #[error("reading the symbols")]
    Symbols(#[source] std::io::Error),
    #[error(transparent)]
    NoneOfEmlits(#[from] NoneOfEmlits),
    #[error(transparent)]
    Unreadable(#[from] Unreadable),
}

fn report() -> Result<Report, Error> {
    let path = PathBuf::from(std::env::args_os().nth(1).ok_or(Error::NoSection)?);
    let section = std::fs::read(&path).map_err(|source| Error::Section { path, source })?;
    let sizes = Sizes::read(&section)?;
    let functions = std::io::stdin()
        .lock()
        .lines()
        .filter_map(|line| {
            line.map_err(Error::Symbols)
                .and_then(|line| Ok(sizes.function(&line)?))
                .transpose()
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(check(functions, RULES)?)
}

fn main() -> ExitCode {
    let report = match report() {
        Ok(report) => report,
        Err(error) => {
            let cause = std::error::Error::source(&error)
                .map_or_else(String::new, |cause| format!(": {cause}"));
            eprintln!("stack frames: {error}{cause}");
            return ExitCode::FAILURE;
        }
    };
    print!("{report}");
    let failures = report.failures();
    for failure in &failures {
        eprintln!("stack frames: {failure}");
    }
    if failures.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
