//! Spec 01, Rendering and backer boundary: the view model, built from node readings.

use core::fmt;
use core::time::Duration;
use std::sync::Arc;

use bech32::{Hrp, hrp};
use embedded_graphics::prelude::Point;
use tender_fw_update::Version;

use crate::activity::{ActivityScreen, ActivityTap};
use crate::address::Address;
use crate::amount::PositiveSats;
use crate::amount_entry::{Addressing, Entry, LocalRate, Typed};
use crate::battery::Battery;
use crate::boundary::{
    Answer, Halt, NoAddress, NoBackup, NoInvoice, NoPayment, NoSave, Paid, Readings, Reason,
    Recovery, Report, Request, Ticket,
};
use crate::bump::{BumpScreen, BumpTap};
use crate::button::Button;
use crate::diagnostic::{DiagnosticCode, DiagnosticSnapshot, DiagnosticsContext, SupportEmail};
use crate::invoice::{Invoice, PaymentHash};
use crate::mode::{DeviceMode, Preferences};
use crate::onboarding::Onboarding;
use crate::onchain::OnchainStage;
use crate::pay::{CameraError, CameraFail, PayScreen, PayTap, ScanText, guard_elapsed};
use crate::pin::{
    self, GatedAction, IDLE_LOCK_TIMEOUT, PinEpoch, PinScreen, PinSession, PinStatus, PinUnlock,
    SEED_BACKUP_TIMEOUT, SetupGate,
};
use crate::rate::{FiatQuote, RateTable};
use crate::recovery::{Behind, Recovering};
use crate::reveal::{self, SeedReveal};
use crate::seed::{Backup, Seed};
use crate::settings::{Choosing, Pick, Updating};
use crate::setup::{Joining, Setup};
use crate::spinner::Spinner;
use crate::sweep::{SweepAction, SweepConfig, SweepScreen};
use crate::target::Target;
use crate::time_zone::{TzOffset, preview};
use crate::{receive, status, welcome};

/// How long the receive screen waits for an address before giving up on it.
pub const ANSWER_WITHIN: Duration = Duration::from_secs(15);
/// How long the Update screen waits for the restart: a 20 s Wi-Fi scan, a 5 s `keep_up` rejoin,
/// main's 100 s `STOP_LIMIT`, and 5 s of margin (specs 01 and 04).
pub const RESTART_WITHIN: Duration = Duration::from_secs(130);
/// How long the invoice screen waits for an invoice before giving up on it.
pub const INVOICE_WITHIN: Duration = Duration::from_secs(90);

/// What the screens show.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Model {
    /// Whether the seed's backup is still owed, as the boot found it or until it is confirmed.
    pub backup_needed: bool,
    pub battery: Option<Battery>,
    /// Whether this image was built under `--features fused` (telemetry only).
    pub(crate) fused: bool,
    /// Firmware version baked into this binary (telemetry only).
    pub(crate) fw: Version,
    /// Last peer count seen while running, preserved across `Running -> Halted`.
    pub(crate) last_peers: Option<u8>,
    /// Last chain sync timestamp seen while running, preserved across `Running -> Halted`.
    pub(crate) last_synced_at: Option<Time>,
    /// `None` if the boot never learned it.
    pub network: Option<Network>,
    pub phase: Phase,
    /// The settings as the board last reported or stored them.
    pub preferences: Preferences,
    /// The local currencies' rates as last heard, shared so that the model stays small and a
    /// clone allocates nothing for them.
    pub(crate) rates: Arc<RateTable>,
    /// Optional build-time support email (`None` on DIY builds; hides all Support chrome).
    pub(crate) support_email: Option<SupportEmail>,
    /// Whether an auto-sweep record exists in NVS (ungated boolean for `More` visibility only).
    pub sweep_configured: bool,
    /// The ticket the next invoice request takes, beside the phase so reports keep it.
    pub tickets: Ticket,
    /// The offset dates show in.
    pub time_zone: TzOffset,
    /// The owner PIN as the UI knows it, boxed to keep the model small.
    pub(crate) session: Box<PinSession>,
}

const fn parse_u16_opt(mut bytes: &[u8]) -> Option<u16> {
    if bytes.is_empty() {
        return None;
    }
    let mut value = 0_u16;
    while let Some((&byte, rest)) = bytes.split_first() {
        if !byte.is_ascii_digit() {
            return None;
        }
        let Some(mul) = value.checked_mul(10) else {
            return None;
        };
        let Some(next) = mul.checked_add(u16::from_le_bytes([byte - b'0', 0])) else {
            return None;
        };
        value = next;
        bytes = rest;
    }
    Some(value)
}

const WORKSPACE_VERSION: Version = match (
    parse_u16_opt(env!("CARGO_PKG_VERSION_MAJOR").as_bytes()),
    parse_u16_opt(env!("CARGO_PKG_VERSION_MINOR").as_bytes()),
    parse_u16_opt(env!("CARGO_PKG_VERSION_PATCH").as_bytes()),
) {
    (Some(major), Some(minor), Some(patch)) => Version::new(major, minor, patch),
    _ => panic!("CARGO_PKG_VERSION must be three u16 numbers"),
};

pub(crate) const fn workspace_version() -> Version {
    WORKSPACE_VERSION
}

#[inline(never)]
#[expect(
    clippy::too_many_arguments,
    reason = "assembles a Support modal transition from disjoint Model fields"
)]
fn open_support(
    phase: &Phase,
    target: Target,
    has_support: bool,
    fused: bool,
    fw: Version,
    mode: DeviceMode,
    network: Option<Network>,
    last_peers: Option<u8>,
    last_synced_at: Option<Time>,
    now: Time,
    sample_diag: impl FnOnce() -> DiagnosticsContext,
) -> Option<Phase> {
    if !has_support {
        return None;
    }
    match (target, phase) {
        (
            Target::Button(Button::Support),
            Phase::Halted {
                code,
                error,
                on,
                restart,
            },
        ) if restart.shows_support() => {
            let diag = sample_diag();
            let snapshot = build_snapshot(
                *code,
                fused,
                fw,
                mode,
                network,
                last_peers,
                last_synced_at,
                now,
                diag,
            );
            Some(Phase::Halted {
                code: *code,
                error: error.clone(),
                on: *on,
                restart: Restart::Support {
                    snapshot: Box::new(snapshot),
                    back_to: Box::new(restart.clone().into_return()),
                },
            })
        }
        (
            Target::RoutingSupport,
            Phase::Running {
                age,
                readings,
                screen: Screen::Status(kept),
            },
        ) if readings.routing_paused => {
            let diag = sample_diag();
            let peers = Some(u8::try_from(readings.peers).unwrap_or(u8::MAX));
            let snapshot = build_snapshot(
                DiagnosticCode::RgsRejected,
                fused,
                fw,
                mode,
                network,
                peers,
                readings.synced,
                now,
                diag,
            );
            Some(Phase::Running {
                age: *age,
                readings: readings.clone(),
                screen: Screen::Support {
                    snapshot: Box::new(snapshot),
                    kept: kept.clone(),
                },
            })
        }
        _ => None,
    }
}

#[inline(never)]
#[expect(
    clippy::too_many_arguments,
    reason = "assembles a DiagnosticSnapshot from disjoint Model fields"
)]
fn build_snapshot(
    code: DiagnosticCode,
    fused: bool,
    fw: Version,
    mode: DeviceMode,
    network: Option<Network>,
    peers: Option<u8>,
    last_synced_at: Option<Time>,
    now: Time,
    diag: DiagnosticsContext,
) -> DiagnosticSnapshot {
    let sync_mins = match Synced::at(last_synced_at, now) {
        Synced::Ago { minutes, .. } => Some(u32::try_from(minutes).unwrap_or(u32::MAX)),
        Synced::Never => None,
    };
    DiagnosticSnapshot {
        code,
        fused,
        fw,
        heap: diag.heap,
        mode,
        network,
        peers,
        sync_mins,
        uptime_secs: diag.uptime_secs,
    }
}

impl Model {
    /// The model from the backer's first report, on `network`.
    #[must_use]
    pub fn new(network: Option<Network>, report: Report, now: Time) -> Self {
        let session = Box::<PinSession>::default();
        let (last_peers, last_synced_at) = match &report {
            Report::Running(readings) => (
                Some(u8::try_from(readings.peers).unwrap_or(u8::MAX)),
                readings.synced,
            ),
            _ => (None, None),
        };
        Self {
            backup_needed: false,
            battery: None,
            fused: false,
            fw: workspace_version(),
            last_peers,
            last_synced_at,
            network,
            phase: Phase::after(report, now, None, &session),
            preferences: Preferences::default(),
            rates: Arc::default(),
            support_email: None,
            sweep_configured: false,
            tickets: Ticket::default(),
            time_zone: TzOffset::default(),
            session,
        }
    }

    pub fn set_device_info(&mut self, fused: bool, support_email: Option<SupportEmail>) {
        self.fused = fused;
        self.support_email = support_email;
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn support_snapshot(&self) -> Option<&DiagnosticSnapshot> {
        match &self.phase {
            Phase::Halted {
                restart: Restart::Support { snapshot, .. },
                ..
            }
            | Phase::Running {
                screen: Screen::Support { snapshot, .. },
                ..
            } => Some(snapshot),
            _ => None,
        }
    }

    pub fn set_battery(&mut self, battery: Option<Battery>) {
        self.battery = battery;
    }

    pub const fn set_backup_needed(&mut self, backup_needed: bool) {
        self.backup_needed = backup_needed;
    }

    pub const fn set_preferences(&mut self, preferences: Preferences) {
        self.preferences = preferences;
    }

    /// Replaces the rates; an open amount screen keeps the one it opened with.
    pub fn set_rates(&mut self, rates: RateTable) {
        self.rates = Arc::new(rates);
    }

    pub const fn set_sweep_configured(&mut self, sweep_configured: bool) {
        self.sweep_configured = sweep_configured;
    }

    pub fn set_time_zone(&mut self, time_zone: TzOffset) {
        self.time_zone = time_zone;
    }

    /// True while an interactive payment, fee bump, or auto-sweep setup/change/removal screen is
    /// open and background auto-sweeps must hold off.
    #[must_use]
    pub fn holds_sweeps(&self) -> bool {
        match &self.phase {
            Phase::Running {
                screen: Screen::Bump { .. } | Screen::Pay { .. },
                ..
            } => true,
            Phase::Running {
                screen: Screen::Sweep { sweep, .. },
                ..
            } => matches!(
                **sweep,
                SweepScreen::Camera { .. }
                    | SweepScreen::CameraFailed { .. }
                    | SweepScreen::Confirm { .. }
                    | SweepScreen::Removing { .. }
                    | SweepScreen::Resolving { .. }
                    | SweepScreen::Saving { .. }
                    | SweepScreen::Type { .. }
            ),
            _ => false,
        }
    }

    /// Marks whether the board enforces a mandatory, non-removable Owner PIN (fused profile).
    pub const fn set_pin_mandatory(&mut self, mandatory: bool) {
        self.session.mandatory = mandatory;
    }

    /// Takes the gate's status, heard at the monotonic time `at`; its lockout runs from then.
    pub fn pin_status(&mut self, status: PinStatus, at: Duration) {
        self.session.heard(status, at);
        self.follow_session();
    }

    /// A finger on the panel, or a script's tap or scan, at the monotonic time `at`, which
    /// holds off the idle lock.
    pub fn note_activity(&mut self, at: Duration) {
        self.session.active(at);
    }

    /// The model at the monotonic time `at`: locked once idle for
    /// [`crate::IDLE_LOCK_TIMEOUT`] with no request in flight, and a lockout's countdown
    /// moved on.
    #[inline(never)]
    pub fn tick_mono(&mut self, at: Duration) {
        let in_flight = self.in_flight();
        let timeout = if self.shows_words() {
            SEED_BACKUP_TIMEOUT
        } else {
            IDLE_LOCK_TIMEOUT
        };
        if self.session.idled(in_flight, timeout, at) {
            self.lock_now();
        }
        self.follow_session();
    }

    /// Whether the running board's Back up seed screen shows.
    pub(crate) const fn shows_words(&self) -> bool {
        matches!(
            self.phase,
            Phase::Running {
                screen: Screen::SeedBackup { .. },
                ..
            }
        )
    }

    /// Ends any unlock and leaves the screens it opened, as the screen's sleep does (spec 07,
    /// Unlocking and locking). The running board's seed words never outlast it, PIN or none.
    #[inline(never)]
    pub fn lock_now(&mut self) {
        let opened = self.phase.opened();
        let relocks = match opened {
            Opened::Gated => self.session.guards(),
            Opened::Open => self.session.guards() && self.session.unlocked,
            Opened::Words => true,
        };
        if !relocks {
            return;
        }
        self.session.relock();
        match &mut self.phase {
            Phase::Halted { restart, .. } => match restart {
                Restart::Support { back_to, .. }
                    if matches!(**back_to, HaltedReturn::Confirming { .. }) =>
                {
                    **back_to = HaltedReturn::Idle;
                }
                restart if restart.gated() => {
                    *restart = Restart::Idle;
                }
                _ => {}
            },
            Phase::Running { screen, .. } => match opened {
                Opened::Gated | Opened::Words => screen.show_status(),
                Opened::Open => {}
            },
            Phase::Onboarding(_) | Phase::Seed(_) | Phase::Starting { .. } | Phase::Welcome(_) => {}
            Phase::SeedLocked(unlock) => **unlock = PinUnlock::new(&self.session),
            phase @ (Phase::Setup(_) | Phase::SetupLocked(_)) => {
                *phase = Phase::SetupLocked(Box::new(SetupGate::new(&self.session)));
            }
        }
    }

    fn follow_session(&mut self) {
        match &mut self.phase {
            Phase::Halted {
                restart: Restart::PinUnlock { unlock, .. },
                ..
            }
            | Phase::SeedLocked(unlock) => **unlock = (**unlock).clone().followed(&self.session),
            Phase::Running {
                screen: Screen::Pin { pin, .. },
                ..
            } => pin.followed(&self.session),
            Phase::SetupLocked(gate) => **gate = (**gate).clone().followed(&self.session),
            Phase::Halted { .. }
            | Phase::Onboarding(_)
            | Phase::Running { .. }
            | Phase::Seed(_)
            | Phase::Setup(_)
            | Phase::Starting { .. }
            | Phase::Welcome(_) => {}
        }
    }

    /// Whether a request the screen waits on is out, which holds off the idle lock.
    fn in_flight(&self) -> bool {
        match &self.phase {
            Phase::Halted { restart, .. } => restart.asking() || restart.checking(),
            Phase::Onboarding(onboarding) => onboarding.saving(),
            Phase::Running { screen, .. } => screen.in_flight(),
            Phase::Seed(_) | Phase::Starting { .. } | Phase::Welcome(_) => false,
            Phase::SeedLocked(unlock) => unlock.checking(),
            Phase::Setup(setup) => setup.in_flight(),
            Phase::SetupLocked(gate) => gate.waiting(),
        }
    }

    /// The model after a tap on `target` at `now`, and the request it makes, if any: Back goes
    /// back a screen, Settings shows the menu screen, Update asks for the updater, Receive
    /// shows the amount screen, a key there changes the amount, Address (a personal wallet's
    /// there, Deposit on a shop till's second menu page) the
    /// receive screen, asking for an address only if none is kept or waited for, Invoice the
    /// invoice screen, asking with the next ticket, the fee's rows under its code show why there is
    /// one and Code the code again, Wi-Fi opens setup or, halted, asks for it at the next boot, and
    /// setup takes its own (spec 02). A target the screen does not show changes
    /// nothing.
    #[must_use]
    // Out of line so the whole tap path does not sit on the UI loop's frame (`just frames`).
    #[inline(never)]
    pub fn tapped(self, target: impl Into<Target>, now: Time) -> (Self, Option<Request>) {
        self.tapped_with(target, now, DiagnosticsContext::default)
    }

    /// As [`Self::tapped`], invoking `sample_diag` only when a tap opens the Support QR modal.
    #[must_use]
    #[inline(never)]
    pub fn tapped_with(
        self,
        target: impl Into<Target>,
        now: Time,
        sample_diag: impl FnOnce() -> DiagnosticsContext,
    ) -> (Self, Option<Request>) {
        let Self {
            backup_needed,
            battery,
            fused,
            fw,
            last_peers,
            last_synced_at,
            network,
            phase,
            preferences,
            rates,
            support_email,
            sweep_configured,
            tickets,
            time_zone,
            mut session,
        } = self;
        let target = target.into();
        let showed_status = phase.shows_status();
        let mut time_zone = time_zone;
        let local = LocalRate::opened(preferences, &rates, now);
        let (phase, mut request) = if let Some(opened) = open_support(
            &phase,
            target,
            support_email.is_some(),
            fused,
            fw,
            preferences.mode,
            network,
            last_peers,
            last_synced_at,
            now,
            sample_diag,
        ) {
            (opened, None)
        } else {
            phase.tapped(
                target,
                now,
                tickets,
                &mut time_zone,
                &mut session,
                local,
                preferences.mode,
                sweep_configured,
            )
        };
        if !showed_status && phase.shows_status() {
            session.relock();
        }
        if let Some(request) = &mut request {
            request.stamp(session.epoch);
        }
        let tickets = match &request {
            Some(request) if request.ticketed() => tickets.next(),
            _ => tickets,
        };
        let model = Self {
            backup_needed,
            battery,
            fused,
            fw,
            last_peers,
            last_synced_at,
            network,
            phase,
            preferences,
            rates,
            support_email,
            sweep_configured,
            tickets,
            time_zone,
            session,
        };
        (model, request)
    }

    /// Takes a scanned QR payload when a camera screen is open: a payment's is sent to be
    /// parsed, setup's is read here (spec 02).
    #[must_use]
    #[expect(
        clippy::too_many_lines,
        reason = "one arm per screen that takes a scan"
    )]
    pub fn scanned(self, raw: ScanText, now: Time) -> (Self, Option<Request>) {
        let Self {
            backup_needed,
            battery,
            fused,
            fw,
            last_peers,
            last_synced_at,
            network,
            phase,
            preferences,
            rates,
            support_email,
            sweep_configured,
            tickets,
            time_zone,
            session,
        } = self;
        match phase {
            Phase::Running {
                age,
                readings,
                screen:
                    Screen::Pay {
                        pay: PayScreen::Camera { .. },
                        kept,
                    },
            } => {
                let ticket = tickets;
                let request = Request::ParseInvoice {
                    epoch: session.epoch,
                    raw,
                    ticket,
                };
                let phase = Phase::Running {
                    age,
                    readings,
                    screen: Screen::Pay {
                        pay: PayScreen::Parsing {
                            asked: now,
                            origin: crate::pay::ParseOrigin::Camera,
                            spinner: Spinner::at(now),
                            ticket,
                        },
                        kept,
                    },
                };
                (
                    Self {
                        backup_needed,
                        battery,
                        fused,
                        fw,
                        last_peers,
                        last_synced_at,
                        network,
                        phase,
                        preferences,
                        rates,
                        support_email,
                        sweep_configured,
                        tickets: tickets.next(),
                        time_zone,
                        session,
                    },
                    Some(request),
                )
            }
            Phase::Running {
                age,
                readings,
                screen: Screen::Setup { mut setup, kept },
            } => {
                setup.read_qr(raw.as_str());
                let phase = Phase::Running {
                    age,
                    readings,
                    screen: Screen::Setup { setup, kept },
                };
                (
                    Self {
                        backup_needed,
                        battery,
                        fused,
                        fw,
                        last_peers,
                        last_synced_at,
                        network,
                        phase,
                        preferences,
                        rates,
                        support_email,
                        sweep_configured,
                        tickets,
                        time_zone,
                        session,
                    },
                    None,
                )
            }
            Phase::Running {
                age,
                readings,
                screen: Screen::Sweep { sweep, kept },
            } => {
                let (sweep, mut request) = (*sweep).scanned(&raw, now, tickets);
                if let Some(request) = &mut request {
                    request.stamp(session.epoch);
                }
                let tickets = match &request {
                    Some(request) if request.ticketed() => tickets.next(),
                    _ => tickets,
                };
                let phase = Phase::Running {
                    age,
                    readings,
                    screen: Screen::Sweep {
                        kept,
                        sweep: Box::new(sweep),
                    },
                };
                (
                    Self {
                        backup_needed,
                        battery,
                        fused,
                        fw,
                        last_peers,
                        last_synced_at,
                        network,
                        phase,
                        preferences,
                        rates,
                        support_email,
                        sweep_configured,
                        tickets,
                        time_zone,
                        session,
                    },
                    request,
                )
            }
            Phase::Setup(mut setup) => {
                setup.read_qr(raw.as_str());
                (
                    Self {
                        backup_needed,
                        battery,
                        fused,
                        fw,
                        last_peers,
                        last_synced_at,
                        network,
                        phase: Phase::Setup(setup),
                        preferences,
                        rates,
                        support_email,
                        sweep_configured,
                        tickets,
                        time_zone,
                        session,
                    },
                    None,
                )
            }
            phase => (
                Self {
                    backup_needed,
                    battery,
                    fused,
                    fw,
                    last_peers,
                    last_synced_at,
                    network,
                    phase,
                    preferences,
                    rates,
                    support_email,
                    sweep_configured,
                    tickets,
                    time_zone,
                    session,
                },
                None,
            ),
        }
    }

    /// Moves an open camera screen to its failure when the camera layer reports `error`.
    #[must_use]
    pub fn camera_failed(self, error: CameraError) -> Self {
        let Self {
            backup_needed,
            battery,
            fused,
            fw,
            last_peers,
            last_synced_at,
            network,
            phase,
            preferences,
            rates,
            support_email,
            sweep_configured,
            tickets,
            time_zone,
            session,
        } = self;
        let phase = match phase {
            Phase::Running {
                age,
                readings,
                screen:
                    Screen::Pay {
                        pay: PayScreen::Camera { .. },
                        kept,
                    },
            } => Phase::Running {
                age,
                readings,
                screen: Screen::Pay {
                    pay: PayScreen::CameraFailed {
                        reason: CameraFail::Hardware(error),
                    },
                    kept,
                },
            },
            Phase::Running {
                age,
                readings,
                screen: Screen::Setup { mut setup, kept },
            } => {
                setup.camera_failed(error);
                Phase::Running {
                    age,
                    readings,
                    screen: Screen::Setup { setup, kept },
                }
            }
            Phase::Running {
                age,
                readings,
                screen: Screen::Sweep { sweep, kept },
            } => Phase::Running {
                age,
                readings,
                screen: Screen::Sweep {
                    kept,
                    sweep: Box::new((*sweep).camera_failed(error)),
                },
            },
            Phase::Setup(mut setup) => {
                setup.camera_failed(error);
                Phase::Setup(setup)
            }
            phase => phase,
        };
        Self {
            backup_needed,
            battery,
            fused,
            fw,
            last_peers,
            last_synced_at,
            network,
            phase,
            preferences,
            rates,
            support_email,
            sweep_configured,
            tickets,
            time_zone,
            session,
        }
    }

    /// The model once the backer answers at `now`: an address shown if the receive screen is
    /// waiting for it, else kept for its next visit; an invoice's shown where its ticket waits,
    /// until [`INVOICE_WITHIN`] after the request, and how it ended where it shows or has lapsed;
    /// setup's and seed setup's where they wait, until
    /// [`ANSWER_WITHIN`], and the update's until [`RESTART_WITHIN`]. Any other answer changes nothing, but a seed or a refusal to create still
    /// shows after the give-up (spec 03, Generating).
    #[must_use]
    #[expect(clippy::too_many_lines, reason = "one arm per answer a phase takes")]
    pub fn answered(self, answer: Answer, now: Time) -> (Self, Option<Request>) {
        let Self {
            backup_needed,
            battery,
            fused,
            fw,
            last_peers,
            last_synced_at,
            network,
            phase,
            preferences,
            rates,
            support_email,
            sweep_configured,
            tickets,
            time_zone,
            mut session,
        } = self;
        let mut request = None;
        // Stored is stored, whatever screen the answer finds.
        let backup_needed = backup_needed
            && !matches!(
                answer,
                Answer::BackupConfirmed(Ok(()) | Err(NoBackup::Acknowledged))
                    | Answer::SeedForBackup(Err(NoBackup::Acknowledged))
            );
        let preferences = match &answer {
            Answer::Saved(Ok(saved)) => preferences.with(*saved),
            _ => preferences,
        };
        let sweep_configured = match &answer {
            Answer::SweepChanged {
                outcome: Ok(changed),
                ..
            } => !matches!(changed.config, SweepConfig::Off),
            Answer::SweepState {
                outcome: Ok(config),
                ..
            } => !matches!(config, SweepConfig::Off),
            _ => sweep_configured,
        };
        let phase = match (answer, phase) {
            (
                Answer::PinVerified { outcome, ticket },
                Phase::Halted {
                    code,
                    error: halt,
                    on,
                    restart: Restart::PinUnlock { behind, mut unlock },
                },
            ) => {
                let restart = if unlock.answered(outcome, ticket, now, &mut session) {
                    let (restart, asked) = Restart::unlocked(behind, now);
                    request = asked;
                    restart
                } else {
                    Restart::PinUnlock { behind, unlock }
                };
                Phase::Halted {
                    code,
                    error: halt,
                    on,
                    restart,
                }
            }
            // A match waits on its spinner for the report that carries the words.
            (Answer::PinVerified { outcome, ticket }, Phase::SeedLocked(mut unlock)) => {
                unlock.answered(outcome, ticket, now, &mut session);
                Phase::SeedLocked(unlock)
            }
            (Answer::PinVerified { outcome, ticket }, Phase::SetupLocked(mut gate)) => {
                request = gate.verified(outcome, ticket, now, &mut session, tickets);
                Phase::SetupLocked(gate)
            }
            (
                Answer::Recovery(error),
                Phase::Halted {
                    code,
                    error: halt,
                    on,
                    restart: Restart::Recovering { recovery, state },
                },
            ) => Phase::Halted {
                code,
                error: halt,
                on,
                restart: Restart::Recovering {
                    recovery,
                    state: state.answered(error, now),
                },
            },
            (
                Answer::Setup(error),
                Phase::Halted {
                    code,
                    error: halt,
                    on,
                    restart: Restart::Setup(Joining::Asking { since, .. }),
                },
            ) if waiting(since, now) => Phase::Halted {
                code,
                error: halt,
                on,
                restart: Restart::Setup(Joining::Failed { error }),
            },
            (Answer::SetupUnlocked { outcome, ticket }, Phase::SetupLocked(mut gate)) => {
                match gate.unlocked(outcome, ticket, now, &mut session) {
                    Some(unlocked) => Phase::Setup(Setup::opened(unlocked.scan, unlocked.filled)),
                    None => Phase::SetupLocked(gate),
                }
            }
            (
                Answer::Update(error),
                Phase::Halted {
                    code,
                    error: halt,
                    on,
                    restart: Restart::Update(update),
                },
            ) => Phase::Halted {
                code,
                error: halt,
                on,
                restart: Restart::Update(update.answered(error, now)),
            },
            (answer, Phase::Onboarding(onboarding)) => {
                Phase::Onboarding(Box::new(onboarding.answered(answer, now)))
            }
            (
                answer,
                Phase::Running {
                    age,
                    readings,
                    screen,
                },
            ) => {
                let local = LocalRate::opened(preferences, &rates, now);
                let (screen, asked) = screen.answered(answer, now, tickets, &mut session, local);
                request = asked;
                Phase::Running {
                    age,
                    readings,
                    screen,
                }
            }
            (answer, Phase::Seed(seed)) => Phase::Seed(seed.took(answer, now)),
            (answer, Phase::Setup(setup)) => Phase::Setup(setup.took(answer, now)),
            (Answer::Saved(Err(error)), Phase::Welcome(_)) => Phase::Welcome(Some(error)),
            (_, phase) => phase,
        };
        if let Some(request) = &mut request {
            request.stamp(session.epoch);
        }
        let tickets = match &request {
            Some(request) if request.ticketed() => tickets.next(),
            _ => tickets,
        };
        let model = Self {
            backup_needed,
            battery,
            fused,
            fw,
            last_peers,
            last_synced_at,
            network,
            phase,
            preferences,
            rates,
            support_email,
            sweep_configured,
            tickets,
            time_zone,
            session,
        };
        (model, request)
    }

    /// The model after `report` at `now`. A running report keeps the running screen, a setup
    /// report the setup screen, a seed report the seed screens, and a halted report the halted
    /// screen's request; any other leaves them.
    #[must_use]
    pub fn reported(mut self, report: Report, now: Time) -> Self {
        let (was_prompting, was) = (self.phase.prompts(), self.phase.locks_on_entry());
        match &report {
            Report::Running(readings) => {
                self.last_peers = Some(u8::try_from(readings.peers).unwrap_or(u8::MAX));
                self.last_synced_at = readings.synced;
            }
            Report::Starting(_) => {
                self.last_peers = None;
                self.last_synced_at = None;
            }
            Report::Halted { .. }
            | Report::Onboarding(_)
            | Report::Seed { .. }
            | Report::SeedLocked
            | Report::Setup { .. }
            | Report::SetupLocked
            | Report::Welcome => {}
        }
        let session = &self.session;
        let phase = match (self.phase, report) {
            (Phase::Halted { restart, .. }, Report::Halted { code, error, on }) => Phase::Halted {
                code,
                error,
                on,
                restart: restart.after(on),
            },
            (Phase::Onboarding(onboarding), Report::Onboarding(step))
                if onboarding.step() == step =>
            {
                Phase::Onboarding(onboarding)
            }
            (Phase::Running { screen, .. }, report) => {
                Phase::after(report, now, Some(screen), session)
            }
            (Phase::Seed(seed), Report::Seed { .. }) => Phase::Seed(seed),
            (Phase::SeedLocked(unlock), Report::SeedLocked) => Phase::SeedLocked(unlock),
            // Setup entered through the PIN is still what the boot waits on.
            (Phase::Setup(setup), Report::Setup { .. } | Report::SetupLocked) => {
                Phase::Setup(setup)
            }
            (Phase::SetupLocked(gate), Report::SetupLocked) => Phase::SetupLocked(gate),
            (Phase::Welcome(error), Report::Welcome) => Phase::Welcome(error),
            (
                Phase::Halted { .. }
                | Phase::Onboarding(_)
                | Phase::Seed(_)
                | Phase::SeedLocked(_)
                | Phase::Setup(_)
                | Phase::SetupLocked(_)
                | Phase::Starting { .. }
                | Phase::Welcome(_),
                report,
            ) => Phase::after(report, now, None, session),
        };
        let entered = phase.locks_on_entry().filter(|&place| was != Some(place));
        if entered.is_some() || (was_prompting && !phase.prompts()) {
            self.session.relock();
        }
        Self { phase, ..self }
    }

    /// The model at `now`: the sync age in whole minutes then, a waiting screen's spinner on its
    /// step then, an invoice's code hidden from its stated expiry, and an address request
    /// unanswered for [`ANSWER_WITHIN`], or an invoice request for [`INVOICE_WITHIN`], given up on.
    #[must_use]
    pub fn ticked(mut self, now: Time) -> Self {
        let session = &mut self.session;
        let phase = match self.phase {
            Phase::Halted {
                code,
                error,
                on,
                restart,
            } => Phase::Halted {
                code,
                error,
                on,
                restart: restart.ticked(now, session),
            },
            Phase::Onboarding(onboarding) => Phase::Onboarding(Box::new(onboarding.ticked(now))),
            Phase::Running {
                readings, screen, ..
            } => Phase::Running {
                age: Synced::at(readings.synced, now),
                readings,
                screen: screen.ticked(now, session),
            },
            Phase::Seed(seed) => Phase::Seed(seed.ticked(now)),
            Phase::SeedLocked(mut unlock) => {
                unlock.ticked(now, session);
                Phase::SeedLocked(unlock)
            }
            Phase::Setup(setup) => Phase::Setup(setup.ticked(now)),
            Phase::SetupLocked(mut gate) => {
                gate.ticked(now, session);
                Phase::SetupLocked(gate)
            }
            Phase::Starting { step, .. } => Phase::Starting {
                spinner: Spinner::at(now),
                step,
            },
            welcome @ Phase::Welcome(_) => welcome,
        };
        Self { phase, ..self }
    }

    /// Whether the current screen draws the `Send` button (and its PIN padlock when guarded).
    const fn shows_send(&self) -> bool {
        matches!(
            (&self.phase, self.preferences.mode),
            (
                Phase::Running {
                    screen: Screen::Status(_),
                    ..
                },
                DeviceMode::Personal,
            ) | (
                Phase::Running {
                    screen: Screen::Settings(_),
                    ..
                },
                DeviceMode::Merchant,
            )
        )
    }

    /// Whether `self` and `other` draw the same pixels, ignoring unrendered running state.
    #[must_use]
    pub fn same_shown(&self, other: &Self) -> bool {
        if self.backup_needed != other.backup_needed
            || self.battery != other.battery
            || self.session.mandatory != other.session.mandatory
            || (self.shows_send() && self.session.guards() != other.session.guards())
            || (self.phase.shows_speed_up() && self.session.gated() != other.session.gated())
            || self.network != other.network
            || self.preferences != other.preferences
            || self.support_email != other.support_email
            || self.sweep_configured != other.sweep_configured
            || self.time_zone != other.time_zone
        {
            return false;
        }
        match (&self.phase, &other.phase) {
            (
                Phase::Running {
                    age: left_age,
                    readings:
                        Readings {
                            held: left_held,
                            offline: left_offline,
                            peers: left_peers,
                            pending: left_pending,
                            routing_paused: left_routing_paused,
                            spendable: left_spendable,
                            synced: _,
                            uncounted: left_uncounted,
                        },
                    screen: Screen::Status(_),
                },
                Phase::Running {
                    age: right_age,
                    readings:
                        Readings {
                            held: right_held,
                            offline: right_offline,
                            peers: right_peers,
                            pending: right_pending,
                            routing_paused: right_routing_paused,
                            spendable: right_spendable,
                            synced: _,
                            uncounted: right_uncounted,
                        },
                    screen: Screen::Status(_),
                },
            ) => {
                left_age == right_age
                    && left_held == right_held
                    && left_offline == right_offline
                    && left_peers == right_peers
                    && left_pending == right_pending
                    && left_routing_paused == right_routing_paused
                    && left_spendable == right_spendable
                    && left_uncounted == right_uncounted
            }
            (Phase::Running { screen: left, .. }, Phase::Running { screen: right, .. }) => {
                left.same_shown(right)
            }
            (left, right) => left == right,
        }
    }
}

