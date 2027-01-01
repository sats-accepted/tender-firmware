//! Spec 01, Screens and Send flow: the simulated node behind the running screens.

use std::time::Duration;

use tender_core::lnurl::LnurlTarget;
use tender_core::network::Network as CoreNetwork;
use tender_core::scan::{Destination, ScanError, destination};
use tender_fw_ui::{
    ActivityCursor, ActivityItem, ActivityPage, ActivityStatus, Address, Answer, FeeEstimate,
    Invoice, InvoiceText, LnSendState, Msat, Network, NoActivity, NoAddress, NoInvoice, NoParse,
    NoSend, OnchainAmount, Paid, ParsedDestination, ParsedInvoice, ParsedOnchain, PaymentHash,
    Pending, Readings, Sats, ScanText, SendFee, SentPayment, Ticket, Time, Txid, Typed,
    UnsupportedMethod, sample_address,
};

/// BIP 173's P2WPKH witness program, as a regtest address.
const REGTEST_ADDRESS: &str = "bcrt1qw508d6qejxtdg4y5r3zarvary0c5xw7kygt080";
/// The most activity entries kept, the oldest dropping off.
const HISTORY_MAX: usize = 200;
/// Entries a page holds.
const PAGE: usize = 5;
const HELD: Msat = Msat(30_000_000);
/// The most a receive takes before the LSP must open a channel, and charge for it.
const INBOUND: Msat = Msat(50_000_000);
const LSP_FEE_PPM: u64 = 10_000;
const SEND_FEE: Msat = Msat(1_000);
fn simulated_onchain_fee(rate: tender_fw_ui::SatPerKvb) -> Sats {
    Sats((180_u64.saturating_mul(rate.get())).div_ceil(1_000).max(1))
}
/// Bitcoin Core's dust limit for a P2WPKH output.
const DUST: Sats = Sats(294);
const INVOICE_LIFE: Duration = Duration::from_secs(3_600);
/// Characters of a JIT invoice but its amount's (spec 01, External evidence).
const JIT: usize = 6 + 7 + 55 + 55 + 3 + 13 + 5 + 6 + 85 + 42 + 104 + 6;
const BECH32: &[u8] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";

/// What a parse left for a send to pay.
#[derive(Clone, Copy, Debug)]
enum Payable {
    Bolt11 { amount: Option<Msat> },
    OnChain,
}

#[derive(Clone, Copy, Debug)]
enum Flight {
    Bump {
        fee: Sats,
        id: tender_fw_ui::OnchainSendId,
        rate: tender_fw_ui::SatPerKvb,
    },
    OnChain {
        amount: Sats,
        fee: Sats,
        rate: tender_fw_ui::SatPerKvb,
    },
    Payment {
        amount: Msat,
    },
    Receipt {
        amount: Msat,
        withheld: Msat,
    },
}

#[derive(Clone, Copy, Debug)]
struct Settling {
    due: Duration,
    ticket: Ticket,
    hash: [u8; 32],
    flight: Flight,
}

#[derive(Debug)]
pub struct Wallet {
    network: Network,
    spendable: Msat,
    /// Newest first.
    history: Vec<ActivityItem>,
    bump_rates: Vec<(tender_fw_ui::OnchainSendId, tender_fw_ui::SatPerKvb)>,
    made: u64,
    parsed: Option<(Ticket, Payable)>,
    /// At most one, as the screens wait on one invoice.
    receiving: Option<Settling>,
    /// At most one, a second send being refused.
    sending: Option<Settling>,
}

/// The amount in an invoice's prefix, with the largest multiplier that divides it (BOLT 11,
/// Human-Readable Part).
fn prefix_amount(sats: u64) -> String {
    if sats % 100_000 == 0 {
        format!("{}m", sats / 100_000)
    } else if sats % 100 == 0 {
        format!("{}u", sats / 100)
    } else {
        format!("{}n", sats.saturating_mul(10))
    }
}

fn hash_of(n: u64) -> [u8; 32] {
    let mut hash = [0x5a; 32];
    hash.iter_mut()
        .zip(n.to_le_bytes())
        .for_each(|(byte, n)| *byte = n);
    hash
}

