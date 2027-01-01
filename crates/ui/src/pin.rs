//! Spec 07: the screen side of the owner PIN, its prompts and screens, and the lock that ends
//! an unlock.

use core::time::Duration;

use embedded_graphics::Drawable;
use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::{Point, Primitive};
use embedded_graphics::primitives::{Circle, PrimitiveStyle};
use tender_fw_pin::PIN_LEN;
pub use tender_fw_pin::{Pin, PinEntry, PinEpoch, PinStatus};
use tender_fw_wifi::Scan;

use crate::activity::ActivityScreen;
use crate::amount_entry;
use crate::boundary::{Answer, Elsewhere, Filled, NoScan, Request, Ticket, Unsent};
use crate::bump::{BumpOrigin, BumpScreen};
use crate::button::{Bar, Button, Shown};
use crate::causes::chain;
use crate::frame::{Frame, WIDTH};
use crate::keyboard::Key;
use crate::layout::{BODY, Body, LINE, LINE_HEIGHT, SUBTITLE, centred, text, title};
use crate::mode::{BalanceDisplay, DeviceMode, Preference, QrOrientation};
use crate::model::{ANSWER_WITHIN, Kept, Screen, Time, waiting, within};
use crate::pay::{PayScreen, guard_elapsed};
use crate::reveal;
use crate::settings::{self, Choosing, Pick, Updating};
use crate::setup::{Setup, live_if};
use crate::spinner::Spinner;
use crate::status::SPINNER;
use crate::style::{ACCENT, BAD, BODY_FONT, MUTED, TEXT, WAIT};
use crate::sweep::SweepScreen;
use crate::target::Target;
use crate::text::{columns, wrap};

/// How long without activity locks the screen again (spec 07, Unlocking and locking).
pub const IDLE_LOCK_TIMEOUT: Duration = Duration::from_secs(60);
/// In place of both this and the screen's sleep timeout while a running board shows the seed's
/// words, which take longer to copy (spec 01, Screen sleep).
pub const SEED_BACKUP_TIMEOUT: Duration = Duration::from_secs(300);
/// How long boot setup waits for its scan and credentials: past the 20 s a scan can take (spec
/// 02, Boundaries & constraints).
pub const SETUP_UNLOCK_WITHIN: Duration = Duration::from_secs(30);

/// Why the board did not do what was asked of the PIN.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum NoPin {
    #[error("PIN storage unreadable")]
    Damaged,
    #[error("the board does not take it now")]
    Elsewhere(#[source] Elsewhere),
    /// The firmware's reading of the RNG's entropy source, as its text.
    #[error("refusing to draw a salt: {reason}")]
    Entropy { reason: String },
    #[error("locked: enter the PIN again")]
    Locked,
    #[error("a PIN is required on this device")]
    Mandatory,
    #[error("asking the board about the PIN")]
    Unsent(#[source] Unsent),
    /// The firmware's reason, as its text.
    #[error("storing the PIN: {reason}")]
    Write { reason: String },
}

/// How a check of a PIN came out.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PinOutcome {
    /// Nothing was compared: a lockout still runs.
    Locked {
        retry_after: Duration,
    },
    Refused(NoPin),
    Verified,
    /// The next attempt waits `retry_after`, which may be zero.
    Wrong {
        retry_after: Duration,
    },
}

/// What boot setup opens on once unlocked.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Unlocked {
    pub filled: Option<Filled>,
    pub scan: Result<Scan, NoScan>,
}

/// The idle time that locks the screen, apart from the screen's own sleep.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct PinIdleTimer {
    paused: bool,
    since: Duration,
}

impl PinIdleTimer {
    /// Whether it ran out at `at`. It stands still while a request is `in_flight`, and starts
    /// over once none is.
    fn expired(&mut self, in_flight: bool, timeout: Duration, at: Duration) -> bool {
        if self.paused && !in_flight {
            self.since = at;
        }
        self.paused = in_flight;
        !in_flight && at.saturating_sub(self.since) >= timeout
    }
}

/// What the UI holds of the PIN, whatever phase it is in. Its times are monotonic, since any
/// fixed start.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct PinSession {
    pub(crate) epoch: PinEpoch,
    idle: PinIdleTimer,
    /// The end of the lockout under way, converted from the gate's wait once, on receipt.
    locked_until: Option<Duration>,
    /// Whether the board enforces a mandatory, non-removable Owner PIN (fused profile).
    pub(crate) mandatory: bool,
    /// The monotonic time last heard.
    at: Duration,
    pub(crate) status: PinStatus,
    pub(crate) unlocked: bool,
}

impl PinSession {
    /// The session of a board with no PIN set.
    pub(crate) fn unset() -> Self {
        Self {
            status: PinStatus::Unset,
            ..Self::default()
        }
    }

    /// Whether a lock means anything: only a board known to have no PIN lets everything through.
    pub(crate) fn guards(&self) -> bool {
        self.status != PinStatus::Unset
    }

    /// Whether a gated action needs the PIN screen first.
    pub(crate) fn gated(&self) -> bool {
        match self.status {
            PinStatus::Damaged => true,
            PinStatus::Set { .. } | PinStatus::Unknown => !self.unlocked,
            PinStatus::Unset => false,
        }
    }

    /// Ends any unlock; what was asked under it is refused from now on.
    pub(crate) fn relock(&mut self) {
        if self.guards() || self.unlocked {
            self.epoch = PinEpoch(self.epoch.0.saturating_add(1));
            self.unlocked = false;
        }
    }

    pub(crate) fn active(&mut self, at: Duration) {
        self.at = at;
        self.idle.since = at;
    }

    /// Whether the idle time ran out at `at`, which starts it over.
    pub(crate) fn idled(&mut self, in_flight: bool, timeout: Duration, at: Duration) -> bool {
        self.at = at;
        let expired = self.idle.expired(in_flight, timeout, at);
        if expired {
            self.idle.since = at;
        }
        expired
    }

    /// The gate's status, heard at `at`.
    pub(crate) fn heard(&mut self, status: PinStatus, at: Duration) {
        self.at = at;
        self.status = status;
        if matches!(status, PinStatus::Damaged | PinStatus::Unset) {
            self.unlocked = false;
        }
        let locked_for = match status {
            PinStatus::Damaged | PinStatus::Unknown | PinStatus::Unset => Duration::ZERO,
            PinStatus::Set { locked_for } => locked_for,
        };
        self.wait(locked_for);
    }

    fn wait(&mut self, locked_for: Duration) {
        self.locked_until = (!locked_for.is_zero()).then(|| self.at.saturating_add(locked_for));
    }

    /// The end of the lockout still running, and the whole seconds to it, rounded up.
    fn lockout(&self) -> Option<(Duration, u64)> {
        let until = self.locked_until.filter(|&until| until > self.at)?;
        let left = until.saturating_sub(self.at);
        let secs = left.as_nanos().div_ceil(1_000_000_000);
        Some((until, u64::try_from(secs).unwrap_or(u64::MAX)))
    }
}

/// A PIN prompt: the digits typed and where it stands.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PinUnlock {
    entry: PinEntry,
    pub stage: UnlockStage,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UnlockStage {
    /// Waiting since `since` for the check that carried `ticket`.
    Checking {
        since: Time,
        spinner: Spinner,
        ticket: Ticket,
    },
    /// The stored PIN cannot be read, so nothing gated opens.
    Damaged,
    Entering {
        notice: Option<UnlockNotice>,
    },
    /// No attempt until the monotonic time `until`, `shown_secs` away as drawn.
    Locked {
        shown_secs: u64,
        until: Duration,
    },
}

/// What the last attempt came to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UnlockNotice {
    Failed(NoPin),
    TimedOut,
    Wrong,
}

impl PinUnlock {
    pub(crate) fn new(session: &PinSession) -> Self {
        let stage = UnlockStage::Entering { notice: None };
        Self {
            entry: PinEntry::new(),
            stage,
        }
        .followed(session)
    }

    fn noticed(session: &PinSession, notice: UnlockNotice) -> Self {
        let stage = UnlockStage::Entering {
            notice: Some(notice),
        };
        Self {
            entry: PinEntry::new(),
            stage,
        }
        .followed(session)
    }

    /// The prompt as the session has it: damaged, waiting out a lockout, or open again.
    pub(crate) fn followed(mut self, session: &PinSession) -> Self {
        self.stage = match (self.stage, session.status) {
            (_, PinStatus::Damaged) => UnlockStage::Damaged,
            (stage @ UnlockStage::Checking { .. }, _) => stage,
            (stage, _) => match (session.lockout(), stage) {
                (Some((until, shown_secs)), _) => {
                    self.entry.clear();
                    UnlockStage::Locked { shown_secs, until }
                }
                (None, stage @ UnlockStage::Entering { .. }) => stage,
                (None, _) => UnlockStage::Entering { notice: None },
            },
        };
        self
    }

