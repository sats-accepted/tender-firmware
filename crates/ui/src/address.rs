//! Spec 01, Screens: the on-chain address the receive screen shows.

use core::fmt;

use bech32::Hrp;
use bech32::primitives::decode::{SegwitHrpstring, SegwitHrpstringError};

use crate::model::Network;

/// A segwit address with its network's prefix and a valid checksum, in lowercase, so its uppercase
/// is the same address and all in a QR code's alphanumeric set.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Address(String);

impl Address {
    pub(crate) const URI_SCHEME: &str = "bitcoin:";

    /// Parses `address` as a segwit address on `network`.
    pub fn new(address: &str, network: Network) -> Result<Self, ParseAddressError> {
        let owned = || address.to_owned();
        let segwit = SegwitHrpstring::new(address).map_err(|cause| ParseAddressError::Segwit {
            address: owned(),
            cause,
        })?;
        if segwit.hrp() == network.hrp() {
            Ok(Self(address.to_ascii_lowercase()))
        } else {
            Err(ParseAddressError::Network {
                address: owned(),
                network,
                prefix: Box::new(segwit.hrp()),
            })
        }
    }

    /// The BIP 321 URI a QR code carries: the scheme in lowercase, as a phone could not handle
    /// it in uppercase (spec 01, External evidence), and the address in uppercase.
    pub fn uri(&self) -> String {
        format!("{}{}", Self::URI_SCHEME, self.0.to_ascii_uppercase())
    }
}

impl AsRef<str> for Address {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Why text is not an [`Address`] on a network.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ParseAddressError {
    #[error(
        "the address {address:?} starts \"{prefix}1\", not {network}'s \"{}1\"",
        network.hrp()
    )]
    Network {
        address: String,
        network: Network,
        prefix: Box<Hrp>,
    },
    #[error("decoding {address:?} as a segwit address")]
    Segwit {
        address: String,
        #[source]
        cause: SegwitHrpstringError,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADDRESS: &str = "tb1qghfhmd4zh7ncpmxl3qzhmq566jk8ckq4gafnmg";

    fn parsed(address: &str) -> Result<Address, ParseAddressError> {
        Address::new(address, Network::Mutinynet)
    }

    fn rejected(address: &str) -> bool {
        matches!(parsed(address), Err(ParseAddressError::Segwit { .. }))
    }

    #[test]
    fn the_uri_is_the_scheme_in_lowercase_and_the_address_in_uppercase() {
        assert_eq!(
            parsed(ADDRESS).map(|address| address.uri()),
            Ok("bitcoin:TB1QGHFHMD4ZH7NCPMXL3QZHMQ566JK8CKQ4GAFNMG".to_owned())
        );
    }

    #[test]
    fn an_address_in_either_case_is_the_same_address() {
        assert!(parsed(ADDRESS).is_ok());
        assert_eq!(parsed(&ADDRESS.to_ascii_uppercase()), parsed(ADDRESS));
    }

    #[test]
    fn a_mixed_case_address_is_rejected() {
        assert!(rejected("tb1qGHFHmd4zh7ncpmxl3qzhmq566jk8ckq4gafnmg"));
    }

    #[test]
    fn an_address_with_a_wrong_checksum_is_rejected() {
        assert!(rejected("tb1qghfhmd4zh7ncpmxl3qzhmq566jk8ckq4gafnmq"));
    }

    #[test]
    fn a_base58_address_is_rejected() {
        assert!(rejected("mipcBbFg9gMiCh81Kj8tqqdgoZub1ZJRfn"));
    }

    #[test]
    fn a_mainnet_address_is_rejected() {
        let mainnet = "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4";
        let error = parsed(mainnet).err();
        assert_eq!(
            error.as_ref().map(ToString::to_string),
            Some(
                "the address \"bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4\" starts \"bc1\", \
                 not mutinynet's \"tb1\""
                    .to_owned()
            )
        );
        assert!(matches!(error, Some(ParseAddressError::Network { .. })));
    }

    #[test]
    fn a_regtest_address_is_accepted_and_other_networks_are_rejected() {
        let p2wpkh = "bcrt1qw508d6qejxtdg4y5r3zarvary0c5xw7kygt080";
        let taproot = "bcrt1p0xlxvlhemja6c4dqv22uapctqupfhlxm9h8z3k2e72q4k9hcz7vqc8gma6";
        assert_eq!(
            Address::new(p2wpkh, Network::Regtest).map(|address| address.uri()),
            Ok("bitcoin:BCRT1QW508D6QEJXTDG4Y5R3ZARVARY0C5XW7KYGT080".to_owned())
        );
        assert!(Address::new(taproot, Network::Regtest).is_ok());
        assert_eq!(
            Address::new(&taproot.to_ascii_uppercase(), Network::Regtest),
            Address::new(taproot, Network::Regtest)
        );
        assert_eq!(
            Address::new(p2wpkh, Network::Mutinynet),
            Err(ParseAddressError::Network {
                address: p2wpkh.to_owned(),
                network: Network::Mutinynet,
                prefix: Box::new(bech32::hrp::BCRT),
            })
        );
        let signet_err = Address::new(ADDRESS, Network::Regtest).err();
        assert_eq!(
            signet_err.as_ref().map(ToString::to_string),
            Some(format!(
                "the address {ADDRESS:?} starts \"tb1\", not regtest's \"bcrt1\""
            ))
        );
        assert_eq!(
            signet_err,
            Some(ParseAddressError::Network {
                address: ADDRESS.to_owned(),
                network: Network::Regtest,
                prefix: Box::new(bech32::hrp::TB),
            })
        );
        let mainnet = "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4";
        assert_eq!(
            Address::new(mainnet, Network::Regtest),
            Err(ParseAddressError::Network {
                address: mainnet.to_owned(),
                network: Network::Regtest,
                prefix: Box::new(bech32::hrp::BC),
            })
        );
    }
}
