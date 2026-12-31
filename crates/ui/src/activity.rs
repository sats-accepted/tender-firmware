//! Specs 01 and 05, Screens and Permissions: the activity list, detail and paging.

use core::fmt::{self, Write};

use embedded_graphics::Drawable;
use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::{Point, Primitive, Size};
use embedded_graphics::primitives::{Line, PrimitiveStyle, Rectangle};

use crate::amount::{Msat, Sats};
use crate::boundary::{NoActivity, Request, Ticket};
use crate::bump::{BumpOrigin, BumpTarget};
use crate::button::{Bar, Button, Shown};
use crate::causes::chain;
use crate::frame::{Frame, WIDTH};
use crate::invoice::PaymentHash;
use crate::layout::{
    Body, LINE, LINE_HEIGHT, MARGIN, SUBTITLE, TOGGLE, figure, text, text_at, title, toggle,
};
use crate::model::{ANSWER_WITHIN, Time, waiting};
use crate::onchain::OnchainSendId;
use crate::pay::{SendFailReason, SendFee, failed_reason_copy};
use crate::spinner::Spinner;
use crate::status::SPINNER;
use crate::style::{BAD, BODY_FONT, FAINT, MUTED, SMALL_FONT, TEXT, WAIT};
use crate::target::Target;
use crate::text::{columns, fitting, wrap};
use crate::time_zone::TzOffset;

/// The most entries a fetched page holds.
pub const ACTIVITY_PAGE_CAP: usize = 50;
/// The most earlier pages `Prev` remembers, so also how far `Next` fetches.
pub(crate) const MAX_CURSOR_PAGES: usize = 16;
/// The longest cursor the screen keeps, in bytes.
pub const CURSOR_MAX: usize = 256;
/// Entries on one screen.
pub(crate) const ROWS: usize = 5;
const ROWS_TOP: i32 = 92;
const ROW_HEIGHT: i32 = 60;

/// The area of the row `index` rows below the first.
fn row_area(index: usize) -> Rectangle {
    let index = i32::try_from(index).unwrap_or(i32::MAX);
    Rectangle::new(
        Point::new(MARGIN, ROWS_TOP + index * ROW_HEIGHT),
        Size::new(LINE, ROW_HEIGHT.unsigned_abs()),
    )
}

/// The store's page token, opaque here.
#[derive(Clone, Eq, PartialEq)]
pub struct ActivityCursor(Box<[u8]>);

/// Why bytes are not an [`ActivityCursor`].
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CursorRefused {
    #[error("an empty cursor")]
    Empty,
    #[error("a cursor of {length} bytes, more than {CURSOR_MAX}")]
    TooLong { length: usize },
}

impl ActivityCursor {
    pub fn new(bytes: Vec<u8>) -> Result<Self, CursorRefused> {
        match bytes.len() {
            0 => Err(CursorRefused::Empty),
            length if length > CURSOR_MAX => Err(CursorRefused::TooLong { length }),
            _ => Ok(Self(bytes.into_boxed_slice())),
        }
    }

    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for ActivityCursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ActivityCursor({} B)", self.0.len())
    }
}

/// A signed amount in millisatoshis.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SignedMsat(pub i128);

