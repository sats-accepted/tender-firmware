//! Spec 00, Config partition: writes the partition's image from a network, the `TENDER_FW_*`
//! variables and any flags overriding them.

use std::env;
use std::ffi::OsString;
use std::io;
use std::iter::successors;
use std::path::PathBuf;
use std::process::ExitCode;

use ring::signature::Ed25519KeyPair;
use tender_fw_config::{
    Config, ConfigError, Endpoints, Network, SIGNATURE_LEN, UnknownNetwork, encode, encode_signed,
};

const USAGE: &str = "usage: tender-fw-config-host --network <mutinynet|regtest> --out <path> \
     [--sign-key <pkcs8-der>] [--vss-url <url>] [--esplora-url <url>] [--rgs-url <url>] \
     [--lsp-node-id <hex>] [--lsp-address <host:port>]";

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error("{flag} given twice")]
    Duplicate { flag: &'static str },
    #[error("{flag} is required")]
    MissingFlag { flag: &'static str },
    #[error("{flag} has no value")]
    MissingValue { flag: &'static str },
    #[error("neither {flag} nor {var} is set")]
    MissingVar {
        flag: &'static str,
        var: &'static str,
    },
    #[error(transparent)]
    Network(#[from] UnknownNetwork),
    #[error("the value of {name} is not UTF-8")]
    NotUtf8 { name: &'static str },
    #[error("reading Ed25519 signing key {path}")]
    ReadKey {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("refusing to sign a regtest config for fused hardware")]
    RegtestSigned,
    #[error("parsing Ed25519 PKCS#8 DER key {path}: {reason}")]
    SigningKey { path: PathBuf, reason: String },
    #[error("unknown argument {arg:?}")]
    Unknown { arg: OsString },
    #[error("writing {path}")]
    Write {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

#[derive(Default)]
struct Flags {
    esplora_url: Option<OsString>,
    lsp_address: Option<OsString>,
    lsp_node_id: Option<OsString>,
    network: Option<OsString>,
    out: Option<OsString>,
    rgs_url: Option<OsString>,
    sign_key: Option<OsString>,
    vss_url: Option<OsString>,
}

fn flags(mut args: impl Iterator<Item = OsString>) -> Result<Flags, Error> {
    let mut flags = Flags::default();
    while let Some(arg) = args.next() {
        let (flag, slot) = match arg.to_str() {
            Some("--esplora-url") => ("--esplora-url", &mut flags.esplora_url),
            Some("--lsp-address") => ("--lsp-address", &mut flags.lsp_address),
            Some("--lsp-node-id") => ("--lsp-node-id", &mut flags.lsp_node_id),
            Some("--network") => ("--network", &mut flags.network),
            Some("--out") => ("--out", &mut flags.out),
            Some("--rgs-url") => ("--rgs-url", &mut flags.rgs_url),
            Some("--sign-key") => ("--sign-key", &mut flags.sign_key),
            Some("--vss-url") => ("--vss-url", &mut flags.vss_url),
            _ => return Err(Error::Unknown { arg }),
        };
        let value = args.next().ok_or(Error::MissingValue { flag })?;
        if slot.replace(value).is_some() {
            return Err(Error::Duplicate { flag });
        }
    }
    Ok(flags)
}

fn utf8(value: OsString, name: &'static str) -> Result<String, Error> {
    value.into_string().map_err(|_| Error::NotUtf8 { name })
}

/// The flag's value, or else the variable's; an empty variable is unset, as in `.env.local`.
fn endpoint(
    given: Option<OsString>,
    flag: &'static str,
    var: &'static str,
) -> Result<String, Error> {
    match given {
        Some(value) => utf8(value, flag),
        None => env::var_os(var)
            .filter(|value| !value.is_empty())
            .ok_or(Error::MissingVar { flag, var })
            .and_then(|value| utf8(value, var)),
    }
}

fn run(args: impl Iterator<Item = OsString>) -> Result<(), Error> {
    let flags = flags(args)?;
    let network = flags
        .network
        .ok_or(Error::MissingFlag { flag: "--network" })
        .and_then(|value| utf8(value, "--network"))?
        .parse()?;
    let out = PathBuf::from(flags.out.ok_or(Error::MissingFlag { flag: "--out" })?);
    let vss_url = endpoint(flags.vss_url, "--vss-url", "TENDER_FW_VSS_URL")?;
    let esplora_url = endpoint(flags.esplora_url, "--esplora-url", "TENDER_FW_ESPLORA_URL")?;
    let rgs_url = endpoint(flags.rgs_url, "--rgs-url", "TENDER_FW_RGS_URL")?;
    let lsp_node_id = endpoint(flags.lsp_node_id, "--lsp-node-id", "TENDER_FW_LSP_NODE_ID")?;
    let lsp_address = endpoint(flags.lsp_address, "--lsp-address", "TENDER_FW_LSP_ADDRESS")?;
    let config = Config::new(
        network,
        Endpoints {
            vss_url: &vss_url,
            esplora_url: &esplora_url,
            rgs_url: &rgs_url,
            lsp_node_id: &lsp_node_id,
            lsp_address: &lsp_address,
        },
    )?;
    let bytes = if let Some(sign_key) = flags.sign_key {
        if network == Network::Regtest {
            return Err(Error::RegtestSigned);
        }
        let path = PathBuf::from(sign_key);
        let der = std::fs::read(&path).map_err(|source| Error::ReadKey {
            path: path.clone(),
            source,
        })?;
        let key_pair = Ed25519KeyPair::from_pkcs8_maybe_unchecked(&der).map_err(|error| {
            Error::SigningKey {
                path,
                reason: error.to_string(),
            }
        })?;
        encode_signed(&config, |message| {
            let sig = key_pair.sign(message);
            let mut out = [0_u8; SIGNATURE_LEN];
            out.copy_from_slice(sig.as_ref());
            out
        })
    } else {
        encode(&config)
    };
    std::fs::write(&out, bytes).map_err(|source| Error::Write { path: out, source })
}

fn main() -> ExitCode {
    match run(env::args_os().skip(1)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let first: &dyn core::error::Error = &error;
            let chain: Vec<String> = successors(Some(first), |error| error.source())
                .map(ToString::to_string)
                .collect();
            eprintln!("error: {}\n{USAGE}", chain.join(": "));
            ExitCode::FAILURE
        }
    }
}
