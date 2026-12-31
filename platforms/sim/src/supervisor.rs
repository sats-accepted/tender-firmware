//! Specs 01 and 05: the simulator's supervisor, which keeps the socket, the viewer and the state
//! directory's lock, and runs the board as a child process that a restart kills.

use std::convert::Infallible;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tender_fw_remote::Answer;
use tender_fw_ui::{Battery, Network, chain};

use crate::link::{LinkError, ToChild, ToParent};
use crate::nvs::StateDir;
use crate::remote_sock::{Desk, FromRemote, FromUi, Output};
use crate::ui_loop::{CONTROLS_MAX, Control, FrameHub, SimStatus, Stopped};
use crate::{Config, Error, Front};

/// The longest wait for a child's event before the controls and the socket are looked at.
const POLL: Duration = Duration::from_millis(5);
/// A child that takes nothing for this long has crashed.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// The waits before a crashed child is respawned, the last one repeating.
const BACKOFF: [Duration; 3] = [
    Duration::from_millis(200),
    Duration::from_secs(1),
    Duration::from_secs(5),
];
/// A child that ran this long starts the waits over.
const STEADY: Duration = Duration::from_secs(10);
/// The exit status of a child that would fail the same way again.
pub const REFUSED: i32 = 2;
/// A well-behaved child sends one answer and one restart at most before it is read.
const EVENTS_MAX: usize = 4;

/// What the child says that the supervisor's loop acts on.
#[derive(Debug)]
enum Event {
    Answer { answer: Answer, then_reboot: bool },
    Restart,
}

/// Why a child is to be replaced.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum End {
    Crashed,
    Reboot,
    Wipe,
}

#[derive(Debug, Default)]
struct Backoff {
    step: usize,
}

impl Backoff {
    /// The wait before respawning a child that crashed after `uptime`.
    fn after(&mut self, uptime: Duration) -> Duration {
        if uptime >= STEADY {
            self.step = 0;
        }
        let wait = BACKOFF.get(self.step).copied().unwrap_or(BACKOFF[2]);
        self.step = self.step.saturating_add(1);
        wait
    }
}

struct Board {
    child: Child,
    link: UnixStream,
    events: Receiver<Event>,
    reader: JoinHandle<()>,
    began: Instant,
}

/// What the reader of a child's link writes to.
struct Sinks {
    state: Arc<StateDir>,
    output: Output,
    frames: Arc<FrameHub>,
    network: Network,
    live: bool,
    boot: u64,
}

impl Sinks {
    /// Takes the child's messages until its end closes. Logs and frames never block, so the child
    /// is never held up writing them.
    fn read(&self, mut from: UnixStream, events: &SyncSender<Event>) {
        loop {
            let sent = match ToParent::read(&mut from) {
                Ok(ToParent::Answer {
                    answer,
                    then_reboot,
                }) => events
                    .send(Event::Answer {
                        answer,
                        then_reboot,
                    })
                    .is_ok(),
                Ok(ToParent::Frame {
                    asleep,
                    camera,
                    rgb565,
                }) => {
                    self.frame(asleep, camera, rgb565);
                    true
                }
                Ok(ToParent::Log(line)) => {
                    eprintln!("{line}");
                    self.output.log(line);
                    true
                }
                Ok(ToParent::Restart) => events.send(Event::Restart).is_ok(),
                Err(LinkError::Closed) => return,
                Err(error) => {
                    log::warn!("{}", chain(&error));
                    return;
                }
            };
            if !sent {
                return;
            }
        }
    }

    fn frame(&self, asleep: bool, camera: bool, rgb565: Vec<u8>) {
        let nvs = self.state.list_keys().unwrap_or_else(|error| {
            log::warn!("{}", chain(&error));
            Vec::new()
        });
        self.frames.publish(
            rgb565,
            SimStatus {
                network: self.network.to_string(),
                live: self.live,
                asleep,
                camera,
                boot: self.boot,
                nvs,
            },
        );
    }
}

fn spawn(command: impl Fn() -> Command, sinks: Sinks) -> Result<Board, Error> {
    let (link, theirs) = UnixStream::pair().map_err(Error::Link)?;
    link.set_write_timeout(Some(WRITE_TIMEOUT))
        .map_err(Error::Link)?;
    let reading = link.try_clone().map_err(Error::Link)?;
    let mut command = command();
    command
        .stdin(Stdio::from(OwnedFd::from(theirs)))
        .stdout(Stdio::null());
    let child = command.spawn().map_err(Error::Spawn)?;
    // It holds the child's end, which left open would keep the link from ever closing.
    drop(command);
    log::info!("board child {} started", child.id());
    let (events, received) = mpsc::sync_channel(EVENTS_MAX);
    let reader = std::thread::Builder::new()
        .name("sim-board".to_owned())
        .spawn(move || sinks.read(reading, &events))
        .map_err(Error::Spawn)?;
    Ok(Board {
        child,
        link,
        events: received,
        reader,
        began: Instant::now(),
    })
}

