//! Spec 01, Rendering and backer boundary: what the UI and its backer exchange.

use tender_fw_seed::Entropy;
use tender_fw_seed::words::Count;
use tender_fw_wifi::{Credentials, Scan};

use core::fmt;
use core::num::NonZeroU64;

use crate::activity::{ActivityCursor, ActivityPage, PageTooLarge};
use crate::address::{Address, ParseAddressError};
use crate::amount::{Msat, PositiveSats, Sats};
use crate::amount_entry::Typed;
use crate::bump::{BumpAnswer, BumpReadAnswer};
use crate::diagnostic::DiagnosticCode;
use crate::invoice::{INVOICE_MAX, Invoice, PaymentHash, QR_PREFIX_MAX};
use crate::mode::{BalanceDisplay, Currency, DeviceMode, Preference, QrOrientation};
use crate::model::{Network, Step, Time};
use crate::onboarding::OnboardingStep;
use crate::onchain::{
    CustomQuote, NoPreflight, OnchainAmount, OnchainDuplicate, OnchainSendId, QuotedRate,
    SatPerKvb, TiersQuote,
};
use crate::pay::{
    EstimateTarget, FeeEstimate, LightningSendAmount, NoParse, NoPrepare, NoSend,
    ParsedDestination, PreparedLightningQuote, ScanText, SendConsent, SentPayment,
};
use crate::pin::{NoPin, Pin, PinEpoch, PinOutcome, Unlocked};
use crate::sweep::{NoSweep, SweepChanged, SweepConfig, SweepPreview, SweepTargetText};
use crate::text;
use crate::time_zone::TzOffset;

/// What the backer last reported: each report replaces the one before.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Report {
    /// The node returned this error and stopped.
    Halted {
        code: DiagnosticCode,
        error: String,
        on: Halt,
    },
    /// The boot waits on a step of a shop till's onboarding.
    Onboarding(OnboardingStep),
    Running(Readings),
    /// The boot waits on seed setup, as NVS holds no seed, or holds one whose backup is shown
    /// (spec 03).
    Seed {
        /// Some only for a seed stored with its backup shown.
        backup: Option<Entropy>,
    },
    /// The boot waits on the owner PIN before it gives the words of a seed whose backup is owed
    /// (spec 03).
    SeedLocked,
    /// The boot waits on setup (spec 02), with the scan it made first, and the stored
    /// credentials it opens on, if any.
    Setup {
        /// Whether Back leaves setup for the welcome screen, as during onboarding.
        back: bool,
        filled: Option<Filled>,
        scan: Result<Scan, NoScan>,
    },
    /// The boot waits on setup behind the owner PIN, neither scanned nor handed credentials
    /// (spec 07).
    SetupLocked,
    Starting(Step),
    /// The boot waits for a mode to be chosen, as NVS holds neither a seed nor a mode (spec 03).
    Welcome,
}

/// What the boot halted on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Halt {
    /// Reading or validating the config partition, before Wi-Fi (spec 00).
    Config,
    /// Checking the image's version, before Wi-Fi (spec 04).
    Floor,
    /// Opening the freshness partition or the lease's records, or a store behind, diverged from
    /// or unchecked against the freshness record (spec 00). No screen resets it.
    Freshness,
    /// Another device holds the store's lease at `epoch` (spec 00).
    LeaseHeld {
        epoch: NonZeroU64,
    },
    Other,
    /// Reading or setting up the seed, before Wi-Fi (spec 03).
    Seed,
    /// The server has no store, and no new-store request names it (spec 00).
    StoreNotFound,
}

impl Halt {
    /// The halt on a store refused as leased. Only an epoch of at least 1 can be taken over:
    /// with none, or 0 for a store never leased, it is [`Self::Other`].
    #[must_use]
    pub fn lease_refused(lease_epoch: Option<u64>) -> Self {
        lease_epoch
            .and_then(NonZeroU64::new)
            .map_or(Self::Other, |epoch| Self::LeaseHeld { epoch })
    }

    /// The way past this halt the screen offers, if any.
    #[must_use]
    pub const fn recovery(self) -> Option<Recovery> {
        match self {
            Self::Config | Self::Floor | Self::Freshness | Self::Other | Self::Seed => None,
            Self::LeaseHeld { epoch } => Some(Recovery::ForceTakeover { lease_epoch: epoch }),
            Self::StoreNotFound => Some(Recovery::StartFresh),
        }
    }
}

/// A person's confirmed way past a store the node would not open.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Recovery {
    /// Take the lease over from its holder at this epoch.
    ForceTakeover { lease_epoch: NonZeroU64 },
    /// Initialise an empty store.
    StartFresh,
}

/// Stored credentials setup opens on: those a person asked to change, or those that never
/// joined and just failed to associate, with the station's `wifi_err_reason_t` then.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Filled {
    pub credentials: Credentials,
    pub reason: Option<u16>,
}

/// Why a closed channel's released sweep is held instead of moving on chain (spec 01).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClosingHold {
    /// Network fees exceed the wallet's sweep policy; moves automatically when fees fall.
    HighFees,
    /// Output is too small to cover its sweep fee at current rates; moves if fees fall enough.
    TooSmall,
}

/// Closed-channel funds awaiting confirmation or sweep, with any active sweep hold.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PendingClosing {
    pub amount: Sats,
    pub held: Option<ClosingHold>,
}

