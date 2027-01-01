//! Spec 01, Screens: pure projection of the node's activity page, and classification of why
//! there is none.

use bitcoin::hashes::Hash as _;
use tender_core::activity::{
    ActivityEntry, ActivityKind, ActivityStatus as CoreActivityStatus, CloseActivityStatus,
    ClosingType, LnSendActivityStatus,
};
use tender_fw_ui::{
    ActivityCursor, ActivityItem, ActivityPage, ActivityStatus, CloseState, Closing, LnSendState,
    Msat, NoActivity, OnchainSendId, PaymentHash, SignedMsat, Txid,
};

use crate::send::send_fail_reason;

/// A page as the node returned it: `None` marks an unreadable row, and `next` is unchecked bytes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RawPage<'a> {
    pub entries: Vec<Option<&'a ActivityEntry>>,
    pub next: Option<&'a [u8]>,
}

/// 1:1 mirror of Tender's `ActivityPageError` variants, stripped of cursors and causes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RawPageError {
    CorruptMeta,
    InvalidCursor,
    Kv,
    List,
    Shutdown,
    Task,
}

/// Disposition of a finished page read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PageOutcome {
    Halt,
    Shown(Result<ActivityPage, NoActivity>),
}

/// Maps a page read with fail-stop precedence over every result.
#[must_use]
pub fn classify_page(page: Result<RawPage<'_>, RawPageError>, fail_stopped: bool) -> PageOutcome {
    if fail_stopped {
        return PageOutcome::Halt;
    }
    PageOutcome::Shown(page.map_err(refused).and_then(projected))
}

const fn refused(error: RawPageError) -> NoActivity {
    match error {
        RawPageError::CorruptMeta => NoActivity::CorruptMeta,
        RawPageError::InvalidCursor => NoActivity::InvalidCursor,
        RawPageError::Kv => NoActivity::Kv,
        RawPageError::List => NoActivity::List,
        RawPageError::Shutdown => NoActivity::Shutdown,
        RawPageError::Task => NoActivity::Task,
    }
}

fn projected(RawPage { entries, next }: RawPage<'_>) -> Result<ActivityPage, NoActivity> {
    let next = next
        .map(|bytes| ActivityCursor::new(bytes.to_vec()))
        .transpose()
        .map_err(|_| NoActivity::Cursor)?;
    let items = entries.into_iter().map(item).collect();
    ActivityPage::new(items, next).map_err(NoActivity::TooMany)
}

const fn activity_status(status: CoreActivityStatus) -> ActivityStatus {
    match status {
        CoreActivityStatus::Failed => ActivityStatus::Failed,
        CoreActivityStatus::Pending => ActivityStatus::Pending,
        CoreActivityStatus::Settled => ActivityStatus::Settled,
    }
}

#[expect(clippy::too_many_lines, reason = "one arm per kind")]
fn item(entry: Option<&ActivityEntry>) -> ActivityItem {
    let Some(entry) = entry else {
        return ActivityItem::Unreadable;
    };
    let at = entry.created_at_secs;
    let msat = |amount: tender_core::amount::Msat| Msat(amount.0);
    let txid = |id: bitcoin::Txid| Txid(id.to_byte_array());
    let status = activity_status(entry.status());
    match entry.kind {
        ActivityKind::AnchorBump {
            confirmations,
            fee,
            txid: id,
            ..
        } => ActivityItem::AnchorBump {
            at,
            confirmations,
            fee: fee.map(msat),
            status,
            txid: txid(id),
        },
        ActivityKind::ChannelClose {
            claimed,
            closing_type,
            fee,
            status: close_status,
            unlock_height,
            ..
        } => ActivityItem::ChannelClose {
            at,
            claimed: SignedMsat(claimed.0),
            closing: match closing_type {
                ClosingType::Cooperative { .. } => Closing::Cooperative,
                ClosingType::LocalForce => Closing::LocalForce,
                ClosingType::Other => Closing::Other,
                ClosingType::RemoteForce => Closing::RemoteForce,
                ClosingType::Revoked => Closing::Revoked,
            },
            fee: fee.map(msat),
            state: match close_status {
                CloseActivityStatus::Closing => CloseState::Closing,
                CloseActivityStatus::Settled => CloseState::Settled,
            },
            unlock_height,
        },
        ActivityKind::LnReceive {
            amount,
            fee,
            payment_hash,
            ..
        } => ActivityItem::LnReceive {
            at,
            amount: msat(amount),
            fee: msat(fee),
            payment_hash: PaymentHash(payment_hash.0),
        },
        ActivityKind::LnSend {
            amount,
            failure,
            fee,
            payment_hash,
            status: send_status,
        } => ActivityItem::LnSend {
            at,
            amount: msat(amount),
            fee: fee.map(msat),
            payment_hash: PaymentHash(payment_hash.0),
            state: match send_status {
                LnSendActivityStatus::Failed => LnSendState::Failed {
                    reason: failure.and_then(send_fail_reason),
                },
                LnSendActivityStatus::Pending => LnSendState::Pending,
                LnSendActivityStatus::Settled => LnSendState::Settled,
            },
        },
        ActivityKind::OnchainDeposit {
            amount,
            confirmations,
            txid: id,
            ..
        } => ActivityItem::OnchainDeposit {
            at,
            amount: msat(amount),
            confirmations,
            status,
            txid: txid(id),
        },
        ActivityKind::OnchainSend {
            amount,
            confirmations,
            fee,
            id,
            txid: id_tx,
            ..
        } => ActivityItem::OnchainSend {
            at,
            amount: amount.map(msat),
            confirmations,
            fee: fee.map(msat),
            id: OnchainSendId(id.0),
            status,
            txid: id_tx.map(txid),
        },
        ActivityKind::SpliceIn {
            added,
            confirmations,
            fee,
            txid: id,
            ..
        } => ActivityItem::SpliceIn {
            at,
            added: msat(added),
            confirmations,
            fee: msat(fee),
            status,
            txid: id.map(txid),
        },
        ActivityKind::Unattributed { delta, .. } => ActivityItem::Unattributed {
            at,
            delta: SignedMsat(delta.0),
        },
    }
}

