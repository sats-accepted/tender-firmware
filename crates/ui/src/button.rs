//! Specs 01, 02, 03 and 04: the buttons a tap acts on, across a screen's bottom.

use std::borrow::Cow;

use crate::amount_entry::{Addressing, Entry};
use crate::boundary::Halt;
use crate::frame::Frame;
use crate::layout::{BOTTOM, LINE, MARGIN};
use crate::mode::{BalanceDisplay, Currency, DeviceMode, QrOrientation};
use crate::model::{Model, Phase, Restart, Screen, Wifi};
use crate::setup::Opened;
use crate::style::{ACCENT, BAD, BODY_FONT, HEADING_FONT, MUTED, SMALL_FONT};
use embedded_graphics::Drawable;
use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::{Point, Primitive, Size};
use embedded_graphics::primitives::{
    PrimitiveStyle, PrimitiveStyleBuilder, Rectangle, RoundedRectangle, StrokeAlignment,
};
use embedded_graphics::text::{Alignment, Baseline};

/// A button, named by what a tap on it does.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Button {
    /// Shows the activity screen.
    Activity,
    /// Shows the receive screen, with the amount typed.
    Address,
    /// Opens the Auto-sweep screen from the menu's second page.
    AutoSweep,
    Back,
    /// Starts the till with the new seed's backup put off (spec 03).
    BackUpLater,
    /// Shows the new seed's words to save (spec 03).
    BackUpNow,
    /// Shows the words of a seed whose backup is owed, behind the owner PIN (spec 03).
    BackUpSeed,
    /// Goes back to the node without installing (spec 04).
    Cancel,
    /// Replaces the saved auto-sweep address.
    Change,
    /// Starts changing the owner PIN (spec 07).
    ChangePin,
    /// Back from a fee's explanation to its invoice's code.
    Code,
    /// Draws a new seed (spec 03).
    Create,
    /// Draws a shop till's new seed (spec 03).
    CreateWallet,
    /// Opens the currency screen, naming the currency chosen.
    Currency(Currency),
    /// Opens the custom on-chain fee-rate keypad.
    CustomFee,
    /// Shows a shop till's on-chain address, from the menu's second page.
    Deposit,
    /// Moves the time zone offset half an hour west.
    Earlier,
    /// Confirms enabling auto-sweep to the verified address.
    Enable,
    /// Flips or restores the shop till's customer-facing receive QR, holding the current
    /// orientation (labelled `Flip QR` or `Normal QR`).
    FlipQr(QrOrientation),
    /// Opens the warning before taking a held lease over, on the halted screen (spec 01).
    ForceTakeover,
    /// Hides or shows a shop till's balance, naming what it is now.
    HideBalance(BalanceDisplay),
    /// Stores the restored seed and restarts (spec 03).
    Import,
    /// Installs the update shown (spec 04).
    Install,
    /// Shows the invoice screen and asks for an invoice for the amount typed.
    Invoice,
    Join,
    /// Moves the time zone offset half an hour east.
    Later,
    /// Opens the mode screen, naming the mode chosen.
    Mode(DeviceMode),
    More,
    /// Back to the networks screen.
    Networks,
    /// On to the password screen or send confirmation, or the activity list's next screen.
    Next,
    /// Pauses automatic sweeping without removing the saved address.
    Pause,
    /// Confirms and initiates a send.
    Pay,
    /// Chooses this currency.
    PickCurrency(Currency),
    /// Chooses this mode.
    PickMode(DeviceMode),
    /// Opens the owner PIN from the menu screen (spec 07).
    Pin,
    /// The activity list's screen before.
    Prev,
    Receive,
    /// Re-fetches on-chain fee tiers after the mempool estimate rose.
    RefreshFees,
    /// Confirms removing the owner PIN (spec 07).
    Remove,
    /// Asks whether to remove the owner PIN (spec 07).
    RemovePin,
    /// Restores a seed from its words (spec 03).
    Restore,
    /// Restores a shop till's seed from its words (spec 03).
    RestoreWallet,
    /// Resumes a paused auto-sweep configuration.
    Resume,
    /// Keeps the time zone offset shown.
    Save,
    Scan,
    /// Reopens the camera scan screen after a scan or parse failure.
    ScanAgain,
    /// Opens the camera to read a Wi-Fi QR code (spec 02).
    ScanQr,
    /// Opens the camera scan screen to send a payment.
    Send,
    /// Picks every spendable coin as an on-chain send's amount.
    SendAll,
    /// Repeats an on-chain send beside an identical one still in flight.
    SendAnyway,
    /// Starts onboarding's new owner PIN.
    SetPin,
    /// Opens the menu screen.
    Settings,
    /// Goes on with no owner PIN.
    SkipPin,
    /// Opens or confirms an on-chain fee bump (RBF) from Activity Detail.
    SpeedUp,
    /// Returns from a custom on-chain fee quote to the speed tiers.
    Speeds,
    /// Confirms starting a fresh store (spec 00).
    StartFresh,
    /// Opens the warning before starting a fresh store, on the halted screen (spec 01).
    StartFreshStore,
    /// Opens the offline diagnostic Support QR modal (spec 01).
    Support,
    /// Triggers an immediate sweep of available funds.
    SweepNow,
    /// Confirms taking a held lease over (spec 00).
    TakeOver,
    /// Opens the time zone screen from the menu's second page.
    TimeZone,
    /// Retries a retryable definitive send failure.
    TryAgain,
    TwelveWords,
    TwentyFourWords,
    /// Opens the keyboard to type a Lightning address for auto-sweep.
    TypeAddress,
    /// Restarts into the updater (spec 04).
    Update,
    /// Opens setup.
    Wifi,
    /// Acknowledges the shown seed's backup and restarts (spec 03).
    Written,
}

