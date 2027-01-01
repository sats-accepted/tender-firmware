//! Spec 01, UI-only image and frame dumps: a fake node for the UI-only image. A pure function of
//! the time since boot and the UI's requests, giving the reports and answers the node would, with
//! the node's measured delays and a simplified balance model, on a shorter sync interval (spec 01,
//! External evidence).

use core::num::NonZeroU128;
use core::time::Duration;

use tender_fw_seed::Entropy;
use tender_fw_seed::words::Count;

use crate::activity::ActivityPage;
use crate::amount::{Msat, Sats};
use crate::amount_entry::Typed;
use crate::boundary::{
    Answer, Filled, Halt, NoActivity, NoAddress, NoInvoice, Paid, Pending, Readings, Report,
    Request, Ticket,
};
use crate::invoice::{Invoice, InvoiceText, PaymentHash};
use crate::mode::{Currency, Preference};
use crate::model::{Network, Step, Time};
use crate::pay::{
    FeeEstimate, NoParse, NoSend, ParsedDestination, ParsedInvoice, ScanText, SendFee, SentPayment,
};
use crate::pin::{Pin, PinOutcome, PinStatus, Unlocked};
use crate::rate::{CurrencyQuote, RateTable};
use crate::sample;

/// How often the fake quotes its rates afresh.
const QUOTED_EVERY: Duration = Duration::from_secs(300);

/// Sample rates, in each currency's minor units per bitcoin, quoted at `quoted_at`.
pub(crate) fn sample_rates(quoted_at: Time) -> RateTable {
    [
        (Currency::Aud, 7_455_527),
        (Currency::Cad, 6_600_000),
        (Currency::Eur, 4_150_000),
        (Currency::Gbp, 3_600_000),
        (Currency::Jpy, 7_200_000),
        (Currency::Krw, 67_500_000),
        (Currency::Usd, 4_824_647),
    ]
    .into_iter()
    .filter_map(|(currency, rate)| NonZeroU128::new(rate).map(|rate| (currency, rate)))
    .fold(RateTable::default(), |table, (currency, rate)| {
        table.with(currency, CurrencyQuote { rate, quoted_at })
    })
}

/// Joining Wi-Fi, from the image's start.
const WIFI: Duration = Duration::from_millis(7_860);
/// Setting the clock, once joined.
const CLOCK: Duration = Duration::from_millis(2_690);
/// Building and starting the node, once the clock is set.
const NODE: Duration = Duration::from_millis(11_730);
/// From the node's start to its first wallet sync, peers connected.
const FIRST_SYNC: Duration = Duration::from_millis(6_460);
/// Between wallet syncs: ldk-node's floor (spec 01, External evidence).
const SYNC_INTERVAL: Duration = Duration::from_secs(10);
/// `new_address` with VSS up.
const NEW_ADDRESS: Duration = Duration::from_millis(270);
/// From the image's start to the boot's first scan done, as the board measured.
const SCANNED: Duration = Duration::from_millis(9_720);
/// A blocking scan before the station joins (spec 02, External evidence).
const SCAN: Duration = Duration::from_millis(2_520);
/// From a restart to the image's start, as the bootloader logs it on the board.
const RESTARTED: Duration = Duration::from_millis(2_660);
/// Drawing and storing a seed: not measured on the board.
const CREATED: Duration = Duration::from_millis(100);
/// A write to a down VSS fails after `VssStore`'s retries (spec 00, External evidence).
const VSS_DOWN: Duration = Duration::from_secs(165);
const PEERS: usize = 2;
/// What the wallet holds once synced.
const HELD: Sats = Sats(30_000);
/// The payment to the first address handed out, and when after the handing out it is seen and
/// confirmed. Confirming a sync interval later means some sync always shows
/// it unconfirmed.
const PAYMENT: Sats = Sats(10_000);
const PAID: Duration = Duration::from_secs(5);
const CONFIRMED: Duration = SYNC_INTERVAL;
const BUILD_FAILED: &str =
    "building the node with its state in VSS at http://192.0.2.1:8080: KVStoreSetupFailed";
/// ldk-node's error when writing the address's record fails.
const PERSIST_FAILED: &str = "Failed to persist data.";
/// Making and recording an invoice with VSS up: not measured on the board.
const INVOICED: Duration = Duration::from_secs(4);
/// Fake parse and send delays for UI-only testing.
const PARSED: Duration = Duration::from_millis(500);
const SENT: Duration = Duration::from_secs(2);
const ESTIMATED: Duration = Duration::from_millis(800);
const FAKE_SEND_FEE: Msat = Msat(1_000);
/// From an invoice's answer to its payment, long enough to see its code.
const INVOICE_PAID: Duration = Duration::from_secs(10);
/// The fake LSP's fee, in millionths of the amount: not any LSP's terms.
const FEE_PPM: u64 = 10_000;
/// Characters of a JIT invoice from ldk-node but its amount's: `lntbs` and the separator, the
/// timestamp, `p`, `s`, an empty `d`, `9`, `c`, `x`, one `r` hop, `m`, the signature and the
/// checksum (spec 01, External evidence).
const JIT: usize = 6 + 7 + 55 + 55 + 3 + 13 + 5 + 6 + 85 + 42 + 104 + 6;
/// A channel invoice's with one `r` hop, as over an unannounced channel to the LSP: no `m`, so a
/// shorter `9`, and an `n`.
const CHANNEL: usize = 6 + 7 + 55 + 55 + 3 + 56 + 7 + 5 + 6 + 85 + 104 + 6;
/// bech32's data characters, which the synthetic invoice cycles through.
const BECH32: &[u8] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";

/// How an invoice is paid: over a JIT channel the LSP opens, or over the channel there is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Route {
    Channel,
    Jit,
}

/// The amount in an invoice's prefix, as lightning-invoice writes it: with the largest multiplier
/// that divides it, milli at most.
fn prefix_amount(sats: u64) -> String {
    match sats {
        _ if sats % 100_000 == 0 => format!("{}m", sats / 100_000),
        _ if sats % 100 == 0 => format!("{}u", sats / 100),
        _ => format!("{}n", sats * 10),
    }
}

fn lsp_fee(amount: Typed, route: Route) -> Msat {
    match route {
        Route::Channel => Msat(0),
        Route::Jit => Msat(Msat::from(amount).0 * FEE_PPM / 1_000_000),
    }
}

pub(crate) fn paid(amount: Typed, route: Route) -> Paid {
    let withheld = lsp_fee(amount, route);
    let received = Msat(Msat::from(amount).0.saturating_sub(withheld.0));
    Paid::new(received, withheld)
}

/// A synthetic invoice for `amount`, of the length ldk-node's would have on `route`, made at
/// `now` with Tender's stated expiry: bech32's characters, but no invoice anyone can pay.
pub(crate) fn made(amount: Typed, route: Route, now: Time) -> Result<Invoice, NoInvoice> {
    let sats = Sats::from(amount).0;
    let length = match route {
        Route::Channel => CHANNEL,
        Route::Jit => JIT,
    };
    let head = format!("lntbs{}1", prefix_amount(sats));
    let data = BECH32
        .iter()
        .cycle()
        .take(length - 6)
        .map(|&c| char::from(c));
    let bolt11: String = head.chars().chain(data).collect();
    let qr = format!("bitcoin:?lightning={}", bolt11.to_ascii_uppercase());
    Invoice::new(
        InvoiceText {
            bolt11: &bolt11,
            qr: &qr,
        },
        Some(Msat::from(amount)),
        amount,
        lsp_fee(amount, route),
        Time(now.0 + Duration::from_secs(3_600)),
        PaymentHash([0x5a; 32]),
        Network::Mutinynet,
    )
}

/// How the fake node behaves, named when the UI-only image is built.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Scenario {
    /// Boots and runs, but VSS is down by the time it is asked for an address.
    AddressFails,
    /// Boots and runs; the first address handed out is paid.
    Boot,
    /// VSS is down, so building the node fails.
    Halted,
    /// A board with no seed: the boot waits on seed setup, and boots once one is imported or a
    /// created one's backup is acknowledged (spec 03).
    Seed,
    /// A board with no credentials: the boot scans and waits on setup (spec 02).
    Setup,
}

