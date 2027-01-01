//! Spec 00, Config partition: the flashed network and service endpoints, read and parsed once at
//! boot.

use tender_fw_board::partition::{Flash, Partition, Unfound};
#[cfg(any(feature = "fused", feature = "regtest"))]
use tender_fw_config::Network;
#[cfg(not(feature = "fused"))]
use tender_fw_config::decode;
#[cfg(feature = "fused")]
use tender_fw_config::{ConfigKeySet, decode_authenticated};
use tender_fw_config::{DecodeError, PARTITION_SIZE};
use tender_fw_runtime::config::{LoadedConfig, ParseError};

#[cfg(feature = "fused")]
include!(concat!(env!("OUT_DIR"), "/config_keys.rs"));

include!(concat!(env!("OUT_DIR"), "/support_email.rs"));

/// The build-time support email baked into this node image, or `None` when unset.
pub fn support_email() -> Option<tender_fw_ui::SupportEmail> {
    SUPPORT_EMAIL.and_then(|email| match email.parse() {
        Ok(parsed) => Some(parsed),
        Err(error) => {
            log::error!("ignoring baked support email: {error}");
            None
        }
    })
}

#[cfg(feature = "fused")]
const CONFIG_KEYS: ConfigKeySet = match ConfigKeySet::from_ders(CONFIG_KEY_DERS) {
    Ok(keys) => keys,
    Err(_) => panic!(
        "fused node builds require 1 to 3 distinct Ed25519 SPKI DER public keys via \
         TENDER_FW_CONFIG_KEY or TENDER_FW_CONFIG_KEYS"
    ),
};

#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    #[error("decoding the {PARTITION_SIZE} B of the config partition")]
    Decode(#[source] DecodeError),
    #[error(transparent)]
    Parse(#[from] ParseError),
    #[error("reading the config partition")]
    Read(#[source] Flash),
    #[cfg(feature = "fused")]
    #[error("fused release firmware refuses a regtest config partition")]
    RegtestForbiddenOnFused,
    #[error("finding the config partition")]
    Unfound(#[source] Unfound),
    #[cfg(feature = "regtest")]
    #[error("this regtest image refuses a config for {network}")]
    WrongNetworkForRegtest { network: Network },
    #[error("the config partition is {size} B, not {PARTITION_SIZE}")]
    WrongSize { size: usize },
}

// Kept out of `main`, whose 16 KiB stack the decoded config would otherwise share (`just frames`).
#[inline(never)]
pub fn load() -> Result<Box<LoadedConfig>, LoadError> {
    let mut partition = Partition::config().map_err(LoadError::Unfound)?;
    let size = partition.size();
    if size != PARTITION_SIZE {
        return Err(LoadError::WrongSize { size });
    }
    let mut bytes = vec![0; PARTITION_SIZE];
    partition.read(0, &mut bytes).map_err(LoadError::Read)?;
    #[cfg(feature = "fused")]
    let config = decode_authenticated(&bytes, &CONFIG_KEYS).map_err(LoadError::Decode)?;
    #[cfg(not(feature = "fused"))]
    let config = decode(&bytes).map_err(LoadError::Decode)?;
    #[cfg(feature = "fused")]
    if config.network() == Network::Regtest {
        return Err(LoadError::RegtestForbiddenOnFused);
    }
    #[cfg(feature = "regtest")]
    if config.network() != Network::Regtest {
        return Err(LoadError::WrongNetworkForRegtest {
            network: config.network(),
        });
    }
    Ok(Box::new(LoadedConfig::try_from(&config)?))
}
