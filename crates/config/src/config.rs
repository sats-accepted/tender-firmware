//! Spec 00, Config partition: a configuration whose every field has been validated.

use core::fmt;
use core::net::Ipv6Addr;
use core::str::FromStr;

/// In bytes, the longest VSS, Esplora or RGS URL.
pub const URL_MAX: usize = 512;
/// In hexadecimal digits, a compressed public key.
pub const LSP_NODE_ID_LEN: usize = 66;
/// In bytes, the longest LSP `host:port`.
pub const LSP_ADDRESS_MAX: usize = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Network {
    Mutinynet,
    Regtest,
}

#[derive(Debug, Eq, PartialEq, thiserror::Error)]
#[error("unknown network {name:?}: expected mutinynet or regtest")]
pub struct UnknownNetwork {
    pub name: String,
}

impl FromStr for Network {
    type Err = UnknownNetwork;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        match name {
            "mutinynet" => Ok(Self::Mutinynet),
            "regtest" => Ok(Self::Regtest),
            _ => Err(UnknownNetwork { name: name.into() }),
        }
    }
}

impl fmt::Display for Network {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Mutinynet => "mutinynet",
            Self::Regtest => "regtest",
        })
    }
}

/// What every field must be: 1 to a bound of bytes, each in `0x21..=0x7E`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum TextError {
    #[error("it is empty")]
    Empty,
    #[error("byte {byte:#04x} at {at} is not printable ASCII without spaces")]
    NotPrintable { at: usize, byte: u8 },
    #[error("it is {len} bytes, more than {max}")]
    TooLong { len: usize, max: usize },
}