impl Scenario {
    pub const ALL: [Self; 5] = [
        Self::AddressFails,
        Self::Boot,
        Self::Halted,
        Self::Seed,
        Self::Setup,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::AddressFails => "address-fails",
            Self::Boot => "boot",
            Self::Halted => "halted",
            Self::Seed => "seed",
            Self::Setup => "setup",
        }
    }

    /// The scenario named `name`, if any; const, so a build can refuse a name that is none.
    #[must_use]
    #[expect(clippy::indexing_slicing, reason = "const: at is below ALL's length")]
    pub const fn named(name: &str) -> Option<Self> {
        let mut at = 0;
        while at < Self::ALL.len() {
            if same(Self::ALL[at].name(), name) {
                return Some(Self::ALL[at]);
            }
            at += 1;
        }
        None
    }
}

/// The entropy of BIP 39's published all-zero test vector of `count` words, never a real seed
/// (spec 03, Secrets).
const fn created(count: Count) -> Entropy {
    match count {
        Count::Twelve => Entropy::Twelve([0; 16]),
        Count::TwentyFour => Entropy::TwentyFour([0; 32]),
    }
}

/// Whether `a` and `b` are the same text, in a const context, which `==` on `str` is not.
#[must_use]
#[expect(clippy::indexing_slicing, reason = "const: at is below both lengths")]
pub const fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut at = 0;
    while at < a.len() {
        if a[at] != b[at] {
            return false;
        }
        at += 1;
    }
    true
}

/// An invoice the fake pays [`INVOICE_PAID`] after it answered with it at `shown`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Paying {
    paid: Paid,
    payment_hash: PaymentHash,
    shown: Duration,
    ticket: Ticket,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PendingSend {
    Amount(Msat),
    Refuse(NoSend),
}

/// What a PIN request asked, decided when it came.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PinAsk {
    Removed,
    Set,
    Unlocked,
    Verified(bool),
}

/// The fake node, as of its last request. Its times are since this run of the image started,
/// `origin` after the first.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Fake {
    /// The clock when this run of the image started, from which its sync times are told.
    boot: Time,
    /// When the first address went out, which the payment follows; a failure hands none out.
    handed: Option<Duration>,
    /// When the request that restarts the board came, and the scenario the board boots into.
    restart: Option<(Duration, Scenario)>,
    /// Whether this run's setup opens on the stored credentials, as a person asked for it.
    asked: bool,
    /// Since the first run's start, when this run started.
    origin: Duration,
    /// When a Create not yet answered came, and its word count.
    creating: Option<(Duration, Count)>,
    /// When the address request not yet answered came.
    pending: Option<Duration>,
    /// When the invoice request being made came, its ticket and its amount.
    invoicing: Option<(Duration, Ticket, Typed)>,
    /// The invoice last answered with, still unpaid.
    paying: Option<Paying>,
    /// The ticket of a request that came while one was being made, to answer as busy.
    busy: Option<Ticket>,
    /// The ticket of a parse request that came while one was in flight, to answer as busy.
    parse_busy: Option<Ticket>,
    /// The latest activity request not yet answered.
    listing: Option<(Duration, Ticket)>,
    /// The latest fee estimate request not yet answered.
    estimating: Option<(Duration, Ticket)>,
    /// Pending QR parse request in the fake node.
    parsing: Option<(Duration, Ticket, ScanText)>,
    /// Last parsed invoice amount for `Request::Send`.
    parsed_invoice: Option<(Ticket, Option<Msat>)>,
    /// The ticket of a send request that came while one was in flight, to answer as busy.
    send_busy: Option<Ticket>,
    /// Pending send request in the fake node.
    sending: Option<(Duration, Ticket, PendingSend)>,
    /// Total satoshis deducted by completed fake sends.
    spent: u64,
    scenario: Scenario,
    /// When the scan not yet answered was asked for.
    scanning: Option<Duration>,
    /// The owner PIN, which outlives a restart as the stored one does.
    pin: Option<Pin>,
    /// The latest PIN request not yet answered.
    pin_asked: Option<(Ticket, PinAsk)>,
    /// The setting not yet answered as saved.
    saving: Option<Preference>,
    /// Whether seed setup was left for the welcome screen.
    welcoming: bool,
}

impl Fake {
    #[must_use]
    pub const fn new(scenario: Scenario, boot: Time) -> Self {
        Self {
            asked: false,
            boot,
            busy: None,
            creating: None,
            estimating: None,
            handed: None,
            invoicing: None,
            listing: None,
            origin: Duration::ZERO,
            parse_busy: None,
            parsed_invoice: None,
            parsing: None,
            paying: None,
            pending: None,
            pin: None,
            pin_asked: None,
            restart: None,
            saving: None,
            scenario,
            scanning: None,
            send_busy: None,
            sending: None,
            spent: 0,
            welcoming: false,
        }
    }

    /// The rates at `elapsed` since the image first started, quoted afresh every
    /// [`QUOTED_EVERY`].
    #[must_use]
    pub fn rates(&self, elapsed: Duration) -> RateTable {
        let since = elapsed.saturating_sub(self.origin);
        let into = since.as_secs() % QUOTED_EVERY.as_secs();
        let quoted = Duration::from_secs(since.as_secs() - into);
        sample_rates(Time(self.boot.0 + quoted))
    }

    /// What the gate would publish: no lockout, which the fake does not keep.
    #[must_use]
    pub const fn pin_status(&self) -> PinStatus {
        match self.pin {
            None => PinStatus::Unset,
            Some(_) => PinStatus::Set {
                locked_for: Duration::ZERO,
            },
        }
    }