const fn core_network(network: Network) -> CoreNetwork {
    match network {
        Network::Mutinynet => CoreNetwork::Signet,
        Network::Regtest => CoreNetwork::Regtest,
    }
}

fn refusal(error: &ScanError) -> NoParse {
    use tender_core::scan::Method;

    match error {
        ScanError::Bolt12 { .. } => NoParse::UnsupportedBolt12,
        ScanError::Expired { .. } | ScanError::ExpiredByParser { .. } => NoParse::Expired,
        ScanError::Inconsistent { .. } => NoParse::Inconsistent,
        ScanError::Malformed { .. } => NoParse::Malformed,
        ScanError::OnChainOnly { .. } => NoParse::UnsupportedOnChain,
        ScanError::Parser { .. } => NoParse::Parser,
        ScanError::RequiredParameter { .. } => NoParse::RequiredParameter,
        ScanError::UnsupportedMethod { method, .. } => NoParse::UnsupportedMethod(match method {
            Method::Bark => UnsupportedMethod::Bark,
            Method::Bip353 | Method::HumanReadableName => UnsupportedMethod::HumanReadableName,
            Method::Cashu => UnsupportedMethod::Cashu,
            Method::Lnurl => UnsupportedMethod::Lnurl,
        }),
        ScanError::WrongNetwork { .. } => NoParse::WrongNetwork,
    }
}

/// Made-up entries, enough for three pages.
fn past(now: Time) -> Vec<ActivityItem> {
    (0_u64..12)
        .map(|n| {
            let at = now.0.as_secs().saturating_sub((n + 1) * 7_200);
            let hash = hash_of(n);
            match n % 4 {
                0 => ActivityItem::LnReceive {
                    at,
                    amount: Msat(5_000_000),
                    fee: Msat(0),
                    payment_hash: PaymentHash(hash),
                },
                1 => ActivityItem::LnSend {
                    at,
                    amount: Msat(1_200_000),
                    fee: Some(SEND_FEE),
                    payment_hash: PaymentHash(hash),
                    state: LnSendState::Settled,
                },
                2 => ActivityItem::OnchainDeposit {
                    at,
                    amount: Msat(20_000_000),
                    confirmations: 6,
                    status: ActivityStatus::Settled,
                    txid: Txid(hash),
                },
                _ => ActivityItem::OnchainSend {
                    at,
                    amount: Some(Msat(2_500_000)),
                    confirmations: 3,
                    fee: Some(Msat(200_000)),
                    id: tender_fw_ui::OnchainSendId(hash),
                    status: ActivityStatus::Settled,
                    txid: Some(Txid(hash)),
                },
            }
        })
        .collect()
}

impl Wallet {
    pub(crate) fn new(network: Network, now: Time) -> Self {
        Self {
            network,
            spendable: HELD,
            history: past(now),
            bump_rates: Vec::new(),
            made: 100,
            parsed: None,
            receiving: None,
            sending: None,
        }
    }