    pub(crate) const fn checking(&self) -> bool {
        matches!(self.stage, UnlockStage::Checking { .. })
    }

    /// The prompt after a tap on `key`, the sixth digit asking with `ticket`.
    pub(crate) fn pressed(
        &mut self,
        key: Key,
        session: &PinSession,
        now: Time,
        ticket: Ticket,
    ) -> Option<Request> {
        if !matches!(self.stage, UnlockStage::Entering { .. }) {
            return None;
        }
        let pin = typed(&mut self.entry, key);
        self.stage = UnlockStage::Entering { notice: None };
        pin.map(|pin| {
            self.stage = UnlockStage::Checking {
                since: now,
                spinner: Spinner::at(now),
                ticket,
            };
            Request::VerifyPin {
                epoch: session.epoch,
                pin,
                ticket,
            }
        })
    }

    /// Takes the answer to the check under way; true once it unlocked.
    pub(crate) fn answered(
        &mut self,
        outcome: PinOutcome,
        answered: Ticket,
        now: Time,
        session: &mut PinSession,
    ) -> bool {
        let UnlockStage::Checking { since, ticket, .. } = self.stage else {
            return false;
        };
        if ticket != answered || !waiting(since, now) {
            return false;
        }
        *self = match outcome {
            PinOutcome::Locked { retry_after } => {
                session.relock();
                session.wait(retry_after);
                Self::new(session)
            }
            PinOutcome::Refused(NoPin::Damaged) => {
                session.heard(PinStatus::Damaged, session.at);
                Self::new(session)
            }
            PinOutcome::Refused(error) => Self::noticed(session, UnlockNotice::Failed(error)),
            PinOutcome::Verified => {
                session.unlocked = true;
                session.wait(Duration::ZERO);
                return true;
            }
            PinOutcome::Wrong { retry_after } => {
                session.relock();
                session.wait(retry_after);
                Self::noticed(session, UnlockNotice::Wrong)
            }
        };
        false
    }

    /// The prompt at `now`: a check on its spinner's step, or given up on, which locks.
    pub(crate) fn ticked(&mut self, now: Time, session: &mut PinSession) {
        let UnlockStage::Checking { since, ticket, .. } = self.stage else {
            return;
        };
        if waiting(since, now) {
            self.stage = UnlockStage::Checking {
                since,
                spinner: Spinner::at(now),
                ticket,
            };
        } else {
            session.relock();
            *self = Self::noticed(session, UnlockNotice::TimedOut);
        }
    }

    pub(crate) const fn spinner_mut(&mut self) -> Option<(Point, &mut Spinner)> {
        match &mut self.stage {
            UnlockStage::Checking { spinner, .. } => Some((SPINNER, spinner)),
            UnlockStage::Damaged | UnlockStage::Entering { .. } | UnlockStage::Locked { .. } => {
                None
            }
        }
    }

    pub(crate) fn at(&self, point: Point) -> Option<Target> {
        matches!(self.stage, UnlockStage::Entering { .. })
            .then(|| key_at(&self.entry, point))
            .flatten()
    }

    pub(crate) fn draw(&self, body: Body, frame: &mut Frame) {
        match &self.stage {
            UnlockStage::Checking { spinner, .. } => {
                title("Checking", WAIT, frame);
                dots(PIN_LEN, frame);
                spinner.draw(SPINNER, frame);
            }
            UnlockStage::Damaged => {
                title("PIN", TEXT, frame);
                body.paragraph("PIN storage unreadable", BAD, SUBTITLE, frame);
            }
            UnlockStage::Entering { notice } => {
                title("Enter PIN", TEXT, frame);
                let notice = notice.as_ref().map(|notice| match notice {
                    UnlockNotice::Failed(error) => chain(error),
                    UnlockNotice::TimedOut => "Timed out; try again".to_owned(),
                    UnlockNotice::Wrong => "Wrong PIN".to_owned(),
                });
                entry(
                    &self.entry,
                    notice.as_deref().map(|notice| (notice, BAD)),
                    frame,
                );
            }
            UnlockStage::Locked { shown_secs, .. } => {
                title("Enter PIN", TEXT, frame);
                let wait = match (shown_secs / 60, shown_secs % 60) {
                    (0, seconds) => format!("Try again in {seconds}s"),
                    (minutes, seconds) => format!("Try again in {minutes}:{seconds:02}"),
                };
                dots(0, frame);
                centred(&wait, BODY_FONT, BAD, NOTICE, frame);
                amount_entry::draw_keys(|_| false, frame);
            }
        }
    }
}

/// Boot setup behind the PIN (spec 07, Unlocking and locking).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SetupGate {
    Unlock(PinUnlock),
    /// Waiting since `since` for the scan and credentials asked with `ticket`.
    Unlocking {
        since: Time,
        spinner: Spinner,
        ticket: Ticket,
    },
}

impl SetupGate {
    pub(crate) fn new(session: &PinSession) -> Self {
        Self::Unlock(PinUnlock::new(session))
    }

    pub(crate) const fn waiting(&self) -> bool {
        match self {
            Self::Unlock(unlock) => unlock.checking(),
            Self::Unlocking { .. } => true,
        }
    }

    pub(crate) fn followed(self, session: &PinSession) -> Self {
        match self {
            Self::Unlock(unlock) => Self::Unlock(unlock.followed(session)),
            unlocking @ Self::Unlocking { .. } => unlocking,
        }
    }

    pub(crate) fn pressed(
        &mut self,
        key: Key,
        session: &PinSession,
        now: Time,
        ticket: Ticket,
    ) -> Option<Request> {
        match self {
            Self::Unlock(unlock) => unlock.pressed(key, session, now, ticket),
            Self::Unlocking { .. } => None,
        }
    }

    /// Takes the answer to the check; once it unlocked, asks for what setup opens on with
    /// `next`.
    pub(crate) fn verified(
        &mut self,
        outcome: PinOutcome,
        answered: Ticket,
        now: Time,
        session: &mut PinSession,
        next: Ticket,
    ) -> Option<Request> {
        let Self::Unlock(unlock) = self else {
            return None;
        };
        unlock.answered(outcome, answered, now, session).then(|| {
            *self = Self::Unlocking {
                since: now,
                spinner: Spinner::at(now),
                ticket: next,
            };
            Request::UnlockSetup {
                epoch: session.epoch,
                ticket: next,
            }
        })
    }

    /// What setup opens on, if `answer` is the one waited for at `now`; a refusal reopens the
    /// prompt.
    pub(crate) fn unlocked(
        &mut self,
        outcome: Result<Box<Unlocked>, NoPin>,
        answered: Ticket,
        now: Time,
        session: &mut PinSession,
    ) -> Option<Box<Unlocked>> {
        let Self::Unlocking { since, ticket, .. } = *self else {
            return None;
        };
        if ticket != answered || !within(SETUP_UNLOCK_WITHIN, since, now) {
            return None;
        }
        match outcome {
            Err(error) => {
                session.relock();
                *self = Self::Unlock(PinUnlock::noticed(session, UnlockNotice::Failed(error)));
                None
            }
            Ok(unlocked) => Some(unlocked),
        }
    }

    pub(crate) fn ticked(&mut self, now: Time, session: &mut PinSession) {
        match self {
            Self::Unlock(unlock) => unlock.ticked(now, session),
            Self::Unlocking { since, spinner, .. } => {
                if within(SETUP_UNLOCK_WITHIN, *since, now) {
                    *spinner = Spinner::at(now);
                } else {
                    session.relock();
                    *self = Self::Unlock(PinUnlock::noticed(session, UnlockNotice::TimedOut));
                }
            }
        }
    }

    pub(crate) const fn spinner_mut(&mut self) -> Option<(Point, &mut Spinner)> {
        match self {
            Self::Unlock(unlock) => unlock.spinner_mut(),
            Self::Unlocking { spinner, .. } => Some((SPINNER, spinner)),
        }
    }

    pub(crate) fn at(&self, point: Point) -> Option<Target> {
        match self {
            Self::Unlock(unlock) => unlock.at(point),
            Self::Unlocking { .. } => None,
        }
    }