/// A transaction id in its internal byte order; it displays reversed, as explorers write it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Txid(pub [u8; 32]);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ActivityStatus {
    Failed,
    Pending,
    Settled,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CloseState {
    Closing,
    Settled,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Closing {
    Cooperative,
    LocalForce,
    Other,
    RemoteForce,
    Revoked,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LnSendState {
    Failed { reason: Option<SendFailReason> },
    Pending,
    Settled,
}

/// One entry of the activity feed. `at` is when it was created, in seconds since the Unix epoch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ActivityItem {
    AnchorBump {
        at: u64,
        confirmations: u32,
        fee: Option<Msat>,
        status: ActivityStatus,
        txid: Txid,
    },
    ChannelClose {
        at: u64,
        claimed: SignedMsat,
        closing: Closing,
        fee: Option<Msat>,
        state: CloseState,
        unlock_height: Option<u32>,
    },
    LnReceive {
        at: u64,
        amount: Msat,
        fee: Msat,
        payment_hash: PaymentHash,
    },
    LnSend {
        at: u64,
        amount: Msat,
        fee: Option<Msat>,
        payment_hash: PaymentHash,
        state: LnSendState,
    },
    OnchainDeposit {
        at: u64,
        amount: Msat,
        confirmations: u32,
        status: ActivityStatus,
        txid: Txid,
    },
    OnchainSend {
        at: u64,
        amount: Option<Msat>,
        confirmations: u32,
        fee: Option<Msat>,
        id: OnchainSendId,
        status: ActivityStatus,
        txid: Option<Txid>,
    },
    SpliceIn {
        at: u64,
        added: Msat,
        confirmations: u32,
        fee: Msat,
        status: ActivityStatus,
        txid: Option<Txid>,
    },
    Unattributed {
        at: u64,
        delta: SignedMsat,
    },
    /// A record the node could not read; it has no detail.
    Unreadable,
}

impl ActivityItem {
    #[must_use]
    pub(crate) const fn bumpable(&self) -> Option<BumpTarget> {
        match *self {
            Self::OnchainSend {
                amount,
                confirmations: 0,
                fee,
                id,
                status: ActivityStatus::Pending,
                txid: Some(txid),
                ..
            } => Some(BumpTarget {
                amount,
                fee,
                id,
                txid,
            }),
            _ => None,
        }
    }

    const fn created(&self) -> Option<u64> {
        match self {
            Self::AnchorBump { at, .. }
            | Self::ChannelClose { at, .. }
            | Self::LnReceive { at, .. }
            | Self::LnSend { at, .. }
            | Self::OnchainDeposit { at, .. }
            | Self::OnchainSend { at, .. }
            | Self::SpliceIn { at, .. }
            | Self::Unattributed { at, .. } => Some(*at),
            Self::Unreadable => None,
        }
    }

    const fn kind(&self) -> &'static str {
        match self {
            Self::AnchorBump { .. } => "Anchor bump",
            Self::ChannelClose { .. } => "Channel close",
            Self::LnReceive { .. } => "Lightning received",
            Self::LnSend { .. } => "Lightning sent",
            Self::OnchainDeposit { .. } => "On-chain deposit",
            Self::OnchainSend { .. } => "On-chain send",
            Self::SpliceIn { .. } => "Splice in",
            Self::Unattributed { .. } => "Unattributed",
            Self::Unreadable => "Unreadable entry",
        }
    }

    const fn status(&self) -> ActivityStatus {
        match self {
            Self::AnchorBump { status, .. }
            | Self::OnchainDeposit { status, .. }
            | Self::OnchainSend { status, .. }
            | Self::SpliceIn { status, .. } => *status,
            Self::ChannelClose { state, .. } => match state {
                CloseState::Closing => ActivityStatus::Pending,
                CloseState::Settled => ActivityStatus::Settled,
            },
            Self::LnReceive { .. } | Self::Unattributed { .. } | Self::Unreadable => {
                ActivityStatus::Settled
            }
            Self::LnSend { state, .. } => match state {
                LnSendState::Failed { .. } => ActivityStatus::Failed,
                LnSendState::Pending => ActivityStatus::Pending,
                LnSendState::Settled => ActivityStatus::Settled,
            },
        }
    }

    /// The amount shown large: money in is rounded down, money out up.
    fn amount(&self) -> String {
        let unknown = || "Amount unknown".to_owned();
        match self {
            Self::AnchorBump { fee, .. } => fee.map_or_else(unknown, debit),
            Self::ChannelClose { claimed, .. } => signed(*claimed),
            Self::LnReceive { amount, .. } | Self::OnchainDeposit { amount, .. } => credit(*amount),
            Self::LnSend { amount, .. } => debit(*amount),
            Self::OnchainSend { amount, .. } => amount.map_or_else(unknown, debit),
            Self::SpliceIn { added, .. } => added.floored().to_string(),
            Self::Unattributed { delta, .. } => signed(*delta),
            Self::Unreadable => String::new(),
        }
    }

    fn details(&self) -> Vec<String> {
        let confirmations = |count: u32| {
            let plural = if count == 1 { "" } else { "s" };
            format!("{count} confirmation{plural}")
        };
        let txid = format_txid;
        let hash = |hash: PaymentHash| format!("Hash {}", truncated(&hash.0));
        match self {
            Self::AnchorBump {
                confirmations: count,
                fee,
                txid: id,
                ..
            } => vec![fee_line(*fee), confirmations(*count), txid(*id)],
            Self::ChannelClose {
                claimed,
                closing,
                fee,
                unlock_height,
                ..
            } => [fee_line(*fee), closed(*closing).to_owned()]
                .into_iter()
                .chain(unlock_height.map(|height| format!("Unlocks at block {height}")))
                .chain([format!("Net claimed {}", signed(*claimed))])
                .collect(),
            Self::LnReceive {
                fee, payment_hash, ..
            } => vec![fee_line(Some(*fee)), hash(*payment_hash)],
            Self::LnSend {
                fee,
                payment_hash,
                state,
                ..
            } => {
                let why = match state {
                    LnSendState::Failed { reason } => wrap(
                        failed_reason_copy(*reason),
                        columns(BODY_FONT, LINE),
                        REASON_ROWS,
                    ),
                    LnSendState::Pending | LnSendState::Settled => Vec::new(),
                };
                [fee_line(*fee)]
                    .into_iter()
                    .chain(why)
                    .chain([hash(*payment_hash)])
                    .collect()
            }
            Self::OnchainDeposit {
                confirmations: count,
                txid: id,
                ..
            } => vec![confirmations(*count), txid(*id)],
            Self::OnchainSend {
                confirmations: count,
                fee,
                txid: id,
                ..
            } => [fee_line(*fee), confirmations(*count)]
                .into_iter()
                .chain(id.map(txid))
                .collect(),
            Self::SpliceIn {
                confirmations: count,
                fee,
                txid: id,
                ..
            } => [fee_line(Some(*fee)), confirmations(*count)]
                .into_iter()
                .chain(id.map(txid))
                .collect(),
            Self::Unattributed { .. } | Self::Unreadable => Vec::new(),
        }
    }
}

const REASON_ROWS: usize = 3;

const fn closed(closing: Closing) -> &'static str {
    match closing {
        Closing::Cooperative => "Closed cooperatively",
        Closing::LocalForce => "Force closed by this node",
        Closing::Other => "Closed",
        Closing::RemoteForce => "Force closed by the peer",
        Closing::Revoked => "Closed with a revoked state",
    }
}

fn fee_line(fee: Option<Msat>) -> String {
    match SendFee::from(fee) {
        SendFee::Sats(sats) => format!("Fee {sats}"),
        SendFee::UnderOneSat => "Fee <1 sat".to_owned(),
        SendFee::Unknown => "Fee unknown".to_owned(),
        SendFee::Zero => "Fee 0 sat".to_owned(),
    }
}

