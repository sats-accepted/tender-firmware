//! Spec 01, Rendering: the UI loop and its boundary with whatever backs it.

use core::convert::Infallible;
use core::time::Duration;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use emlit_board::display::{self, Panel};
use emlit_board::touch::Controller;
use emlit_ui::{
    Answer, Frames, Model, Network, NoAddress, NoCreate, NoInvoice, NoJoin, NoParse, NoScan,
    NoSend, NoStore, ROOM, Region, Report, Request, Time, Unsent, draw,
};
#[cfg(not(feature = "remote"))]
use emlit_ui::{Touch, chain};

#[cfg(feature = "remote")]
use crate::remote::{Desk, Hands};

/// In internal RAM (spec 00, Constraints).
pub const STACK: usize = 16 * 1024;
/// Between reads of the slot, the answers and the finger.
const POLL: Duration = Duration::from_millis(20);

/// The report the UI has not read yet, each replacing the last.
#[derive(Default)]
struct Slot(Mutex<Option<Report>>);

impl Slot {
    fn put(&self, report: Report) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(report);
    }

    fn take(&self) -> Option<Report> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

#[derive(Debug, thiserror::Error)]
#[error("the UI has stopped")]
pub struct Stopped;

const fn unsent<T>(error: &TrySendError<T>) -> Unsent {
    match error {
        TrySendError::Disconnected(_) => Unsent::Closed,
        TrySendError::Full(_) => Unsent::Full,
    }
}

pub struct Ui {
    answers: Receiver<Answer>,
    #[cfg(feature = "remote")]
    desk: Option<Desk>,
    requests: SyncSender<Request>,
    slot: Arc<Slot>,
}

#[cfg(feature = "remote")]
impl Ui {
    /// Takes a script's commands through `desk` as well (spec 05).
    #[must_use]
    pub fn commanded(self, desk: Desk) -> Self {
        Self {
            desk: Some(desk),
            ..self
        }
    }
}

#[derive(Clone)]
pub struct Reporter(Arc<Slot>);

impl Reporter {
    /// Replaces the report the UI has not read yet, if any.
    pub fn report(&self, report: Report) {
        self.0.put(report);
    }
}

pub struct Backer {
    answers: Answerer,
    reporter: Reporter,
    requests: Receiver<Request>,
}

/// Sends the UI its answers, from whichever thread has one.
#[derive(Clone)]
pub struct Answerer(SyncSender<Answer>);

impl Answerer {
    pub fn answer(&self, answer: Answer) -> Result<(), Unsent> {
        self.0.try_send(answer).map_err(|error| unsent(&error))
    }
}

#[must_use]
pub fn boundary() -> (Ui, Backer) {
    let slot = Arc::new(Slot::default());
    let (requests, asked) = mpsc::sync_channel(ROOM);
    let (answered, answers) = mpsc::sync_channel(ROOM);
    let ui = Ui {
        answers,
        #[cfg(feature = "remote")]
        desk: None,
        requests,
        slot: Arc::clone(&slot),
    };
    let backer = Backer {
        answers: Answerer(answered),
        reporter: Reporter(slot),
        requests: asked,
    };
    (ui, backer)
}

impl Backer {
    #[must_use]
    pub fn reporter(&self) -> Reporter {
        self.reporter.clone()
    }

    pub fn request(&self, timeout: Duration) -> Result<Option<Request>, Stopped> {
        match self.requests.recv_timeout(timeout) {
            Ok(request) => Ok(Some(request)),
            Err(RecvTimeoutError::Disconnected) => Err(Stopped),
            Err(RecvTimeoutError::Timeout) => Ok(None),
        }
    }

    pub fn answer(&self, answer: Answer) -> Result<(), Unsent> {
        self.answers.answer(answer)
    }

    #[must_use]
    pub fn answerer(&self) -> Answerer {
        self.answers.clone()
    }
}

/// A clock before 1970 reads as 1970.
#[must_use]
pub fn now() -> Time {
    Time(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default(),
    )
}

const fn unanswerable(request: &Request, error: Unsent) -> Answer {
    match request {
        Request::Acknowledge(_) => Answer::Acknowledge(NoStore::Unsent(error)),
        Request::Address => Answer::Address(Err(NoAddress::Unsent(error))),
        Request::Create(_) => Answer::Create(Err(NoCreate::Unsent(error))),
        Request::Import(_) => Answer::Import(NoStore::Unsent(error)),
        Request::Invoice { ticket, .. } => Answer::Invoice {
            ticket: *ticket,
            invoice: Err(NoInvoice::Unsent(error)),
        },
        Request::Join(_) => Answer::Join(NoJoin::Unsent(error)),
        Request::ParseInvoice { ticket, .. } => Answer::Parsed {
            parsed: Err(NoParse::Unsent(error)),
            ticket: *ticket,
        },
        Request::Scan => Answer::Scan(Err(NoScan::Unsent(error))),
        Request::Send { ticket, .. } => Answer::Sent {
            outcome: Err(NoSend::Unsent(error)),
            ticket: *ticket,
        },
        Request::Setup => Answer::Setup(NoJoin::Unsent(error)),
    }
}

