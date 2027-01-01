//! Specs 01, 06 and 07: the PIN-gated Auto-sweep screens, camera scan, typed address entry,
//! live validation, confirmation, pause/resume, manual sweep trigger, and removal.

use core::fmt;
use core::time::Duration;

use embedded_graphics::prelude::{Point, Size};
use embedded_graphics::primitives::Rectangle;

use crate::amount::Sats;
use crate::boundary::{Elsewhere, Request, Ticket, Unsent};
use crate::button::{self, Bar, Button, Shown};
use crate::causes::chain;
use crate::frame::Frame;
use crate::keyboard::{self, Key, Typing};
use crate::layout::{Body, LINE, LINE_HEIGHT, MARGIN, SUBTITLE, text, title};
use crate::mode::DeviceMode;
use crate::model::{Time, waiting, within};
use crate::pay::{CameraError, ScanText, draw_viewfinder, guard_elapsed};
use crate::pin::PinEpoch;
use crate::spinner::Spinner;
use crate::status::SPINNER;
use crate::style::{ACCENT, BAD, BODY_FONT, GOOD, MUTED, TEXT, WAIT};
use crate::target::Target;
use crate::text::columns;

/// Maximum UTF-8 byte length of a sweep address or LNURL target.
pub const SWEEP_TARGET_MAX: usize = 256;

/// How long `SweepScreen::Resolving` waits for `resolve_lnurl` + `prepare_lnurl_send` (two 15 s
/// HTTP deadlines plus 5 s margin).
pub const SWEEP_RESOLVE_WITHIN: Duration = Duration::from_secs(35);

/// Non-empty sweep target text (at most [`SWEEP_TARGET_MAX`] UTF-8 bytes), redacting `Debug` so
/// targets never leak into logs or panic output.
#[derive(Clone, Eq, PartialEq)]
pub struct SweepTargetText(String);

impl SweepTargetText {
    pub fn new(raw: &str) -> Result<Self, NoSweep> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(NoSweep::InvalidAddress);
        }
        if trimmed.len() > SWEEP_TARGET_MAX {
            return Err(NoSweep::TooLong);
        }
        if trimmed.bytes().any(|b| b.is_ascii_control()) {
            return Err(NoSweep::InvalidAddress);
        }
        Ok(Self(trimmed.to_owned()))
    }

    /// Fixed valid sample text for UI golden fixtures.
    pub(crate) fn sample(raw: &str) -> Self {
        Self(raw.to_owned())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SweepTargetText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for SweepTargetText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SweepTargetText(<redacted>)")
    }
}

/// Verified sweep target preview returned before enabling auto-sweep; `Debug` is redacted.
#[derive(Clone, Eq, PartialEq)]
pub struct SweepPreview {
    pub max_sendable: Sats,
    pub min_sendable: Sats,
    pub target: SweepTargetText,
}

impl fmt::Debug for SweepPreview {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SweepPreview")
            .field("max_sendable", &self.max_sendable)
            .field("min_sendable", &self.min_sendable)
            .field("target", &"<redacted>")
            .finish()
    }
}

/// Plain-language failure reason shown inside the PIN-gated `Auto-sweep` screen.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SweepUiReason {
    AddressRejected,
    CouldNotRoute,
    Failed,
    RangeUnsupported,
    ServerUnreachable,
    ServiceRefused,
    WaitingForChannel,
}

impl SweepUiReason {
    #[must_use]
    pub const fn copy(self) -> &'static str {
        match self {
            Self::AddressRejected => "Address was rejected by the server",
            Self::CouldNotRoute => "Could not find a payment route; will retry",
            Self::Failed => "Last sweep failed",
            Self::RangeUnsupported => "Address does not accept whole-sat sweeps",
            Self::ServerUnreachable => "Could not reach the address server; will retry",
            Self::ServiceRefused => "Address service refused the request; will retry",
            Self::WaitingForChannel => "Waiting for funds to settle",
        }
    }
}

/// Latest observable background sweep status for an active policy.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SweepUiStatus {
    #[default]
    Idle,
    Refused(SweepUiReason),
    Sending,
    Sent {
        amount: Sats,
    },
    Unfollowed,
}

/// Current persisted and live state of auto-sweep returned by gated `Request::ReadSweep`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SweepConfig {
    Active {
        status: SweepUiStatus,
        target: SweepTargetText,
    },
    Damaged,
    Off,
    Paused {
        target: SweepTargetText,
    },
}

/// Result of a policy mutation (`SaveSweep`, `SetSweepEnabled`, `RemoveSweep`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SweepChanged {
    pub config: SweepConfig,
    /// True if an earlier sweep send was already admitted when the policy changed.
    pub in_flight: bool,
}