fn credit(amount: Msat) -> String {
    signed(SignedMsat(i128::from(amount.0)))
}

fn debit(amount: Msat) -> String {
    signed(SignedMsat(-i128::from(amount.0)))
}

fn signed(SignedMsat(msat): SignedMsat) -> String {
    let magnitude = msat.unsigned_abs();
    let sats = if msat < 0 {
        magnitude.div_ceil(1_000)
    } else {
        magnitude / 1_000
    };
    let sign = match (sats, msat < 0) {
        (0, _) => "",
        (_, true) => "-",
        (_, false) => "+",
    };
    format!("{sign}{}", Sats(u64::try_from(sats).unwrap_or(u64::MAX)))
}

pub(crate) fn format_txid(txid: Txid) -> String {
    let mut bytes = txid.0;
    bytes.reverse();
    format!("Txid {}", truncated(&bytes))
}

fn truncated(bytes: &[u8; 32]) -> String {
    let hex = |part: &[u8]| {
        part.iter().fold(String::new(), |mut out, byte| {
            let Ok(()) = write!(out, "{byte:02x}") else {
                return out;
            };
            out
        })
    };
    let (head, _) = bytes.split_at(4);
    let (_, tail) = bytes.split_at(28);
    format!("{}...{}", hex(head), hex(tail))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Age {
    Days(u64),
    Hours(u64),
    Minutes(u64),
    UnderMinute,
}

impl Age {
    const fn of(at: u64, now: Time) -> Self {
        match now.0.as_secs().saturating_sub(at) / 60 {
            0 => Self::UnderMinute,
            minutes @ 1..60 => Self::Minutes(minutes),
            minutes @ 60..1_440 => Self::Hours(minutes / 60),
            minutes => Self::Days(minutes / 1_440),
        }
    }
}

/// How long before `now` the time `at` was; a clock reading earlier than it is under a minute.
fn age(at: u64, now: Time) -> String {
    match Age::of(at, now) {
        Age::Days(days) => format!("{days} d ago"),
        Age::Hours(hours) => format!("{hours} h ago"),
        Age::Minutes(minutes) => format!("{minutes} min ago"),
        Age::UnderMinute => "<1 min ago".to_owned(),
    }
}

/// How the list's rows tell when an entry was made.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum TimeFormat {
    #[default]
    Age,
    Date,
}

impl TimeFormat {
    const fn toggled(self) -> Self {
        match self {
            Self::Age => Self::Date,
            Self::Date => Self::Age,
        }
    }

    fn of(self, at: u64, now: Time, offset: TzOffset) -> String {
        match self {
            Self::Age => age(at, now),
            Self::Date => offset.compact(at),
        }
    }
}

/// At most [`ACTIVITY_PAGE_CAP`] entries, newest first, and where the page after them starts.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActivityPage {
    items: Box<[ActivityItem]>,
    next: Option<ActivityCursor>,
}

/// A page of more entries than [`ACTIVITY_PAGE_CAP`].
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("{length} entries in a page, more than {ACTIVITY_PAGE_CAP}")]
pub struct PageTooLarge {
    pub length: usize,
}

impl ActivityPage {
    pub fn new(
        items: Vec<ActivityItem>,
        next: Option<ActivityCursor>,
    ) -> Result<Self, PageTooLarge> {
        match items.len() {
            length if length > ACTIVITY_PAGE_CAP => Err(PageTooLarge { length }),
            _ => Ok(Self {
                items: items.into_boxed_slice(),
                next,
            }),
        }
    }

    #[must_use]
    pub fn items(&self) -> &[ActivityItem] {
        &self.items
    }

    #[must_use]
    pub const fn next(&self) -> Option<&ActivityCursor> {
        self.next.as_ref()
    }
}

/// Which of a fetched page's screens to open on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Land {
    First,
    Last,
}

/// Where the page being asked for sits among those before it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Trail {
    /// The cursors that fetched the earlier pages, oldest first; `None` is the first page's.
    history: Vec<Option<ActivityCursor>>,
    cursor: Option<ActivityCursor>,
    land: Land,
    time: TimeFormat,
}

/// A fetched page on screen, [`ROWS`] entries at a time.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct List {
    page: ActivityPage,
    /// The index of the first entry shown, a multiple of [`ROWS`].
    offset: usize,
    history: Vec<Option<ActivityCursor>>,
    cursor: Option<ActivityCursor>,
    time: TimeFormat,
    /// The time at the last tick or tap, which ages are counted to.
    now: Time,
}

/// The activity screen.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ActivityScreen {
    /// Waiting for the answer to the request that took `ticket` at `since`.
    Asking {
        since: Time,
        spinner: Spinner,
        ticket: Ticket,
        trail: Trail,
    },
    /// The entry `row` rows down the list's screen.
    Detail {
        list: List,
        row: usize,
    },
    Empty,
    Failed {
        error: NoActivity,
    },
    List(List),
    /// The node gave no answer within [`ANSWER_WITHIN`].
    Unanswered,
}

/// Result of a tap on the activity screen.
#[derive(Debug)]
pub(crate) enum ActivityTap {
    Left,
    SpeedUp(Box<BumpOrigin>),
    Stay(ActivityScreen, Option<Request>),
}

impl List {
    #[cfg(test)]
    pub(crate) fn from_page(page: ActivityPage, now: Time) -> Self {
        Self {
            page,
            offset: 0,
            history: Vec::new(),
            cursor: None,
            time: TimeFormat::default(),
            now,
        }
    }