/// A button as a screen shows it: live, danger (destructive live), locked, or muted and taking no
/// taps.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Shown {
    /// Live, destructive or rare recovery action: drawn in red.
    Danger(Button),
    Live(Button),
    /// Live, behind the owner PIN: drawn with a padlock beside its label.
    Locked(Button),
    Muted(Button),
}

/// The buttons across a screen's bottom: none, one across it, two or three side by side, or two
/// side by side above one across.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Bar {
    Empty,
    One(Shown),
    /// Two side by side, over one across.
    Stacked(Shown, Shown, Shown),
    /// Three in thirds, left to right.
    Three(Shown, Shown, Shown),
    Two(Shown, Shown),
}

pub(crate) const HEIGHT: u32 = 48;
/// The longest label drawn in the heading font; a longer one is drawn in the body's.
const HEADING_LABEL_MAX: usize = 12;
/// Where a lone button is drawn and a tap on it lands.
pub const AREA: Rectangle = Rectangle::new(
    Point::new(MARGIN, BOTTOM - HEIGHT.cast_signed()),
    Size::new(LINE, HEIGHT),
);
const HALF: u32 = (LINE - MARGIN.unsigned_abs()) / 2;
/// Where the left of two buttons is drawn and a tap on it lands.
pub const LEFT: Rectangle = Rectangle::new(AREA.top_left, Size::new(HALF, HEIGHT));
/// Where the right of two buttons is drawn and a tap on it lands.
pub const RIGHT: Rectangle = Rectangle::new(
    Point::new(
        AREA.top_left.x + AREA.size.width.cast_signed() - HALF.cast_signed(),
        AREA.top_left.y,
    ),
    Size::new(HALF, HEIGHT),
);
const THIRD: u32 = (LINE - 2 * MARGIN.unsigned_abs()) / 3;
/// Where each of three buttons is drawn and a tap on it lands, left to right.
const THIRDS: [Rectangle; 3] = [
    Rectangle::new(AREA.top_left, Size::new(THIRD, HEIGHT)),
    Rectangle::new(
        Point::new(
            AREA.top_left.x + (AREA.size.width.cast_signed() - THIRD.cast_signed()) / 2,
            AREA.top_left.y,
        ),
        Size::new(THIRD, HEIGHT),
    ),
    Rectangle::new(
        Point::new(
            AREA.top_left.x + AREA.size.width.cast_signed() - THIRD.cast_signed(),
            AREA.top_left.y,
        ),
        Size::new(THIRD, HEIGHT),
    ),
];
/// The row text ends above on a screen with a button: a margin above the button.
pub const ABOVE: i32 = AREA.top_left.y - MARGIN;
/// Where the upper row of stacked buttons is drawn.
pub const UPPER: Rectangle = Rectangle::new(
    Point::new(AREA.top_left.x, ABOVE - HEIGHT.cast_signed()),
    AREA.size,
);
/// Where the upper-left of stacked buttons is drawn and a tap on it lands.
const UPPER_LEFT: Rectangle = Rectangle::new(UPPER.top_left, Size::new(HALF, HEIGHT));
/// Where the upper-right of stacked buttons is drawn and a tap on it lands.
const UPPER_RIGHT: Rectangle = Rectangle::new(
    Point::new(RIGHT.top_left.x, UPPER.top_left.y),
    Size::new(HALF, HEIGHT),
);
/// The row text ends above on a screen with stacked buttons.
pub const ABOVE_STACKED: i32 = UPPER.top_left.y - MARGIN;