    pub(crate) fn readings(&self, now: Time) -> Readings {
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
            spendable: self.spendable.floored(),
            synced: Some(now),
            uncounted: false,
        }
    }

    pub(crate) fn address(&self) -> Result<Address, NoAddress> {
        match self.network {
            Network::Mutinynet => sample_address(),
            Network::Regtest => {
                Address::new(REGTEST_ADDRESS, Network::Regtest).map_err(NoAddress::Invalid)
            }
        }
    }

    pub(crate) fn activity(
        &self,
        cursor: Option<&ActivityCursor>,
    ) -> Result<ActivityPage, NoActivity> {
        let from = cursor.map_or(Ok(0), |cursor| {
            <[u8; 4]>::try_from(cursor.as_bytes())
                .map(u32::from_le_bytes)
                .map_err(|_| NoActivity::InvalidCursor)
        })?;
        let from = usize::try_from(from).map_err(|_| NoActivity::InvalidCursor)?;
        let items = self.history.iter().skip(from).take(PAGE).cloned().collect();
        let next = from.saturating_add(PAGE);
        let next = u32::try_from(next)
            .ok()
            .filter(|_| next < self.history.len())
            .and_then(|next| ActivityCursor::new(next.to_le_bytes().to_vec()).ok());
        ActivityPage::new(items, next).map_err(NoActivity::TooMany)
    }

    fn draw_hash(&mut self) -> [u8; 32] {
        self.made = self.made.wrapping_add(1);
        hash_of(self.made)
    }

    /// An invoice nobody can pay, which settles at `due` regardless.
    pub(crate) fn invoice(
        &mut self,
        ticket: Ticket,
        asked: Typed,
        due: Duration,
        now: Time,
    ) -> Result<Invoice, NoInvoice> {
        let amount = Msat::from(asked);
        let withheld = if amount.0 > INBOUND.0 {
            Msat(amount.0.saturating_mul(LSP_FEE_PPM) / 1_000_000)
        } else {
            Msat(0)
        };
        let head = format!(
            "{}{}1",
            self.network.invoice_prefix(),
            prefix_amount(Sats::from(asked).0)
        );
        let data = BECH32.iter().cycle().take(JIT - 6).map(|&c| char::from(c));
        let bolt11: String = head.chars().chain(data).collect();
        let qr = format!("bitcoin:?lightning={}", bolt11.to_ascii_uppercase());
        let hash = self.draw_hash();
        let invoice = Invoice::new(
            InvoiceText {
                bolt11: &bolt11,
                qr: &qr,
            },
            Some(amount),
            asked,
            withheld,
            Time(now.0.saturating_add(INVOICE_LIFE)),
            PaymentHash(hash),
            self.network,
        )?;
        self.receiving = Some(Settling {
            due,
            ticket,
            hash,
            flight: Flight::Receipt {
                amount: Msat(amount.0.saturating_sub(withheld.0)),
                withheld,
            },
        });
        Ok(invoice)
    }

    pub(crate) fn parse(
        &mut self,
        ticket: Ticket,
        raw: &ScanText,
        now: Time,
    ) -> Result<ParsedDestination, NoParse> {
        self.parsed = None;
        let found = destination(raw.as_str(), core_network(self.network), now.0)
            .map_err(|error| refusal(&error))?;
        let (payable, parsed) = match found {
            Destination::Bolt11(payable) => {
                let invoice = payable.invoice();
                let amount = invoice.amount_milli_satoshis().map(Msat);
                if amount == Some(Msat(0)) {
                    return Err(NoParse::ZeroAmount);
                }
                let signed = invoice.clone().into_signed_raw();
                let description = signed
                    .raw_invoice()
                    .description()
                    .map(|desc| desc.as_inner().0.as_str());
                let expires = Time(invoice.expires_at().unwrap_or(Duration::MAX));
                (
                    Payable::Bolt11 { amount },
                    ParsedDestination::Bolt11(ParsedInvoice::new(amount, description, expires)),
                )
            }
            Destination::Lnurl(target) => {
                let method = match target {
                    LnurlTarget::Address(_) => UnsupportedMethod::HumanReadableName,
                    LnurlTarget::Url(_) => UnsupportedMethod::Lnurl,
                };
                return Err(NoParse::UnsupportedMethod(method));
            }
            Destination::OnChain(payee) => {
                let asked = payee.asked().map(|sat| Sats(sat.0));
                if asked == Some(Sats(0)) {
                    return Err(NoParse::ZeroAmount);
                }
                let address = payee.address().to_string();
                (
                    Payable::OnChain,
                    ParsedDestination::OnChain(ParsedOnchain { address, asked }),
                )
            }
        };
        self.parsed = Some((ticket, payable));
        Ok(parsed)
    }

    fn payable(&self, parse_ticket: Ticket) -> Option<Payable> {
        self.parsed
            .filter(|(ticket, _)| *ticket == parse_ticket)
            .map(|(_, payable)| payable)
    }

    pub(crate) fn estimate(&self, parse_ticket: Ticket) -> FeeEstimate {
        match self.payable(parse_ticket) {
            Some(Payable::Bolt11 { .. }) => FeeEstimate::from(SEND_FEE),
            Some(Payable::OnChain) | None => FeeEstimate::Unavailable,
        }
    }

    pub(crate) fn preflight_onchain_tiers(
        &self,
        parse_ticket: Ticket,
        amount: OnchainAmount,
    ) -> Result<tender_fw_ui::TiersQuote, tender_fw_ui::NoPreflight> {
        if !matches!(self.payable(parse_ticket), Some(Payable::OnChain)) {
            return Err(tender_fw_ui::NoPreflight::Stale);
        }
        let spendable = self.spendable.0 / 1_000;
        let quote = |rate_kvb: u64, below_estimate: bool| {
            let rate =
                tender_fw_ui::SatPerKvb::new(rate_kvb).unwrap_or(tender_fw_ui::SatPerKvb::MIN);
            let fee = simulated_onchain_fee(rate).0;
            let outcome = match amount {
                OnchainAmount::All => {
                    let arriving = spendable.saturating_sub(fee);
                    if arriving < DUST.0 {
                        tender_fw_ui::TierOutcome::Refused(tender_fw_ui::NoPreflight::NothingToSend)
                    } else {
                        tender_fw_ui::TierOutcome::Available {
                            amount: Sats(arriving),
                            fee: Sats(fee),
                        }
                    }
                }
                OnchainAmount::Exact(sats) => {
                    let want = Sats::from(sats).0;
                    if want < DUST.0 {
                        tender_fw_ui::TierOutcome::Refused(tender_fw_ui::NoPreflight::BelowDust {
                            limit: DUST,
                        })
                    } else if want.saturating_add(fee) > spendable {
                        tender_fw_ui::TierOutcome::Refused(tender_fw_ui::NoPreflight::OverMaximum {
                            max: Sats(spendable.saturating_sub(fee)),
                        })
                    } else {
                        tender_fw_ui::TierOutcome::Available {
                            amount: Sats(want),
                            fee: Sats(fee),
                        }
                    }
                }
            };
            tender_fw_ui::TierQuote {
                below_estimate,
                outcome,
                over_limit: rate_kvb > 25_000,
                rate,
            }
        };
        Ok(tender_fw_ui::TiersQuote {
            all_tiers_equal: false,
            fast: quote(5_000, false),
            limit: tender_fw_ui::SatPerKvb::new(25_000).unwrap_or(tender_fw_ui::SatPerKvb::MIN),
            normal: quote(2_000, false),
            slow: quote(1_000, true),
        })
    }

    pub(crate) fn preflight_onchain_custom(
        &self,
        parse_ticket: Ticket,
        amount: OnchainAmount,
        rate: tender_fw_ui::SatPerKvb,
    ) -> Result<tender_fw_ui::CustomQuote, tender_fw_ui::NoPreflight> {
        if !matches!(self.payable(parse_ticket), Some(Payable::OnChain)) {
            return Err(tender_fw_ui::NoPreflight::Stale);
        }
        let spendable = self.spendable.0 / 1_000;
        let fee = simulated_onchain_fee(rate).0;
        let arriving = match amount {
            OnchainAmount::All => {
                let left = spendable.saturating_sub(fee);
                if left < DUST.0 {
                    return Err(tender_fw_ui::NoPreflight::NothingToSend);
                }
                left
            }
            OnchainAmount::Exact(sats) => {
                let want = Sats::from(sats).0;
                if want < DUST.0 {
                    return Err(tender_fw_ui::NoPreflight::BelowDust { limit: DUST });
                }
                if want.saturating_add(fee) > spendable {
                    return Err(tender_fw_ui::NoPreflight::OverMaximum {
                        max: Sats(spendable.saturating_sub(fee)),
                    });
                }
                want
            }
        };
        let normal = tender_fw_ui::SatPerKvb::new(2_000).unwrap_or(tender_fw_ui::SatPerKvb::MIN);
        Ok(tender_fw_ui::CustomQuote {
            amount: Sats(arriving),
            below_estimate: rate.get() < normal.get(),
            estimate: normal,
            fee: Sats(fee),
            over_limit: rate.get() > 25_000,
            rate,
        })
    }

    pub(crate) fn send(
        &mut self,
        parse_ticket: Ticket,
        ticket: Ticket,
        consent: tender_fw_ui::SendConsent,
        max_fee: Msat,
        due: Duration,
    ) -> Result<(), NoSend> {
        if self.sending.is_some() {
            return Err(NoSend::AlreadyPending);
        }
        let amount = match (self.payable(parse_ticket), consent) {
            (None | Some(Payable::OnChain), _)
            | (_, tender_fw_ui::SendConsent::PreparedLnurl { .. }) => return Err(NoSend::Stale),
            (
                Some(Payable::Bolt11 { amount: Some(_) }),
                tender_fw_ui::SendConsent::AmountlessBolt11(_),
            ) => {
                return Err(NoSend::AmountGiven);
            }
            (Some(Payable::Bolt11 { amount: None }), tender_fw_ui::SendConsent::FixedBolt11) => {
                return Err(NoSend::AmountMissing);
            }
            (
                Some(Payable::Bolt11 {
                    amount: Some(amount),
                }),
                tender_fw_ui::SendConsent::FixedBolt11,
            )
            | (
                Some(Payable::Bolt11 { amount: None }),
                tender_fw_ui::SendConsent::AmountlessBolt11(amount),
            ) => amount,
        };
        if max_fee.0 < SEND_FEE.0 {
            return Err(NoSend::NoRoute);
        }
        let limit = Msat(self.spendable.0.saturating_sub(SEND_FEE.0));
        if amount.0 > limit.0 {
            return Err(NoSend::AmountOverLimit { limit });
        }
        let hash = self.draw_hash();
        self.sending = Some(Settling {
            due,
            ticket,
            hash,
            flight: Flight::Payment { amount },
        });
        Ok(())
    }

    pub(crate) fn send_onchain(
        &mut self,
        parse_ticket: Ticket,
        ticket: Ticket,
        amount: OnchainAmount,
        rate: tender_fw_ui::SatPerKvb,
        due: Duration,
    ) -> Result<(), NoSend> {
        if self.sending.is_some() {
            return Err(NoSend::AlreadyPending);
        }
        if !matches!(self.payable(parse_ticket), Some(Payable::OnChain)) {
            return Err(NoSend::Stale);
        }
        let fee = simulated_onchain_fee(rate);
        let max = Sats(self.spendable.floored().0.saturating_sub(fee.0));
        let amount = match amount {
            OnchainAmount::All if max.0 == 0 => return Err(NoSend::NothingToSend),
            OnchainAmount::All => max,
            OnchainAmount::Exact(sats) => Sats::from(sats),
        };
        if amount.0 < DUST.0 {
            return Err(NoSend::BelowDust { limit: DUST });
        }
        if amount.0 > max.0 {
            return Err(NoSend::OverMaximum { max });
        }
        let hash = self.draw_hash();
        self.sending = Some(Settling {
            due,
            ticket,
            hash,
            flight: Flight::OnChain { amount, fee, rate },
        });
        Ok(())
    }

    pub(crate) fn read_bump(
        &self,
        id: tender_fw_ui::OnchainSendId,
    ) -> tender_fw_ui::BumpReadAnswer {
        let Some(item) = self.history.iter().find(|item| {
            matches!(
                item,
                ActivityItem::OnchainSend { id: item_id, .. } if *item_id == id
            )
        }) else {
            return tender_fw_ui::BumpReadAnswer::Refused(tender_fw_ui::NoBump::NotConfirming);
        };
        let ActivityItem::OnchainSend {
            amount,
            confirmations,
            fee,
            status,
            txid,
            ..
        } = *item
        else {
            return tender_fw_ui::BumpReadAnswer::Refused(tender_fw_ui::NoBump::NotConfirming);
        };
        let Some(txid) = txid else {
            return tender_fw_ui::BumpReadAnswer::Refused(tender_fw_ui::NoBump::NotConfirming);
        };
        match (status, confirmations) {
            (ActivityStatus::Pending, 0) => {
                let current_rate = self
                    .bump_rates
                    .iter()
                    .find_map(|&(known, rate)| (known == id).then_some(rate));
                tender_fw_ui::BumpReadAnswer::Ready(tender_fw_ui::BumpInfo {
                    amount: amount.map(Msat::ceiled),
                    current_fee: fee.map(Msat::ceiled),
                    current_rate,
                    id,
                    txid,
                })
            }
            (ActivityStatus::Settled, _) => {
                tender_fw_ui::BumpReadAnswer::Confirmed(tender_fw_ui::BumpedPayment {
                    amount: amount.map(Msat::ceiled),
                    fee: fee.map(Msat::ceiled),
                    txid,
                })
            }
            _ => tender_fw_ui::BumpReadAnswer::Refused(tender_fw_ui::NoBump::NotConfirming),
        }
    }

    pub(crate) fn bump_onchain(
        &mut self,
        id: tender_fw_ui::OnchainSendId,
        rate: tender_fw_ui::SatPerKvb,
        ticket: Ticket,
        due: Duration,
    ) -> Result<(), tender_fw_ui::NoBump> {
        if self.sending.is_some() {
            return Err(tender_fw_ui::NoBump::Busy);
        }
        let Some(ActivityItem::OnchainSend {
            confirmations: 0,
            fee: old_fee,
            status: ActivityStatus::Pending,
            txid: Some(_),
            ..
        }) = self.history.iter().find(|item| {
            matches!(
                item,
                ActivityItem::OnchainSend { id: item_id, .. } if *item_id == id
            )
        })
        else {
            return Err(tender_fw_ui::NoBump::NotConfirming);
        };
        if let Some(current_rate) = self
            .bump_rates
            .iter()
            .find_map(|&(known, r)| (known == id).then_some(r))
        {
            let min = tender_fw_ui::SatPerKvb::new(current_rate.get().saturating_add(1_000))
                .unwrap_or(tender_fw_ui::SatPerKvb::MIN);
            if rate < min {
                return Err(tender_fw_ui::NoBump::RateTooLow { min });
            }
        }
        let new_fee = simulated_onchain_fee(rate);
        let old_fee_sats = old_fee.map_or(Sats(0), Msat::ceiled);
        let delta = Sats(new_fee.0.saturating_sub(old_fee_sats.0));
        if delta.0 > self.spendable.floored().0 {
            return Err(tender_fw_ui::NoBump::InsufficientFunds);
        }
        let hash = self.draw_hash();
        self.sending = Some(Settling {
            due,
            ticket,
            hash,
            flight: Flight::Bump {
                fee: new_fee,
                id,
                rate,
            },
        });
        Ok(())
    }

    fn record(&mut self, item: ActivityItem) {
        self.history.insert(0, item);
        self.history.truncate(HISTORY_MAX);
        self.bump_rates.retain(|(id, _)| {
            self.history.iter().any(|entry| {
                matches!(
                    entry,
                    ActivityItem::OnchainSend { id: item_id, .. } if item_id == id
                )
            })
        });
    }

    fn debit(&mut self, amount: Msat) {
        self.spendable = Msat(self.spendable.0.saturating_sub(amount.0));
    }

    fn settled(&mut self, settling: Settling, now: Time) -> Answer {
        let Settling {
            ticket,
            hash,
            flight,
            ..
        } = settling;
        let at = now.0.as_secs();
        match flight {
            Flight::Bump { fee, id, rate } => {
                let mut amount_sats = None;
                let mut old_fee_sats = Sats(0);
                for item in &mut self.history {
                    if let ActivityItem::OnchainSend {
                        amount,
                        fee: item_fee,
                        id: item_id,
                        txid,
                        ..
                    } = item
                        && *item_id == id
                    {
                        amount_sats = amount.map(Msat::ceiled);
                        old_fee_sats = item_fee.map_or(Sats(0), Msat::ceiled);
                        *item_fee = Some(Msat(fee.0.saturating_mul(1_000)));
                        *txid = Some(Txid(hash));
                    }
                }
                let delta = fee.0.saturating_sub(old_fee_sats.0);
                self.debit(Msat(delta.saturating_mul(1_000)));
                if let Some((_, stored)) = self.bump_rates.iter_mut().find(|(k, _)| *k == id) {
                    *stored = rate;
                } else {
                    self.bump_rates.push((id, rate));
                }
                Answer::Bumped {
                    outcome: tender_fw_ui::BumpAnswer::Bumped(tender_fw_ui::BumpedPayment {
                        amount: amount_sats,
                        fee: Some(fee),
                        txid: Txid(hash),
                    }),
                    ticket,
                }
            }
            Flight::OnChain { amount, fee, rate } => {
                let amount_msat = Msat(amount.0.saturating_mul(1_000));
                let fee = Msat(fee.0.saturating_mul(1_000));
                self.debit(Msat(amount_msat.0.saturating_add(fee.0)));
                let id = tender_fw_ui::OnchainSendId(hash);
                self.bump_rates.push((id, rate));
                self.record(ActivityItem::OnchainSend {
                    at,
                    amount: Some(amount_msat),
                    confirmations: 0,
                    fee: Some(fee),
                    id,
                    status: ActivityStatus::Pending,
                    txid: Some(Txid(hash)),
                });
                Answer::Sent {
                    outcome: Ok(SentPayment::OnChain {
                        amount: Some(amount),
                        fee: SendFee::from(Some(fee)),
                        txid: Txid(hash),
                    }),
                    ticket,
                }
            }
            Flight::Payment { amount } => {
                self.debit(Msat(amount.0.saturating_add(SEND_FEE.0)));
                self.record(ActivityItem::LnSend {
                    at,
                    amount,
                    fee: Some(SEND_FEE),
                    payment_hash: PaymentHash(hash),
                    state: LnSendState::Settled,
                });
                Answer::Sent {
                    outcome: Ok(SentPayment::Bolt11 {
                        amount,
                        fee: SendFee::from(Some(SEND_FEE)),
                    }),
                    ticket,
                }
            }
            Flight::Receipt { amount, withheld } => {
                self.spendable = Msat(self.spendable.0.saturating_add(amount.0));
                self.record(ActivityItem::LnReceive {
                    at,
                    amount,
                    fee: withheld,
                    payment_hash: PaymentHash(hash),
                });
                Answer::Invoiced {
                    ticket,
                    payment_hash: PaymentHash(hash),
                    end: Ok(Paid::new(amount, withheld)),
                }
            }
        }
    }

    /// Drops in-flight parses, invoices, and sends across a simulated reboot while keeping settled
    /// balance and activity.
    pub(crate) fn clear_in_flight(&mut self) {
        self.parsed = None;
        self.receiving = None;
        self.sending = None;
    }

    /// The answers of the receive and the send due by `at`.
    pub(crate) fn settle(&mut self, at: Duration, now: Time) -> Vec<Answer> {
        [
            self.receiving.take_if(|settling| settling.due <= at),
            self.sending.take_if(|settling| settling.due <= at),
        ]
        .into_iter()
        .flatten()
        .map(|settling| self.settled(settling, now))
        .collect()
    }
}