#[cfg(test)]
mod tests {
    use lightning::ln::channelmanager::PaymentId;
    use lightning::ln::types::ChannelId;
    use lightning::types::payment::PaymentHash as LdkPaymentHash;
    use tender_core::activity::{
        OnchainActivityStatus, OnchainSendActivityStatus, SendFailure, SpliceInActivityStatus,
        UnattributedId, UserSpliceId,
    };
    use tender_fw_ui::{ACTIVITY_PAGE_CAP, CURSOR_MAX, PageTooLarge, SendFailReason};

    use super::*;

    const _: fn(RawPageError) = |value| match value {
        RawPageError::CorruptMeta
        | RawPageError::InvalidCursor
        | RawPageError::Kv
        | RawPageError::List
        | RawPageError::Shutdown
        | RawPageError::Task => {}
    };

    const AT: u64 = 7;
    const TXID_BYTES: [u8; 32] = [2; 32];
    const HASH_BYTES: [u8; 32] = [3; 32];

    fn txid() -> bitcoin::Txid {
        bitcoin::Txid::from_byte_array(TXID_BYTES)
    }

    fn entry(kind: ActivityKind) -> ActivityEntry {
        ActivityEntry {
            created_at_secs: AT,
            finalized: false,
            kind,
        }
    }

    fn shown(outcome: PageOutcome) -> Result<ActivityPage, NoActivity> {
        match outcome {
            PageOutcome::Halt => panic!("halted"),
            PageOutcome::Shown(shown) => shown,
        }
    }