impl Bar {
    pub(crate) fn on(model: &Model) -> Self {
        match &model.phase {
            Phase::Halted { on, restart, .. } => Self::halted(*on, restart),
            Phase::Running {
                screen: Screen::Activity { activity, .. },
                ..
            } => activity.bar(model.session.gated()),
            Phase::Running {
                screen: Screen::Amount { entry, .. },
                ..
            } => Self::amount(*entry, model.preferences.mode),
            Phase::Running {
                screen: Screen::Bump { bump, .. },
                ..
            } => bump.bar(),
            Phase::Running {
                screen: Screen::Sweep { sweep, .. },
                ..
            } => sweep.bar(model.preferences.mode),
            Phase::Running {
                screen: Screen::Why { .. },
                ..
            } => Self::one(Button::Code),
            Phase::Running {
                screen: Screen::TimeZone { .. },
                ..
            } => Self::two(Button::Back, Button::Save),
            Phase::Running {
                screen:
                    Screen::Invoice { .. }
                    | Screen::More(_)
                    | Screen::Receive { .. }
                    | Screen::Settings(_)
                    | Screen::Support { .. },
                ..
            } => Self::one(Button::Back),
            Phase::Running {
                screen: Screen::Choosing { choosing, .. },
                ..
            } => {
                if choosing.saving() {
                    Self::Empty
                } else {
                    Self::one(Button::Back)
                }
            }
            Phase::Running {
                screen: Screen::Pay { pay, .. },
                ..
            } => pay.bar(),
            Phase::Running {
                screen: Screen::Pin { pin, .. },
                ..
            } => pin.bar(),
            Phase::Running {
                screen: Screen::SeedBackup { reveal, .. },
                ..
            } => reveal.bar(),
            Phase::Running {
                screen: Screen::Setup { setup, .. },
                ..
            } => setup.bar(Opened::Hand),
            Phase::Setup(setup) => setup.bar(if setup.back {
                Opened::Hand
            } else {
                Opened::Boot
            }),
            Phase::Onboarding(onboarding) => onboarding.bar(),
            Phase::Seed(seed) => seed.bar(),
            Phase::SeedLocked(_)
            | Phase::SetupLocked(_)
            | Phase::Starting { .. }
            | Phase::Welcome(_) => Self::Empty,
            Phase::Running {
                screen: Screen::Status(_),
                ..
            } => match model.preferences.mode {
                DeviceMode::Merchant => Self::one(Button::Receive),
                DeviceMode::Personal => {
                    let send = if model.session.guards() {
                        Shown::Locked(Button::Send)
                    } else {
                        Shown::Live(Button::Send)
                    };
                    Self::Two(Shown::Live(Button::Receive), send)
                }
            },
            Phase::Running {
                screen: Screen::Update { update, .. },
                ..
            } => {
                if update.asking() {
                    Self::Empty
                } else {
                    Self::one(Button::Back)
                }
            }
        }
    }

    /// The halted screen's: its halt decides what stands beside Update.
    fn halted(on: Halt, restart: &Restart) -> Self {
        if restart.asking() {
            return Self::Empty;
        }
        match restart {
            Restart::Confirming {
                recovery, ready, ..
            } => Self::Two(
                Shown::Live(Button::Cancel),
                if *ready {
                    Shown::Danger(recovery.confirmed_by())
                } else {
                    Shown::Muted(recovery.confirmed_by())
                },
            ),
            Restart::Idle | Restart::Recovering { .. } | Restart::Setup(_) | Restart::Update(_) => {
                match (on.recovery(), Wifi::from(on)) {
                    (None, Wifi::Offered) => Self::two(Button::Wifi, Button::Update),
                    (None, Wifi::Withheld) => Self::one(Button::Update),
                    (Some(recovery), _) => Self::Stacked(
                        Shown::Live(Button::Wifi),
                        Shown::Live(Button::Update),
                        Shown::Danger(recovery.opened_by()),
                    ),
                }
            }
            Restart::PinUnlock { .. } | Restart::Support { .. } => Self::one(Button::Back),
        }
    }

    /// The amount screen's: a shop till has no Address.
    fn amount(entry: Entry, mode: DeviceMode) -> Self {
        let back = Shown::Live(Button::Back);
        let invoice = if entry.invoiced().is_some() {
            Shown::Live(Button::Invoice)
        } else {
            Shown::Muted(Button::Invoice)
        };
        match mode {
            DeviceMode::Merchant => Self::Two(back, invoice),
            DeviceMode::Personal => {
                let address = match entry.addressed() {
                    Addressing::Refused => Shown::Muted(Button::Address),
                    Addressing::With(_) => Shown::Live(Button::Address),
                };
                Self::Three(back, address, invoice)
            }
        }
    }

    pub(crate) const fn one(button: Button) -> Self {
        Self::One(Shown::Live(button))
    }

    pub(crate) const fn two(left: Button, right: Button) -> Self {
        Self::Two(Shown::Live(left), Shown::Live(right))
    }

    pub(crate) const fn three(left: Button, middle: Button, right: Button) -> Self {
        Self::Three(Shown::Live(left), Shown::Live(middle), Shown::Live(right))
    }