impl Model {
    /// Whether the screen showing takes the camera's preview.
    #[must_use]
    pub const fn is_camera_open(&self) -> bool {
        match &self.phase {
            Phase::Running {
                screen: Screen::Pay { pay, .. },
                ..
            } => pay.is_camera_open(),
            Phase::Running {
                screen: Screen::Setup { setup, .. },
                ..
            }
            | Phase::Setup(setup) => setup.is_camera_open(),
            Phase::Running {
                screen: Screen::Sweep { sweep, .. },
                ..
            } => sweep.is_camera(),
            Phase::Halted { .. }
            | Phase::Onboarding(_)
            | Phase::Running { .. }
            | Phase::Seed(_)
            | Phase::SeedLocked(_)
            | Phase::SetupLocked(_)
            | Phase::Starting { .. }
            | Phase::Welcome(_) => false,
        }
    }

    /// The spinner's centre and steps, if `next` draws as `self` does but for the spinner's step.
    #[inline(never)]
    pub(crate) fn spinner_only_change(&self, next: &Self) -> Option<(Point, Spinner, Spinner)> {
        let mut probe = next.clone();
        let (_, &mut to) = probe.spinner_mut()?;
        let mut stepped = self.clone();
        let (centre, spinner) = stepped.spinner_mut()?;
        let from = core::mem::replace(spinner, to);
        (from != to && stepped.same_shown(next)).then_some((centre, from, to))
    }

    /// The centre and step of the spinner the screen draws, if it draws one.
    fn spinner_mut(&mut self) -> Option<(Point, &mut Spinner)> {
        match &mut self.phase {
            Phase::Halted { restart, .. } => match restart {
                Restart::Confirming { .. }
                | Restart::Idle
                | Restart::Setup(Joining::Failed { .. } | Joining::Unanswered)
                | Restart::Support { .. } => None,
                Restart::PinUnlock { unlock, .. } => unlock.spinner_mut(),
                Restart::Recovering { state, .. } => state.spinner_mut(),
                Restart::Setup(Joining::Asking { spinner, .. }) => Some((status::SPINNER, spinner)),
                Restart::Update(update) => update.spinner_mut(),
            },
            Phase::Onboarding(onboarding) => onboarding.spinner_mut(),
            Phase::Running { screen, .. } => match screen {
                Screen::Activity { activity, .. } => activity.spinner_mut(),
                Screen::Amount { .. }
                | Screen::More(_)
                | Screen::Settings(_)
                | Screen::Status(_)
                | Screen::Support { .. }
                | Screen::TimeZone { .. }
                | Screen::Why { .. } => None,
                Screen::Bump { bump, .. } => bump.spinner_mut(),
                Screen::Sweep { sweep, .. } => sweep.spinner_mut(),
                Screen::Choosing { choosing, .. } => choosing.spinner_mut(),
                Screen::Invoice { invoicing, .. } => match invoicing {
                    Invoicing::Asking { spinner, .. } => Some((receive::SPINNER, spinner)),
                    Invoicing::Expired
                    | Invoicing::Failed { .. }
                    | Invoicing::Lapsed { .. }
                    | Invoicing::Received { .. }
                    | Invoicing::Shown { .. }
                    | Invoicing::Unanswered
                    | Invoicing::Unwatched { .. } => None,
                },
                Screen::Pay { pay, .. } => pay.spinner_mut(),
                Screen::Pin { pin, .. } => pin.spinner_mut(),
                Screen::Receive { receive, .. } => match receive {
                    Receive::Address(_) | Receive::Failed { .. } | Receive::Unanswered => None,
                    Receive::Asking { spinner, .. } => Some((receive::SPINNER, spinner)),
                },
                Screen::SeedBackup { reveal, .. } => reveal.spinner_mut(),
                Screen::Setup { setup, .. } => setup.spinner_mut(),
                Screen::Update { update, .. } => update.spinner_mut(),
            },
            Phase::Seed(seed) => seed.spinner_mut(),
            Phase::SeedLocked(unlock) => unlock.spinner_mut(),
            Phase::Setup(setup) => setup.spinner_mut(),
            Phase::SetupLocked(gate) => gate.spinner_mut(),
            Phase::Starting { spinner, .. } => Some((status::SPINNER, spinner)),
            Phase::Welcome(_) => None,
        }
    }
}

/// Time since the Unix epoch, as the shell's clock reads it.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Time(pub Duration);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Network {
    Mutinynet,
    Regtest,
}

impl Network {
    /// Its segwit addresses' human-readable part (spec 01, External evidence).
    pub const fn hrp(self) -> Hrp {
        match self {
            Self::Mutinynet => hrp::TB,
            Self::Regtest => hrp::BCRT,
        }
    }

    /// Its invoices' prefix, per BOLT 11 (spec 01, External evidence).
    #[must_use]
    pub const fn invoice_prefix(self) -> &'static str {
        match self {
            Self::Mutinynet => "lntbs",
            Self::Regtest => "lnbcrt",
        }
    }
}

impl fmt::Display for Network {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Mutinynet => "mutinynet",
            Self::Regtest => "regtest",
        })
    }
}

/// Where the node is in its life.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Phase {
    /// The node returned this error and stopped: what it halted on, which decides the halted
    /// screen's buttons, the closed diagnostic code, and the screen's last request and how it went.
    Halted {
        code: DiagnosticCode,
        error: String,
        on: Halt,
        restart: Restart,
    },
    /// The boot waits on a step of a shop till's onboarding.
    Onboarding(Box<Onboarding>),
    Running {
        /// How long ago the wallet synced, at the last tick or report.
        age: Synced,
        readings: Readings,
        screen: Screen,
    },
    /// The boot waits on seed setup (spec 03).
    Seed(Seed),
    /// The boot waits on the owner PIN before the words of a seed whose backup is owed
    /// (spec 03).
    SeedLocked(Box<PinUnlock>),
    /// The boot waits on setup (spec 02).
    Setup(Setup),
    /// The boot waits on setup behind the owner PIN (spec 07).
    SetupLocked(Box<SetupGate>),
    /// The boot step under way, and the spinner while it is.
    Starting { spinner: Spinner, step: Step },
    /// The boot waits for a mode to be chosen (spec 03), and why the last choice was not stored,
    /// if it was not.
    Welcome(Option<NoSave>),
}

/// Non-asking, non-unlocking halted state preserved while the Support QR modal is open.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HaltedReturn {
    Confirming {
        recovery: Recovery,
    },
    Idle,
    Recovering {
        recovery: Recovery,
        state: Recovering,
    },
    Setup(Joining),
    Update(Updating),
}

fn behind_offered(behind: Behind, on: Halt) -> bool {
    match behind {
        Behind::Recovery(recovery) => on.recovery() == Some(recovery),
        Behind::Wifi => Wifi::from(on) == Wifi::Offered,
    }
}

impl HaltedReturn {
    fn after(self, on: Halt) -> Self {
        let kept = match &self {
            Self::Confirming { recovery } | Self::Recovering { recovery, .. } => {
                behind_offered(Behind::Recovery(*recovery), on)
            }
            Self::Idle | Self::Update(_) => true,
            Self::Setup(_) => behind_offered(Behind::Wifi, on),
        };
        if kept { self } else { Self::Idle }
    }

    fn restore(self, now: Time) -> Restart {
        match self {
            Self::Confirming { recovery } => Restart::Confirming {
                recovery,
                entered_at: now,
                ready: false,
            },
            Self::Idle => Restart::Idle,
            Self::Recovering { recovery, state } => Restart::Recovering { recovery, state },
            Self::Setup(joining) => Restart::Setup(joining),
            Self::Update(update) => Restart::Update(update),
        }
    }
}

/// What the halted screen is doing: its last request, for setup at the next boot, a recovery or
/// the updater, and how it went.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Restart {
    /// A recovery's warning, its button live once [`crate::pay::CONFIRM_GUARD`] has passed (spec 01).
    Confirming {
        recovery: Recovery,
        entered_at: Time,
        ready: bool,
    },
    /// Nothing asked since the halt.
    Idle,
    /// Wi-Fi or a recovery tapped with a PIN set, which is asked for first (spec 07).
    PinUnlock {
        behind: Behind,
        unlock: Box<PinUnlock>,
    },
    /// A confirmed recovery asked for (spec 00).
    Recovering {
        recovery: Recovery,
        state: Recovering,
    },
    /// Setup asked for from a screen that showed Wi-Fi (spec 02).
    Setup(Joining),
    /// Offline diagnostic Support QR modal (spec 01).
    Support {
        back_to: Box<HaltedReturn>,
        snapshot: Box<DiagnosticSnapshot>,
    },
    /// The updater asked for (spec 04).
    Update(Updating),
}

impl Restart {
    /// After another halt report: a request for the updater is kept, `Support` filters its
    /// return target against the new halt, and any other state is kept only where `on` still
    /// offers it.
    fn after(self, on: Halt) -> Self {
        match self {
            Self::Confirming { recovery, .. } | Self::Recovering { recovery, .. }
                if !behind_offered(Behind::Recovery(recovery), on) =>
            {
                Self::Idle
            }
            Self::PinUnlock { behind, .. } if !behind_offered(behind, on) => Self::Idle,
            Self::Setup(_) if !behind_offered(Behind::Wifi, on) => Self::Idle,
            Self::Support { back_to, snapshot } => Self::Support {
                back_to: Box::new(back_to.after(on)),
                snapshot,
            },
            kept => kept,
        }
    }

    /// The halted screen after a tap on `target`, and the request it makes, if any.
    #[inline(never)]
    fn tapped(
        self,
        on: Halt,
        target: Target,
        now: Time,
        ticket: Ticket,
        session: &mut PinSession,
    ) -> (Self, Option<Request>) {
        match (target, self) {
            (Target::Button(Button::Back), Self::Support { back_to, .. }) => {
                (back_to.restore(now), None)
            }
            (Target::Button(Button::Update), restart) if restart.resting() => {
                let request = Request::Update {
                    epoch: PinEpoch::default(),
                };
                (Self::Update(Updating::asked(now)), Some(request))
            }
            (Target::Button(Button::Wifi), restart)
                if restart.resting() && Wifi::from(on) == Wifi::Offered =>
            {
                Self::guarded(Behind::Wifi, now, session)
            }
            (Target::Button(button), restart) if restart.resting() => {
                match on
                    .recovery()
                    .filter(|recovery| recovery.opened_by() == button)
                {
                    Some(recovery) => Self::guarded(Behind::Recovery(recovery), now, session),
                    None => (restart, None),
                }
            }
            (Target::Button(Button::Cancel), Self::Confirming { .. }) => {
                session.relock();
                (Self::Idle, None)
            }
            (
                Target::Button(button),
                Self::Confirming {
                    recovery,
                    entered_at,
                    ready: true,
                },
            ) if button == recovery.confirmed_by() && guard_elapsed(entered_at, now) => {
                let asking = Self::Recovering {
                    recovery,
                    state: Recovering::asked(now),
                };
                (asking, Some(recovery.request()))
            }
            (target, Self::PinUnlock { behind, unlock }) => {
                halted_prompt_tapped(behind, unlock, target, now, ticket, session)
            }
            (_, restart) => (restart, None),
        }
    }

