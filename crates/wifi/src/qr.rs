//! Spec 02, Credentials: `ZXing` WIFI: QR payload parser.

use crate::{Credentials, Password, PasswordError, Ssid, SsidError};

/// In bytes, the most a QR code holds (ISO/IEC 18004, version 40, level L, byte mode).
pub const PAYLOAD_MAX: usize = 2953;

/// Why a QR payload gives no credentials. No variant carries any of the payload's text.
#[derive(Debug, Eq, PartialEq, thiserror::Error)]
pub enum WifiQrError {
    #[error("the QR payload repeats the {key} field")]
    DuplicateField { key: char },
    #[error("the QR payload is {len} bytes, more than {PAYLOAD_MAX}")]
    Long { len: usize },
    #[error("the QR payload is not well-formed")]
    Malformed,
    #[error("the QR payload has no password")]
    MissingPassword,
    #[error("the QR payload has no SSID")]
    MissingSsid,
    #[error("the QR code is not a Wi-Fi code")]
    NotWifiQr,
    #[error("open networks are not supported")]
    OpenUnsupported,
    #[error("the QR payload's password")]
    Password(#[source] PasswordError),
    #[error("the QR payload's SSID")]
    Ssid(#[source] SsidError),
    #[error("the QR payload's security type is not supported")]
    UnsupportedAuth,
    #[error("WEP networks are not supported")]
    WepUnsupported,
}

/// The fields read, unescaped and not yet validated. No `Debug`: it holds the password.
#[derive(Default)]
struct Fields {
    auth: Option<String>,
    password: Option<String>,
    ssid: Option<String>,
}

impl Fields {
    fn with(mut self, key: &str, value: String) -> Result<Self, WifiQrError> {
        let (slot, key) = match key {
            "P" => (&mut self.password, 'P'),
            "S" => (&mut self.ssid, 'S'),
            "T" => (&mut self.auth, 'T'),
            _ => return Ok(self),
        };
        match slot.replace(value) {
            None => Ok(self),
            Some(_) => Err(WifiQrError::DuplicateField { key }),
        }
    }
}

/// Parsing state for one semicolon-delimited `KEY:VALUE` field.
enum Segment {
    Key(String),
    Value {
        escaped: bool,
        key: String,
        value: String,
    },
}

/// `body` cut at each unescaped `;`, split at the first `:` in the key, with backslashes unescaped
/// in values only (`ZXing`'s `ResultParser.unescapeBackslash`).
fn fields(body: &str) -> Result<Fields, WifiQrError> {
    let (fields, state) = body.chars().try_fold(
        (Fields::default(), Segment::Key(String::new())),
        |(fields, state), c| match state {
            Segment::Key(mut key) => match c {
                ':' if !key.is_empty() => Ok((
                    fields,
                    Segment::Value {
                        escaped: false,
                        key,
                        value: String::new(),
                    },
                )),
                ';' if key.is_empty() => Ok((fields, Segment::Key(key))),
                ':' | ';' | '\\' => Err(WifiQrError::Malformed),
                _ => {
                    key.push(c);
                    Ok((fields, Segment::Key(key)))
                }
            },
            Segment::Value {
                escaped: false,
                key,
                value,
            } if c == ';' => Ok((fields.with(&key, value)?, Segment::Key(String::new()))),
            Segment::Value {
                escaped: false,
                key,
                value,
            } if c == '\\' => Ok((
                fields,
                Segment::Value {
                    escaped: true,
                    key,
                    value,
                },
            )),
            Segment::Value {
                escaped: _,
                key,
                mut value,
            } => {
                value.push(c);
                Ok((
                    fields,
                    Segment::Value {
                        escaped: false,
                        key,
                        value,
                    },
                ))
            }
        },
    )?;
    match state {
        Segment::Key(key) if key.is_empty() => Ok(fields),
        Segment::Key(_) | Segment::Value { .. } => Err(WifiQrError::Malformed),
    }
}

fn supported(auth: Option<&str>) -> Result<(), WifiQrError> {
    let auth = auth.unwrap_or_default().to_ascii_uppercase();
    match auth.as_str() {
        "" | "NOPASS" => Err(WifiQrError::OpenUnsupported),
        "SAE" | "WPA" | "WPA/WPA2" | "WPA2" => Ok(()),
        "WEP" => Err(WifiQrError::WepUnsupported),
        _ => Err(WifiQrError::UnsupportedAuth),
    }
}

/// The credentials in a `WIFI:T:WPA;S:name;P:password;;` payload of at most [`PAYLOAD_MAX`] bytes.
pub fn parse_wifi_qr(payload: &str) -> Result<Credentials, WifiQrError> {
    if payload.len() > PAYLOAD_MAX {
        return Err(WifiQrError::Long { len: payload.len() });
    }
    let body = payload
        .strip_prefix("WIFI:")
        .ok_or(WifiQrError::NotWifiQr)?;
    let fields = fields(body)?;
    let ssid: Ssid = fields
        .ssid
        .ok_or(WifiQrError::MissingSsid)?
        .parse()
        .map_err(WifiQrError::Ssid)?;
    supported(fields.auth.as_deref())?;
    let password: Password = fields
        .password
        .ok_or(WifiQrError::MissingPassword)?
        .parse()
        .map_err(WifiQrError::Password)?;
    Ok(Credentials { ssid, password })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(payload: &str) -> Result<(String, String), WifiQrError> {
        parse_wifi_qr(payload).map(|credentials| {
            (
                credentials.ssid.as_str().to_owned(),
                credentials.password.reveal().to_owned(),
            )
        })
    }

    fn pair(ssid: &str, password: &str) -> (String, String) {
        (ssid.to_owned(), password.to_owned())
    }

    #[test]
    fn reads_the_common_generators_formats() {
        for payload in [
            "WIFI:T:WPA;S:MyNet;P:secret123;;",
            "WIFI:S:MyNet;T:WPA;P:secret123;H:false;;",
            "WIFI:S:MyNet;T:WPA;P:secret123;H:true;;",
            "WIFI:T:WPA;R:1;S:MyNet;P:secret123;;",
            "WIFI:P:secret123;S:MyNet;T:WPA;",
            "WIFI:T:WPA;S:MyNet;P:secret123;;;",
            "WIFI:T:WPA;;S:MyNet;X:y;P:secret123;;",
        ] {
            assert_eq!(read(payload), Ok(pair("MyNet", "secret123")), "{payload}");
        }
    }

    #[test]
    fn accepts_wpa_wpa2_and_sae_in_any_case() {
        for auth in ["WPA", "wpa", "WPA2", "Wpa2", "WPA/WPA2", "SAE", "sae"] {
            let payload = format!("WIFI:T:{auth};S:MyNet;P:secret123;;");
            assert_eq!(read(&payload), Ok(pair("MyNet", "secret123")), "{auth}");
        }
    }

    #[test]
    fn unescapes_backslashes() {
        assert_eq!(
            read(r#"WIFI:T:WPA;S:a\;b\:c\\d\,e\"f;P:p\;\:\\\,\"word;;"#),
            Ok(pair(r#"a;b:c\d,e"f"#, r#"p;:\,"word"#))
        );
        assert_eq!(
            read(r"WIFI:T:WPA;S:\a;P:secret123\\;;"),
            Ok(pair("a", r"secret123\"))
        );
    }

    #[test]
    fn reads_a_64_hex_digit_key() {
        let key = "aF09".repeat(16);
        assert_eq!(
            read(&format!("WIFI:T:WPA;S:MyNet;P:{key};;")),
            Ok(pair("MyNet", &key))
        );
    }

    #[test]
    fn refuses_a_missing_or_bad_ssid() {
        assert_eq!(read("WIFI:"), Err(WifiQrError::MissingSsid));
        assert_eq!(
            read("WIFI:T:WPA;P:secret123;;"),
            Err(WifiQrError::MissingSsid)
        );
        assert_eq!(
            read("WIFI:T:WPA;S:;P:secret123;;"),
            Err(WifiQrError::Ssid(SsidError::Empty))
        );
        assert_eq!(
            read(&format!("WIFI:T:WPA;S:{};P:secret123;;", "a".repeat(33))),
            Err(WifiQrError::Ssid(SsidError::Long { len: 33 }))
        );
        assert_eq!(
            read("WIFI:T:WPA;S:a\0;P:secret123;;"),
            Err(WifiQrError::Ssid(SsidError::Nul))
        );
    }

    #[test]
    fn refuses_a_missing_or_bad_password() {
        assert_eq!(
            read("WIFI:T:WPA;S:MyNet;;"),
            Err(WifiQrError::MissingPassword)
        );
        assert_eq!(
            read("WIFI:T:WPA;S:MyNet;P:;;"),
            Err(WifiQrError::Password(PasswordError::Short { len: 0 }))
        );
        assert_eq!(
            read("WIFI:T:WPA;S:MyNet;P:short;;"),
            Err(WifiQrError::Password(PasswordError::Short { len: 5 }))
        );
        assert_eq!(
            read("WIFI:T:WPA;S:MyNet;P:pässword;;"),
            Err(WifiQrError::Password(PasswordError::Unprintable))
        );
    }

    #[test]
    fn refuses_open_wep_and_other_security() {
        for (field, error) in [
            ("", WifiQrError::OpenUnsupported),
            ("T:;", WifiQrError::OpenUnsupported),
            ("T:nopass;", WifiQrError::OpenUnsupported),
            ("T:NoPass;", WifiQrError::OpenUnsupported),
            ("T:WEP;", WifiQrError::WepUnsupported),
            ("T:wep;", WifiQrError::WepUnsupported),
            ("T:WPA2-EAP;", WifiQrError::UnsupportedAuth),
        ] {
            let payload = format!("WIFI:{field}S:MyNet;P:secret123;;");
            assert_eq!(read(&payload), Err(error), "{payload}");
        }
        assert_eq!(
            read("WIFI:T:nopass;S:MyNet;;"),
            Err(WifiQrError::OpenUnsupported)
        );
        assert_eq!(read("WIFI:S:MyNet;;"), Err(WifiQrError::OpenUnsupported));
    }

    #[test]
    fn refuses_a_repeated_field() {
        for (field, key) in [("P:secret123;", 'P'), ("S:MyNet;", 'S'), ("T:WPA;", 'T')] {
            let payload = format!("WIFI:T:WPA;S:MyNet;P:secret123;{field};");
            assert_eq!(
                read(&payload),
                Err(WifiQrError::DuplicateField { key }),
                "{payload}"
            );
        }
    }

    #[test]
    fn refuses_a_malformed_payload() {
        for payload in [
            r"WIFI:T:WPA;S:MyNet;P:secret123\",
            r"WIFI:T:WPA;S:MyNet;P:secret123;\",
            r"WIFI:T:WPA;S:MyNet;P:secret123\;",
            "WIFI:T:WPA;S:MyNet;P:secret123",
            "WIFI:T:WPA;S:MyNet;P:secret123;junk;",
            r"WIFI:T:WPA;S:MyNet;P\:secret123;;",
            r"WIFI:T:WPA;S:MyNet;\P:secret123;;",
            r"WIFI:T:WPA;S:MyNet;P:secret123;junk\:more;;",
        ] {
            assert_eq!(read(payload), Err(WifiQrError::Malformed), "{payload}");
        }
    }

    #[test]
    fn refuses_what_is_not_a_wifi_code() {
        for payload in ["", "WIFI", "wifi:S:MyNet;;", "https://example.com"] {
            assert_eq!(read(payload), Err(WifiQrError::NotWifiQr), "{payload}");
        }
    }

    #[test]
    fn refuses_more_than_payload_max() {
        let payload = |len: usize| format!("WIFI:{}", ";".repeat(len - "WIFI:".len()));
        assert_eq!(read(&payload(PAYLOAD_MAX)), Err(WifiQrError::MissingSsid));
        assert_eq!(
            read(&payload(PAYLOAD_MAX + 1)),
            Err(WifiQrError::Long {
                len: PAYLOAD_MAX + 1
            })
        );
    }

    #[test]
    fn errors_name_no_password() {
        for payload in [
            "s3cr3tpw",
            "WIFI:S:MyNet;P:s3cr3tpw;;",
            "WIFI:T:s3cr3tpw;S:MyNet;;",
            "WIFI:T:WPA;S:MyNet;P:s3cr3tpw",
            "WIFI:T:WPA;S:MyNet;P:s3cr3tpw;P:s3cr3tpw;;",
            "WIFI:T:WPA;S:MyNet;P:s3cr3tpw\t;;",
            "WIFI:T:WPA;P:s3cr3tpw;;",
        ] {
            let text = parse_wifi_qr(payload).err().map(|error| {
                let source = std::error::Error::source(&error).map(ToString::to_string);
                format!("{error} {error:?} {source:?}")
            });
            assert!(
                text.is_some_and(|text| !text.contains("s3cr3t")),
                "{payload}"
            );
        }
    }
}