    fn placed(self) -> impl Iterator<Item = (Shown, Rectangle)> {
        let [left, middle, right] = THIRDS;
        let placed = match self {
            Self::Empty => [None, None, None],
            Self::One(button) => [Some((button, AREA)), None, None],
            Self::Stacked(first, second, lower) => [
                Some((first, UPPER_LEFT)),
                Some((second, UPPER_RIGHT)),
                Some((lower, AREA)),
            ],
            Self::Three(first, second, third) => [
                Some((first, left)),
                Some((second, middle)),
                Some((third, right)),
            ],
            Self::Two(first, second) => [Some((first, LEFT)), Some((second, RIGHT)), None],
        };
        placed.into_iter().flatten()
    }

    /// The live button at `point`, if any.
    pub(crate) fn at(self, point: Point) -> Option<Button> {
        self.placed()
            .find(|(_, area)| area.contains(point))
            .and_then(|(shown, _)| match shown {
                Shown::Danger(button) | Shown::Live(button) | Shown::Locked(button) => Some(button),
                Shown::Muted(_) => None,
            })
    }

    pub(crate) fn draw(self, frame: &mut Frame) {
        self.placed().for_each(|(shown, area)| match shown {
            Shown::Danger(button) => button.draw(area, BAD, frame),
            Shown::Live(button) => button.draw(area, ACCENT, frame),
            Shown::Locked(button) => button.draw_locked(area, ACCENT, frame),
            Shown::Muted(button) => button.draw(area, MUTED, frame),
        });
    }
}

impl Button {
    /// Its outline, inside `area`, and its label, in `color`.
    pub(crate) fn draw(self, area: Rectangle, color: Rgb565, frame: &mut Frame) {
        Self::outline(area, color, frame);
        self.draw_label(area.center(), area.size.width, color, frame);
    }

    /// As [`Self::draw`], with a muted `note` under the label.
    pub(crate) fn draw_noted(self, area: Rectangle, color: Rgb565, note: &str, frame: &mut Frame) {
        Self::outline(area, color, frame);
        self.draw_label(
            area.center() - Point::new(0, 8),
            area.size.width,
            color,
            frame,
        );
        frame.draw_text(
            note,
            SMALL_FONT,
            MUTED,
            area.center() + Point::new(0, 12),
            Alignment::Center,
            Baseline::Middle,
        );
    }

    /// As [`Self::draw`], with a closed padlock after the label, the two centred as one.
    pub(crate) fn draw_locked(self, area: Rectangle, color: Rgb565, frame: &mut Frame) {
        Self::outline(area, color, frame);
        let label = self.label();
        let glyph = HEADING_FONT.character_size.width + HEADING_FONT.character_spacing;
        let chars = u32::try_from(label.len()).unwrap_or(u32::MAX);
        let text = chars.saturating_mul(glyph);
        let width = text.saturating_add(PADLOCK_GAP + PADLOCK.width);
        let centre = area.center();
        let left = centre.x - (width / 2).cast_signed();
        frame.draw_text(
            &label,
            HEADING_FONT,
            color,
            Point::new(left, centre.y),
            Alignment::Left,
            Baseline::Middle,
        );
        padlock(
            Point::new(
                left + (text + PADLOCK_GAP).cast_signed(),
                centre.y - (PADLOCK.height / 2).cast_signed(),
            ),
            color,
            frame,
        );
    }

    fn outline(area: Rectangle, color: Rgb565, frame: &mut Frame) {
        let outline = PrimitiveStyleBuilder::new()
            .stroke_color(color)
            .stroke_width(2)
            .stroke_alignment(StrokeAlignment::Inside)
            .build();
        let Ok(()) = RoundedRectangle::with_equal_corners(area, Size::new_equal(6))
            .into_styled(outline)
            .draw(frame);
    }

    fn draw_label(self, centre: Point, width: u32, color: Rgb565, frame: &mut Frame) {
        let label = self.label();
        let inner = width.saturating_sub(8);
        let font = if label.len() > HEADING_LABEL_MAX {
            crate::text::fitting(&label, inner, &[BODY_FONT], SMALL_FONT)
        } else {
            crate::text::fitting(&label, inner, &[HEADING_FONT, BODY_FONT], SMALL_FONT)
        };
        frame.draw_text(
            &label,
            font,
            color,
            centre,
            Alignment::Center,
            Baseline::Middle,
        );
    }