    /// The halted screen at `now`: a warning past its guard, or a wait on its spinner's step or
    /// given up on.
    #[inline(never)]
    fn ticked(self, now: Time, session: &mut PinSession) -> Self {
        match self {
            Self::Confirming {
                recovery,
                entered_at,
                ready,
            } => Self::Confirming {
                recovery,
                entered_at,
                ready: ready || guard_elapsed(entered_at, now),
            },
            Self::Idle => Self::Idle,
            Self::PinUnlock { behind, mut unlock } => {
                unlock.ticked(now, session);
                Self::PinUnlock { behind, unlock }
            }
            Self::Recovering { recovery, state } => Self::Recovering {
                recovery,
                state: state.ticked(now),
            },
            Self::Setup(Joining::Asking { since, .. }) => Self::Setup(if waiting(since, now) {
                Joining::Asking {
                    since,
                    spinner: Spinner::at(now),
                }
            } else {
                Joining::Unanswered
            }),
            Self::Setup(joining @ (Joining::Failed { .. } | Joining::Unanswered)) => {
                Self::Setup(joining)
            }
            support @ Self::Support { .. } => support,
            Self::Update(update) => Self::Update(update.ticked(now)),
        }
    }

    /// Whether a request waits for its answer, which hides the screen's buttons.
    pub(crate) const fn asking(&self) -> bool {
        match self {
            Self::Confirming { .. }
            | Self::Idle
            | Self::PinUnlock { .. }
            | Self::Support { .. } => false,
            Self::Recovering { state, .. } => state.asking(),
            Self::Setup(joining) => matches!(joining, Joining::Asking { .. }),
            Self::Update(update) => update.asking(),
        }
    }

    /// Whether a lock ends what shows: the PIN prompt, or a warning it let through.
    const fn gated(&self) -> bool {
        matches!(self, Self::Confirming { .. } | Self::PinUnlock { .. })
    }

    /// Whether the halt's own buttons show, which take a new request.
    const fn resting(&self) -> bool {
        match self {
            Self::Confirming { .. } | Self::PinUnlock { .. } | Self::Support { .. } => false,
            Self::Idle => true,
            Self::Recovering { state, .. } => !state.asking(),
            Self::Setup(joining) => !matches!(joining, Joining::Asking { .. }),
            Self::Update(update) => !update.asking(),
        }
    }

    /// Whether the top-right `Support` pill shows on this halted state when a support email is set.
    pub(crate) const fn shows_support(&self) -> bool {
        self.resting() || matches!(self, Self::Confirming { .. })
    }

    /// Captures the prior state for `Back` when opening `Support` from a `shows_support()` state.
    fn into_return(self) -> HaltedReturn {
        match self {
            Self::Confirming { recovery, .. } => HaltedReturn::Confirming { recovery },
            Self::Idle | Self::PinUnlock { .. } | Self::Support { .. } => HaltedReturn::Idle,
            Self::Recovering { recovery, state } => HaltedReturn::Recovering { recovery, state },
            Self::Setup(joining) => HaltedReturn::Setup(joining),
            Self::Update(update) => HaltedReturn::Update(update),
        }
    }

    /// Whether a PIN prompt shows in place of the halted screen's buttons.
    const fn prompting(&self) -> bool {
        matches!(self, Self::PinUnlock { .. })
    }

    /// Whether a PIN check is out.
    pub(crate) fn checking(&self) -> bool {
        matches!(self, Self::PinUnlock { unlock, .. } if unlock.checking())
    }

    /// The halted screen once Wi-Fi or a recovery is tapped: the PIN prompt where one is needed.
    #[inline(never)]
    fn guarded(behind: Behind, now: Time, session: &PinSession) -> (Self, Option<Request>) {
        if session.gated() {
            let unlock = Box::new(PinUnlock::new(session));
            return (Self::PinUnlock { behind, unlock }, None);
        }
        Self::unlocked(behind, now)
    }

    /// Past the PIN: setup asked for, or the recovery's warning.
    #[inline(never)]
    fn unlocked(behind: Behind, now: Time) -> (Self, Option<Request>) {
        match behind {
            Behind::Recovery(recovery) => {
                let warning = Self::Confirming {
                    recovery,
                    entered_at: now,
                    ready: false,
                };
                (warning, None)
            }
            Behind::Wifi => {
                let asking = Self::Setup(Joining::Asking {
                    since: now,
                    spinner: Spinner::at(now),
                });
                let request = Request::Setup {
                    epoch: PinEpoch::default(),
                };
                (asking, Some(request))
            }
        }
    }
}

/// Whether the halted screen shows Wi-Fi beside Update.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Wifi {
    Offered,
    /// No Wi-Fi button, so no request for setup (specs 02, 03 and 04).
    Withheld,
}

impl From<Halt> for Wifi {
    fn from(on: Halt) -> Self {
        match on {
            Halt::Config | Halt::Floor | Halt::Freshness | Halt::Seed => Self::Withheld,
            Halt::LeaseHeld { .. } | Halt::Other | Halt::StoreNotFound => Self::Offered,
        }
    }
}

/// What the screen showing holds that a lock ends.
#[derive(Clone, Copy)]
enum Opened {
    /// What the PIN opened, or asks for.
    Gated,
    Open,
    /// The seed's words, on the running board.
    Words,
}

impl Phase {
    const fn opened(&self) -> Opened {
        match self {
            Self::Halted { restart, .. } => match restart {
                Restart::Support { back_to, .. }
                    if matches!(**back_to, HaltedReturn::Confirming { .. }) =>
                {
                    Opened::Gated
                }
                restart if restart.gated() => Opened::Gated,
                _ => Opened::Open,
            },
            Self::Running { screen, .. } => match screen {
                Screen::Activity { .. }
                | Screen::Amount { .. }
                | Screen::Invoice { .. }
                | Screen::More(_)
                | Screen::Receive { .. }
                | Screen::Settings(_)
                | Screen::Status(_)
                | Screen::Support { .. }
                | Screen::TimeZone { .. }
                | Screen::Why { .. } => Opened::Open,
                Screen::Bump { .. }
                | Screen::Choosing { .. }
                | Screen::Pay { .. }
                | Screen::Pin { .. }
                | Screen::Setup { .. }
                | Screen::Sweep { .. }
                | Screen::Update { .. } => Opened::Gated,
                Screen::SeedBackup { .. } => Opened::Words,
            },
            Self::Onboarding(_) | Self::Seed(_) | Self::Starting { .. } | Self::Welcome(_) => {
                Opened::Open
            }
            Self::SeedLocked(_) | Self::Setup(_) | Self::SetupLocked(_) => Opened::Gated,
        }
    }

    /// Whether a PIN screen or prompt shows.
    const fn prompts(&self) -> bool {
        match self {
            Self::Halted { restart, .. } => restart.prompting(),
            Self::Running { screen, .. } => matches!(screen, Screen::Pin { .. }),
            Self::Onboarding(_)
            | Self::Seed(_)
            | Self::Setup(_)
            | Self::Starting { .. }
            | Self::Welcome(_) => false,
            Self::SeedLocked(_) | Self::SetupLocked(_) => true,
        }
    }

    /// Which of the places that lock on being entered this is, if any.
    fn locks_on_entry(&self) -> Option<Locking> {
        match self {
            Self::Halted { .. } => Some(Locking::Halted),
            Self::Onboarding(_) => Some(Locking::Onboarding),
            Self::Running { .. } => self.shows_status().then_some(Locking::Status),
            Self::Seed(_) => Some(Locking::Seed),
            Self::SeedLocked(_) => Some(Locking::SeedLocked),
            Self::Setup(_) => None,
            Self::SetupLocked(_) => Some(Locking::SetupLocked),
            Self::Starting { .. } => Some(Locking::Starting),
            Self::Welcome(_) => Some(Locking::Welcome),
        }
    }

    /// Whether the status screen shows, which locks.
    const fn shows_status(&self) -> bool {
        matches!(
            self,
            Self::Running {
                screen: Screen::Status(_),
                ..
            }
        )
    }

    /// Whether a bumpable Activity Detail screen shows, which draws a padlock when gated.
    fn shows_speed_up(&self) -> bool {
        matches!(
            self,
            Self::Running {
                screen: Screen::Activity { activity, .. },
                ..
            } if activity.detail_bumpable()
        )
    }

    /// The phase `report` at `now` gives, a running one on `screen` if one was showing.
    fn after(report: Report, now: Time, screen: Option<Screen>, session: &PinSession) -> Self {
        match report {
            Report::Halted { code, error, on } => Self::Halted {
                code,
                error,
                on,
                restart: Restart::Idle,
            },
            Report::Onboarding(step) => Self::Onboarding(Box::new(step.into())),
            Report::Running(readings) => Self::Running {
                age: Synced::at(readings.synced, now),
                readings,
                screen: screen.unwrap_or(Screen::Status(Kept::Nothing)),
            },
            Report::Seed { backup } => Self::Seed(backup.map_or(Seed::Start(None), |entropy| {
                Seed::Backup(Backup::new(entropy))
            })),
            Report::SeedLocked => Self::SeedLocked(Box::new(PinUnlock::new(session))),
            Report::Setup { back, filled, scan } => Self::Setup(Setup {
                back,
                ..Setup::opened(scan, filled)
            }),
            Report::SetupLocked => Self::SetupLocked(Box::new(SetupGate::new(session))),
            Report::Starting(step) => Self::Starting {
                spinner: Spinner::at(now),
                step,
            },
            Report::Welcome => Self::Welcome(None),
        }
    }