#[cfg(test)]
mod tests {
    use tender_fw_ui::{Sats, Typed};

    use super::*;

    #[test]
    fn clear_in_flight_drops_pending_work_and_keeps_settled_balance() {
        let now = Time(Duration::from_hours(500_000));
        let mut wallet = Wallet::new(Network::Regtest, now);
        let amount = Typed::try_from(Sats(1_000)).unwrap();
        let _ = wallet
            .invoice(Ticket(1), amount, Duration::from_secs(120), now)
            .unwrap();
        let addr = wallet.address().unwrap().to_string();
        let _ = wallet.parse(Ticket(2), &ScanText::new(addr).unwrap(), now);
        wallet
            .send_onchain(
                Ticket(2),
                Ticket(3),
                OnchainAmount::Exact(amount.into()),
                tender_fw_ui::SatPerKvb::new(2_000).unwrap(),
                Duration::from_secs(120),
            )
            .unwrap();
        assert!(wallet.receiving.is_some());
        assert!(wallet.parsed.is_some());
        assert!(wallet.sending.is_some());

        wallet.clear_in_flight();

        assert!(wallet.parsed.is_none());
        assert!(wallet.receiving.is_none());
        assert!(wallet.sending.is_none());
        assert_eq!(wallet.settle(Duration::from_secs(200), now), []);
        assert_eq!(wallet.readings(now).spendable, Sats(30_000));
    }