    pub(crate) fn draw(&self, body: Body, frame: &mut Frame) {
        match self {
            Self::Unlock(unlock) => unlock.draw(body, frame),
            Self::Unlocking { spinner, .. } => {
                title("Unlocking", WAIT, frame);
                text("scanning", BODY_FONT, MUTED, SUBTITLE, frame);
                spinner.draw(SPINNER, frame);
            }
        }
    }
}

/// What the PIN was asked for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GatedAction {
    AutoSweep,
    BalanceDisplay(BalanceDisplay),
    Currency,
    ManagePin,
    Mode,
    QrOrientation(QrOrientation),
    SeedBackup,
    Send,
    Update,
    Wifi,
}

impl GatedAction {
    /// The screen the unlock was asked for.
    fn opened(self, kept: Kept, now: Time, next_ticket: Ticket) -> (Screen, Option<Request>) {
        match self {
            Self::AutoSweep => {
                let (sweep, request) = SweepScreen::loading(now, next_ticket);
                (
                    Screen::Sweep {
                        kept,
                        sweep: Box::new(sweep),
                    },
                    Some(request),
                )
            }
            Self::BalanceDisplay(balance) => store_balance(balance, kept, now),
            Self::Currency => (choosing(Pick::Currency, kept), None),
            Self::ManagePin => (screen(PinScreen::Manage, kept), None),
            Self::Mode => (choosing(Pick::Mode, kept), None),
            Self::QrOrientation(orientation) => store_qr_orientation(orientation, kept, now),
            Self::SeedBackup => reveal::asked(kept, now),
            Self::Send => {
                let pay = PayScreen::Camera { started: now };
                (Screen::Pay { pay, kept }, None)
            }
            Self::Update => (
                Screen::Update {
                    update: Updating::asked(now),
                    kept,
                },
                Some(Request::Update {
                    epoch: PinEpoch::default(),
                }),
            ),
            Self::Wifi => (
                Screen::Setup {
                    setup: Setup::by_hand(now),
                    kept,
                },
                Some(Request::Scan {
                    epoch: PinEpoch::default(),
                }),
            ),
        }
    }

    /// The screen it was asked from.
    fn left(self, mode: DeviceMode, kept: Kept) -> Screen {
        match self {
            Self::AutoSweep
            | Self::BalanceDisplay(_)
            | Self::Currency
            | Self::Mode
            | Self::QrOrientation(_)
            | Self::SeedBackup => Screen::More(kept),
            Self::ManagePin | Self::Update | Self::Wifi => Screen::Settings(kept),
            Self::Send => match mode {
                DeviceMode::Merchant => Screen::Settings(kept),
                DeviceMode::Personal => Screen::Status(kept),
            },
        }
    }
}

/// The screen that chooses `pick`, unpicked.
pub(crate) const fn choosing(pick: Pick, kept: Kept) -> Screen {
    Screen::Choosing {
        choosing: Choosing::Picking(pick),
        kept,
    }
}

/// The wait for `orientation` to be stored, and the request to store it.
pub(crate) fn store_qr_orientation(
    orientation: QrOrientation,
    kept: Kept,
    now: Time,
) -> (Screen, Option<Request>) {
    let choosing = Choosing::Saving {
        preference: Preference::QrOrientation(orientation),
        since: now,
        spinner: Spinner::at(now),
    };
    let request = Request::SetQrOrientation {
        orientation,
        epoch: PinEpoch::default(),
    };
    (Screen::Choosing { choosing, kept }, Some(request))
}

/// The wait for `balance` to be stored, and the request to store it.
pub(crate) fn store_balance(
    balance: BalanceDisplay,
    kept: Kept,
    now: Time,
) -> (Screen, Option<Request>) {
    let screen = Screen::Choosing {
        choosing: Choosing::store(Preference::Balance(balance), now),
        kept,
    };
    let request = Request::SetBalanceDisplay {
        balance,
        epoch: PinEpoch::default(),
    };
    (screen, Some(request))
}

/// The running node's PIN screens.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PinScreen {
    Done {
        kind: PinDone,
    },
    Manage,
    /// Remove is muted until the confirm guard passes.
    RemoveConfirm {
        entered_at: Time,
        ready: bool,
    },
    Removing {
        since: Time,
        spinner: Spinner,
        ticket: Ticket,
    },
    /// A new PIN, typed twice.
    Set(PinSetting),
    /// The first PIN, asked for before the seed's words, which are shown once it is stored.
    SetForBackup(PinSetting),
    /// The first PIN, asked for before enabling auto-sweep.
    SetForSweep(PinSetting),
    Unlock {
        action: GatedAction,
        unlock: PinUnlock,
    },
    UnlockBump {
        origin: Box<BumpOrigin>,
        unlock: PinUnlock,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SetStep {
    Confirm {
        first: Pin,
    },
    EnterNew,
    Saving {
        since: Time,
        spinner: Spinner,
        ticket: Ticket,
    },
}

/// A new PIN as it is typed, typed again and stored.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PinSetting {
    entry: PinEntry,
    /// The two typed last differed.
    mismatched: bool,
    pub step: SetStep,
}

impl PinSetting {
    pub(crate) fn new() -> Self {
        Self::restarted(false)
    }

    fn restarted(mismatched: bool) -> Self {
        Self {
            entry: PinEntry::new(),
            mismatched,
            step: SetStep::EnterNew,
        }
    }

    pub(crate) const fn saving(&self) -> bool {
        matches!(self.step, SetStep::Saving { .. })
    }

    #[cfg(test)]
    pub(crate) fn saving_for_test(since: Time, ticket: Ticket) -> Self {
        Self {
            step: SetStep::Saving {
                since,
                spinner: Spinner::at(since),
                ticket,
            },
            ..Self::new()
        }
    }

    /// Whether it waits at `now` for the answer carrying `answered`.
    pub(crate) fn awaits(&self, answered: Ticket, now: Time) -> bool {
        matches!(
            self.step,
            SetStep::Saving { since, ticket, .. } if ticket == answered && waiting(since, now)
        )
    }

    /// The setting after a tap on `key`, the confirming sixth digit asking with `ticket`.
    pub(crate) fn pressed(
        mut self,
        key: Key,
        now: Time,
        epoch: PinEpoch,
        ticket: Ticket,
    ) -> (Self, Option<Request>) {
        if self.saving() {
            return (self, None);
        }
        match (typed(&mut self.entry, key), self.step) {
            (Some(second), SetStep::Confirm { first }) if first == second => {
                let request = Request::SetPin {
                    epoch,
                    pin: second,
                    ticket,
                };
                let setting = Self {
                    entry: self.entry,
                    mismatched: false,
                    step: SetStep::Saving {
                        since: now,
                        spinner: Spinner::at(now),
                        ticket,
                    },
                };
                (setting, Some(request))
            }
            (Some(_), SetStep::Confirm { .. }) => (Self::restarted(true), None),
            (Some(first), SetStep::EnterNew) => {
                let setting = Self {
                    entry: self.entry,
                    mismatched: false,
                    step: SetStep::Confirm { first },
                };
                (setting, None)
            }
            (None, step) | (Some(_), step @ SetStep::Saving { .. }) => {
                let setting = Self {
                    mismatched: self.mismatched && self.entry.is_empty(),
                    entry: self.entry,
                    step,
                };
                (setting, None)
            }
        }
    }

    /// The spinner moved on to `now`; false once the wait is given up on.
    pub(crate) fn ticked(&mut self, now: Time) -> bool {
        match &mut self.step {
            SetStep::Confirm { .. } | SetStep::EnterNew => true,
            SetStep::Saving { since, spinner, .. } => {
                let live = waiting(*since, now);
                if live {
                    *spinner = Spinner::at(now);
                }
                live
            }
        }
    }

    pub(crate) const fn spinner_mut(&mut self) -> Option<(Point, &mut Spinner)> {
        match &mut self.step {
            SetStep::Confirm { .. } | SetStep::EnterNew => None,
            SetStep::Saving { spinner, .. } => Some((SPINNER, spinner)),
        }
    }

    pub(crate) fn at(&self, point: Point) -> Option<Target> {
        (!self.saving())
            .then(|| key_at(&self.entry, point))
            .flatten()
    }

    pub(crate) fn draw(&self, frame: &mut Frame) {
        self.draw_noted(None, frame);
    }

    fn draw_for_backup(&self, frame: &mut Frame) {
        let why = "Set an Owner PIN to view your recovery phrase";
        self.draw_noted(Some(why), frame);
    }

    fn draw_for_sweep(&self, frame: &mut Frame) {
        let why = "Set an Owner PIN to enable auto-sweep";
        self.draw_noted(Some(why), frame);
    }