/// Funds neither spendable nor settled, by where they are headed; each `None` only at zero
/// millisatoshis.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Pending {
    pub closing: Option<PendingClosing>,
    pub incoming: Option<Sats>,
    pub sending: Option<Sats>,
}

/// The running node's figures, as last read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Readings {
    /// Coins held locked for a reason that was lost, never added to `spendable` or `pending`
    /// (spec 01, Screens).
    pub held: Option<PositiveSats>,
    /// The LSP is disconnected, after connecting since the node started or for 300 s since.
    pub offline: bool,
    pub peers: usize,
    /// Never added to `spendable`.
    pub pending: Pending,
    /// Rapid Gossip Sync rejected a snapshot against the board's bounds (a cold rejection leaves
    /// the graph empty for non-LSP sends; a warm rejection retains the previous graph) (spec 00 and 01).
    pub routing_paused: bool,
    pub spendable: Sats,
    /// When the chain view behind the balance last synced, if both of the node's wallets have.
    pub synced: Option<Time>,
    /// Tender found funds in neither `spendable` nor `pending` (spec 01, Screens).
    pub uncounted: bool,
}

/// What the UI asks the backer for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Request {
    /// Store this seed's backup as acknowledged and restart the board (spec 03); answered only
    /// if it cannot.
    Acknowledge(Entropy),
    /// The page of activity entries at `cursor`, the newest if none, answered with `ticket`.
    Activity {
        cursor: Option<ActivityCursor>,
        ticket: Ticket,
    },
    /// A new address to receive to.
    Address,
    /// Step back from onboarding's owner PIN or wallet screen.
    BackToCurrency,
    /// Leave onboarding, its setup or seed setup for the welcome screen (spec 03); refused once
    /// a seed is stored.
    BackToWelcome,
    /// Fee-bump a confirming on-chain send under `id` to `fee_rate`, answered with `ticket`.
    BumpOnchain {
        epoch: PinEpoch,
        fee_rate: SatPerKvb,
        id: OnchainSendId,
        ticket: Ticket,
    },
    /// Cancel an in-flight auto-sweep address check and invalidate any pending validated target.
    CancelSweepResolve,
    /// Store the currency picked in onboarding; answered only if it cannot.
    ChooseCurrency(Currency),
    /// Store the mode picked on the welcome screen (spec 03); answered only if it cannot.
    ChooseMode(DeviceMode),
    /// The words of this seed, shown on the running board, are saved: acknowledge it,
    /// answered with [`Answer::BackupConfirmed`] (spec 03).
    ConfirmRunningBackup { entropy: Entropy, epoch: PinEpoch },
    /// The words of this seed, a shop till's, are saved: acknowledge it and restart the
    /// board (spec 03); answered only if it cannot.
    ConfirmSeedBackup(Entropy),
    /// Draw a seed of this many words, store it with its backup shown, and answer with it
    /// (spec 03).
    Create(Count),
    /// Draw a shop till's 12-word seed, store it with its backup put off, and answer with it
    /// (spec 03).
    CreateMerchantSeed,
    /// Estimate the routing fee of a send for the parsed destination bound to `parse_ticket`,
    /// answered with `ticket`.
    EstimateFee {
        epoch: PinEpoch,
        max_fee: Msat,
        parse_ticket: Ticket,
        target: EstimateTarget,
        ticket: Ticket,
    },
    /// Restart into the node with the backup put off (spec 03); answered only if it cannot.
    FinishOnboarding,
    /// Have the next boot take the store's lease over from its holder at `lease_epoch`, and
    /// restart the board (spec 00); answered only if it cannot.
    ForceTakeover {
        epoch: PinEpoch,
        lease_epoch: NonZeroU64,
    },
    /// Store this seed, its backup acknowledged, and restart the board (spec 03); answered only
    /// if it cannot.
    Import(Entropy),
    /// A Lightning invoice for `amount`, answered with `ticket`.
    Invoice { ticket: Ticket, amount: Typed },
    /// Store these credentials and restart the board (spec 02); answered only if it cannot.
    Join {
        credentials: Credentials,
        epoch: PinEpoch,
    },
    /// Parse a scanned QR payload, answered with `ticket`.
    ParseInvoice {
        epoch: PinEpoch,
        raw: ScanText,
        ticket: Ticket,
    },
    /// Quote a custom fee rate for the parsed on-chain address bound to `parse_ticket`, answered
    /// with `ticket`.
    PreflightOnchainCustom {
        amount: OnchainAmount,
        duplicate: OnchainDuplicate,
        epoch: PinEpoch,
        parse_ticket: Ticket,
        rate: SatPerKvb,
        ticket: Ticket,
    },
    /// Quote Slow, Normal, and Fast tiers for the parsed on-chain address bound to `parse_ticket`,
    /// answered with `ticket`.
    PreflightOnchainTiers {
        amount: OnchainAmount,
        duplicate: OnchainDuplicate,
        epoch: PinEpoch,
        parse_ticket: Ticket,
        ticket: Ticket,
    },
    /// Quote the spendable amount and routing fee for sending all to the amountless BOLT 11
    /// invoice bound to `parse_ticket`, answered with `ticket`.
    PrepareBolt11SendAll {
        epoch: PinEpoch,
        parse_ticket: Ticket,
        ticket: Ticket,
    },
    /// Fetch and verify an invoice from the resolved LNURL-pay target bound to `parse_ticket`,
    /// answered with `ticket`.
    PrepareLnurl {
        amount: LightningSendAmount,
        epoch: PinEpoch,
        parse_ticket: Ticket,
        ticket: Ticket,
    },
    /// Read live fee/rate state of an on-chain send before bumping, answered with `ticket`.
    ReadBump { id: OnchainSendId, ticket: Ticket },
    /// The seed whose backup is owed, answered with [`Answer::SeedForBackup`] (spec 07).
    ReadSeedForBackup { epoch: PinEpoch },
    /// Read the current auto-sweep config and status, answered with `ticket`.
    ReadSweep { epoch: PinEpoch, ticket: Ticket },
    /// Remove the owner PIN, answered with `ticket` (spec 07).
    RemovePin { epoch: PinEpoch, ticket: Ticket },
    /// Remove the saved auto-sweep target and stop sweeping, answered with `ticket`.
    RemoveSweep { epoch: PinEpoch, ticket: Ticket },
    /// Resolve and network-check a candidate auto-sweep target, answered with `ticket`.
    ResolveSweep {
        epoch: PinEpoch,
        target: SweepTargetText,
        ticket: Ticket,
    },
    /// Persist and activate the validated auto-sweep target bound to `resolve_ticket`.
    SaveSweep {
        epoch: PinEpoch,
        resolve_ticket: Ticket,
        ticket: Ticket,
    },
    /// Keep `offset` across restarts; no answer comes.
    SaveTimeZone { offset: TzOffset },
    /// The access points in range (spec 02).
    Scan { epoch: PinEpoch },
    /// Send a payment for the parsed destination bound to `parse_ticket`, answered with `ticket`.
    Send {
        consent: SendConsent,
        epoch: PinEpoch,
        max_fee: Msat,
        parse_ticket: Ticket,
        ticket: Ticket,
    },
    /// Send on chain to the parsed address bound to `parse_ticket`, answered with `ticket`.
    SendOnchain {
        amount: OnchainAmount,
        duplicate: OnchainDuplicate,
        epoch: PinEpoch,
        fee_rate: QuotedRate,
        parse_ticket: Ticket,
        ticket: Ticket,
    },
    /// Store whether the status screen shows amounts, answered with [`Answer::Saved`] (spec 07).
    SetBalanceDisplay {
        balance: BalanceDisplay,
        epoch: PinEpoch,
    },
    /// Store this local currency, answered with [`Answer::Saved`] (spec 07).
    SetCurrency { currency: Currency, epoch: PinEpoch },
    /// Store this device mode, answered with [`Answer::Saved`] (spec 07).
    SetMode { mode: DeviceMode, epoch: PinEpoch },
    /// Store this owner PIN, answered with `ticket` (spec 07).
    SetPin {
        epoch: PinEpoch,
        pin: Pin,
        ticket: Ticket,
    },
    /// Store this customer QR orientation, answered with [`Answer::Saved`] (spec 07).
    SetQrOrientation {
        orientation: QrOrientation,
        epoch: PinEpoch,
    },
    /// Pause or resume the saved auto-sweep target, answered with `ticket`.
    SetSweepEnabled {
        enabled: bool,
        epoch: PinEpoch,
        ticket: Ticket,
    },
    /// Mark the stored credentials as asking for setup and restart (spec 02); answered only if
    /// it cannot.
    Setup { epoch: PinEpoch },
    /// Go on from onboarding's owner PIN without one (spec 07).
    SkipPin,
    /// Have the next boot initialise an empty store, and restart the board (spec 00); answered
    /// only if it cannot.
    StartFreshStore { epoch: PinEpoch },
    /// Trigger an immediate auto-sweep of available funds, answered with `ticket`.
    SweepNow { epoch: PinEpoch, ticket: Ticket },
    /// The scan and stored credentials boot setup opens on, once the PIN is entered, answered
    /// with `ticket` (spec 07).
    UnlockSetup { epoch: PinEpoch, ticket: Ticket },
    /// Restart into the updater (spec 04); answered only if it cannot.
    Update { epoch: PinEpoch },
    /// Compare this with the owner PIN, answered with `ticket` (spec 07).
    VerifyPin {
        epoch: PinEpoch,
        pin: Pin,
        ticket: Ticket,
    },
}