    /// The fake once the UI asks for `request` at `elapsed` since the image first started. A
    /// request while one of its kind is out is the same request, but an invoice's, which is busy.
    /// An address or an invoice goes unanswered
    /// before the node runs, a scan or a join unless setup or the node shows, a request for
    /// setup unless halted, and an update unless the node runs or halted.
    #[expect(clippy::too_many_lines, reason = "one arm per request")]
    #[must_use]
    pub fn asked(self, request: &Request, elapsed: Duration) -> Self {
        let elapsed = elapsed.saturating_sub(self.origin);
        let report = self.report(elapsed);
        let setup = matches!(
            report,
            Report::Running(_) | Report::Setup { .. } | Report::SetupLocked
        );
        let halted = matches!(report, Report::Halted { .. });
        let seed = matches!(report, Report::Seed { .. });
        match request {
            Request::Acknowledge(_)
            | Request::ConfirmSeedBackup(_)
            | Request::FinishOnboarding
            | Request::Import(_) => self.restarting(seed, elapsed, Scenario::Boot),
            Request::Activity { ticket, .. } => Self {
                listing: Some((elapsed, *ticket)),
                ..self
            },
            Request::Address => Self {
                pending: self
                    .pending
                    .or(matches!(report, Report::Running(_)).then_some(elapsed)),
                ..self
            },
            Request::BackToWelcome => Self {
                welcoming: seed,
                ..self
            },
            Request::ChooseMode(mode) => Self {
                saving: Some(Preference::Mode(*mode)),
                welcoming: false,
                ..self
            },
            Request::Create(count) => Self {
                creating: self.creating.or(seed.then_some((elapsed, *count))),
                ..self
            },
            Request::EstimateFee { ticket, .. } => Self {
                estimating: Some((elapsed, *ticket)),
                ..self
            },
            Request::Invoice { ticket, amount } if matches!(report, Report::Running(_)) => {
                match self.invoicing {
                    None => Self {
                        invoicing: Some((elapsed, *ticket, *amount)),
                        ..self
                    },
                    Some(_) => Self {
                        busy: Some(*ticket),
                        ..self
                    },
                }
            }
            // The fake runs no onboarding, so has no step to go back to or past, owes no backup,
            // and halts on no store.
            Request::BackToCurrency
            | Request::BumpOnchain { .. }
            | Request::CancelSweepResolve
            | Request::ConfirmRunningBackup { .. }
            | Request::CreateMerchantSeed
            | Request::ForceTakeover { .. }
            | Request::Invoice { .. }
            | Request::PreflightOnchainCustom { .. }
            | Request::PreflightOnchainTiers { .. }
            | Request::PrepareBolt11SendAll { .. }
            | Request::PrepareLnurl { .. }
            | Request::ReadBump { .. }
            | Request::ReadSeedForBackup { .. }
            | Request::ReadSweep { .. }
            | Request::RemoveSweep { .. }
            | Request::ResolveSweep { .. }
            | Request::SaveSweep { .. }
            | Request::SaveTimeZone { .. }
            | Request::SetSweepEnabled { .. }
            | Request::SkipPin
            | Request::StartFreshStore { .. }
            | Request::SweepNow { .. } => self,
            Request::Join { .. } => self.restarting(setup, elapsed, Scenario::Boot),
            Request::ParseInvoice { raw, ticket, .. } => match self.parsing {
                None => Self {
                    parsing: Some((elapsed, *ticket, raw.clone())),
                    ..self
                },
                Some(_) => Self {
                    parse_busy: Some(*ticket),
                    ..self
                },
            },
            Request::RemovePin { ticket, .. } => Self {
                pin: None,
                pin_asked: Some((*ticket, PinAsk::Removed)),
                ..self
            },
            Request::Scan { .. } => Self {
                scanning: self.scanning.or(setup.then_some(elapsed)),
                ..self
            },
            Request::Send {
                consent,
                parse_ticket,
                ticket,
                ..
            } => {
                let pending = match self.scenario {
                    Scenario::AddressFails => PendingSend::Refuse(NoSend::RecordFailed),
                    Scenario::Halted | Scenario::Setup => PendingSend::Refuse(NoSend::NotServing),
                    Scenario::Boot | Scenario::Seed => match (self.parsed_invoice, consent) {
                        (Some((pt, Some(fixed))), crate::pay::SendConsent::FixedBolt11)
                            if pt == *parse_ticket =>
                        {
                            PendingSend::Amount(fixed)
                        }
                        (Some((pt, Some(_))), crate::pay::SendConsent::AmountlessBolt11(_))
                            if pt == *parse_ticket =>
                        {
                            PendingSend::Refuse(NoSend::AmountGiven)
                        }
                        (Some((pt, None)), crate::pay::SendConsent::AmountlessBolt11(amount))
                            if pt == *parse_ticket =>
                        {
                            PendingSend::Amount(*amount)
                        }
                        (Some((pt, None)), crate::pay::SendConsent::FixedBolt11)
                            if pt == *parse_ticket =>
                        {
                            PendingSend::Refuse(NoSend::AmountMissing)
                        }
                        _ => PendingSend::Refuse(NoSend::Stale),
                    },
                };
                self.sends(elapsed, *ticket, pending)
            }
            // The fake parses no on-chain destination, so none is held to send to.
            Request::SendOnchain { ticket, .. } => {
                self.sends(elapsed, *ticket, PendingSend::Refuse(NoSend::Stale))
            }
            Request::SetBalanceDisplay { balance, .. } => Self {
                saving: Some(Preference::Balance(*balance)),
                ..self
            },
            Request::ChooseCurrency(currency) | Request::SetCurrency { currency, .. } => Self {
                saving: Some(Preference::Currency(*currency)),
                ..self
            },
            Request::SetMode { mode, .. } => Self {
                saving: Some(Preference::Mode(*mode)),
                ..self
            },
            Request::SetPin { pin, ticket, .. } => Self {
                pin: Some(pin.clone()),
                pin_asked: Some((*ticket, PinAsk::Set)),
                ..self
            },
            Request::SetQrOrientation { orientation, .. } => Self {
                saving: Some(Preference::QrOrientation(*orientation)),
                ..self
            },
            Request::Setup { .. } => self.restarting(halted, elapsed, Scenario::Setup),
            Request::UnlockSetup { ticket, .. } => Self {
                pin_asked: Some((*ticket, PinAsk::Unlocked)),
                ..self
            },
            Request::Update { .. } => {
                let taken = halted || matches!(report, Report::Running(_));
                self.restarting(taken, elapsed, Scenario::Boot)
            }
            Request::VerifyPin { pin, ticket, .. } => {
                let matched = self.pin.as_ref() == Some(pin);
                Self {
                    pin_asked: Some((*ticket, PinAsk::Verified(matched))),
                    ..self
                }
            }
        }
    }

    /// The fake with `pending` in flight, or `ticket` to answer as busy if a send already is.
    fn sends(self, elapsed: Duration, ticket: Ticket, pending: PendingSend) -> Self {
        match self.sending {
            None => Self {
                sending: Some((elapsed, ticket, pending)),
                ..self
            },
            Some(_) => Self {
                send_busy: Some(ticket),
                ..self
            },
        }
    }

    /// The fake set to restart into `scenario` if the request is `taken` and none is set already.
    fn restarting(self, taken: bool, elapsed: Duration, scenario: Scenario) -> Self {
        Self {
            restart: self.restart.or(taken.then_some((elapsed, scenario))),
            ..self
        }
    }

    /// The fake at `elapsed` since the image first started: its report then, and an answer due
    /// by then, if any, a scan's before an address's. A Join, a request for setup or an update
    /// restarts it [`RESTARTED`] later, into a boot that joins or one that opens setup.
    #[expect(clippy::too_many_lines, reason = "one step per answer that can be due")]
    #[must_use]
    pub fn at(self, elapsed: Duration) -> (Self, Report, Option<Answer>) {
        let since = elapsed.saturating_sub(self.origin);
        if let Some((restart, scenario)) = self
            .restart
            .map(|(asked, scenario)| (asked + RESTARTED, scenario))
            .filter(|&(restart, _)| since >= restart)
        {
            let restarted = Self {
                asked: self.scenario == Scenario::Halted,
                boot: Time(self.boot.0 + restart),
                origin: self.origin + restart,
                pin: self.pin,
                ..Self::new(scenario, self.boot)
            };
            return restarted.at(elapsed);
        }
        let elapsed = since;
        if let Some((_, count)) = self
            .creating
            .filter(|&(asked, _)| elapsed >= asked + CREATED)
        {
            let fake = Self {
                creating: None,
                ..self
            };
            let report = fake.report(elapsed);
            return (fake, report, Some(Answer::Create(Ok(created(count)))));
        }
        if let Some(saved) = self.saving {
            let fake = Self {
                saving: None,
                ..self
            };
            let report = fake.report(elapsed);
            return (fake, report, Some(Answer::Saved(Ok(saved))));
        }
        if let Some(answer) = self.pin_answer() {
            let fake = Self {
                pin_asked: None,
                ..self
            };
            let report = fake.report(elapsed);
            return (fake, report, Some(answer));
        }
        if let Some((fake, answer)) = self.take_busy() {
            let report = fake.report(elapsed);
            return (fake, report, Some(answer));
        }
        if let Some((asked, ticket, amount)) = self
            .invoicing
            .filter(|&(asked, _, _)| elapsed >= asked + self.invoicing_takes())
        {
            return self.finish_invoice(asked, ticket, amount, elapsed);
        }
        if let Some(paying) = self
            .paying
            .filter(|paying| elapsed >= paying.shown + INVOICE_PAID)
        {
            return self.pays(paying, elapsed);
        }
        if let Some((asked, ticket, raw)) = self
            .parsing
            .clone()
            .filter(|(asked, _, _)| elapsed >= *asked + self.parse_takes())
        {
            return self.finish_parse(asked, ticket, &raw, elapsed);
        }
        if let Some((_, ticket)) = self
            .estimating
            .filter(|&(asked, _)| elapsed >= asked + ESTIMATED)
        {
            return self.finish_estimate(ticket, elapsed);
        }
        if let Some((asked, ticket, pending)) = self
            .sending
            .filter(|&(asked, _, _)| elapsed >= asked + self.send_takes())
        {
            return self.finish_send(asked, ticket, pending, elapsed);
        }
        if let Some((_, ticket)) = self
            .listing
            .filter(|&(asked, _)| elapsed >= asked + self.answering())
        {
            return self.finish_listing(ticket, elapsed);
        }
        if self.scanning.is_some_and(|asked| elapsed >= asked + SCAN) {
            let fake = Self {
                scanning: None,
                ..self
            };
            let report = fake.report(elapsed);
            return (
                fake,
                report,
                Some(Answer::Scan(Ok(sample::access_points()))),
            );
        }
        let due = self
            .pending
            .filter(|&asked| elapsed >= asked + self.answering());
        let (fake, answer) = match due {
            None => (self, None),
            Some(asked) => {
                let address = self.address();
                let answered = asked + self.answering();
                let fake = Self {
                    handed: self.handed.or(address.is_ok().then_some(answered)),
                    pending: None,
                    ..self
                };
                (fake, Some(Answer::Address(address)))
            }
        };
        let report = fake.report(elapsed);
        (fake, report, answer)
    }