    /// `why` shows until the two typed differ, which takes its place.
    fn draw_noted(&self, why: Option<&str>, frame: &mut Frame) {
        match &self.step {
            SetStep::Confirm { .. } => self.draw_entry("Repeat PIN", why, frame),
            SetStep::EnterNew => self.draw_entry("New PIN", why, frame),
            SetStep::Saving { spinner, .. } => {
                title("Storing", WAIT, frame);
                spinner.draw(SPINNER, frame);
            }
        }
    }

    fn draw_entry(&self, heading: &str, why: Option<&str>, frame: &mut Frame) {
        title(heading, TEXT, frame);
        let mismatched = self.mismatched.then_some(("PINs did not match", BAD));
        let notice = mismatched.or_else(|| why.map(|why| (why, MUTED)));
        entry(&self.entry, notice, frame);
    }
}

/// How a change of the PIN ended.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PinDone {
    Failed(NoPin),
    /// No answer within [`ANSWER_WITHIN`].
    OutcomeUnknown,
    Removed,
    Set,
}

pub(crate) fn screen(pin: PinScreen, kept: Kept) -> Screen {
    Screen::Pin {
        pin: Box::new(pin),
        kept,
    }
}

#[inline(never)]
pub(crate) fn prompt(action: GatedAction, kept: Kept, session: &PinSession) -> Screen {
    let unlock = PinUnlock::new(session);
    screen(PinScreen::Unlock { action, unlock }, kept)
}

#[inline(never)]
pub(crate) fn prompt_bump(origin: Box<BumpOrigin>, kept: Kept, session: &PinSession) -> Screen {
    let unlock = PinUnlock::new(session);
    screen(PinScreen::UnlockBump { origin, unlock }, kept)
}

/// Menu, then PIN: a new PIN where there is none, else a fresh prompt.
#[inline(never)]
pub(crate) fn manage(kept: Kept, session: &mut PinSession) -> Screen {
    if session.guards() {
        session.relock();
        prompt(GatedAction::ManagePin, kept, session)
    } else {
        screen(PinScreen::Set(PinSetting::new()), kept)
    }
}

/// Menu, then More, then Back up seed: the PIN asked again, or set first where there is none.
#[inline(never)]
pub(crate) fn back_up(kept: Kept, session: &mut PinSession) -> Screen {
    if session.guards() {
        session.relock();
        prompt(GatedAction::SeedBackup, kept, session)
    } else {
        screen(PinScreen::SetForBackup(PinSetting::new()), kept)
    }
}

/// Opens `SetForSweep` to create a PIN before auto-sweep can be enabled or resumed.
#[inline(never)]
pub(crate) fn set_for_sweep(kept: Kept) -> Screen {
    screen(PinScreen::SetForSweep(PinSetting::new()), kept)
}

/// The running screen after a tap on a PIN screen.
// Out of line so it stays off the UI loop's frame (`just frames`).
#[inline(never)]
pub(crate) fn tapped(
    mut pin: Box<PinScreen>,
    kept: Kept,
    mode: DeviceMode,
    target: Target,
    now: Time,
    ticket: Ticket,
    session: &mut PinSession,
) -> (Screen, Option<Request>) {
    let mut request = None;
    let next = match (target, core::mem::replace(&mut *pin, PinScreen::Manage)) {
        (Target::Button(Button::Back), PinScreen::Done { .. } | PinScreen::Manage) => {
            return (Screen::Settings(kept), None);
        }
        (Target::Button(Button::Back), PinScreen::Set(setting)) if !setting.saving() => {
            session.relock();
            return (Screen::Settings(kept), None);
        }
        (
            Target::Button(Button::Back),
            PinScreen::SetForBackup(setting) | PinScreen::SetForSweep(setting),
        ) if !setting.saving() => {
            session.relock();
            return (Screen::More(kept), None);
        }
        (Target::Button(Button::Back), PinScreen::Unlock { action, .. }) => {
            session.relock();
            return (action.left(mode, kept), None);
        }
        (Target::Button(Button::Back), PinScreen::UnlockBump { origin, .. }) => {
            session.relock();
            return (
                Screen::Activity {
                    activity: Box::new(ActivityScreen::Detail {
                        list: origin.list,
                        row: origin.row,
                    }),
                    kept,
                },
                None,
            );
        }
        (Target::Button(Button::Cancel), PinScreen::RemoveConfirm { .. }) => PinScreen::Manage,
        (Target::Button(Button::ChangePin), PinScreen::Manage) => PinScreen::Set(PinSetting::new()),
        (Target::Button(Button::Remove), PinScreen::RemoveConfirm { entered_at, ready }) => {
            if ready && guard_elapsed(entered_at, now) {
                request = Some(Request::RemovePin {
                    epoch: session.epoch,
                    ticket,
                });
                PinScreen::Removing {
                    since: now,
                    spinner: Spinner::at(now),
                    ticket,
                }
            } else {
                PinScreen::RemoveConfirm { entered_at, ready }
            }
        }
        (Target::Button(Button::RemovePin), PinScreen::Manage) if !session.mandatory => {
            PinScreen::RemoveConfirm {
                entered_at: now,
                ready: false,
            }
        }
        (Target::Key(key), PinScreen::Set(setting)) => {
            let (setting, asked) = setting.pressed(key, now, session.epoch, ticket);
            request = asked;
            PinScreen::Set(setting)
        }
        (Target::Key(key), PinScreen::SetForBackup(setting)) => {
            let (setting, asked) = setting.pressed(key, now, session.epoch, ticket);
            request = asked;
            PinScreen::SetForBackup(setting)
        }
        (Target::Key(key), PinScreen::SetForSweep(setting)) => {
            let (setting, asked) = setting.pressed(key, now, session.epoch, ticket);
            request = asked;
            PinScreen::SetForSweep(setting)
        }
        (Target::Key(key), PinScreen::Unlock { action, mut unlock }) => {
            request = unlock.pressed(key, session, now, ticket);
            PinScreen::Unlock { action, unlock }
        }
        (Target::Key(key), PinScreen::UnlockBump { origin, mut unlock }) => {
            request = unlock.pressed(key, session, now, ticket);
            PinScreen::UnlockBump { origin, unlock }
        }
        (_, unchanged) => unchanged,
    };
    *pin = next;
    (Screen::Pin { pin, kept }, request)
}

/// The running screen once a PIN screen is answered at `now`.
#[inline(never)]
pub(crate) fn answered(
    mut pin: Box<PinScreen>,
    kept: Kept,
    answer: Answer,
    now: Time,
    next_ticket: Ticket,
    session: &mut PinSession,
) -> (Screen, Option<Request>) {
    let done = |kind| PinScreen::Done { kind };
    let next = match (answer, core::mem::replace(&mut *pin, PinScreen::Manage)) {
        (
            Answer::PinRemoved {
                outcome,
                ticket: answered,
            },
            PinScreen::Removing { since, ticket, .. },
        ) if ticket == answered && waiting(since, now) => {
            if let Err(error) = outcome {
                done(PinDone::Failed(error))
            } else {
                session.heard(PinStatus::Unset, session.at);
                done(PinDone::Removed)
            }
        }
        (
            Answer::PinSet {
                outcome,
                ticket: answered,
            },
            PinScreen::Set(setting),
        ) if setting.awaits(answered, now) => {
            if let Err(error) = outcome {
                done(PinDone::Failed(error))
            } else {
                let locked_for = Duration::ZERO;
                session.heard(PinStatus::Set { locked_for }, session.at);
                session.unlocked = true;
                done(PinDone::Set)
            }
        }
        (
            Answer::PinSet {
                outcome,
                ticket: answered,
            },
            PinScreen::SetForBackup(setting),
        ) if setting.awaits(answered, now) => {
            if let Err(error) = outcome {
                done(PinDone::Failed(error))
            } else {
                let locked_for = Duration::ZERO;
                session.heard(PinStatus::Set { locked_for }, session.at);
                session.unlocked = true;
                return reveal::asked(kept, now);
            }
        }
        (
            Answer::PinSet {
                outcome,
                ticket: answered,
            },
            PinScreen::SetForSweep(setting),
        ) if setting.awaits(answered, now) => {
            if let Err(error) = outcome {
                done(PinDone::Failed(error))
            } else {
                let locked_for = Duration::ZERO;
                session.heard(PinStatus::Set { locked_for }, session.at);
                session.unlocked = true;
                let (sweep, request) = SweepScreen::loading(now, next_ticket);
                return (
                    Screen::Sweep {
                        kept,
                        sweep: Box::new(sweep),
                    },
                    Some(request),
                );
            }
        }
        (Answer::PinVerified { outcome, ticket }, PinScreen::Unlock { action, mut unlock }) => {
            if unlock.answered(outcome, ticket, now, session) {
                return action.opened(kept, now, next_ticket);
            }
            PinScreen::Unlock { action, unlock }
        }
        (Answer::PinVerified { outcome, ticket }, PinScreen::UnlockBump { origin, mut unlock }) => {
            if unlock.answered(outcome, ticket, now, session) {
                let (bump, request) = BumpScreen::reading(origin, now, next_ticket);
                return (Screen::Bump { bump, kept }, Some(request));
            }
            PinScreen::UnlockBump { origin, unlock }
        }
        (_, unchanged) => unchanged,
    };
    *pin = next;
    (Screen::Pin { pin, kept }, None)
}