impl Request {
    /// The request as made under the unlock of `now`. The screens that build a gated request
    /// do not know it, so every one of them passes through here.
    pub(crate) fn stamp(&mut self, now: PinEpoch) {
        match self {
            Self::Acknowledge(_)
            | Self::Activity { .. }
            | Self::Address
            | Self::BackToCurrency
            | Self::BackToWelcome
            | Self::CancelSweepResolve
            | Self::ChooseCurrency(_)
            | Self::ChooseMode(_)
            | Self::ConfirmSeedBackup(_)
            | Self::Create(_)
            | Self::CreateMerchantSeed
            | Self::FinishOnboarding
            | Self::Import(_)
            | Self::Invoice { .. }
            | Self::ReadBump { .. }
            | Self::SaveTimeZone { .. }
            | Self::SkipPin => {}
            Self::BumpOnchain { epoch, .. }
            | Self::ConfirmRunningBackup { epoch, .. }
            | Self::EstimateFee { epoch, .. }
            | Self::ForceTakeover { epoch, .. }
            | Self::Join { epoch, .. }
            | Self::ParseInvoice { epoch, .. }
            | Self::PreflightOnchainCustom { epoch, .. }
            | Self::PreflightOnchainTiers { epoch, .. }
            | Self::PrepareBolt11SendAll { epoch, .. }
            | Self::PrepareLnurl { epoch, .. }
            | Self::ReadSeedForBackup { epoch }
            | Self::ReadSweep { epoch, .. }
            | Self::RemovePin { epoch, .. }
            | Self::RemoveSweep { epoch, .. }
            | Self::ResolveSweep { epoch, .. }
            | Self::SaveSweep { epoch, .. }
            | Self::Scan { epoch }
            | Self::Send { epoch, .. }
            | Self::SendOnchain { epoch, .. }
            | Self::SetBalanceDisplay { epoch, .. }
            | Self::SetCurrency { epoch, .. }
            | Self::SetMode { epoch, .. }
            | Self::SetPin { epoch, .. }
            | Self::SetQrOrientation { epoch, .. }
            | Self::SetSweepEnabled { epoch, .. }
            | Self::Setup { epoch }
            | Self::StartFreshStore { epoch }
            | Self::SweepNow { epoch, .. }
            | Self::UnlockSetup { epoch, .. }
            | Self::Update { epoch }
            | Self::VerifyPin { epoch, .. } => *epoch = now,
        }
    }

