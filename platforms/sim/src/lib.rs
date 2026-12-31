//! Specs 01 and 05: the host simulator, the board's UI and remote control over a fake board.

pub mod backend;
pub mod nvs;
pub mod remote_sock;
pub mod ui_loop;
mod wallet;
pub mod web;

use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use tender_fw_pin::Iterations;
use tender_fw_ui::Network;

use crate::backend::Options;
use crate::nvs::{LockError, NvsError, StateDir};
use crate::remote_sock::{BindError, Server};
use crate::ui_loop::{FrameHub, Stopped};

/// From an invoice or a send to its settlement.
const SETTLE_AFTER: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Config {
    pub state_dir: PathBuf,
    pub network: Network,
    /// Erase the simulated NVS before the first boot.
    pub fresh: bool,
    pub no_sleep: bool,
    /// The browser viewer's loopback port, any free one for 0; `None` serves no viewer.
    pub http: Option<u16>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("binding the remote control socket")]
    Bind(#[source] BindError),
    #[error("taking the state directory")]
    Lock(#[source] LockError),
    #[error("running the UI")]
    Ui(#[source] Stopped),
    #[error("serving the browser viewer")]
    Web(#[source] web::ServeError),
    #[error("erasing the simulated NVS for a fresh start")]
    Wipe(#[source] NvsError),
}

/// Runs the simulator until it fails, printing `SIM-READY` once it takes connections.
pub fn run(config: &Config) -> Result<Infallible, Error> {
    let state = Arc::new(StateDir::open(&config.state_dir).map_err(Error::Lock)?);
    if config.fresh {
        state.wipe_all().map_err(Error::Wipe)?;
    }
    let server = Server::start(&state).map_err(Error::Bind)?;
    remote_sock::log_to(server.output.clone());
    let (to_board, controls) = mpsc::sync_channel(ui_loop::CONTROLS_MAX);
    let frames = Arc::new(FrameHub::default());
    let http = match config.http {
        Some(port) => {
            let viewer =
                web::Server::start(port, Arc::clone(&frames), to_board).map_err(Error::Web)?;
            format!("http://{}", viewer.addr)
        }
        None => "disabled".to_owned(),
    };
    println!(
        "SIM-READY http={http} socket={}",
        server.path.to_string_lossy()
    );
    ui_loop::UiLoop {
        state,
        options: Options {
            network: config.network,
            iterations: Iterations::default(),
            settle_after: SETTLE_AFTER,
        },
        no_sleep: config.no_sleep,
        desk: server.desk,
        output: server.output,
        controls,
        frames,
    }
    .run()
    .map_err(Error::Ui)
}