    pub(crate) fn label(self) -> Cow<'static, str> {
        Cow::Borrowed(match self {
            Self::Activity => "Activity",
            Self::Address => "Address",
            Self::AutoSweep => "Auto-sweep",
            Self::Back => "Back",
            Self::BackUpLater => "Back up later",
            Self::BackUpNow => "Back up now",
            Self::BackUpSeed => "Back up seed",
            Self::Cancel => "Cancel",
            Self::Change => "Change",
            Self::ChangePin => "Change PIN",
            Self::Code => "Back to code",
            Self::Create => "Create",
            Self::CreateWallet => "Create wallet",
            Self::Currency(currency) => return Cow::Owned(format!("Currency: {currency}")),
            Self::CustomFee => "Custom",
            Self::Deposit => "Deposit",
            Self::Earlier => "-30 min",
            Self::Enable => "Enable",
            Self::FlipQr(QrOrientation::Flipped) => "Normal QR",
            Self::FlipQr(QrOrientation::Normal) => "Flip QR",
            Self::ForceTakeover => "Force takeover",
            Self::HideBalance(BalanceDisplay::Hidden) => "Show balance",
            Self::HideBalance(BalanceDisplay::Shown) => "Hide balance",
            Self::Import => "Import",
            Self::Install => "Install",
            Self::Invoice => "Invoice",
            Self::Join => "Join",
            Self::Later => "+30 min",
            Self::Mode(mode) => return Cow::Owned(format!("Mode: {mode}")),
            Self::More => "More",
            Self::Networks => "Networks",
            Self::Next => "Next",
            Self::Pause => "Pause",
            Self::Pay => "Pay",
            Self::PickCurrency(Currency::Sats) => "Sats only",
            Self::PickCurrency(currency) => return Cow::Owned(currency.to_string()),
            Self::PickMode(DeviceMode::Merchant) => "Shop Till",
            Self::PickMode(DeviceMode::Personal) => "Personal Wallet",
            Self::Pin => "PIN",
            Self::Prev => "Prev",
            Self::Receive => "Receive",
            Self::RefreshFees => "Refresh fees",
            Self::Remove => "Remove",
            Self::RemovePin => "Remove PIN",
            Self::Restore => "Restore",
            Self::RestoreWallet => "Restore from words",
            Self::Resume => "Resume",
            Self::Save => "Save",
            Self::Scan => "Scan",
            Self::ScanAgain => "Scan again",
            Self::ScanQr => "Scan QR",
            Self::Send => "Send",
            Self::SendAll => "Send all",
            Self::SendAnyway => "Send anyway",
            Self::SetPin => "Set PIN",
            Self::Settings => "Settings",
            Self::SkipPin => "Skip for now",
            Self::SpeedUp => "Speed up",
            Self::Speeds => "Speeds",
            Self::StartFresh => "Start fresh",
            Self::StartFreshStore => "Start fresh store",
            Self::Support => "Support",
            Self::SweepNow => "Sweep now",
            Self::TakeOver => "Take over",
            Self::TimeZone => "Time zone",
            Self::TryAgain => "Try again",
            Self::TwelveWords => "12 words",
            Self::TwentyFourWords => "24 words",
            Self::TypeAddress => "Type address",
            Self::Update => "Update",
            Self::Wifi => "Wi-Fi",
            Self::Written => "I saved it",
        })
    }
}

const PADLOCK: Size = Size::new(10, 12);
const PADLOCK_GAP: u32 = 6;