    fn visible(&self) -> impl Iterator<Item = &ActivityItem> {
        self.page.items.iter().skip(self.offset).take(ROWS)
    }

    fn item(&self, row: usize) -> Option<&ActivityItem> {
        self.visible().nth(row)
    }

    /// The times the rows show.
    fn times(&self, offset: TzOffset) -> impl Iterator<Item = Option<String>> {
        self.visible()
            .map(move |item| item.created().map(|at| self.time.of(at, self.now, offset)))
    }

    const fn has_prev(&self) -> bool {
        self.offset > 0 || !self.history.is_empty()
    }

    fn has_next(&self) -> bool {
        self.offset + ROWS < self.page.items.len()
            || (self.page.next.is_some() && self.history.len() < MAX_CURSOR_PAGES)
    }

    fn paged(&self) -> bool {
        self.page.items.len() > ROWS || self.page.next.is_some() || !self.history.is_empty()
    }

    fn next(mut self, now: Time, ticket: Ticket) -> ActivityTap {
        if !self.has_next() {
            return ActivityTap::Stay(ActivityScreen::List(self), None);
        }
        if self.offset + ROWS < self.page.items.len() {
            self.offset += ROWS;
            return ActivityTap::Stay(ActivityScreen::List(self), None);
        }
        let cursor = self.page.next.take();
        self.history.push(self.cursor);
        let trail = Trail {
            history: self.history,
            cursor,
            land: Land::First,
            time: self.time,
        };
        ActivityScreen::asking(trail, now, ticket)
    }

    fn prev(mut self, now: Time, ticket: Ticket) -> ActivityTap {
        if self.offset > 0 {
            self.offset = self.offset.saturating_sub(ROWS);
            return ActivityTap::Stay(ActivityScreen::List(self), None);
        }
        let Some(cursor) = self.history.pop() else {
            return ActivityTap::Stay(ActivityScreen::List(self), None);
        };
        let trail = Trail {
            history: self.history,
            cursor,
            land: Land::Last,
            time: self.time,
        };
        ActivityScreen::asking(trail, now, ticket)
    }
}

impl ActivityScreen {
    /// The screen opened at `now`, asking for the newest page.
    pub(crate) fn opened(now: Time, ticket: Ticket) -> (Self, Request) {
        let trail = Trail {
            history: Vec::new(),
            cursor: None,
            land: Land::First,
            time: TimeFormat::default(),
        };
        Self::waiting_for(trail, now, ticket)
    }

    fn waiting_for(trail: Trail, now: Time, ticket: Ticket) -> (Self, Request) {
        let request = Request::Activity {
            cursor: trail.cursor.clone(),
            ticket,
        };
        let screen = Self::Asking {
            since: now,
            spinner: Spinner::at(now),
            ticket,
            trail,
        };
        (screen, request)
    }

    fn asking(trail: Trail, now: Time, ticket: Ticket) -> ActivityTap {
        let (screen, request) = Self::waiting_for(trail, now, ticket);
        ActivityTap::Stay(screen, Some(request))
    }

    pub(crate) fn tapped(self, target: Target, now: Time, ticket: Ticket) -> ActivityTap {
        match (target, self) {
            (Target::ActivityRow(row), Self::List(mut list)) => {
                list.now = now;
                let opens = list
                    .item(row)
                    .is_some_and(|item| *item != ActivityItem::Unreadable);
                let screen = if opens {
                    Self::Detail { list, row }
                } else {
                    Self::List(list)
                };
                ActivityTap::Stay(screen, None)
            }
            (Target::Button(Button::Back), Self::Detail { mut list, .. }) => {
                list.now = now;
                ActivityTap::Stay(Self::List(list), None)
            }
            (Target::Button(Button::SpeedUp), Self::Detail { list, row }) => {
                if let Some(target) = list.item(row).and_then(ActivityItem::bumpable) {
                    ActivityTap::SpeedUp(Box::new(BumpOrigin { list, row, target }))
                } else {
                    ActivityTap::Stay(Self::Detail { list, row }, None)
                }
            }
            (Target::Button(Button::Back), _) => ActivityTap::Left,
            (Target::Button(Button::Next), Self::List(mut list)) => {
                list.now = now;
                list.next(now, ticket)
            }
            (Target::Button(Button::Prev), Self::List(mut list)) => {
                list.now = now;
                list.prev(now, ticket)
            }
            (Target::TimeFormat, Self::List(mut list)) => {
                list.now = now;
                list.time = list.time.toggled();
                ActivityTap::Stay(Self::List(list), None)
            }
            (_, screen) => ActivityTap::Stay(screen, None),
        }
    }

    /// The screen once the request that took `ticket` is answered at `now`; an answer nothing
    /// waits for changes nothing.
    pub(crate) fn answered(
        self,
        answer: Result<ActivityPage, NoActivity>,
        ticket: Ticket,
        now: Time,
    ) -> Self {
        match self {
            Self::Asking {
                since,
                ticket: asked,
                trail,
                ..
            } if asked == ticket && waiting(since, now) => match answer {
                Err(error) => Self::Failed { error },
                Ok(page)
                    if page.items.is_empty() && page.next.is_none() && trail.history.is_empty() =>
                {
                    Self::Empty
                }
                Ok(page) => {
                    let offset = match trail.land {
                        Land::First => 0,
                        Land::Last => page.items.len().saturating_sub(1) / ROWS * ROWS,
                    };
                    Self::List(List {
                        page,
                        offset,
                        history: trail.history,
                        cursor: trail.cursor,
                        time: trail.time,
                        now,
                    })
                }
            },
            screen => screen,
        }
    }

