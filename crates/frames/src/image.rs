//! Spec 00, Boundaries & constraints: each function of a firmware image and the stack frame rustc
//! recorded for it, from the image's `.stack_sizes` section and its symbols.

use std::collections::HashMap;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Function {
    /// Demangled, generics and all.
    pub name: String,
    /// In bytes, not counting what realigning the stack skips; `None` where rustc recorded none.
    pub frame: Option<u32>,
}

/// The section ends, or holds a size past 32 bits, at this offset.
#[derive(Debug, thiserror::Error, Eq, PartialEq)]
#[error("the .stack_sizes section does not parse past byte {offset}")]
pub struct Malformed {
    pub offset: usize,
}

#[derive(Debug, thiserror::Error, Eq, PartialEq)]
#[error("nm's line is not an address, a kind and a name: {line:?}")]
pub struct Unreadable {
    pub line: String,
}

/// The frame rustc recorded at each address.
#[derive(Debug, Eq, PartialEq)]
pub struct Sizes(HashMap<u32, u32>);

impl Sizes {
    /// Reads entries of a 4-byte little-endian address and a ULEB128 size, as LLVM writes them for a
    /// 32-bit target. Of two entries for one address, keeps the larger.
    pub fn read(section: &[u8]) -> Result<Self, Malformed> {
        let mut sizes = HashMap::<u32, u32>::new();
        let mut rest = section;
        while !rest.is_empty() {
            let offset = section.len().saturating_sub(rest.len());
            let (address, size, after) = entry(rest).ok_or(Malformed { offset })?;
            let held = sizes.entry(address).or_default();
            *held = size.max(*held);
            rest = after;
        }
        Ok(Self(sizes))
    }

    /// The function a line of `nm -C --defined-only` names, such as `4000587a t name`; `None` for
    /// a symbol that is not code.
    pub fn function(&self, line: &str) -> Result<Option<Function>, Unreadable> {
        let unreadable = || Unreadable {
            line: line.to_owned(),
        };
        let (address, rest) = line.split_once(' ').ok_or_else(unreadable)?;
        let (kind, name) = rest.split_once(' ').ok_or_else(unreadable)?;
        let address = u32::from_str_radix(address, 16).map_err(|_| unreadable())?;
        Ok(matches!(kind, "T" | "W" | "t" | "w").then(|| Function {
            name: name.to_owned(),
            frame: self.0.get(&address).copied(),
        }))
    }
}

/// The first entry of `bytes`, and what follows it.
fn entry(bytes: &[u8]) -> Option<(u32, u32, &[u8])> {
    let (address, rest) = bytes.split_first_chunk::<4>()?;
    let end = rest.iter().position(|byte| byte & 0x80 == 0)?;
    let (digits, after) = rest.split_at_checked(end.checked_add(1)?)?;
    let size = digits.iter().rev().try_fold(0_u32, |size, &digit| {
        size.checked_mul(0x80)?.checked_add(u32::from(digit & 0x7f))
    })?;
    Some((u32::from_le_bytes(*address), size, after))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_size_is_read_seven_bits_a_byte_the_lowest_first() {
        let section = [
            0x20, 0x00, 0x00, 0x40, 0x10, // 16 at 0x40000020
            0x40, 0x00, 0x00, 0x40, 0xa0, 0x92, 0x0a, // 166176 at 0x40000040
            0x20, 0x00, 0x00, 0x40, 0x00, // a second, smaller, at the first
        ];
        assert_eq!(
            Sizes::read(&section),
            Ok(Sizes(HashMap::from([
                (0x4000_0020, 16),
                (0x4000_0040, 166_176)
            ])))
        );
    }

    #[test]
    fn a_section_cut_short_or_holding_too_large_a_size_is_malformed() {
        let whole = [0x20, 0x00, 0x00, 0x40, 0x10];
        for tail in [
            &[0x20, 0x00][..],
            &[0x20, 0x00, 0x00, 0x40],
            &[0x20, 0x00, 0x00, 0x40, 0x80],
            &[0x20, 0x00, 0x00, 0x40, 0xff, 0xff, 0xff, 0xff, 0x7f],
        ] {
            assert_eq!(
                Sizes::read(&[&whole[..], tail].concat()),
                Err(Malformed { offset: 5 })
            );
        }
    }

    #[test]
    fn a_line_that_is_no_symbol_is_unreadable_not_passed_over() {
        let sizes = Sizes(HashMap::new());
        for line in ["", "40005900 T", "         U memcpy", "4000587g t name"] {
            assert_eq!(
                sizes.function(line),
                Err(Unreadable {
                    line: line.to_owned()
                })
            );
        }
    }

    #[test]
    fn a_code_symbol_is_a_function_with_the_frame_at_its_address() {
        let sizes = Sizes(HashMap::from([(0x4000_587a, 848)]));
        assert_eq!(
            sizes.function("4000587a t <tender_fw_ui::model::Model>::answered"),
            Ok(Some(Function {
                name: "<tender_fw_ui::model::Model>::answered".to_owned(),
                frame: Some(848),
            }))
        );
        assert_eq!(
            sizes.function("40005900 T app_main"),
            Ok(Some(Function {
                name: "app_main".to_owned(),
                frame: None,
            }))
        );
        assert_eq!(sizes.function("4000587a r tender_fw_ui::TABLE"), Ok(None));
    }
}