impl PinScreen {
    pub(crate) const fn waiting(&self) -> bool {
        match self {
            Self::Done { .. } | Self::Manage | Self::RemoveConfirm { .. } => false,
            Self::Removing { .. } => true,
            Self::Set(setting) | Self::SetForBackup(setting) | Self::SetForSweep(setting) => {
                setting.saving()
            }
            Self::Unlock { unlock, .. } | Self::UnlockBump { unlock, .. } => unlock.checking(),
        }
    }

    pub(crate) fn followed(&mut self, session: &PinSession) {
        if let Self::Unlock { unlock, .. } | Self::UnlockBump { unlock, .. } = self {
            *unlock = unlock.clone().followed(session);
        }
    }

    pub(crate) fn ticked(&mut self, now: Time, session: &mut PinSession) {
        match self {
            Self::Done { .. } | Self::Manage => {}
            Self::RemoveConfirm { entered_at, ready } => *ready |= guard_elapsed(*entered_at, now),
            Self::Removing { since, spinner, .. } => {
                if waiting(*since, now) {
                    *spinner = Spinner::at(now);
                } else {
                    *self = Self::Done {
                        kind: PinDone::OutcomeUnknown,
                    };
                }
            }
            Self::Set(setting) | Self::SetForBackup(setting) | Self::SetForSweep(setting) => {
                if !setting.ticked(now) {
                    *self = Self::Done {
                        kind: PinDone::OutcomeUnknown,
                    };
                }
            }
            Self::Unlock { unlock, .. } | Self::UnlockBump { unlock, .. } => {
                unlock.ticked(now, session);
            }
        }
    }

    pub(crate) const fn spinner_mut(&mut self) -> Option<(Point, &mut Spinner)> {
        match self {
            Self::Done { .. } | Self::Manage | Self::RemoveConfirm { .. } => None,
            Self::Removing { spinner, .. } => Some((SPINNER, spinner)),
            Self::Set(setting) | Self::SetForBackup(setting) | Self::SetForSweep(setting) => {
                setting.spinner_mut()
            }
            Self::Unlock { unlock, .. } | Self::UnlockBump { unlock, .. } => unlock.spinner_mut(),
        }
    }

    pub(crate) fn bar(&self) -> Bar {
        match self {
            Self::Done { .. } | Self::Manage | Self::Unlock { .. } | Self::UnlockBump { .. } => {
                Bar::one(Button::Back)
            }
            Self::RemoveConfirm { ready, .. } => {
                Bar::Two(Shown::Live(Button::Cancel), live_if(*ready, Button::Remove))
            }
            Self::Removing { .. } => Bar::Empty,
            Self::Set(setting) | Self::SetForBackup(setting) | Self::SetForSweep(setting) => {
                if setting.saving() {
                    Bar::Empty
                } else {
                    Bar::one(Button::Back)
                }
            }
        }
    }

    pub(crate) fn at(&self, point: Point, pin_mandatory: bool) -> Option<Target> {
        match self {
            Self::Manage if pin_mandatory => MANAGE[0]
                .1
                .contains(point)
                .then_some(Target::Button(MANAGE[0].0)),
            Self::Manage => MANAGE
                .into_iter()
                .find(|(_, area)| area.contains(point))
                .map(|(button, _)| Target::Button(button)),
            Self::Set(setting) | Self::SetForBackup(setting) | Self::SetForSweep(setting) => {
                setting.at(point)
            }
            Self::Unlock { unlock, .. } | Self::UnlockBump { unlock, .. } => unlock.at(point),
            Self::Done { .. } | Self::RemoveConfirm { .. } | Self::Removing { .. } => None,
        }
    }

    pub(crate) fn draw(&self, body: Body, pin_mandatory: bool, frame: &mut Frame) {
        match self {
            Self::Done { kind } => draw_done(kind, body, frame),
            Self::Manage => {
                title("PIN", TEXT, frame);
                let subtitle = if pin_mandatory {
                    "PIN is on. This device requires it."
                } else {
                    "PIN is on"
                };
                text(subtitle, BODY_FONT, MUTED, SUBTITLE, frame);
                if pin_mandatory {
                    let (button, area) = MANAGE[0];
                    button.draw(area, ACCENT, frame);
                } else {
                    for (button, area) in MANAGE {
                        button.draw(area, ACCENT, frame);
                    }
                }
            }
            Self::RemoveConfirm { .. } => {
                title("Remove PIN?", WAIT, frame);
                body.paragraph(
                    "Anyone at the screen could then send and change Wi-Fi.",
                    TEXT,
                    SUBTITLE,
                    frame,
                );
            }
            Self::Removing { spinner, .. } => {
                title("Storing", WAIT, frame);
                spinner.draw(SPINNER, frame);
            }
            Self::Set(setting) => setting.draw(frame),
            Self::SetForBackup(setting) => setting.draw_for_backup(frame),
            Self::SetForSweep(setting) => setting.draw_for_sweep(frame),
            Self::Unlock { unlock, .. } | Self::UnlockBump { unlock, .. } => {
                unlock.draw(body, frame);
            }
        }
    }
}

fn draw_done(kind: &PinDone, body: Body, frame: &mut Frame) {
    match kind {
        PinDone::Failed(error) => body.failure("Not done", &chain(error), frame),
        PinDone::OutcomeUnknown => body.failure(
            "No answer",
            &format!(
                "no answer from the board in {} s; the PIN may or may not have changed",
                ANSWER_WITHIN.as_secs()
            ),
            frame,
        ),
        PinDone::Removed => title("PIN removed", TEXT, frame),
        PinDone::Set => title("PIN set", TEXT, frame),
    }
}

/// The manage screen's buttons, below the line under its title.
const MANAGE: [(Button, embedded_graphics::primitives::Rectangle); 2] = [
    (Button::ChangePin, settings::row(1)),
    (Button::RemovePin, settings::row(2)),
];

/// The PIN the digit on `key` completes, if it does.
fn typed(entry: &mut PinEntry, key: Key) -> Option<Pin> {
    match key {
        Key::Backspace => {
            entry.pop();
            None
        }
        Key::Char(digit) => u8::try_from(digit)
            .ok()
            .and_then(|digit| entry.push(digit).ok().flatten()),
        Key::Layer | Key::Shift | Key::Show | Key::Space => None,
    }
}

/// Every digit is live, and delete while there is a digit to take.
fn live(entry: &PinEntry, key: Key) -> bool {
    key != Key::Backspace || !entry.is_empty()
}

fn key_at(entry: &PinEntry, point: Point) -> Option<Target> {
    amount_entry::keys()
        .find(|(_, area)| area.contains(point))
        .map(|(key, _)| key)
        .filter(|&key| live(entry, key))
        .map(Target::Key)
}

const DOT: u32 = 14;
const DOT_STEP: i32 = 28;
const DOTS_TOP: i32 = BODY + 48;
const NOTICE: i32 = DOTS_TOP + 32;
/// As many as end above the keypad.
const NOTICE_ROWS: usize = 2;

/// A mark per digit of the PIN, `filled` of them filled; never a digit.
fn dots(filled: usize, frame: &mut Frame) {
    let left = (WIDTH.cast_signed() - (DOT_STEP * 5 + DOT.cast_signed())) / 2;
    for (at, x) in (0..PIN_LEN).zip((0..).map(|column| left + column * DOT_STEP)) {
        let style = if at < filled {
            PrimitiveStyle::with_fill(ACCENT)
        } else {
            PrimitiveStyle::with_stroke(MUTED, 2)
        };
        let Ok(()) = Circle::new(Point::new(x, DOTS_TOP), DOT)
            .into_styled(style)
            .draw(frame);
    }
}