    pub(crate) fn ticked(self, now: Time) -> Self {
        match self {
            Self::Asking {
                since,
                ticket,
                trail,
                ..
            } if waiting(since, now) => Self::Asking {
                since,
                spinner: Spinner::at(now),
                ticket,
                trail,
            },
            Self::Asking { .. } => Self::Unanswered,
            Self::Detail { mut list, row } => {
                list.now = now;
                Self::Detail { list, row }
            }
            screen @ (Self::Empty | Self::Failed { .. } | Self::Unanswered) => screen,
            Self::List(mut list) => {
                list.now = now;
                Self::List(list)
            }
        }
    }

    /// Whether `self` and `other` draw the same pixels: a time that reads the same is the same.
    pub(crate) fn same_shown(&self, other: &Self) -> bool {
        let same_page = |left: &List, right: &List| {
            left.page == right.page
                && left.offset == right.offset
                && left.history.is_empty() == right.history.is_empty()
                && left.has_next() == right.has_next()
        };
        match (self, other) {
            (Self::Asking { spinner: left, .. }, Self::Asking { spinner: right, .. }) => {
                left == right
            }
            (
                Self::Detail { list: left, row: a },
                Self::Detail {
                    list: right,
                    row: b,
                },
            ) => {
                let ago = |list: &List, row| {
                    list.item(row)
                        .and_then(ActivityItem::created)
                        .map(|at| Age::of(at, list.now))
                };
                a == b && same_page(left, right) && ago(left, *a) == ago(right, *b)
            }
            (Self::List(left), Self::List(right)) => {
                left.time == right.time
                    && same_page(left, right)
                    && match left.time {
                        TimeFormat::Age => left.visible().all(|item| {
                            item.created()
                                .is_none_or(|at| Age::of(at, left.now) == Age::of(at, right.now))
                        }),
                        TimeFormat::Date => true,
                    }
            }
            (left, right) => left == right,
        }
    }

    pub(crate) const fn spinner_mut(&mut self) -> Option<(Point, &mut Spinner)> {
        match self {
            Self::Asking { spinner, .. } => Some((SPINNER, spinner)),
            Self::Detail { .. }
            | Self::Empty
            | Self::Failed { .. }
            | Self::List(_)
            | Self::Unanswered => None,
        }
    }

    pub(crate) fn detail_bumpable(&self) -> bool {
        match self {
            Self::Detail { list, row } => {
                list.item(*row).and_then(ActivityItem::bumpable).is_some()
            }
            Self::Asking { .. }
            | Self::Empty
            | Self::Failed { .. }
            | Self::List(_)
            | Self::Unanswered => false,
        }
    }

    pub(crate) fn bar(&self, gated: bool) -> Bar {
        match self {
            Self::Detail { list, row }
                if list.item(*row).and_then(ActivityItem::bumpable).is_some() =>
            {
                let speed_up = if gated {
                    Shown::Locked(Button::SpeedUp)
                } else {
                    Shown::Live(Button::SpeedUp)
                };
                Bar::Two(Shown::Live(Button::Back), speed_up)
            }
            Self::List(list) if list.paged() => {
                let shown = |live, button| {
                    if live {
                        Shown::Live(button)
                    } else {
                        Shown::Muted(button)
                    }
                };
                Bar::Three(
                    Shown::Live(Button::Back),
                    shown(list.has_prev(), Button::Prev),
                    shown(list.has_next(), Button::Next),
                )
            }
            Self::Asking { .. }
            | Self::Detail { .. }
            | Self::Empty
            | Self::Failed { .. }
            | Self::List(_)
            | Self::Unanswered => Bar::one(Button::Back),
        }
    }

    /// The toggle or openable row at `point`, if any.
    pub(crate) fn at(&self, point: Point) -> Option<Target> {
        let Self::List(list) = self else {
            return None;
        };
        if TOGGLE.contains(point) {
            return Some(Target::TimeFormat);
        }
        list.visible()
            .enumerate()
            .find(|(row, item)| {
                **item != ActivityItem::Unreadable && row_area(*row).contains(point)
            })
            .map(|(row, _)| Target::ActivityRow(row))
    }

    pub(crate) fn draw(&self, body: Body, offset: TzOffset, frame: &mut Frame) {
        match self {
            Self::Asking { spinner, .. } => {
                title(TITLE, TEXT, frame);
                text("Loading activity...", BODY_FONT, MUTED, SUBTITLE, frame);
                spinner.draw(SPINNER, frame);
            }
            Self::Detail { list, row } => {
                if let Some(item) = list.item(*row) {
                    detail(item, list.now, offset, frame);
                }
            }
            Self::Empty => {
                title(TITLE, TEXT, frame);
                text("no activity yet", BODY_FONT, MUTED, SUBTITLE, frame);
            }
            Self::Failed { error } => body.failure("No activity", &chain(error), frame),
            Self::List(list) => draw_list(list, offset, frame),
            Self::Unanswered => body.failure(
                "No activity",
                &format!("no answer from the board in {} s", ANSWER_WITHIN.as_secs()),
                frame,
            ),
        }
    }
}

const TITLE: &str = "Activity";

