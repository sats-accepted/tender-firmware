//! Specs 01 and 06, Rendering and backer boundary: the UI loop and its backer.

use core::convert::Infallible;
use core::time::Duration;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use tender_fw_board::display::{self, Panel};
use tender_fw_board::i2c::Bus;
use tender_fw_board::pmic::Pmic;
use tender_fw_board::touch::Controller;
#[cfg(feature = "remote")]
use tender_fw_ui::draw;
use tender_fw_ui::{
    Answer, FeeEstimate, Frame, Frames, Model, Network, NoActivity, NoAddress, NoBackup, NoCreate,
    NoInvoice, NoJoin, NoParse, NoPin, NoRecovery, NoSave, NoScan, NoSend, NoStore, NoSweep,
    NoUpdate, PinOutcome, PinStatus, PollFailure, PowerPoll, PowerTransition, Preferences, ROOM,
    RateTable, Region, Rendered, Report, Request, ScreenPower, SupportEmail, Time, TzOffset,
    Unsent, battery_asleep, chain, render,
};
#[cfg(not(feature = "remote"))]
use tender_fw_ui::{DiagnosticsContext, Touch};

use crate::camera::{self, CameraHandle};
#[cfg(feature = "remote")]
use crate::remote::{Desk, Hands};

/// In internal RAM (spec 00, Boundaries & constraints).
pub const STACK: usize = 16 * 1024;
/// Between reads of the slot, the answers and the finger.
const POLL: Duration = Duration::from_millis(20);
/// UI loop cadence while sleeping; in the polling fallback, taps shorter than this can be missed (spec 01).
const SLEEP_POLL: Duration = Duration::from_millis(50);
/// Slow touch health-check interval while asleep with GPIO 50 INT armed (spec 01, Failure modes).
#[cfg(not(feature = "remote"))]
const SLEEP_HEALTH_POLL: Duration = Duration::from_secs(1);
/// Caps viewfinder panel blits at 4 fps to avoid interfering with C6 Wi-Fi (spec 06, Behaviour).
const PREVIEW_INTERVAL: Duration = Duration::from_millis(250);

/// The latest value the UI has not read yet.
struct Slot<T>(Mutex<Option<T>>);

impl<T> Default for Slot<T> {
    fn default() -> Self {
        Self(Mutex::new(None))
    }
}

impl<T> Slot<T> {
    fn put(&self, value: T) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(value);
    }

    fn take(&self) -> Option<T> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

/// What the backer publishes, each value replacing the last of its kind.
#[derive(Default)]
struct Slots {
    pin: Slot<PinStatus>,
    pin_mandatory: Slot<bool>,
    backup_needed: Slot<bool>,
    preferences: Slot<Preferences>,
    rates: Slot<RateTable>,
    report: Slot<Report>,
    sweep_configured: Slot<bool>,
    time_zone: Slot<TzOffset>,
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
    fail_stopped: Arc<AtomicBool>,
    requests: SyncSender<Request>,
    slots: Arc<Slots>,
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
pub struct Reporter(Arc<Slots>);

impl Reporter {
    /// Replaces the report the UI has not read yet, if any.
    pub fn report(&self, report: Report) {
        self.0.report.put(report);
    }

    /// Replaces whether the seed's backup is owed, if the UI has not read that yet.
    pub fn backup_needed(&self, backup_needed: bool) {
        self.0.backup_needed.put(backup_needed);
    }

    /// Replaces the settings the UI has not read yet, if any.
    pub fn preferences(&self, preferences: Preferences) {
        self.0.preferences.put(preferences);
    }

    /// Replaces the rates the UI has not read yet, if any.
    pub fn rates(&self, rates: RateTable) {
        self.0.rates.put(rates);
    }

    /// Replaces whether an auto-sweep record exists in NVS, for `More` visibility.
    pub fn sweep_configured(&self, configured: bool) {
        self.0.sweep_configured.put(configured);
    }

    /// Replaces the stored time zone offset the UI has not read yet, if any.
    pub fn time_zone(&self, offset: TzOffset) {
        self.0.time_zone.put(offset);
    }