/// The marks, the line under them and the keypad.
fn entry(typed: &PinEntry, notice: Option<(&str, Rgb565)>, frame: &mut Frame) {
    dots(typed.len(), frame);
    if let Some((notice, color)) = notice {
        for (line, row) in wrap(notice, columns(BODY_FONT, LINE), NOTICE_ROWS)
            .iter()
            .zip(0..)
        {
            text(line, BODY_FONT, color, NOTICE + row * LINE_HEIGHT, frame);
        }
    }
    amount_entry::draw_keys(|key| live(typed, key), frame);
}

#[cfg(test)]
mod tests {
    use core::time::Duration;

    use super::*;
    use crate::boundary::{Halt, Report};
    use crate::button::Bar;
    use crate::mode::{Currency, DeviceMode, Preference, Preferences};
    use crate::model::{Model, Phase};
    use crate::pay::{CONFIRM_GUARD, ScanText};
    use crate::sample::{NOW, address, samples};

    const SECOND: Duration = Duration::from_secs(1);

    fn sample(name: &str) -> Model {
        samples()
            .into_iter()
            .find(|sample| sample.name == name)
            .map(|sample| sample.model)
            .unwrap()
    }

    fn set(name: &str, locked_for: Duration) -> Model {
        let mut model = sample(name);
        model.pin_status(PinStatus::Set { locked_for }, Duration::ZERO);
        model
    }

    fn tap(model: Model, button: Button) -> Model {
        model.tapped(button, NOW).0
    }

    /// Six digits typed into the prompt, and the request the sixth makes.
    fn enter(model: Model) -> (Model, Option<Request>) {
        "123456".chars().fold((model, None), |(model, _), digit| {
            model.tapped(Target::Key(Key::Char(digit)), NOW)
        })
    }

    fn verified(model: Model, request: Option<&Request>) -> (Model, Option<Request>) {
        let Some(&Request::VerifyPin { ticket, .. }) = request else {
            panic!("{request:?}");
        };
        let outcome = PinOutcome::Verified;
        model.answered(Answer::PinVerified { outcome, ticket }, NOW)
    }

    fn screen_of(model: &Model) -> &Screen {
        match &model.phase {
            Phase::Running { screen, .. } => screen,
            phase => panic!("{phase:?}"),
        }
    }

    fn prompted(model: &Model) -> Option<&UnlockStage> {
        match screen_of(model) {
            Screen::Pin { pin, .. } => match &**pin {
                PinScreen::Unlock { unlock, .. } => Some(&unlock.stage),
                _ => None,
            },
            _ => None,
        }
    }

    fn shows_status(model: &Model) -> bool {
        matches!(screen_of(model), Screen::Status(_))
    }

    #[test]
    fn a_verified_pin_opens_the_camera_and_the_status_screen_locks_it_again() {
        let (checking, request) = enter(tap(set("status-running", Duration::ZERO), Button::Send));
        let (camera, asked) = verified(checking, request.as_ref());
        assert!(matches!(screen_of(&camera), Screen::Pay { .. }));
        assert_eq!(asked, None);
        let unlocked = camera.session.epoch;
        let (_, parse) = camera
            .clone()
            .scanned(ScanText::new("lntbs1".to_owned()).unwrap(), NOW);
        assert!(
            matches!(parse, Some(Request::ParseInvoice { epoch, .. }) if epoch == unlocked),
            "{parse:?}"
        );
        let status = tap(camera, Button::Back);
        assert!(shows_status(&status));
        assert!(status.session.epoch > unlocked);
        assert!(prompted(&tap(status, Button::Send)).is_some());
    }

    #[test]
    fn an_answer_for_another_ticket_leaves_the_prompt_checking() {
        let (checking, _) = enter(tap(set("status-running", Duration::ZERO), Button::Send));
        let stale = Answer::PinVerified {
            outcome: PinOutcome::Verified,
            ticket: Ticket(u32::MAX),
        };
        let (after, _) = checking.clone().answered(stale, NOW);
        assert_eq!(after, checking);
    }

    #[test]
    fn a_kept_address_survives_the_pin_screens_and_the_idle_lock() {
        let asking = tap(
            tap(
                tap(set("status-running", Duration::ZERO), Button::Receive),
                Button::Address,
            ),
            Button::Back,
        );
        assert!(matches!(
            screen_of(&asking),
            Screen::Status(Kept::Asking { .. })
        ));
        let prompt = tap(asking, Button::Send);
        let (answered, _) = prompt.answered(Answer::Address(address()), NOW);
        let kept = Kept::Address(address().unwrap());
        assert!(matches!(screen_of(&answered), Screen::Pin { kept: held, .. } if *held == kept));
        let back = tap(answered.clone(), Button::Back);
        assert_eq!(screen_of(&back), &Screen::Status(kept.clone()));
        let mut idle = answered;
        idle.tick_mono(IDLE_LOCK_TIMEOUT);
        assert_eq!(screen_of(&idle), &Screen::Status(kept));
    }

    #[test]
    fn a_lockout_ends_when_it_would_have_however_often_the_prompt_is_reopened() {
        let locked = set("status-running", 90 * SECOND);
        let mut first = tap(locked, Button::Send);
        first.tick_mono(30 * SECOND);
        let mut reopened = tap(tap(first, Button::Back), Button::Send);
        reopened.tick_mono(31 * SECOND);
        assert_eq!(
            prompted(&reopened),
            Some(&UnlockStage::Locked {
                shown_secs: 59,
                until: 90 * SECOND
            })
        );
        reopened.note_activity(89 * SECOND);
        reopened.tick_mono(90 * SECOND);
        assert_eq!(
            prompted(&reopened),
            Some(&UnlockStage::Entering { notice: None })
        );
    }

    #[test]
    fn sixty_idle_seconds_lock_setup_and_an_on_chain_confirmation() {
        for name in ["setup-by-hand", "pay-onchain-confirm"] {
            let mut model = set(name, Duration::ZERO);
            let before = model.session.epoch;
            model.tick_mono(IDLE_LOCK_TIMEOUT.saturating_sub(SECOND));
            assert_eq!(model.session.epoch, before, "{name}");
            model.tick_mono(IDLE_LOCK_TIMEOUT);
            assert!(shows_status(&model), "{name}");
            assert!(model.session.epoch > before, "{name}");
        }
    }

    #[test]
    fn activity_restarts_the_idle_timeout() {
        let mut model = set("pay-onchain-confirm", Duration::ZERO);
        model.note_activity(50 * SECOND);
        model.tick_mono(109 * SECOND);
        assert!(!shows_status(&model));
        model.tick_mono(110 * SECOND);
        assert!(shows_status(&model));
    }

    #[test]
    fn a_request_in_flight_holds_the_idle_lock_off_and_its_end_starts_it_afresh() {
        let mut model = set("invoice-asking", Duration::ZERO);
        model.session.unlocked = true;
        model.tick_mono(70 * SECOND);
        assert!(model.session.unlocked);
        let Screen::Invoice {
            invoicing: crate::model::Invoicing::Asking { ticket, .. },
            ..
        } = screen_of(&model)
        else {
            panic!("{model:?}");
        };
        let refused = Answer::Invoice {
            ticket: *ticket,
            invoice: Err(crate::boundary::NoInvoice::Busy),
        };
        let (mut model, _) = model.answered(refused, NOW);
        model.tick_mono(71 * SECOND);
        model.tick_mono(130 * SECOND);
        assert!(model.session.unlocked);
        model.tick_mono(131 * SECOND);
        assert!(!model.session.unlocked);
    }

    #[test]
    fn setup_at_boot_opens_only_once_the_pin_is_entered_and_idling_closes_it() {
        let mut model = Model::new(
            Some(crate::model::Network::Mutinynet),
            Report::SetupLocked,
            NOW,
        );
        model.pin_status(
            PinStatus::Set {
                locked_for: Duration::ZERO,
            },
            Duration::ZERO,
        );
        let (checking, request) = enter(model);
        let (unlocking, request) = verified(checking, request.as_ref());
        let Some(Request::UnlockSetup { epoch, ticket }) = request else {
            panic!("{request:?}");
        };
        assert_eq!(epoch, unlocking.session.epoch);
        let outcome = Ok(Box::new(Unlocked {
            filled: None,
            scan: Ok(tender_fw_wifi::Scan::default()),
        }));
        let (mut open, _) = unlocking
            .clone()
            .answered(Answer::SetupUnlocked { outcome, ticket }, NOW);
        assert!(matches!(open.phase, Phase::Setup(_)));
        open = open.reported(Report::SetupLocked, NOW);
        assert!(matches!(open.phase, Phase::Setup(_)));
        open.tick_mono(IDLE_LOCK_TIMEOUT);
        assert!(matches!(open.phase, Phase::SetupLocked(_)));

        let late = unlocking.ticked(Time(NOW.0 + SETUP_UNLOCK_WITHIN));
        assert!(late.session.epoch > epoch);
        let outcome = Ok(Box::new(Unlocked {
            filled: None,
            scan: Ok(tender_fw_wifi::Scan::default()),
        }));
        let (after, _) = late
            .clone()
            .answered(Answer::SetupUnlocked { outcome, ticket }, NOW);
        assert_eq!(after, late);
    }

