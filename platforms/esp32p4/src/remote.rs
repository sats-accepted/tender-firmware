//! Spec 05, Order and Boundaries & constraints: the remote thread, on the console's port, and the
//! script's side of the UI's passes.

use std::io::{self, Read, Write};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::{Duration, Instant};

use esp_idf_svc::hal::task::thread::{MallocCap, ThreadSpawnConfiguration};
use esp_idf_svc::sys::EspError;
use tender_fw_board::touch::Controller;
use tender_fw_remote::{
    Act, Answer, Ask, Id, Inbox, Order, PanelState, Reply, Script, Status, Unread,
};
use tender_fw_ui::{
    DiagnosticsContext, Frame, Model, Point, PowerTransition, Request, ScreenPower, Time, chain,
    dump,
};

/// In PSRAM, so this thread may not call the flash API (spec 00, Boundaries & constraints).
const STACK: usize = 16 * 1024;
/// Below ESP-IDF's pthread default of 5, which the UI's thread runs at.
const PRIORITY: u8 = 4;
/// Sleeps under 1 ms busy-wait (ESP-IDF v5.5.6 `components/newlib/src/time.c:207`).
const TICK: Duration = Duration::from_millis(10);
/// Elapsed time after which console I/O yields for `TICK` to idle tasks (TWDT is 5 s, spec 00).
const YIELD_INTERVAL: Duration = Duration::from_millis(250);
/// The most bytes read per call, the UART's FIFO.
const READ_MAX: usize = 128;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("putting the remote thread's stack in PSRAM, below the UI's priority")]
    Config(#[source] EspError),
    #[error("giving later threads ESP-IDF's defaults back")]
    Restore(#[source] EspError),
    #[error("starting the remote thread")]
    Spawn(#[source] io::Error),
}

/// The UI's ends of the channels to the remote thread. Dropped, every command is answered
/// `stopped`.
pub struct Desk {
    answers: SyncSender<Answer>,
    asks: Receiver<Ask>,
}

/// Slow touch health-check interval while asleep with GPIO 50 INT armed (spec 01, Failure modes).
const SLEEP_HEALTH_POLL: Duration = Duration::from_secs(1);

enum SleepIrq {
    Armed { last_health_read: Option<Instant> },
    Disarmed,
}

/// The finger and the script, on one panel; with no `desk`, the finger alone.
pub(crate) struct Hands<'a> {
    controller: Option<Controller>,
    desk: Option<&'a Desk>,
    failed: bool,
    /// The last read succeeded, so touch can wake a sleeping screen.
    healthy: bool,
    irq: SleepIrq,
    script: Script,
    /// The finger last read is on the panel as part of a wake gesture.
    waking: bool,
}

impl Desk {
    fn ask(&self) -> Option<Ask> {
        self.asks.try_recv().ok()
    }

    /// Never waits: one command is out at a time, so the channel has room.
    fn answer(&self, answer: Answer) {
        // Fails only if the remote thread is gone, and nobody waits for the answer.
        self.answers.try_send(answer).ok();
    }
}

impl<'a> Hands<'a> {
    pub(crate) fn new(controller: Option<Controller>, desk: Option<&'a Desk>) -> Self {
        Self {
            controller,
            desk,
            failed: false,
            healthy: true,
            irq: SleepIrq::Disarmed,
            script: Script::default(),
            waking: false,
        }
    }

    pub(crate) fn set_sleep_irq(&mut self, arm: bool) {
        if arm {
            self.irq = if self
                .controller
                .as_mut()
                .is_some_and(Controller::arm_sleep_irq)
            {
                SleepIrq::Armed {
                    last_health_read: None,
                }
            } else {
                SleepIrq::Disarmed
            };
        } else {
            if let Some(controller) = &mut self.controller {
                controller.disarm_sleep_irq();
            }
            self.irq = SleepIrq::Disarmed;
        }
    }

    /// Whether a sleeping screen could be woken by touch and no press would be split.
    pub(crate) const fn can_sleep(&self) -> bool {
        self.controller.is_some() && self.healthy && !self.script.pressing()
    }

    pub(crate) const fn shot_pending(&self) -> bool {
        self.script.shot_pending()
    }

    /// The end of a pass, when the panel shows `sent`, drawn from `shown`.
    pub(crate) fn passed(&mut self, shown: &Model, sent: &Frame) {
        if let Some(desk) = self.desk
            && let Some(answer) = self.script.passed(shown, sent)
        {
            desk.answer(answer);
        }
    }

    /// `model` after what this pass's sample tapped or scanned on its screen, the request it makes,
    /// and what the sample did to the screen.
    // Kept out of the UI's loop so a `Model` does not add to its frame (`just frames`).
    #[inline(never)]
    pub(crate) fn read(
        &mut self,
        mut model: Model,
        power: &mut ScreenPower,
        now: Time,
        at: Duration,
    ) -> (Model, Option<Request>, PowerTransition) {
        let mut irq_woke = false;
        let mut wake = PowerTransition::Unchanged;
        let poll_finger = if power.is_asleep()
            && let SleepIrq::Armed { last_health_read } = self.irq
        {
            if self
                .controller
                .as_ref()
                .is_some_and(Controller::take_sleep_irq)
            {
                wake = power.note_activity(at);
                model.note_activity(at);
                irq_woke = true;
                true
            } else {
                last_health_read.is_none_or(|last| last.elapsed() >= SLEEP_HEALTH_POLL)
            }
        } else {
            true
        };
        let finger = if poll_finger {
            let sample = self.finger();
            self.healthy = sample.is_ok();
            if power.is_asleep()
                && let SleepIrq::Armed { last_health_read } = &mut self.irq
            {
                *last_health_read = Some(Instant::now());
            }
            sample
        } else {
            Ok(None)
        };
        let (swallowed, touched) = match finger {
            Err(Unread) => (self.waking || irq_woke, wake),
            Ok(sample) => {
                let step = power.touch_input(sample, at);
                self.waking = step.swallowed && sample.is_some();
                (step.swallowed || irq_woke, wake.then(step.transition))
            }
        };
        let panel = if swallowed {
            PanelState::Swallowing
        } else if power.is_asleep() {
            PanelState::Asleep
        } else {
            PanelState::Awake
        };
        let ask = || self.desk.and_then(Desk::ask);
        let sampled = self.script.sampled(&model, finger, panel, ask);
        // A wake's swallowed touch counts too, as it does for the screen.
        if sampled.activity || matches!(finger, Ok(Some(_))) {
            model.note_activity(at);
        }
        let transition = if sampled.activity {
            touched.then(power.note_activity(at))
        } else {
            touched
        };
        let (model, request) = match sampled.act {
            None => (model, None),
            Some(Act::Scanned(text)) => model.scanned(text, now),
            Some(Act::Tapped(target)) => model.tapped_with(target, now, || DiagnosticsContext {
                heap: Some(crate::heap::snapshot()),
                uptime_secs: u32::try_from(at.as_secs()).unwrap_or(u32::MAX),
            }),
        };
        (model, request, transition)
    }

    /// A pass before the first report, with nothing shown.
    pub(crate) fn unshown(&self) {
        if let Some(desk) = self.desk
            && let Some(ask) = desk.ask()
        {
            desk.answer(Script::unshown(ask));
        }
    }

    /// Where the finger is, `None` if lifted or never read; the first read to fail is logged.
    fn finger(&mut self) -> Result<Option<Point>, Unread> {
        let Some(controller) = &mut self.controller else {
            return Ok(None);
        };
        controller.finger().map_err(|error| {
            if !self.failed {
                log::warn!(
                    "skipping touch reads that fail, the first: {}",
                    chain(&error)
                );
                self.failed = true;
            }
            Unread
        })
    }
}

/// Starts the remote thread, which reads the console for as long as the board runs.
pub fn start() -> Result<Desk, Error> {
    let (ask, asks) = mpsc::sync_channel(1);
    let (answers, answered) = mpsc::sync_channel(1);
    ThreadSpawnConfiguration {
        name: Some(c"remote"),
        priority: PRIORITY,
        stack_alloc_caps: MallocCap::Spiram | MallocCap::Cap8bit,
        ..Default::default()
    }
    .set()
    .map_err(Error::Config)?;
    let spawned = std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(move || {
            Port {
                answered,
                ask,
                frame: Some(Frame::new()),
                last_yield: Instant::now(),
            }
            .serve()
        });
    // Before the UI's thread is spawned, whose stack stays in internal RAM (spec 01).
    ThreadSpawnConfiguration::default()
        .set()
        .map_err(Error::Restore)?;
    spawned.map_err(Error::Spawn)?;
    Ok(Desk { answers, asks })
}

struct Port {
    answered: Receiver<Answer>,
    ask: SyncSender<Ask>,
    /// The one buffer for shots; gone once the UI has stopped with it.
    frame: Option<Frame>,
    last_yield: Instant,
}

impl Port {
    fn serve(mut self) -> ! {
        log::info!("taking commands from the console");
        let mut console = io::stdin().lock();
        let mut inbox = Inbox::default();
        let mut failed = false;
        let mut bytes = [0; READ_MAX];
        loop {
            match console.read(&mut bytes) {
                Ok(0) => self.yield_tick(),
                Ok(read) => {
                    bytes
                        .iter()
                        .take(read)
                        .filter_map(|&byte| inbox.push(byte))
                        .for_each(|order| self.run(order));
                    self.maybe_yield();
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => self.yield_tick(),
                Err(error) => {
                    if !failed {
                        log::warn!("skipping console reads that fail, the first: {error}");
                        failed = true;
                    }
                    self.yield_tick();
                }
            }
        }
    }

    fn run(&mut self, order: Order) {
        let (id, answer) = match order {
            Order::Reply(reply) => return self.write(reply.to_string()),
            Order::Scan { id, text } => (id, self.asked(Ask::Scan { id, text })),
            Order::Shot(id) => {
                let frame = self.frame.take();
                let answer = frame.and_then(|frame| self.asked(Ask::Shot { id, frame }));
                (id, answer)
            }
            Order::Tap(tap) => (tap.id, self.asked(Ask::Tap(tap))),
        };
        let reply = match answer {
            None => Reply::Answer {
                id,
                status: Status::Stopped,
            },
            Some(Answer::NoShot { reply, frame }) => {
                self.frame = Some(frame);
                reply
            }
            Some(Answer::Reply(reply)) => reply,
            Some(Answer::Shot { id, frame }) => {
                dump::encode(&name(id), &frame).for_each(|line| self.write(line));
                self.frame = Some(frame);
                Reply::Answer {
                    id,
                    status: Status::Done,
                }
            }
        };
        self.write(reply.to_string());
    }

    /// The UI's answer, `None` if it is not running, or stopped before it answered.
    fn asked(&self, ask: Ask) -> Option<Answer> {
        self.ask.send(ask).ok()?;
        self.answered.recv().ok()
    }

    /// Writes `line` in one write (spec 05, Protocol) and yields once [`YIELD_INTERVAL`] has elapsed.
    fn write(&mut self, mut line: String) {
        line.push('\n');
        let mut console = io::stdout().lock();
        if let Err(error) = console
            .write_all(line.as_bytes())
            .and_then(|()| console.flush())
        {
            log::warn!("writing an answer to the console: {error}");
        }
        drop(console);
        self.maybe_yield();
    }

    fn maybe_yield(&mut self) {
        if self.last_yield.elapsed() >= YIELD_INTERVAL {
            self.yield_tick();
        }
    }

    fn yield_tick(&mut self) {
        std::thread::sleep(TICK);
        self.last_yield = Instant::now();
    }
}

fn name(Id(id): Id) -> String {
    format!("shot-{id}")
}