    /// The phase after a tap on `target`, and the request it makes, if any. Each phase's handling
    /// is a function of its own, so that none of their locals share a frame (`just frames`).
    #[inline(never)]
    #[expect(
        clippy::too_many_arguments,
        reason = "the model's fields a tap reads, borrowed apart"
    )]
    fn tapped(
        self,
        target: Target,
        now: Time,
        tickets: Ticket,
        time_zone: &mut TzOffset,
        session: &mut PinSession,
        local: LocalRate,
        mode: DeviceMode,
        sweep_configured: bool,
    ) -> (Self, Option<Request>) {
        match self {
            Self::Halted {
                code,
                error,
                on,
                restart,
            } => {
                let (restart, request) = restart.tapped(on, target, now, tickets, session);
                (
                    Self::Halted {
                        code,
                        error,
                        on,
                        restart,
                    },
                    request,
                )
            }
            Self::Onboarding(onboarding) => {
                let (onboarding, request) =
                    onboarding.tapped(target, now, tickets, session.mandatory);
                (Self::Onboarding(Box::new(onboarding)), request)
            }
            Self::Running {
                age,
                readings,
                screen,
            } => {
                let (screen, request) = match target {
                    Target::Button(button @ (Button::Save | Button::TimeZone)) => {
                        screen.zone_tapped(button, now, time_zone)
                    }
                    target => {
                        screen.tapped(target, now, tickets, session, local, mode, sweep_configured)
                    }
                };
                let phase = Self::Running {
                    age,
                    readings,
                    screen,
                };
                (phase, request)
            }
            Self::Seed(seed) => {
                let (seed, request) = seed.tapped(target, now);
                (Self::Seed(seed), request)
            }
            Self::SeedLocked(mut unlock) => {
                let request = match target {
                    Target::Key(key) => unlock.pressed(key, session, now, tickets),
                    _ => None,
                };
                (Self::SeedLocked(unlock), request)
            }
            Self::Setup(setup) => {
                let (setup, request) = setup.tapped(target, now);
                (Self::Setup(setup), request)
            }
            Self::SetupLocked(mut gate) => {
                let request = match target {
                    Target::Key(key) => gate.pressed(key, session, now, tickets),
                    _ => None,
                };
                (Self::SetupLocked(gate), request)
            }
            starting @ Self::Starting { .. } => (starting, None),
            Self::Welcome(error) => {
                let (error, request) = welcome::tapped(error, target);
                (Self::Welcome(error), request)
            }
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Locking {
    Halted,
    Onboarding,
    Seed,
    SeedLocked,
    SetupLocked,
    Starting,
    Status,
    Welcome,
}

/// A tap on the halted screen's PIN prompt, Back leaving it, which locks.
#[inline(never)]
fn halted_prompt_tapped(
    behind: Behind,
    mut unlock: Box<PinUnlock>,
    target: Target,
    now: Time,
    ticket: Ticket,
    session: &mut PinSession,
) -> (Restart, Option<Request>) {
    match target {
        Target::Button(Button::Back) => {
            session.relock();
            (Restart::Idle, None)
        }
        Target::Key(key) => {
            let request = unlock.pressed(key, session, now, ticket);
            (Restart::PinUnlock { behind, unlock }, request)
        }
        _ => (Restart::PinUnlock { behind, unlock }, None),
    }
}

/// The running node's screen.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Screen {
    /// The activity list, boxed to keep the model small, and what the status screen kept.
    Activity {
        activity: Box<ActivityScreen>,
        kept: Kept,
    },
    /// The amount screen: the amount typed so far, the local rate it opened with, and what the
    /// status screen kept.
    Amount {
        entry: Entry,
        local: LocalRate,
        kept: Kept,
    },
    /// The activity-detail fee-bump flow, boxed to keep the model small, and what status kept.
    Bump { bump: Box<BumpScreen>, kept: Kept },
    /// A screen that chooses a setting, and what the status screen kept.
    Choosing { choosing: Choosing, kept: Kept },
    /// The invoice screen, and what the status screen kept, for Back.
    Invoice { invoicing: Invoicing, kept: Kept },
    /// The menu's second page, and what the status screen kept.
    More(Kept),
    /// The Lightning send flow, and what the status screen kept, for Back.
    Pay { pay: PayScreen, kept: Kept },
    /// An owner PIN screen (spec 07), boxed to keep the screen small, and what the status screen
    /// kept.
    Pin { pin: Box<PinScreen>, kept: Kept },
    /// The receive screen, and the amount its visit's keypad typed, which Back drops.
    Receive {
        receive: Receive,
        amount: Option<Typed>,
    },
    /// The words of a seed whose backup is owed, boxed to keep the screen small, and what the
    /// status screen kept.
    SeedBackup { reveal: Box<SeedReveal>, kept: Kept },
    /// The menu screen, and what the status screen kept, for Back.
    Settings(Kept),
    /// Setup a person opened from the menu screen, which Back returns to.
    Setup { setup: Setup, kept: Kept },
    /// The status screen, and what it keeps of the receive screen for the next visit.
    Status(Kept),
    /// Offline diagnostic Support QR modal opened from degraded-routing status, preserving `Kept`.
    Support {
        kept: Kept,
        snapshot: Box<DiagnosticSnapshot>,
    },
    /// The PIN-gated Auto-sweep flow, boxed to keep the model small, and what status kept.
    Sweep { kept: Kept, sweep: Box<SweepScreen> },
    /// The time zone screen, the offset it shows before Save, the clock at the last tick, and what
    /// the status screen kept.
    TimeZone {
        offset: TzOffset,
        now: Time,
        kept: Kept,
    },
    /// The updater asked for from the menu screen, which Back returns to once it failed.
    Update { update: Updating, kept: Kept },
    /// Why `invoice` costs `fee`, its own, in place of its code. The invoice is still followed.
    Why {
        ticket: Ticket,
        invoice: Invoice,
        fee: PositiveSats,
        fiat: Option<FiatQuote>,
        kept: Kept,
    },
}

impl Screen {
    /// Whether `self` and `other` draw the same pixels, but for the status screen, whose readings
    /// the model compares.
    fn same_shown(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Activity { activity: left, .. },
                Self::Activity {
                    activity: right, ..
                },
            ) => left.same_shown(right),
            (
                Self::Amount {
                    entry: left_entry,
                    local: left_local,
                    ..
                },
                Self::Amount {
                    entry: right_entry,
                    local: right_local,
                    ..
                },
            ) => left_entry == right_entry && left_local == right_local,
            (Self::Bump { bump: left, .. }, Self::Bump { bump: right, .. }) => {
                left.same_shown(right)
            }
            (
                Self::Choosing { choosing: left, .. },
                Self::Choosing {
                    choosing: right, ..
                },
            ) => left == right,
            (
                Self::Invoice {
                    invoicing: left, ..
                },
                Self::Invoice {
                    invoicing: right, ..
                },
            ) => left == right,
            (Self::Pay { pay: left, .. }, Self::Pay { pay: right, .. }) => left.same_shown(right),
            (Self::Pin { pin: left, .. }, Self::Pin { pin: right, .. }) => left == right,
            (
                Self::Receive {
                    amount: left_amount,
                    receive: left,
                },
                Self::Receive {
                    amount: right_amount,
                    receive: right,
                },
            ) => left_amount == right_amount && left == right,
            (Self::SeedBackup { reveal: left, .. }, Self::SeedBackup { reveal: right, .. }) => {
                left == right
            }
            (Self::More(_), Self::More(_)) | (Self::Settings(_), Self::Settings(_)) => true,
            (Self::Setup { setup: left, .. }, Self::Setup { setup: right, .. }) => left == right,
            (
                Self::Support { snapshot: left, .. },
                Self::Support {
                    snapshot: right, ..
                },
            ) => left == right,
            (Self::Sweep { sweep: left, .. }, Self::Sweep { sweep: right, .. }) => left == right,
            (
                Self::TimeZone {
                    offset: left,
                    now: then,
                    ..
                },
                Self::TimeZone {
                    offset: right, now, ..
                },
            ) => left == right && preview(*left, *then) == preview(*right, *now),
            (Self::Update { update: left, .. }, Self::Update { update: right, .. }) => {
                left == right
            }
            (Self::Why { fee: left, .. }, Self::Why { fee: right, .. }) => left == right,
            (left, right) => left == right,
        }
    }

    /// The screen once an address request is answered at `now`: shown if the receive screen
    /// waits for it then, kept if the status, amount, invoice, explanation, settings, setup or
    /// update screen does.
    /// An invoice answer is shown only by the invoice screen waiting for its ticket then, and an
    /// invoice's end only by the screen of that ticket and payment hash, or its explanation.
    #[expect(clippy::too_many_lines, reason = "one arm per answer/screen pair")]
    fn answered(
        self,
        answer: Answer,
        now: Time,
        next_ticket: Ticket,
        session: &mut PinSession,
        local: LocalRate,
    ) -> (Self, Option<Request>) {
        let screen = match (answer, self) {
            (
                Answer::Invoice { ticket, invoice },
                Self::Invoice {
                    invoicing:
                        Invoicing::Asking {
                            ticket: asked,
                            since,
                            fiat,
                            ..
                        },
                    kept,
                },
            ) if ticket == asked && invoice_waiting(since, now) => Self::Invoice {
                invoicing: invoice.map_or_else(
                    |error| Invoicing::Failed { error },
                    |invoice| Invoicing::Shown {
                        ticket,
                        invoice,
                        fiat,
                    },
                ),
                kept,
            },
            (
                Answer::Invoiced {
                    ticket,
                    payment_hash,
                    end,
                },
                Self::Invoice { invoicing, kept },
            ) if invoicing.followed() == Some((ticket, payment_hash)) => Self::Invoice {
                invoicing: Invoicing::ended(end, invoicing.fiat()),
                kept,
            },
            (Answer::Activity { page, ticket }, Self::Activity { mut activity, kept }) => {
                *activity = core::mem::replace(&mut *activity, ActivityScreen::Empty)
                    .answered(page, ticket, now);
                Self::Activity { activity, kept }
            }
            (Answer::Address(address), screen) => screen.address_answered(address, now),
            (Answer::BumpRead { outcome, ticket }, Self::Bump { bump, kept }) => Self::Bump {
                bump: Box::new((*bump).read_answered(outcome, ticket, now)),
                kept,
            },
            (Answer::Bumped { outcome, ticket }, Self::Bump { bump, kept }) => Self::Bump {
                bump: Box::new((*bump).bump_answered(outcome, ticket, now)),
                kept,
            },
            (
                answer @ (Answer::EstimatedFee { .. }
                | Answer::LightningPrepared { .. }
                | Answer::OnchainCustomPreflight { .. }
                | Answer::OnchainTiersPreflight { .. }
                | Answer::Parsed { .. }
                | Answer::Sent { .. }),
                Self::Pay { pay, kept },
            ) => {
                let (pay, request) = pay.answered(answer, local, now, next_ticket);
                return (Self::Pay { pay, kept }, request);
            }
            (Answer::Saved(outcome), Self::Choosing { choosing, kept }) => {
                match choosing.answered(outcome, now) {
                    Some(choosing) => Self::Choosing { choosing, kept },
                    None => Self::More(kept),
                }
            }
            (answer @ (Answer::Join(_) | Answer::Scan(_)), Self::Setup { setup, kept }) => {
                Self::Setup {
                    setup: setup.took(answer, now),
                    kept,
                }
            }
            (
                answer @ (Answer::PinRemoved { .. }
                | Answer::PinSet { .. }
                | Answer::PinVerified { .. }),
                Self::Pin { pin, kept },
            ) => return pin::answered(pin, kept, answer, now, next_ticket, session),
            (
                answer @ (Answer::BackupConfirmed(_) | Answer::SeedForBackup(_)),
                Self::SeedBackup { reveal, kept },
            ) => reveal::answered(reveal, kept, answer, now),
            (Answer::SweepState { outcome, ticket }, Self::Sweep { kept, sweep }) => Self::Sweep {
                kept,
                sweep: Box::new((*sweep).answered_state(outcome, ticket, now)),
            },
            (Answer::SweepResolved { outcome, ticket }, Self::Sweep { kept, sweep }) => {
                Self::Sweep {
                    kept,
                    sweep: Box::new((*sweep).answered_resolved(outcome, ticket, now)),
                }
            }
            (Answer::SweepChanged { outcome, ticket }, Self::Sweep { kept, sweep }) => {
                Self::Sweep {
                    kept,
                    sweep: Box::new((*sweep).answered_changed(outcome, ticket, now)),
                }
            }
            (Answer::SweepTriggered { outcome, .. }, Self::Sweep { kept, sweep }) => Self::Sweep {
                kept,
                sweep: Box::new((*sweep).answered_triggered(outcome)),
            },
            (Answer::Update(error), Self::Update { update, kept }) => Self::Update {
                update: update.answered(error, now),
                kept,
            },
            (
                answer,
                Self::Why {
                    ticket,
                    invoice,
                    fee,
                    fiat,
                    kept,
                },
            ) => {
                let code = Self::explained(ticket, invoice, fiat, kept);
                let (code, request) = code.answered(answer, now, next_ticket, session, local);
                return (code.explaining(fee), request);
            }
            (_, screen) => screen,
        };
        (screen, None)
    }

    #[expect(clippy::too_many_lines, reason = "one arm per screen")]
    fn address_answered(self, address: Result<Address, NoAddress>, now: Time) -> Self {
        match self {
            Self::Activity {
                activity,
                kept: Kept::Asking { since },
            } if waiting(since, now) => Self::Activity {
                activity,
                kept: address.map_or(Kept::Nothing, Kept::Address),
            },
            Self::Bump {
                bump,
                kept: Kept::Asking { since },
            } if waiting(since, now) => Self::Bump {
                bump,
                kept: address.map_or(Kept::Nothing, Kept::Address),
            },
            Self::Invoice {
                invoicing,
                kept: Kept::Asking { since },
            } if waiting(since, now) => Self::Invoice {
                invoicing,
                kept: address.map_or(Kept::Nothing, Kept::Address),
            },
            Self::Pay {
                pay,
                kept: Kept::Asking { since },
            } if waiting(since, now) => Self::Pay {
                pay,
                kept: address.map_or(Kept::Nothing, Kept::Address),
            },
            Self::Pin {
                pin,
                kept: Kept::Asking { since },
            } if waiting(since, now) => Self::Pin {
                pin,
                kept: address.map_or(Kept::Nothing, Kept::Address),
            },
            Self::Amount {
                entry,
                local,
                kept: Kept::Asking { since },
            } if waiting(since, now) => Self::Amount {
                entry,
                local,
                kept: address.map_or(Kept::Nothing, Kept::Address),
            },
            Self::Receive {
                receive: Receive::Asking { since, .. },
                amount,
            } if waiting(since, now) => Self::Receive {
                receive: address.into(),
                amount,
            },
            Self::Settings(Kept::Asking { since }) if waiting(since, now) => {
                Self::Settings(address.map_or(Kept::Nothing, Kept::Address))
            }
            Self::More(Kept::Asking { since }) if waiting(since, now) => {
                Self::More(address.map_or(Kept::Nothing, Kept::Address))
            }
            Self::Choosing {
                choosing,
                kept: Kept::Asking { since },
            } if waiting(since, now) => Self::Choosing {
                choosing,
                kept: address.map_or(Kept::Nothing, Kept::Address),
            },
            Self::Setup {
                setup,
                kept: Kept::Asking { since },
            } if waiting(since, now) => Self::Setup {
                setup,
                kept: address.map_or(Kept::Nothing, Kept::Address),
            },
            Self::Status(Kept::Asking { since }) if waiting(since, now) => {
                Self::Status(address.map_or(Kept::Nothing, Kept::Address))
            }
            Self::Support {
                kept: Kept::Asking { since },
                snapshot,
            } if waiting(since, now) => Self::Support {
                kept: address.map_or(Kept::Nothing, Kept::Address),
                snapshot,
            },
            Self::Sweep {
                sweep,
                kept: Kept::Asking { since },
            } if waiting(since, now) => Self::Sweep {
                sweep,
                kept: address.map_or(Kept::Nothing, Kept::Address),
            },
            Self::TimeZone {
                offset,
                now: shown,
                kept: Kept::Asking { since },
            } if waiting(since, now) => Self::TimeZone {
                offset,
                now: shown,
                kept: address.map_or(Kept::Nothing, Kept::Address),
            },
            Self::Update {
                update,
                kept: Kept::Asking { since },
            } if waiting(since, now) => Self::Update {
                update,
                kept: address.map_or(Kept::Nothing, Kept::Address),
            },
            Self::Why {
                ticket,
                invoice,
                fee,
                fiat,
                kept,
            } => Self::explained(ticket, invoice, fiat, kept)
                .address_answered(address, now)
                .explaining(fee),
            Self::SeedBackup {
                reveal,
                kept: Kept::Asking { since },
            } if waiting(since, now) => Self::SeedBackup {
                reveal,
                kept: address.map_or(Kept::Nothing, Kept::Address),
            },
            screen => screen,
        }
    }

    /// The invoice screen an explanation stands in for, whatever the time.
    fn explained(ticket: Ticket, invoice: Invoice, fiat: Option<FiatQuote>, kept: Kept) -> Self {
        let invoicing = Invoicing::Shown {
            ticket,
            invoice,
            fiat,
        };
        Self::Invoice { invoicing, kept }
    }

    /// An invoice screen back under the explanation of its `fee`, while it still shows its code.
    fn explaining(self, fee: PositiveSats) -> Self {
        match self {
            Self::Invoice {
                invoicing:
                    Invoicing::Shown {
                        ticket,
                        invoice,
                        fiat,
                    },
                kept,
            } => Self::Why {
                ticket,
                invoice,
                fee,
                fiat,
                kept,
            },
            screen => screen,
        }
    }

    /// A tap on the menu screen's time zone button, or on Save, which keeps the offset shown in
    /// `time_zone` and asks for it to be stored if it changed.
    fn zone_tapped(
        self,
        button: Button,
        now: Time,
        time_zone: &mut TzOffset,
    ) -> (Self, Option<Request>) {
        match (button, self) {
            (Button::Save, Self::TimeZone { offset, kept, .. }) => {
                let request = (offset != *time_zone).then_some(Request::SaveTimeZone { offset });
                *time_zone = offset;
                (Self::More(kept), request)
            }
            (Button::TimeZone, Self::More(kept)) => (
                Self::TimeZone {
                    offset: *time_zone,
                    now,
                    kept,
                },
                None,
            ),
            (_, screen) => (screen, None),
        }
    }

    /// The screen after a tap on `target` at `now`, and the request it makes, an invoice request
    /// taking `ticket`.
    #[inline(never)]
    #[expect(
        clippy::too_many_arguments,
        reason = "screen tap dispatch reads mode, session, ticket, local rate, and sweep visibility"
    )]
    #[expect(clippy::too_many_lines, reason = "one arm per tap a screen takes")]
    fn tapped(
        self,
        target: Target,
        now: Time,
        ticket: Ticket,
        session: &mut PinSession,
        local: LocalRate,
        mode: DeviceMode,
        sweep_configured: bool,
    ) -> (Self, Option<Request>) {
        match (target, self) {
            (target, Self::Pin { pin, kept }) => {
                pin::tapped(pin, kept, mode, target, now, ticket, session)
            }
            (target, Self::More(kept)) => {
                Self::more_tapped(kept, target, now, ticket, mode, sweep_configured, session)
            }
            (target, Self::Sweep { kept, sweep }) => {
                Self::sweep_tapped(sweep, kept, target, mode, session, now, ticket)
            }
            (target, Self::SeedBackup { reveal, kept }) => {
                reveal::tapped(reveal, kept, target, now, session)
            }
            (target, Self::Choosing { choosing, kept }) => {
                Self::choosing_tapped(choosing, kept, target, now)
            }
            (Target::Button(Button::More), Self::Settings(kept))
            | (Target::Button(Button::Back), Self::TimeZone { kept, .. }) => {
                (Self::More(kept), None)
            }
            (Target::Button(Button::Pin), Self::Settings(kept)) => {
                (pin::manage(kept, session), None)
            }
            (Target::Button(Button::Send), Self::Status(kept))
                if mode == DeviceMode::Personal && session.gated() =>
            {
                (pin::prompt(GatedAction::Send, kept, session), None)
            }
            (Target::Button(Button::Send), Self::Settings(kept))
                if mode == DeviceMode::Merchant && session.gated() =>
            {
                (pin::prompt(GatedAction::Send, kept, session), None)
            }
            (Target::Button(Button::Update), Self::Settings(kept)) if session.gated() => {
                (pin::prompt(GatedAction::Update, kept, session), None)
            }
            (Target::Button(Button::Wifi), Self::Settings(kept)) if session.gated() => {
                (pin::prompt(GatedAction::Wifi, kept, session), None)
            }
            (Target::Button(Button::Activity), Self::Settings(kept)) => {
                Self::open_activity(kept, now, ticket)
            }
            (Target::Button(Button::Address), Self::Amount { entry, local, kept })
                if mode == DeviceMode::Personal =>
            {
                Self::address(entry, local, kept, now)
            }
            (target, Self::Activity { activity, kept }) => {
                Self::activity(activity, kept, target, now, ticket, session)
            }
            (target, Self::Bump { bump, kept }) => {
                Self::bump(*bump, kept, target, now, ticket, local)
            }
            (
                Target::Button(Button::Back),
                Self::Amount { kept, .. }
                | Self::Invoice { kept, .. }
                | Self::Settings(kept)
                | Self::Support { kept, .. },
            ) => (Self::Status(kept), None),
            (
                Target::Button(button @ (Button::Earlier | Button::Later)),
                Self::TimeZone { offset, kept, .. },
            ) => {
                let stepped = if button == Button::Earlier {
                    offset.earlier()
                } else {
                    offset.later()
                };
                let offset = stepped.unwrap_or(offset);
                (Self::TimeZone { offset, now, kept }, None)
            }
            (Target::Button(Button::Back), Self::Receive { receive, .. }) => {
                (Self::Status(receive.kept()), None)
            }
            (Target::Button(Button::Back), Self::Setup { setup, kept }) if setup.leaves() => {
                (Self::Settings(kept), None)
            }
            (Target::Button(Button::Back), Self::Update { update, kept }) if !update.asking() => {
                (Self::Settings(kept), None)
            }
            (Target::Button(Button::Invoice), Self::Amount { entry, local, kept }) => {
                Self::invoice(entry, local, kept, now, ticket)
            }
            (
                Target::Button(Button::Code),
                Self::Why {
                    ticket,
                    invoice,
                    fiat,
                    kept,
                    ..
                },
            ) => (Self::code(ticket, invoice, fiat, kept, now), None),
            (
                Target::Fee,
                Self::Invoice {
                    invoicing:
                        Invoicing::Shown {
                            ticket,
                            invoice,
                            fiat,
                        },
                    kept,
                },
            ) if mode == DeviceMode::Personal => {
                (Self::why(ticket, invoice, fiat, kept, now), None)
            }
            (Target::Button(Button::Receive), Self::Status(kept)) => {
                (Self::amount(Entry::from(local), local, kept), None)
            }
            (Target::Button(Button::Send), Self::Status(kept)) if mode == DeviceMode::Personal => (
                Self::Pay {
                    pay: PayScreen::Camera { started: now },
                    kept,
                },
                None,
            ),
            (Target::Button(Button::Send), Self::Settings(kept))
                if mode == DeviceMode::Merchant =>
            {
                (
                    Self::Pay {
                        pay: PayScreen::Camera { started: now },
                        kept,
                    },
                    None,
                )
            }
            (target, Self::Pay { pay, kept }) => match pay.tapped(target, local, now, ticket) {
                PayTap::Back => (Self::Status(kept), None),
                PayTap::Stay(pay, request) => (Self::Pay { pay, kept }, request),
            },
            (Target::Button(Button::Settings), Self::Status(kept)) => (Self::Settings(kept), None),
            (Target::Button(Button::Update), Self::Settings(kept)) => (
                Self::Update {
                    update: Updating::asked(now),
                    kept,
                },
                Some(Request::Update {
                    epoch: PinEpoch::default(),
                }),
            ),
            (Target::Button(Button::Wifi), Self::Settings(kept)) => (
                Self::Setup {
                    setup: Setup::by_hand(now),
                    kept,
                },
                Some(Request::Scan {
                    epoch: PinEpoch::default(),
                }),
            ),
            (Target::Key(key), Self::Amount { entry, local, kept }) => {
                (Self::amount(entry.pressed(key), local, kept), None)
            }
            (Target::Unit, Self::Amount { entry, local, kept }) => {
                let local = local.aged(now);
                let entry = entry.aged(now).switched(local);
                (Self::amount(entry, local, kept), None)
            }
            (target, Self::Setup { setup, kept }) => {
                let (setup, request) = setup.tapped(target, now);
                (Self::Setup { setup, kept }, request)
            }
            (_, screen) => (screen, None),
        }
    }

    const fn amount(entry: Entry, local: LocalRate, kept: Kept) -> Self {
        Self::Amount { entry, local, kept }
    }

    /// A tap on the amount screen's Address: the rate is aged first, so a tap that beats the
    /// next tick cannot use an expired one.
    // Out of line as `activity` is.
    #[inline(never)]
    fn address(entry: Entry, local: LocalRate, kept: Kept, now: Time) -> (Self, Option<Request>) {
        let (entry, local) = (entry.aged(now), local.aged(now));
        let Addressing::With(amount) = entry.addressed() else {
            return (Self::amount(entry, local, kept), None);
        };
        let (receive, request) = kept.visited(now);
        (Self::Receive { receive, amount }, request)
    }

    /// As [`Self::address`], for Invoice.
    // Out of line as `activity` is.
    #[inline(never)]
    fn invoice(
        entry: Entry,
        local: LocalRate,
        kept: Kept,
        now: Time,
        ticket: Ticket,
    ) -> (Self, Option<Request>) {
        let (entry, local) = (entry.aged(now), local.aged(now));
        let Some(amount) = entry.invoiced() else {
            return (Self::amount(entry, local, kept), None);
        };
        let invoicing = Invoicing::Asking {
            ticket,
            since: now,
            spinner: Spinner::at(now),
            fiat: entry.quoted(amount),
        };
        let request = Request::Invoice { ticket, amount };
        (Self::Invoice { invoicing, kept }, Some(request))
    }

    /// A tap inside the PIN-gated Auto-sweep flow.
    // Out of line so `SweepScreen` stays off `Screen::tapped`'s frame (`just frames`).
    #[inline(never)]
    fn sweep_tapped(
        mut sweep: Box<SweepScreen>,
        kept: Kept,
        target: Target,
        mode: DeviceMode,
        session: &PinSession,
        now: Time,
        ticket: Ticket,
    ) -> (Self, Option<Request>) {
        let pin_unset = session.status == PinStatus::Unset;
        let current = core::mem::replace(&mut *sweep, SweepScreen::Off { notice: None });
        match current.tapped(target, mode, pin_unset, now, ticket) {
            SweepAction::Leave(request) => (Self::More(kept), request),
            SweepAction::RequirePin => (pin::set_for_sweep(kept), None),
            SweepAction::Stay(next, request) => {
                *sweep = next;
                (Self::Sweep { kept, sweep }, request)
            }
        }
    }

    /// A tap on the menu's second page, whose settings a set PIN guards.
    // Out of line as `activity` is.
    #[inline(never)]
    fn more_tapped(
        kept: Kept,
        target: Target,
        now: Time,
        ticket: Ticket,
        mode: DeviceMode,
        sweep_configured: bool,
        session: &mut PinSession,
    ) -> (Self, Option<Request>) {
        let (action, pick) = match target {
            Target::Button(Button::AutoSweep) => {
                if session.gated() {
                    return (pin::prompt(GatedAction::AutoSweep, kept, session), None);
                }
                if session.status == PinStatus::Unset
                    && !sweep_configured
                    && mode == DeviceMode::Merchant
                {
                    return (pin::set_for_sweep(kept), None);
                }
                let (sweep, request) = SweepScreen::loading(now, ticket);
                return (
                    Self::Sweep {
                        kept,
                        sweep: Box::new(sweep),
                    },
                    Some(request),
                );
            }
            Target::Button(Button::Back) => return (Self::Settings(kept), None),
            Target::Button(Button::BackUpSeed) => return (pin::back_up(kept, session), None),
            Target::Button(Button::Currency(_)) => (GatedAction::Currency, Pick::Currency),
            Target::Button(Button::Deposit) if mode == DeviceMode::Merchant => {
                let (receive, request) = kept.visited(now);
                let amount = None;
                return (Self::Receive { receive, amount }, request);
            }
            Target::Button(Button::FlipQr(orientation)) if mode == DeviceMode::Merchant => {
                let next = orientation.toggled();
                return if session.gated() {
                    let action = GatedAction::QrOrientation(next);
                    (pin::prompt(action, kept, session), None)
                } else {
                    pin::store_qr_orientation(next, kept, now)
                };
            }
            Target::Button(Button::HideBalance(shown)) if mode == DeviceMode::Merchant => {
                let next = shown.toggled();
                return if session.gated() {
                    let action = GatedAction::BalanceDisplay(next);
                    (pin::prompt(action, kept, session), None)
                } else {
                    pin::store_balance(next, kept, now)
                };
            }
            Target::Button(Button::Mode(_)) => (GatedAction::Mode, Pick::Mode),
            _ => return (Self::More(kept), None),
        };
        let screen = if session.gated() {
            pin::prompt(action, kept, session)
        } else {
            pin::choosing(pick, kept)
        };
        (screen, None)
    }

    // Out of line as `activity` is.
    #[inline(never)]
    fn choosing_tapped(
        choosing: Choosing,
        kept: Kept,
        target: Target,
        now: Time,
    ) -> (Self, Option<Request>) {
        match target {
            Target::Button(Button::Back) if !choosing.saving() => (Self::More(kept), None),
            Target::Button(button) => {
                let (choosing, request) = choosing.tapped(button, now);
                (Self::Choosing { choosing, kept }, request)
            }
            _ => (Self::Choosing { choosing, kept }, None),
        }
    }

    // Out of line as `activity` is.
    #[inline(never)]
    fn open_activity(kept: Kept, now: Time, ticket: Ticket) -> (Self, Option<Request>) {
        let (activity, request) = ActivityScreen::opened(now, ticket);
        let activity = Box::new(activity);
        (Self::Activity { activity, kept }, Some(request))
    }

    /// A tap on the activity screen; Back from its list returns to the menu.
    // Inlined, it takes `ui::step_finger`'s frame past its limit (spec 00).
    #[inline(never)]
    fn activity(
        mut activity: Box<ActivityScreen>,
        kept: Kept,
        target: Target,
        now: Time,
        ticket: Ticket,
        session: &PinSession,
    ) -> (Self, Option<Request>) {
        let screen = core::mem::replace(&mut *activity, ActivityScreen::Empty);
        match screen.tapped(target, now, ticket) {
            ActivityTap::Left => (Self::Settings(kept), None),
            ActivityTap::SpeedUp(origin) => {
                if session.gated() {
                    (pin::prompt_bump(origin, kept, session), None)
                } else {
                    let (bump, request) = BumpScreen::reading(origin, now, ticket);
                    (Self::Bump { bump, kept }, Some(request))
                }
            }
            ActivityTap::Stay(screen, request) => {
                *activity = screen;
                (Self::Activity { activity, kept }, request)
            }
        }
    }

    #[inline(never)]
    fn bump(
        bump: BumpScreen,
        kept: Kept,
        target: Target,
        now: Time,
        ticket: Ticket,
        local: LocalRate,
    ) -> (Self, Option<Request>) {
        match bump.tapped(target, now, ticket, local) {
            BumpTap::BackToDetail { list, row } => (
                Self::Activity {
                    activity: Box::new(ActivityScreen::Detail { list, row }),
                    kept,
                },
                None,
            ),
            BumpTap::DoneToStatus => (Self::Status(kept), None),
            BumpTap::RefreshActivity => Self::open_activity(kept, now, ticket),
            BumpTap::Stay(bump, request) => (Self::Bump { bump, kept }, request),
        }
    }

    /// Whether a request the screen waits on is out.
    fn in_flight(&self) -> bool {
        match self {
            Self::Activity { activity, .. } => {
                matches!(**activity, ActivityScreen::Asking { .. })
            }
            Self::Bump { bump, .. } => bump.in_flight(),
            Self::Choosing { choosing, .. } => choosing.saving(),
            Self::Invoice { invoicing, .. } => matches!(invoicing, Invoicing::Asking { .. }),
            Self::Pay { pay, .. } => match pay {
                PayScreen::Onchain(onchain) => {
                    matches!(onchain.stage, OnchainStage::Sending { .. })
                }
                PayScreen::Parsing { .. }
                | PayScreen::Preparing { .. }
                | PayScreen::Sending { .. } => true,
                PayScreen::Camera { .. }
                | PayScreen::CameraFailed { .. }
                | PayScreen::Confirm { .. }
                | PayScreen::SendAmount { .. }
                | PayScreen::SendFailed { .. }
                | PayScreen::Sent { .. }
                | PayScreen::TypeAddress { .. } => false,
            },
            Self::Pin { pin, .. } => pin.waiting(),
            Self::Receive { receive, .. } => matches!(receive, Receive::Asking { .. }),
            Self::SeedBackup { reveal, .. } => reveal.waiting(),
            Self::Setup { setup, .. } => setup.in_flight(),
            Self::Sweep { sweep, .. } => sweep.in_flight(),
            Self::Update { update, .. } => update.asking(),
            Self::Amount { .. }
            | Self::More(_)
            | Self::Settings(_)
            | Self::Status(_)
            | Self::Support { .. }
            | Self::TimeZone { .. }
            | Self::Why { .. } => false,
        }
    }

    /// Replaces the screen with the status screen, keeping what it kept.
    fn show_status(&mut self) {
        let screen = core::mem::replace(self, Self::Status(Kept::Nothing));
        let kept = match screen {
            Self::Activity { kept, .. }
            | Self::Amount { kept, .. }
            | Self::Bump { kept, .. }
            | Self::Choosing { kept, .. }
            | Self::Invoice { kept, .. }
            | Self::More(kept)
            | Self::Pay { kept, .. }
            | Self::Pin { kept, .. }
            | Self::SeedBackup { kept, .. }
            | Self::Settings(kept)
            | Self::Setup { kept, .. }
            | Self::Status(kept)
            | Self::Support { kept, .. }
            | Self::Sweep { kept, .. }
            | Self::TimeZone { kept, .. }
            | Self::Update { kept, .. }
            | Self::Why { kept, .. } => kept,
            Self::Receive { receive, .. } => receive.kept(),
        };
        *self = Self::Status(kept);
    }

    fn ticked(self, now: Time, session: &mut PinSession) -> Self {
        match self {
            Self::Activity { mut activity, kept } => {
                *activity = core::mem::replace(&mut *activity, ActivityScreen::Empty).ticked(now);
                Self::Activity {
                    activity,
                    kept: kept.ticked(now),
                }
            }
            Self::Amount { entry, local, kept } => {
                Self::amount(entry.aged(now), local.aged(now), kept.ticked(now))
            }
            Self::Bump { bump, kept } => Self::Bump {
                bump: Box::new((*bump).ticked(now)),
                kept: kept.ticked(now),
            },
            Self::Choosing { choosing, kept } => Self::Choosing {
                choosing: choosing.ticked(now),
                kept: kept.ticked(now),
            },
            Self::Invoice { invoicing, kept } => Self::Invoice {
                invoicing: invoicing.ticked(now),
                kept: kept.ticked(now),
            },
            Self::More(kept) => Self::More(kept.ticked(now)),
            Self::Pay { pay, kept } => Self::Pay {
                pay: pay.ticked(now),
                kept: kept.ticked(now),
            },
            Self::Pin { mut pin, kept } => {
                pin.ticked(now, session);
                Self::Pin {
                    pin,
                    kept: kept.ticked(now),
                }
            }
            Self::Receive { receive, amount } => Self::Receive {
                receive: receive.ticked(now),
                amount,
            },
            Self::SeedBackup { mut reveal, kept } => {
                *reveal = reveal.ticked(now);
                Self::SeedBackup {
                    reveal,
                    kept: kept.ticked(now),
                }
            }
            Self::Settings(kept) => Self::Settings(kept.ticked(now)),
            Self::Setup { setup, kept } => Self::Setup {
                setup: setup.ticked(now),
                kept: kept.ticked(now),
            },
            Self::Status(kept) => Self::Status(kept.ticked(now)),
            Self::Support { kept, snapshot } => Self::Support {
                kept: kept.ticked(now),
                snapshot,
            },
            Self::Sweep { kept, sweep } => Self::Sweep {
                kept: kept.ticked(now),
                sweep: Box::new((*sweep).ticked(now)),
            },
            Self::TimeZone { offset, kept, .. } => Self::TimeZone {
                offset,
                now,
                kept: kept.ticked(now),
            },
            Self::Update { update, kept } => Self::Update {
                update: update.ticked(now),
                kept: kept.ticked(now),
            },
            Self::Why {
                ticket,
                invoice,
                fiat,
                kept,
                ..
            } => Self::why(ticket, invoice, fiat, kept.ticked(now), now),
        }
    }

    /// The invoice screen at `now` for an invoice it has shown: its code, until its stated expiry.
    fn code(
        ticket: Ticket,
        invoice: Invoice,
        fiat: Option<FiatQuote>,
        kept: Kept,
        now: Time,
    ) -> Self {
        let invoicing = Invoicing::Shown {
            ticket,
            invoice,
            fiat,
        }
        .ticked(now);
        Self::Invoice { invoicing, kept }
    }

    /// The explanation of the invoice's fee at `now`; its invoice screen if expired or free.
    fn why(
        ticket: Ticket,
        invoice: Invoice,
        fiat: Option<FiatQuote>,
        kept: Kept,
        now: Time,
    ) -> Self {
        match invoice.fee() {
            Some(fee) if now < invoice.expires() => Self::Why {
                ticket,
                invoice,
                fee,
                fiat,
                kept,
            },
            Some(_) | None => Self::code(ticket, invoice, fiat, kept, now),
        }
    }
}