    #[test]
    fn halted_wi_fi_asks_for_the_pin_and_halted_update_does_not() {
        let halted = set("status-halted", Duration::ZERO);
        let (_, update) = halted.clone().tapped(Button::Update, NOW);
        assert!(matches!(update, Some(Request::Update { .. })), "{update:?}");
        let (checking, request) = enter(tap(halted, Button::Wifi));
        let (asking, setup) = verified(checking, request.as_ref());
        assert!(
            matches!(setup, Some(Request::Setup { epoch }) if epoch == asking.session.epoch),
            "{setup:?}"
        );
        let report = Report::Halted {
            code: crate::DiagnosticCode::HaltOther,
            error: String::new(),
            on: Halt::Other,
        };
        assert!(matches!(
            asking.reported(report, NOW).phase,
            Phase::Halted { .. }
        ));
    }

    #[test]
    fn a_recovery_with_a_pin_set_is_warned_of_and_asked_for_only_past_it() {
        for (screen, opens, confirms) in [
            ("halted-lease-held", Button::ForceTakeover, Button::TakeOver),
            (
                "halted-store-not-found",
                Button::StartFreshStore,
                Button::StartFresh,
            ),
        ] {
            let prompt = tap(set(screen, Duration::ZERO), opens);
            assert_eq!(Bar::on(&prompt), Bar::one(Button::Back), "{screen}");
            let (checking, request) = enter(prompt);
            let (warned, asked) = verified(checking, request.as_ref());
            assert_eq!(asked, None, "{screen}");
            let later = Time(NOW.0 + CONFIRM_GUARD);
            let (asking, request) = warned.clone().ticked(later).tapped(confirms, later);
            let epoch = asking.session.epoch;
            assert!(
                matches!(
                    request,
                    Some(
                        Request::ForceTakeover { epoch: asked, .. }
                        | Request::StartFreshStore { epoch: asked }
                    ) if asked == epoch
                ),
                "{screen}: {request:?}"
            );
            let mut locked = warned;
            locked.lock_now();
            assert_eq!(Bar::on(&locked), Bar::on(&sample(screen)), "{screen}");
        }
    }

    #[test]
    fn with_no_pin_set_nothing_is_gated_or_locked() {
        let mut model = tap(sample("status-running"), Button::Send);
        assert!(matches!(screen_of(&model), Screen::Pay { .. }));
        model.tick_mono(IDLE_LOCK_TIMEOUT);
        assert!(matches!(screen_of(&model), Screen::Pay { .. }));
        assert_eq!(model.session.epoch, PinEpoch::default());
    }

    fn halt() -> Report {
        Report::Halted {
            code: crate::DiagnosticCode::HaltOther,
            error: String::new(),
            on: Halt::Other,
        }
    }

    #[test]
    fn a_halt_ends_an_unlock() {
        let (checking, request) = enter(tap(set("status-running", Duration::ZERO), Button::Send));
        let (camera, _) = verified(checking, request.as_ref());
        let (asking, request) = camera.reported(halt(), NOW).tapped(Button::Wifi, NOW);
        assert_eq!(request, None);
        assert!(matches!(
            asking.phase,
            Phase::Halted {
                restart: crate::model::Restart::PinUnlock { .. },
                ..
            }
        ));
    }

    #[test]
    fn a_halt_that_takes_a_prompt_away_locks() {
        let prompt = tap(set("status-running", Duration::ZERO), Button::Send);
        let before = prompt.session.epoch;
        assert!(prompt.reported(halt(), NOW).session.epoch > before);
    }

    #[test]
    fn a_wrong_pin_or_a_lockout_ends_the_epoch() {
        let outcomes = [
            PinOutcome::Locked {
                retry_after: SECOND,
            },
            PinOutcome::Wrong {
                retry_after: Duration::ZERO,
            },
        ];
        for outcome in outcomes {
            let (checking, request) =
                enter(tap(set("status-running", Duration::ZERO), Button::Send));
            let Some(Request::VerifyPin { epoch, ticket, .. }) = request else {
                panic!("{request:?}");
            };
            let (after, _) = checking.answered(Answer::PinVerified { outcome, ticket }, NOW);
            assert!(after.session.epoch > epoch);
        }
    }

    #[test]
    fn no_unlock_outlasts_the_pin_being_gone_or_damaged() {
        for status in [PinStatus::Damaged, PinStatus::Unset] {
            let mut model = set("status-running", Duration::ZERO);
            model.session.unlocked = true;
            model.pin_status(status, Duration::ZERO);
            assert!(!model.session.unlocked, "{status:?}");
        }
    }

    #[test]
    fn a_scan_under_way_holds_the_idle_lock_off() {
        let mut model = set("setup-by-hand", Duration::ZERO);
        model = tap(model, Button::Scan);
        model.session.unlocked = true;
        model.tick_mono(IDLE_LOCK_TIMEOUT);
        assert!(model.session.unlocked);
    }

    #[test]
    fn the_first_digit_clears_that_the_two_differed() {
        let manage = tap(tap(sample("status-running"), Button::Settings), Button::Pin);
        let differed = "123456654321".chars().fold(manage, |model, digit| {
            model.tapped(Target::Key(Key::Char(digit)), NOW).0
        });
        let shown = |model: &Model| match screen_of(model) {
            Screen::Pin { pin, .. } => matches!(
                &**pin,
                PinScreen::Set(setting) if setting.mismatched
            ),
            _ => false,
        };
        assert!(shown(&differed));
        assert!(!shown(&differed.tapped(Target::Key(Key::Char('1')), NOW).0));
    }

    #[test]
    fn a_set_pin_is_asked_for_before_either_setting_and_then_opens_it() {
        for (row, pick) in [(0, Pick::Mode), (1, Pick::Currency)] {
            let more = tap(
                tap(set("status-running", Duration::ZERO), Button::Settings),
                Button::More,
            );
            let target = Target::at(&more, settings::row(row).center()).unwrap();
            let asked = more.tapped(target, NOW).0;
            assert!(prompted(&asked).is_some());
            let (checking, request) = enter(asked);
            let (opened, _) = verified(checking, request.as_ref());
            assert!(
                matches!(
                    screen_of(&opened),
                    Screen::Choosing { choosing: Choosing::Picking(shown), .. } if *shown == pick
                ),
                "{opened:?}"
            );
            let unlocked = opened.session.epoch;
            let mut locked = opened.clone();
            locked.lock_now();
            assert!(shows_status(&locked));
            assert!(locked.session.epoch > unlocked);
            let button = match pick {
                Pick::Currency => Button::PickCurrency(Currency::Eur),
                Pick::Mode => Button::PickMode(DeviceMode::Merchant),
            };
            let (_, request) = opened.tapped(button, NOW);
            assert!(
                matches!(
                    request,
                    Some(Request::SetCurrency { epoch, .. } | Request::SetMode { epoch, .. })
                        if epoch == unlocked
                ),
                "{request:?}"
            );
        }
    }

    #[test]
    fn an_unlock_for_hide_balance_stores_it_under_that_unlock() {
        let mut till = set("status-running", Duration::ZERO);
        till.set_preferences(Preferences {
            mode: DeviceMode::Merchant,
            ..Preferences::default()
        });
        let more = tap(tap(till, Button::Settings), Button::More);
        let hide = Button::HideBalance(BalanceDisplay::Shown);
        let asked = tap(more.clone(), hide);
        assert!(prompted(&asked).is_some());
        // Back out once to bump the session epoch past `PinEpoch::default()`, so stamping is pinned.
        let more = tap(asked, Button::Back);
        assert!(matches!(screen_of(&more), Screen::More(_)));
        assert_ne!(more.session.epoch, PinEpoch::default());
        let asked = tap(more, hide);
        let (checking, request) = enter(asked);
        let (saving, request) = verified(checking, request.as_ref());
        assert_eq!(
            request,
            Some(Request::SetBalanceDisplay {
                balance: BalanceDisplay::Hidden,
                epoch: saving.session.epoch,
            })
        );
        assert_ne!(saving.session.epoch, PinEpoch::default());
        assert!(saving.session.unlocked);
        let saved = Answer::Saved(Ok(Preference::Balance(BalanceDisplay::Hidden)));
        let (more, _) = saving.answered(saved, NOW);
        assert!(matches!(screen_of(&more), Screen::More(_)));
        assert_eq!(more.preferences.balance, BalanceDisplay::Hidden);
        // While still unlocked, toggling again stamps the same non-default epoch without prompting.
        let epoch = more.session.epoch;
        let (_, direct) = more.tapped(Button::HideBalance(BalanceDisplay::Hidden), NOW);
        assert_eq!(
            direct,
            Some(Request::SetBalanceDisplay {
                balance: BalanceDisplay::Shown,
                epoch,
            })
        );
    }

