//! Spec 00, Boundaries & constraints: whether emlit's functions in a firmware image keep their
//! stack frames within their limits.

mod image;
mod owner;

use core::fmt;

pub use image::{Function, Malformed, Sizes, Unreadable};
pub use owner::{Owner, owner};

/// Frames listed for emlit's own functions, and for libraries'.
const OWN_SHOWN: usize = 10;
const LIBRARY_SHOWN: usize = 5;

/// A function of emlit's allowed a larger frame than the rest.
#[derive(Clone, Copy, Debug)]
pub struct Allowed {
    /// As [`Owner::Emlit`] names it.
    pub function: &'static str,
    /// In bytes.
    pub limit: u32,
    pub reason: &'static str,
}

#[derive(Clone, Copy, Debug)]
pub struct Rules {
    /// The largest frame, in bytes, a function of emlit's may have unless it is allowed one.
    pub limit: u32,
    pub allowed: &'static [Allowed],
}

/// Why an image could not be checked, as opposed to failing its check.
#[derive(Debug, thiserror::Error, Eq, PartialEq)]
#[error("none of the {functions} functions read is emlit's")]
pub struct NoneOfEmlits {
    pub functions: usize,
}

#[derive(Debug, Eq, PartialEq)]
struct Named<F> {
    name: String,
    frame: F,
}

/// What [`check`] found; its `Display` is what the recipe prints. Each list holds a name once.
#[derive(Debug)]
pub struct Report {
    rules: Rules,
    /// Emlit's functions, one with no recorded frame first and then the largest.
    own: Vec<Named<Option<u32>>>,
    /// Libraries' functions past the limit whose names hold a type or closure of emlit's.
    over_emlits: Vec<Named<u32>>,
    /// Libraries' functions, largest frame first.
    libraries: Vec<Named<u32>>,
    /// Libraries' functions rustc recorded no frame for.
    unrecorded: usize,
}

impl Rules {
    fn allowed(&self, function: &str) -> Option<&Allowed> {
        self.allowed
            .iter()
            .find(|allowed| allowed.function == function)
    }

    fn limit_of(&self, function: &str) -> u32 {
        self.allowed(function)
            .map_or(self.limit, |allowed| allowed.limit)
    }
}

/// Sorts `functions` into emlit's and libraries', for [`Report::failures`] to judge.
pub fn check(
    functions: impl IntoIterator<Item = Function>,
    rules: Rules,
) -> Result<Report, NoneOfEmlits> {
    let mut report = Report {
        rules,
        own: Vec::new(),
        over_emlits: Vec::new(),
        libraries: Vec::new(),
        unrecorded: 0,
    };
    let mut read = 0_usize;
    for Function { name, frame } in functions {
        read = read.saturating_add(1);
        match (owner(&name), frame) {
            (Owner::Emlit(name), frame) => report.own.push(Named { name, frame }),
            (Owner::Library { .. }, None) => {
                report.unrecorded = report.unrecorded.saturating_add(1);
            }
            (Owner::Library { path, over_emlits }, Some(frame)) => {
                if over_emlits && frame > rules.limit {
                    report.over_emlits.push(Named {
                        name: path.clone(),
                        frame,
                    });
                }
                report.libraries.push(Named { name: path, frame });
            }
        }
    }
    if report.own.is_empty() {
        return Err(NoneOfEmlits { functions: read });
    }
    // An unrecorded frame ranks above any size.
    largest_of_each(&mut report.own, |frame| (frame.is_none(), *frame));
    largest_of_each(&mut report.over_emlits, |frame| *frame);
    largest_of_each(&mut report.libraries, |frame| *frame);
    Ok(report)
}

/// Keeps the highest-ranked frame under each name, then orders by rank, highest first.
fn largest_of_each<F, R: Ord>(list: &mut Vec<Named<F>>, rank: impl Fn(&F) -> R) {
    list.sort_unstable_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| rank(&b.frame).cmp(&rank(&a.frame)))
    });
    list.dedup_by(|later, first| later.name == first.name);
    list.sort_unstable_by(|a, b| {
        rank(&b.frame)
            .cmp(&rank(&a.frame))
            .then_with(|| a.name.cmp(&b.name))
    });
}

impl Report {
    /// A line for each function of emlit's past its limit, or with no recorded frame.
    pub fn failures(&self) -> Vec<String> {
        self.own
            .iter()
            .filter_map(|Named { name, frame }| {
                let limit = self.rules.limit_of(name);
                match *frame {
                    None => Some(format!("{name}: rustc recorded no frame for it")),
                    Some(bytes) if bytes > limit => Some(format!(
                        "{name}: frame of {bytes} B, over its {limit} B limit"
                    )),
                    Some(_) => None,
                }
            })
            .collect()
    }