/// What the next visit to the receive screen finds.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum Kept {
    /// The address the node handed out, shown again without asking.
    Address(Address),
    /// A request made at `since` the node has not answered, waited for without asking again.
    Asking { since: Time },
    /// Nothing, a failure, or a request given up on: the visit asks.
    #[default]
    Nothing,
}

impl Kept {
    /// The receive screen a visit at `now` shows, and the request it makes, if any.
    fn visited(self, now: Time) -> (Receive, Option<Request>) {
        let spinner = Spinner::at(now);
        match self.ticked(now) {
            Self::Address(address) => (Receive::Address(address), None),
            Self::Asking { since } => (Receive::Asking { since, spinner }, None),
            Self::Nothing => (
                Receive::Asking {
                    since: now,
                    spinner,
                },
                Some(Request::Address),
            ),
        }
    }

    /// What it keeps at `now`: a request unanswered for [`ANSWER_WITHIN`] is given up on.
    fn ticked(self, now: Time) -> Self {
        match self {
            Self::Address(_) | Self::Nothing => self,
            Self::Asking { since } if waiting(since, now) => self,
            Self::Asking { .. } => Self::Nothing,
        }
    }
}

/// Whether a request made at `since` is still waited for at `now`; a clock that reads earlier
/// than the request waits on.
pub(crate) fn waiting(since: Time, now: Time) -> bool {
    within(ANSWER_WITHIN, since, now)
}

/// Whether `now` is less than `limit` after `since`; a clock that reads earlier is within it.
pub(crate) fn within(limit: Duration, since: Time, now: Time) -> bool {
    now.0.saturating_sub(since.0) < limit
}

/// The address the node handed out for the receive screen, the wait for it, or why it did not.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Receive {
    Address(Address),
    /// Waiting for the answer to a request made at `since`.
    Asking {
        since: Time,
        spinner: Spinner,
    },
    Failed {
        error: NoAddress,
    },
    /// The node gave no answer within [`ANSWER_WITHIN`].
    Unanswered,
}

impl Receive {
    /// What the status screen keeps of it for the next visit: a failure is not kept.
    fn kept(self) -> Kept {
        match self {
            Self::Address(address) => Kept::Address(address),
            Self::Asking { since, .. } => Kept::Asking { since },
            Self::Failed { .. } | Self::Unanswered => Kept::Nothing,
        }
    }

    /// The screen at `now`: a wait on its spinner's step then, or given up on.
    fn ticked(self, now: Time) -> Self {
        match self {
            Self::Address(_) | Self::Failed { .. } | Self::Unanswered => self,
            Self::Asking { since, .. } if waiting(since, now) => Self::Asking {
                since,
                spinner: Spinner::at(now),
            },
            Self::Asking { .. } => Self::Unanswered,
        }
    }
}

impl From<Result<Address, NoAddress>> for Receive {
    fn from(answer: Result<Address, NoAddress>) -> Self {
        answer.map_or_else(|error| Self::Failed { error }, Self::Address)
    }
}

/// Whether an invoice request made at `since` is still waited for at `now`; a clock that reads
/// earlier than the request waits on.
fn invoice_waiting(since: Time, now: Time) -> bool {
    now.0.saturating_sub(since.0) < INVOICE_WITHIN
}

/// The invoice the node made for the invoice screen, the wait for it, or why it did not, and how
/// the invoice ended.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Invoicing {
    /// Waiting for the answer to the request that took `ticket` at `since`.
    Asking {
        ticket: Ticket,
        since: Time,
        spinner: Spinner,
        fiat: Option<FiatQuote>,
    },
    /// The node stopped following the invoice with no payment received.
    Expired,
    Failed {
        error: NoInvoice,
    },
    /// The invoice's stated expiry has passed, but a payment to it may still arrive.
    Lapsed {
        ticket: Ticket,
        payment_hash: PaymentHash,
        fiat: Option<FiatQuote>,
    },
    Received {
        paid: Paid,
        fiat: Option<FiatQuote>,
    },
    Shown {
        ticket: Ticket,
        invoice: Invoice,
        fiat: Option<FiatQuote>,
    },
    /// The node gave no answer within [`INVOICE_WITHIN`].
    Unanswered,
    /// The node no longer follows the invoice, for `reason`.
    Unwatched {
        reason: Reason,
    },
}

impl Invoicing {
    /// The ticket and payment hash of the invoice whose end the screen still waits for.
    const fn followed(&self) -> Option<(Ticket, PaymentHash)> {
        match self {
            Self::Asking { .. }
            | Self::Expired
            | Self::Failed { .. }
            | Self::Received { .. }
            | Self::Unanswered
            | Self::Unwatched { .. } => None,
            Self::Lapsed {
                ticket,
                payment_hash,
                ..
            } => Some((*ticket, *payment_hash)),
            Self::Shown {
                ticket, invoice, ..
            } => Some((*ticket, invoice.payment_hash())),
        }
    }

    /// What the invoice was asked for in a local currency, if in one.
    const fn fiat(&self) -> Option<FiatQuote> {
        match self {
            Self::Asking { fiat, .. }
            | Self::Lapsed { fiat, .. }
            | Self::Received { fiat, .. }
            | Self::Shown { fiat, .. } => *fiat,
            Self::Expired | Self::Failed { .. } | Self::Unanswered | Self::Unwatched { .. } => None,
        }
    }

    /// How the followed invoice ended, `fiat` being what it was asked for.
    fn ended(end: Result<Paid, NoPayment>, fiat: Option<FiatQuote>) -> Self {
        match end {
            Err(NoPayment::Expired) => Self::Expired,
            Err(NoPayment::Node { reason }) => Self::Unwatched { reason },
            Ok(paid) => Self::Received { paid, fiat },
        }
    }

    /// The screen at `now`: a wait on its spinner's step then, or given up on, and an invoice
    /// lapsed from its stated expiry.
    fn ticked(self, now: Time) -> Self {
        match self {
            Self::Asking {
                ticket,
                since,
                fiat,
                ..
            } if invoice_waiting(since, now) => Self::Asking {
                ticket,
                since,
                spinner: Spinner::at(now),
                fiat,
            },
            Self::Asking { .. } => Self::Unanswered,
            Self::Shown {
                ticket,
                invoice,
                fiat,
            } if now >= invoice.expires() => Self::Lapsed {
                ticket,
                payment_hash: invoice.payment_hash(),
                fiat,
            },
            Self::Expired
            | Self::Failed { .. }
            | Self::Lapsed { .. }
            | Self::Received { .. }
            | Self::Shown { .. }
            | Self::Unanswered
            | Self::Unwatched { .. } => self,
        }
    }
}

/// The boot step under way.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    Clock,
    Node,
    Wifi,
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Clock => "setting the clock",
            Self::Node => "building the node",
            Self::Wifi => "joining Wi-Fi",
        })
    }
}

/// How long ago the chain view behind the balance last synced, the older wallet's sync.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Synced {
    Ago { minutes: u64, stale: bool },
    Never,
}

impl Synced {
    /// The age at `now` of a sync at `synced`, in whole minutes, zero if the clock reads earlier.
    #[must_use]
    pub fn at(synced: Option<Time>, now: Time) -> Self {
        // Whole seconds, matching `tender_core::balance::freshness`.
        let now = Duration::from_secs(now.0.as_secs());
        synced.map_or(Self::Never, |synced| {
            let age = now.saturating_sub(synced.0);
            Self::Ago {
                minutes: age.as_secs() / 60,
                stale: age > STALE_AFTER,
            }
        })
    }

    /// Whether the age is a warning: past 300 s, or until both wallets have synced.
    #[must_use]
    pub const fn warns(self) -> bool {
        match self {
            Self::Ago { stale, .. } => stale,
            Self::Never => true,
        }
    }
}

/// Age past which a sync is stale: Tender's `DEFAULT_MAX_AGE_SECS` (spec 01, External evidence).
const STALE_AFTER: Duration = Duration::from_secs(300);