fn draw_list(list: &List, offset: TzOffset, frame: &mut Frame) {
    title(TITLE, TEXT, frame);
    toggle(
        match list.time {
            TimeFormat::Age if offset == TzOffset::UTC => "UTC",
            TimeFormat::Age => "Local",
            TimeFormat::Date => "Age",
        },
        frame,
    );
    if list.page.items.is_empty() {
        text("no entries on this page", BODY_FONT, MUTED, ROWS_TOP, frame);
    }
    list.visible()
        .zip(list.times(offset))
        .enumerate()
        .for_each(|(index, (item, time))| row(item, time.as_deref(), row_area(index), frame));
}

fn row(item: &ActivityItem, time: Option<&str>, area: Rectangle, frame: &mut Frame) {
    let top = area.top_left.y;
    let rule = top + ROW_HEIGHT - 1;
    let Ok(()) = Line::new(
        Point::new(MARGIN, rule),
        Point::new(WIDTH.cast_signed() - MARGIN - 1, rule),
    )
    .into_styled(PrimitiveStyle::with_stroke(FAINT, 1))
    .draw(frame);
    if *item == ActivityItem::Unreadable {
        text(item.kind(), BODY_FONT, MUTED, top + 22, frame);
        return;
    }
    text(item.kind(), BODY_FONT, TEXT, top + 12, frame);
    right(&item.amount(), TEXT, top + 12, frame);
    if let Some(time) = time {
        text(time, BODY_FONT, MUTED, top + 34, frame);
    }
    let status = item.status();
    if status != ActivityStatus::Settled {
        right(word(status), color(status), top + 34, frame);
    }
}

/// `line` ending at the right margin, in the small font if it is over half the line.
fn right(line: &str, color: Rgb565, y: i32, frame: &mut Frame) {
    let font = fitting(line, LINE / 2, &[BODY_FONT], SMALL_FONT);
    let advance = font.character_size.width + font.character_spacing;
    let width = u32::try_from(line.chars().count())
        .unwrap_or(u32::MAX)
        .saturating_mul(advance)
        .saturating_sub(font.character_spacing);
    let x = WIDTH.cast_signed() - MARGIN - i32::try_from(width).unwrap_or(i32::MAX);
    text_at(line, font, color, Point::new(x, y), frame);
}

const fn word(status: ActivityStatus) -> &'static str {
    match status {
        ActivityStatus::Failed => "Failed",
        ActivityStatus::Pending => "Pending",
        ActivityStatus::Settled => "Settled",
    }
}

const fn color(status: ActivityStatus) -> Rgb565 {
    match status {
        ActivityStatus::Failed => BAD,
        ActivityStatus::Pending => WAIT,
        ActivityStatus::Settled => TEXT,
    }
}

fn detail(item: &ActivityItem, now: Time, offset: TzOffset, frame: &mut Frame) {
    title(item.kind(), TEXT, frame);
    figure(&item.amount(), TEXT, SUBTITLE, frame);
    let status = item.status();
    let lines = [(format!("Status {}", word(status)), color(status))]
        .into_iter()
        .chain(item.details().into_iter().map(|line| (line, TEXT)))
        .chain(
            item.created()
                .into_iter()
                .flat_map(|at| [age(at, now), offset.full(at)])
                .map(|line| (line, MUTED)),
        );
    lines
        .zip((0..).map(|row| DETAIL_TOP + row * (LINE_HEIGHT + 6)))
        .for_each(|((line, color), y)| text(&line, BODY_FONT, color, y, frame));
}

const DETAIL_TOP: i32 = SUBTITLE + 40;

#[cfg(test)]
mod tests {
    use core::time::Duration;

    use super::*;
    use crate::button::ABOVE;

    const NOW: Time = Time(Duration::from_secs(1_000_000));

    fn ln_send(fee: Option<u64>) -> ActivityItem {
        ActivityItem::LnSend {
            at: 0,
            amount: Msat(1_000),
            fee: fee.map(Msat),
            payment_hash: PaymentHash([0x11; 32]),
            state: LnSendState::Settled,
        }
    }

    fn page(count: usize, next: Option<u8>) -> ActivityPage {
        let next = next.map(|byte| ActivityCursor::new(vec![byte]).unwrap());
        ActivityPage::new(vec![ln_send(Some(0)); count], next).unwrap()
    }

    fn answered(screen: ActivityScreen, page: ActivityPage) -> ActivityScreen {
        let ActivityScreen::Asking { ticket, .. } = screen else {
            panic!("{screen:?}");
        };
        screen.answered(Ok(page), ticket, NOW)
    }

    fn tapped(screen: ActivityScreen, button: Button) -> (ActivityScreen, Option<Request>) {
        match screen.tapped(button.into(), NOW, Ticket(9)) {
            ActivityTap::Left => panic!("left"),
            ActivityTap::SpeedUp(_) => panic!("speed up"),
            ActivityTap::Stay(screen, request) => (screen, request),
        }
    }

    fn offset(screen: &ActivityScreen) -> usize {
        match screen {
            ActivityScreen::List(list) => list.offset,
            other => panic!("{other:?}"),
        }
    }

    fn opened() -> ActivityScreen {
        ActivityScreen::opened(NOW, Ticket(1)).0
    }

    fn bar(prev: bool, next: bool) -> Bar {
        let shown = |live, button| {
            if live {
                Shown::Live(button)
            } else {
                Shown::Muted(button)
            }
        };
        Bar::Three(
            Shown::Live(Button::Back),
            shown(prev, Button::Prev),
            shown(next, Button::Next),
        )
    }

