//! Spec 01, Screens: pure projection of the node's activity page, and classification of why
//! there is none.

use tender_fw_ui::{
    ActivityCursor, ActivityItem, ActivityPage, ActivityStatus, CloseState, Closing, LnSendState,
    Msat, NoActivity, OnchainSendId, PaymentHash, SendFailReason, SignedMsat, Txid,
};

/// 1:1 mirror of Tender's `OnchainActivityStatus`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RawOnchainStatus {
    Confirmed,
    Conflicted,
    Unconfirmed,
}

/// 1:1 mirror of Tender's `OnchainSendActivityStatus`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RawOnchainSendStatus {
    Confirmed,
    Confirming,
    Conflicted,
    Failed,
    Negotiating,
}

/// 1:1 mirror of Tender's `SpliceInActivityStatus`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RawSpliceStatus {
    Confirmed,
    Conflicted,
    Failed,
    Unconfirmed,
}

/// 1:1 mirror of Tender's `LnSendActivityStatus`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RawLnSendStatus {
    Failed,
    Pending,
    Settled,
}

/// Tender's `ActivityKind`, keeping what the screens show. Txids are in internal byte order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RawKind {
    AnchorBump {
        confirmations: u32,
        fee: Option<Msat>,
        status: RawOnchainStatus,
        txid: Txid,
    },
    ChannelClose {
        claimed: SignedMsat,
        closing: Closing,
        fee: Option<Msat>,
        state: CloseState,
        unlock_height: Option<u32>,
    },
    LnReceive {
        amount: Msat,
        fee: Msat,
        payment_hash: PaymentHash,
    },
    LnSend {
        amount: Msat,
        failure: Option<SendFailReason>,
        fee: Option<Msat>,
        payment_hash: PaymentHash,
        status: RawLnSendStatus,
    },
    OnchainDeposit {
        amount: Msat,
        confirmations: u32,
        status: RawOnchainStatus,
        txid: Txid,
    },
    OnchainSend {
        amount: Option<Msat>,
        confirmations: u32,
        fee: Option<Msat>,
        id: OnchainSendId,
        status: RawOnchainSendStatus,
        txid: Option<Txid>,
    },
    SpliceIn {
        added: Msat,
        confirmations: u32,
        fee: Msat,
        status: RawSpliceStatus,
        txid: Option<Txid>,
    },
    Unattributed {
        delta: SignedMsat,
    },
}

/// 1:1 mirror of Tender's `ActivityPageEntry`, stripped of a problem's key and cause.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RawEntry {
    Entry { created_at_secs: u64, kind: RawKind },
    Problem,
}

