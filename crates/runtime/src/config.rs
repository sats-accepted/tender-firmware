//! Spec 00, Config partition: the network and service endpoints, parsed for the node.

use tender_fw_config::{Config, Network};
use tender_node::bitcoin::secp256k1;
use tender_node::{EsploraUrl, Lsp, RgsUrl, SettingsError, SocketAddressParseError, VssUrl};

#[derive(Debug, thiserror::Error)]
pub enum ParseError {
    #[error("parsing the configured Esplora URL")]
    EsploraUrl(#[source] SettingsError),
    #[error("parsing the configured LSP address")]
    LspAddress(#[source] SocketAddressParseError),
    #[error("parsing the configured LSP node id")]
    LspNodeId(#[source] secp256k1::Error),
    #[error("parsing the configured RGS URL")]
    RgsUrl(#[source] SettingsError),
    #[error("parsing the configured VSS URL")]
    VssUrl(#[source] SettingsError),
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

impl TryFrom<&Config> for LoadedConfig {
    type Error = ParseError;

    fn try_from(config: &Config) -> Result<Self, ParseError> {
        let esplora_url = config
            .esplora_url()
            .parse()
            .map_err(ParseError::EsploraUrl)?;
        let rgs_url = config.rgs_url().parse().map_err(ParseError::RgsUrl)?;
        // tender-node refuses a trailing slash, which the config partition may hold.
        let vss_url = config
            .vss_url()
            .trim_end_matches('/')
            .parse()
            .map_err(ParseError::VssUrl)?;
        let lsp = Lsp {
            node_id: config
                .lsp_node_id()
                .parse()
                .map_err(ParseError::LspNodeId)?,
            address: config
                .lsp_address()
                .parse()
                .map_err(ParseError::LspAddress)?,
        };
        Ok(Self {
            network: config.network(),
            vss_url,
            esplora_url,
            rgs_url,
            lsp,
        })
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
