//! Spec 00, Config partition: the flashed network and service endpoints, read and parsed once at
//! boot.

use tender_fw_board::partition::{Flash, Partition, Unfound};
#[cfg(feature = "regtest")]
use tender_fw_config::Network;
use tender_fw_config::{DecodeError, PARTITION_SIZE, decode};
use tender_fw_runtime::config::{LoadedConfig, ParseError};

#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    #[error("decoding the {PARTITION_SIZE} B of the config partition")]
    Decode(#[source] DecodeError),
    #[error(transparent)]
    Parse(#[from] ParseError),
    #[error("reading the config partition")]
    Read(#[source] Flash),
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
    let config = decode(&bytes).map_err(LoadError::Decode)?;
    #[cfg(feature = "regtest")]
    if config.network() != Network::Regtest {
        return Err(LoadError::WrongNetworkForRegtest {
            network: config.network(),
        });
    }
    Ok(Box::new(LoadedConfig::try_from(&config)?))
}