/// Typed refusal for auto-sweep actions; never carries raw targets or untrusted service text.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum NoSweep {
    #[error("This wallet address was rejected")]
    AddressRejected,
    #[error("Busy; try again in a moment")]
    Busy,
    #[error("Auto-sweep is busy; try again")]
    Elsewhere(#[source] Elsewhere),
    #[error("Enter a Lightning address like name@wallet.com")]
    InvalidAddress,
    #[error("This wallet address does not accept whole-sat sweeps")]
    InvalidRange,
    #[error("Locked: enter the PIN again")]
    Locked,
    #[error("This wallet address limit is below 1,000 sats")]
    MaxTooLow,
    #[error("Auto-sweep is only available in Shop Till mode")]
    NotMerchant,
    #[error("No auto-sweep address is saved")]
    NotSet,
    #[error("PIN storage unreadable")]
    PinDamaged,
    #[error("Set an owner PIN first")]
    PinUnset,
    #[error("Could not reach the server. Check Wi-Fi and try again.")]
    ServerUnreachable,
    #[error("Address service rejected the request.")]
    ServiceRefused,
    #[error("Address check expired; scan or enter it again")]
    Stale,
    #[error("Could not save change; it may turn back on after restart")]
    Storage,
    #[error("Address is too long (max 256 characters)")]
    TooLong,
    #[error("Could not reach auto-sweep")]
    Unsent(#[source] Unsent),
    #[error("This wallet address isn't supported yet.")]
    Unsupported,
    #[error("This wallet address is for another network")]
    WrongNetwork,
}

/// Inline status banner shown on `Auto-sweep` screens after an action or error.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SweepNotice {
    Error(NoSweep),
    PausedInFlight,
    RemovedInFlight,
    ReplacedInFlight,
    SweepRequested,
    TimedOut,
}

impl SweepNotice {
    fn text(&self) -> (String, embedded_graphics::pixelcolor::Rgb565) {
        match self {
            Self::Error(error) => (chain(error), BAD),
            Self::PausedInFlight => (
                "Auto-sweep paused. A sweep already started may still complete. Check Activity."
                    .to_owned(),
                WAIT,
            ),
            Self::RemovedInFlight => (
                "Auto-sweep removed. A sweep already started may still complete. Check Activity."
                    .to_owned(),
                WAIT,
            ),
            Self::ReplacedInFlight => (
                "Auto-sweep updated. A sweep already started may still complete. Check Activity."
                    .to_owned(),
                WAIT,
            ),
            Self::SweepRequested => ("Sweep requested. Check Activity.".to_owned(), GOOD),
            Self::TimedOut => ("Timed out; try again".to_owned(), BAD),
        }
    }
}

/// What a `Saving` transition is waiting on, so its completion picks the right in-flight notice.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SweepSaveKind {
    Pause,
    Remove,
    Resume,
    Save,
}

/// The PIN-gated Auto-sweep flow.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SweepScreen {
    Active {
        notice: Option<SweepNotice>,
        status: SweepUiStatus,
        target: SweepTargetText,
    },
    Camera {
        started: Time,
    },
    CameraFailed {
        reason: String,
    },
    Confirm {
        entered_at: Time,
        preview: Box<SweepPreview>,
        ready: bool,
        resolve_ticket: Ticket,
    },
    Damaged {
        notice: Option<SweepNotice>,
    },
    Failed {
        error: NoSweep,
    },
    Loading {
        since: Time,
        spinner: Spinner,
        ticket: Ticket,
    },
    Off {
        notice: Option<SweepNotice>,
    },
    Paused {
        notice: Option<SweepNotice>,
        target: SweepTargetText,
    },
    Removing {
        entered_at: Time,
        ready: bool,
    },
    Resolving {
        since: Time,
        spinner: Spinner,
        target: SweepTargetText,
        ticket: Ticket,
    },
    Saving {
        kind: SweepSaveKind,
        since: Time,
        spinner: Spinner,
        ticket: Ticket,
    },
    Type {
        notice: Option<SweepNotice>,
        typing: Typing,
    },
}

/// What a tap or scan on `SweepScreen` asks the enclosing `Model` to do.
pub(crate) enum SweepAction {
    /// Leave Auto-sweep back to `More`, optionally emitting a request (such as cancel).
    Leave(Option<Request>),
    /// Open `PinScreen::SetForSweep` before setting up or resuming.
    RequirePin,
    /// Stay on this updated `SweepScreen`, optionally emitting a `Request`.
    Stay(SweepScreen, Option<Request>),
}

