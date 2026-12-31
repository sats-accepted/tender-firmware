//! Spec 00, Config partition: the flashed network and service endpoints, read and parsed once at
//! boot.

use tender_fw_board::partition::{Flash, Partition, Unfound};
use tender_fw_config::{DecodeError, Network, PARTITION_SIZE, decode};
use tender_node::bitcoin::secp256k1;
use tender_node::{EsploraUrl, Lsp, RgsUrl, SettingsError, SocketAddressParseError, VssUrl};

#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    #[error("decoding the {PARTITION_SIZE} B of the config partition")]
    Decode(#[source] DecodeError),
    #[error("parsing the configured Esplora URL")]
    EsploraUrl(#[source] SettingsError),
    #[error("parsing the configured LSP address")]
    LspAddress(#[source] SocketAddressParseError),
    #[error("parsing the configured LSP node id")]
    LspNodeId(#[source] secp256k1::Error),
    #[error("reading the config partition")]
    Read(#[source] Flash),
    #[error("parsing the configured RGS URL")]
    RgsUrl(#[source] SettingsError),
    #[error("finding the config partition")]
    Unfound(#[source] Unfound),
    #[error("parsing the configured VSS URL")]
    VssUrl(#[source] SettingsError),
    #[cfg(feature = "regtest")]
    #[error("this regtest image refuses a config for {network}")]
    WrongNetworkForRegtest { network: Network },
    #[error("the config partition is {size} B, not {PARTITION_SIZE}")]
    WrongSize { size: usize },
}

/// The configuration, every endpoint parsed.
pub struct LoadedConfig {
    pub network: Network,
    pub vss_url: VssUrl,
    pub esplora_url: EsploraUrl,
    pub rgs_url: RgsUrl,
    pub lsp: Lsp,
}

impl LoadedConfig {
    pub const fn screen_network(&self) -> tender_fw_ui::Network {
        screen_network(self.network)
    }
}

pub const fn node_network(network: Network) -> tender_node::Network {
    match network {
        // Mutinynet shares signet's genesis block (spec 00, External evidence).
        Network::Mutinynet => tender_node::Network::Signet,
        Network::Regtest => tender_node::Network::Regtest,
    }
}

pub const fn screen_network(network: Network) -> tender_fw_ui::Network {
    match network {
        Network::Mutinynet => tender_fw_ui::Network::Mutinynet,
        Network::Regtest => tender_fw_ui::Network::Regtest,
    }
}

const _: () = assert!(
    matches!(
        (
            node_network(Network::Mutinynet),
            screen_network(Network::Mutinynet),
            node_network(Network::Regtest),
            screen_network(Network::Regtest),
        ),
        (
            tender_node::Network::Signet,
            tender_fw_ui::Network::Mutinynet,
            tender_node::Network::Regtest,
            tender_fw_ui::Network::Regtest,
        )
    ),
    "node and screen networks must match and stay on mutinynet or regtest (spec 05, Image)"
);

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
    let network = config.network();
    #[cfg(feature = "regtest")]
    if network != Network::Regtest {
        return Err(LoadError::WrongNetworkForRegtest { network });
    }
    let esplora_url = config
        .esplora_url()
        .parse()
        .map_err(LoadError::EsploraUrl)?;
    let rgs_url = config.rgs_url().parse().map_err(LoadError::RgsUrl)?;
    // tender-node refuses a trailing slash, which the config partition may hold.
    let vss_url = config
        .vss_url()
        .trim_end_matches('/')
        .parse()
        .map_err(LoadError::VssUrl)?;
    let lsp = Lsp {
        node_id: config.lsp_node_id().parse().map_err(LoadError::LspNodeId)?,
        address: config
            .lsp_address()
            .parse()
            .map_err(LoadError::LspAddress)?,
    };
    Ok(Box::new(LoadedConfig {
        network,
        vss_url,
        esplora_url,
        rgs_url,
        lsp,
    }))
}