/// A page as the node returned it, its cursor still unchecked bytes.
#[derive(Clone, Eq, PartialEq)]
pub struct RawPage {
    pub entries: Vec<RawEntry>,
    pub next: Option<Vec<u8>>,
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
pub fn classify_page(page: Result<RawPage, RawPageError>, fail_stopped: bool) -> PageOutcome {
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

fn projected(RawPage { entries, next }: RawPage) -> Result<ActivityPage, NoActivity> {
    let next = next
        .map(ActivityCursor::new)
        .transpose()
        .map_err(|_| NoActivity::Cursor)?;
    let items = entries.into_iter().map(item).collect();
    ActivityPage::new(items, next).map_err(NoActivity::TooMany)
}

#[expect(clippy::too_many_lines, reason = "one arm per kind")]
fn item(entry: RawEntry) -> ActivityItem {
    let RawEntry::Entry {
        created_at_secs: at,
        kind,
    } = entry
    else {
        return ActivityItem::Unreadable;
    };
    match kind {
        RawKind::AnchorBump {
            confirmations,
            fee,
            status,
            txid,
        } => ActivityItem::AnchorBump {
            at,
            confirmations,
            fee,
            status: status.into(),
            txid,
        },
        RawKind::ChannelClose {
            claimed,
            closing,
            fee,
            state,
            unlock_height,
        } => ActivityItem::ChannelClose {
            at,
            claimed,
            closing,
            fee,
            state,
            unlock_height,
        },
        RawKind::LnReceive {
            amount,
            fee,
            payment_hash,
        } => ActivityItem::LnReceive {
            at,
            amount,
            fee,
            payment_hash,
        },
        RawKind::LnSend {
            amount,
            failure,
            fee,
            payment_hash,
            status,
        } => ActivityItem::LnSend {
            at,
            amount,
            fee,
            payment_hash,
            state: match status {
                RawLnSendStatus::Failed => LnSendState::Failed { reason: failure },
                RawLnSendStatus::Pending => LnSendState::Pending,
                RawLnSendStatus::Settled => LnSendState::Settled,
            },
        },
        RawKind::OnchainDeposit {
            amount,
            confirmations,
            status,
            txid,
        } => ActivityItem::OnchainDeposit {
            at,
            amount,
            confirmations,
            status: status.into(),
            txid,
        },
        RawKind::OnchainSend {
            amount,
            confirmations,
            fee,
            id,
            status,
            txid,
        } => ActivityItem::OnchainSend {
            at,
            amount,
            confirmations,
            fee,
            id,
            status: status.into(),
            txid,
        },
        RawKind::SpliceIn {
            added,
            confirmations,
            fee,
            status,
            txid,
        } => ActivityItem::SpliceIn {
            at,
            added,
            confirmations,
            fee,
            status: status.into(),
            txid,
        },
        RawKind::Unattributed { delta } => ActivityItem::Unattributed { at, delta },
    }
}

// The three status mappings follow Tender's `ActivityKind::status`.
impl From<RawOnchainStatus> for ActivityStatus {
    fn from(status: RawOnchainStatus) -> Self {
        match status {
            RawOnchainStatus::Confirmed => Self::Settled,
            RawOnchainStatus::Conflicted => Self::Failed,
            RawOnchainStatus::Unconfirmed => Self::Pending,
        }
    }
}

impl From<RawOnchainSendStatus> for ActivityStatus {
    fn from(status: RawOnchainSendStatus) -> Self {
        match status {
            RawOnchainSendStatus::Confirmed => Self::Settled,
            RawOnchainSendStatus::Confirming | RawOnchainSendStatus::Negotiating => Self::Pending,
            RawOnchainSendStatus::Conflicted | RawOnchainSendStatus::Failed => Self::Failed,
        }
    }
}

impl From<RawSpliceStatus> for ActivityStatus {
    fn from(status: RawSpliceStatus) -> Self {
        match status {
            RawSpliceStatus::Confirmed => Self::Settled,
            RawSpliceStatus::Conflicted | RawSpliceStatus::Failed => Self::Failed,
            RawSpliceStatus::Unconfirmed => Self::Pending,
        }
    }
}

#[cfg(test)]
mod tests {
    use tender_fw_ui::{ACTIVITY_PAGE_CAP, CURSOR_MAX, PageTooLarge};

    use super::*;

    const _: fn(RawPageError) = |value| match value {
        RawPageError::CorruptMeta
        | RawPageError::InvalidCursor
        | RawPageError::Kv
        | RawPageError::List
        | RawPageError::Shutdown
        | RawPageError::Task => {}
    };

    const _: fn(RawKind) = |value| match value {
        RawKind::AnchorBump { .. }
        | RawKind::ChannelClose { .. }
        | RawKind::LnReceive { .. }
        | RawKind::LnSend { .. }
        | RawKind::OnchainDeposit { .. }
        | RawKind::OnchainSend { .. }
        | RawKind::SpliceIn { .. }
        | RawKind::Unattributed { .. } => {}
    };

    const AT: u64 = 7;
    const TXID: Txid = Txid([2; 32]);
    const HASH: PaymentHash = PaymentHash([3; 32]);

    fn page(entries: Vec<RawEntry>, next: Option<Vec<u8>>) -> RawPage {
        RawPage { entries, next }
    }

    fn shown(outcome: PageOutcome) -> Result<ActivityPage, NoActivity> {
        match outcome {
            PageOutcome::Halt => panic!("halted"),
            PageOutcome::Shown(shown) => shown,
        }
    }

    fn entry(kind: RawKind) -> RawEntry {
        RawEntry::Entry {
            created_at_secs: AT,
            kind,
        }
    }

    #[test]
    #[expect(clippy::too_many_lines, reason = "one pair per kind")]
    fn every_kind_and_a_problem_project_to_their_item() {
        let entries = vec![
            entry(RawKind::AnchorBump {
                confirmations: 1,
                fee: None,
                status: RawOnchainStatus::Conflicted,
                txid: TXID,
            }),
            entry(RawKind::ChannelClose {
                claimed: SignedMsat(-1),
                closing: Closing::Revoked,
                fee: Some(Msat(0)),
                state: CloseState::Closing,
                unlock_height: Some(9),
            }),
            entry(RawKind::LnReceive {
                amount: Msat(5),
                fee: Msat(1),
                payment_hash: HASH,
            }),
            entry(RawKind::LnSend {
                amount: Msat(5),
                failure: Some(SendFailReason::RouteNotFound),
                fee: None,
                payment_hash: HASH,
                status: RawLnSendStatus::Failed,
            }),
            entry(RawKind::OnchainDeposit {
                amount: Msat(5),
                confirmations: 0,
                status: RawOnchainStatus::Unconfirmed,
                txid: TXID,
            }),
            entry(RawKind::OnchainSend {
                amount: None,
                confirmations: 2,
                fee: Some(Msat(4)),
                id: OnchainSendId([0x22; 32]),
                status: RawOnchainSendStatus::Negotiating,
                txid: None,
            }),
            entry(RawKind::SpliceIn {
                added: Msat(5),
                confirmations: 3,
                fee: Msat(2),
                status: RawSpliceStatus::Confirmed,
                txid: Some(TXID),
            }),
            entry(RawKind::Unattributed {
                delta: SignedMsat(-8),
            }),
            RawEntry::Problem,
        ];
        let shown = shown(classify_page(Ok(page(entries, Some(vec![1]))), false)).unwrap();
        assert_eq!(shown.next(), ActivityCursor::new(vec![1]).ok().as_ref());
        assert_eq!(
            shown.items(),
            [
                ActivityItem::AnchorBump {
                    at: AT,
                    confirmations: 1,
                    fee: None,
                    status: ActivityStatus::Failed,
                    txid: TXID,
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
                    payment_hash: HASH,
                },
                ActivityItem::LnSend {
                    at: AT,
                    amount: Msat(5),
                    fee: None,
                    payment_hash: HASH,
                    state: LnSendState::Failed {
                        reason: Some(SendFailReason::RouteNotFound)
                    },
                },
                ActivityItem::OnchainDeposit {
                    at: AT,
                    amount: Msat(5),
                    confirmations: 0,
                    status: ActivityStatus::Pending,
                    txid: TXID,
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
                    txid: Some(TXID),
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
    fn each_on_chain_status_maps_as_tender_does() {
        use ActivityStatus::{Failed, Pending, Settled};
        assert_eq!(
            [
                RawOnchainStatus::Confirmed,
                RawOnchainStatus::Conflicted,
                RawOnchainStatus::Unconfirmed
            ]
            .map(ActivityStatus::from),
            [Settled, Failed, Pending]
        );
        assert_eq!(
            [
                RawOnchainSendStatus::Confirmed,
                RawOnchainSendStatus::Confirming,
                RawOnchainSendStatus::Conflicted,
                RawOnchainSendStatus::Failed,
                RawOnchainSendStatus::Negotiating
            ]
            .map(ActivityStatus::from),
            [Settled, Pending, Failed, Failed, Pending]
        );
        assert_eq!(
            [
                RawSpliceStatus::Confirmed,
                RawSpliceStatus::Conflicted,
                RawSpliceStatus::Failed,
                RawSpliceStatus::Unconfirmed
            ]
            .map(ActivityStatus::from),
            [Settled, Failed, Failed, Pending]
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
            classify_page(Ok(page(Vec::new(), None)), true),
            PageOutcome::Halt
        );
    }

    #[test]
    fn a_page_past_a_bound_is_refused() {
        let over = ACTIVITY_PAGE_CAP + 1;
        assert_eq!(
            shown(classify_page(
                Ok(page(vec![RawEntry::Problem; over], None)),
                false
            )),
            Err(NoActivity::TooMany(PageTooLarge { length: over }))
        );
        for cursor in [Vec::new(), vec![0; CURSOR_MAX + 1]] {
            assert_eq!(
                shown(classify_page(Ok(page(Vec::new(), Some(cursor))), false)),
                Err(NoActivity::Cursor)
            );
        }
    }
}