/// Middle action row positioned cleanly above `button::UPPER` on `Active` and `Paused`.
const MID_TOP: i32 = button::ABOVE_STACKED - button::HEIGHT.cast_signed();
const MID_HALF: u32 = (LINE - MARGIN.unsigned_abs()) / 2;
const MID_LEFT: Rectangle = Rectangle::new(
    Point::new(MARGIN, MID_TOP),
    Size::new(MID_HALF, button::HEIGHT),
);
const MID_RIGHT: Rectangle = Rectangle::new(
    Point::new(
        MARGIN + LINE.cast_signed() - MID_HALF.cast_signed(),
        MID_TOP,
    ),
    Size::new(MID_HALF, button::HEIGHT),
);

impl SweepScreen {
    #[must_use]
    pub fn loading(now: Time, ticket: Ticket) -> (Self, Request) {
        (
            Self::Loading {
                since: now,
                spinner: Spinner::at(now),
                ticket,
            },
            Request::ReadSweep {
                epoch: PinEpoch::default(),
                ticket,
            },
        )
    }

    #[must_use]
    pub fn from_config(config: SweepConfig, notice: Option<SweepNotice>) -> Self {
        match config {
            SweepConfig::Active { status, target } => Self::Active {
                notice,
                status,
                target,
            },
            SweepConfig::Damaged => Self::Damaged { notice },
            SweepConfig::Off => Self::Off { notice },
            SweepConfig::Paused { target } => Self::Paused { notice, target },
        }
    }

    #[must_use]
    pub const fn in_flight(&self) -> bool {
        matches!(
            self,
            Self::Loading { .. } | Self::Resolving { .. } | Self::Saving { .. }
        )
    }

    #[must_use]
    pub const fn is_camera(&self) -> bool {
        matches!(self, Self::Camera { .. })
    }

    #[must_use]
    pub fn bar(&self, mode: DeviceMode) -> Bar {
        match self {
            Self::Active { .. } => Bar::Stacked(
                Shown::Live(Button::SweepNow),
                Shown::Live(Button::Pause),
                Shown::Live(Button::Back),
            ),
            Self::Camera { .. } | Self::CameraFailed { .. } => {
                Bar::Two(Shown::Live(Button::Back), Shown::Live(Button::TypeAddress))
            }
            Self::Confirm { ready, .. } => Bar::Two(
                Shown::Live(Button::Cancel),
                if *ready {
                    Shown::Live(Button::Enable)
                } else {
                    Shown::Muted(Button::Enable)
                },
            ),
            Self::Damaged { .. } => {
                Bar::Two(Shown::Live(Button::Back), Shown::Danger(Button::Remove))
            }
            Self::Failed { .. } | Self::Loading { .. } => Bar::One(Shown::Live(Button::Back)),
            Self::Off { .. } => match mode {
                DeviceMode::Merchant => Bar::Stacked(
                    Shown::Live(Button::ScanQr),
                    Shown::Live(Button::TypeAddress),
                    Shown::Live(Button::Back),
                ),
                DeviceMode::Personal => Bar::One(Shown::Live(Button::Back)),
            },
            Self::Paused { .. } => match mode {
                DeviceMode::Merchant => {
                    Bar::Two(Shown::Live(Button::Back), Shown::Live(Button::Resume))
                }
                DeviceMode::Personal => {
                    Bar::Two(Shown::Live(Button::Back), Shown::Danger(Button::Remove))
                }
            },
            Self::Removing { ready, .. } => Bar::Two(
                Shown::Live(Button::Cancel),
                if *ready {
                    Shown::Danger(Button::Remove)
                } else {
                    Shown::Muted(Button::Remove)
                },
            ),
            Self::Resolving { .. } => Bar::One(Shown::Live(Button::Cancel)),
            Self::Saving { .. } => Bar::Empty,
            Self::Type { typing, .. } => Bar::Two(
                Shown::Live(Button::Back),
                if typing.field.as_str().trim().is_empty() {
                    Shown::Muted(Button::Next)
                } else {
                    Shown::Live(Button::Next)
                },
            ),
        }
    }

    pub(crate) fn at(&self, mode: DeviceMode, point: Point) -> Option<Target> {
        match self {
            Self::Active { .. } => {
                if MID_LEFT.contains(point) {
                    Some(Target::Button(Button::Change))
                } else if MID_RIGHT.contains(point) {
                    Some(Target::Button(Button::Remove))
                } else {
                    None
                }
            }
            Self::Paused { .. } if mode == DeviceMode::Merchant => {
                if MID_LEFT.contains(point) {
                    Some(Target::Button(Button::Change))
                } else if MID_RIGHT.contains(point) {
                    Some(Target::Button(Button::Remove))
                } else {
                    None
                }
            }
            Self::Type { typing, .. } => keyboard::at(typing.layer, false, point).map(Target::Key),
            Self::Camera { .. }
            | Self::CameraFailed { .. }
            | Self::Confirm { .. }
            | Self::Damaged { .. }
            | Self::Failed { .. }
            | Self::Loading { .. }
            | Self::Off { .. }
            | Self::Paused { .. }
            | Self::Removing { .. }
            | Self::Resolving { .. }
            | Self::Saving { .. } => None,
        }
    }