    /// The answer to the PIN request out, given at once.
    fn pin_answer(&self) -> Option<Answer> {
        let (ticket, asked) = self.pin_asked?;
        Some(match asked {
            PinAsk::Removed => Answer::PinRemoved {
                outcome: Ok(()),
                ticket,
            },
            PinAsk::Set => Answer::PinSet {
                outcome: Ok(()),
                ticket,
            },
            PinAsk::Unlocked => Answer::SetupUnlocked {
                outcome: Ok(Box::new(Unlocked {
                    filled: self.filled(),
                    scan: Ok(sample::access_points()),
                })),
                ticket,
            },
            PinAsk::Verified(matched) => Answer::PinVerified {
                outcome: if matched {
                    PinOutcome::Verified
                } else {
                    PinOutcome::Wrong {
                        retry_after: Duration::ZERO,
                    }
                },
                ticket,
            },
        })
    }

    /// What setup opens filled with: the stored credentials, if a person asked for it.
    fn filled(&self) -> Option<Filled> {
        self.asked.then(|| sample::stored(None)).flatten()
    }

    fn take_busy(&self) -> Option<(Self, Answer)> {
        if let Some(ticket) = self.busy {
            return Some((
                Self {
                    busy: None,
                    ..self.clone()
                },
                Answer::Invoice {
                    ticket,
                    invoice: Err(NoInvoice::Busy),
                },
            ));
        }
        if let Some(ticket) = self.parse_busy {
            return Some((
                Self {
                    parse_busy: None,
                    ..self.clone()
                },
                Answer::Parsed {
                    ticket,
                    parsed: Err(NoParse::Busy),
                },
            ));
        }
        if let Some(ticket) = self.send_busy {
            return Some((
                Self {
                    send_busy: None,
                    ..self.clone()
                },
                Answer::Sent {
                    ticket,
                    outcome: Err(NoSend::Busy),
                },
            ));
        }
        None
    }

    fn finish_invoice(
        self,
        asked: Duration,
        ticket: Ticket,
        amount: Typed,
        elapsed: Duration,
    ) -> (Self, Report, Option<Answer>) {
        let now = Time(self.boot.0 + asked + self.invoicing_takes());
        let invoice = match self.scenario {
            Scenario::AddressFails => Err(NoInvoice::Node {
                reason: PERSIST_FAILED.into(),
            }),
            Scenario::Boot | Scenario::Halted | Scenario::Seed | Scenario::Setup => {
                made(amount, Route::Jit, now)
            }
        };
        let fake = Self {
            invoicing: None,
            paying: invoice.as_ref().ok().map(|invoice| Paying {
                paid: paid(amount, Route::Jit),
                payment_hash: invoice.payment_hash(),
                shown: elapsed,
                ticket,
            }),
            ..self
        };
        let report = fake.report(elapsed);
        (fake, report, Some(Answer::Invoice { ticket, invoice }))
    }

    fn finish_parse(
        self,
        asked: Duration,
        ticket: Ticket,
        raw: &ScanText,
        elapsed: Duration,
    ) -> (Self, Report, Option<Answer>) {
        let now = Time(self.boot.0 + asked + self.parse_takes());
        let parsed = self.parse_answer(raw, now);
        let parsed_invoice = parsed
            .as_ref()
            .ok()
            .map(|invoice| (ticket, invoice.amount))
            .or(self.parsed_invoice);
        let fake = Self {
            parsed_invoice,
            parsing: None,
            ..self
        };
        let report = fake.report(elapsed);
        let parsed = parsed.map(ParsedDestination::Bolt11);
        (fake, report, Some(Answer::Parsed { parsed, ticket }))
    }

    fn finish_listing(self, ticket: Ticket, elapsed: Duration) -> (Self, Report, Option<Answer>) {
        let page = match self.scenario {
            Scenario::AddressFails => Err(NoActivity::Kv),
            Scenario::Boot | Scenario::Seed => {
                ActivityPage::new(sample::activity_items(), None).map_err(NoActivity::TooMany)
            }
            Scenario::Halted | Scenario::Setup => Err(NoActivity::NotServing),
        };
        let fake = Self {
            listing: None,
            ..self
        };
        let report = fake.report(elapsed);
        (fake, report, Some(Answer::Activity { page, ticket }))
    }

    fn finish_estimate(self, ticket: Ticket, elapsed: Duration) -> (Self, Report, Option<Answer>) {
        let estimate = match self.scenario {
            Scenario::AddressFails | Scenario::Halted | Scenario::Setup => FeeEstimate::Unavailable,
            Scenario::Boot | Scenario::Seed => FeeEstimate::from(FAKE_SEND_FEE),
        };
        let fake = Self {
            estimating: None,
            ..self
        };
        let report = fake.report(elapsed);
        (
            fake,
            report,
            Some(Answer::EstimatedFee { estimate, ticket }),
        )
    }

    fn finish_send(
        self,
        asked: Duration,
        ticket: Ticket,
        pending: PendingSend,
        elapsed: Duration,
    ) -> (Self, Report, Option<Answer>) {
        let (outcome, spent) = match pending {
            PendingSend::Refuse(err) => (Err(err), self.spent),
            PendingSend::Amount(amount) => match self.report(asked) {
                Report::Running(readings) => {
                    let spendable_msat = Msat(readings.spendable.0.saturating_mul(1_000));
                    let total = amount.0.saturating_add(FAKE_SEND_FEE.0);
                    if total > spendable_msat.0 {
                        (
                            Err(NoSend::AmountOverLimit {
                                limit: spendable_msat,
                            }),
                            self.spent,
                        )
                    } else {
                        let spent = self.spent.saturating_add(total.div_ceil(1_000));
                        (
                            Ok(SentPayment::Bolt11 {
                                amount,
                                fee: SendFee::from(Some(FAKE_SEND_FEE)),
                            }),
                            spent,
                        )
                    }
                }
                _ => (Err(NoSend::NotServing), self.spent),
            },
        };
        let fake = Self {
            sending: None,
            spent,
            ..self
        };
        let report = fake.report(elapsed);
        (fake, report, Some(Answer::Sent { outcome, ticket }))
    }

    fn pays(self, paying: Paying, elapsed: Duration) -> (Self, Report, Option<Answer>) {
        let fake = Self {
            paying: None,
            ..self
        };
        let report = fake.report(elapsed);
        let answer = Answer::Invoiced {
            ticket: paying.ticket,
            payment_hash: paying.payment_hash,
            end: Ok(paying.paid),
        };
        (fake, report, Some(answer))
    }

    /// How long an invoice request takes.
    const fn invoicing_takes(&self) -> Duration {
        match self.scenario {
            Scenario::AddressFails => VSS_DOWN,
            Scenario::Boot | Scenario::Halted | Scenario::Seed | Scenario::Setup => INVOICED,
        }
    }

    /// How long an address request takes.
    const fn answering(&self) -> Duration {
        match self.scenario {
            Scenario::AddressFails => VSS_DOWN,
            Scenario::Boot | Scenario::Halted | Scenario::Seed | Scenario::Setup => NEW_ADDRESS,
        }
    }

    const fn parse_takes(&self) -> Duration {
        match self.scenario {
            Scenario::AddressFails => VSS_DOWN,
            Scenario::Boot | Scenario::Halted | Scenario::Seed | Scenario::Setup => PARSED,
        }
    }

    const fn send_takes(&self) -> Duration {
        match self.scenario {
            Scenario::AddressFails => VSS_DOWN,
            Scenario::Boot | Scenario::Halted | Scenario::Seed | Scenario::Setup => SENT,
        }
    }

    fn parse_answer(&self, raw: &ScanText, now: Time) -> Result<ParsedInvoice, NoParse> {
        match self.scenario {
            Scenario::AddressFails => Err(NoParse::Unchecked),
            Scenario::Halted | Scenario::Setup => Err(NoParse::NotServing),
            Scenario::Boot | Scenario::Seed => {
                let text = raw.as_str().trim().to_ascii_lowercase();
                let expires = Time(now.0 + Duration::from_secs(3_600));
                if text == "amountless" {
                    Ok(ParsedInvoice::new(None, Some("Fake tip"), expires))
                } else if text.starts_with("lntbs") || text.starts_with("bitcoin:?lightning=lntbs")
                {
                    Ok(ParsedInvoice::new(
                        Some(Msat(500_000)),
                        Some("Fake coffee"),
                        expires,
                    ))
                } else {
                    Err(NoParse::Malformed)
                }
            }
        }
    }