    #[test]
    fn a_stored_setting_is_shown_on_the_menu_whichever_screen_hears_of_it() {
        let saved = Answer::Saved(Ok(Preference::Currency(Currency::Eur)));
        let picking = sample("currency");
        let (saving, _) = picking.tapped(Button::PickCurrency(Currency::Eur), NOW);
        let (more, _) = saving.answered(saved.clone(), NOW);
        assert!(matches!(screen_of(&more), Screen::More(_)));
        assert_eq!(more.preferences.currency, Currency::Eur);
        let (status, _) = sample("status-running").answered(saved, NOW);
        assert_eq!(status.preferences.currency, Currency::Eur);
    }

    #[test]
    fn a_shop_till_gates_send_from_menu_and_ignores_it_on_status() {
        let mut till = set("status-running", Duration::ZERO);
        till.set_preferences(Preferences {
            mode: DeviceMode::Merchant,
            ..Preferences::default()
        });
        let ignored = tap(till.clone(), Button::Send);
        assert!(matches!(screen_of(&ignored), Screen::Status(_)));

        let menu = tap(till, Button::Settings);
        let mut unlocked_menu = menu.clone();
        unlocked_menu.pin_status(PinStatus::Unset, NOW.0);
        assert!(!menu.same_shown(&unlocked_menu));

        let asked = tap(menu, Button::Send);
        assert!(prompted(&asked).is_some());
        let cancelled = tap(asked, Button::Back);
        assert!(matches!(screen_of(&cancelled), Screen::Settings(_)));

        let (checking, request) = enter(tap(cancelled, Button::Send));
        let (pay, _) = verified(checking, request.as_ref());
        assert!(matches!(
            screen_of(&pay),
            Screen::Pay {
                pay: PayScreen::Camera { .. },
                ..
            }
        ));
    }

    #[test]
    fn an_unlock_for_flip_qr_stores_it_under_that_unlock_and_personal_ignores_it() {
        let mut till = set("status-running", Duration::ZERO);
        till.set_preferences(Preferences {
            mode: DeviceMode::Merchant,
            ..Preferences::default()
        });
        let more = tap(tap(till, Button::Settings), Button::More);
        let flip = Button::FlipQr(QrOrientation::Normal);
        let asked = tap(more, flip);
        assert!(prompted(&asked).is_some());
        let (checking, request) = enter(asked);
        let (saving, request) = verified(checking, request.as_ref());
        assert_eq!(
            request,
            Some(Request::SetQrOrientation {
                orientation: QrOrientation::Flipped,
                epoch: saving.session.epoch,
            })
        );
        let saved = Answer::Saved(Ok(Preference::QrOrientation(QrOrientation::Flipped)));
        let (more, _) = saving.answered(saved, NOW);
        assert_eq!(more.preferences.qr, QrOrientation::Flipped);

        let personal = tap(
            tap(sample("status-running"), Button::Settings),
            Button::More,
        );
        assert_eq!(personal.clone().tapped(flip, NOW), (personal, None));

        let mut open_till = sample("status-running");
        open_till.set_preferences(Preferences {
            mode: DeviceMode::Merchant,
            ..Preferences::default()
        });
        let open_more = tap(tap(open_till, Button::Settings), Button::More);
        let (_, direct) = open_more.tapped(flip, NOW);
        assert_eq!(
            direct,
            Some(Request::SetQrOrientation {
                orientation: QrOrientation::Flipped,
                epoch: PinEpoch::default(),
            })
        );
    }

    #[test]
    fn a_personal_wallet_draws_its_invoice_upright_even_when_flipped_is_stored() {
        let normal = sample("invoice-channel");
        let mut flipped = normal.clone();
        flipped.set_preferences(Preferences {
            mode: DeviceMode::Personal,
            qr: QrOrientation::Flipped,
            ..Preferences::default()
        });
        let mut left = crate::Frame::new();
        let mut right = crate::Frame::new();
        crate::draw(&normal, &mut left);
        crate::draw(&flipped, &mut right);
        assert_eq!(left, right);
    }

    #[test]
    fn speed_up_gates_behind_pin_preserves_kept_address_and_keeps_late_address_on_bump() {
        let addr = crate::sample::address().unwrap();
        let mut detail = sample("activity-detail-onchain-pending-locked");
        detail.session.epoch = PinEpoch(7);
        if let crate::Phase::Running {
            screen: Screen::Activity { kept, .. },
            ..
        } = &mut detail.phase
        {
            *kept = Kept::Address(addr.clone());
        }
        let asked = tap(detail, Button::SpeedUp);
        assert!(matches!(
            screen_of(&asked),
            Screen::Pin {
                pin,
                kept: Kept::Address(kept_addr),
            } if matches!(**pin, PinScreen::UnlockBump { .. }) && *kept_addr == addr
        ));
        let mut slept = asked.clone();
        slept.lock_now();
        assert!(matches!(
            screen_of(&slept),
            Screen::Status(Kept::Address(kept_addr)) if *kept_addr == addr
        ));
        let back = tap(asked.clone(), Button::Back);
        assert!(matches!(
            screen_of(&back),
            Screen::Activity {
                kept: Kept::Address(kept_addr),
                ..
            } if *kept_addr == addr
        ));
        let (checking, request) = enter(asked);
        let (mut bumping, read_req) = verified(checking, request.as_ref());
        let Some(Request::ReadBump { id, ticket }) = read_req else {
            panic!("expected ReadBump");
        };
        let expected_epoch = bumping.session.epoch;
        assert_ne!(expected_epoch, PinEpoch::default());
        if let crate::Phase::Running {
            screen: Screen::Bump { kept, .. },
            ..
        } = &mut bumping.phase
        {
            *kept = Kept::Asking { since: NOW };
        }
        let (bumping, _) = bumping.answered(Answer::Address(Ok(addr.clone())), NOW);
        assert!(matches!(
            screen_of(&bumping),
            Screen::Bump {
                kept: Kept::Address(kept_addr),
                ..
            } if *kept_addr == addr
        ));
        let info = crate::bump::BumpInfo {
            amount: Some(crate::amount::Sats(50_000)),
            current_fee: Some(crate::amount::Sats(200)),
            current_rate: crate::onchain::SatPerKvb::new(1_000),
            id,
            txid: crate::activity::Txid([0xAA; 32]),
        };
        let (rate_screen, _) = bumping.answered(
            Answer::BumpRead {
                outcome: crate::bump::BumpReadAnswer::Ready(info),
                ticket,
            },
            NOW,
        );
        let (typed, _) = rate_screen.tapped(
            crate::target::Target::Key(crate::keyboard::Key::Char('3')),
            NOW,
        );
        let (confirm, _) = typed.tapped(Button::Next, NOW);
        let confirm = confirm.ticked(Time(NOW.0 + crate::pay::CONFIRM_GUARD));
        let (_, bump_req) =
            confirm.tapped(Button::SpeedUp, Time(NOW.0 + crate::pay::CONFIRM_GUARD));
        assert!(matches!(
            bump_req,
            Some(Request::BumpOnchain { epoch, id: req_id, .. })
                if epoch == expected_epoch && req_id == id
        ));
    }

    #[test]
    fn mandatory_pin_manage_screen_hides_and_refuses_remove_pin() {
        let mut manage = sample("pin-manage");
        assert_eq!(
            crate::target::Target::at(&manage, MANAGE[1].1.center()),
            Some(Target::Button(Button::RemovePin))
        );
        manage.set_pin_mandatory(true);
        assert_eq!(
            crate::target::Target::at(&manage, MANAGE[0].1.center()),
            Some(Target::Button(Button::ChangePin))
        );
        assert_eq!(
            crate::target::Target::at(&manage, MANAGE[1].1.center()),
            None
        );
        let (after, request) = manage.clone().tapped(Button::RemovePin, NOW);
        assert_eq!(request, None);
        assert_eq!(after, manage);
    }
}