    /// Whether it takes a ticket that no later request may carry.
    pub(crate) const fn ticketed(&self) -> bool {
        match self {
            Self::Acknowledge(_)
            | Self::Address
            | Self::BackToCurrency
            | Self::BackToWelcome
            | Self::CancelSweepResolve
            | Self::ChooseCurrency(_)
            | Self::ChooseMode(_)
            | Self::ConfirmRunningBackup { .. }
            | Self::ConfirmSeedBackup(_)
            | Self::Create(_)
            | Self::CreateMerchantSeed
            | Self::FinishOnboarding
            | Self::ForceTakeover { .. }
            | Self::Import(_)
            | Self::Join { .. }
            | Self::ReadSeedForBackup { .. }
            | Self::SaveTimeZone { .. }
            | Self::Scan { .. }
            | Self::SetBalanceDisplay { .. }
            | Self::SetCurrency { .. }
            | Self::SetMode { .. }
            | Self::SetQrOrientation { .. }
            | Self::Setup { .. }
            | Self::SkipPin
            | Self::StartFreshStore { .. }
            | Self::Update { .. } => false,
            Self::Activity { .. }
            | Self::BumpOnchain { .. }
            | Self::EstimateFee { .. }
            | Self::Invoice { .. }
            | Self::ParseInvoice { .. }
            | Self::PreflightOnchainCustom { .. }
            | Self::PreflightOnchainTiers { .. }
            | Self::PrepareBolt11SendAll { .. }
            | Self::PrepareLnurl { .. }
            | Self::ReadBump { .. }
            | Self::ReadSweep { .. }
            | Self::RemovePin { .. }
            | Self::RemoveSweep { .. }
            | Self::ResolveSweep { .. }
            | Self::SaveSweep { .. }
            | Self::Send { .. }
            | Self::SendOnchain { .. }
            | Self::SetPin { .. }
            | Self::SetSweepEnabled { .. }
            | Self::SweepNow { .. }
            | Self::UnlockSetup { .. }
            | Self::VerifyPin { .. } => true,
        }
    }
}

/// The backer's answer to a [`Request`], or why it has none.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Answer {
    Acknowledge(NoStore),
    /// The answer to the activity request that carried `ticket`.
    Activity {
        page: Result<ActivityPage, NoActivity>,
        ticket: Ticket,
    },
    Address(Result<Address, NoAddress>),
    /// Whether the running board stored the backup as acknowledged.
    BackupConfirmed(Result<(), NoBackup>),
    /// The answer to the bump-read request that carried `ticket`.
    BumpRead {
        outcome: BumpReadAnswer,
        ticket: Ticket,
    },
    /// The answer to the fee-bump request that carried `ticket`.
    Bumped {
        outcome: BumpAnswer,
        ticket: Ticket,
    },
    Create(Result<Entropy, NoCreate>),
    /// The answer to the fee estimate request that carried `ticket`.
    EstimatedFee {
        estimate: FeeEstimate,
        ticket: Ticket,
    },
    Import(NoStore),
    /// The answer to the invoice request that carried `ticket`.
    Invoice {
        ticket: Ticket,
        invoice: Result<Invoice, NoInvoice>,
    },
    /// How the invoice for `payment_hash`, made for the request that carried `ticket`, ended.
    Invoiced {
        ticket: Ticket,
        payment_hash: PaymentHash,
        end: Result<Paid, NoPayment>,
    },
    Join(NoJoin),
    /// The answer to the Lightning send preparation that carried `ticket`.
    LightningPrepared {
        outcome: Result<PreparedLightningQuote, NoPrepare>,
        ticket: Ticket,
    },
    /// The answer to the custom on-chain preflight that carried `ticket`.
    OnchainCustomPreflight {
        outcome: Result<CustomQuote, NoPreflight>,
        ticket: Ticket,
    },
    /// The answer to the tiered on-chain preflight that carried `ticket`.
    OnchainTiersPreflight {
        outcome: Result<Box<TiersQuote>, NoPreflight>,
        ticket: Ticket,
    },
    /// The answer to the parse request that carried `ticket`.
    Parsed {
        parsed: Result<ParsedDestination, NoParse>,
        ticket: Ticket,
    },
    /// The answer to the removal that carried `ticket`.
    PinRemoved {
        outcome: Result<(), NoPin>,
        ticket: Ticket,
    },
    /// The answer to the new PIN that carried `ticket`.
    PinSet {
        outcome: Result<(), NoPin>,
        ticket: Ticket,
    },
    /// The answer to the check that carried `ticket`.
    PinVerified {
        outcome: PinOutcome,
        ticket: Ticket,
    },
    Recovery(NoRecovery),
    /// The setting stored, or why it was not.
    Saved(Result<Preference, NoSave>),
    Scan(Result<Scan, NoScan>),
    /// The seed whose backup is owed, for its words.
    SeedForBackup(Result<Entropy, NoBackup>),
    /// The answer to the send request that carried `ticket`.
    Sent {
        outcome: Result<SentPayment, NoSend>,
        ticket: Ticket,
    },
    Setup(NoJoin),
    /// The answer to the boot-setup unlock that carried `ticket`.
    SetupUnlocked {
        outcome: Result<Box<Unlocked>, NoPin>,
        ticket: Ticket,
    },
    /// The answer to an auto-sweep save, toggle, or remove request that carried `ticket`.
    SweepChanged {
        outcome: Result<SweepChanged, NoSweep>,
        ticket: Ticket,
    },
    /// The answer to an auto-sweep address validation that carried `ticket`.
    SweepResolved {
        outcome: Result<SweepPreview, NoSweep>,
        ticket: Ticket,
    },
    /// The answer to reading auto-sweep state that carried `ticket`.
    SweepState {
        outcome: Result<SweepConfig, NoSweep>,
        ticket: Ticket,
    },
    /// The answer to a manual `SweepNow` request that carried `ticket`.
    SweepTriggered {
        outcome: Result<(), NoSweep>,
        ticket: Ticket,
    },
    Update(NoUpdate),
}

