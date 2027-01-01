//! Specs 00 and 01: shared ASCII support-email validator used by `crates/ui` and `build.rs`.

use core::error::Error;
use core::fmt;

/// Maximum length of a support email address in ASCII bytes, keeping worst-case URIs within QR v13.
pub const SUPPORT_EMAIL_MAX: usize = 64;

/// Why a support email string was rejected; never retains the rejected text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SupportEmailError {
    BadDomainLabel,
    BadLocalPart,
    BadTld,
    Empty,
    InvalidAscii,
    MissingAt,
    MultipleAt,
    TooFewDomainLabels,
    TooLong { len: usize, max: usize },
}

impl fmt::Display for SupportEmailError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadDomainLabel => f.write_str("support email has an invalid domain label"),
            Self::BadLocalPart => f.write_str("support email has an invalid local part"),
            Self::BadTld => {
                f.write_str("support email domain TLD must be at least two ASCII letters")
            }
            Self::Empty => f.write_str("support email must not be empty"),
            Self::InvalidAscii => {
                f.write_str("support email must contain printable ASCII without spaces")
            }
            Self::MissingAt => f.write_str("support email must contain '@'"),
            Self::MultipleAt => f.write_str("support email must contain only one '@'"),
            Self::TooFewDomainLabels => {
                f.write_str("support email domain must have at least two labels")
            }
            Self::TooLong { len, max } => {
                write!(f, "support email is {len} bytes, over the {max}-byte limit")
            }
        }
    }
}

impl Error for SupportEmailError {}

/// Validates `email` against the strict ASCII subset safe in an unescaped `mailto:` `to` field.
pub fn validate_support_email(email: &str) -> Result<(), SupportEmailError> {
    if email.is_empty() {
        return Err(SupportEmailError::Empty);
    }
    if email.len() > SUPPORT_EMAIL_MAX {
        return Err(SupportEmailError::TooLong {
            len: email.len(),
            max: SUPPORT_EMAIL_MAX,
        });
    }
    if !email.bytes().all(|b| matches!(b, 0x21..=0x7E)) {
        return Err(SupportEmailError::InvalidAscii);
    }
    let Some((local, domain)) = email.split_once('@') else {
        return Err(SupportEmailError::MissingAt);
    };
    if domain.contains('@') {
        return Err(SupportEmailError::MultipleAt);
    }
    if local.is_empty()
        || local.starts_with('.')
        || local.ends_with('.')
        || local.contains("..")
        || !local
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'))
    {
        return Err(SupportEmailError::BadLocalPart);
    }
    let mut label_count = 0_usize;
    let mut last_label = "";
    for label in domain.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(SupportEmailError::BadDomainLabel);
        }
        let bytes = label.as_bytes();
        let valid_edges = bytes.first().is_some_and(u8::is_ascii_alphanumeric)
            && bytes.last().is_some_and(u8::is_ascii_alphanumeric);
        if !valid_edges
            || !bytes
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
        {
            return Err(SupportEmailError::BadDomainLabel);
        }
        label_count += 1;
        last_label = label;
    }
    if label_count < 2 {
        return Err(SupportEmailError::TooFewDomainLabels);
    }
    if last_label.len() < 2 || !last_label.bytes().all(|b| b.is_ascii_alphabetic()) {
        return Err(SupportEmailError::BadTld);
    }
    Ok(())
}