    #[test]
    #[expect(clippy::too_many_lines, reason = "one pair per kind")]
    fn every_kind_and_a_problem_project_to_their_item() {
        let core_msat = tender_core::amount::Msat;
        let core_signed = tender_core::activity::SignedMsat;
        let entries = [
            entry(ActivityKind::AnchorBump {
                channel_id: None,
                confirmations: 1,
                fee: None,
                is_canonical: false,
                status: OnchainActivityStatus::Conflicted,
                txid: txid(),
            }),
            entry(ActivityKind::ChannelClose {
                channel_id: ChannelId([1; 32]),
                claimed: core_signed(-1),
                closing_type: ClosingType::Revoked,
                fee: Some(core_msat(0)),
                funding_txo: None,
                status: CloseActivityStatus::Closing,
                unlock_height: Some(9),
            }),
            entry(ActivityKind::LnReceive {
                amount: core_msat(5),
                fee: core_msat(1),
                payment_hash: LdkPaymentHash(HASH_BYTES),
                payment_id: PaymentId([4; 32]),
            }),
            entry(ActivityKind::LnSend {
                amount: core_msat(5),
                failure: Some(SendFailure::RouteNotFound),
                fee: None,
                payment_hash: LdkPaymentHash(HASH_BYTES),
                status: LnSendActivityStatus::Failed,
            }),
            entry(ActivityKind::OnchainDeposit {
                amount: core_msat(5),
                confirmations: 0,
                in_balance: false,
                payment_id: PaymentId([5; 32]),
                status: OnchainActivityStatus::Unconfirmed,
                txid: txid(),
            }),
            entry(ActivityKind::OnchainSend {
                address: String::new(),
                amount: None,
                confirmations: 2,
                fee: Some(core_msat(4)),
                id: tender_core::activity::OnchainSendId([0x22; 32]),
                is_canonical: false,
                returned_to_wallet: core_msat(0),
                status: OnchainSendActivityStatus::Negotiating,
                txid: None,
            }),
            entry(ActivityKind::SpliceIn {
                added: core_msat(5),
                confirmations: 3,
                fee: core_msat(2),
                status: SpliceInActivityStatus::Confirmed,
                txid: Some(txid()),
                user_splice_id: UserSpliceId(9),
            }),
            entry(ActivityKind::Unattributed {
                delta: core_signed(-8),
                episode: UnattributedId(1),
            }),
        ];
        let mut refs: Vec<Option<&ActivityEntry>> = entries.iter().map(Some).collect();
        refs.push(None);
        let page = RawPage {
            entries: refs,
            next: Some(&[1]),
        };
        let shown = shown(classify_page(Ok(page), false)).unwrap();
        assert_eq!(shown.next(), ActivityCursor::new(vec![1]).ok().as_ref());
        assert_eq!(
            shown.items(),
            [
                ActivityItem::AnchorBump {
                    at: AT,
                    confirmations: 1,
                    fee: None,
                    status: ActivityStatus::Failed,
                    txid: Txid(TXID_BYTES),
                },
                ActivityItem::ChannelClose {
                    at: AT,
                    claimed: SignedMsat(-1),
                    closing: Closing::Revoked,
                    fee: Some(Msat(0)),
                    state: CloseState::Closing,
                    unlock_height: Some(9),
                },
                ActivityItem::LnReceive {
                    at: AT,
                    amount: Msat(5),
                    fee: Msat(1),
                    payment_hash: PaymentHash(HASH_BYTES),
                },
                ActivityItem::LnSend {
                    at: AT,
                    amount: Msat(5),
                    fee: None,
                    payment_hash: PaymentHash(HASH_BYTES),
                    state: LnSendState::Failed {
                        reason: Some(SendFailReason::RouteNotFound)
                    },
                },
                ActivityItem::OnchainDeposit {
                    at: AT,
                    amount: Msat(5),
                    confirmations: 0,
                    status: ActivityStatus::Pending,
                    txid: Txid(TXID_BYTES),
                },
                ActivityItem::OnchainSend {
                    at: AT,
                    amount: None,
                    confirmations: 2,
                    fee: Some(Msat(4)),
                    id: OnchainSendId([0x22; 32]),
                    status: ActivityStatus::Pending,
                    txid: None,
                },
                ActivityItem::SpliceIn {
                    at: AT,
                    added: Msat(5),
                    confirmations: 3,
                    fee: Msat(2),
                    status: ActivityStatus::Settled,
                    txid: Some(Txid(TXID_BYTES)),
                },
                ActivityItem::Unattributed {
                    at: AT,
                    delta: SignedMsat(-8),
                },
                ActivityItem::Unreadable,
            ]
        );
    }

    #[test]
    fn each_page_error_is_its_own_refusal_and_a_fail_stop_outranks_every_result() {
        let errors = [
            (RawPageError::CorruptMeta, NoActivity::CorruptMeta),
            (RawPageError::InvalidCursor, NoActivity::InvalidCursor),
            (RawPageError::Kv, NoActivity::Kv),
            (RawPageError::List, NoActivity::List),
            (RawPageError::Shutdown, NoActivity::Shutdown),
            (RawPageError::Task, NoActivity::Task),
        ];
        for (raw, refusal) in errors {
            assert_eq!(shown(classify_page(Err(raw), false)), Err(refusal));
            assert_eq!(classify_page(Err(raw), true), PageOutcome::Halt);
        }
        assert_eq!(
            classify_page(
                Ok(RawPage {
                    entries: Vec::new(),
                    next: None,
                }),
                true
            ),
            PageOutcome::Halt
        );
    }

    #[test]
    fn a_page_past_a_bound_is_refused() {
        let over = ACTIVITY_PAGE_CAP + 1;
        assert_eq!(
            shown(classify_page(
                Ok(RawPage {
                    entries: vec![None; over],
                    next: None,
                }),
                false
            )),
            Err(NoActivity::TooMany(PageTooLarge { length: over }))
        );
        for cursor in [Vec::new(), vec![0; CURSOR_MAX + 1]] {
            assert_eq!(
                shown(classify_page(
                    Ok(RawPage {
                        entries: Vec::new(),
                        next: Some(&cursor),
                    }),
                    false
                )),
                Err(NoActivity::Cursor)
            );
        }
    }
}