impl fmt::Display for Synced {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ago { minutes, stale } if *stale => {
                write!(f, "stale: synced {minutes} min ago")
            }
            Self::Ago { minutes, .. } => write!(f, "wallet synced {minutes} min ago"),
            Self::Never => f.write_str("wallet not yet synced"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::amount::{Msat, Sats};
    use crate::boundary::{NoJoin, NoUpdate, Pending, Unsent};
    use crate::button::Bar;
    use crate::keyboard::Key;
    use crate::mode::{BalanceDisplay, Currency, DeviceMode};
    use crate::pin::PinEpoch;
    use crate::pin::PinStatus;
    use crate::rate::{CurrencyQuote, RateFreshness};
    use crate::sample::{NOW, address, samples};
    use crate::seed::{Stored, Storing};
    use crate::setup::{Joining, Networks, View};
    use crate::spinner::STEP;
    use core::num::NonZeroU128;
    use embedded_graphics::prelude::Point;
    use tender_fw_wifi::Scan;

    fn status() -> Model {
        samples().swap_remove(1).model
    }

    fn answered() -> Answer {
        Answer::Address(address())
    }

    fn failed() -> Answer {
        Answer::Address(Err(NoAddress::Node {
            reason: "offline".into(),
        }))
    }

    /// The model after tapping each of `targets` in turn, and the requests the taps made.
    fn targets(model: Model, targets: impl IntoIterator<Item = Target>) -> (Model, Vec<Request>) {
        targets
            .into_iter()
            .fold((model, Vec::new()), |(model, mut requests), target| {
                let (model, request) = model.tapped(target, NOW);
                requests.extend(request);
                (model, requests)
            })
    }

    /// The model after tapping each of `buttons` in turn, and the requests the taps made.
    fn taps(model: Model, buttons: &[Button]) -> (Model, Vec<Request>) {
        targets(model, buttons.iter().copied().map(Target::from))
    }

    /// The keypad's keys for `digits`.
    fn keyed(digits: &str) -> impl Iterator<Item = Target> {
        digits.chars().map(|digit| Target::Key(Key::Char(digit)))
    }

    /// The receive screen from `model`'s status screen at `now`, no amount, and its request.
    fn visit(model: Model, now: Time) -> (Model, Option<Request>) {
        let (amount, _) = model.tapped(Button::Receive, now);
        amount.tapped(Button::Address, now)
    }

    /// The offset the time zone screen shows before Save, if it shows.
    fn draft(model: &Model) -> Option<TzOffset> {
        match &model.phase {
            Phase::Running {
                screen: Screen::TimeZone { offset, .. },
                ..
            } => Some(*offset),
            _ => None,
        }
    }

    #[test]
    fn save_keeps_the_offset_shown_and_asks_to_store_it_once() {
        let (zone, _) = taps(
            status(),
            &[Button::Settings, Button::More, Button::TimeZone],
        );
        assert_eq!(draft(&zone), Some(TzOffset::UTC));
        let (stepped, requests) = taps(zone, &[Button::Later, Button::Later, Button::Earlier]);
        let half_past = TzOffset::new(30).unwrap();
        assert_eq!(
            (draft(&stepped), stepped.time_zone, requests),
            (Some(half_past), TzOffset::UTC, vec![])
        );
        let (saved, requests) = taps(stepped, &[Button::Save]);
        assert_eq!(
            (saved.time_zone, requests),
            (half_past, vec![Request::SaveTimeZone { offset: half_past }])
        );
        let (again, requests) = taps(saved, &[Button::TimeZone, Button::Save]);
        assert_eq!((again.time_zone, requests), (half_past, vec![]));
    }

    #[test]
    fn back_from_the_time_zone_screen_drops_the_offset_shown() {
        let (more, _) = taps(status(), &[Button::Settings, Button::More]);
        let (back, requests) = taps(
            more.clone(),
            &[Button::TimeZone, Button::Earlier, Button::Back],
        );
        assert_eq!((back, requests), (more, vec![]));
    }

    #[test]
    fn the_time_zone_screen_redraws_when_its_preview_reads_differently() {
        let (zone, _) = taps(
            status(),
            &[Button::Settings, Button::More, Button::TimeZone],
        );
        let after = |secs| zone.clone().ticked(Time(NOW.0 + Duration::from_secs(secs)));
        assert!(zone.same_shown(&after(1)));
        assert!(!zone.same_shown(&after(60)));
        assert_ne!(rendered(&zone), rendered(&after(60)));
    }

    #[test]
    fn only_a_tap_on_the_amount_screens_address_button_asks_for_an_address() {
        let starting = sample("status-starting").unwrap();
        let running = sample("status-running").unwrap();
        let halted = sample("status-halted").unwrap();
        let receive = sample("receive").unwrap();
        let asking = sample("receive-asking").unwrap();
        let amount = sample("amount-empty").unwrap();
        assert_eq!(
            running.clone().tapped(Button::Receive, NOW),
            (amount.clone(), None)
        );
        assert_eq!(
            amount.clone().tapped(Button::Address, NOW),
            (asking, Some(Request::Address))
        );
        assert_eq!(amount.tapped(Button::Back, NOW), (running.clone(), None));
        assert_eq!(
            running.clone().tapped(Button::Address, NOW),
            (running.clone(), None)
        );
        assert_eq!(
            receive.clone().tapped(Button::Back, NOW),
            (status_keeping(), None)
        );
        assert_eq!(
            receive.clone().tapped(Button::Receive, NOW),
            (receive, None)
        );
        assert_eq!(running.clone().tapped(Button::Back, NOW), (running, None));
        assert_eq!(halted.clone().tapped(Button::Receive, NOW), (halted, None));
        assert_eq!(
            starting.clone().tapped(Button::Receive, NOW),
            (starting, None)
        );
    }

    /// The running status screen keeping the sample address.
    fn status_keeping() -> Model {
        let mut model = status();
        if let Phase::Running { screen, .. } = &mut model.phase {
            *screen = Screen::Status(address().map_or(Kept::Nothing, Kept::Address));
        }
        model
    }

    #[test]
    fn the_receive_screen_shows_the_answer_it_waits_for() {
        let receive = sample("receive").unwrap();
        let failed_screen = sample("receive-failed").unwrap();
        let (asking, _) = visit(status(), NOW);
        assert_eq!(asking.clone().answered(answered(), NOW).0, receive);
        let failure = asking.answered(failed(), NOW).0;
        assert!(matches!(
            failure.phase,
            Phase::Running {
                screen: Screen::Receive {
                    receive: Receive::Failed { .. },
                    ..
                },
                ..
            }
        ));
        assert_eq!(Bar::on(&failure), Bar::on(&failed_screen));
    }

    #[test]
    fn a_later_visit_shows_the_handed_out_address_without_asking() {
        let (shown, _) = visit(status(), NOW);
        let (revisited, requests) = taps(
            shown.answered(answered(), NOW).0,
            &[Button::Back, Button::Receive, Button::Address],
        );
        assert_eq!(requests, []);
        assert_eq!(Some(revisited), sample("receive"));
    }

    #[test]
    fn a_visit_while_the_node_has_not_answered_does_not_ask_again() {
        let (waiting, requests) = taps(
            status(),
            &[
                Button::Receive,
                Button::Address,
                Button::Back,
                Button::Receive,
                Button::Address,
            ],
        );
        assert_eq!(requests, [Request::Address]);
        assert!(matches!(
            waiting.phase,
            Phase::Running {
                screen: Screen::Receive {
                    receive: Receive::Asking { .. },
                    ..
                },
                ..
            }
        ));
    }

    #[test]
    fn an_answer_after_back_is_shown_on_the_next_visit() {
        let (away, _) = taps(status(), &[Button::Receive, Button::Address, Button::Back]);
        let (back, requests) = visit(away.answered(answered(), NOW).0, NOW);
        assert_eq!(requests, None);
        assert_eq!(Some(back), sample("receive"));
    }

    #[test]
    fn after_a_failure_the_next_visit_asks_again() {
        let (shown, _) = visit(status(), NOW);
        let (_, requests) = taps(
            shown.answered(failed(), NOW).0,
            &[Button::Back, Button::Receive, Button::Address],
        );
        assert_eq!(requests, [Request::Address]);
        let (away, _) = taps(status(), &[Button::Receive, Button::Address, Button::Back]);
        let (_, request) = visit(away.answered(failed(), NOW).0, NOW);
        assert_eq!(request, Some(Request::Address));
    }

    #[test]
    fn a_request_unanswered_for_15_s_is_given_up_on() {
        let unanswered = sample("receive-unanswered").unwrap();
        let (asking, _) = visit(status(), NOW);
        let before = Time(NOW.0 + ANSWER_WITHIN.saturating_sub(Duration::from_millis(1)));
        assert!(matches!(
            asking.clone().ticked(before).phase,
            Phase::Running {
                screen: Screen::Receive {
                    receive: Receive::Asking { .. },
                    ..
                },
                ..
            }
        ));
        assert_eq!(asking.ticked(Time(NOW.0 + ANSWER_WITHIN)), unanswered);
    }

    #[test]
    fn an_answer_15_s_after_its_request_is_dropped_with_no_tick_between() {
        let late = Time(NOW.0 + ANSWER_WITHIN);
        let in_time = Time(NOW.0 + ANSWER_WITHIN.saturating_sub(Duration::from_millis(1)));
        let (asking, _) = visit(status(), NOW);
        assert_eq!(asking.clone().answered(answered(), late).0, asking);
        assert_eq!(
            Some(asking.answered(answered(), in_time).0),
            sample("receive")
        );
        let halted = sample("status-halted").unwrap();
        let (asking, _) = halted.tapped(Button::Wifi, NOW);
        let refusal = || Answer::Setup(NoJoin::Showing);
        assert_eq!(asking.clone().answered(refusal(), late).0, asking);
        assert!(matches!(
            asking.answered(refusal(), in_time).0.phase,
            Phase::Halted {
                restart: Restart::Setup(Joining::Failed {
                    error: NoJoin::Showing
                }),
                ..
            }
        ));
    }

    #[test]
    fn a_visit_after_giving_up_asks_again() {
        let given_up = Time(NOW.0 + ANSWER_WITHIN);
        let (away, _) = taps(status(), &[Button::Receive, Button::Address, Button::Back]);
        assert_eq!(away.clone().ticked(given_up), status());
        let (_, request) = visit(away, given_up);
        assert_eq!(request, Some(Request::Address));
        let (shown, _) = visit(status(), NOW);
        let (_, requests) = taps(
            shown.ticked(given_up),
            &[Button::Back, Button::Receive, Button::Address],
        );
        assert_eq!(requests, [Request::Address]);
    }

    #[test]
    fn an_answer_nothing_waits_for_changes_nothing() {
        assert!(
            samples()
                .into_iter()
                .map(|sample| sample.model)
                .filter(|model| !matches!(
                    model.phase,
                    Phase::Running {
                        screen: Screen::Receive {
                            receive: Receive::Asking { .. },
                            ..
                        },
                        ..
                    }
                ))
                .all(|model| model.clone().answered(answered(), NOW).0 == model)
        );
    }

    fn at(seconds: u64) -> Time {
        Time(NOW.0 + Duration::from_secs(seconds))
    }

    fn readings(synced: Option<Time>) -> Readings {
        Readings {
            held: None,
            offline: false,
            peers: 1,
            pending: Pending {
                closing: None,
                incoming: None,
                sending: None,
            },
            routing_paused: false,
            spendable: Sats(0),
            synced,
            uncounted: false,
        }
    }

    #[test]
    fn the_sync_age_is_whole_minutes_and_zero_when_the_clock_reads_earlier() {
        let synced = Some(NOW);
        assert_eq!(
            Synced::at(synced, at(59)),
            Synced::Ago {
                minutes: 0,
                stale: false
            }
        );
        assert_eq!(
            Synced::at(synced, at(60)),
            Synced::Ago {
                minutes: 1,
                stale: false
            }
        );
        assert_eq!(
            Synced::at(synced, at(3_599)),
            Synced::Ago {
                minutes: 59,
                stale: true
            }
        );
        assert_eq!(
            Synced::at(Some(at(60)), NOW),
            Synced::Ago {
                minutes: 0,
                stale: false
            }
        );
        assert_eq!(Synced::at(None, NOW), Synced::Never);
    }

    #[test]
    fn the_sync_age_warns_past_300_seconds() {
        let synced = Some(NOW);
        let shown = |seconds| {
            let age = Synced::at(synced, at(seconds));
            (age.warns(), age.to_string())
        };
        assert_eq!(
            [299, 300, 301].map(shown),
            [
                (false, "wallet synced 4 min ago".to_owned()),
                (false, "wallet synced 5 min ago".to_owned()),
                (true, "stale: synced 5 min ago".to_owned()),
            ]
        );
        assert!(Synced::Never.warns());
        assert_eq!(Synced::Never.to_string(), "wallet not yet synced");
    }

    proptest::proptest! {
        #[test]
        fn synced_warns_matches_tender_core(
            synced_secs in proptest::option::of(0_u64..1_000_000_u64),
            synced_nanos in 0_u32..1_000_000_000_u32,
            delta in proptest::prop_oneof![
                -10_i64..=10_i64,
                298_i64..=302_i64,
                -10_000_i64..=10_000_i64,
            ],
            now_nanos in 0_u32..1_000_000_000_u32,
        ) {
            let synced_dur = synced_secs.map(|s| Duration::new(s, synced_nanos));
            let base = synced_secs.unwrap_or(1_000);
            let now_secs = base.saturating_add_signed(delta);
            let now_dur = Duration::new(now_secs, now_nanos);

            let ours = Synced::at(synced_dur.map(Time), Time(now_dur)).warns();
            let upstream = tender_core::balance::freshness(
                now_dur,
                synced_dur,
                tender_core::balance::MaxAge(Duration::from_secs(
                    tender_core::balance::DEFAULT_MAX_AGE_SECS,
                )),
            );
            proptest::prop_assert_eq!(
                ours,
                !matches!(upstream, tender_core::balance::Freshness::Current)
            );
        }
    }

    #[test]
    fn time_alone_changes_a_running_model_once_a_minute_plus_once_when_stale() {
        let model = status().reported(Report::Running(readings(Some(at(30)))), at(30));
        let changes = (30..=390)
            .map(|second| model.clone().ticked(at(second)))
            .collect::<Vec<_>>()
            .windows(2)
            .filter(|pair| pair[0] != pair[1])
            .count();
        assert_eq!(changes, 7);
    }

    #[test]
    fn a_running_report_keeps_the_running_screen() {
        let (asking, _) = visit(status(), NOW);
        let reported = asking
            .clone()
            .reported(Report::Running(readings(None)), NOW);
        assert!(matches!(
            reported.phase,
            Phase::Running {
                age: Synced::Never,
                screen: Screen::Receive {
                    receive: Receive::Asking { .. },
                    ..
                },
                ..
            }
        ));
    }

    /// The menu screen keeping what the status screen `model` keeps.
    fn settings_of(model: Model) -> Model {
        let mut model = model;
        if let Phase::Running { screen, .. } = &mut model.phase
            && let Screen::Status(kept) = screen
        {
            *screen = Screen::Settings(core::mem::take(kept));
        }
        model
    }

    #[test]
    fn settings_on_the_status_screen_opens_the_settings_screen_and_back_returns() {
        let (away, _) = taps(status(), &[Button::Receive, Button::Address, Button::Back]);
        let (opened, request) = away.clone().tapped(Button::Settings, NOW);
        assert_eq!(request, None);
        assert_eq!(opened, settings_of(away.clone()));
        assert_eq!(opened.tapped(Button::Back, NOW), (away, None));
    }

    #[test]
    fn update_on_the_settings_screen_asks_and_back_returns_only_once_it_failed() {
        let settings = sample("settings").unwrap();
        let (asking, request) = settings.clone().tapped(Button::Update, NOW);
        assert_eq!(
            request,
            Some(Request::Update {
                epoch: PinEpoch::default()
            })
        );
        assert_eq!(asking, sample("update-restarting").unwrap());
        assert_eq!(Bar::on(&asking), Bar::Empty);
        assert_eq!(
            asking.clone().tapped(Button::Back, NOW),
            (asking.clone(), None)
        );
        let error = NoUpdate::Erase {
            reason: "ESP_ERR_FLASH_OP_FAIL".to_owned(),
        };
        let failed = asking.clone().answered(Answer::Update(error), NOW).0;
        assert_eq!(failed, sample("update-not-done").unwrap());
        assert_eq!(failed.tapped(Button::Back, NOW), (settings.clone(), None));
        let waits = asking.clone().ticked(Time(NOW.0 + ANSWER_WITHIN));
        assert_eq!(Bar::on(&waits), Bar::Empty);
        let later = Time(NOW.0 + RESTART_WITHIN);
        let unanswered = asking.ticked(later);
        assert_eq!(
            unanswered,
            sample("update-unanswered").unwrap().ticked(later)
        );
        assert_eq!(
            unanswered.tapped(Button::Back, later),
            (settings.ticked(later), None)
        );
    }

    #[test]
    fn the_status_screen_takes_neither_wi_fi_nor_update() {
        let status = status();
        for button in [Button::Update, Button::Wifi] {
            assert_eq!(status.clone().tapped(button, NOW), (status.clone(), None));
        }
    }

    #[test]
    fn wi_fi_on_the_settings_screen_opens_setup_and_back_returns_with_what_it_kept() {
        let (away, _) = taps(
            status(),
            &[
                Button::Receive,
                Button::Address,
                Button::Back,
                Button::Settings,
            ],
        );
        let (opened, request) = away.clone().tapped(Button::Wifi, NOW);
        assert_eq!(
            request,
            Some(Request::Scan {
                epoch: PinEpoch::default()
            })
        );
        assert!(matches!(
            &opened.phase,
            Phase::Running {
                screen: Screen::Setup { setup, .. },
                ..
            } if setup.leaves()
        ));
        assert_eq!(opened.tapped(Button::Back, NOW), (away, None));
    }

    #[test]
    fn wi_fi_on_the_halted_screen_asks_for_setup_and_shows_a_refusal() {
        let halted = sample("status-halted").unwrap();
        let (asking, request) = halted.tapped(Button::Wifi, NOW);
        assert_eq!(
            request,
            Some(Request::Setup {
                epoch: PinEpoch::default()
            })
        );
        let error = NoJoin::Store {
            reason: "ESP_ERR_NVS_NOT_ENOUGH_SPACE".to_owned(),
        };
        let refused = asking.answered(Answer::Setup(error.clone()), NOW).0;
        assert!(matches!(
            refused.phase,
            Phase::Halted {
                restart: Restart::Setup(Joining::Failed { error: shown }),
                ..
            } if shown == error
        ));
    }

    #[test]
    fn update_on_the_halted_screen_asks_and_a_refusal_shows_its_buttons_again() {
        let halted = sample("status-halted").unwrap();
        let (asking, request) = halted.clone().tapped(Button::Update, NOW);
        assert_eq!(
            request,
            Some(Request::Update {
                epoch: PinEpoch::default()
            })
        );
        assert_eq!(asking, sample("status-halted-updating").unwrap());
        assert_eq!(Bar::on(&asking), Bar::Empty);
        for button in [Button::Update, Button::Wifi] {
            assert_eq!(asking.clone().tapped(button, NOW), (asking.clone(), None));
        }
        let refused = sample("status-halted-not-updated").unwrap();
        assert_eq!(Bar::on(&refused), Bar::on(&halted));
        let (again, request) = refused.tapped(Button::Wifi, NOW);
        assert_eq!(
            request,
            Some(Request::Setup {
                epoch: PinEpoch::default()
            })
        );
        assert_eq!(again, halted.tapped(Button::Wifi, NOW).0);
    }

    #[test]
    fn a_repeated_halt_report_keeps_a_request_for_the_updater() {
        let (asking, _) = sample("status-halted").unwrap().tapped(Button::Update, NOW);
        for halt in [
            Halt::Config,
            Halt::Floor,
            Halt::Freshness,
            Halt::lease_refused(Some(1)),
            Halt::Other,
            Halt::Seed,
            Halt::StoreNotFound,
        ] {
            let report = Report::Halted {
                code: halt.into(),
                error: String::new(),
                on: halt,
            };
            let kept = asking.clone().reported(report, NOW);
            assert!(matches!(
                kept.phase,
                Phase::Halted {
                    on,
                    restart: Restart::Update(Updating::Asking { .. }),
                    ..
                } if on == halt
            ));
        }
    }

    #[test]
    fn a_halt_on_the_config_seed_version_or_freshness_cell_offers_only_update() {
        for on in [Halt::Config, Halt::Floor, Halt::Freshness, Halt::Seed] {
            let report = Report::Halted {
                code: on.into(),
                error: "halted".to_owned(),
                on,
            };
            let halted = Model::new(Some(Network::Mutinynet), report, NOW);
            assert_eq!(Bar::on(&halted), Bar::one(Button::Update));
            assert_eq!(
                halted.clone().tapped(Button::Wifi, NOW),
                (halted.clone(), None)
            );
            let (asking, request) = halted.tapped(Button::Update, NOW);
            assert_eq!(
                request,
                Some(Request::Update {
                    epoch: PinEpoch::default()
                })
            );
            let refused = asking
                .answered(Answer::Update(NoUpdate::Unsent(Unsent::Full)), NOW)
                .0;
            assert_eq!(Bar::on(&refused), Bar::one(Button::Update));
        }
    }

    #[test]
    fn a_repeated_halt_report_keeps_a_request_for_setup_unless_on_the_seed() {
        let halted = sample("status-halted").unwrap();
        let (asking, _) = halted.tapped(Button::Wifi, NOW);
        let restart = |on: Halt| match asking
            .clone()
            .reported(
                Report::Halted {
                    code: on.into(),
                    error: String::new(),
                    on,
                },
                NOW,
            )
            .phase
        {
            Phase::Halted { restart, .. } => Some(restart),
            Phase::Onboarding(_)
            | Phase::Running { .. }
            | Phase::Seed(_)
            | Phase::SeedLocked(_)
            | Phase::Setup(_)
            | Phase::SetupLocked(_)
            | Phase::Starting { .. }
            | Phase::Welcome(_) => None,
        };
        assert!(matches!(
            restart(Halt::Other),
            Some(Restart::Setup(Joining::Asking { .. }))
        ));
        assert_eq!(restart(Halt::Seed), Some(Restart::Idle));
    }

    fn sample(name: &str) -> Option<Model> {
        samples()
            .into_iter()
            .find(|sample| sample.name == name)
            .map(|sample| sample.model)
    }

    #[test]
    fn a_setup_report_keeps_the_setup_screen() {
        let failed = sample("setup-join-failed");
        let report = Report::Setup {
            back: false,
            filled: None,
            scan: Ok(Scan::default()),
        };
        assert_eq!(
            failed.clone().map(|model| model.reported(report, NOW)),
            failed
        );
    }

    #[test]
    fn a_seed_report_keeps_the_seed_screen() {
        let review = sample("seed-review");
        assert!(review.is_some());
        assert_eq!(
            review
                .clone()
                .map(|model| model.reported(Report::Seed { backup: None }, NOW)),
            review
        );
    }

    #[test]
    fn welcome_gives_way_to_seed_setup_and_returns_from_it() {
        let welcome = sample("welcome").unwrap();
        let seed = welcome.clone().reported(Report::Seed { backup: None }, NOW);
        assert_eq!(seed.phase, Phase::Seed(Seed::Start(None)));
        assert_eq!(seed.reported(Report::Welcome, NOW), welcome);
    }

    #[test]
    fn a_refused_mode_shows_why_and_outlasts_another_welcome_report() {
        let welcome = sample("welcome").unwrap();
        let refused = welcome
            .answered(Answer::Saved(Err(NoSave::Locked)), NOW)
            .0
            .reported(Report::Welcome, NOW);
        assert_eq!(refused.phase, Phase::Welcome(Some(NoSave::Locked)));
    }

    #[test]
    fn a_node_that_starts_running_shows_the_status_screen() {
        let starting = sample("status-starting").unwrap();
        let reported = starting.reported(Report::Running(readings(None)), NOW);
        assert!(matches!(
            reported.phase,
            Phase::Running {
                screen: Screen::Status(Kept::Nothing),
                ..
            }
        ));
    }

    #[test]
    fn a_halt_leaves_the_receive_screen_for_the_halted_one() {
        let mut halted = sample("status-halted").unwrap();
        let receive = sample("receive").unwrap();
        halted.last_peers = receive.last_peers;
        halted.last_synced_at = receive.last_synced_at;
        let error = match &halted.phase {
            Phase::Halted { error, .. } => Some(error.clone()),
            Phase::Onboarding(_)
            | Phase::Running { .. }
            | Phase::Seed(_)
            | Phase::SeedLocked(_)
            | Phase::Setup(_)
            | Phase::SetupLocked(_)
            | Phase::Starting { .. }
            | Phase::Welcome(_) => None,
        };
        assert_eq!(
            error.map(|error| receive.reported(
                Report::Halted {
                    code: DiagnosticCode::HaltOther,
                    error,
                    on: Halt::Other,
                },
                NOW
            )),
            Some(halted)
        );
    }

    #[test]
    fn the_first_report_gives_the_model_and_a_running_one_the_status_screen() {
        let starting = sample("status-starting").unwrap();
        let running = sample("status-running").unwrap();
        let network = Some(Network::Mutinynet);
        let heard = |mut model: Model| {
            model.pin_status(PinStatus::Unset, Duration::ZERO);
            model
        };
        let first = Model::new(network, Report::Starting(Step::Wifi), Time(Duration::ZERO));
        assert_eq!(heard(first), starting);
        let report = Report::Running(crate::sample::running());
        assert_eq!(heard(Model::new(network, report, NOW)), running);
    }

    #[test]
    fn a_starting_report_shows_the_step_with_its_spinner_at_now() {
        let starting = sample("status-starting").unwrap();
        let running = sample("status-running").unwrap();
        let reported = running.reported(Report::Starting(Step::Wifi), Time(Duration::ZERO));
        assert_eq!(reported, starting);
    }

    #[test]
    #[expect(clippy::too_many_lines, reason = "one arm per screen variant")]
    fn only_a_waiting_screen_changes_with_time() {
        let later = Time(NOW.0 + STEP);
        let setup_waits = |setup: &Setup| {
            matches!(
                setup,
                Setup {
                    networks: Networks::Asking { .. },
                    ..
                } | Setup {
                    view: View::Joining(Joining::Asking { .. }),
                    ..
                }
            )
        };
        let waiting = |model: &Model| match &model.phase {
            Phase::Halted { restart, .. } => restart.asking(),
            Phase::Running {
                screen: Screen::Activity { activity, .. },
                ..
            } => matches!(
                **activity,
                ActivityScreen::Asking { .. }
                    | ActivityScreen::Detail { .. }
                    | ActivityScreen::List(_)
            ),
            Phase::Running {
                screen: Screen::Bump { bump, .. },
                ..
            } => bump.clone().spinner_mut().is_some(),
            Phase::Running {
                screen: Screen::Invoice { invoicing, .. },
                ..
            } => matches!(invoicing, Invoicing::Asking { .. }),
            Phase::Running {
                screen: Screen::Pay { pay, .. },
                ..
            } => pay.clone().spinner_mut().is_some(),
            Phase::Running {
                screen: Screen::Receive { receive, .. },
                ..
            } => matches!(receive, Receive::Asking { .. }),
            Phase::Running {
                screen: Screen::Setup { setup, .. },
                ..
            }
            | Phase::Setup(setup) => setup_waits(setup),
            Phase::Running {
                screen:
                    Screen::Amount { .. }
                    | Screen::More(_)
                    | Screen::Settings(_)
                    | Screen::Status(_)
                    | Screen::Support { .. }
                    | Screen::Why { .. },
                ..
            }
            | Phase::Welcome(_) => false,
            Phase::Onboarding(screen) => screen.saving(),
            Phase::Running {
                screen: Screen::SeedBackup { reveal, .. },
                ..
            } => reveal.waiting(),
            Phase::Running {
                screen: Screen::Choosing { choosing, .. },
                ..
            } => choosing.saving(),
            Phase::Running {
                screen: Screen::Update { update, .. },
                ..
            } => update.asking(),
            Phase::Running {
                screen: Screen::Pin { pin, .. },
                ..
            } => pin.waiting(),
            Phase::Running {
                screen: Screen::Sweep { sweep, .. },
                ..
            } => sweep.clone().spinner_mut().is_some(),
            Phase::SeedLocked(unlock) => unlock.checking(),
            Phase::SetupLocked(gate) => gate.waiting(),
            Phase::Seed(seed) => matches!(
                seed,
                Seed::Creating { .. }
                    | Seed::Storing(Storing {
                        state: Stored::Asking { .. },
                        ..
                    })
            ),
            // The time zone screen's preview follows the clock.
            Phase::Running {
                screen: Screen::TimeZone { .. },
                ..
            }
            | Phase::Starting { .. } => true,
        };
        let (away, _) = taps(status(), &[Button::Receive, Button::Address, Button::Back]);
        let (amount_asking, _) = taps(away.clone(), &[Button::Receive]);
        assert!(
            samples()
                .into_iter()
                .map(|sample| sample.model)
                .chain([away, amount_asking])
                .all(|model| (model.clone().ticked(later) == model) != waiting(&model))
        );
    }

    fn rendered(model: &Model) -> crate::Frame {
        let mut frame = crate::Frame::new();
        crate::draw(model, &mut frame);
        frame
    }

    #[test]
    fn age_and_readings_changes_leave_receive_and_setup_shown_unchanged() {
        let receive = samples()
            .into_iter()
            .find(|sample| sample.name == "receive")
            .unwrap()
            .model;
        let setup_hand = samples()
            .into_iter()
            .find(|sample| sample.name == "setup-by-hand")
            .unwrap()
            .model;
        let setup_boot = samples()
            .into_iter()
            .find(|sample| sample.name == "setup-networks")
            .unwrap()
            .model;
        let later = at(120);
        let updated = Readings {
            held: None,
            offline: false,
            peers: 9,
            pending: Pending {
                closing: None,
                incoming: Some(Sats(23_457)),
                sending: None,
            },
            routing_paused: false,
            spendable: Sats(99_999),
            synced: Some(later),
            uncounted: false,
        };

        for base in [receive.clone(), setup_hand.clone()] {
            let ticked = base.clone().ticked(later);
            assert_ne!(ticked, base);
            assert!(base.same_shown(&ticked));
            assert_eq!(rendered(&base), rendered(&ticked));

            let reported = base
                .clone()
                .reported(Report::Running(updated.clone()), later);
            assert_ne!(reported, base);
            assert!(base.same_shown(&reported));
            assert_eq!(rendered(&base), rendered(&reported));
        }

        assert!(!setup_hand.same_shown(&setup_boot));

        let amount = sample("amount-typed").unwrap();
        let (amount_asking, _) = taps(
            status(),
            &[
                Button::Receive,
                Button::Address,
                Button::Back,
                Button::Receive,
            ],
        );
        let (amount_asking, _) = targets(amount_asking, keyed("20000"));
        assert_ne!(amount_asking, amount);
        assert!(amount.same_shown(&amount_asking));
        assert_eq!(rendered(&amount), rendered(&amount_asking));
        let amount_reported = amount
            .clone()
            .reported(Report::Running(updated.clone()), later);
        assert!(amount.same_shown(&amount_reported));
        assert_eq!(rendered(&amount), rendered(&amount_reported));
        assert!(!amount.same_shown(&sample("amount-empty").unwrap()));
        assert!(!amount.same_shown(&sample("amount-full").unwrap()));
        let receive_amount = sample("receive-address-amount").unwrap();
        assert!(!receive_amount.same_shown(&receive));
        let receive_amount_reported = receive_amount
            .clone()
            .reported(Report::Running(updated.clone()), later);
        assert!(receive_amount.same_shown(&receive_amount_reported));

        let status_base = status();
        let status_keeping = status_keeping();
        assert_ne!(status_base, status_keeping);
        assert!(status_base.same_shown(&status_keeping));
        assert_eq!(rendered(&status_base), rendered(&status_keeping));

        let status_resynced = status_base.clone().reported(
            Report::Running(Readings {
                synced: Some(Time(NOW.0.saturating_sub(Duration::from_secs(181)))),
                ..crate::sample::running()
            }),
            NOW,
        );
        assert_ne!(status_resynced, status_base);
        assert!(status_base.same_shown(&status_resynced));
        assert_eq!(rendered(&status_base), rendered(&status_resynced));

        let status_ticked = status_base.clone().ticked(later);
        assert!(!status_base.same_shown(&status_ticked));
        let status_reported = status_base.clone().reported(Report::Running(updated), NOW);
        assert!(!status_base.same_shown(&status_reported));
    }

    #[test]
    fn the_kept_address_survives_the_amount_screen() {
        let (shown, _) = visit(status(), NOW);
        let (back, _) = taps(
            shown.answered(answered(), NOW).0,
            &[Button::Back, Button::Receive],
        );
        let (typed, requests) =
            targets(back, keyed("20000").chain([Target::from(Button::Address)]));
        assert_eq!(requests, []);
        assert_eq!(Some(typed), sample("receive-address-amount"));
    }

    #[test]
    fn an_address_answer_during_amount_entry_is_kept() {
        let (amount, requests) = taps(
            status(),
            &[
                Button::Receive,
                Button::Address,
                Button::Back,
                Button::Receive,
            ],
        );
        assert_eq!(requests, [Request::Address]);
        let kept = amount.answered(answered(), NOW).0;
        assert!(matches!(
            &kept.phase,
            Phase::Running {
                screen: Screen::Amount {
                    entry: Entry::Sats(None),
                    local: LocalRate::Unwanted,
                    kept: Kept::Address(_),
                },
                ..
            }
        ));
        let (typed, requests) =
            targets(kept, keyed("20000").chain([Target::from(Button::Address)]));
        assert_eq!(requests, []);
        assert_eq!(Some(typed), sample("receive-address-amount"));
    }

    #[test]
    fn an_address_answer_during_pay_is_kept() {
        let (pay, requests) = taps(
            status(),
            &[Button::Receive, Button::Address, Button::Back, Button::Send],
        );
        assert_eq!(requests, [Request::Address]);
        let kept = pay.answered(answered(), NOW).0;
        assert!(matches!(
            &kept.phase,
            Phase::Running {
                screen: Screen::Pay {
                    pay: PayScreen::Camera { .. },
                    kept: Kept::Address(_),
                },
                ..
            }
        ));
        let (back, requests) = taps(kept, &[Button::Back, Button::Receive, Button::Address]);
        assert_eq!(requests, []);
        assert_eq!(Some(back), sample("receive"));
    }

    #[test]
    fn a_kept_address_request_times_out_during_pay() {
        let (pay, requests) = taps(
            status(),
            &[Button::Receive, Button::Address, Button::Back, Button::Send],
        );
        assert_eq!(requests, [Request::Address]);
        let timed_out = pay.ticked(Time(NOW.0 + ANSWER_WITHIN));
        assert!(matches!(
            &timed_out.phase,
            Phase::Running {
                screen: Screen::Pay {
                    kept: Kept::Nothing,
                    ..
                },
                ..
            }
        ));
    }

    #[test]
    fn back_drops_the_amount_not_the_address() {
        let shown = sample("receive-address-amount").unwrap();
        let (keeping, requests) = taps(shown, &[Button::Back]);
        assert_eq!(keeping, status_keeping());
        let (amount, _) = taps(keeping, &[Button::Receive]);
        assert!(matches!(
            &amount.phase,
            Phase::Running {
                screen: Screen::Amount {
                    entry: Entry::Sats(None),
                    local: LocalRate::Unwanted,
                    kept: Kept::Address(_),
                },
                ..
            }
        ));
        let (revisited, more) = taps(amount, &[Button::Address]);
        assert_eq!(requests.into_iter().chain(more).collect::<Vec<_>>(), []);
        assert_eq!(Some(revisited), sample("receive"));
        let (back, _) = taps(sample("amount-typed").unwrap(), &[Button::Back]);
        assert_eq!(back, status());
    }

    #[test]
    fn readings_differing_only_in_pending_are_not_shown_the_same() {
        use crate::boundary::{ClosingHold, PendingClosing};

        let base = status();
        let shown = |pending| {
            base.clone().reported(
                Report::Running(Readings {
                    pending,
                    ..crate::sample::running()
                }),
                NOW,
            )
        };
        let closing = |sats, held| {
            Some(PendingClosing {
                amount: Sats(sats),
                held,
            })
        };
        let models = [
            Pending {
                closing: None,
                incoming: None,
                sending: None,
            },
            Pending {
                closing: closing(0, None),
                incoming: None,
                sending: None,
            },
            Pending {
                closing: closing(1, None),
                incoming: None,
                sending: None,
            },
            Pending {
                closing: closing(1, Some(ClosingHold::HighFees)),
                incoming: None,
                sending: None,
            },
            Pending {
                closing: closing(1, Some(ClosingHold::TooSmall)),
                incoming: None,
                sending: None,
            },
            Pending {
                closing: None,
                incoming: Some(Sats(1)),
                sending: None,
            },
            Pending {
                closing: None,
                incoming: None,
                sending: Some(Sats(1)),
            },
        ]
        .map(shown);
        assert!(models.iter().enumerate().all(|(left, model)| {
            models
                .iter()
                .enumerate()
                .all(|(right, other)| model.same_shown(other) == (left == right))
        }));
        let same_held = Pending {
            closing: closing(1, Some(ClosingHold::HighFees)),
            incoming: None,
            sending: None,
        };
        assert!(shown(same_held).same_shown(&shown(same_held)));
    }

    #[test]
    fn readings_differing_only_in_uncounted_are_not_shown_the_same() {
        let base = status();
        let uncounted = |uncounted| {
            base.clone().reported(
                Report::Running(Readings {
                    uncounted,
                    ..crate::sample::running()
                }),
                NOW,
            )
        };
        assert!(!uncounted(false).same_shown(&uncounted(true)));
        assert!(uncounted(true).same_shown(&uncounted(true)));
    }

    #[test]
    fn readings_differing_only_in_routing_paused_are_not_shown_the_same() {
        let base = status();
        let paused = |routing_paused| {
            base.clone().reported(
                Report::Running(Readings {
                    routing_paused,
                    ..crate::sample::running()
                }),
                NOW,
            )
        };
        assert!(!paused(false).same_shown(&paused(true)));
        assert!(paused(true).same_shown(&paused(true)));
    }

    #[test]
    fn readings_differing_only_in_held_are_not_shown_the_same() {
        let base = status();
        let held = |held| {
            base.clone().reported(
                Report::Running(Readings {
                    held,
                    ..crate::sample::running()
                }),
                NOW,
            )
        };
        let [none, one, more] = [
            None,
            PositiveSats::new(Sats(1)),
            PositiveSats::new(Sats(12_000)),
        ]
        .map(held);
        assert!(!none.same_shown(&one) && !one.same_shown(&more) && !none.same_shown(&more));
        assert!(more.same_shown(&held(PositiveSats::new(Sats(12_000)))));
    }

    fn typed(sats: u64) -> Typed {
        Typed::try_from(Sats(sats)).unwrap()
    }

    fn invoice(sats: u64) -> Invoice {
        crate::fake::made(typed(sats), crate::fake::Route::Jit, NOW).unwrap()
    }

    fn invoiced(ticket: Ticket, sats: u64) -> Answer {
        Answer::Invoice {
            ticket,
            invoice: Ok(invoice(sats)),
        }
    }

    /// From the status screen at `now`: Receive, `digits`, then Invoice.
    fn ask(model: Model, digits: &str, now: Time) -> (Model, Option<Request>) {
        let (model, _) = model.tapped(Button::Receive, now);
        let model = keyed(digits).fold(model, |model, key| model.tapped(key, now).0);
        model.tapped(Button::Invoice, now)
    }

    fn invoicing(model: &Model) -> Option<&Invoicing> {
        match &model.phase {
            Phase::Running {
                screen: Screen::Invoice { invoicing, .. },
                ..
            } => Some(invoicing),
            _ => None,
        }
    }

    fn shown(ticket: Ticket, sats: u64) -> Invoicing {
        Invoicing::Shown {
            ticket,
            invoice: invoice(sats),
            fiat: None,
        }
    }

    #[test]
    fn invoice_asks_with_the_next_ticket_and_shows_its_answer() {
        let (model, request) = ask(status(), "20000", NOW);
        assert_eq!(
            request,
            Some(Request::Invoice {
                ticket: Ticket(0),
                amount: typed(20_000)
            })
        );
        assert_eq!(model.tickets, Ticket(1));
        assert!(matches!(
            invoicing(&model),
            Some(Invoicing::Asking {
                ticket: Ticket(0),
                ..
            })
        ));
        let answered = model.answered(invoiced(Ticket(0), 20_000), NOW).0;
        assert_eq!(invoicing(&answered), Some(&shown(Ticket(0), 20_000)));
    }

    #[test]
    fn a_late_answer_never_fills_a_newer_request() {
        let give_up = Time(NOW.0 + INVOICE_WITHIN);
        for (first, second) in [(20_000, 20_000), (20_000, 3_000)] {
            for gave_up in [false, true] {
                let (asked, _) = ask(status(), &first.to_string(), NOW);
                let now = if gave_up { give_up } else { NOW };
                let left = asked.ticked(now);
                assert_eq!(
                    matches!(invoicing(&left), Some(Invoicing::Unanswered)),
                    gave_up
                );
                let (back, _) = left.tapped(Button::Back, now);
                let (again, request) = ask(back, &second.to_string(), now);
                assert!(matches!(
                    request,
                    Some(Request::Invoice {
                        ticket: Ticket(1),
                        ..
                    })
                ));
                let old = invoiced(Ticket(0), first);
                let new = invoiced(Ticket(1), second);
                let old_first = again.clone().answered(old.clone(), now).0;
                assert_eq!(
                    old_first, again,
                    "{first} then {second}, gave up: {gave_up}"
                );
                let old_first = old_first.answered(new.clone(), now).0;
                let new_first = again.answered(new, now).0.answered(old, now).0;
                assert_eq!(invoicing(&old_first), Some(&shown(Ticket(1), second)));
                assert_eq!(new_first, old_first);
            }
        }
    }

    #[test]
    fn the_ticket_counter_survives_reports() {
        let (asked, _) = ask(status(), "20000", NOW);
        let halted = Report::Halted {
            code: DiagnosticCode::HaltOther,
            error: "stopped".to_owned(),
            on: Halt::Other,
        };
        let reported = asked
            .reported(Report::Running(crate::sample::running()), NOW)
            .reported(halted, NOW)
            .reported(Report::Starting(Step::Node), NOW)
            .reported(Report::Running(crate::sample::running()), NOW)
            .ticked(Time(NOW.0 + INVOICE_WITHIN));
        assert_eq!(reported.tickets, Ticket(1));
        let (_, request) = ask(reported, "3000", NOW);
        assert!(matches!(
            request,
            Some(Request::Invoice {
                ticket: Ticket(1),
                ..
            })
        ));
    }

    #[test]
    fn the_ticket_wraps_from_max_to_zero() {
        let last = Model {
            tickets: Ticket(u32::MAX),
            ..status()
        };
        let (asked, request) = ask(last, "20000", NOW);
        assert!(matches!(
            request,
            Some(Request::Invoice {
                ticket: Ticket(u32::MAX),
                ..
            })
        ));
        assert_eq!(asked.tickets, Ticket(0));
        assert_eq!(
            asked.clone().answered(invoiced(Ticket(0), 20_000), NOW).0,
            asked
        );
        let answered = asked.answered(invoiced(Ticket(u32::MAX), 20_000), NOW).0;
        assert_eq!(invoicing(&answered), Some(&shown(Ticket(u32::MAX), 20_000)));
    }

    #[test]
    fn a_duplicate_invoice_answer_changes_nothing() {
        let (asked, _) = ask(status(), "20000", NOW);
        let answered = asked.answered(invoiced(Ticket(0), 20_000), NOW).0;
        let refused = Answer::Invoice {
            ticket: Ticket(0),
            invoice: Err(NoInvoice::Busy),
        };
        assert_eq!(
            answered
                .clone()
                .answered(invoiced(Ticket(0), 20_000), NOW)
                .0,
            answered
        );
        assert_eq!(answered.clone().answered(refused, NOW).0, answered);
        assert_eq!(
            answered.clone().answered(invoiced(Ticket(0), 3_000), NOW).0,
            answered
        );
    }

    #[test]
    fn a_refusal_shows_why() {
        let (asked, _) = ask(status(), "20000", NOW);
        let busy = Answer::Invoice {
            ticket: Ticket(0),
            invoice: Err(NoInvoice::Busy),
        };
        let answered = asked.answered(busy, NOW).0;
        assert_eq!(
            invoicing(&answered),
            Some(&Invoicing::Failed {
                error: NoInvoice::Busy
            })
        );
    }

    #[test]
    fn invoice_is_disabled_while_the_keypad_is_empty() {
        let (empty, _) = status().tapped(Button::Receive, NOW);
        assert_eq!(
            empty.clone().tapped(Button::Invoice, NOW),
            (empty.clone(), None)
        );
        let invoice_button = Point::new(237, 444);
        assert_eq!(Target::at(&empty, invoice_button), None);
        let (typed, _) = targets(empty, keyed("5"));
        assert_eq!(
            Target::at(&typed, invoice_button),
            Some(Target::Button(Button::Invoice))
        );
    }

    #[test]
    fn the_kept_address_survives_the_invoice_screen() {
        let (asking, requests) = taps(status(), &[Button::Receive, Button::Address, Button::Back]);
        assert_eq!(requests, [Request::Address]);
        let (invoicing, _) = ask(asking, "20000", NOW);
        let kept = invoicing.answered(answered(), NOW).0;
        let (back, _) = kept.tapped(Button::Back, NOW);
        let (receive, requests) = taps(back, &[Button::Receive, Button::Address]);
        assert_eq!(requests, []);
        assert!(matches!(
            receive.phase,
            Phase::Running {
                screen: Screen::Receive {
                    receive: Receive::Address(_),
                    ..
                },
                ..
            }
        ));
        let (invoicing, _) = ask(receive.tapped(Button::Back, NOW).0, "3000", NOW);
        let (back, _) = invoicing.tapped(Button::Back, NOW);
        assert!(matches!(
            back.phase,
            Phase::Running {
                screen: Screen::Status(Kept::Address(_)),
                ..
            }
        ));
    }

    #[test]
    fn an_answer_after_the_deadline_without_a_tick_is_dropped() {
        let (asked, _) = ask(status(), "20000", NOW);
        let deadline = Time(NOW.0 + INVOICE_WITHIN);
        let just_before = Time(NOW.0 + INVOICE_WITHIN.saturating_sub(Duration::from_millis(1)));
        assert_eq!(
            asked
                .clone()
                .answered(invoiced(Ticket(0), 20_000), deadline)
                .0,
            asked
        );
        let answered = asked.answered(invoiced(Ticket(0), 20_000), just_before).0;
        assert_eq!(invoicing(&answered), Some(&shown(Ticket(0), 20_000)));
    }

    fn paid() -> Paid {
        Paid::new(Msat(19_800_000), Msat(200_000))
    }

    fn ended(ticket: Ticket, payment_hash: PaymentHash, end: Result<Paid, NoPayment>) -> Answer {
        Answer::Invoiced {
            ticket,
            payment_hash,
            end,
        }
    }

    /// The invoice screen showing ticket 0's invoice, its payment hash and its stated expiry.
    fn showing() -> (Model, PaymentHash, Time) {
        let (asked, _) = ask(status(), "20000", NOW);
        let invoice = invoice(20_000);
        let shown = asked.answered(invoiced(Ticket(0), 20_000), NOW).0;
        (shown, invoice.payment_hash(), invoice.expires())
    }

    const WRONG: PaymentHash = PaymentHash([0; 32]);

    #[test]
    fn received_shows_only_for_the_shown_ticket_and_hash() {
        let (shown, hash, _) = showing();
        let received = shown
            .clone()
            .answered(ended(Ticket(0), hash, Ok(paid())), NOW)
            .0;
        assert_eq!(
            invoicing(&received),
            Some(&Invoicing::Received {
                paid: paid(),
                fiat: None,
            })
        );
        for (ticket, hash) in [(Ticket(1), hash), (Ticket(0), WRONG), (Ticket(1), WRONG)] {
            let end = ended(ticket, hash, Ok(paid()));
            assert_eq!(shown.clone().answered(end, NOW).0, shown);
        }
        let (asking, _) = ask(status(), "20000", NOW);
        let unanswered = asking.clone().ticked(Time(NOW.0 + INVOICE_WITHIN));
        for model in [asking, unanswered, status()] {
            let end = ended(Ticket(0), hash, Ok(paid()));
            assert_eq!(model.clone().answered(end, NOW).0, model);
        }
    }

    #[test]
    fn the_code_hides_at_the_stated_expiry_and_a_late_paid_still_shows() {
        let (shown, hash, expires) = showing();
        let before = Time(expires.0.saturating_sub(Duration::from_nanos(1)));
        assert_eq!(invoicing(&shown.clone().ticked(before)), invoicing(&shown));
        let lapsed = shown.ticked(expires);
        assert_eq!(
            invoicing(&lapsed),
            Some(&Invoicing::Lapsed {
                ticket: Ticket(0),
                payment_hash: hash,
                fiat: None,
            })
        );
        assert_eq!(
            invoicing(&lapsed.clone().ticked(NOW)),
            invoicing(&lapsed),
            "a clock set back does not show the code again"
        );
        let late = lapsed
            .answered(ended(Ticket(0), hash, Ok(paid())), expires)
            .0;
        assert_eq!(
            invoicing(&late),
            Some(&Invoicing::Received {
                paid: paid(),
                fiat: None,
            })
        );
    }

    #[test]
    fn lapsed_waits_past_four_hours_for_paid_or_expired() {
        let (shown, hash, expires) = showing();
        let days = Time(expires.0 + Duration::from_hours(48));
        let lapsed = [Duration::from_hours(4), Duration::from_hours(5)]
            .into_iter()
            .fold(shown.ticked(expires), |model, after| {
                model.ticked(Time(expires.0 + after))
            })
            .ticked(days);
        assert!(matches!(invoicing(&lapsed), Some(Invoicing::Lapsed { .. })));
        let end = |end| {
            let ended = lapsed.clone().answered(ended(Ticket(0), hash, end), days).0;
            invoicing(&ended).cloned()
        };
        assert_eq!(
            end(Ok(paid())),
            Some(Invoicing::Received {
                paid: paid(),
                fiat: None,
            })
        );
        assert_eq!(end(Err(NoPayment::Expired)), Some(Invoicing::Expired));
    }

    #[test]
    fn every_end_from_shown_and_lapsed_has_its_state() {
        let (shown, hash, expires) = showing();
        let lapsed = shown.clone().ticked(expires);
        let reason = Reason::from("offline");
        let ends = [
            (
                Ok(paid()),
                Invoicing::Received {
                    paid: paid(),
                    fiat: None,
                },
            ),
            (Err(NoPayment::Expired), Invoicing::Expired),
            (
                Err(NoPayment::Node {
                    reason: reason.clone(),
                }),
                Invoicing::Unwatched { reason },
            ),
        ];
        for model in [shown, lapsed] {
            for (end, state) in &ends {
                let after = model
                    .clone()
                    .answered(ended(Ticket(0), hash, end.clone()), expires)
                    .0;
                assert_eq!(invoicing(&after), Some(state), "from {model:?}");
                let later = after.clone().ticked(Time(expires.0 + INVOICE_WITHIN));
                assert_eq!(invoicing(&later), Some(state), "it stays");
                let again = ended(Ticket(0), hash, Ok(paid()));
                assert_eq!(
                    after.clone().answered(again, expires).0,
                    after,
                    "it is final"
                );
            }
        }
    }

    #[test]
    fn a_wrong_hash_paid_after_lapse_is_dropped() {
        let (shown, hash, expires) = showing();
        let lapsed = shown.ticked(expires);
        for (ticket, hash) in [(Ticket(0), WRONG), (Ticket(1), hash)] {
            let end = ended(ticket, hash, Ok(paid()));
            assert_eq!(lapsed.clone().answered(end, expires).0, lapsed);
        }
    }

    #[test]
    fn back_after_lapse_drops_the_late_paid() {
        let (shown, hash, expires) = showing();
        let (back, _) = shown.ticked(expires).tapped(Button::Back, expires);
        assert!(matches!(
            back.phase,
            Phase::Running {
                screen: Screen::Status(_),
                ..
            }
        ));
        let end = || ended(Ticket(0), hash, Ok(paid()));
        assert_eq!(back.clone().answered(end(), expires).0, back);
        let (next, _) = ask(back, "20000", expires);
        let next = next.answered(invoiced(Ticket(1), 20_000), NOW).0;
        assert_eq!(
            next.clone().answered(end(), NOW).0,
            next,
            "the same hash under an older ticket"
        );
    }

    /// Ticket 0's invoice with its fee explained, its payment hash and its stated expiry.
    fn explaining() -> (Model, PaymentHash, Time) {
        let (shown, hash, expires) = showing();
        (shown.tapped(Target::Fee, NOW).0, hash, expires)
    }

    fn explained(model: &Model) -> Option<Sats> {
        match &model.phase {
            Phase::Running {
                screen: Screen::Why { fee, .. },
                ..
            } => Some((*fee).into()),
            _ => None,
        }
    }

    #[test]
    fn a_tap_on_the_fee_explains_it_and_code_returns_to_the_same_invoice() {
        let (shown, ..) = showing();
        let (why, request) = shown.clone().tapped(Target::Fee, NOW);
        assert_eq!((explained(&why), request), (Some(Sats(200)), None));
        assert_eq!(why.clone().tapped(Target::Fee, NOW), (why.clone(), None));
        assert_eq!(why.clone().tapped(Button::Back, NOW), (why.clone(), None));
        let (asked, _) = ask(status(), "3000", NOW);
        let other = asked.answered(invoiced(Ticket(0), 3_000), NOW).0;
        assert!(!why.same_shown(&other.tapped(Target::Fee, NOW).0));
        assert_eq!(why.tapped(Button::Code, NOW), (shown, None));
    }

    #[test]
    fn a_tap_on_the_fee_of_an_invoice_without_one_does_nothing() {
        let free = sample("invoice-channel").unwrap();
        assert_eq!(free.clone().tapped(Target::Fee, NOW), (free, None));
    }

    #[test]
    fn every_end_shows_at_once_from_the_explanation() {
        let (why, hash, _) = explaining();
        let reason = Reason::from("offline");
        let ends = [
            (
                Ok(paid()),
                Invoicing::Received {
                    paid: paid(),
                    fiat: None,
                },
            ),
            (Err(NoPayment::Expired), Invoicing::Expired),
            (
                Err(NoPayment::Node {
                    reason: reason.clone(),
                }),
                Invoicing::Unwatched { reason },
            ),
        ];
        for (end, state) in ends {
            let after = why
                .clone()
                .answered(ended(Ticket(0), hash, end.clone()), NOW)
                .0;
            assert_eq!(invoicing(&after), Some(&state));
        }
        for (ticket, hash) in [(Ticket(1), hash), (Ticket(0), WRONG)] {
            let other = ended(ticket, hash, Ok(paid()));
            assert_eq!(why.clone().answered(other, NOW).0, why);
        }
    }

    #[test]
    fn at_the_stated_expiry_neither_a_tick_nor_code_brings_the_code_back() {
        let (why, hash, expires) = explaining();
        let lapsed = Some(Invoicing::Lapsed {
            ticket: Ticket(0),
            payment_hash: hash,
            fiat: None,
        });
        let before = Time(expires.0.saturating_sub(Duration::from_millis(1)));
        assert_eq!(explained(&why.clone().ticked(before)), Some(Sats(200)));
        let ticked = why.clone().ticked(expires);
        assert_eq!(invoicing(&ticked), lapsed.as_ref());
        assert_eq!(ticked.clone().tapped(Button::Code, expires).0, ticked);
        assert_eq!(ticked.clone().tapped(Target::Fee, NOW).0, ticked);
        // A tap on Code that the next tick has not caught up with.
        let (tapped, _) = why.tapped(Button::Code, expires);
        assert_eq!(invoicing(&tapped), lapsed.as_ref());
        let (shown, ..) = showing();
        let (tapped, _) = shown.tapped(Target::Fee, expires);
        assert_eq!(invoicing(&tapped), lapsed.as_ref());
    }

    #[test]
    fn an_address_answered_under_the_explanation_is_kept() {
        let (receiving, _) = taps(status(), &[Button::Receive, Button::Address, Button::Back]);
        let (asked, _) = ask(receiving, "20000", NOW);
        let shown = asked.answered(invoiced(Ticket(0), 20_000), NOW).0;
        let (why, _) = shown.tapped(Target::Fee, NOW);
        let answered_why = why.clone().answered(answered(), NOW).0;
        assert_eq!(explained(&answered_why), Some(Sats(200)));
        assert_ne!(answered_why, why);
        assert!(answered_why.same_shown(&why));
        let (code, _) = answered_why.tapped(Button::Code, NOW);
        let (next, requests) = taps(code, &[Button::Back, Button::Receive, Button::Address]);
        assert_eq!(requests, []);
        assert!(matches!(
            next.phase,
            Phase::Running {
                screen: Screen::Receive {
                    receive: Receive::Address(_),
                    ..
                },
                ..
            }
        ));
    }

    #[test]
    fn invoice_screens_are_shown_the_same_only_when_drawn_the_same() {
        let jit = sample("invoice-jit").unwrap();
        let later = at(120);
        let reported = jit
            .clone()
            .reported(Report::Running(readings(Some(later))), later)
            .ticked(later);
        assert_ne!(reported, jit);
        assert!(jit.same_shown(&reported));
        assert_eq!(rendered(&jit), rendered(&reported));
        let kept = match jit.clone().phase {
            Phase::Running {
                age,
                readings,
                screen: Screen::Invoice { invoicing, .. },
            } => Some(Model {
                phase: Phase::Running {
                    age,
                    readings,
                    screen: Screen::Invoice {
                        invoicing,
                        kept: Kept::Asking { since: NOW },
                    },
                },
                ..jit.clone()
            }),
            _ => None,
        };
        assert!(kept.is_some_and(|kept| jit.same_shown(&kept)));
        ["invoice-channel", "invoice-asking", "invoice-failed"]
            .iter()
            .filter_map(|name| sample(name))
            .for_each(|other| assert!(!jit.same_shown(&other)));
        let ends: Vec<_> = samples()
            .into_iter()
            .filter(|sample| sample.name.starts_with("invoice-"))
            .map(|sample| (sample.name, rendered(&sample.model), sample.model))
            .collect();
        assert_eq!(ends.len(), 18);
        for (name, frame, model) in &ends {
            for (other, other_frame, other_model) in &ends {
                let same = name == other;
                assert_eq!(model.same_shown(other_model), same, "{name} and {other}");
                assert_eq!(frame == other_frame, same, "{name} and {other} drawn");
            }
        }
        let asking = sample("invoice-asking").unwrap();
        let stepped = asking.clone().ticked(Time(NOW.0 + STEP));
        assert!(!asking.same_shown(&stepped));
    }

    #[test]
    fn a_regtest_network_has_its_prefixes_and_differs_from_mutinynet() {
        assert_eq!(Network::Regtest.hrp(), hrp::BCRT);
        assert_eq!(Network::Regtest.invoice_prefix(), "lnbcrt");
        assert_eq!(Network::Regtest.to_string(), "regtest");
        let mutinynet = sample("status-running").unwrap();
        let regtest = Model {
            network: Some(Network::Regtest),
            ..mutinynet.clone()
        };
        assert!(!mutinynet.same_shown(&regtest));
    }

    /// A till's amount screen in US dollars, `digits` typed, on a rate quoted at [`NOW`].
    fn till(digits: &str) -> Model {
        let mut model = status();
        model.set_preferences(Preferences {
            currency: Currency::Usd,
            balance: BalanceDisplay::Shown,
            mode: DeviceMode::Merchant,
            ..Preferences::default()
        });
        model.set_rates(crate::fake::sample_rates(NOW));
        let (opened, _) = model.tapped(Button::Receive, NOW);
        targets(opened, keyed(digits)).0
    }

    fn entry(model: &Model) -> Option<Entry> {
        match &model.phase {
            Phase::Running {
                screen: Screen::Amount { entry, .. },
                ..
            } => Some(*entry),
            _ => None,
        }
    }

    fn after(seconds: u64) -> Time {
        Time(NOW.0 + Duration::from_secs(seconds))
    }

    /// A till's open amount screen once a late save makes the board a personal wallet, which
    /// is the only way a fiat entry gets an Address.
    fn switched(mut model: Model) -> Model {
        model.set_preferences(Preferences {
            currency: Currency::Usd,
            balance: BalanceDisplay::Shown,
            mode: DeviceMode::Personal,
            ..Preferences::default()
        });
        model
    }

    /// The second menu page of a board in `mode`.
    fn more(mode: DeviceMode) -> Model {
        let mut model = status();
        model.set_preferences(Preferences {
            balance: BalanceDisplay::Shown,
            currency: Currency::Sats,
            mode,
            ..Preferences::default()
        });
        taps(model, &[Button::Settings, Button::More]).0
    }

    #[test]
    fn a_till_has_no_address_on_its_amount_screen() {
        for digits in ["", "450"] {
            let typed = till(digits);
            let tapped = typed.clone().tapped(Button::Address, NOW);
            assert_eq!(tapped, (typed, None), "{digits:?}");
        }
    }

    #[test]
    fn a_tills_deposit_shows_the_address_with_no_amount_and_asks_once() {
        let (deposit, request) = more(DeviceMode::Merchant).tapped(Button::Deposit, NOW);
        assert_eq!(request, Some(Request::Address));
        assert!(matches!(
            deposit.phase,
            Phase::Running {
                screen: Screen::Receive {
                    receive: Receive::Asking { .. },
                    amount: None,
                },
                ..
            }
        ));
        let (again, requests) = taps(
            deposit,
            &[
                Button::Back,
                Button::Settings,
                Button::More,
                Button::Deposit,
            ],
        );
        assert_eq!(requests, []);
        assert!(matches!(
            again.phase,
            Phase::Running {
                screen: Screen::Receive { amount: None, .. },
                ..
            }
        ));
    }

    #[test]
    fn a_till_with_no_pin_hides_and_shows_its_balance_at_once() {
        for shown in [BalanceDisplay::Shown, BalanceDisplay::Hidden] {
            let mut till = more(DeviceMode::Merchant);
            till.set_preferences(Preferences {
                balance: shown,
                ..till.preferences
            });
            let (saving, request) = till.tapped(Button::HideBalance(shown), NOW);
            assert!(
                matches!(
                    request,
                    Some(Request::SetBalanceDisplay { balance, .. }) if balance == shown.toggled()
                ),
                "{request:?}"
            );
            assert!(matches!(
                saving.phase,
                Phase::Running {
                    screen: Screen::Choosing { .. },
                    ..
                }
            ));
        }
    }

    #[test]
    fn a_personal_wallet_has_no_hide_balance() {
        let page = more(DeviceMode::Personal);
        let hide = Button::HideBalance(BalanceDisplay::Shown);
        assert_eq!(page.clone().tapped(hide, NOW), (page, None));
    }

    #[test]
    fn a_pin_set_or_removed_redraws_the_status_screen_but_a_lockout_tick_does_not() {
        let unset = status();
        let mut set = unset.clone();
        set.pin_status(
            PinStatus::Set {
                locked_for: Duration::from_secs(30),
            },
            Duration::ZERO,
        );
        assert!(!unset.same_shown(&set));
        let mut ticked = set.clone();
        ticked.tick_mono(Duration::from_secs(1));
        assert!(set.same_shown(&ticked));
    }

    #[test]
    fn a_personal_wallet_has_no_deposit() {
        let page = more(DeviceMode::Personal);
        assert_eq!(page.clone().tapped(Button::Deposit, NOW), (page, None));
    }

    #[test]
    fn a_fiat_amount_asks_for_its_sats() {
        let typed = Typed::try_from(Sats(9_327)).unwrap();
        let (_, request) = till("450").tapped(Button::Invoice, NOW);
        assert!(matches!(request, Some(Request::Invoice { amount, .. }) if amount == typed));
        let (receive, _) = switched(till("450")).tapped(Button::Address, NOW);
        assert!(matches!(
            receive.phase,
            Phase::Running {
                screen: Screen::Receive { amount, .. },
                ..
            } if amount == Some(typed)
        ));
    }

    #[test]
    fn a_tap_that_beats_the_tick_cannot_use_an_expired_rate() {
        for button in [Button::Invoice, Button::Address] {
            let typed = match button {
                Button::Address => switched(till("450")),
                _ => till("450"),
            };
            let (refused, request) = typed.tapped(button, after(3_601));
            assert_eq!(request, None, "{button:?}");
            assert!(
                matches!(
                    entry(&refused),
                    Some(Entry::Fiat {
                        freshness: RateFreshness::Unavailable,
                        minor: 450,
                        ..
                    })
                ),
                "{button:?}"
            );
        }
        let (amountless, request) = switched(till("")).tapped(Button::Address, after(3_601));
        assert_eq!(request, Some(Request::Address));
        assert!(matches!(
            amountless.phase,
            Phase::Running {
                screen: Screen::Receive { amount: None, .. },
                ..
            }
        ));
    }

    #[test]
    fn a_rate_ageing_redraws_the_amount_screen() {
        let fresh = till("450");
        let stale = fresh.clone().ticked(after(900));
        let expired = fresh.clone().ticked(after(3_601));
        assert!(fresh.same_shown(&fresh.clone().ticked(after(899))));
        assert!(!fresh.same_shown(&stale));
        assert!(!stale.same_shown(&expired));
        assert_ne!(rendered(&fresh), rendered(&stale));
        assert_ne!(rendered(&stale), rendered(&expired));
    }

    #[test]
    fn newer_rates_do_not_move_under_an_open_amount_screen() {
        let mut typed = till("450");
        let opened = entry(&typed);
        typed.set_rates(crate::fake::sample_rates(after(600)));
        assert_eq!(entry(&typed.ticked(NOW)), opened);
    }

    #[test]
    fn the_unit_toggle_clears_the_amount_and_comes_back_to_the_same_rate() {
        let (sat, _) = till("450").tapped(Target::Unit, NOW);
        assert_eq!(entry(&sat), Some(Entry::Sats(None)));
        let (fiat, _) = targets(sat, keyed("5"));
        let (fiat, _) = fiat.tapped(Target::Unit, NOW);
        assert_eq!(entry(&fiat), entry(&till("")));
    }

    /// The quote [`till`]'s `450` freezes.
    fn usd_450() -> FiatQuote {
        FiatQuote {
            currency: Currency::Usd,
            minor: 450,
            sats: typed(9_327),
        }
    }

    /// The till's invoice for `USD 4.50`, shown, after its rate has moved.
    fn till_showing() -> (Model, PaymentHash, Time) {
        let (mut asked, _) = till("450").tapped(Button::Invoice, NOW);
        let moved = CurrencyQuote {
            rate: NonZeroU128::new(2 * 4_824_647).unwrap(),
            quoted_at: after(600),
        };
        asked.set_rates(crate::fake::sample_rates(after(600)).with(Currency::Usd, moved));
        let invoice = invoice(9_327);
        let shown = asked.answered(invoiced(Ticket(0), 9_327), NOW).0;
        (shown, invoice.payment_hash(), invoice.expires())
    }

    fn received_fiat() -> Invoicing {
        Invoicing::Received {
            paid: paid(),
            fiat: Some(usd_450()),
        }
    }

    #[test]
    fn a_fiat_invoice_keeps_what_it_was_asked_for_through_the_fees_explanation() {
        let (shown, ..) = till_showing();
        let shown = switched(shown);
        assert_eq!(invoicing(&shown).and_then(Invoicing::fiat), Some(usd_450()));
        let (why, _) = shown.clone().tapped(Target::Fee, NOW);
        assert!(explained(&why).is_some());
        let (code, _) = why.ticked(NOW).tapped(Button::Code, NOW);
        assert_eq!(invoicing(&code), invoicing(&shown));
    }

    #[test]
    fn a_tills_charging_invoice_shows_no_fee_and_explains_none() {
        let (till, ..) = till_showing();
        let fee_line = Point::new(160, 390);
        assert_eq!(till.clone().tapped(Target::Fee, NOW), (till.clone(), None));
        assert_eq!(Target::at(&till, fee_line), None);
        let wallet = switched(till.clone());
        assert_eq!(Target::at(&wallet, fee_line), Some(Target::Fee));
        assert!(explained(&wallet.clone().tapped(Target::Fee, NOW).0).is_some());
        assert_ne!(rendered(&till), rendered(&wallet));
    }

    #[test]
    fn a_payment_arriving_under_the_explanation_keeps_the_fiat_quote() {
        let (shown, hash, _) = till_showing();
        let (why, _) = switched(shown).tapped(Target::Fee, NOW);
        let after = why.answered(ended(Ticket(0), hash, Ok(paid())), NOW).0;
        assert_eq!(invoicing(&after), Some(&received_fiat()));
    }

    #[test]
    fn a_late_payment_after_the_lapse_keeps_the_fiat_quote() {
        let (shown, hash, expires) = till_showing();
        let lapsed = shown.ticked(expires);
        assert!(matches!(invoicing(&lapsed), Some(Invoicing::Lapsed { .. })));
        let late = lapsed
            .answered(ended(Ticket(0), hash, Ok(paid())), expires)
            .0;
        assert_eq!(invoicing(&late), Some(&received_fiat()));
    }

    #[expect(
        clippy::too_many_lines,
        reason = "exercises parse -> tiers preflight -> custom keypad -> custom preflight through Model::answered"
    )]
    #[test]
    fn screen_answered_routes_onchain_preflight_tiers_and_custom_answers() {
        let model = status();
        let (camera, _) = model.tapped(Button::Send, NOW);
        let (parsing, parse_req) = camera.scanned(
            crate::pay::ScanText::new(
                "bitcoin:tb1qghfhmd4zh7ncpmxl3qzhmq566jk8ckq4gafnmg?amount=0.0005",
            )
            .unwrap(),
            NOW,
        );
        let Some(Request::ParseInvoice {
            ticket: parse_t, ..
        }) = parse_req
        else {
            panic!("expected ParseInvoice");
        };
        let (loading, preflight_req) = parsing.answered(
            Answer::Parsed {
                parsed: Ok(crate::pay::ParsedDestination::OnChain(
                    crate::onchain::ParsedOnchain {
                        address: "tb1qghfhmd4zh7ncpmxl3qzhmq566jk8ckq4gafnmg".to_owned(),
                        asked: Some(Sats(50_000)),
                    },
                )),
                ticket: parse_t,
            },
            NOW,
        );
        let Some(Request::PreflightOnchainTiers {
            ticket: tiers_t, ..
        }) = preflight_req
        else {
            panic!("expected PreflightOnchainTiers");
        };
        let tier = |kvb, fee, below| crate::onchain::TierQuote {
            below_estimate: below,
            outcome: crate::onchain::TierOutcome::Available {
                amount: Sats(50_000),
                fee: Sats(fee),
            },
            over_limit: false,
            rate: crate::onchain::SatPerKvb::new(kvb).unwrap(),
        };
        let quotes = Box::new(crate::onchain::TiersQuote {
            all_tiers_equal: false,
            fast: tier(5_000, 900, false),
            limit: crate::onchain::SatPerKvb::new(25_000).unwrap(),
            normal: tier(2_000, 360, false),
            slow: tier(1_000, 180, true),
        });
        let (confirm, _) = loading.answered(
            Answer::OnchainTiersPreflight {
                outcome: Ok(quotes),
                ticket: tiers_t,
            },
            NOW,
        );
        assert!(matches!(
            &confirm.phase,
            Phase::Running {
                screen: Screen::Pay {
                    pay: PayScreen::Onchain(onchain),
                    ..
                },
                ..
            } if matches!(
                onchain.stage,
                crate::onchain::OnchainStage::Confirm {
                    preflight: crate::onchain::ConfirmPreflight::Tiers { .. },
                    ..
                }
            )
        ));
        let (custom_pad, _) = confirm.tapped(Button::CustomFee, NOW);
        let (typed, _) = custom_pad.tapped(Target::Key(Key::Char('1')), NOW);
        let (loading_custom, custom_req) = typed.tapped(Button::Next, NOW);
        let Some(Request::PreflightOnchainCustom {
            ticket: custom_t, ..
        }) = custom_req
        else {
            panic!("expected PreflightOnchainCustom");
        };
        let (custom_shown, _) = loading_custom.answered(
            Answer::OnchainCustomPreflight {
                outcome: Ok(crate::onchain::CustomQuote {
                    amount: Sats(50_000),
                    below_estimate: true,
                    estimate: crate::onchain::SatPerKvb::new(2_000).unwrap(),
                    fee: Sats(180),
                    over_limit: false,
                    rate: crate::onchain::SatPerKvb::new(1_000).unwrap(),
                }),
                ticket: custom_t,
            },
            NOW,
        );
        assert!(matches!(
            &custom_shown.phase,
            Phase::Running {
                screen: Screen::Pay {
                    pay: PayScreen::Onchain(onchain),
                    ..
                },
                ..
            } if matches!(
                onchain.stage,
                crate::onchain::OnchainStage::Confirm {
                    preflight: crate::onchain::ConfirmPreflight::Custom { .. },
                    ..
                }
            )
        ));
    }

    #[test]
    fn holds_sweeps_blocks_during_pay_bump_and_sweep_confirm_and_clears_on_sleep_lock() {
        let mut model = status();
        assert!(!model.holds_sweeps());

        let (pay, _) = model.clone().tapped(Button::Send, NOW);
        assert!(pay.holds_sweeps());

        let mut locked_pay = pay;
        locked_pay.pin_status(
            PinStatus::Set {
                locked_for: Duration::ZERO,
            },
            Duration::ZERO,
        );
        locked_pay.lock_now();
        assert!(!locked_pay.holds_sweeps());

        model.pin_status(PinStatus::Unset, Duration::ZERO);
        model.set_preferences(Preferences {
            mode: DeviceMode::Merchant,
            ..Preferences::default()
        });
        let (settings, _) = model.clone().tapped(Button::Settings, NOW);
        let (more, _) = settings.tapped(Button::More, NOW);

        // Unconfigured with PIN unset -> SetForSweep immediately -> SetPin -> ReadSweep -> Off.
        let (set_pin, req) = more.tapped(Button::AutoSweep, NOW);
        assert_eq!(req, None);
        assert!(matches!(
            set_pin.phase,
            Phase::Running {
                screen: Screen::Pin { ref pin, .. },
                ..
            } if matches!(**pin, PinScreen::SetForSweep(_))
        ));
        let mut typed = set_pin;
        let mut after_pin = None;
        for d in "123456123456".chars() {
            let (next, r) = typed.tapped(Target::Key(Key::Char(d)), NOW);
            typed = next;
            if let Some(Request::SetPin { ticket, .. }) = r {
                let (loading, next_req) = typed.answered(
                    Answer::PinSet {
                        outcome: Ok(()),
                        ticket,
                    },
                    NOW,
                );
                let Some(Request::ReadSweep {
                    ticket: read_ticket,
                    ..
                }) = next_req
                else {
                    panic!("expected ReadSweep after SetForSweep");
                };
                let (off, _) = loading.answered(
                    Answer::SweepState {
                        outcome: Ok(crate::SweepConfig::Off),
                        ticket: read_ticket,
                    },
                    NOW,
                );
                assert!(!off.holds_sweeps());
                let (type_screen, _) = off.tapped(Button::TypeAddress, NOW);
                assert!(type_screen.holds_sweeps());
                let mut entered = type_screen;
                for ch in "till@example.com".chars() {
                    entered = entered.tapped(Target::Key(Key::Char(ch)), NOW).0;
                }
                let (resolving, req) = entered.tapped(Button::Next, NOW);
                assert!(matches!(req, Some(Request::ResolveSweep { .. })));
                assert!(resolving.holds_sweeps());
                after_pin = Some(resolving);
                break;
            }
        }
        assert!(after_pin.is_some());

        // Configured with PIN unset -> ReadSweep directly so the owner can inspect or remove.
        model.set_sweep_configured(true);
        let (settings, _) = model.tapped(Button::Settings, NOW);
        let (more, _) = settings.tapped(Button::More, NOW);
        let (loading, req) = more.tapped(Button::AutoSweep, NOW);
        let Some(Request::ReadSweep { ticket, .. }) = req else {
            panic!("expected ReadSweep for configured sweep with PIN unset");
        };
        let (paused, _) = loading.answered(
            Answer::SweepState {
                outcome: Ok(crate::SweepConfig::Paused {
                    target: crate::SweepTargetText::new("till@example.com").unwrap(),
                }),
                ticket,
            },
            NOW,
        );
        let (needs_pin, req) = paused.tapped(Button::Resume, NOW);
        assert_eq!(req, None);
        assert!(matches!(
            needs_pin.phase,
            Phase::Running {
                screen: Screen::Pin { ref pin, .. },
                ..
            } if matches!(**pin, PinScreen::SetForSweep(_))
        ));
    }

    #[test]
    fn personal_more_shows_auto_sweep_only_when_configured() {
        let mut model = status();
        let (settings, _) = model.clone().tapped(Button::Settings, NOW);
        let (more_unconfigured, _) = settings.tapped(Button::More, NOW);
        assert_ne!(
            crate::target::Target::at(&more_unconfigured, Point::new(235, 224)),
            Some(Target::Button(Button::AutoSweep))
        );

        model.set_sweep_configured(true);
        let (settings, _) = model.tapped(Button::Settings, NOW);
        let (more_configured, _) = settings.tapped(Button::More, NOW);
        assert_eq!(
            crate::target::Target::at(&more_configured, Point::new(235, 224)),
            Some(Target::Button(Button::AutoSweep))
        );
    }
}