/// What a child left behind.
struct Reaped {
    status: ExitStatus,
    /// An answer it wrote that the loop had not taken.
    answer: Option<Answer>,
}

impl Board {
    fn write(&mut self, message: &ToChild) -> Result<(), io::Error> {
        io::Write::write_all(&mut self.link, &message.encode())
    }

    /// Kills the child if it still runs, waits for it, and reads its link to the end, so that
    /// nothing of its is written after this returns.
    fn reap(mut self) -> Result<Reaped, Error> {
        // SIGKILL. A child already on its way out keeps its own status.
        self.child.kill().map_err(Error::Kill)?;
        let status = self.child.wait().map_err(Error::Kill)?;
        let answer = self
            .events
            .iter()
            .filter_map(|event| match event {
                Event::Answer { answer, .. } => Some(answer),
                Event::Restart => None,
            })
            .last();
        if self.reader.join().is_err() {
            log::error!("the thread reading the board child panicked");
        }
        Ok(Reaped { status, answer })
    }
}

/// The supervisor's side of the remote thread and the viewer.
struct Supervisor {
    state: Arc<StateDir>,
    desk: Desk,
    output: Output,
    controls: Receiver<Control>,
    frames: Arc<FrameHub>,
    network: Network,
    live: bool,
    /// The viewer's last battery, which each new child is told.
    battery: Option<Battery>,
    /// The remote thread waits for one [`FromUi`].
    owed: bool,
    /// The last [`FromUi`] sent is not yet known to be queued for the socket.
    unwritten: bool,
    boot: u64,
}

/// What a turn of the loop found that ends the child.
struct Ending {
    why: End,
    /// The child's answer that restarts the board, held until it is dead.
    answer: Option<Answer>,
}

impl Ending {
    /// What two sources found in one turn: the first's, but a wipe is never lost to a restart.
    fn merged(first: Option<Self>, second: Option<Self>) -> Option<Self> {
        match (first, second) {
            (Some(first), Some(second)) if second.why == End::Wipe => Some(Self {
                why: End::Wipe,
                answer: first.answer,
            }),
            (first, second) => first.or(second),
        }
    }
}

impl From<End> for Ending {
    fn from(why: End) -> Self {
        Self { why, answer: None }
    }
}

impl Supervisor {
    fn sinks(&self) -> Sinks {
        Sinks {
            state: Arc::clone(&self.state),
            output: self.output.clone(),
            frames: Arc::clone(&self.frames),
            network: self.network,
            live: self.live,
            boot: self.boot,
        }
    }

    fn hand(&mut self, message: FromUi) {
        // The last one's signal was sent before the ask that this one answers.
        self.desk.written.try_recv().ok();
        // One is owed at a time, so the channel has room; it fails only with the thread gone,
        // which the next turn finds.
        self.unwritten = self.desk.answers.try_send(message).is_ok();
        self.owed = false;
    }

    /// Waits until the last [`FromUi`] is queued for the socket, or the remote thread is gone.
    fn flush(&mut self) {
        if std::mem::take(&mut self.unwritten) {
            self.desk.written.recv().ok();
        }
    }

    fn answer(&mut self, answer: Answer, then_reboot: bool) {
        self.hand(FromUi::Answer {
            answer,
            then_reboot,
        });
    }

    fn child_turn(&mut self, board: &Board) -> Option<Ending> {
        match board.events.recv_timeout(POLL) {
            Err(RecvTimeoutError::Disconnected) => Some(End::Crashed.into()),
            Err(RecvTimeoutError::Timeout) => None,
            Ok(Event::Answer {
                answer,
                then_reboot: false,
            }) => {
                self.answer(answer, false);
                None
            }
            Ok(Event::Answer {
                answer,
                then_reboot: true,
            }) => Some(Ending {
                why: End::Reboot,
                answer: Some(answer),
            }),
            Ok(Event::Restart) => Some(End::Reboot.into()),
        }
    }

    fn viewer_turn(&mut self, board: &mut Board) -> Option<Ending> {
        let controls: Vec<_> = self.controls.try_iter().take(CONTROLS_MAX).collect();
        controls.into_iter().fold(None, |ending, control| {
            let why = match control {
                Control::Reboot => Some(End::Reboot),
                Control::Wipe => Some(End::Wipe),
                control => {
                    if let Control::Battery(battery) = control {
                        self.battery = battery;
                    }
                    board.write(&ToChild::Control(control)).err().map(|error| {
                        log::warn!("writing to the board child: {error}");
                        End::Crashed
                    })
                }
            };
            Ending::merged(ending, why.map(Ending::from))
        })
    }