    #[inline(never)]
    #[expect(clippy::too_many_lines, reason = "one arm per screen state and button")]
    pub(crate) fn tapped(
        self,
        target: Target,
        mode: DeviceMode,
        pin_unset: bool,
        now: Time,
        ticket: Ticket,
    ) -> SweepAction {
        match (self, target) {
            (
                Self::Active { .. }
                | Self::Damaged { .. }
                | Self::Failed { .. }
                | Self::Loading { .. }
                | Self::Off { .. }
                | Self::Paused { .. },
                Target::Button(Button::Back),
            ) => SweepAction::Leave(None),
            (
                Self::Camera { .. } | Self::CameraFailed { .. } | Self::Type { .. },
                Target::Button(Button::Back),
            )
            | (Self::Removing { .. }, Target::Button(Button::Cancel)) => {
                let (loading, request) = Self::loading(now, ticket);
                SweepAction::Stay(loading, Some(request))
            }
            (Self::Confirm { .. } | Self::Resolving { .. }, Target::Button(Button::Cancel)) => {
                SweepAction::Leave(Some(Request::CancelSweepResolve))
            }
            (
                Self::Off { .. } | Self::Active { .. } | Self::Paused { .. },
                Target::Button(Button::ScanQr | Button::Change),
            ) if mode == DeviceMode::Merchant => {
                if pin_unset {
                    SweepAction::RequirePin
                } else {
                    SweepAction::Stay(Self::Camera { started: now }, None)
                }
            }
            (
                Self::Off { .. } | Self::Camera { .. } | Self::CameraFailed { .. },
                Target::Button(Button::TypeAddress),
            ) if mode == DeviceMode::Merchant => {
                if pin_unset {
                    SweepAction::RequirePin
                } else {
                    SweepAction::Stay(
                        Self::Type {
                            notice: None,
                            typing: Typing::new(SWEEP_TARGET_MAX),
                        },
                        None,
                    )
                }
            }
            (Self::Type { typing, .. }, Target::Key(key)) => SweepAction::Stay(
                Self::Type {
                    notice: None,
                    typing: typing.pressed(key),
                },
                None,
            ),
            (Self::Type { typing, .. }, Target::Button(Button::Next)) => {
                match SweepTargetText::new(typing.field.as_str()) {
                    Err(error) => SweepAction::Stay(
                        Self::Type {
                            notice: Some(SweepNotice::Error(error)),
                            typing,
                        },
                        None,
                    ),
                    Ok(target) => SweepAction::Stay(
                        Self::Resolving {
                            since: now,
                            spinner: Spinner::at(now),
                            target: target.clone(),
                            ticket,
                        },
                        Some(Request::ResolveSweep {
                            epoch: PinEpoch::default(),
                            target,
                            ticket,
                        }),
                    ),
                }
            }
            (
                Self::Confirm {
                    ready: true,
                    resolve_ticket,
                    ..
                },
                Target::Button(Button::Enable),
            ) => SweepAction::Stay(
                Self::Saving {
                    kind: SweepSaveKind::Save,
                    since: now,
                    spinner: Spinner::at(now),
                    ticket,
                },
                Some(Request::SaveSweep {
                    epoch: PinEpoch::default(),
                    resolve_ticket,
                    ticket,
                }),
            ),
            (Self::Active { .. }, Target::Button(Button::Pause)) => SweepAction::Stay(
                Self::Saving {
                    kind: SweepSaveKind::Pause,
                    since: now,
                    spinner: Spinner::at(now),
                    ticket,
                },
                Some(Request::SetSweepEnabled {
                    enabled: false,
                    epoch: PinEpoch::default(),
                    ticket,
                }),
            ),
            (Self::Paused { .. }, Target::Button(Button::Resume))
                if mode == DeviceMode::Merchant =>
            {
                if pin_unset {
                    SweepAction::RequirePin
                } else {
                    SweepAction::Stay(
                        Self::Saving {
                            kind: SweepSaveKind::Resume,
                            since: now,
                            spinner: Spinner::at(now),
                            ticket,
                        },
                        Some(Request::SetSweepEnabled {
                            enabled: true,
                            epoch: PinEpoch::default(),
                            ticket,
                        }),
                    )
                }
            }
            (
                Self::Active { .. } | Self::Paused { .. } | Self::Damaged { .. },
                Target::Button(Button::Remove),
            ) => SweepAction::Stay(
                Self::Removing {
                    entered_at: now,
                    ready: false,
                },
                None,
            ),
            (Self::Removing { ready: true, .. }, Target::Button(Button::Remove)) => {
                SweepAction::Stay(
                    Self::Saving {
                        kind: SweepSaveKind::Remove,
                        since: now,
                        spinner: Spinner::at(now),
                        ticket,
                    },
                    Some(Request::RemoveSweep {
                        epoch: PinEpoch::default(),
                        ticket,
                    }),
                )
            }
            (Self::Active { status, target, .. }, Target::Button(Button::SweepNow)) => {
                if pin_unset {
                    SweepAction::RequirePin
                } else {
                    SweepAction::Stay(
                        Self::Active {
                            notice: Some(SweepNotice::SweepRequested),
                            status,
                            target,
                        },
                        Some(Request::SweepNow {
                            epoch: PinEpoch::default(),
                            ticket,
                        }),
                    )
                }
            }
            (screen, _) => SweepAction::Stay(screen, None),
        }
    }