    fn address(&self) -> Result<crate::address::Address, NoAddress> {
        match self.scenario {
            Scenario::AddressFails => Err(NoAddress::Node {
                reason: PERSIST_FAILED.into(),
            }),
            Scenario::Boot | Scenario::Halted | Scenario::Seed | Scenario::Setup => {
                sample::address()
            }
        }
    }

    fn report(&self, elapsed: Duration) -> Report {
        let node = WIFI + CLOCK;
        if self.welcoming {
            Report::Welcome
        } else if self.scenario == Scenario::Seed {
            Report::Seed { backup: None }
        } else if self.scenario == Scenario::Setup {
            if elapsed < SCANNED {
                Report::Starting(Step::Wifi)
            } else if self.pin.is_some() {
                Report::SetupLocked
            } else {
                Report::Setup {
                    back: false,
                    filled: self.filled(),
                    scan: Ok(sample::access_points()),
                }
            }
        } else if elapsed < WIFI {
            Report::Starting(Step::Wifi)
        } else if elapsed < node {
            Report::Starting(Step::Clock)
        } else if self.scenario == Scenario::Halted {
            if elapsed < node + VSS_DOWN {
                Report::Starting(Step::Node)
            } else {
                Report::Halted {
                    code: crate::DiagnosticCode::HaltOther,
                    error: BUILD_FAILED.to_owned(),
                    on: Halt::Other,
                }
            }
        } else {
            elapsed
                .checked_sub(node + NODE)
                .map_or(Report::Starting(Step::Node), |running| {
                    Report::Running(self.readings(node + NODE, running))
                })
        }
    }