#[cfg(not(feature = "remote"))]
struct Finger {
    controller: Controller,
    failed: bool,
    touch: Touch,
}

#[cfg(not(feature = "remote"))]
impl Finger {
    fn read(&mut self, model: Model, now: Time) -> (Model, Option<Request>) {
        match self.controller.finger() {
            Err(error) => {
                if !self.failed {
                    log::warn!(
                        "skipping touch reads that fail, the first: {}",
                        chain(&error)
                    );
                    self.failed = true;
                }
                (model, None)
            }
            Ok(sample) => {
                let (touch, tapped) = self.touch.sampled(&model, sample);
                self.touch = touch;
                match tapped {
                    None => (model, None),
                    Some(target) => model.tapped(target, now),
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Sent {
    pub duration: Duration,
    pub region: Region,
}

/// Timings of one redraw; `sent` is `None` when the drawn frame matched the last sent.
#[derive(Clone, Copy, Debug)]
pub struct Redraw {
    pub diffed: Duration,
    pub drawn: Duration,
    pub sent: Option<Sent>,
}

/// Nothing shows before the first report. Calls `first_shown` once, after the first frame.
pub fn run(
    panel: Panel,
    controller: Option<Controller>,
    ui: &Ui,
    network: Network,
    first_shown: impl FnOnce(),
) -> Result<Infallible, display::Error> {
    run_observed(panel, controller, ui, network, first_shown, |_| {})
}

// Kept out of `run_observed` so `Report` does not sit on its frame (`just frames`).
#[inline(never)]
fn take_report(ui: &Ui, network: Network, model: Option<Model>, now: Time) -> Option<Model> {
    match (model, ui.slot.take()) {
        (None, None) => None,
        (None, Some(report)) => Some(Model::new(network, report, now)),
        (Some(model), None) => Some(model),
        (Some(model), Some(report)) => Some(model.reported(report, now)),
    }
}

/// As [`run`], calling `on_redraw` after each redraw.
pub fn run_observed(
    mut panel: Panel,
    controller: Option<Controller>,
    ui: &Ui,
    network: Network,
    first_shown: impl FnOnce(),
    mut on_redraw: impl FnMut(Redraw),
) -> Result<Infallible, display::Error> {
    #[cfg(not(feature = "remote"))]
    let mut finger = controller.map(|controller| Finger {
        controller,
        failed: false,
        touch: Touch::Up,
    });
    #[cfg(feature = "remote")]
    let mut hands = Hands::new(controller, ui.desk.as_ref());
    let mut first_shown = Some(first_shown);
    let mut frames = Frames::default();
    let mut model: Option<Model> = None;
    let mut shown: Option<Model> = None;
    loop {
        std::thread::sleep(POLL);
        let now = now();
        let Some(current) = take_report(ui, network, model.take(), now) else {
            #[cfg(feature = "remote")]
            hands.unshown();
            continue;
        };
        let current = ui
            .answers
            .try_iter()
            .fold(current, |model, answer| model.answered(answer, now));
        #[cfg(not(feature = "remote"))]
        let (current, request) = match &mut finger {
            None => (current, None),
            Some(finger) => finger.read(current, now),
        };
        #[cfg(feature = "remote")]
        let (current, request) = hands.read(current, now);
        let current = match request {
            None => current,
            Some(request) => match ui.requests.try_send(request) {
                Ok(()) => current,
                Err(error) => {
                    let unsent = unsent(&error);
                    let (TrySendError::Disconnected(request) | TrySendError::Full(request)) = error;
                    current.answered(unanswerable(&request, unsent), now)
                }
            },
        };
        let current = current.ticked(now);
        if !shown
            .as_ref()
            .is_some_and(|shown| shown.same_shown(&current))
        {
            let draw_start = Instant::now();
            draw(&current, frames.drawn());
            let drawn = draw_start.elapsed();
            let diff_start = Instant::now();
            let update = frames.update();
            let diffed = diff_start.elapsed();
            let sent = if let Some(update) = update {
                let region = update.region();
                let send_start = Instant::now();
                // Returning drops the panel, leaving the backlight's gate to its pull-down (spec
                // 01, Evidence).
                panel.show(update)?;
                let duration = send_start.elapsed();
                if let Some(first_shown) = first_shown.take() {
                    first_shown();
                }
                Some(Sent { duration, region })
            } else {
                None
            };
            on_redraw(Redraw {
                diffed,
                drawn,
                sent,
            });
            shown = Some(current.clone());
        }
        #[cfg(feature = "remote")]
        if let Some(shown) = &shown {
            hands.passed(shown, frames.sent());
        }
        model = Some(current);
    }
}
