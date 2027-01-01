//! Specs 01 and 05: the host simulator, the board's UI and remote control over a fake board.

pub mod backend;
pub mod child;
#[cfg(feature = "live")]
pub mod freshness;
pub mod link;
#[cfg(feature = "live")]
pub mod live;
pub mod nvs;
pub mod remote_sock;
pub mod supervisor;
pub mod ui_loop;
mod wallet;
pub mod web;

#[cfg(test)]
mod logs;

use std::convert::Infallible;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use tender_fw_pin::{Iterations, PinPolicy};
use tender_fw_ui::{Network, SupportEmail};

use crate::backend::Options;
use crate::nvs::{LockError, NvsError, ShareError, StateDir};
use crate::remote_sock::{BindError, Desk, Output, Server};
use crate::ui_loop::{Control, FrameHub, Stopped};

/// From an invoice or a send to its settlement.
const SETTLE_AFTER: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Config {
    pub state_dir: PathBuf,
    pub network: Network,
    /// Optional (unfused) or mandatory seed-bound (fused) Owner PIN policy.
    pub pin_policy: PinPolicy,
    /// The board's node is the real one, which only a supervised child runs.
    pub live: bool,
    /// Erase the simulated NVS before the first boot.
    pub fresh: bool,
    pub no_sleep: bool,
    /// The browser viewer's loopback port, any free one for 0; `None` serves no viewer.
    pub http: Option<u16>,
    /// Support contact email baked into the diagnostic Support QR, `None` when omitted.
    pub support_email: Option<SupportEmail>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("binding the remote control socket")]
    Bind(#[source] BindError),
    #[error("ending the board child")]
    Kill(#[source] io::Error),
    #[error("opening the link to the board child")]
    Link(#[source] io::Error),
    #[error("taking the state directory")]
    Lock(#[source] LockError),
    /// The child has said why on standard error.
    #[error("the board child refused to start")]
    Refused,
    #[error("sharing the state directory's lock")]
    Share(#[source] ShareError),
    #[error("starting the board child")]
    Spawn(#[source] io::Error),
    #[error("running the UI")]
    Ui(#[source] Stopped),
    #[error("serving the browser viewer")]
    Web(#[source] web::ServeError),
    #[error("erasing the simulated NVS for a fresh start")]
    Wipe(#[source] NvsError),
}

/// What a viewer and the remote control reach, whichever way the board behind them runs.
struct Front {
    state: Arc<StateDir>,
    desk: Desk,
    output: Output,
    controls: Receiver<Control>,
    frames: Arc<FrameHub>,
    /// The `SIM-READY` line.
    ready: String,
}

impl Front {
    fn start(config: &Config) -> Result<Self, Error> {
        let state = Arc::new(StateDir::open(&config.state_dir).map_err(Error::Lock)?);
        if config.fresh {
            state.erase().map_err(Error::Wipe)?;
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
        let ready = format!(
            "SIM-READY http={http} socket={}",
            server.path.to_string_lossy()
        );
        Ok(Self {
            state,
            desk: server.desk,
            output: server.output,
            controls,
            frames,
            ready,
        })
    }
}

/// Runs the simulator until it fails, printing `SIM-READY` once it takes connections.
pub fn run(config: &Config) -> Result<Infallible, Error> {
    let Front {
        state,
        desk,
        output,
        controls,
        frames,
        ready,
    } = Front::start(config)?;
    println!("{ready}");
    ui_loop::UiLoop {
        state,
        options: Options {
            fused: config.pin_policy == PinPolicy::MandatoryBound,
            network: config.network,
            iterations: Iterations::default(),
            settle_after: SETTLE_AFTER,
        },
        no_sleep: config.no_sleep,
        support_email: config.support_email.clone(),
        desk,
        output,
        controls,
        frames,
    }
    .run()
    .map_err(Error::Ui)
}
