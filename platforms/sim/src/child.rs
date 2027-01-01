//! Specs 01 and 05: the board child of a supervised simulator, its UI loop over the socket pair it
//! is given as standard input. It never restarts itself: it asks, or dies.

use std::convert::Infallible;
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::AtomicU64;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use rustix::event::{PollFd, PollFlags, poll};
use tender_fw_pin::{Iterations, PinPolicy};
use tender_fw_ui::chain;

use crate::backend::{Node, Options};
use crate::link::{LinkError, ToChild, ToParent};
use crate::nvs::{LockError, StateDir};
use crate::remote_sock::{Desk, FromRemote, FromUi, Output};
use crate::ui_loop::{self, Control, FrameHub, Stopped, UiLoop};
use crate::{Config, SETTLE_AFTER};

#[derive(Debug, thiserror::Error)]
pub enum ChildError {
    #[error("taking the supervisor's socket from standard input")]
    Socket(#[source] io::Error),
    #[error("starting the {name} thread")]
    Spawn {
        name: &'static str,
        #[source]
        source: io::Error,
    },
    #[error("opening the state directory")]
    State(#[source] LockError),
    #[error("running the UI")]
    Ui(#[source] Stopped),
}

/// The child's end of the link, each message written whole.
#[derive(Clone)]
struct Uplink(Arc<Mutex<UnixStream>>);

impl Uplink {
    /// Exits the process if the message cannot be written, the supervisor being gone.
    fn send(&self, message: &ToParent) {
        let bytes = message.encode();
        let mut stream = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Err(error) = stream.write_all(&bytes) {
            eprintln!("writing to the supervisor: {error}");
            std::process::exit(1);
        }
    }
}

struct Logger(Uplink);

impl log::Log for Logger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Info
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            let line = format!("{} (sim) {}", record.level(), record.args()).replace('\n', " ");
            self.0.send(&ToParent::Log(line));
        }
    }

    fn flush(&self) {}
}

fn log_to(uplink: Uplink) {
    static LOGGER: OnceLock<Logger> = OnceLock::new();
    match log::set_logger(LOGGER.get_or_init(|| Logger(uplink))) {
        Err(error) => eprintln!("logging stays off the supervisor's link: {error}"),
        Ok(()) => log::set_max_level(log::LevelFilter::Info),
    }
}

/// A panic on any thread ends the process, as `panic = "immediate-abort"` resets the board.
fn abort_on_panic() {
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        report(info);
        std::process::abort();
    }));
}

/// Exits once the supervisor's end closes. It touches no channel, so a stalled UI cannot hold it.
fn watch(link: &UnixStream) -> ! {
    loop {
        let mut fds = [PollFd::new(link, PollFlags::empty())];
        match poll(&mut fds, None) {
            Err(rustix::io::Errno::INTR) => {}
            Err(error) => {
                eprintln!("watching the supervisor's link: {error}");
                std::process::exit(1);
            }
            Ok(_) => {
                if fds
                    .iter()
                    .any(|fd| fd.revents().intersects(PollFlags::ERR | PollFlags::HUP))
                {
                    std::process::exit(0);
                }
                // Nothing else is asked for, so any other event would be reported without end.
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

/// Passes what the supervisor sends to the UI loop, whose full channels hold the supervisor back.
fn receive(mut link: &UnixStream, asks: &SyncSender<FromRemote>, controls: &SyncSender<Control>) {
    loop {
        let sent = match ToChild::read(&mut link) {
            Ok(ToChild::Ask(ask)) => asks.send(FromRemote::Ask(ask)).is_ok(),
            Ok(ToChild::Control(control)) => controls.send(control).is_ok(),
            Err(LinkError::Closed) => std::process::exit(0),
            Err(error) => {
                eprintln!("{}", chain(&error));
                std::process::exit(1);
            }
        };
        if !sent {
            return;
        }
    }
}

fn spawn(name: &'static str, run: impl FnOnce() + Send + 'static) -> Result<(), ChildError> {
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(run)
        .map(drop)
        .map_err(|source| ChildError::Spawn { name, source })
}

/// Sends the frame before the answer, as an answer that restarts the board ends it.
fn publish(uplink: &Uplink, frames: &FrameHub, seen: &mut u64, answers: &Receiver<FromUi>) {
    if let Some(snapshot) = frames.newer(*seen, Duration::ZERO) {
        *seen = snapshot.seq;
        uplink.send(&ToParent::Frame {
            asleep: snapshot.status.asleep,
            camera: snapshot.status.camera,
            rgb565: snapshot.rgb565.clone(),
        });
    }
    for message in answers.try_iter() {
        // `Rebooted` is sent only by the in-process restart, which a child never does.
        if let FromUi::Answer {
            answer,
            then_reboot,
        } = message
        {
            uplink.send(&ToParent::Answer {
                answer,
                then_reboot,
            });
        }
    }
}

/// Boots once and runs until the boot ends, then asks for a restart and waits to be killed.
pub fn run(config: &Config) -> Result<Infallible, ChildError> {
    serve(config, |_| None)
}

/// [`run`] over the node that `node` makes, or a simulated one for `None`.
pub(crate) fn serve(
    config: &Config,
    node: impl FnOnce(&Arc<StateDir>) -> Option<Node>,
) -> Result<Infallible, ChildError> {
    abort_on_panic();
    let state = Arc::new(StateDir::open_child(&config.state_dir).map_err(ChildError::State)?);
    let link = io::stdin()
        .as_fd()
        .try_clone_to_owned()
        .map(UnixStream::from)
        .map_err(ChildError::Socket)?;
    // Fails unless standard input is a connected socket.
    link.peer_addr().map_err(ChildError::Socket)?;
    let watched = link.try_clone().map_err(ChildError::Socket)?;
    spawn("sim-watch", move || watch(&watched))?;
    let reading = link.try_clone().map_err(ChildError::Socket)?;
    let uplink = Uplink(Arc::new(Mutex::new(link)));
    log_to(uplink.clone());

    let (ask, asks) = mpsc::sync_channel(1);
    let (answers, answered) = mpsc::sync_channel(1);
    let (to_board, controls) = mpsc::sync_channel(ui_loop::CONTROLS_MAX);
    spawn("sim-link", move || receive(&reading, &ask, &to_board))?;

    let frames = Arc::new(FrameHub::default());
    let node = node(&state);
    let ui = UiLoop {
        state,
        options: Options {
            fused: config.pin_policy == PinPolicy::MandatoryBound,
            network: config.network,
            iterations: Iterations::default(),
            settle_after: SETTLE_AFTER,
        },
        no_sleep: config.no_sleep,
        support_email: config.support_email.clone(),
        desk: Desk {
            asks,
            answers,
            boot: Arc::new(AtomicU64::new(0)),
            written: mpsc::sync_channel(1).1,
        },
        output: Output::default(),
        controls,
        frames: Arc::clone(&frames),
    };
    let mut seen = 0;
    ui.run_boot(node, || publish(&uplink, &frames, &mut seen, &answered))
        .map_err(ChildError::Ui)?;
    uplink.send(&ToParent::Restart);
    loop {
        std::thread::park();
    }
}