    /// Replaces the PIN status the UI has not read yet, if any.
    pub fn pin_status(&self, status: PinStatus) {
        self.0.pin.put(status);
    }

    /// Replaces whether the board enforces a mandatory, non-removable Owner PIN.
    pub fn pin_mandatory(&self, mandatory: bool) {
        self.0.pin_mandatory.put(mandatory);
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

/// A boundary whose UI no fail-stop reaches.
#[must_use]
pub fn boundary() -> (Ui, Backer) {
    boundary_with_fail_stop(Arc::new(AtomicBool::new(false)))
}

/// Once `fail_stopped` is set, the UI drops the node's answers.
#[must_use]
pub fn boundary_with_fail_stop(fail_stopped: Arc<AtomicBool>) -> (Ui, Backer) {
    let slots = Arc::new(Slots::default());
    let (requests, asked) = mpsc::sync_channel(ROOM);
    let (answered, answers) = mpsc::sync_channel(ROOM);
    let ui = Ui {
        answers,
        #[cfg(feature = "remote")]
        desk: None,
        fail_stopped,
        requests,
        slots: Arc::clone(&slots),
    };
    let backer = Backer {
        answers: Answerer(answered),
        reporter: Reporter(slots),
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

/// None for a request that takes no answer.
#[expect(clippy::too_many_lines, reason = "one arm per request")]
const fn unanswerable(request: &Request, error: Unsent) -> Option<Answer> {
    Some(match request {
        Request::Acknowledge(_) | Request::ConfirmSeedBackup(_) | Request::FinishOnboarding => {
            Answer::Acknowledge(NoStore::Unsent(error))
        }
        Request::Activity { ticket, .. } => Answer::Activity {
            page: Err(NoActivity::Unsent(error)),
            ticket: *ticket,
        },
        Request::Address => Answer::Address(Err(NoAddress::Unsent(error))),
        Request::BackToCurrency
        | Request::BackToWelcome
        | Request::ChooseCurrency(_)
        | Request::ChooseMode(_)
        | Request::SetBalanceDisplay { .. }
        | Request::SetCurrency { .. }
        | Request::SetMode { .. }
        | Request::SetQrOrientation { .. }
        | Request::SkipPin => Answer::Saved(Err(NoSave::Unsent(error))),
        Request::BumpOnchain { ticket, .. } => Answer::Bumped {
            outcome: tender_fw_ui::BumpAnswer::Failed(tender_fw_ui::NoBump::Unsent(error)),
            ticket: *ticket,
        },
        Request::CancelSweepResolve | Request::SaveTimeZone { .. } => return None,
        Request::ConfirmRunningBackup { .. } => {
            Answer::BackupConfirmed(Err(NoBackup::Unsent(error)))
        }
        Request::Create(_) | Request::CreateMerchantSeed => {
            Answer::Create(Err(NoCreate::Unsent(error)))
        }
        Request::EstimateFee { ticket, .. } => Answer::EstimatedFee {
            estimate: FeeEstimate::Unavailable,
            ticket: *ticket,
        },
        Request::ForceTakeover { .. } | Request::StartFreshStore { .. } => {
            Answer::Recovery(NoRecovery::Unsent(error))
        }
        Request::Import(_) => Answer::Import(NoStore::Unsent(error)),
        Request::Invoice { ticket, .. } => Answer::Invoice {
            ticket: *ticket,
            invoice: Err(NoInvoice::Unsent(error)),
        },
        Request::Join { .. } => Answer::Join(NoJoin::Unsent(error)),
        Request::ParseInvoice { ticket, .. } => Answer::Parsed {
            parsed: Err(NoParse::Unsent(error)),
            ticket: *ticket,
        },
        Request::PreflightOnchainCustom { ticket, .. } => Answer::OnchainCustomPreflight {
            outcome: Err(tender_fw_ui::NoPreflight::Unavailable),
            ticket: *ticket,
        },
        Request::PreflightOnchainTiers { ticket, .. } => Answer::OnchainTiersPreflight {
            outcome: Err(tender_fw_ui::NoPreflight::Unavailable),
            ticket: *ticket,
        },
        Request::PrepareBolt11SendAll { ticket, .. } | Request::PrepareLnurl { ticket, .. } => {
            Answer::LightningPrepared {
                outcome: Err(tender_fw_ui::NoPrepare::Unsent(error)),
                ticket: *ticket,
            }
        }
        Request::ReadBump { ticket, .. } => Answer::BumpRead {
            outcome: tender_fw_ui::BumpReadAnswer::Refused(tender_fw_ui::NoBump::Unsent(error)),
            ticket: *ticket,
        },
        Request::ReadSeedForBackup { .. } => Answer::SeedForBackup(Err(NoBackup::Unsent(error))),
        Request::ReadSweep { ticket, .. } => Answer::SweepState {
            outcome: Err(NoSweep::Unsent(error)),
            ticket: *ticket,
        },
        Request::RemovePin { ticket, .. } => Answer::PinRemoved {
            outcome: Err(NoPin::Unsent(error)),
            ticket: *ticket,
        },
        Request::RemoveSweep { ticket, .. }
        | Request::SaveSweep { ticket, .. }
        | Request::SetSweepEnabled { ticket, .. } => Answer::SweepChanged {
            outcome: Err(NoSweep::Unsent(error)),
            ticket: *ticket,
        },
        Request::ResolveSweep { ticket, .. } => Answer::SweepResolved {
            outcome: Err(NoSweep::Unsent(error)),
            ticket: *ticket,
        },
        Request::Scan { .. } => Answer::Scan(Err(NoScan::Unsent(error))),
        Request::Send { ticket, .. } | Request::SendOnchain { ticket, .. } => Answer::Sent {
            outcome: Err(NoSend::Unsent(error)),
            ticket: *ticket,
        },
        Request::SetPin { ticket, .. } => Answer::PinSet {
            outcome: Err(NoPin::Unsent(error)),
            ticket: *ticket,
        },
        Request::Setup { .. } => Answer::Setup(NoJoin::Unsent(error)),
        Request::SweepNow { ticket, .. } => Answer::SweepTriggered {
            outcome: Err(NoSweep::Unsent(error)),
            ticket: *ticket,
        },
        Request::UnlockSetup { ticket, .. } => Answer::SetupUnlocked {
            outcome: Err(NoPin::Unsent(error)),
            ticket: *ticket,
        },
        Request::Update { .. } => Answer::Update(NoUpdate::Unsent(error)),
        Request::VerifyPin { ticket, .. } => Answer::PinVerified {
            outcome: PinOutcome::Refused(NoPin::Unsent(error)),
            ticket: *ticket,
        },
    })
}

#[cfg(not(feature = "remote"))]
enum SleepIrq {
    Armed { last_health_read: Option<Instant> },
    Disarmed,
}

#[cfg(not(feature = "remote"))]
struct Finger {
    controller: Controller,
    failed: bool,
    /// The last read succeeded, so touch can wake a sleeping screen.
    healthy: bool,
    irq: SleepIrq,
    touch: Touch,
}

#[cfg(not(feature = "remote"))]
impl Finger {
    const fn new(controller: Controller) -> Self {
        Self {
            controller,
            failed: false,
            healthy: true,
            irq: SleepIrq::Disarmed,
            touch: Touch::Up,
        }
    }

    fn set_sleep_irq(&mut self, arm: bool) {
        if arm {
            self.irq = if self.controller.arm_sleep_irq() {
                SleepIrq::Armed {
                    last_health_read: None,
                }
            } else {
                SleepIrq::Disarmed
            };
        } else {
            self.controller.disarm_sleep_irq();
            self.irq = SleepIrq::Disarmed;
        }
    }

    fn read(
        &mut self,
        mut model: Model,
        power: &mut ScreenPower,
        now: Time,
        at: Duration,
    ) -> (Model, Option<Request>, PowerTransition) {
        let mut wake = PowerTransition::Unchanged;
        if power.is_asleep()
            && let SleepIrq::Armed { last_health_read } = self.irq
        {
            if self.controller.take_sleep_irq() {
                wake = power.note_activity(at);
                model.note_activity(at);
            } else if last_health_read.is_some_and(|last| last.elapsed() < SLEEP_HEALTH_POLL) {
                return (model, None, PowerTransition::Unchanged);
            }
        }
        match self.controller.finger() {
            Err(error) => {
                self.healthy = false;
                if power.is_asleep()
                    && let SleepIrq::Armed { last_health_read } = &mut self.irq
                {
                    *last_health_read = Some(Instant::now());
                }
                if !self.failed {
                    log::warn!(
                        "skipping touch reads that fail, the first: {}",
                        chain(&error)
                    );
                    self.failed = true;
                }
                (model, None, wake)
            }
            Ok(sample) => {
                self.healthy = true;
                if power.is_asleep()
                    && let SleepIrq::Armed { last_health_read } = &mut self.irq
                {
                    *last_health_read = Some(Instant::now());
                }
                if sample.is_some() {
                    model.note_activity(at);
                }
                let step = power.touch_input(sample, at);
                let (touch, tapped) = self.touch.sampled(&model, step.point);
                self.touch = touch;
                let (model, request) = match tapped {
                    None => (model, None),
                    Some(target) => model.tapped_with(target, now, || DiagnosticsContext {
                        heap: Some(crate::heap::snapshot()),
                        uptime_secs: u32::try_from(at.as_secs()).unwrap_or(u32::MAX),
                    }),
                };
                (model, request, wake.then(step.transition))
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Sent {
    pub duration: Duration,
    pub region: Region,
}

/// Timings of one redraw; `sent` is `None` when no pixel differed from the frame last sent.
#[derive(Clone, Copy, Debug)]
pub struct Redraw {
    pub rendered: Duration,
    pub sent: Option<Sent>,
}

fn suppressed(ui: &Ui, answer: &Answer) -> bool {
    ui.fail_stopped.load(Ordering::Acquire) && answer.is_node_owned()
}

#[inline(never)]
fn send_request(ui: &Ui, model: Model, request: Option<Request>, now: Time) -> Model {
    match request {
        None => model,
        Some(request) => match ui.requests.try_send(request) {
            Ok(()) => model,
            Err(error) => {
                let unsent = unsent(&error);
                let (TrySendError::Disconnected(request) | TrySendError::Full(request)) = error;
                match unanswerable(&request, unsent) {
                    Some(answer) if suppressed(ui, &answer) => model,
                    // An `Err` answer or an estimate never asks for more.
                    Some(answer) => model.answered(answer, now).0,
                    None => {
                        log::warn!("asking to keep {request:?}: {unsent}");
                        model
                    }
                }
            }
        },
    }
}

#[inline(never)]
fn apply_answers(ui: &Ui, model: &mut Option<Model>, now: Time) {
    if let Some(current) = model.take() {
        // Each answer is received before the latch is read, so the one-slot queue always drains.
        let live = ui
            .answers
            .try_iter()
            .filter(|answer| !suppressed(ui, answer));
        *model = Some(live.fold(current, |acc, answer| {
            let (model, request) = acc.answered(answer, now);
            send_request(ui, model, request, now)
        }));
    }
}

#[cfg(not(feature = "remote"))]
#[inline(never)]
fn step_finger(
    ui: &Ui,
    finger: &mut Finger,
    model: &mut Option<Model>,
    power: &mut ScreenPower,
    now: Time,
    at: Duration,
) -> PowerTransition {
    let Some(current) = model.take() else {
        return PowerTransition::Unchanged;
    };
    let (next, request, transition) = finger.read(current, power, now, at);
    *model = Some(send_request(ui, next, request, now));
    transition
}

#[cfg(feature = "remote")]
#[inline(never)]
fn step_hands(
    ui: &Ui,
    hands: &mut Hands<'_>,
    model: &mut Option<Model>,
    power: &mut ScreenPower,
    now: Time,
    at: Duration,
) -> PowerTransition {
    let Some(current) = model.take() else {
        return PowerTransition::Unchanged;
    };
    let (next, request, transition) = hands.read(current, power, now, at);
    *model = Some(send_request(ui, next, request, now));
    transition
}

#[inline(never)]
fn sync_camera(
    ui: &Ui,
    camera: &mut CameraState,
    model: &mut Option<Model>,
    now: Time,
    at: Duration,
) {
    if let Some(current) = model.take() {
        let (next, request) = camera.sync(current, now, at);
        *model = Some(send_request(ui, next, request, now));
    }
}

struct CameraState {
    active: Option<CameraHandle>,
    bus: Option<Bus>,
    last_preview_draw: Option<Instant>,
    reaping: Option<CameraHandle>,
    shown_preview_seq: u32,
}

impl CameraState {
    const fn new(bus: Option<Bus>) -> Self {
        Self {
            active: None,
            bus,
            last_preview_draw: None,
            reaping: None,
            shown_preview_seq: 0,
        }
    }

    fn begin_reap(&mut self) {
        if let Some(handle) = self.active.take() {
            handle.signal_stop();
            self.reaping = Some(handle);
            self.shown_preview_seq = 0;
            self.last_preview_draw = None;
        }
    }

    #[inline(never)]
    fn sync(&mut self, mut model: Model, now: Time, at: Duration) -> (Model, Option<Request>) {
        if self.reaping.as_ref().is_some_and(CameraHandle::is_finished) {
            self.reaping = None;
        }
        if !model.is_camera_open() {
            self.begin_reap();
            return (model, None);
        }
        if self.active.is_none()
            && self.reaping.is_none()
            && let Some(bus) = self.bus.clone()
        {
            match CameraHandle::spawn(bus) {
                Ok(handle) => self.active = Some(handle),
                Err(error) => return (model.camera_failed(error), None),
            }
        }
        match self.active.as_ref().and_then(CameraHandle::try_event) {
            Some(camera::Event::Decoded(raw)) => {
                self.begin_reap();
                model.note_activity(at);
                model.scanned(raw, now)
            }
            Some(camera::Event::Failed(error)) => {
                self.begin_reap();
                (model.camera_failed(error), None)
            }
            None => (model, None),
        }
    }

    fn preview_due(&self) -> bool {
        let Some(handle) = &self.active else {
            return false;
        };
        let seq = handle.preview_seq();
        seq != 0
            && seq != self.shown_preview_seq
            && self
                .last_preview_draw
                .is_none_or(|drawn| drawn.elapsed() >= PREVIEW_INTERVAL)
    }

    #[inline(never)]
    fn blit_preview(&mut self, frame: &mut Frame) -> bool {
        let Some(handle) = &mut self.active else {
            return false;
        };
        let seq = handle.blit_preview(frame);
        if seq != 0 {
            self.shown_preview_seq = seq;
            self.last_preview_draw = Some(Instant::now());
        }
        seq != 0
    }
}

// Kept out of `run_observed` so `Report` does not sit on its frame (`just frames`).
#[inline(never)]
fn take_report(
    ui: &Ui,
    network: Option<Network>,
    support_email: Option<&SupportEmail>,
    model: Option<Model>,
    now: Time,
    at: Duration,
) -> Option<Model> {
    let mut model = match (model, ui.slots.report.take()) {
        (None, None) => None,
        (None, Some(report)) => {
            let mut created = Model::new(network, report, now);
            created.set_device_info(cfg!(feature = "fused"), support_email.cloned());
            Some(created)
        }
        (Some(model), None) => Some(model),
        (Some(model), Some(report)) => Some(model.reported(report, now)),
    };
    // Left in their slots until there is a model to take them.
    if let Some(model) = &mut model {
        if let Some(status) = ui.slots.pin.take() {
            model.pin_status(status, at);
        }
        if let Some(mandatory) = ui.slots.pin_mandatory.take() {
            model.set_pin_mandatory(mandatory);
        }
        if let Some(backup_needed) = ui.slots.backup_needed.take() {
            model.set_backup_needed(backup_needed);
        }
        if let Some(preferences) = ui.slots.preferences.take() {
            model.set_preferences(preferences);
        }
        if let Some(rates) = ui.slots.rates.take() {
            model.set_rates(rates);
        }
        if let Some(configured) = ui.slots.sweep_configured.take() {
            model.set_sweep_configured(configured);
        }
    }
    if let Some(model) = &mut model
        && let Some(offset) = ui.slots.time_zone.take()
    {
        model.set_time_zone(offset);
    }
    model
}

/// What the UI's thread alone says of the screen.
#[derive(Clone, Default)]
pub struct ScreenFlags {
    pub asleep_on_battery: Arc<AtomicBool>,
    pub awake: Arc<AtomicBool>,
    pub holds_sweeps: Arc<AtomicBool>,
}

/// Cleared on drop, so a stopped UI never leaves main in modem sleep, fetching rates, or holding
/// background auto-sweeps.
struct Published(ScreenFlags);

impl Published {
    fn battery_asleep(&self, asleep: bool) {
        self.0.asleep_on_battery.store(asleep, Ordering::Release);
    }

    fn awake(&self, awake: bool) {
        self.0.awake.store(awake, Ordering::Release);
    }

    fn holds_sweeps(&self, held: bool) {
        self.0.holds_sweeps.store(held, Ordering::Release);
    }
}

impl Drop for Published {
    fn drop(&mut self) {
        self.battery_asleep(false);
        self.awake(false);
        self.holds_sweeps(false);
    }
}

// Kept out of `run_observed`, as `take_report` is (`just frames`).
#[inline(never)]
fn apply_power(
    transition: PowerTransition,
    panel: &mut Panel,
    frames: &mut Frames,
    shown: &mut Option<Model>,
    model: &mut Option<Model>,
    set_sleep_irq: impl FnOnce(bool),
    published: &Published,
) -> Result<(), display::Error> {
    match transition {
        PowerTransition::Slept => {
            // Arm GPIO 50 before `panel.sleep()`'s 120 ms block so presses during entry are latched.
            set_sleep_irq(true);
            panel.sleep()?;
            log::info!("screen asleep");
            if let Some(model) = model {
                model.lock_now();
            }
        }
        PowerTransition::Unchanged => {}
        PowerTransition::Woke => {
            // Before `panel.wake()`'s 120 ms block, or main leaves modem sleep that much later.
            published.battery_asleep(false);
            set_sleep_irq(false);
            panel.wake()?;
            frames.invalidate();
            *shown = None;
            log::info!("screen awake");
        }
    }
    Ok(())
}

/// The end of a pass on a sleeping screen: nothing goes to the panel, and a shot is drawn from
/// the current model (spec 05, Order).
#[cfg(feature = "remote")]
#[inline(never)]
fn pass_asleep(hands: &mut Hands<'_>, current: &Model, frames: &mut Frames) {
    if hands.shot_pending() {
        draw(current, frames.drawn());
        hands.passed(current, frames.drawn());
    } else {
        hands.passed(current, frames.sent());
    }
}

/// What the UI reaches over I2C0, each `None` if it did not come up.
pub struct I2cDevices {
    pub bus: Option<Bus>,
    pub controller: Option<Controller>,
    pub pmic: Option<Pmic>,
}

// Kept out of `run_observed`, as `take_report` is (`just frames`).
#[inline(never)]
fn poll_pmic(
    polled: &mut Option<(Pmic, PowerPoll)>,
    model: &mut Option<Model>,
    asleep: bool,
    at: Duration,
) {
    let (Some((pmic, poll)), Some(model)) = (polled, model) else {
        return;
    };
    if model.is_camera_open() || !poll.due(at, asleep) {
        return;
    }
    match pmic.read() {
        Err(error) => match poll.failed(at) {
            PollFailure::First => log::warn!("reading the battery: {}", chain(&error)),
            PollFailure::Lost => model.set_battery(None),
            PollFailure::Repeated => {}
        },
        Ok(reading) => {
            match poll.succeeded(at, reading) {
                None => {}
                Some(false) => log::info!("power: running on battery"),
                Some(true) => log::info!("power: USB VBUS connected"),
            }
            model.set_battery(reading.battery);
        }
    }
}

fn tick_model(model: &mut Option<Model>, now: Time, at: Duration) {
    if let Some(current) = model.take() {
        let mut current = current.ticked(now);
        current.tick_mono(at);
        *model = Some(current);
    }
}

/// Nothing shows before the first report. Calls `first_shown` once, after the first frame, and
/// `on_redraw` after each redraw.
#[expect(
    clippy::too_many_arguments,
    reason = "borrows the board peripherals, channels, and static boot identity"
)]
pub fn run_observed(
    mut panel: Panel,
    devices: I2cDevices,
    ui: &Ui,
    network: Option<Network>,
    support_email: Option<&SupportEmail>,
    flags: ScreenFlags,
    first_shown: impl FnOnce(),
    mut on_redraw: impl FnMut(Redraw),
) -> Result<Infallible, display::Error> {
    #[cfg(not(feature = "remote"))]
    let mut finger = devices.controller.map(Finger::new);
    #[cfg(feature = "remote")]
    let mut hands = Hands::new(devices.controller, ui.desk.as_ref());
    // Declared after `finger`/`hands` so an early panel error stops the camera before touch drops.
    let mut camera = Box::new(CameraState::new(devices.bus));
    let mut pmic = devices.pmic.map(|pmic| (pmic, PowerPoll::default()));
    let published = Published(flags);
    let mut first_shown = Some(first_shown);
    let mut frames = Frames::default();
    let mut model: Option<Model> = None;
    let mut shown: Option<Model> = None;
    let started = Instant::now();
    let mut power = ScreenPower::new(Duration::ZERO);
    loop {
        std::thread::sleep(if power.is_asleep() { SLEEP_POLL } else { POLL });
        let now = now();
        let at = started.elapsed();
        model = take_report(ui, network, support_email, model.take(), now, at);
        if model.is_none() {
            #[cfg(feature = "remote")]
            hands.unshown();
            continue;
        }
        apply_answers(ui, &mut model, now);
        #[cfg(not(feature = "remote"))]
        let input = finger
            .as_mut()
            .map_or(PowerTransition::Unchanged, |finger| {
                step_finger(ui, finger, &mut model, &mut power, now, at)
            });
        #[cfg(feature = "remote")]
        let input = step_hands(ui, &mut hands, &mut model, &mut power, now, at);
        tick_model(&mut model, now, at);
        sync_camera(ui, &mut camera, &mut model, now, at);
        poll_pmic(&mut pmic, &mut model, power.is_asleep(), at);
        let Some(current) = &model else {
            continue;
        };
        #[cfg(not(feature = "remote"))]
        let can_sleep = finger.as_ref().is_some_and(|finger| finger.healthy);
        #[cfg(feature = "remote")]
        let can_sleep = hands.can_sleep();
        let transition = input.then(power.observe(current, can_sleep, at));
        apply_power(
            transition,
            &mut panel,
            &mut frames,
            &mut shown,
            &mut model,
            |arm| {
                #[cfg(not(feature = "remote"))]
                if let Some(finger) = &mut finger {
                    finger.set_sleep_irq(arm);
                }
                #[cfg(feature = "remote")]
                hands.set_sleep_irq(arm);
            },
            &published,
        )?;
        let vbus_good = pmic.as_ref().and_then(|(_, poll)| poll.vbus_good());
        published.battery_asleep(battery_asleep(vbus_good, power.is_asleep()));
        published.awake(!power.is_asleep());
        published.holds_sweeps(model.as_ref().is_some_and(Model::holds_sweeps));
        let Some(current) = &model else {
            continue;
        };
        if power.is_asleep() {
            #[cfg(feature = "remote")]
            pass_asleep(&mut hands, current, &mut frames);
            continue;
        }
        let preview_due = camera.preview_due();
        let render_start = Instant::now();
        if let Rendered::Redrawn(update) =
            render(&mut frames, shown.as_ref(), current, preview_due, |frame| {
                camera.blit_preview(frame)
            })
        {
            let rendered = render_start.elapsed();
            let sent = if let Some(update) = update {
                let region = update.region();
                let send_start = Instant::now();
                // Returning drops the panel, leaving the backlight's gate to its pull-down (spec
                // 01, External evidence).
                panel.show(update)?;
                let duration = send_start.elapsed();
                if let Some(first_shown) = first_shown.take() {
                    first_shown();
                }
                Some(Sent { duration, region })
            } else {
                None
            };
            on_redraw(Redraw { rendered, sent });
            shown = Some(current.clone());
        }
        #[cfg(feature = "remote")]
        if let Some(shown) = &shown {
            hands.passed(shown, frames.sent());
        }
    }
}