    /// Allowances no function needs: none of that name has a frame past the common limit.
    fn unused(&self) -> impl Iterator<Item = &Allowed> {
        self.rules.allowed.iter().filter(|allowed| {
            !self
                .own
                .iter()
                .any(|named| named.name == allowed.function && named.frame > Some(self.rules.limit))
        })
    }
}

fn line(f: &mut fmt::Formatter<'_>, bytes: Option<u32>, name: &str) -> fmt::Result {
    let size = bytes.map_or_else(|| "unrecorded".to_owned(), |bytes| format!("{bytes} B"));
    write!(f, "{size:>12}  {name}")
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "emlit's largest stack frames, limit {} B:",
            self.rules.limit
        )?;
        for Named { name, frame } in self.own.iter().take(OWN_SHOWN) {
            line(f, *frame, name)?;
            match self.rules.allowed(name) {
                Some(Allowed { limit, reason, .. }) => {
                    writeln!(f, " (allowed {limit} B: {reason})")?;
                }
                None => writeln!(f)?,
            }
        }
        for allowed in self.unused() {
            writeln!(f, "allowed, but not needed: {}", allowed.function)?;
        }
        if !self.over_emlits.is_empty() {
            writeln!(
                f,
                "libraries' frames past the limit, over emlit's types (not failed):"
            )?;
            for Named { name, frame } in &self.over_emlits {
                line(f, Some(*frame), name)?;
                writeln!(f)?;
            }
        }
        writeln!(f, "libraries' largest (not failed):")?;
        for Named { name, frame } in self.libraries.iter().take(LIBRARY_SHOWN) {
            line(f, Some(*frame), name)?;
            writeln!(f)?;
        }
        if let Some(Named { name, frame }) = self.libraries.first() {
            writeln!(
                f,
                "largest library frame: {frame} B, {name} (of those rustc records; {} C and \
                 assembly functions have none)",
                self.unrecorded
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULES: Rules = Rules {
        limit: 2_048,
        allowed: &[Allowed {
            function: "tender_fw_esp32p4::bring_up",
            limit: 3_072,
            reason: "it is large",
        }],
    };

    fn function(name: &str, frame: impl Into<Option<u32>>) -> Function {
        Function {
            name: name.to_owned(),
            frame: frame.into(),
        }
    }

    #[test]
    fn a_frame_fails_past_its_own_limit_and_no_librarys_does() {
        let report = check(
            [
                function("tender_fw_esp32p4::setup::scan", 4_192),
                function("tender_fw_esp32p4::at_the_limit", 2_048),
                function("tender_fw_esp32p4::bring_up", 3_072),
                function("tender_fw_esp32p4::main", None),
                function("lightning::big", 100_000),
                function("app_main", None),
            ],
            RULES,
        );
        assert_eq!(
            report.map(|report| report.failures()),
            Ok(vec![
                "tender_fw_esp32p4::main: rustc recorded no frame for it".to_owned(),
                "tender_fw_esp32p4::setup::scan: frame of 4192 B, over its 2048 B limit".to_owned(),
            ])
        );
    }

    #[test]
    fn an_allowed_function_fails_past_its_allowance() {
        let report = check([function("tender_fw_esp32p4::bring_up", 3_073)], RULES);
        assert_eq!(
            report.map(|report| report.failures()),
            Ok(vec![
                "tender_fw_esp32p4::bring_up: frame of 3073 B, over its 3072 B limit".to_owned()
            ])
        );
    }

    #[test]
    fn a_report_lists_both_sides_an_unneeded_allowance_and_the_largest_library_frame() {
        let report = check(
            [
                function("tender_fw_esp32p4::main", 16),
                function("tender_fw_esp32p4::main", 848),
                function(
                    "tender_node::start::<tender_fw_esp32p4::node::handler::{closure#0}>",
                    6_192,
                ),
                function("lightning::big", 100_000),
                function("app_main", None),
            ],
            RULES,
        );
        assert_eq!(
            report.map(|report| report.to_string()),
            Ok("emlit's largest stack frames, limit 2048 B:\n       \
                848 B  tender_fw_esp32p4::main\n\
                allowed, but not needed: tender_fw_esp32p4::bring_up\n\
                libraries' frames past the limit, over emlit's types (not failed):\n      \
                6192 B  tender_node::start\n\
                libraries' largest (not failed):\n    \
                100000 B  lightning::big\n      \
                6192 B  tender_node::start\n\
                largest library frame: 100000 B, lightning::big (of those rustc records; 1 C and \
                assembly functions have none)\n"
                .to_owned())
        );
    }

    #[test]
    fn an_image_with_nothing_to_judge_is_unchecked_not_passed() {
        assert_eq!(check([], RULES).err(), Some(NoneOfEmlits { functions: 0 }));
        assert_eq!(
            check([function("app_main", 16)], RULES).err(),
            Some(NoneOfEmlits { functions: 1 })
        );
    }
}