    /// The readings `running` after the node started at `started`: nothing until the first
    /// sync, then the wallet as of the latest one.
    fn readings(&self, started: Duration, running: Duration) -> Readings {
        let Some(since) = running.checked_sub(FIRST_SYNC) else {
            return Readings {
                held: None,
                offline: false,
                peers: 0,
                pending: Pending {
                    closing: None,
                    incoming: None,
                    sending: None,
                },
                routing_paused: false,
                spendable: Sats(0),
                synced: None,
                uncounted: false,
            };
        };
        let syncs = since.as_nanos() / SYNC_INTERVAL.as_nanos();
        let synced =
            started + FIRST_SYNC + SYNC_INTERVAL * u32::try_from(syncs).unwrap_or(u32::MAX);
        let seen = |after: Duration| self.handed.is_some_and(|handed| synced >= handed + after);
        let confirmed = seen(PAID + CONFIRMED);
        Readings {
            held: None,
            offline: false,
            peers: PEERS,
            // Tender counts an unconfirmed payment as pending (spec 01, External evidence); the
            // fake skips the splice-in and counts it spendable once confirmed.
            pending: Pending {
                closing: None,
                incoming: (seen(PAID) && !confirmed).then_some(PAYMENT),
                sending: None,
            },
            routing_paused: false,
            spendable: Sats(
                if confirmed {
                    HELD.0.saturating_add(PAYMENT.0)
                } else {
                    HELD.0
                }
                .saturating_sub(self.spent),
            ),
            synced: Some(Time(self.boot.0 + synced)),
            uncounted: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::Frame;
    use crate::model::{Model, Network};
    use crate::pin::PinEpoch;
    use crate::sample::samples;
    use crate::{Button, draw};

    const BOOT: Time = Time(Duration::from_secs(1_000_000));
    const STARTED: Duration = Duration::from_millis(22_280);

    const fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    fn just_before(at: Duration) -> Duration {
        at.saturating_sub(ms(10))
    }

    fn report(scenario: Scenario, elapsed: Duration) -> Report {
        Fake::new(scenario, BOOT).at(elapsed).1
    }

    fn running(fake: &Fake, elapsed: Duration) -> Option<Readings> {
        match fake.clone().at(elapsed).1 {
            Report::Running(readings) => Some(readings),
            Report::Halted { .. }
            | Report::Onboarding(_)
            | Report::Seed { .. }
            | Report::SeedLocked
            | Report::Setup { .. }
            | Report::SetupLocked
            | Report::Starting(_)
            | Report::Welcome => None,
        }
    }

    #[test]
    fn every_scenario_goes_by_its_name() {
        assert!(
            Scenario::ALL
                .iter()
                .all(|&scenario| Scenario::named(scenario.name()) == Some(scenario))
        );
        assert_eq!(Scenario::named("samples"), None);
        assert!(!same("boot", "boots") && !same("halte", "halted") && same("", ""));
    }

    #[test]
    fn boot_takes_each_step_for_as_long_as_the_node_did() {
        let steps = [0, 7_900, 10_600, 22_300].map(|at| report(Scenario::Boot, ms(at)));
        assert_eq!(
            steps,
            [
                Report::Starting(Step::Wifi),
                Report::Starting(Step::Clock),
                Report::Starting(Step::Node),
                Report::Running(Readings {
                    held: None,
                    offline: false,
                    peers: 0,
                    pending: Pending {
                        closing: None,
                        incoming: None,
                        sending: None,
                    },
                    routing_paused: false,
                    spendable: Sats(0),
                    synced: None,
                    uncounted: false,
                }),
            ]
        );
        assert_eq!(STARTED, WIFI + CLOCK + NODE);
    }

    #[test]
    fn the_wallet_syncs_first_with_peers_and_then_every_10_s() {
        let fake = Fake::new(Scenario::Boot, BOOT);
        let first = STARTED + FIRST_SYNC;
        let synced = |elapsed| running(&fake, elapsed).and_then(|readings| readings.synced);
        assert_eq!(synced(first), Some(Time(BOOT.0 + first)));
        assert_eq!(
            synced(just_before(first + SYNC_INTERVAL)),
            Some(Time(BOOT.0 + first))
        );
        assert_eq!(
            synced(first + SYNC_INTERVAL),
            Some(Time(BOOT.0 + first + SYNC_INTERVAL))
        );
        assert_eq!(
            running(&fake, first).map(|readings| readings.peers),
            Some(PEERS)
        );
    }

    #[test]
    fn an_address_is_answered_270_ms_after_it_is_asked_for() {
        let asked = ms(40000);
        let fake = Fake::new(Scenario::Boot, BOOT).asked(&Request::Address, asked);
        let (fake, _, early) = fake.at(just_before(asked + NEW_ADDRESS));
        assert_eq!(early, None);
        let (fake, _, answer) = fake.at(asked + NEW_ADDRESS);
        assert_eq!(answer, Some(Answer::Address(sample::address())));
        assert_eq!(fake.at(ms(60000)).2, None);
    }

    fn invoice_request(ticket: u32) -> Request {
        Request::Invoice {
            ticket: Ticket(ticket),
            amount: Typed::try_from(Sats(20_000)).unwrap_or_else(|_| unreachable!()),
        }
    }

    #[test]
    fn the_fake_answers_an_invoice_in_the_boot_scenario() {
        let asked = ms(40_000);
        let fake = Fake::new(Scenario::Boot, BOOT).asked(&invoice_request(7), asked);
        let (fake, _, early) = fake.at(just_before(asked + INVOICED));
        assert_eq!(early, None);
        let (fake, _, answer) = fake.at(asked + INVOICED);
        let Some(Answer::Invoice {
            ticket: Ticket(7),
            invoice: Ok(invoice),
        }) = answer
        else {
            panic!("no invoice: {answer:?}");
        };
        assert_eq!(invoice.as_ref().len(), 391, "a JIT invoice for 200u");
        assert!(invoice.as_ref().starts_with("lntbs200u1"));
        assert_eq!(invoice.fee().map(Sats::from), Some(Sats(200)));
        assert_eq!(
            invoice.expires(),
            Time(BOOT.0 + asked + INVOICED + Duration::from_secs(3_600))
        );
        assert_eq!(fake.at(asked + INVOICED + ms(1)).2, None);
    }

    #[test]
    fn the_fake_pays_its_invoice_10_s_after_showing_it() {
        let asked = ms(40_000);
        let fake = Fake::new(Scenario::Boot, BOOT).asked(&invoice_request(7), asked);
        let shown = asked + INVOICED + ms(900);
        let (fake, _, answer) = fake.at(shown);
        let Some(Answer::Invoice {
            invoice: Ok(invoice),
            ..
        }) = answer
        else {
            panic!("no invoice: {answer:?}");
        };
        let due = shown + Duration::from_secs(10);
        let (fake, _, early) = fake.at(just_before(due));
        assert_eq!(early, None);
        let (fake, _, answer) = fake.at(due);
        assert_eq!(
            answer,
            Some(Answer::Invoiced {
                ticket: Ticket(7),
                payment_hash: invoice.payment_hash(),
                end: Ok(Paid::new(Msat(19_800_000), Msat(200_000))),
            })
        );
        assert_eq!(fake.at(due + Duration::from_hours(1)).2, None, "paid once");
    }

    #[test]
    fn a_second_invoice_request_while_one_is_made_is_busy() {
        let asked = ms(40_000);
        let fake = Fake::new(Scenario::Boot, BOOT)
            .asked(&invoice_request(0), asked)
            .asked(&invoice_request(1), asked + ms(100));
        let (fake, _, busy) = fake.at(asked + ms(200));
        assert_eq!(
            busy,
            Some(Answer::Invoice {
                ticket: Ticket(1),
                invoice: Err(NoInvoice::Busy)
            })
        );
        let (_, _, first) = fake.at(asked + INVOICED);
        assert!(matches!(
            first,
            Some(Answer::Invoice {
                ticket: Ticket(0),
                invoice: Ok(_)
            })
        ));
    }

    #[test]
    fn the_fee_is_a_hundredth_of_any_amount() -> Result<(), Box<dyn std::error::Error>> {
        [(50, 49), (1_500, 1_485), (999_999_999, 989_999_999)]
            .into_iter()
            .try_for_each(|(sats, left)| {
                let invoice = made(Typed::try_from(Sats(sats))?, Route::Jit, BOOT)?;
                assert_eq!(
                    invoice.fee().map(Sats::from),
                    Some(Sats(sats - left)),
                    "of {sats}"
                );
                Ok(())
            })
    }

    #[test]
    fn a_channel_invoice_has_no_fee_and_its_own_length() -> Result<(), Box<dyn std::error::Error>> {
        let invoice = made(Typed::try_from(Sats(20_000))?, Route::Channel, BOOT)?;
        assert_eq!(invoice.fee(), None);
        assert_eq!(invoice.as_ref().len(), 399, "one hint, for 200u");
        Ok(())
    }

    #[test]
    fn an_invoice_prefix_writes_the_amount_with_the_largest_multiplier() {
        assert_eq!(
            [1, 100, 20_000, 129_999, 100_000, 100_000_000, 999_999_999].map(prefix_amount),
            [
                "10n",
                "1u",
                "200u",
                "1299990n",
                "1m",
                "1000m",
                "9999999990n"
            ]
        );
    }

    #[test]
    fn the_payment_shows_as_pending_then_in_the_balance_once_confirmed() {
        let asked = STARTED + FIRST_SYNC;
        let (fake, _, _) = Fake::new(Scenario::Boot, BOOT)
            .asked(&Request::Address, asked)
            .at(asked + NEW_ADDRESS);
        let balances = |syncs: u32| {
            running(&fake, asked + SYNC_INTERVAL * syncs)
                .map(|readings| (readings.pending.incoming, readings.spendable))
        };
        assert_eq!(balances(0), Some((None, HELD)));
        assert_eq!(balances(1), Some((Some(PAYMENT), HELD)));
        assert_eq!(balances(2), Some((None, Sats(40_000))));
    }

    #[test]
    fn the_payment_shows_within_15_s_and_in_the_balance_within_25_s() {
        let first = STARTED + FIRST_SYNC;
        assert!((0..100).all(|offset| {
            let asked = first + SYNC_INTERVAL / 100 * offset;
            let shown = asked + NEW_ADDRESS;
            let (fake, _, _) = Fake::new(Scenario::Boot, BOOT)
                .asked(&Request::Address, asked)
                .at(shown);
            let paid = Some(Sats(HELD.0 + PAYMENT.0));
            let after = |seconds| running(&fake, shown + Duration::from_secs(seconds));
            after(15).is_some_and(|readings| {
                readings.pending.incoming == Some(PAYMENT) || Some(readings.spendable) == paid
            }) && after(25).map(|readings| readings.spendable) == paid
        }));
    }

    #[test]
    fn the_payment_confirms_by_15_s_only_when_a_sync_lands_then() {
        let first = STARTED + FIRST_SYNC;
        let at_15_s = |offset| {
            let shown = first + offset + NEW_ADDRESS;
            let (fake, _, _) = Fake::new(Scenario::Boot, BOOT)
                .asked(&Request::Address, first + offset)
                .at(shown);
            running(&fake, shown + Duration::from_secs(15))
                .map(|readings| (readings.pending.incoming, readings.spendable))
        };
        assert_eq!(at_15_s(ms(4_730)), Some((None, Sats(40_000))));
        assert_eq!(at_15_s(ms(4_731)), Some((Some(PAYMENT), HELD)));
    }

    #[test]
    fn some_sync_shows_the_payment_unconfirmed_wherever_the_address_goes_out() {
        let first = STARTED + FIRST_SYNC;
        assert!((0..100).all(|offset| {
            let asked = first + SYNC_INTERVAL / 100 * offset;
            let (fake, _, _) = Fake::new(Scenario::Boot, BOOT)
                .asked(&Request::Address, asked)
                .at(asked + NEW_ADDRESS);
            (1..4).any(|syncs| {
                running(&fake, first + SYNC_INTERVAL * syncs)
                    .is_some_and(|readings| readings.pending.incoming == Some(PAYMENT))
            })
        }));
    }

    #[test]
    fn a_request_before_the_node_runs_goes_unanswered() {
        let early = Fake::new(Scenario::Boot, BOOT).asked(&Request::Address, ms(10_000));
        assert_eq!(early.at(ms(100_000)).2, None);
        let halted = Fake::new(Scenario::Halted, BOOT).asked(&Request::Address, ms(40_000));
        assert_eq!(halted.at(ms(400_000)).2, None);
    }

    #[test]
    fn halted_fails_as_long_after_the_clock_as_vss_retries() {
        let building = WIFI + CLOCK;
        assert_eq!(
            report(Scenario::Halted, just_before(building + VSS_DOWN)),
            Report::Starting(Step::Node)
        );
        assert_eq!(
            report(Scenario::Halted, building + VSS_DOWN),
            Report::Halted {
                code: crate::DiagnosticCode::HaltOther,
                error: BUILD_FAILED.to_owned(),
                on: Halt::Other,
            }
        );
    }

    #[test]
    fn address_fails_answers_with_the_persistence_error_once_vss_retries_run_out() {
        let fake = Fake::new(Scenario::AddressFails, BOOT).asked(&Request::Address, ms(40000));
        assert_eq!(fake.clone().at(just_before(ms(40000) + VSS_DOWN)).2, None);
        let (fake, _, answer) = fake.at(ms(40000) + VSS_DOWN);
        assert_eq!(
            answer,
            Some(Answer::Address(Err(NoAddress::Node {
                reason: PERSIST_FAILED.into()
            })))
        );
        let paid = ms(40000) + VSS_DOWN + PAID + CONFIRMED + SYNC_INTERVAL;
        assert_eq!(
            running(&fake, paid).map(|readings| (readings.pending.incoming, readings.spendable)),
            Some((None, HELD))
        );
    }

    /// The frame of the model the fake's reports and answers give, a tap on Receive and then on
    /// Address at `asked`, drawn at `elapsed`.
    fn frame(scenario: Scenario, asked: Duration, elapsed: Duration) -> Frame {
        let now = |elapsed: Duration| Time(BOOT.0 + elapsed);
        let (fake, first, _) = Fake::new(scenario, BOOT).at(asked);
        let model = Model::new(Some(Network::Mutinynet), first, now(asked));
        let (model, _) = model.tapped(Button::Receive, now(asked));
        let (model, request) = model.tapped(Button::Address, now(asked));
        let fake = request.map_or(fake.clone(), |request| fake.asked(&request, asked));
        let (_, report, answer) = fake.at(elapsed);
        let model = model.reported(report, now(elapsed));
        let model = answer.map_or(model.clone(), |answer| {
            model.answered(answer, now(elapsed)).0
        });
        let mut frame = Frame::new();
        draw(&model, &mut frame);
        frame
    }

    fn sample_frame(name: &str) -> Option<Frame> {
        samples()
            .into_iter()
            .find(|sample| sample.name == name)
            .map(|sample| {
                let mut frame = Frame::new();
                draw(&sample.model, &mut frame);
                frame
            })
    }

    #[test]
    fn boot_draws_the_receive_screen_once_the_address_comes() {
        let asked = ms(40000);
        assert_eq!(
            Some(frame(Scenario::Boot, asked, asked + NEW_ADDRESS)),
            sample_frame("receive")
        );
        assert_eq!(
            Some(frame(Scenario::Boot, asked, asked)),
            sample_frame("receive-asking")
        );
    }

    #[test]
    fn setup_waits_on_setup_with_its_scan_once_the_boot_has_scanned() {
        assert_eq!(
            report(Scenario::Setup, just_before(SCANNED)),
            Report::Starting(Step::Wifi)
        );
        assert_eq!(
            report(Scenario::Setup, SCANNED),
            Report::Setup {
                back: false,
                filled: None,
                scan: Ok(sample::access_points())
            }
        );
    }

    #[test]
    fn a_scan_is_answered_as_long_after_as_the_board_took() {
        let asked = SCANNED + ms(1_000);
        let fake = Fake::new(Scenario::Setup, BOOT).asked(
            &Request::Scan {
                epoch: PinEpoch::default(),
            },
            asked,
        );
        assert_eq!(fake.clone().at(just_before(asked + SCAN)).2, None);
        let (fake, _, answer) = fake.at(asked + SCAN);
        assert_eq!(answer, Some(Answer::Scan(Ok(sample::access_points()))));
        assert_eq!(fake.at(asked + SCAN * 2).2, None);
    }

    #[test]
    fn a_scan_is_answered_only_while_setup_or_the_node_shows() {
        let early = Fake::new(Scenario::Setup, BOOT).asked(
            &Request::Scan {
                epoch: PinEpoch::default(),
            },
            ms(1_000),
        );
        assert_eq!(early.at(SCANNED + SCAN * 2).2, None);
        let running = Fake::new(Scenario::Boot, BOOT).asked(
            &Request::Scan {
                epoch: PinEpoch::default(),
            },
            ms(40_000),
        );
        assert!(matches!(running.at(ms(60_000)).2, Some(Answer::Scan(_))));
        let halted = WIFI + CLOCK + VSS_DOWN;
        let stopped = Fake::new(Scenario::Halted, BOOT).asked(
            &Request::Scan {
                epoch: PinEpoch::default(),
            },
            halted,
        );
        assert_eq!(stopped.at(halted + SCAN * 2).2, None);
    }

    #[test]
    fn a_request_for_setup_while_halted_restarts_into_setup() {
        let halted = WIFI + CLOCK + VSS_DOWN;
        let fake = Fake::new(Scenario::Halted, BOOT).asked(
            &Request::Setup {
                epoch: PinEpoch::default(),
            },
            halted,
        );
        let restart = halted + RESTARTED;
        assert!(matches!(
            fake.clone().at(just_before(restart)).1,
            Report::Halted { .. }
        ));
        assert!(matches!(
            fake.at(restart + SCANNED).1,
            Report::Setup {
                filled: Some(_),
                ..
            }
        ));
    }

    #[test]
    fn an_update_while_running_or_halted_restarts_into_the_boot() {
        let halted = WIFI + CLOCK + VSS_DOWN;
        let running = ms(40_000);
        for (scenario, asked) in [(Scenario::Halted, halted), (Scenario::Boot, running)] {
            let fake = Fake::new(scenario, BOOT).asked(
                &Request::Update {
                    epoch: PinEpoch::default(),
                },
                asked,
            );
            let restart = asked + RESTARTED;
            assert_eq!(
                fake.clone().at(just_before(restart)).1,
                Fake::new(scenario, BOOT).at(just_before(restart)).1
            );
            assert_eq!(
                fake.at(restart + STARTED).1,
                Fake::new(Scenario::Boot, BOOT).at(STARTED).1
            );
        }
        let setup = Fake::new(Scenario::Setup, BOOT).asked(
            &Request::Update {
                epoch: PinEpoch::default(),
            },
            SCANNED,
        );
        assert_eq!(setup, Fake::new(Scenario::Setup, BOOT));
    }

    #[test]
    fn a_join_restarts_into_the_boot_of_a_board_that_stored_it() {
        let joined = SCANNED + ms(30_000);
        let credentials = "Larkspur".parse().ok().zip("correct horse".parse().ok());
        let fake = credentials.map(|(ssid, password)| {
            let credentials = tender_fw_wifi::Credentials { ssid, password };
            Fake::new(Scenario::Setup, BOOT).asked(
                &Request::Join {
                    credentials,
                    epoch: PinEpoch::default(),
                },
                joined,
            )
        });
        let restart = joined + RESTARTED;
        let reports = fake.map(|fake| {
            [just_before(restart), restart, restart + STARTED].map(|at| fake.clone().at(at).1)
        });
        assert!(matches!(
            reports,
            Some([
                Report::Setup { .. },
                Report::Starting(Step::Wifi),
                Report::Running(_)
            ])
        ));
    }

    #[test]
    fn an_import_restarts_into_the_boot_of_a_board_that_stored_it() {
        let imported = ms(60_000);
        let fake = Fake::new(Scenario::Seed, BOOT).asked(
            &Request::Import(tender_fw_seed::Entropy::Twelve([0; 16])),
            imported,
        );
        let restart = imported + RESTARTED;
        let reports =
            [just_before(restart), restart, restart + STARTED].map(|at| fake.clone().at(at).1);
        assert!(matches!(
            reports,
            [
                Report::Seed { .. },
                Report::Starting(Step::Wifi),
                Report::Running(_)
            ]
        ));
    }

    #[test]
    fn a_create_answers_with_a_test_vector_and_its_acknowledgement_restarts_into_the_boot() {
        let created = ms(60_000);
        let fake = Fake::new(Scenario::Seed, BOOT).asked(&Request::Create(Count::Twelve), created);
        assert_eq!(fake.clone().at(just_before(created + CREATED)).2, None);
        let (fake, _, answer) = fake.at(created + CREATED);
        assert_eq!(answer, Some(Answer::Create(Ok(Entropy::Twelve([0; 16])))));
        let acknowledged = created + CREATED + ms(10_000);
        let fake = fake.asked(
            &Request::Acknowledge(Entropy::Twelve([0; 16])),
            acknowledged,
        );
        let restart = acknowledged + RESTARTED;
        assert!(matches!(
            [restart, restart + STARTED].map(|at| fake.clone().at(at).1),
            [Report::Starting(Step::Wifi), Report::Running(_)]
        ));
    }

    #[test]
    fn halted_draws_the_halted_screen() {
        let halted = WIFI + CLOCK + VSS_DOWN;
        assert_eq!(
            Some(frame(Scenario::Halted, halted, halted)),
            sample_frame("status-halted")
        );
    }

    #[test]
    fn parse_invoice_answers_fixed_amountless_and_malformed() {
        let asked = STARTED + FIRST_SYNC;
        let check = |text: &str| {
            let raw = ScanText::new(text).expect("valid scan text");
            let fake = Fake::new(Scenario::Boot, BOOT).asked(
                &Request::ParseInvoice {
                    epoch: PinEpoch::default(),
                    raw,
                    ticket: Ticket(1),
                },
                asked,
            );
            assert_eq!(fake.clone().at(just_before(asked + PARSED)).2, None);
            fake.at(asked + PARSED).2
        };

        let fixed = check("lntbs5u1test");
        assert!(matches!(
            fixed,
            Some(Answer::Parsed {
                parsed: Ok(ParsedDestination::Bolt11(ref inv)),
                ticket: Ticket(1),
            }) if inv.amount == Some(Msat(500_000))
        ));

        let amountless = check("amountless");
        assert!(matches!(
            amountless,
            Some(Answer::Parsed {
                parsed: Ok(ParsedDestination::Bolt11(ref inv)),
                ticket: Ticket(1),
            }) if inv.amount.is_none()
        ));

        let malformed = check("not-an-invoice");
        assert_eq!(
            malformed,
            Some(Answer::Parsed {
                parsed: Err(NoParse::Malformed),
                ticket: Ticket(1),
            })
        );
    }

    #[test]
    fn send_deducts_spendable_and_refuses_over_limit() {
        let synced = STARTED + FIRST_SYNC;
        let raw = ScanText::new("lntbs5u1test").expect("valid scan text");
        let fake = Fake::new(Scenario::Boot, BOOT).asked(
            &Request::ParseInvoice {
                epoch: PinEpoch::default(),
                raw,
                ticket: Ticket(1),
            },
            synced,
        );
        let (fake, _, _) = fake.at(synced + PARSED);
        let before = running(&fake, synced + PARSED).expect("running").spendable;
        let send_at = synced + PARSED;
        let fake = fake.asked(
            &Request::Send {
                consent: crate::pay::SendConsent::FixedBolt11,
                epoch: PinEpoch::default(),
                max_fee: Msat(55_000),
                parse_ticket: Ticket(1),
                ticket: Ticket(2),
            },
            send_at,
        );
        assert_eq!(fake.clone().at(just_before(send_at + SENT)).2, None);
        let (fake, _, answer) = fake.at(send_at + SENT);
        assert_eq!(
            answer,
            Some(Answer::Sent {
                outcome: Ok(SentPayment::Bolt11 {
                    amount: Msat(500_000),
                    fee: SendFee::from(Some(FAKE_SEND_FEE)),
                }),
                ticket: Ticket(2),
            })
        );
        let after = running(&fake, send_at + SENT).expect("running").spendable;
        assert_eq!(after.0, before.0 - 501);

        let amountless = ScanText::new("amountless").expect("valid scan text");
        let fake = fake.asked(
            &Request::ParseInvoice {
                epoch: PinEpoch::default(),
                raw: amountless,
                ticket: Ticket(3),
            },
            send_at + SENT,
        );
        let (fake, _, _) = fake.at(send_at + SENT + PARSED);

        let too_much = Msat(HELD.0 * 1_000);
        let over = fake.asked(
            &Request::Send {
                consent: crate::pay::SendConsent::AmountlessBolt11(too_much),
                epoch: PinEpoch::default(),
                max_fee: Msat(55_000),
                parse_ticket: Ticket(3),
                ticket: Ticket(4),
            },
            send_at + SENT + PARSED,
        );
        assert_eq!(
            over.at(send_at + SENT * 2 + PARSED).2,
            Some(Answer::Sent {
                outcome: Err(NoSend::AmountOverLimit {
                    limit: Msat(after.0 * 1_000),
                }),
                ticket: Ticket(4),
            })
        );
    }

    #[test]
    fn concurrent_parse_and_send_answer_busy_immediately() {
        let synced = STARTED + FIRST_SYNC;
        let first_raw = ScanText::new("lntbs5u1test").expect("valid scan text");
        let second_raw = ScanText::new("amountless").expect("valid scan text");
        let fake = Fake::new(Scenario::Boot, BOOT)
            .asked(
                &Request::ParseInvoice {
                    epoch: PinEpoch::default(),
                    raw: first_raw,
                    ticket: Ticket(1),
                },
                synced,
            )
            .asked(
                &Request::ParseInvoice {
                    epoch: PinEpoch::default(),
                    raw: second_raw,
                    ticket: Ticket(2),
                },
                synced + ms(10),
            );
        let (fake, _, busy) = fake.at(synced + ms(10));
        assert_eq!(
            busy,
            Some(Answer::Parsed {
                parsed: Err(NoParse::Busy),
                ticket: Ticket(2),
            })
        );
        let (fake, _, first) = fake.at(synced + PARSED);
        assert!(matches!(
            first,
            Some(Answer::Parsed {
                parsed: Ok(_),
                ticket: Ticket(1),
            })
        ));

        let send_at = synced + PARSED;
        let fake = fake
            .asked(
                &Request::Send {
                    consent: crate::pay::SendConsent::FixedBolt11,
                    epoch: PinEpoch::default(),
                    max_fee: Msat(55_000),
                    parse_ticket: Ticket(1),
                    ticket: Ticket(3),
                },
                send_at,
            )
            .asked(
                &Request::Send {
                    consent: crate::pay::SendConsent::FixedBolt11,
                    epoch: PinEpoch::default(),
                    max_fee: Msat(55_000),
                    parse_ticket: Ticket(1),
                    ticket: Ticket(4),
                },
                send_at + ms(10),
            );
        let (fake, _, busy) = fake.at(send_at + ms(10));
        assert_eq!(
            busy,
            Some(Answer::Sent {
                outcome: Err(NoSend::Busy),
                ticket: Ticket(4),
            })
        );
        assert!(matches!(
            fake.at(send_at + SENT).2,
            Some(Answer::Sent {
                outcome: Ok(_),
                ticket: Ticket(3),
            })
        ));
    }

    #[test]
    fn send_refuses_stale_ticket_and_mismatched_amounts() {
        let synced = STARTED + FIRST_SYNC;
        let stale = Fake::new(Scenario::Boot, BOOT).asked(
            &Request::Send {
                consent: crate::pay::SendConsent::AmountlessBolt11(Msat(100_000)),
                epoch: PinEpoch::default(),
                max_fee: Msat(51_000),
                parse_ticket: Ticket(99),
                ticket: Ticket(1),
            },
            synced,
        );
        assert_eq!(
            stale.at(synced + SENT).2,
            Some(Answer::Sent {
                outcome: Err(NoSend::Stale),
                ticket: Ticket(1),
            })
        );

        let fixed = ScanText::new("lntbs5u1test").expect("valid scan text");
        let fake = Fake::new(Scenario::Boot, BOOT).asked(
            &Request::ParseInvoice {
                epoch: PinEpoch::default(),
                raw: fixed,
                ticket: Ticket(2),
            },
            synced,
        );
        let (fake, _, _) = fake.at(synced + PARSED);
        let given = fake.clone().asked(
            &Request::Send {
                consent: crate::pay::SendConsent::AmountlessBolt11(Msat(100_000)),
                epoch: PinEpoch::default(),
                max_fee: Msat(51_000),
                parse_ticket: Ticket(2),
                ticket: Ticket(3),
            },
            synced + PARSED,
        );
        assert_eq!(
            given.at(synced + PARSED + SENT).2,
            Some(Answer::Sent {
                outcome: Err(NoSend::AmountGiven),
                ticket: Ticket(3),
            })
        );

        let amountless = ScanText::new("amountless").expect("valid scan text");
        let fake = fake.asked(
            &Request::ParseInvoice {
                epoch: PinEpoch::default(),
                raw: amountless,
                ticket: Ticket(4),
            },
            synced + PARSED,
        );
        let (fake, _, _) = fake.at(synced + PARSED * 2);
        let missing = fake.asked(
            &Request::Send {
                consent: crate::pay::SendConsent::FixedBolt11,
                epoch: PinEpoch::default(),
                max_fee: Msat(51_000),
                parse_ticket: Ticket(4),
                ticket: Ticket(5),
            },
            synced + PARSED * 2,
        );
        assert_eq!(
            missing.at(synced + PARSED * 2 + SENT).2,
            Some(Answer::Sent {
                outcome: Err(NoSend::AmountMissing),
                ticket: Ticket(5),
            })
        );
    }

    #[test]
    fn send_fails_after_vss_down_in_address_fails_and_not_serving_in_halted() {
        let synced = STARTED + FIRST_SYNC;
        let req = Request::Send {
            consent: crate::pay::SendConsent::AmountlessBolt11(Msat(100_000)),
            epoch: PinEpoch::default(),
            max_fee: Msat(51_000),
            parse_ticket: Ticket(1),
            ticket: Ticket(2),
        };
        let failing = Fake::new(Scenario::AddressFails, BOOT).asked(&req, synced);
        assert_eq!(failing.clone().at(just_before(synced + VSS_DOWN)).2, None);
        assert_eq!(
            failing.at(synced + VSS_DOWN).2,
            Some(Answer::Sent {
                outcome: Err(NoSend::RecordFailed),
                ticket: Ticket(2),
            })
        );

        let halted = WIFI + CLOCK + VSS_DOWN;
        let stopped = Fake::new(Scenario::Halted, BOOT).asked(&req, halted);
        assert_eq!(
            stopped.at(halted + SENT).2,
            Some(Answer::Sent {
                outcome: Err(NoSend::NotServing),
                ticket: Ticket(2),
            })
        );
    }
}