    #[test]
    fn the_toggle_and_the_rows_do_not_overlap_each_other_or_the_bar() {
        let toggle_bottom = TOGGLE.top_left.y + TOGGLE.size.height.cast_signed();
        assert!(toggle_bottom <= ROWS_TOP);
        const { assert!(TOGGLE.size.width >= 48 && TOGGLE.size.height >= 40) };
        let last = row_area(ROWS - 1);
        assert!(last.top_left.y + ROW_HEIGHT <= ABOVE);
        assert!((0..ROWS).all(|row| row_area(row).intersection(&TOGGLE).is_zero_sized()));
    }

    #[test]
    fn a_send_states_its_fee_even_at_zero() {
        assert_eq!(
            [None, Some(0), Some(1), Some(999), Some(1_000), Some(2_001)]
                .map(|fee| fee_line(fee.map(Msat))),
            [
                "Fee unknown",
                "Fee 0 sat",
                "Fee <1 sat",
                "Fee <1 sat",
                "Fee 1 sat",
                "Fee 3 sat"
            ]
        );
        assert_eq!(ln_send(Some(0)).details().first().unwrap(), "Fee 0 sat");
    }

    #[test]
    fn money_in_rounds_down_and_money_out_up() {
        assert_eq!(
            [
                credit(Msat(1_999)),
                debit(Msat(1_001)),
                credit(Msat(999)),
                signed(SignedMsat(-2_000_000))
            ],
            ["+1 sat", "-2 sat", "0 sat", "-2,000 sat"]
        );
    }

    #[test]
    fn a_txid_displays_reversed() {
        let mut bytes = [0; 32];
        bytes[31] = 0xab;
        let item = ActivityItem::OnchainDeposit {
            at: 0,
            amount: Msat(0),
            confirmations: 1,
            status: ActivityStatus::Pending,
            txid: Txid(bytes),
        };
        assert_eq!(
            item.details(),
            ["1 confirmation", "Txid ab000000...00000000"]
        );
    }

    #[test]
    fn times_read_as_age_and_as_utc() {
        let at = |secs| age(secs, NOW);
        assert_eq!(
            [
                at(1_000_001),
                at(999_941),
                at(999_820),
                at(992_800),
                at(913_600)
            ],
            [
                "<1 min ago",
                "<1 min ago",
                "3 min ago",
                "2 h ago",
                "1 d ago"
            ]
        );
        assert_eq!(
            [0, 951_782_399, 951_782_400, 1_764_115_200, 4_107_542_399]
                .map(|secs| TzOffset::UTC.full(secs)),
            [
                "1970-01-01 00:00 UTC",
                "2000-02-28 23:59 UTC",
                "2000-02-29 00:00 UTC",
                "2025-11-26 00:00 UTC",
                "2100-02-28 23:59 UTC"
            ]
        );
    }

    #[test]
    fn a_cursor_is_bounded_and_its_debug_keeps_its_bytes_out() {
        assert_eq!(ActivityCursor::new(Vec::new()), Err(CursorRefused::Empty));
        assert_eq!(
            ActivityCursor::new(vec![0; CURSOR_MAX + 1]),
            Err(CursorRefused::TooLong {
                length: CURSOR_MAX + 1
            })
        );
        let cursor = ActivityCursor::new(vec![0x5a; CURSOR_MAX]).unwrap();
        assert_eq!(format!("{cursor:?}"), "ActivityCursor(256 B)");
    }

    #[test]
    fn a_page_is_bounded() {
        assert_eq!(
            ActivityPage::new(vec![ActivityItem::Unreadable; ACTIVITY_PAGE_CAP + 1], None),
            Err(PageTooLarge {
                length: ACTIVITY_PAGE_CAP + 1
            })
        );
    }

    #[test]
    fn a_page_is_sliced_locally_and_only_past_its_end_is_the_next_asked_for() {
        let screen = answered(opened(), page(12, Some(1)));
        assert_eq!(screen.bar(false), bar(false, true));
        let (screen, request) = tapped(screen, Button::Next);
        assert_eq!((offset(&screen), request), (5, None));
        let (screen, request) = tapped(screen, Button::Next);
        assert_eq!((offset(&screen), request), (10, None));
        let (screen, request) = tapped(screen, Button::Next);
        assert_eq!(
            request,
            Some(Request::Activity {
                cursor: ActivityCursor::new(vec![1]).ok(),
                ticket: Ticket(9)
            })
        );
        let screen = answered(screen, page(3, None));
        assert_eq!((offset(&screen), screen.bar(false)), (0, bar(true, false)));
        let (screen, request) = tapped(screen, Button::Prev);
        assert_eq!(
            request,
            Some(Request::Activity {
                cursor: None,
                ticket: Ticket(9)
            })
        );
        let screen = answered(screen, page(12, Some(1)));
        assert_eq!((offset(&screen), screen.bar(false)), (10, bar(true, true)));
    }

    #[test]
    fn one_screen_of_entries_with_no_next_page_has_only_back() {
        assert_eq!(
            answered(opened(), page(ROWS, None)).bar(false),
            Bar::one(Button::Back)
        );
    }

    #[test]
    fn next_stops_once_the_history_is_full() {
        let screen =
            (0..MAX_CURSOR_PAGES).fold(answered(opened(), page(1, Some(1))), |screen, _| {
                let (screen, request) = tapped(screen, Button::Next);
                assert!(request.is_some());
                answered(screen, page(1, Some(1)))
            });
        assert_eq!(screen.bar(false), bar(true, false));
        assert_eq!(tapped(screen, Button::Next).1, None);
    }