    fn remote_turn(&mut self, board: &mut Board) -> Result<Option<Ending>, Error> {
        if self.owed {
            return Ok(None);
        }
        match self.desk.asks.try_recv() {
            Err(TryRecvError::Disconnected) => Err(Error::Ui(Stopped)),
            Err(TryRecvError::Empty) => Ok(None),
            Ok(FromRemote::Ask(ask)) => {
                self.owed = true;
                Ok(board.write(&ToChild::Ask(ask)).err().map(|error| {
                    log::warn!("writing to the board child: {error}");
                    End::Crashed.into()
                }))
            }
            Ok(FromRemote::Reset) => {
                self.owed = true;
                Ok(Some(End::Reboot.into()))
            }
        }
    }

    /// Ends the remote thread's view of the boot: the reply still owed, then the banner.
    fn announce(&mut self, answer: Option<Answer>) {
        // Before the send, or the remote thread stages its next line in the boot that is ending.
        self.desk.boot.fetch_add(1, Ordering::Release);
        let unasked = match answer {
            Some(answer) => {
                self.answer(answer, true);
                false
            }
            None if self.owed || self.desk.asks.try_recv().is_ok() => {
                self.hand(FromUi::Rebooted);
                false
            }
            None => true,
        };
        // Before the next child's logs, and before a banner that would split a reply.
        self.flush();
        if unasked {
            self.output.banner(None);
        }
    }

    /// Runs one child until it is to be replaced, and says how long to wait before the next.
    fn run_board(
        &mut self,
        command: &impl Fn() -> Command,
        backoff: &mut Backoff,
    ) -> Result<Duration, Error> {
        let mut board = spawn(command, self.sinks())?;
        let battery = ToChild::Control(Control::Battery(self.battery));
        let mut ending = self
            .battery
            .is_some()
            .then(|| board.write(&battery).err())
            .flatten()
            .map(|_| End::Crashed.into());
        let Ending { why, answer } = loop {
            if let Some(ending) = ending {
                break ending;
            }
            let child = self.child_turn(&board);
            let viewers = self.viewer_turn(&mut board);
            // A board about to be replaced takes no more asks.
            ending = match Ending::merged(child, viewers) {
                Some(ending) => Some(ending),
                None => self.remote_turn(&mut board)?,
            };
        };
        let uptime = board.began.elapsed();
        let reaped = board.reap()?;
        if reaped.status.code() == Some(REFUSED) {
            return Err(Error::Refused);
        }
        let wait = match why {
            End::Crashed => {
                log::warn!("board child exited: {}", reaped.status);
                backoff.after(uptime)
            }
            End::Reboot => Duration::ZERO,
            End::Wipe => {
                if let Err(error) = self.state.erase() {
                    log::error!("{}", chain(&error));
                }
                Duration::ZERO
            }
        };
        self.boot += 1;
        self.announce(answer.or(reaped.answer));
        Ok(wait)
    }
}

/// Serves as [`crate::run`] does, with each boot a process that `command` starts and that
/// [`crate::child::run`] serves. Fails with [`Error::Refused`] if a child exits [`REFUSED`].
pub fn run(config: &Config, command: impl Fn() -> Command) -> Result<Infallible, Error> {
    let Front {
        state,
        desk,
        output,
        controls,
        frames,
        ready,
    } = Front::start(config)?;
    state.share_lock().map_err(Error::Share)?;
    println!("{ready}");
    let mut supervisor = Supervisor {
        state,
        desk,
        output,
        controls,
        frames,
        network: config.network,
        live: config.live,
        battery: None,
        owed: false,
        unwritten: false,
        boot: 0,
    };
    let mut backoff = Backoff::default();
    loop {
        std::thread::sleep(supervisor.run_board(&command, &mut backoff)?);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wipe_is_kept_beside_a_restart_or_a_crash() {
        let why = |first: Option<End>, second: Option<End>| {
            Ending::merged(first.map(Ending::from), second.map(Ending::from))
                .map(|ending| ending.why)
        };
        for other in [End::Crashed, End::Reboot, End::Wipe] {
            assert_eq!(why(Some(other), Some(End::Wipe)), Some(End::Wipe));
            assert_eq!(why(Some(End::Wipe), Some(other)), Some(End::Wipe));
        }
        assert_eq!(
            why(Some(End::Crashed), Some(End::Reboot)),
            Some(End::Crashed)
        );
        assert_eq!(why(None, Some(End::Reboot)), Some(End::Reboot));
        assert_eq!(why(None, None), None);
    }

    #[test]
    fn crashes_wait_longer_until_a_child_runs_steadily() {
        let mut backoff = Backoff::default();
        let soon = Duration::from_secs(1);
        let waits =
            [soon, soon, soon, soon, STEADY, soon].map(|uptime| backoff.after(uptime).as_millis());
        assert_eq!(waits, [200, 1_000, 5_000, 5_000, 200, 1_000]);
    }
}