// No variant holds the value: a rejected URL may carry a password, and errors reach the console.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum UrlError {
    #[error("it has no host")]
    EmptyHost,
    #[error("it has a fragment")]
    Fragment,
    #[error("its host is a bracketed IP literal")]
    IpLiteral,
    #[error("its port is not a number from 1 to 65535")]
    Port,
    #[error("it has a query")]
    Query,
    #[error("it does not start with http:// or https://")]
    Scheme,
    #[error(transparent)]
    Text(#[from] TextError),
    #[error("it ends with /")]
    TrailingSlash,
    #[error("it has an @, as credentials do")]
    Userinfo,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum NodeIdError {
    #[error("it is {len} characters, not {LSP_NODE_ID_LEN}")]
    Length { len: usize },
    #[error("the character at {at} is not a hexadecimal digit")]
    NotHex { at: usize },
    #[error("it does not start with 02 or 03")]
    Prefix,
    #[error(transparent)]
    Text(#[from] TextError),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum AddressError {
    #[error("it has no host")]
    EmptyHost,
    #[error("byte {byte:#04x} at {at} is not allowed in a host name")]
    HostByte { at: usize, byte: u8 },
    #[error("its bracketed host is not an IPv6 address")]
    Ipv6,
    #[error("it has no :port")]
    NoPort,
    #[error("its .onion host is not 56 base32 characters")]
    Onion,
    #[error("its port is not a number from 1 to 65535")]
    Port,
    #[error(transparent)]
    Text(#[from] TextError),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ConfigError {
    #[error("invalid Esplora URL")]
    EsploraUrl(#[source] UrlError),
    #[error("invalid LSP address")]
    LspAddress(#[source] AddressError),
    #[error("invalid LSP node id")]
    LspNodeId(#[source] NodeIdError),
    #[error("invalid RGS URL")]
    RgsUrl(#[source] UrlError),
    #[error("invalid VSS URL")]
    VssUrl(#[source] UrlError),
}

/// The five endpoints as given, before validation; named so two cannot be swapped unseen.
#[derive(Clone, Copy, Debug)]
pub struct Endpoints<'a> {
    pub vss_url: &'a str,
    pub esplora_url: &'a str,
    pub rgs_url: &'a str,
    pub lsp_node_id: &'a str,
    pub lsp_address: &'a str,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Config {
    network: Network,
    vss_url: String,
    esplora_url: String,
    rgs_url: String,
    lsp_node_id: String,
    lsp_address: String,
}

impl Config {
    /// The node id is checked as text only, not as a point on the curve.
    pub fn new(network: Network, endpoints: Endpoints<'_>) -> Result<Self, ConfigError> {
        let Endpoints {
            vss_url,
            esplora_url,
            rgs_url,
            lsp_node_id,
            lsp_address,
        } = endpoints;
        check_url(vss_url, TrailingSlash::Allowed).map_err(ConfigError::VssUrl)?;
        check_url(esplora_url, TrailingSlash::Refused).map_err(ConfigError::EsploraUrl)?;
        check_url(rgs_url, TrailingSlash::Refused).map_err(ConfigError::RgsUrl)?;
        check_node_id(lsp_node_id).map_err(ConfigError::LspNodeId)?;
        check_address(lsp_address).map_err(ConfigError::LspAddress)?;
        Ok(Self {
            network,
            vss_url: vss_url.into(),
            esplora_url: esplora_url.into(),
            rgs_url: rgs_url.into(),
            lsp_node_id: lsp_node_id.into(),
            lsp_address: lsp_address.into(),
        })
    }

    pub fn network(&self) -> Network {
        self.network
    }

    pub fn vss_url(&self) -> &str {
        &self.vss_url
    }

    pub fn esplora_url(&self) -> &str {
        &self.esplora_url
    }

    pub fn rgs_url(&self) -> &str {
        &self.rgs_url
    }

    pub fn lsp_node_id(&self) -> &str {
        &self.lsp_node_id
    }

    pub fn lsp_address(&self) -> &str {
        &self.lsp_address
    }
}

fn check_text(text: &str, max: usize) -> Result<(), TextError> {
    if text.is_empty() {
        return Err(TextError::Empty);
    }
    if text.len() > max {
        return Err(TextError::TooLong {
            len: text.len(),
            max,
        });
    }
    text.bytes()
        .enumerate()
        .find(|(_, byte)| !byte.is_ascii_graphic())
        .map_or(Ok(()), |(at, byte)| {
            Err(TextError::NotPrintable { at, byte })
        })
}

/// A decimal port from 1 to 65535; `u16::from_str` alone also takes a leading `+`.
fn is_port(port: &str) -> bool {
    port.bytes().all(|byte| byte.is_ascii_digit())
        && port.parse::<u16>().is_ok_and(|port| port != 0)
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum TrailingSlash {
    Allowed,
    Refused,
}

// Must accept nothing tender-node's `is_base_url` refuses (tender 806a124d,
// crates/node/src/settings.rs) but the VSS URL's trailing slash, which the firmware trims.
fn check_url(url: &str, trailing: TrailingSlash) -> Result<(), UrlError> {
    check_text(url, URL_MAX)?;
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .ok_or(UrlError::Scheme)?;
    if rest.contains('@') {
        return Err(UrlError::Userinfo);
    }
    if rest.contains('?') {
        return Err(UrlError::Query);
    }
    if rest.contains('#') {
        return Err(UrlError::Fragment);
    }
    let authority = rest
        .split_once('/')
        .map_or(rest, |(authority, _)| authority);
    if authority.contains(['[', ']']) {
        return Err(UrlError::IpLiteral);
    }
    let (host, port) = authority
        .split_once(':')
        .map_or((authority, None), |(host, port)| (host, Some(port)));
    if host.is_empty() {
        return Err(UrlError::EmptyHost);
    }
    if !port.is_none_or(is_port) {
        return Err(UrlError::Port);
    }
    if trailing == TrailingSlash::Refused && rest.ends_with('/') {
        return Err(UrlError::TrailingSlash);
    }
    Ok(())
}

fn check_node_id(node_id: &str) -> Result<(), NodeIdError> {
    check_text(node_id, usize::MAX)?;
    if node_id.len() != LSP_NODE_ID_LEN {
        return Err(NodeIdError::Length { len: node_id.len() });
    }
    if let Some(at) = node_id.bytes().position(|byte| !byte.is_ascii_hexdigit()) {
        return Err(NodeIdError::NotHex { at });
    }
    if !(node_id.starts_with("02") || node_id.starts_with("03")) {
        return Err(NodeIdError::Prefix);
    }
    Ok(())
}

// Must accept nothing LDK's `SocketAddress::from_str` refuses (rust-lightning 79ba40f,
// lightning/src/ln/msgs.rs; `Hostname` in util/ser.rs).
fn check_address(address: &str) -> Result<(), AddressError> {
    check_text(address, LSP_ADDRESS_MAX)?;
    let (host, port) = address.rsplit_once(':').ok_or(AddressError::NoPort)?;
    if !is_port(port) {
        return Err(AddressError::Port);
    }
    if let Some(bracketed) = host.strip_prefix('[') {
        return bracketed
            .strip_suffix(']')
            .and_then(|ip| ip.parse::<Ipv6Addr>().ok())
            .map(drop)
            .ok_or(AddressError::Ipv6);
    }
    if host.is_empty() {
        return Err(AddressError::EmptyHost);
    }
    if let Some((at, byte)) = host
        .bytes()
        .enumerate()
        .find(|(_, byte)| !(byte.is_ascii_alphanumeric() || b"._-".contains(byte)))
    {
        return Err(AddressError::HostByte { at, byte });
    }
    // LDK reads any `.onion` host as onion v3: 56 RFC 4648 base32 characters (util/base32.rs).
    let onion_v3 = |name: &str| {
        name.len() == 56
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphabetic() || (b'2'..=b'7').contains(&byte))
    };
    if host
        .strip_suffix(".onion")
        .is_some_and(|name| !onion_v3(name))
    {
        return Err(AddressError::Onion);
    }
    Ok(())
}

/// The accept and reject vectors any other encoder of the format must agree with.
#[cfg(test)]
mod tests {
    use super::*;

    const NODE_ID: &str = "02aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn url_of_len(len: usize) -> String {
        format!("http://{}", "h".repeat(len - "http://".len()))
    }

    #[test]
    fn both_url_kinds_accept() {
        for url in [
            "http://h",
            "https://h",
            "http://h:1",
            "http://h:65535",
            "http://h:0080",
            "https://h.example/api",
            "http://10.0.0.1:3000/a/b",
            "http://h/[x]",
            url_of_len(URL_MAX).as_str(),
        ] {
            assert_eq!(check_url(url, TrailingSlash::Allowed), Ok(()), "{url}");
            assert_eq!(check_url(url, TrailingSlash::Refused), Ok(()), "{url}");
        }
    }

    #[test]
    fn both_url_kinds_reject() {
        use UrlError::{EmptyHost, Fragment, IpLiteral, Port, Query, Scheme, Text, Userinfo};
        let long = url_of_len(URL_MAX + 1);
        for (url, error) in [
            ("", Text(TextError::Empty)),
            (
                long.as_str(),
                Text(TextError::TooLong {
                    len: URL_MAX + 1,
                    max: URL_MAX,
                }),
            ),
            (
                "http://h h",
                Text(TextError::NotPrintable { at: 8, byte: b' ' }),
            ),
            (
                "http://h\x7f",
                Text(TextError::NotPrintable { at: 8, byte: 0x7f }),
            ),
            (
                "http://é",
                Text(TextError::NotPrintable { at: 7, byte: 0xc3 }),
            ),
            ("h.example", Scheme),
            ("ftp://h", Scheme),
            ("HTTP://h", Scheme),
            ("http://", EmptyHost),
            ("http:///path", EmptyHost),
            ("http://:80", EmptyHost),
            ("http://user:pass@h", Userinfo),
            ("http://h/a@b", Userinfo),
            ("http://h?q", Query),
            ("http://h/p#f", Fragment),
            ("http://[::1]", IpLiteral),
            ("http://[::1]:80", IpLiteral),
            ("http://[h]", IpLiteral),
            ("http://h:", Port),
            ("http://h:0", Port),
            ("http://h:65536", Port),
            ("http://h:+80", Port),
            ("http://h:8a", Port),
            ("http://h:1:2", Port),
        ] {
            assert_eq!(
                check_url(url, TrailingSlash::Allowed),
                Err(error),
                "{url:?}"
            );
            assert_eq!(
                check_url(url, TrailingSlash::Refused),
                Err(error),
                "{url:?}"
            );
        }
    }

    #[test]
    fn only_the_vss_url_may_end_with_a_slash() {
        for url in ["http://h/", "https://h/api/"] {
            assert_eq!(check_url(url, TrailingSlash::Allowed), Ok(()));
            assert_eq!(
                check_url(url, TrailingSlash::Refused),
                Err(UrlError::TrailingSlash)
            );
        }
    }

    #[test]
    fn node_id_vectors() {
        let odd = NODE_ID.replacen("02", "03", 1);
        let upper = NODE_ID.to_uppercase();
        for id in [NODE_ID, &odd, &upper] {
            assert_eq!(check_node_id(id), Ok(()), "{id}");
        }
        let prefix = NODE_ID.replacen("02", "04", 1);
        let short: String = NODE_ID.chars().take(65).collect();
        let hex = format!("{short}g");
        let long = format!("{NODE_ID}a");
        for (id, error) in [
            ("", NodeIdError::Text(TextError::Empty)),
            (short.as_str(), NodeIdError::Length { len: 65 }),
            (long.as_str(), NodeIdError::Length { len: 67 }),
            (hex.as_str(), NodeIdError::NotHex { at: 65 }),
            (prefix.as_str(), NodeIdError::Prefix),
        ] {
            assert_eq!(check_node_id(id), Err(error), "{id:?}");
        }
    }

    #[test]
    fn address_accepts() {
        let longest = format!("{}:1", "h".repeat(LSP_ADDRESS_MAX - 2));
        let onion = format!("{}.onion:9735", "a2".repeat(28));
        for address in [
            "h:1",
            "lsp.example:9735",
            "10.0.0.1:65535",
            "a_b-c.d:9735",
            "[::1]:9735",
            "[2001:db8::1]:9735",
            &longest,
            &onion,
        ] {
            assert_eq!(check_address(address), Ok(()), "{address}");
        }
    }

    #[test]
    fn address_rejects() {
        use AddressError::{EmptyHost, HostByte, Ipv6, NoPort, Onion, Port, Text};
        let long = format!("{}:1", "h".repeat(LSP_ADDRESS_MAX - 1));
        for (address, error) in [
            ("", Text(TextError::Empty)),
            (
                long.as_str(),
                Text(TextError::TooLong {
                    len: LSP_ADDRESS_MAX + 1,
                    max: LSP_ADDRESS_MAX,
                }),
            ),
            ("h", NoPort),
            ("h:", Port),
            ("h:0", Port),
            ("h:65536", Port),
            ("h:+1", Port),
            (":9735", EmptyHost),
            ("::1:9735", HostByte { at: 0, byte: b':' }),
            ("a/b:1", HostByte { at: 1, byte: b'/' }),
            ("u@h:1", HostByte { at: 1, byte: b'@' }),
            ("[::1:9735", Ipv6),
            ("[h]:9735", Ipv6),
            ("[fe80::1%1]:9735", Ipv6),
            ("short.onion:9735", Onion),
        ] {
            assert_eq!(check_address(address), Err(error), "{address:?}");
        }
    }

    #[test]
    fn each_field_names_itself() {
        let good = Endpoints {
            vss_url: "http://v",
            esplora_url: "http://e",
            rgs_url: "http://r",
            lsp_node_id: NODE_ID,
            lsp_address: "l:1",
        };
        let new = |endpoints| Config::new(Network::Regtest, endpoints).map(drop);
        let empty = UrlError::Text(TextError::Empty);
        assert_eq!(new(good), Ok(()));
        for (endpoints, error) in [
            (
                Endpoints {
                    vss_url: "",
                    ..good
                },
                ConfigError::VssUrl(empty),
            ),
            (
                Endpoints {
                    esplora_url: "",
                    ..good
                },
                ConfigError::EsploraUrl(empty),
            ),
            (
                Endpoints {
                    rgs_url: "",
                    ..good
                },
                ConfigError::RgsUrl(empty),
            ),
            (
                Endpoints {
                    lsp_node_id: "",
                    ..good
                },
                ConfigError::LspNodeId(NodeIdError::Text(TextError::Empty)),
            ),
            (
                Endpoints {
                    lsp_address: "",
                    ..good
                },
                ConfigError::LspAddress(AddressError::Text(TextError::Empty)),
            ),
        ] {
            assert_eq!(new(endpoints), Err(error));
        }
    }

    #[test]
    fn network_names_round_trip() {
        for network in [Network::Mutinynet, Network::Regtest] {
            assert_eq!(network.to_string().parse(), Ok(network));
        }
        assert_eq!(
            "bitcoin".parse::<Network>(),
            Err(UnknownNetwork {
                name: "bitcoin".into()
            })
        );
    }
}