/// A closed padlock in [`PADLOCK`] at `corner`: a shackle over a solid body.
fn padlock(corner: Point, color: Rgb565, frame: &mut Frame) {
    let fill = PrimitiveStyle::with_fill(color);
    for (x, y, width, height) in [(2, 0, 6, 2), (2, 2, 2, 3), (6, 2, 2, 3), (0, 5, 10, 7)] {
        let Ok(()) = Rectangle::new(corner + Point::new(x, y), Size::new(width, height))
            .into_styled(fill)
            .draw(frame);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sample::samples;

    #[test]
    #[expect(clippy::too_many_lines, reason = "one entry per sample screen")]
    fn each_screen_shows_its_buttons() {
        let bars: Vec<_> = samples()
            .into_iter()
            .map(|sample| (sample.name, Bar::on(&sample.model)))
            .collect();
        let status = Bar::two(Button::Receive, Button::Send);
        let halted = Bar::two(Button::Wifi, Button::Update);
        let [lease_held, store_not_found] =
            [Button::ForceTakeover, Button::StartFreshStore].map(|recovery| {
                Bar::Stacked(
                    Shown::Live(Button::Wifi),
                    Shown::Live(Button::Update),
                    Shown::Danger(recovery),
                )
            });
        let back = Bar::one(Button::Back);
        let amount = Bar::three(Button::Back, Button::Address, Button::Invoice);
        let empty = Bar::Three(
            Shown::Live(Button::Back),
            Shown::Live(Button::Address),
            Shown::Muted(Button::Invoice),
        );
        let till = Bar::two(Button::Back, Button::Invoice);
        let till_unpriced = Bar::Two(Shown::Live(Button::Back), Shown::Muted(Button::Invoice));
        let scan = Bar::one(Button::Scan);
        let activity_first = Bar::Three(
            Shown::Live(Button::Back),
            Shown::Muted(Button::Prev),
            Shown::Live(Button::Next),
        );
        let paged = Bar::two(Button::More, Button::Scan);
        let join = Bar::two(Button::Networks, Button::Join);
        let muted = Bar::Two(Shown::Live(Button::Networks), Shown::Muted(Button::Join));
        let networks = Bar::one(Button::Networks);
        let pay_confirm = Bar::two(Button::Cancel, Button::Pay);
        let pay_guarded = Bar::Two(Shown::Live(Button::Cancel), Shown::Muted(Button::Pay));
        let pay_retry = Bar::two(Button::Back, Button::TryAgain);
        let pay_scan_again = Bar::three(Button::Back, Button::TypeAddress, Button::ScanAgain);
        let onchain_amount = Bar::three(Button::Back, Button::SendAll, Button::Next);
        let onchain_refresh = Bar::two(Button::Back, Button::RefreshFees);
        let onchain_duplicate = Bar::two(Button::Back, Button::SendAnyway);
        assert_eq!(
            bars,
            [
                ("status-starting", Bar::Empty),
                ("status-running", status),
                ("status-closing-held", status),
                ("status-closing-too-small", status),
                ("status-held", status),
                ("status-never-synced", status),
                ("status-routing-paused", status),
                ("status-supply", status),
                ("status-battery-charging", status),
                ("status-battery-discharging", status),
                ("status-battery-low", status),
                ("status-battery-unknown-pct", status),
                ("status-merchant-ready", Bar::one(Button::Receive)),
                ("status-merchant-closing-held", Bar::one(Button::Receive)),
                ("status-merchant-connecting", Bar::one(Button::Receive)),
                ("status-merchant-offline", Bar::one(Button::Receive)),
                ("status-merchant-routing-paused", Bar::one(Button::Receive)),
                (
                    "status-merchant-hidden-routing-paused",
                    Bar::one(Button::Receive),
                ),
                ("status-merchant-hidden", Bar::one(Button::Receive)),
                (
                    "status-running-locked",
                    Bar::Two(Shown::Live(Button::Receive), Shown::Locked(Button::Send))
                ),
                ("status-halted", halted),
                ("receive", back),
                ("receive-failed", back),
                ("receive-asking", back),
                ("receive-unanswered", back),
                ("settings", back),
                ("more", back),
                ("settings-merchant", back),
                ("settings-merchant-locked", back),
                ("more-merchant", back),
                ("more-merchant-flipped", back),
                ("settings-backup-needed", back),
                ("more-backup-needed", back),
                ("more-merchant-backup-needed", back),
                ("more-personal-sweep", back),
                (
                    "sweep-off",
                    Bar::Stacked(
                        Shown::Live(Button::ScanQr),
                        Shown::Live(Button::TypeAddress),
                        Shown::Live(Button::Back),
                    )
                ),
                ("sweep-type", Bar::two(Button::Back, Button::Next)),
                (
                    "sweep-confirm",
                    Bar::Two(Shown::Live(Button::Cancel), Shown::Live(Button::Enable))
                ),
                (
                    "sweep-active",
                    Bar::Stacked(
                        Shown::Live(Button::SweepNow),
                        Shown::Live(Button::Pause),
                        Shown::Live(Button::Back),
                    )
                ),
                ("sweep-paused", Bar::two(Button::Back, Button::Resume)),
                (
                    "sweep-paused-personal",
                    Bar::Two(Shown::Live(Button::Back), Shown::Danger(Button::Remove))
                ),
                (
                    "sweep-removing",
                    Bar::Two(Shown::Live(Button::Cancel), Shown::Danger(Button::Remove))
                ),
                (
                    "sweep-damaged",
                    Bar::Two(Shown::Live(Button::Back), Shown::Danger(Button::Remove))
                ),
                ("sweep-set-pin", back),
                ("mode", back),
                ("currency", back),
                ("currency-not-saved", back),
                ("time-zone", Bar::two(Button::Back, Button::Save)),
                ("time-zone-east-most", Bar::two(Button::Back, Button::Save)),
                ("activity-asking", back),
                ("activity-list", activity_first),
                ("activity-list-utc", activity_first),
                ("activity-list-local-age", activity_first),
                ("activity-list-local", activity_first),
                ("activity-detail-local", back),
                (
                    "activity-list-next",
                    Bar::three(Button::Back, Button::Prev, Button::Next)
                ),
                ("activity-list-short", back),
                ("activity-empty", back),
                ("activity-failed", back),
                ("activity-unanswered", back),
                ("activity-detail-send-failed", back),
                ("activity-detail-close", back),
                (
                    "activity-detail-onchain-pending",
                    Bar::two(Button::Back, Button::SpeedUp),
                ),
                (
                    "activity-detail-onchain-pending-locked",
                    Bar::Two(Shown::Live(Button::Back), Shown::Locked(Button::SpeedUp)),
                ),
                ("bump-rate", Bar::two(Button::Back, Button::Next)),
                (
                    "bump-rate-min",
                    Bar::Two(Shown::Live(Button::Back), Shown::Muted(Button::Next)),
                ),
                ("bump-confirm", Bar::two(Button::Back, Button::SpeedUp)),
                ("bump-confirm-high", Bar::two(Button::Back, Button::SpeedUp)),
                ("bump-sent", back),
                ("bump-confirmed", back),
                ("bump-failed", Bar::two(Button::Back, Button::TryAgain)),
                ("bump-unknown", back),
                ("update-restarting", Bar::Empty),
                ("update-not-done", back),
                ("update-unanswered", back),
                ("amount-empty", empty),
                ("amount-typed", amount),
                ("amount-full", amount),
                ("amount-fiat", till),
                ("amount-fiat-stale", till),
                ("amount-fiat-expired", till_unpriced),
                ("amount-fiat-unavailable", till_unpriced),
                ("amount-fiat-krw", till),
                ("receive-address-amount", back),
                ("invoice-asking", back),
                ("invoice-jit", back),
                ("invoice-why", Bar::one(Button::Code)),
                ("invoice-jit-large-fee", back),
                ("invoice-channel", back),
                ("invoice-fiat", back),
                ("invoice-fiat-flipped", back),
                ("invoice-fiat-long", back),
                ("invoice-failed", back),
                ("invoice-deposit-joining", back),
                ("invoice-received", back),
                ("invoice-received-under-1-sat", back),
                ("invoice-fiat-paid", back),
                ("invoice-fiat-paid-flipped", back),
                ("invoice-received-channel", back),
                ("invoice-lapsed", back),
                ("invoice-expired", back),
                ("invoice-unwatched", back),
                ("pay-camera", Bar::two(Button::Back, Button::TypeAddress)),
                ("pay-type-address", Bar::two(Button::Back, Button::Next)),
                (
                    "pay-type-address-error",
                    Bar::two(Button::Back, Button::Next)
                ),
                ("pay-parsing", back),
                ("pay-preparing", Bar::one(Button::Cancel)),
                (
                    "pay-amount-empty",
                    Bar::Three(
                        Shown::Live(Button::Back),
                        Shown::Live(Button::SendAll),
                        Shown::Muted(Button::Next),
                    )
                ),
                ("pay-amount-typed", onchain_amount),
                ("pay-lnurl-amount", onchain_amount),
                (
                    "pay-lnurl-amount-error",
                    Bar::Three(
                        Shown::Live(Button::Back),
                        Shown::Live(Button::SendAll),
                        Shown::Muted(Button::Next),
                    )
                ),
                ("pay-confirm", pay_confirm),
                ("pay-confirm-guarded", pay_guarded),
                ("pay-confirm-expired", back),
                ("pay-confirm-lnurl-clamped", pay_confirm),
                ("pay-confirm-bolt11-send-all", pay_confirm),
                ("pay-sending", Bar::One(Shown::Muted(Button::Back))),
                ("pay-sent", back),
                ("pay-sent-zero-fee", back),
                ("pay-sent-under-1-sat", back),
                ("pay-failed-retryable", pay_retry),
                ("pay-failed-terminal", back),
                ("pay-onchain-amount", onchain_amount),
                ("pay-onchain-confirm", pay_confirm),
                ("pay-onchain-confirm-equal", pay_confirm),
                ("pay-onchain-confirm-equal-warn", pay_confirm),
                ("pay-onchain-confirm-loading", pay_guarded),
                ("pay-onchain-confirm-over-cap", pay_confirm),
                ("pay-onchain-confirm-slow-err", pay_confirm),
                ("pay-onchain-confirm-refused", pay_guarded),
                ("pay-onchain-confirm-custom-over-cap", pay_confirm),
                ("pay-onchain-confirm-custom", pay_confirm),
                (
                    "pay-onchain-custom-fee",
                    Bar::two(Button::Back, Button::Next)
                ),
                ("pay-onchain-rate-risen", onchain_refresh),
                ("pay-onchain-duplicate", onchain_duplicate),
                ("pay-onchain-sent", back),
                ("pay-camera-failed", pay_scan_again),
                ("pay-parse-failed", pay_scan_again),
                ("setup-networks", paged),
                ("setup-networks-more", paged),
                ("setup-scanning", Bar::Empty),
                ("setup-no-networks", scan),
                ("setup-scan-failed", scan),
                ("setup-unanswered", scan),
                ("setup-camera", Bar::one(Button::Networks)),
                (
                    "setup-camera-failed",
                    Bar::two(Button::Networks, Button::ScanAgain),
                ),
                ("setup-name", Bar::two(Button::Networks, Button::Next)),
                ("setup-password", join),
                ("setup-password-short", muted),
                ("setup-password-shown", join),
                ("setup-password-key", join),
                ("setup-join-failed", join),
                ("setup-restarting", Bar::Empty),
                ("setup-not-stored", networks),
                (
                    "setup-by-hand",
                    Bar::three(Button::Back, Button::More, Button::Scan)
                ),
                ("status-halted-restarting", Bar::Empty),
                ("status-halted-updating", Bar::Empty),
                ("status-halted-not-updated", halted),
                ("pin-enter", Bar::one(Button::Back)),
                ("pin-locked", Bar::one(Button::Back)),
                ("pin-manage", Bar::one(Button::Back)),
                ("pin-manage-mandatory", Bar::one(Button::Back)),
                ("pin-set", Bar::one(Button::Back)),
                (
                    "pin-remove-confirm",
                    Bar::two(Button::Cancel, Button::Remove)
                ),
                ("more-backup-set-pin", back),
                ("more-backup-words", Bar::two(Button::Back, Button::Written)),
                ("welcome", Bar::Empty),
                ("welcome-not-saved", Bar::Empty),
                ("onboarding-currency", back),
                ("onboarding-currency-not-saved", back),
                ("onboarding-pin-prompt", back),
                ("onboarding-pin-mandatory", back),
                ("onboarding-pin-set", back),
                ("onboarding-pin-mismatch", back),
                ("onboarding-pin-storing", Bar::Empty),
                ("onboarding-pin-failed", back),
                (
                    "setup-onboarding",
                    Bar::three(Button::Back, Button::More, Button::Scan)
                ),
                ("onboarding-wallet", back),
                ("onboarding-wallet-not-created", back),
                ("onboarding-creating", Bar::Empty),
                (
                    "onboarding-wallet-ready",
                    Bar::two(Button::BackUpLater, Button::BackUpNow)
                ),
                ("onboarding-backup", Bar::one(Button::Written)),
                (
                    "onboarding-restore-count",
                    Bar::three(Button::TwelveWords, Button::TwentyFourWords, Button::Back)
                ),
                ("onboarding-starting", Bar::Empty),
                ("onboarding-not-started", back),
                ("seed-backup-locked", Bar::Empty),
                (
                    "seed-start",
                    Bar::three(Button::Back, Button::Create, Button::Restore)
                ),
                (
                    "seed-create-count",
                    Bar::three(Button::TwelveWords, Button::TwentyFourWords, Button::Back)
                ),
                ("seed-creating", Bar::Empty),
                (
                    "seed-create-refused",
                    Bar::three(Button::Back, Button::Create, Button::Restore)
                ),
                (
                    "seed-count",
                    Bar::three(Button::TwelveWords, Button::TwentyFourWords, Button::Back)
                ),
                ("seed-word", back),
                ("seed-word-offered", back),
                ("seed-word-one", back),
                ("seed-word-typed", back),
                ("seed-word-last", back),
                ("seed-review", Bar::one(Button::Import)),
                ("seed-review-wrong", Bar::One(Shown::Muted(Button::Import))),
                ("seed-review-more", Bar::two(Button::More, Button::Import)),
                ("seed-restarting", Bar::Empty),
                ("seed-not-stored", back),
                ("seed-backup", Bar::one(Button::Written)),
                ("seed-backup-more", Bar::two(Button::More, Button::Written)),
                ("seed-halted", Bar::one(Button::Update)),
                ("halted-config", Bar::one(Button::Update)),
                ("halted-lease-held", lease_held),
                (
                    "halted-takeover-confirm",
                    Bar::Two(Shown::Live(Button::Cancel), Shown::Danger(Button::TakeOver))
                ),
                ("halted-store-not-found", store_not_found),
                (
                    "halted-start-fresh-confirm",
                    Bar::Two(
                        Shown::Live(Button::Cancel),
                        Shown::Danger(Button::StartFresh)
                    )
                ),
                ("halted-support", halted),
                ("halted-lease-held-support", lease_held),
                (
                    "halted-takeover-confirm-support",
                    Bar::Two(Shown::Live(Button::Cancel), Shown::Danger(Button::TakeOver))
                ),
                (
                    "halted-start-fresh-confirm-support",
                    Bar::Two(
                        Shown::Live(Button::Cancel),
                        Shown::Danger(Button::StartFresh)
                    )
                ),
                ("status-routing-paused-support", Bar::one(Button::Receive)),
                ("support-halted-qr", back),
                ("support-routing-qr", back),
            ]
        );
    }

    #[test]
    fn two_buttons_sit_side_by_side_inside_the_lone_ones_area() {
        assert_eq!(LEFT.top_left, AREA.top_left);
        assert_eq!(
            RIGHT.top_left.x + RIGHT.size.width.cast_signed(),
            AREA.top_left.x + AREA.size.width.cast_signed()
        );
        assert!(LEFT.top_left.x + LEFT.size.width.cast_signed() < RIGHT.top_left.x);
        let bar = Bar::two(Button::More, Button::Scan);
        assert_eq!(bar.at(LEFT.center()), Some(Button::More));
        assert_eq!(bar.at(RIGHT.center()), Some(Button::Scan));
        assert_eq!(bar.at(AREA.center()), None);
    }
}