    pub(crate) fn scanned(
        self,
        raw: &ScanText,
        now: Time,
        ticket: Ticket,
    ) -> (Self, Option<Request>) {
        if !matches!(self, Self::Camera { .. }) {
            return (self, None);
        }
        match SweepTargetText::new(raw.as_str()) {
            Err(error) => (
                Self::Type {
                    notice: Some(SweepNotice::Error(error)),
                    typing: Typing::new(SWEEP_TARGET_MAX),
                },
                None,
            ),
            Ok(target) => (
                Self::Resolving {
                    since: now,
                    spinner: Spinner::at(now),
                    target: target.clone(),
                    ticket,
                },
                Some(Request::ResolveSweep {
                    epoch: PinEpoch::default(),
                    target,
                    ticket,
                }),
            ),
        }
    }

    pub(crate) fn camera_failed(self, error: CameraError) -> Self {
        if matches!(self, Self::Camera { .. }) {
            Self::CameraFailed {
                reason: chain(&error),
            }
        } else {
            self
        }
    }

    pub(crate) fn answered_state(
        self,
        outcome: Result<SweepConfig, NoSweep>,
        answered: Ticket,
        now: Time,
    ) -> Self {
        let Self::Loading { since, ticket, .. } = self else {
            return self;
        };
        if ticket != answered || !waiting(since, now) {
            return Self::Loading {
                since,
                spinner: Spinner::at(now),
                ticket,
            };
        }
        match outcome {
            Err(error) => Self::Failed { error },
            Ok(config) => Self::from_config(config, None),
        }
    }

    pub(crate) fn answered_resolved(
        self,
        outcome: Result<SweepPreview, NoSweep>,
        answered: Ticket,
        now: Time,
    ) -> Self {
        let Self::Resolving {
            since,
            target,
            ticket,
            ..
        } = self
        else {
            return self;
        };
        if ticket != answered || !within(SWEEP_RESOLVE_WITHIN, since, now) {
            return Self::Resolving {
                since,
                spinner: Spinner::at(now),
                target,
                ticket,
            };
        }
        match outcome {
            Err(error) => Self::Type {
                notice: Some(SweepNotice::Error(error)),
                typing: target
                    .as_str()
                    .chars()
                    .map(Key::Char)
                    .fold(Typing::new(SWEEP_TARGET_MAX), Typing::pressed),
            },
            Ok(preview) => Self::Confirm {
                entered_at: now,
                preview: Box::new(preview),
                ready: false,
                resolve_ticket: answered,
            },
        }
    }

    pub(crate) fn answered_changed(
        self,
        outcome: Result<SweepChanged, NoSweep>,
        answered: Ticket,
        now: Time,
    ) -> Self {
        let Self::Saving {
            kind,
            since,
            ticket,
            ..
        } = self
        else {
            return self;
        };
        if ticket != answered || !waiting(since, now) {
            return Self::Saving {
                kind,
                since,
                spinner: Spinner::at(now),
                ticket,
            };
        }
        match outcome {
            Err(error) => Self::Failed { error },
            Ok(SweepChanged { config, in_flight }) => {
                let notice = in_flight.then_some(match kind {
                    SweepSaveKind::Pause => SweepNotice::PausedInFlight,
                    SweepSaveKind::Remove => SweepNotice::RemovedInFlight,
                    SweepSaveKind::Resume | SweepSaveKind::Save => SweepNotice::ReplacedInFlight,
                });
                Self::from_config(config, notice)
            }
        }
    }

    pub(crate) fn answered_triggered(self, outcome: Result<(), NoSweep>) -> Self {
        match (self, outcome) {
            (Self::Active { status, target, .. }, Err(error)) => Self::Active {
                notice: Some(SweepNotice::Error(error)),
                status,
                target,
            },
            (screen, _) => screen,
        }
    }