    #[test]
    fn simulated_preflight_fee_matches_debited_send_fee() {
        let now = Time(Duration::from_hours(500_000));
        let mut wallet = Wallet::new(Network::Regtest, now);
        let addr = wallet.address().unwrap().to_string();
        let _ = wallet.parse(Ticket(1), &ScanText::new(addr).unwrap(), now);
        let tiers = wallet
            .preflight_onchain_tiers(Ticket(1), OnchainAmount::All)
            .unwrap();
        let tender_fw_ui::TierOutcome::Available {
            amount: quoted_amount,
            fee: quoted_fee,
        } = tiers.normal.outcome
        else {
            panic!("expected available normal tier");
        };
        let before = wallet.spendable;
        wallet
            .send_onchain(
                Ticket(1),
                Ticket(2),
                OnchainAmount::All,
                tiers.normal.rate,
                Duration::from_secs(1),
            )
            .unwrap();
        let answers = wallet.settle(Duration::from_secs(2), now);
        let Some(Answer::Sent {
            outcome:
                Ok(SentPayment::OnChain {
                    amount: Some(sent_amount),
                    fee,
                    ..
                }),
            ..
        }) = answers.into_iter().next()
        else {
            panic!("expected settled on-chain send");
        };
        assert_eq!(sent_amount, quoted_amount);
        assert_eq!(
            fee,
            SendFee::from(Some(Msat(quoted_fee.0.saturating_mul(1_000))))
        );
        assert_eq!(
            before.0 - wallet.spendable.0,
            (quoted_amount.0 + quoted_fee.0) * 1_000
        );
    }

