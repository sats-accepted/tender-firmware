//! Spec 01, Rendering: the UI loop and its boundary with whatever backs it. Reports pass through
//! one slot, requests and answers through queues of one; the loop redraws only a changed model
//! and never dumps.

use core::convert::Infallible;
use core::time::Duration;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use emlit_ui::{
    Answer, Frames, Model, Network, NoAddress, ROOM, Report, Request, Time, Touch, Unsent, chain,
    draw,
};
use esp_idf_svc::hal::gpio::Pins;
use esp_idf_svc::hal::i2c::I2C0;
use esp_idf_svc::hal::spi::SPI2;

use crate::display::{self, Panel};
use crate::touch::{self, Controller};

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

/// The UI's end has stopped, so no request will come.
#[derive(Debug, thiserror::Error)]
#[error("the UI has stopped")]
pub struct Stopped;

/// Why `error`'s request or answer did not cross its queue.
const fn unsent<T>(error: &TrySendError<T>) -> Unsent {
    match error {
        TrySendError::Disconnected(_) => Unsent::Closed,
        TrySendError::Full(_) => Unsent::Full,
    }
}

/// The UI's end of the boundary.
pub struct Ui {
    answers: Receiver<Answer>,
    requests: SyncSender<Request>,
    slot: Arc<Slot>,
}

/// Reports to the UI: the backer's, and a clone for whatever outlives it.
#[derive(Clone)]
pub struct Reporter(Arc<Slot>);

impl Reporter {
    /// Replaces the report the UI has not read yet, if any.
    pub fn report(&self, report: Report) {
        self.0.put(report);
    }
}

/// The backer's end of the boundary: the node's, or a fake's.
pub struct Backer {
    answers: SyncSender<Answer>,
    reporter: Reporter,
    requests: Receiver<Request>,
}

/// The two ends of one boundary.
#[must_use]
pub fn boundary() -> (Ui, Backer) {
    let slot = Arc::new(Slot::default());
    let (requests, asked) = mpsc::sync_channel(ROOM);
    let (answered, answers) = mpsc::sync_channel(ROOM);
    let ui = Ui {
        answers,
        requests,
        slot: Arc::clone(&slot),
    };
    let backer = Backer {
        answers: answered,
        reporter: Reporter(slot),
        requests: asked,
    };
    (ui, backer)
}

impl Backer {
    /// Reports into the UI's slot, for the backer and whoever outlives it.
    #[must_use]
    pub fn reporter(&self) -> Reporter {
        self.reporter.clone()
    }

    /// The next request, if one comes within `timeout`.
    ///
    /// # Errors
    /// When the UI has stopped.
    pub fn request(&self, timeout: Duration) -> Result<Option<Request>, Stopped> {
        match self.requests.recv_timeout(timeout) {
            Ok(request) => Ok(Some(request)),
            Err(RecvTimeoutError::Disconnected) => Err(Stopped),
            Err(RecvTimeoutError::Timeout) => Ok(None),
        }
    }

    /// Passes `answer` to the UI.
    ///
    /// # Errors
    /// When the UI has stopped, or holds as many answers as there can be requests, as when
    /// answering one twice.
    pub fn answer(&self, answer: Answer) -> Result<(), Unsent> {
        self.answers
            .try_send(answer)
            .map_err(|error| unsent(&error))
    }
}

/// Brings up the touch controller and then the panel, as the board wires them. A touch
/// controller that fails is logged and left out, as the screens draw without taps.
///
/// # Errors
/// When the panel cannot be brought up.
pub fn devices(
    spi: SPI2<'static>,
    i2c: I2C0<'static>,
    pins: Pins,
) -> Result<(Panel, Option<Controller>), display::Error> {
    let touch = touch::Pins {
        reset: pins.gpio29,
        scl: pins.gpio8,
        sda: pins.gpio7,
    };
    let controller = Controller::new(i2c, touch)
        .inspect_err(|error| log::warn!("no taps: {}", chain(error)))
        .ok();
    let panel = Panel::new(
        spi,
        display::Pins {
            backlight: pins.gpio28,
            cs: pins.gpio23,
            dc: pins.gpio26,
            mosi: pins.gpio20,
            reset: pins.gpio27,
            sclk: pins.gpio21,
        },
    )?;
    Ok((panel, controller))
}

/// The clock as the model reads it; a clock before 1970 reads as 1970.
#[must_use]
pub fn now() -> Time {
    Time(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default(),
    )
}

/// What failing to send `request` answers, so the screen shows it.
const fn unanswerable(request: Request, error: Unsent) -> Answer {
    match request {
        Request::Address => Answer::Address(Err(NoAddress::Unsent(error))),
    }
}

/// The touch controller and the finger as last read.
struct Finger {
    controller: Controller,
    failed: bool,
    touch: Touch,
}

impl Finger {
    /// Reads the finger at `now` and returns the model after any tap it made, and the tap's
    /// request.
    fn read(&mut self, model: Model, now: Time) -> (Model, Option<Request>) {
        match self.controller.finger() {
            // A failed read is skipped, the finger taken to be where it was.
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
                    Some(button) => model.tapped(button, now),
                }
            }
        }
    }
}

/// Draws what `ui`'s backer reports on `panel` and acts on taps read from `controller`, if
/// any, until sending a frame fails. Nothing shows before the first report.
///
/// # Errors
/// When a frame cannot be sent to the panel.
pub fn run(
    mut panel: Panel,
    controller: Option<Controller>,
    ui: &Ui,
    network: Network,
) -> Result<Infallible, display::Error> {
    let mut finger = controller.map(|controller| Finger {
        controller,
        failed: false,
        touch: Touch::Up,
    });
    let mut frames = Frames::default();
    let mut model: Option<Model> = None;
    let mut shown: Option<Model> = None;
    loop {
        std::thread::sleep(POLL);
        let now = now();
        let current = match (model.take(), ui.slot.take()) {
            (None, None) => continue,
            (None, Some(report)) => Model::new(network, report, now),
            (Some(model), None) => model,
            (Some(model), Some(report)) => model.reported(report, now),
        };
        let current = ui.answers.try_iter().fold(current, Model::answered);
        let (current, request) = match &mut finger {
            None => (current, None),
            Some(finger) => finger.read(current, now),
        };
        let current = match request {
            None => current,
            Some(request) => match ui.requests.try_send(request) {
                Ok(()) => current,
                Err(error) => current.answered(unanswerable(request, unsent(&error))),
            },
        };
        let current = current.ticked(now);
        if shown.as_ref() != Some(&current) {
            draw(&current, frames.drawn());
            if let Some(update) = frames.update() {
                // Returning drops the panel, whose backlight pin then floats to its pull-down.
                panel.show(update)?;
            }
            shown = Some(current.clone());
        }
        model = Some(current);
    }
}