    pub(crate) fn ticked(self, now: Time) -> Self {
        match self {
            Self::Confirm {
                entered_at,
                preview,
                ready,
                resolve_ticket,
            } => Self::Confirm {
                entered_at,
                preview,
                ready: ready || guard_elapsed(entered_at, now),
                resolve_ticket,
            },
            Self::Loading { since, ticket, .. } => {
                if waiting(since, now) {
                    Self::Loading {
                        since,
                        spinner: Spinner::at(now),
                        ticket,
                    }
                } else {
                    Self::Failed {
                        error: NoSweep::Busy,
                    }
                }
            }
            Self::Removing { entered_at, ready } => Self::Removing {
                entered_at,
                ready: ready || guard_elapsed(entered_at, now),
            },
            Self::Resolving {
                since,
                target,
                ticket,
                ..
            } => {
                if within(SWEEP_RESOLVE_WITHIN, since, now) {
                    Self::Resolving {
                        since,
                        spinner: Spinner::at(now),
                        target,
                        ticket,
                    }
                } else {
                    Self::Type {
                        notice: Some(SweepNotice::TimedOut),
                        typing: target
                            .as_str()
                            .chars()
                            .map(Key::Char)
                            .fold(Typing::new(SWEEP_TARGET_MAX), Typing::pressed),
                    }
                }
            }
            Self::Saving {
                kind,
                since,
                ticket,
                ..
            } => {
                if waiting(since, now) {
                    Self::Saving {
                        kind,
                        since,
                        spinner: Spinner::at(now),
                        ticket,
                    }
                } else {
                    Self::Failed {
                        error: NoSweep::Storage,
                    }
                }
            }
            Self::Camera { started } => {
                if within(crate::pay::SCAN_TIMEOUT, started, now) {
                    Self::Camera { started }
                } else {
                    Self::CameraFailed {
                        reason: "No QR code found".to_owned(),
                    }
                }
            }
            other @ (Self::Active { .. }
            | Self::CameraFailed { .. }
            | Self::Damaged { .. }
            | Self::Failed { .. }
            | Self::Off { .. }
            | Self::Paused { .. }
            | Self::Type { .. }) => other,
        }
    }

    pub(crate) const fn spinner_mut(&mut self) -> Option<(Point, &mut Spinner)> {
        match self {
            Self::Loading { spinner, .. }
            | Self::Resolving { spinner, .. }
            | Self::Saving { spinner, .. } => Some((SPINNER, spinner)),
            Self::Active { .. }
            | Self::Camera { .. }
            | Self::CameraFailed { .. }
            | Self::Confirm { .. }
            | Self::Damaged { .. }
            | Self::Failed { .. }
            | Self::Off { .. }
            | Self::Paused { .. }
            | Self::Removing { .. }
            | Self::Type { .. } => None,
        }
    }