    #[test]
    fn simulated_bump_enforces_minimum_rate_and_updates_txid_and_fee() {
        let now = Time(Duration::from_hours(500_000));
        let mut wallet = Wallet::new(Network::Regtest, now);
        let addr = wallet.address().unwrap().to_string();
        let _ = wallet.parse(Ticket(1), &ScanText::new(addr).unwrap(), now);
        let low_rate = tender_fw_ui::SatPerKvb::new(1_000).unwrap();
        wallet
            .send_onchain(
                Ticket(1),
                Ticket(2),
                OnchainAmount::Exact(Typed::try_from(Sats(10_000)).unwrap().into()),
                low_rate,
                Duration::from_secs(1),
            )
            .unwrap();
        let answers = wallet.settle(Duration::from_secs(2), now);
        let Some(Answer::Sent {
            outcome: Ok(SentPayment::OnChain { txid: txid1, .. }),
            ..
        }) = answers.into_iter().next()
        else {
            panic!("expected onchain send");
        };
        let id = tender_fw_ui::OnchainSendId(txid1.0);
        let tender_fw_ui::BumpReadAnswer::Ready(info) = wallet.read_bump(id) else {
            panic!("expected Ready bump info");
        };
        assert_eq!(info.current_rate, Some(low_rate));
        assert_eq!(info.txid, txid1);

        let too_low = tender_fw_ui::SatPerKvb::new(1_500).unwrap();
        let expected_min = tender_fw_ui::SatPerKvb::new(2_000).unwrap();
        assert_eq!(
            wallet.bump_onchain(id, too_low, Ticket(3), Duration::from_secs(3)),
            Err(tender_fw_ui::NoBump::RateTooLow { min: expected_min })
        );

        let high_rate = tender_fw_ui::SatPerKvb::new(3_000).unwrap();
        wallet
            .bump_onchain(id, high_rate, Ticket(4), Duration::from_secs(3))
            .unwrap();
        assert_eq!(
            wallet.bump_onchain(id, high_rate, Ticket(5), Duration::from_secs(3)),
            Err(tender_fw_ui::NoBump::Busy)
        );
        let bumped = wallet.settle(Duration::from_secs(4), now);
        let Some(Answer::Bumped {
            outcome: tender_fw_ui::BumpAnswer::Bumped(payment),
            ticket: Ticket(4),
        }) = bumped.into_iter().next()
        else {
            panic!("expected Bumped answer");
        };
        assert_ne!(payment.txid, txid1);
        let tender_fw_ui::BumpReadAnswer::Ready(after) = wallet.read_bump(id) else {
            panic!("expected updated Ready bump info");
        };
        assert_eq!(after.current_rate, Some(high_rate));
        assert_eq!(after.txid, payment.txid);
    }
}
