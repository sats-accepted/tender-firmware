//! Spec 00, Config partition: the network and service endpoints a board is flashed with, and the
//! bytes that hold them.

#![forbid(unsafe_code)]

mod config;
mod wire;

pub use config::{
    AddressError, Config, ConfigError, Endpoints, LSP_ADDRESS_MAX, LSP_NODE_ID_LEN, Network,
    NodeIdError, TextError, URL_MAX, UnknownNetwork, UrlError,
};
pub use wire::{
    DecodeError, Field, HEADER_LEN, MAGIC, MAX_PAYLOAD, PARTITION_SIZE, VERSION, decode, encode,
};