    #[inline(never)]
    #[expect(clippy::too_many_lines, reason = "one arm per screen state")]
    pub(crate) fn draw(&self, mode: DeviceMode, body: Body, frame: &mut Frame) {
        match self {
            Self::Active {
                notice,
                status,
                target,
            } => {
                title("Auto-sweep", TEXT, frame);
                let lines = body.paragraph(target.as_str(), TEXT, SUBTITLE, frame);
                let y = after_lines(SUBTITLE, lines, 8);
                let (status_line, status_color) = status_display(*status);
                let lines = body.paragraph(&status_line, status_color, y, frame);
                let y = after_lines(y, lines, 8);
                if let Some(notice) = notice {
                    let (msg, color) = notice.text();
                    let _ = body.paragraph(&msg, color, y, frame);
                }
                Button::Change.draw(MID_LEFT, ACCENT, frame);
                Button::Remove.draw(MID_RIGHT, BAD, frame);
            }
            Self::Camera { .. } => {
                draw_viewfinder("Scan address", frame);
            }
            Self::CameraFailed { reason } => {
                body.failure("Camera error", reason, frame);
            }
            Self::Confirm { preview, .. } => {
                title("Enable auto-sweep", TEXT, frame);
                let msg = format!(
                    "Sends this till's available balance and future takings to {}, keeping a \
                     little back for fees.",
                    preview.target
                );
                let lines = body.paragraph(&msg, TEXT, SUBTITLE, frame);
                let y = after_lines(SUBTITLE, lines, 12);
                let range = format!("Minimum sweep: {}", Sats(preview.min_sendable.0.max(1_000)));
                let _ = body.paragraph(&range, MUTED, y, frame);
            }
            Self::Damaged { notice } => {
                title("Auto-sweep", BAD, frame);
                let lines = body.paragraph(
                    "Auto-sweep settings are unreadable. Remove them to set up again.",
                    BAD,
                    SUBTITLE,
                    frame,
                );
                let y = after_lines(SUBTITLE, lines, 8);
                if let Some(notice) = notice {
                    let (msg, color) = notice.text();
                    let _ = body.paragraph(&msg, color, y, frame);
                }
            }
            Self::Failed { error } => {
                body.failure("Auto-sweep", &chain(error), frame);
            }
            Self::Loading { spinner, .. } => {
                title("Auto-sweep", WAIT, frame);
                spinner.draw(SPINNER, frame);
            }
            Self::Off { notice } => {
                title("Auto-sweep", TEXT, frame);
                let copy = match mode {
                    DeviceMode::Merchant => {
                        "Send this till's available balance and future takings to your wallet \
                         automatically."
                    }
                    DeviceMode::Personal => "Switch to Shop Till mode to set up auto-sweep.",
                };
                let lines = body.paragraph(copy, MUTED, SUBTITLE, frame);
                let y = after_lines(SUBTITLE, lines, 8);
                if let Some(notice) = notice {
                    let (msg, color) = notice.text();
                    let _ = body.paragraph(&msg, color, y, frame);
                }
            }
            Self::Paused { notice, target } => {
                title("Auto-sweep", TEXT, frame);
                let lines = body.paragraph(target.as_str(), TEXT, SUBTITLE, frame);
                let y = after_lines(SUBTITLE, lines, 8);
                let paused_copy = match mode {
                    DeviceMode::Merchant => "Paused",
                    DeviceMode::Personal => "Paused in Personal Wallet mode",
                };
                let lines = body.paragraph(paused_copy, WAIT, y, frame);
                let y = after_lines(y, lines, 8);
                if let Some(notice) = notice {
                    let (msg, color) = notice.text();
                    let _ = body.paragraph(&msg, color, y, frame);
                }
                if mode == DeviceMode::Merchant {
                    Button::Change.draw(MID_LEFT, ACCENT, frame);
                    Button::Remove.draw(MID_RIGHT, BAD, frame);
                }
            }
            Self::Removing { .. } => {
                title("Remove auto-sweep", BAD, frame);
                let _ = body.paragraph(
                    "Stop sending this till's balance automatically and clear the saved address.",
                    TEXT,
                    SUBTITLE,
                    frame,
                );
            }
            Self::Resolving {
                spinner, target, ..
            } => {
                title("Checking address", WAIT, frame);
                let _ = body.paragraph(target.as_str(), MUTED, SUBTITLE, frame);
                spinner.draw(SPINNER, frame);
            }
            Self::Saving { spinner, .. } => {
                title("Saving", WAIT, frame);
                spinner.draw(SPINNER, frame);
            }
            Self::Type { notice, typing } => {
                title("Lightning address", TEXT, frame);
                let shown = typing.field.as_str();
                let max_cols = columns(BODY_FONT, LINE);
                let tail = if shown.len() > max_cols {
                    let start = shown.len().saturating_sub(max_cols);
                    let boundary = shown.ceil_char_boundary(start);
                    shown.get(boundary..).unwrap_or(shown)
                } else {
                    shown
                };
                let line = if tail.is_empty() {
                    "name@wallet.com"
                } else {
                    tail
                };
                let color = if tail.is_empty() { MUTED } else { TEXT };
                text(line, BODY_FONT, color, SUBTITLE, frame);
                if let Some(notice) = notice {
                    let (msg, color) = notice.text();
                    let _ = body.paragraph(&msg, color, SUBTITLE + LINE_HEIGHT + 6, frame);
                }
                keyboard::draw(typing.layer, None, frame);
            }
        }
    }
}

fn after_lines(top: i32, lines: usize, gap: i32) -> i32 {
    top + i32::try_from(lines).unwrap_or(10) * LINE_HEIGHT + gap
}