impl Answer {
    /// The node makes it, though main also refuses some of these requests itself.
    #[must_use]
    pub const fn is_node_owned(&self) -> bool {
        match self {
            Self::Acknowledge(_)
            | Self::BackupConfirmed(_)
            | Self::Create(_)
            | Self::Import(_)
            | Self::Join(_)
            | Self::PinRemoved { .. }
            | Self::PinSet { .. }
            | Self::PinVerified { .. }
            | Self::Recovery(_)
            | Self::Saved(_)
            | Self::Scan(_)
            | Self::SeedForBackup(_)
            | Self::Setup(_)
            | Self::SetupUnlocked { .. }
            | Self::SweepChanged { .. }
            | Self::SweepState { .. }
            | Self::SweepTriggered { .. }
            | Self::Update(_) => false,
            Self::Activity { .. }
            | Self::Address(_)
            | Self::BumpRead { .. }
            | Self::Bumped { .. }
            | Self::EstimatedFee { .. }
            | Self::Invoice { .. }
            | Self::Invoiced { .. }
            | Self::LightningPrepared { .. }
            | Self::OnchainCustomPreflight { .. }
            | Self::OnchainTiersPreflight { .. }
            | Self::Parsed { .. }
            | Self::Sent { .. }
            | Self::SweepResolved { .. } => true,
        }
    }
}

/// The number an invoice request and every answer to it carry. The screen takes a new one for
/// each request, wrapping from `u32::MAX` to 0 (spec 01, Screens).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Ticket(pub u32);

impl Ticket {
    #[must_use]
    pub const fn next(self) -> Self {
        Self(self.0.wrapping_add(1))
    }
}

/// Most characters an answer keeps of the node's error (spec 01, Rendering and backer boundary).
pub const REASON_MAX: usize = 160;

/// The node's error as text, at most `REASON_MAX` characters, cut with an ellipsis when
/// longer, as an LSP's reply can make it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Reason(String);

impl From<&str> for Reason {
    fn from(reason: &str) -> Self {
        Self(text::cut(reason, REASON_MAX))
    }
}

impl From<String> for Reason {
    fn from(reason: String) -> Self {
        Self::from(reason.as_str())
    }
}