    #[test]
    fn an_answer_counts_only_for_its_ticket_and_in_time() {
        let late = Time(NOW.0 + ANSWER_WITHIN);
        assert_eq!(
            opened().answered(Ok(page(1, None)), Ticket(2), NOW),
            opened()
        );
        assert_eq!(
            opened().answered(Ok(page(1, None)), Ticket(1), late),
            opened()
        );
        assert_eq!(opened().ticked(late), ActivityScreen::Unanswered);
        assert_eq!(answered(opened(), page(0, None)), ActivityScreen::Empty);
    }

    #[test]
    fn a_row_opens_its_detail_and_back_returns_to_the_same_page_and_format() {
        let screen = answered(opened(), page(12, None));
        let (screen, _) = tapped(screen, Button::Next);
        let ActivityTap::Stay(list, None) = screen.tapped(Target::TimeFormat, NOW, Ticket(9))
        else {
            panic!("asked");
        };
        let ActivityTap::Stay(detail, None) =
            list.clone().tapped(Target::ActivityRow(1), NOW, Ticket(9))
        else {
            panic!("asked");
        };
        assert!(matches!(detail, ActivityScreen::Detail { row: 1, .. }));
        assert_eq!(tapped(detail, Button::Back).0, list);
    }

    #[test]
    fn an_unreadable_entry_takes_no_tap() {
        let page = ActivityPage::new(vec![ActivityItem::Unreadable, ln_send(None)], None).unwrap();
        let screen = answered(opened(), page);
        assert_eq!(screen.at(row_area(0).center()), None);
        assert_eq!(
            screen.at(row_area(1).center()),
            Some(Target::ActivityRow(1))
        );
        assert_eq!(screen.at(TOGGLE.center()), Some(Target::TimeFormat));
    }

    #[test]
    fn a_list_redraws_only_when_a_time_reads_differently() {
        let screen = answered(opened(), page(1, None));
        let same = screen.clone().ticked(Time(NOW.0 + Duration::from_secs(1)));
        assert!(screen.same_shown(&same));
        let older = screen
            .clone()
            .ticked(Time(NOW.0 + Duration::from_hours(48)));
        assert!(!screen.same_shown(&older));
    }

    #[test]
    fn same_shown_matches_formatted_times_across_all_age_boundaries_and_50_item_lists() {
        let base = 1_000_000_u64;
        let offsets: [u64; 16] = [
            0, 1, 59, 60, 61, 119, 120, 3_599, 3_600, 7_199, 7_200, 86_399, 86_400, 172_799,
            172_800, 500_000,
        ];
        for &a in &offsets {
            for &b in &offsets {
                let t1 = Time(Duration::from_secs(base + a));
                let t2 = Time(Duration::from_secs(base + b));
                for at in [base.saturating_sub(10), base, base + 10] {
                    assert_eq!(
                        Age::of(at, t1) == Age::of(at, t2),
                        age(at, t1) == age(at, t2),
                        "at={at} t1={t1:?} t2={t2:?}"
                    );
                }
            }
        }

        let items: Vec<ActivityItem> = (0..ACTIVITY_PAGE_CAP)
            .map(|i| {
                if i == 2 {
                    ActivityItem::Unreadable
                } else {
                    ActivityItem::LnSend {
                        at: base.saturating_sub((i as u64) * 3_599),
                        amount: Msat(1_000),
                        fee: Some(Msat(0)),
                        payment_hash: PaymentHash([u8::try_from(i).unwrap_or(0); 32]),
                        state: LnSendState::Settled,
                    }
                }
            })
            .collect();
        let full_page = ActivityPage::new(items, None).unwrap();
        let list_age = answered(opened(), full_page);
        let ActivityTap::Stay(list_utc, None) =
            list_age.clone().tapped(Target::TimeFormat, NOW, Ticket(9))
        else {
            panic!("expected list");
        };
        let ActivityTap::Stay(detail_screen, None) =
            list_age
                .clone()
                .tapped(Target::ActivityRow(0), NOW, Ticket(9))
        else {
            panic!("expected detail");
        };

        let probe_times = [
            base.saturating_sub(10),
            base,
            base + 30,
            base + 59,
            base + 60,
            base + 119,
            base + 120,
            base + 3_599,
            base + 3_600,
            base + 86_399,
            base + 86_400,
            base + 200_000,
        ];
        for &s1 in &probe_times {
            for &s2 in &probe_times {
                let t1 = Time(Duration::from_secs(s1));
                let t2 = Time(Duration::from_secs(s2));

                let a1 = list_age.clone().ticked(t1);
                let a2 = list_age.clone().ticked(t2);
                let (ActivityScreen::List(l1), ActivityScreen::List(l2)) = (&a1, &a2) else {
                    panic!("expected lists");
                };
                assert_eq!(
                    a1.same_shown(&a2),
                    l1.times(TzOffset::UTC).eq(l2.times(TzOffset::UTC)),
                    "age {s1} vs {s2}"
                );

                let u1 = list_utc.clone().ticked(t1);
                let u2 = list_utc.clone().ticked(t2);
                let (ActivityScreen::List(ul1), ActivityScreen::List(ul2)) = (&u1, &u2) else {
                    panic!("expected utc lists");
                };
                assert!(
                    u1.same_shown(&u2),
                    "utc never changes with now ({s1} vs {s2})"
                );
                assert!(ul1.times(TzOffset::UTC).eq(ul2.times(TzOffset::UTC)));

                let d1 = detail_screen.clone().ticked(t1);
                let d2 = detail_screen.clone().ticked(t2);
                assert_eq!(
                    d1.same_shown(&d2),
                    age(base, t1) == age(base, t2),
                    "detail {s1} vs {s2}"
                );
            }
        }
    }
}