fn status_display(status: SweepUiStatus) -> (String, embedded_graphics::pixelcolor::Rgb565) {
    match status {
        SweepUiStatus::Idle => ("Active".to_owned(), GOOD),
        SweepUiStatus::Refused(reason) => (reason.copy().to_owned(), WAIT),
        SweepUiStatus::Sending => ("Sweeping now...".to_owned(), WAIT),
        SweepUiStatus::Sent { amount } => (format!("Active. Last sweep: {amount}"), GOOD),
        SweepUiStatus::Unfollowed => ("Sweep in progress. Check Activity.".to_owned(), WAIT),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_and_preview_redact_debug_output() {
        let secret = "merchant-secret-till@private.example";
        let target = SweepTargetText::new(secret).unwrap();
        assert!(!format!("{target:?}").contains(secret));
        assert_eq!(format!("{target}"), secret);

        let preview = SweepPreview {
            max_sendable: Sats(500_000),
            min_sendable: Sats(1_000),
            target,
        };
        assert!(!format!("{preview:?}").contains(secret));
    }

    #[test]
    fn target_text_rejects_empty_control_and_overlong() {
        assert_eq!(SweepTargetText::new("   "), Err(NoSweep::InvalidAddress));
        assert_eq!(
            SweepTargetText::new("a@b.com\n"),
            Ok(SweepTargetText("a@b.com".to_owned()))
        );
        assert_eq!(
            SweepTargetText::new("a\x00@b.com"),
            Err(NoSweep::InvalidAddress)
        );
        assert_eq!(
            SweepTargetText::new(&"a".repeat(SWEEP_TARGET_MAX + 1)),
            Err(NoSweep::TooLong)
        );
    }

    #[test]
    fn resolving_counts_as_in_flight_and_times_out_at_35s() {
        let t0 = Time(Duration::from_secs(100));
        let target = SweepTargetText::new("till@example.com").unwrap();
        let screen = SweepScreen::Resolving {
            since: t0,
            spinner: Spinner::at(t0),
            target,
            ticket: Ticket(1),
        };
        assert!(screen.in_flight());

        let still = screen.clone().ticked(Time(Duration::from_secs(134)));
        assert!(matches!(still, SweepScreen::Resolving { .. }));

        let timed_out = screen.ticked(Time(Duration::from_secs(136)));
        assert!(matches!(
            timed_out,
            SweepScreen::Type {
                notice: Some(SweepNotice::TimedOut),
                ..
            }
        ));
    }

    #[test]
    fn cancelling_resolve_emits_cancel_and_discards_late_answer() {
        let t0 = Time(Duration::from_secs(100));
        let target = SweepTargetText::new("till@example.com").unwrap();
        let screen = SweepScreen::Resolving {
            since: t0,
            spinner: Spinner::at(t0),
            target: target.clone(),
            ticket: Ticket(7),
        };
        let SweepAction::Leave(req) = screen.tapped(
            Target::Button(Button::Cancel),
            DeviceMode::Merchant,
            false,
            t0,
            Ticket(8),
        ) else {
            panic!("expected leave after cancel");
        };
        assert_eq!(req, Some(Request::CancelSweepResolve));

        let off = SweepScreen::Off { notice: None };
        let ignored = off.clone().answered_resolved(
            Ok(SweepPreview {
                max_sendable: Sats(1_000_000),
                min_sendable: Sats(1_000),
                target,
            }),
            Ticket(7),
            t0,
        );
        assert_eq!(ignored, off);
    }

    #[test]
    fn confirm_and_remove_enforce_confirm_guard_before_enabling_action() {
        let t0 = Time(Duration::from_secs(100));
        let target = SweepTargetText::new("till@example.com").unwrap();
        let confirm = SweepScreen::Confirm {
            entered_at: t0,
            preview: Box::new(SweepPreview {
                max_sendable: Sats(1_000_000),
                min_sendable: Sats(1_000),
                target,
            }),
            ready: false,
            resolve_ticket: Ticket(3),
        };
        let SweepAction::Stay(still_guarded, req) = confirm.clone().tapped(
            Target::Button(Button::Enable),
            DeviceMode::Merchant,
            false,
            t0,
            Ticket(4),
        ) else {
            panic!("expected stay while guarded");
        };
        assert_eq!(req, None);
        assert!(matches!(
            still_guarded,
            SweepScreen::Confirm { ready: false, .. }
        ));

        let ready = confirm.ticked(Time(t0.0 + crate::pay::CONFIRM_GUARD));
        let SweepAction::Stay(saving, req) = ready.tapped(
            Target::Button(Button::Enable),
            DeviceMode::Merchant,
            false,
            t0,
            Ticket(4),
        ) else {
            panic!("expected stay on Saving");
        };
        assert!(matches!(saving, SweepScreen::Saving { .. }));
        assert_eq!(
            req,
            Some(Request::SaveSweep {
                epoch: PinEpoch::default(),
                resolve_ticket: Ticket(3),
                ticket: Ticket(4),
            })
        );
    }

    #[test]
    fn camera_times_out_after_scan_timeout() {
        let t0 = Time(Duration::from_secs(10));
        let camera = SweepScreen::Camera { started: t0 };
        let ms = Duration::from_millis(1);
        assert_eq!(
            camera
                .clone()
                .ticked(Time(t0.0 + crate::pay::SCAN_TIMEOUT.saturating_sub(ms))),
            camera
        );
        assert_eq!(
            camera.ticked(Time(t0.0 + crate::pay::SCAN_TIMEOUT)),
            SweepScreen::CameraFailed {
                reason: "No QR code found".to_owned(),
            }
        );
    }
}