impl AsRef<str> for Reason {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Where the boot is when a request comes that it answers only in another phase.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum Elsewhere {
    #[error("the boot halted")]
    Halted,
    #[error("the boot runs the node")]
    Running,
    #[error("the boot waits on seed setup")]
    SeedSetup,
    #[error("the boot waits on Wi-Fi setup")]
    WifiSetup,
}

/// Why an activity request got no page.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum NoActivity {
    #[error("the activity summary is corrupt")]
    CorruptMeta,
    #[error("the node gave a cursor the screen does not keep")]
    Cursor,
    #[error("the board does not take it now")]
    Elsewhere(#[source] Elsewhere),
    #[error("the node refused the page's cursor")]
    InvalidCursor,
    #[error("reading activity storage")]
    Kv,
    #[error("listing activity entries")]
    List,
    #[error("the node is not ready")]
    NotServing,
    #[error("the node is stopping")]
    Shutdown,
    #[error("a read of the page did not finish")]
    Task,
    #[error("the node gave a page the screen does not keep")]
    TooMany(#[source] PageTooLarge),
    #[error("asking for activity")]
    Unsent(#[source] Unsent),
}

/// Why an address request got no address.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum NoAddress {
    #[error("the board does not take it now")]
    Elsewhere(#[source] Elsewhere),
    #[error("an address the screen will not show")]
    Invalid(#[source] ParseAddressError),
    #[error("asking the node for an address: {reason}")]
    Node { reason: Reason },
    #[error("asking for an address")]
    Unsent(#[source] Unsent),
}

/// Why an invoice request got no invoice.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum NoInvoice {
    #[error("the node is still making another invoice")]
    Busy,
    #[error("a deposit may be joining the channel: try again later, or ask for less")]
    DepositJoining,
    #[error("the board does not take it now")]
    Elsewhere(#[source] Elsewhere),
    #[error("an invoice the screen will not show")]
    Invalid(#[source] InvalidInvoice),
    #[error("asking the node for an invoice: {reason}")]
    Node { reason: Reason },
    #[error("an invoice of {length} characters, more than the {INVOICE_MAX} the screen shows")]
    TooLong { length: usize },
    #[error("asking for an invoice")]
    Unsent(#[source] Unsent),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Paid {
    /// What reached the balance, in whole satoshis rounded down.
    pub received: Sats,
    pub withheld: Withheld,
}

impl Paid {
    /// `received` is what is left once the LSP has kept `withheld`.
    #[must_use]
    pub fn new(received: Msat, withheld: Msat) -> Self {
        Self {
            received: received.floored(),
            withheld: withheld.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Withheld {
    None,
    /// Whole satoshis, rounded down.
    Sats(PositiveSats),
    UnderOneSat,
}

impl From<Msat> for Withheld {
    fn from(withheld: Msat) -> Self {
        match (withheld, PositiveSats::new(withheld.floored())) {
            (Msat(0), _) => Self::None,
            (_, None) => Self::UnderOneSat,
            (_, Some(sats)) => Self::Sats(sats),
        }
    }
}

/// Why the node stopped following an invoice without a payment.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum NoPayment {
    /// None was received by the time Tender ended the invoice.
    #[error("the invoice expired unpaid")]
    Expired,
    #[error("following the invoice: {reason}")]
    Node { reason: Reason },
}

/// Why the node's invoice is not one the screen shows.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum InvalidInvoice {
    #[error("an invoice for {}, not the {asked} asked for", amount_of(.invoice.as_ref()))]
    Amount { asked: Sats, invoice: Option<Msat> },
    #[error("an invoice with {character:?} at character {at}, not bech32 in one case")]
    Characters { at: usize, character: char },
    #[error("an invoice starting {prefix:?}, not {network}'s \"{}\"", network.invoice_prefix())]
    Network { network: Network, prefix: String },
    #[error(
        "a QR text of {length} bytes, starting {start:?}, that does not end in \"=\" and the \
         invoice in uppercase"
    )]
    Qr { length: usize, start: String },
    #[error(
        "a QR text, starting {start:?}, with {length} bytes before the invoice, more than \
         {QR_PREFIX_MAX}"
    )]
    QrPrefix { length: usize, start: String },
}

fn amount_of(invoice: Option<&Msat>) -> String {
    invoice.map_or_else(|| "no amount".to_owned(), ToString::to_string)
}

/// Why the running board gave no seed to back up, or did not store its backup as confirmed.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum NoBackup {
    #[error("no seed is stored")]
    Absent,
    #[error("the backup is already confirmed, and the words are not shown again")]
    Acknowledged,
    #[error("another seed is stored than the one shown")]
    Differs,
    #[error("the board does not take it now")]
    Elsewhere(#[source] Elsewhere),
    #[error("locked: enter the PIN again")]
    Locked,
    #[error("PIN storage unreadable")]
    PinDamaged,
    #[error("no PIN is set")]
    PinUnset,
    /// The firmware's reason, as its text.
    #[error("reading the seed's slot: {reason}")]
    Read { reason: String },
    #[error("asking the board about the seed")]
    Unsent(#[source] Unsent),
    /// ESP-IDF's error, as its text (spec 02, Boundaries & constraints).
    #[error("writing the seed to NVS: {reason}")]
    Write { reason: String },
}

/// Why Create drew or stored no seed.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum NoCreate {
    /// ESP-IDF's error, as its text (spec 02, Boundaries & constraints).
    #[error("clearing the count of boot restarts: {reason}")]
    Count { reason: String },
    #[error("the board does not take it now")]
    Elsewhere(#[source] Elsewhere),
    /// The firmware's reason, as its text.
    #[error("recording the new wallet's remote store: {reason}")]
    NewStore { reason: String },
    /// The firmware's reading of the RNG's source, as text (spec 03, Boundaries & constraints).
    #[error("refusing to draw a seed: {reason}")]
    Off { reason: String },
    #[error("set an Owner PIN before creating a wallet")]
    PinRequired,
    /// The firmware's reason, as its text.
    #[error("reading the seed's slot: {reason}")]
    Read { reason: String },
    #[error("a seed is already stored, and a seed is never replaced")]
    Stored,
    #[error("asking to create a seed")]
    Unsent(#[source] Unsent),
    /// ESP-IDF's error, as its text (spec 02, Boundaries & constraints).
    #[error("writing the seed to NVS: {reason}")]
    Write { reason: String },
}

/// Why a join's credentials, or a request for setup, were not stored, so the board did not
/// restart.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum NoJoin {
    #[error("the board does not take it now")]
    Elsewhere(#[source] Elsewhere),
    #[error("locked: enter the PIN again")]
    Locked,
    #[error("PIN storage unreadable")]
    PinDamaged,
    #[error("setup already shows")]
    Showing,
    /// ESP-IDF's error, as its text (spec 02, Boundaries & constraints).
    #[error("storing the credentials: {reason}")]
    Store { reason: String },
    #[error("asking to join")]
    Unsent(#[source] Unsent),
}

/// Why a recovery request was not stored, so the board did not restart.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum NoRecovery {
    #[error("no seed is stored")]
    Absent,
    /// ESP-IDF's error, as its text (spec 02, Boundaries & constraints).
    #[error("clearing the count of boot restarts: {reason}")]
    Count { reason: String },
    #[error("the board does not take it now")]
    Elsewhere(#[source] Elsewhere),
    /// The firmware's reason, as its text.
    #[error("deriving the store's identity: {reason}")]
    Identity { reason: String },
    #[error("locked: enter the PIN again")]
    Locked,
    #[error("the halt does not offer this recovery")]
    NotOffered,
    #[error("PIN storage unreadable")]
    PinDamaged,
    /// The firmware's reason, as its text.
    #[error("reading the seed's slot: {reason}")]
    Read { reason: String },
    #[error("asking to recover the store")]
    Unsent(#[source] Unsent),
    /// ESP-IDF's error, as its text (spec 02, Boundaries & constraints).
    #[error("writing the request to NVS: {reason}")]
    Write { reason: String },
}

/// Why an imported seed, or a backup's acknowledgement, was not stored, so the board did not
/// restart.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum NoStore {
    #[error("no seed is stored whose backup to acknowledge")]
    Absent,
    /// ESP-IDF's error, as its text (spec 02, Boundaries & constraints).
    #[error("clearing the count of boot restarts: {reason}")]
    Count { reason: String },
    #[error("another seed is already stored, and a seed is never replaced")]
    Differs,
    #[error("the board does not take it now")]
    Elsewhere(#[source] Elsewhere),
    #[error("the seed's backup is not recorded as put off")]
    NotDeferred,
    #[error("PIN storage unreadable")]
    PinDamaged,
    #[error("set an Owner PIN before restoring a wallet")]
    PinRequired,
    /// The firmware's reason, as its text.
    #[error("reading the seed's slot: {reason}")]
    Read { reason: String },
    #[error("asking to store the seed")]
    Unsent(#[source] Unsent),
    /// ESP-IDF's error, as its text (spec 02, Boundaries & constraints).
    #[error("writing the seed to NVS: {reason}")]
    Write { reason: String },
}

/// Why an update request did not restart the board into the updater, which leaves the node as
/// it was (spec 04, The update).
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum NoUpdate {
    /// ESP-IDF's error, as its text (spec 02, Boundaries & constraints).
    #[error("clearing the count of boot restarts: {reason}")]
    Count { reason: String },
    #[error("the board does not take it now")]
    Elsewhere(#[source] Elsewhere),
    /// The firmware's error, as its text.
    #[error("erasing otadata: {reason}")]
    Erase { reason: String },
    #[error("locked: enter the PIN again")]
    Locked,
    #[error("PIN storage unreadable")]
    PinDamaged,
    #[error("asking for the updater")]
    Unsent(#[source] Unsent),
}

/// Why a setting was not stored, which leaves the one before.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum NoSave {
    #[error("the board does not take it now")]
    Elsewhere(#[source] Elsewhere),
    #[error("locked: enter the PIN again")]
    Locked,
    #[error("PIN storage unreadable")]
    PinDamaged,
    #[error("asking to save the setting")]
    Unsent(#[source] Unsent),
    /// The firmware's account of the write, its key, value and ESP-IDF's error.
    #[error("saving the setting: {reason}")]
    Write { reason: String },
}

/// Why a scan has no result.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum NoScan {
    /// ESP-IDF's error, as its text (spec 02, Boundaries & constraints).
    #[error("scanning: {reason}")]
    Driver { reason: String },
    #[error("the board does not take it now")]
    Elsewhere(#[source] Elsewhere),
    #[error("locked: enter the PIN again")]
    Locked,
    #[error("PIN storage unreadable")]
    PinDamaged,
    #[error("asking for a scan")]
    Unsent(#[source] Unsent),
}

/// The room a shell gives its queue of requests to the backer, of any kind, and of answers back.
pub const ROOM: usize = 1;

/// Why something sent across the boundary, a request or an answer, did not cross it.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum Unsent {
    #[error("the other end has stopped")]
    Closed,
    #[error("{ROOM} already waiting, the most there can be")]
    Full,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_answer_is_node_owned_or_not() {
        let ticket = Ticket(0);
        let closed = Unsent::Closed;
        let node = [
            Answer::Activity {
                page: Err(NoActivity::Unsent(closed)),
                ticket,
            },
            Answer::Address(Err(NoAddress::Unsent(closed))),
            Answer::BumpRead {
                outcome: BumpReadAnswer::Refused(crate::NoBump::Unsent(closed)),
                ticket,
            },
            Answer::Bumped {
                outcome: BumpAnswer::Failed(crate::NoBump::Unsent(closed)),
                ticket,
            },
            Answer::EstimatedFee {
                estimate: FeeEstimate::Unavailable,
                ticket,
            },
            Answer::Invoice {
                ticket,
                invoice: Err(NoInvoice::Unsent(closed)),
            },
            Answer::Invoiced {
                ticket,
                payment_hash: PaymentHash([0; 32]),
                end: Err(NoPayment::Expired),
            },
            Answer::Parsed {
                parsed: Err(NoParse::Unsent(closed)),
                ticket,
            },
            Answer::Sent {
                outcome: Err(NoSend::Unsent(closed)),
                ticket,
            },
            Answer::SweepResolved {
                outcome: Err(crate::NoSweep::Unsent(closed)),
                ticket,
            },
        ];
        let main = [
            Answer::Acknowledge(NoStore::Unsent(closed)),
            Answer::BackupConfirmed(Err(NoBackup::Unsent(closed))),
            Answer::SeedForBackup(Err(NoBackup::Unsent(closed))),
            Answer::Create(Err(NoCreate::Unsent(closed))),
            Answer::Import(NoStore::Unsent(closed)),
            Answer::Join(NoJoin::Unsent(closed)),
            Answer::PinRemoved {
                outcome: Err(NoPin::Unsent(closed)),
                ticket,
            },
            Answer::PinSet {
                outcome: Err(NoPin::Unsent(closed)),
                ticket,
            },
            Answer::PinVerified {
                outcome: PinOutcome::Refused(NoPin::Unsent(closed)),
                ticket,
            },
            Answer::Recovery(NoRecovery::Unsent(closed)),
            Answer::Saved(Err(NoSave::Unsent(closed))),
            Answer::Scan(Err(NoScan::Unsent(closed))),
            Answer::Setup(NoJoin::Unsent(closed)),
            Answer::SetupUnlocked {
                outcome: Err(NoPin::Unsent(closed)),
                ticket,
            },
            Answer::SweepChanged {
                outcome: Err(crate::NoSweep::Unsent(closed)),
                ticket,
            },
            Answer::SweepState {
                outcome: Err(crate::NoSweep::Unsent(closed)),
                ticket,
            },
            Answer::SweepTriggered {
                outcome: Err(crate::NoSweep::Unsent(closed)),
                ticket,
            },
            Answer::Update(NoUpdate::Unsent(closed)),
        ];
        for answer in node {
            assert!(answer.is_node_owned(), "{answer:?}");
        }
        for answer in main {
            assert!(!answer.is_node_owned(), "{answer:?}");
        }
    }

    #[test]
    fn a_lease_is_offered_for_takeover_only_at_an_epoch_of_1_or_more() {
        assert_eq!(Halt::lease_refused(None), Halt::Other);
        assert_eq!(Halt::lease_refused(Some(0)), Halt::Other);
        for epoch in [NonZeroU64::MIN, NonZeroU64::MAX] {
            let halt = Halt::lease_refused(Some(epoch.get()));
            assert_eq!(halt, Halt::LeaseHeld { epoch });
            assert_eq!(
                halt.recovery(),
                Some(Recovery::ForceTakeover { lease_epoch: epoch })
            );
        }
    }

    #[test]
    fn only_a_held_lease_and_a_missing_store_have_a_way_past() {
        assert_eq!(Halt::StoreNotFound.recovery(), Some(Recovery::StartFresh));
        for halt in [
            Halt::Config,
            Halt::Floor,
            Halt::Freshness,
            Halt::Other,
            Halt::Seed,
        ] {
            assert_eq!(halt.recovery(), None, "{halt:?}");
        }
    }

    #[test]
    fn withheld_from_msat_at_0_1_999_1000_1999() {
        let one = PositiveSats::new(Sats(1)).map(Withheld::Sats);
        assert_eq!(
            [0, 1, 999, 1_000, 1_999].map(|msat| Some(Withheld::from(Msat(msat)))),
            [
                Some(Withheld::None),
                Some(Withheld::UnderOneSat),
                Some(Withheld::UnderOneSat),
                one,
                one
            ]
        );
        assert_eq!(PositiveSats::new(Sats(0)), None);
    }

    #[test]
    fn a_payment_received_is_floored_and_not_reduced_again() {
        assert_eq!(
            Paid::new(Msat(19_800_999), Msat(200_000)),
            Paid {
                received: Sats(19_800),
                withheld: Withheld::from(Msat(200_000)),
            }
        );
    }

    #[test]
    fn sweep_requests_and_answers_redact_target_in_debug() {
        let secret = "secret-till-address@merchant.example";
        let target = crate::SweepTargetText::new(secret).unwrap();
        let req = Request::ResolveSweep {
            epoch: PinEpoch::default(),
            target: target.clone(),
            ticket: Ticket(1),
        };
        assert!(!format!("{req:?}").contains(secret));

        let resolved = Answer::SweepResolved {
            outcome: Ok(crate::SweepPreview {
                max_sendable: Sats(500_000),
                min_sendable: Sats(1_000),
                target: target.clone(),
            }),
            ticket: Ticket(1),
        };
        assert!(!format!("{resolved:?}").contains(secret));

        let state = Answer::SweepState {
            outcome: Ok(crate::SweepConfig::Active {
                status: crate::SweepUiStatus::Idle,
                target: target.clone(),
            }),
            ticket: Ticket(2),
        };
        assert!(!format!("{state:?}").contains(secret));

        let changed = Answer::SweepChanged {
            outcome: Ok(crate::SweepChanged {
                config: crate::SweepConfig::Paused { target },
                in_flight: false,
            }),
            ticket: Ticket(3),
        };
        assert!(!format!("{changed:?}").contains(secret));
    }
}
