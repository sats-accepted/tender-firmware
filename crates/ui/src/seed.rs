//! Spec 03, Screens: creating a seed and showing its words, and restoring one from its words
//! typed on the touchscreen.

use embedded_graphics::Drawable;
use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::{Point, Primitive, Size};
use embedded_graphics::primitives::{
    PrimitiveStyleBuilder, Rectangle, RoundedRectangle, StrokeAlignment,
};
use embedded_graphics::text::{Alignment, Baseline};
use tender_fw_seed::Entropy;
use tender_fw_seed::words::{
    At, Count, Leading, Letter, Letters, Live, OFFERED, Offer, Partial, Phrase, Pool, Progress,
    Word,
};

use crate::boundary::{Answer, NoCreate, NoStore, Request};
use crate::button::{Bar, Button, Shown};
use crate::causes::chain;
use crate::frame::{Frame, WIDTH};
use crate::keyboard::{self, GAP, Key};
use crate::layout::{Body, LINE, LINE_HEIGHT, MARGIN, SUBTITLE, text, title};
use crate::model::{ANSWER_WITHIN, Time, waiting};
use crate::setup::{FIELD_HEIGHT, FIELD_PAD, FIELD_TOP, draw_field, live_if};
use crate::spinner::Spinner;
use crate::status::SPINNER;
use crate::style::{ACCENT, BACKGROUND, BAD, BODY_FONT, FAINT, KEY_FONT, MUTED, TEXT, WAIT};
use crate::target::Target;

/// The seed screen showing, and what it holds.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Seed {
    Backup(Backup),
    Count(Goal),
    /// After a count for Create, until the seed comes or the wait is given up.
    Creating {
        since: Time,
        spinner: Spinner,
    },
    Review(Review),
    /// That the node has no seed, and why the last Create made none, if it did not.
    Start(Option<Uncreated>),
    /// After "I saved it" or Import, until the board restarts.
    Storing(Storing),
    Word(Typing),
}

/// What the word count is asked for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Goal {
    Create,
    Restore,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Uncreated {
    Refused(NoCreate),
    /// No seed within [`ANSWER_WITHIN`].
    Unanswered,
}

/// The seed whose words are being backed up, and the page of them shown.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Backup {
    entropy: Entropy,
    page: usize,
}

impl Backup {
    pub(crate) const fn new(entropy: Entropy) -> Self {
        Self { entropy, page: 0 }
    }

    fn pages(&self) -> usize {
        pages(self.entropy.words())
    }

    fn shown(&self) -> Vec<(usize, Word)> {
        on_page(Phrase::from(&self.entropy).words(), self.page).collect()
    }

    pub(crate) const fn entropy(&self) -> &Entropy {
        &self.entropy
    }

    /// "I saved it", beside More where the words take two pages.
    pub(crate) fn bar_after(&self, first: Option<Button>) -> Bar {
        match (first, self.pages() > 1) {
            (None, false) => Bar::one(Button::Written),
            (None, true) => Bar::two(Button::More, Button::Written),
            (Some(first), false) => Bar::two(first, Button::Written),
            (Some(first), true) => Bar::three(first, Button::More, Button::Written),
        }
    }

    pub(crate) fn turned(self) -> Self {
        Self {
            page: (self.page + 1) % self.pages(),
            ..self
        }
    }
}

/// Which word is typed: the next of a phrase not yet full, its last, or word `at` of a full
/// one, changed from review.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Place {
    Changing { at: At, review: Review },
    Last(Leading),
    Next(Partial),
}

impl Place {
    const fn at(&self) -> usize {
        match self {
            Self::Changing { at, .. } => at.index(),
            Self::Last(leading) => leading.words().len(),
            Self::Next(partial) => partial.typed(),
        }
    }

    const fn count(&self) -> Count {
        match self {
            Self::Changing { review, .. } => review.phrase.count(),
            Self::Last(leading) => leading.count(),
            Self::Next(partial) => partial.count(),
        }
    }

    fn pool(&self) -> Pool {
        match self {
            Self::Changing { at, review } => review.phrase.pool(*at),
            Self::Last(leading) => Pool::from(leading),
            Self::Next(_) => Pool::ALL,
        }
    }
}

/// A word being typed: its place, its letters, and the pool they match.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Typing {
    letters: Letters,
    place: Place,
    pool: Pool,
}

impl Typing {
    fn new(place: Place) -> Self {
        Self {
            letters: Letters::default(),
            pool: place.pool(),
            place,
        }
    }

    fn offer(&self) -> Offer {
        self.pool.offer(&self.letters)
    }

    fn live(&self) -> Live {
        self.pool.live(&self.letters)
    }

    /// After the offered word at `place` is tapped: the next word, or review once the phrase
    /// is full or the word was changed from it.
    fn chose(self, place: usize) -> Seed {
        let Some(word) = self.offer().words().nth(place) else {
            return Seed::Word(self);
        };
        match self.place {
            Place::Changing { at, mut review } => {
                review.replace(at, word);
                Seed::Review(review)
            }
            Place::Last(leading) => Seed::Review(Review::new(leading.with(word))),
            Place::Next(partial) => Seed::Word(Self::new(match partial.push(word) {
                Progress::Leading(leading) => Place::Last(leading),
                Progress::Partial(partial) => Place::Next(partial),
            })),
        }
    }

    /// After Back: review unchanged, the previous word with its letters empty, or the count.
    fn back(self) -> Seed {
        match self.place {
            Place::Changing { review, .. } => Seed::Review(review),
            Place::Last(leading) => Seed::Word(Self::new(Place::Next(leading.back()))),
            Place::Next(partial) => partial.pop().map_or(Seed::Count(Goal::Restore), |partial| {
                Seed::Word(Self::new(Place::Next(partial)))
            }),
        }
    }
}

/// `valid` caches whether `phrase`'s BIP 39 checksum holds.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Review {
    page: usize,
    phrase: Phrase,
    valid: bool,
}

/// Words on a review page, in two columns of [`COLUMN`].
const PER_PAGE: usize = 12;
const COLUMN: usize = PER_PAGE / 2;

impl Review {
    fn new(phrase: Phrase) -> Self {
        let valid = Entropy::try_from(&phrase).is_ok();
        Self {
            page: 0,
            phrase,
            valid,
        }
    }

    fn replace(&mut self, at: At, word: Word) {
        self.phrase.replace(at, word);
        self.valid = Entropy::try_from(&self.phrase).is_ok();
    }

    fn pages(&self) -> usize {
        pages(self.phrase.count().words())
    }

    fn shown(&self) -> impl Iterator<Item = (usize, Word)> + '_ {
        on_page(self.phrase.words(), self.page)
    }

    /// The phrase's seed, if its checksum holds.
    fn entropy(&self) -> Option<Entropy> {
        Entropy::try_from(&self.phrase).ok()
    }
}

fn pages(words: usize) -> usize {
    words / PER_PAGE
}

/// The words on `page`, each with its place in the phrase.
fn on_page(words: &[Word], page: usize) -> impl Iterator<Item = (usize, Word)> + '_ {
    words
        .iter()
        .copied()
        .enumerate()
        .skip(page * PER_PAGE)
        .take(PER_PAGE)
}

/// The wait for the board to restart after "I saved it" or Import, or why it did not, with
/// the screen to return to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Storing {
    before: Before,
    pub(crate) state: Stored,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Before {
    Backup(Backup),
    Review(Review),
}

impl From<Before> for Seed {
    fn from(before: Before) -> Self {
        match before {
            Before::Backup(backup) => Self::Backup(backup),
            Before::Review(review) => Self::Review(review),
        }
    }
}

pub(crate) fn asking(now: Time) -> Stored {
    Stored::Asking {
        since: now,
        spinner: Spinner::at(now),
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Stored {
    Asking {
        since: Time,
        spinner: Spinner,
    },
    Failed {
        error: NoStore,
    },
    /// No restart within [`ANSWER_WITHIN`].
    Unanswered,
}

/// After `count` is tapped for `goal`: Create's wait and its request, or Restore's first word.
fn counted(goal: Goal, count: Count, now: Time) -> (Seed, Option<Request>) {
    match goal {
        Goal::Create => {
            let creating = Seed::Creating {
                since: now,
                spinner: Spinner::at(now),
            };
            (creating, Some(Request::Create(count)))
        }
        Goal::Restore => (
            Seed::Word(Typing::new(Place::Next(Partial::new(count)))),
            None,
        ),
    }
}

impl Seed {
    pub(crate) fn bar(&self) -> Bar {
        match self {
            Self::Backup(backup) => backup.bar_after(None),
            Self::Count(_) => {
                Bar::three(Button::TwelveWords, Button::TwentyFourWords, Button::Back)
            }
            Self::Creating { .. }
            | Self::Storing(Storing {
                state: Stored::Asking { .. },
                ..
            }) => Bar::Empty,
            Self::Review(review) => {
                let import = live_if(review.valid, Button::Import);
                if review.pages() > 1 {
                    Bar::Two(Shown::Live(Button::More), import)
                } else {
                    Bar::One(import)
                }
            }
            Self::Start(_) => Bar::three(Button::Back, Button::Create, Button::Restore),
            Self::Storing(_) | Self::Word(_) => Bar::one(Button::Back),
        }
    }

    /// What a tap at `point` lands on besides the buttons: on the word screen an offered word,
    /// a live letter or backspace, on the review screen a word.
    pub(crate) fn at(&self, point: Point) -> Option<Target> {
        match self {
            Self::Backup(_)
            | Self::Count(_)
            | Self::Creating { .. }
            | Self::Start(_)
            | Self::Storing(_) => None,
            Self::Review(review) => review
                .shown()
                .find(|&(at, _)| word_area(at % PER_PAGE).contains(point))
                .map(|(at, _)| Target::Word(at)),
            Self::Word(typing) => offered_at(&typing.offer(), point)
                .map(Target::Offered)
                .or_else(|| key_at(typing.live(), point)),
        }
    }

    /// Import asks to store the phrase's seed only once its checksum holds.
    pub(crate) fn tapped(self, target: Target, now: Time) -> (Self, Option<Request>) {
        let seed = match (target, self) {
            (Target::Button(Button::Back), Self::Count(_)) => Self::Start(None),
            (Target::Button(Button::Back), seed @ Self::Start(_)) => {
                return (seed, Some(Request::BackToWelcome));
            }
            (Target::Button(Button::Back), Self::Storing(Storing { before, state }))
                if !matches!(state, Stored::Asking { .. }) =>
            {
                before.into()
            }
            (Target::Button(Button::Back), Self::Word(typing)) => typing.back(),
            (Target::Button(Button::Create), Self::Start(_)) => Self::Count(Goal::Create),
            (Target::Button(Button::Import), Self::Review(review)) => {
                return match review.entropy() {
                    Some(entropy) => {
                        let before = Before::Review(review);
                        let storing = Storing {
                            before,
                            state: asking(now),
                        };
                        (Self::Storing(storing), Some(Request::Import(entropy)))
                    }
                    None => (Self::Review(review), None),
                };
            }
            (Target::Button(Button::More), Self::Backup(backup)) => Self::Backup(backup.turned()),
            (Target::Button(Button::More), Self::Review(review)) => Self::Review(Review {
                page: (review.page + 1) % review.pages(),
                ..review
            }),
            (Target::Button(Button::Restore), Self::Start(_)) => Self::Count(Goal::Restore),
            (Target::Button(Button::TwelveWords), Self::Count(goal)) => {
                return counted(goal, Count::Twelve, now);
            }
            (Target::Button(Button::TwentyFourWords), Self::Count(goal)) => {
                return counted(goal, Count::TwentyFour, now);
            }
            (Target::Button(Button::Written), Self::Backup(backup)) => {
                let request = Request::Acknowledge(backup.entropy.clone());
                let storing = Storing {
                    before: Before::Backup(backup),
                    state: asking(now),
                };
                return (Self::Storing(storing), Some(request));
            }
            (Target::Key(Key::Backspace), Self::Word(mut typing)) => {
                typing.letters.pop();
                Self::Word(typing)
            }
            (Target::Letter(letter), Self::Word(mut typing)) => {
                if let Some(letters) = typing.pool.typed(&typing.letters, letter) {
                    typing.letters = letters;
                }
                Self::Word(typing)
            }
            (Target::Offered(place), Self::Word(typing)) => typing.chose(place),
            (Target::Word(index), Self::Review(review)) => match review.phrase.at(index) {
                Some(at) => Self::Word(Typing::new(Place::Changing { at, review })),
                None => Self::Review(review),
            },
            (_, seed) => seed,
        };
        (seed, None)
    }

    /// The seed screens once `answer` comes at `now` (spec 03, Generating and Importing).
    pub(crate) fn took(self, answer: Answer, now: Time) -> Self {
        match (answer, self) {
            (
                Answer::Acknowledge(error),
                Self::Storing(Storing {
                    before: before @ Before::Backup(_),
                    state: Stored::Asking { since, .. },
                }),
            )
            | (
                Answer::Import(error),
                Self::Storing(Storing {
                    before: before @ Before::Review(_),
                    state: Stored::Asking { since, .. },
                }),
            ) if waiting(since, now) => Self::Storing(Storing {
                before,
                state: Stored::Failed { error },
            }),
            (
                Answer::Create(Err(error)),
                Self::Creating { .. } | Self::Start(Some(Uncreated::Unanswered)),
            ) => Self::Start(Some(Uncreated::Refused(error))),
            (
                Answer::Create(Ok(_)),
                seed @ (Self::Backup(_)
                | Self::Storing(Storing {
                    before: Before::Backup(_),
                    ..
                })),
            ) => seed,
            (Answer::Create(Ok(entropy)), _) => Self::Backup(Backup::new(entropy)),
            (_, seed) => seed,
        }
    }

    /// The seed screens at `now`: the wait for the restart on its spinner's step, or given up.
    pub(crate) fn ticked(self, now: Time) -> Self {
        match self {
            Self::Creating { since, .. } => {
                if waiting(since, now) {
                    Self::Creating {
                        since,
                        spinner: Spinner::at(now),
                    }
                } else {
                    Self::Start(Some(Uncreated::Unanswered))
                }
            }
            Self::Storing(Storing {
                before,
                state: Stored::Asking { since, .. },
            }) => Self::Storing(Storing {
                before,
                state: if waiting(since, now) {
                    Stored::Asking {
                        since,
                        spinner: Spinner::at(now),
                    }
                } else {
                    Stored::Unanswered
                },
            }),
            seed => seed,
        }
    }

    pub(crate) const fn spinner_mut(&mut self) -> Option<(Point, &mut Spinner)> {
        match self {
            Self::Creating { spinner, .. }
            | Self::Storing(Storing {
                state: Stored::Asking { spinner, .. },
                ..
            }) => Some((SPINNER, spinner)),
            Self::Backup(_)
            | Self::Count(_)
            | Self::Review(_)
            | Self::Start(_)
            | Self::Storing(_)
            | Self::Word(_) => None,
        }
    }
}

/// The words under the note a shop till's carry.
pub(crate) fn draw_warned(backup: &Backup, body: Body, frame: &mut Frame) {
    draw_backup(backup, "Your recovery phrase.", frame);
    body.paragraph(
        "Save in a password manager or on paper.",
        WAIT,
        BELOW_WORDS,
        frame,
    );
}

pub fn draw(seed: &Seed, body: Body, frame: &mut Frame) {
    match seed {
        Seed::Backup(backup) => draw_backup(backup, "Shown only this once.", frame),
        Seed::Count(Goal::Create) => {
            title("Create", ACCENT, frame);
            body.paragraph(
                "How many words should the phrase have?",
                TEXT,
                SUBTITLE,
                frame,
            );
        }
        Seed::Count(Goal::Restore) => {
            title("Restore", ACCENT, frame);
            body.paragraph("How many words has the phrase?", TEXT, SUBTITLE, frame);
        }
        Seed::Creating { spinner, .. } => {
            title("Creating", WAIT, frame);
            text(
                "drawing and storing a seed",
                BODY_FONT,
                MUTED,
                SUBTITLE,
                frame,
            );
            spinner.draw(SPINNER, frame);
        }
        Seed::Review(review) => draw_review(review, frame),
        Seed::Start(uncreated) => {
            title("No seed", ACCENT, frame);
            body.paragraph(
                "This node has no seed yet. Create one, or restore one from the 12 or 24 words \
                 of its BIP 39 phrase.",
                TEXT,
                SUBTITLE,
                frame,
            );
            let why = uncreated.as_ref().map(|uncreated| match uncreated {
                Uncreated::Refused(error) => chain(error),
                Uncreated::Unanswered => {
                    format!("no answer from the board in {} s", ANSWER_WITHIN.as_secs())
                }
            });
            if let Some(why) = why {
                body.paragraph(&why, BAD, REFUSAL, frame);
            }
        }
        Seed::Storing(storing) => draw_storing(&storing.state, body, frame),
        Seed::Word(typing) => draw_word(typing, frame),
    }
}

/// Under the seed screen's three lines, why Create made no seed.
const REFUSAL: i32 = SUBTITLE + 4 * LINE_HEIGHT;

fn draw_storing(state: &Stored, body: Body, frame: &mut Frame) {
    match state {
        Stored::Asking { spinner, .. } => {
            title("Restarting", WAIT, frame);
            text(
                "storing the seed, then restarting",
                BODY_FONT,
                MUTED,
                SUBTITLE,
                frame,
            );
            spinner.draw(SPINNER, frame);
        }
        Stored::Failed { error } => body.failure("Not stored", &chain(error), frame),
        Stored::Unanswered => body.failure(
            "No restart",
            &format!("no answer from the board in {} s", ANSWER_WITHIN.as_secs()),
            frame,
        ),
    }
}

/// The row under the field: the last word's note.
const NOTE: i32 = FIELD_TOP + FIELD_HEIGHT + 8;
/// The offered words' buttons: two rows of two under the note.
const OFFERED_TOP: i32 = NOTE + LINE_HEIGHT + 4;
const OFFERED_HEIGHT: i32 = 36;
const OFFERED_WIDTH: i32 = (LINE.cast_signed() - GAP) / 2;

/// Where the offered word at `place` is drawn and a tap on it lands.
fn offered_area(place: usize) -> Rectangle {
    let (row, column) = (place / 2, place % 2);
    let (row, column) = (
        i32::try_from(row).unwrap_or(0),
        i32::try_from(column).unwrap_or(0),
    );
    Rectangle::new(
        Point::new(
            MARGIN + column * (OFFERED_WIDTH + GAP),
            OFFERED_TOP + row * (OFFERED_HEIGHT + GAP + 2),
        ),
        Size::new(OFFERED_WIDTH.unsigned_abs(), OFFERED_HEIGHT.unsigned_abs()),
    )
}

fn offered_at(offer: &Offer, point: Point) -> Option<usize> {
    (0..offer.words().count()).find(|&place| offered_area(place).contains(point))
}

/// The letter keyboard's columns, and its keys' size and spacing.
const COLUMNS: i32 = 7;
const KEY_STEP: i32 = (LINE.cast_signed() + GAP) / COLUMNS;
const KEYS_LEFT: i32 = MARGIN + (LINE.cast_signed() - (COLUMNS * KEY_STEP - GAP)) / 2;

/// A key `wide` columns across at the keyboard's `slot`, counted along its rows.
fn key_area(slot: i32, wide: i32) -> Rectangle {
    Rectangle::new(
        Point::new(
            KEYS_LEFT + slot % COLUMNS * KEY_STEP,
            keyboard::TOP + slot / COLUMNS * keyboard::ROW_STEP,
        ),
        Size::new(
            (wide * KEY_STEP - GAP).unsigned_abs(),
            keyboard::KEY_HEIGHT.unsigned_abs(),
        ),
    )
}

/// The letter keys a to z, then backspace two columns wide, and where each is.
fn keys() -> impl Iterator<Item = (Target, Rectangle)> {
    Letter::all()
        .zip(0..)
        .map(|(letter, slot)| (Target::Letter(letter), key_area(slot, 1)))
        .chain([(Target::Key(Key::Backspace), key_area(26, 2))])
}

/// The live letter or backspace at `point`, if any.
fn key_at(live: Live, point: Point) -> Option<Target> {
    keys()
        .find(|(_, area)| area.contains(point))
        .map(|(target, _)| target)
        .filter(|target| match target {
            Target::Letter(letter) => live.contains(*letter),
            _ => true,
        })
}

fn draw_word(typing: &Typing, frame: &mut Frame) {
    let count = typing.place.count().words();
    let at = typing.place.at();
    title(&format!("Word {} of {count}", at + 1), ACCENT, frame);
    draw_field(typing.letters.as_str(), frame);
    let offer = typing.offer();
    if let Offer::Count(matching) = offer {
        frame.draw_text(
            &format!("{matching} match"),
            BODY_FONT,
            MUTED,
            Point::new(
                WIDTH.cast_signed() - MARGIN - FIELD_PAD,
                FIELD_TOP + FIELD_HEIGHT / 2,
            ),
            Alignment::Right,
            Baseline::Middle,
        );
    }
    if at == count - 1 {
        text(
            "Missing? An earlier word is wrong",
            BODY_FONT,
            MUTED,
            NOTE,
            frame,
        );
    }
    draw_offered(&offer, frame);
    let live = typing.live();
    keys().for_each(|(target, area)| {
        let mut glyph = [0; 4];
        let (label, font, lit) = match target {
            Target::Letter(letter) => (
                &*letter.char().encode_utf8(&mut glyph),
                KEY_FONT,
                live.contains(letter),
            ),
            _ => ("del", BODY_FONT, true),
        };
        let color = if lit { TEXT } else { FAINT };
        outline(area, if lit { MUTED } else { FAINT }, 1, frame);
        centred(label, area, font, color, frame);
    });
}

/// The offered words as buttons, a single match filled.
fn draw_offered(offer: &Offer, frame: &mut Frame) {
    let lone = matches!(offer, Offer::Words(offered) if offered.iter().count() == 1);
    offer.words().zip(0..OFFERED).for_each(|(word, place)| {
        let area = offered_area(place);
        if lone {
            let fill = PrimitiveStyleBuilder::new().fill_color(ACCENT).build();
            let Ok(()) = RoundedRectangle::with_equal_corners(area, Size::new_equal(6))
                .into_styled(fill)
                .draw(frame);
            centred(word.text(), area, KEY_FONT, BACKGROUND, frame);
        } else {
            outline(area, ACCENT, 2, frame);
            centred(word.text(), area, KEY_FONT, TEXT, frame);
        }
    });
}

/// The review page's first row, under a line saying how to change a word.
const WORDS_TOP: i32 = SUBTITLE + 24;
const WORD_ROW: i32 = 40;
const WORD_WIDTH: i32 = LINE.cast_signed() / 2;

/// Where the word at `place` on its page is drawn and a tap on it lands.
fn word_area(place: usize) -> Rectangle {
    let (column, row) = (place / COLUMN, place % COLUMN);
    let (column, row) = (
        i32::try_from(column).unwrap_or(0),
        i32::try_from(row).unwrap_or(0),
    );
    Rectangle::new(
        Point::new(MARGIN + column * WORD_WIDTH, WORDS_TOP + row * WORD_ROW),
        Size::new(WORD_WIDTH.unsigned_abs(), WORD_ROW.unsigned_abs()),
    )
}

/// The page's words, numbered, in two columns, and whether the checksum holds.
fn draw_review(review: &Review, frame: &mut Frame) {
    title("Review", ACCENT, frame);
    let line = paged(
        "Tap a word to change it.",
        review.page,
        review.phrase.count().words(),
    );
    text(&line, BODY_FONT, MUTED, SUBTITLE, frame);
    draw_words(review.shown(), frame);
    if !review.valid {
        text(
            "A word is wrong: the checksum fails",
            BODY_FONT,
            BAD,
            BELOW_WORDS,
            frame,
        );
    }
}

/// The row under a page of words.
pub(crate) const BELOW_WORDS: i32 = WORDS_TOP + WORD_ROW * 6 + 8;

pub(crate) fn draw_backup(backup: &Backup, lead: &str, frame: &mut Frame) {
    title("Backup", ACCENT, frame);
    let line = paged(lead, backup.page, backup.entropy.words());
    text(&line, BODY_FONT, MUTED, SUBTITLE, frame);
    draw_words(backup.shown().into_iter(), frame);
}

fn paged(lead: &str, page: usize, words: usize) -> String {
    if pages(words) > 1 {
        let first = page * PER_PAGE + 1;
        format!("{lead} {first} to {} of {words}", first + PER_PAGE - 1)
    } else {
        lead.to_owned()
    }
}

fn draw_words(shown: impl Iterator<Item = (usize, Word)>, frame: &mut Frame) {
    shown.for_each(|(at, word)| {
        let area = word_area(at % PER_PAGE);
        let middle = area.center().y;
        let number = area.top_left.x + KEY_FONT.character_size.width.cast_signed() * 2;
        frame.draw_text(
            &(at + 1).to_string(),
            KEY_FONT,
            MUTED,
            Point::new(number, middle),
            Alignment::Right,
            Baseline::Middle,
        );
        frame.draw_text(
            word.text(),
            KEY_FONT,
            TEXT,
            Point::new(number + 8, middle),
            Alignment::Left,
            Baseline::Middle,
        );
    });
}

fn outline(area: Rectangle, color: Rgb565, width: u32, frame: &mut Frame) {
    let style = PrimitiveStyleBuilder::new()
        .stroke_color(color)
        .stroke_width(width)
        .stroke_alignment(StrokeAlignment::Inside)
        .build();
    let Ok(()) = RoundedRectangle::with_equal_corners(area, Size::new_equal(4))
        .into_styled(style)
        .draw(frame);
}

fn centred(
    label: &str,
    area: Rectangle,
    font: &embedded_graphics::mono_font::MonoFont<'_>,
    color: Rgb565,
    frame: &mut Frame,
) {
    frame.draw_text(
        label,
        font,
        color,
        area.center(),
        Alignment::Center,
        Baseline::Middle,
    );
}

#[cfg(test)]
mod tests {
    use tender_fw_seed::words::LONGEST;

    use super::*;

    const NOW: Time = Time(core::time::Duration::from_secs(1_000));

    fn tap(seed: Seed, target: Target) -> Seed {
        seed.tapped(target, NOW).0
    }

    fn letter(char: char) -> Option<Letter> {
        Letter::all().find(|letter| letter.char() == char)
    }

    /// Types `word`'s letters, then taps the offered word that is `word`.
    fn typed(seed: Seed, word: &str) -> Seed {
        let typing = word
            .chars()
            .filter_map(letter)
            .fold(seed, |seed, letter| tap(seed, Target::Letter(letter)));
        let place = match &typing {
            Seed::Word(typing) => typing
                .offer()
                .words()
                .position(|offered| offered.text() == word),
            _ => None,
        };
        place.map_or(typing.clone(), |place| tap(typing, Target::Offered(place)))
    }

    fn restored(words: &str, count: Button) -> Seed {
        let start = tap(tap(Seed::Start(None), Button::Restore.into()), count.into());
        words.split(' ').fold(start, typed)
    }

    /// BIP 39's published English test vector, never a real seed (spec 03, Secrets).
    const ZEROS_12: &str = "abandon abandon abandon abandon abandon abandon abandon abandon \
                            abandon abandon abandon about";

    fn typing(seed: &Seed) -> Option<&Typing> {
        match seed {
            Seed::Word(typing) => Some(typing),
            Seed::Backup(_)
            | Seed::Count(_)
            | Seed::Creating { .. }
            | Seed::Review(_)
            | Seed::Start(_)
            | Seed::Storing(_) => None,
        }
    }

    fn texts(seed: &Seed) -> Vec<&'static str> {
        match seed {
            Seed::Review(review) => review
                .phrase
                .words()
                .iter()
                .map(|word| word.text())
                .collect(),
            _ => Vec::new(),
        }
    }

    #[test]
    fn restore_asks_for_the_count_then_word_1_of_it() {
        let count = tap(Seed::Start(None), Button::Restore.into());
        assert_eq!(count, Seed::Count(Goal::Restore));
        assert_eq!(tap(count.clone(), Button::Back.into()), Seed::Start(None));
        let word = tap(count, Button::TwentyFourWords.into());
        assert_eq!(
            typing(&word).map(|typing| (typing.place.at(), typing.place.count())),
            Some((0, Count::TwentyFour))
        );
    }

    #[test]
    fn twelve_words_typed_open_review_and_import_asks_to_store_their_seed() {
        let review = restored(ZEROS_12, Button::TwelveWords);
        assert_eq!(texts(&review), ZEROS_12.split(' ').collect::<Vec<_>>());
        assert_eq!(review.bar(), Bar::one(Button::Import));
        let (storing, request) = review.tapped(Button::Import.into(), NOW);
        assert_eq!(request, Some(Request::Import(Entropy::Twelve([0; 16]))));
        assert_eq!(storing.bar(), Bar::Empty);
    }

    #[test]
    fn a_word_is_never_taken_until_its_offered_button_is_tapped() {
        let word = tap(
            tap(Seed::Start(None), Button::Restore.into()),
            Button::TwelveWords.into(),
        );
        let typed = "zoo"
            .chars()
            .filter_map(letter)
            .fold(word, |seed, letter| tap(seed, Target::Letter(letter)));
        assert_eq!(typing(&typed).map(|typing| typing.place.at()), Some(0));
        assert!(typing(&typed).is_some_and(
            |typing| matches!(typing.offer(), Offer::Words(offered) if offered.iter().count() == 1)
        ));
    }

    #[test]
    fn a_dead_letter_types_nothing() {
        let word = tap(
            tap(Seed::Start(None), Button::Restore.into()),
            Button::TwelveWords.into(),
        );
        let after = letter('x').map_or(word.clone(), |x| tap(word.clone(), Target::Letter(x)));
        assert_eq!(after, word);
    }

    #[test]
    fn back_retypes_the_previous_word_and_from_word_1_returns_to_the_count() {
        let two = typed(
            tap(
                tap(Seed::Start(None), Button::Restore.into()),
                Button::TwelveWords.into(),
            ),
            "abandon",
        );
        let back = tap(two, Button::Back.into());
        assert_eq!(
            typing(&back).map(|typing| (typing.place.at(), typing.letters.as_str())),
            Some((0, ""))
        );
        assert_eq!(tap(back, Button::Back.into()), Seed::Count(Goal::Restore));
    }

    #[test]
    fn a_wrong_word_mutes_import_and_changing_it_from_review_changes_only_it() {
        let review = restored(ZEROS_12, Button::TwelveWords);
        let changing = tap(review.clone(), Target::Word(3));
        let wrong = typed(changing, "ability");
        let mut expected: Vec<&str> = ZEROS_12.split(' ').collect();
        expected[3] = "ability";
        assert_eq!(texts(&wrong), expected);
        assert_eq!(wrong.bar(), Bar::One(Shown::Muted(Button::Import)));
        assert_eq!(wrong.clone().tapped(Button::Import.into(), NOW).1, None);
        let back = tap(tap(wrong, Target::Word(3)), Button::Back.into());
        assert_eq!(texts(&back), expected);
    }

    #[test]
    fn the_last_word_offers_only_checksum_valid_words() {
        let words: Vec<&str> = ZEROS_12.split(' ').collect();
        let last = words[..11].iter().fold(
            tap(
                tap(Seed::Start(None), Button::Restore.into()),
                Button::TwelveWords.into(),
            ),
            |seed, word| typed(seed, word),
        );
        assert_eq!(typing(&last).map(Typing::offer), Some(Offer::Count(128)));
        assert_eq!(texts(&typed(last, "about")), words);
    }

    #[test]
    fn a_refused_import_says_why_and_back_returns_to_review() {
        let (storing, _) =
            restored(ZEROS_12, Button::TwelveWords).tapped(Button::Import.into(), NOW);
        let failed = storing.took(Answer::Import(NoStore::Differs), NOW);
        assert_eq!(failed.bar(), Bar::one(Button::Back));
        assert_eq!(
            texts(&tap(failed, Button::Back.into())),
            ZEROS_12.split(' ').collect::<Vec<_>>()
        );
    }

    fn shown(seed: &Seed) -> Vec<&'static str> {
        match seed {
            Seed::Backup(backup) => backup
                .shown()
                .into_iter()
                .map(|(_, word)| word.text())
                .collect(),
            _ => Vec::new(),
        }
    }

    #[test]
    fn create_asks_for_the_count_then_asks_to_create_a_seed_of_it() {
        let count = tap(Seed::Start(None), Button::Create.into());
        assert_eq!(count, Seed::Count(Goal::Create));
        let (creating, request) = count.tapped(Button::TwentyFourWords.into(), NOW);
        assert_eq!(request, Some(Request::Create(Count::TwentyFour)));
        assert_eq!(creating.bar(), Bar::Empty);
    }

    #[test]
    fn a_created_seed_opens_its_backup_and_a_refusal_shows_on_the_seed_screen() {
        let (creating, _) =
            tap(Seed::Start(None), Button::Create.into()).tapped(Button::TwelveWords.into(), NOW);
        let created = Entropy::Twelve([0; 16]);
        assert_eq!(
            creating
                .clone()
                .took(Answer::Create(Ok(created.clone())), NOW),
            Seed::Backup(Backup::new(created))
        );
        let off = NoCreate::Off {
            reason: "Timer reads 0".to_owned(),
        };
        let refused = creating.took(Answer::Create(Err(off.clone())), NOW);
        assert_eq!(refused, Seed::Start(Some(Uncreated::Refused(off))));
        assert_eq!(
            refused.bar(),
            Bar::three(Button::Back, Button::Create, Button::Restore)
        );
    }

    #[test]
    fn back_from_the_start_screen_asks_for_welcome_and_waits_for_the_board() {
        let (start, request) = Seed::Start(None).tapped(Button::Back.into(), NOW);
        assert_eq!(start, Seed::Start(None));
        assert_eq!(request, Some(Request::BackToWelcome));
    }

    #[test]
    fn a_create_unanswered_for_15_s_is_given_up_on_and_a_late_answer_still_shows() {
        let (creating, _) =
            tap(Seed::Start(None), Button::Create.into()).tapped(Button::TwelveWords.into(), NOW);
        let unanswered = creating.ticked(Time(NOW.0 + ANSWER_WITHIN));
        assert_eq!(unanswered, Seed::Start(Some(Uncreated::Unanswered)));
        let created = Entropy::Twelve([0; 16]);
        let importing = restored(ZEROS_12, Button::TwelveWords)
            .tapped(Button::Import.into(), NOW)
            .0;
        assert_eq!(
            importing.took(Answer::Create(Ok(created.clone())), NOW),
            Seed::Backup(Backup::new(created))
        );
        let off = NoCreate::Off {
            reason: "Timer reads 0".to_owned(),
        };
        assert_eq!(
            unanswered.took(Answer::Create(Err(off.clone())), NOW),
            Seed::Start(Some(Uncreated::Refused(off)))
        );
    }

    #[test]
    fn the_backup_shows_its_words_and_written_down_asks_to_acknowledge_its_seed() {
        let backup = Seed::Backup(Backup::new(Entropy::Twelve([0; 16])));
        assert_eq!(shown(&backup), ZEROS_12.split(' ').collect::<Vec<_>>());
        assert_eq!(backup.bar(), Bar::one(Button::Written));
        let (storing, request) = backup.tapped(Button::Written.into(), NOW);
        assert_eq!(
            request,
            Some(Request::Acknowledge(Entropy::Twelve([0; 16])))
        );
        assert_eq!(storing.bar(), Bar::Empty);
    }

    #[test]
    fn a_backup_of_24_words_pages_them_with_more() {
        let first = Seed::Backup(Backup::new(Entropy::TwentyFour([0; 32])));
        assert_eq!(first.bar(), Bar::two(Button::More, Button::Written));
        let second = tap(first.clone(), Button::More.into());
        assert_eq!(shown(&first).len(), 12);
        assert_eq!(shown(&second).last(), Some(&"art"));
        assert_eq!(tap(second, Button::More.into()), first);
    }

    #[test]
    fn a_create_answer_while_the_backup_is_stored_keeps_its_screen() {
        let backup = Seed::Backup(Backup::new(Entropy::Twelve([0; 16])));
        let (storing, _) = backup.tapped(Button::Written.into(), NOW);
        assert_eq!(
            storing
                .clone()
                .took(Answer::Create(Ok(Entropy::TwentyFour([0; 32]))), NOW),
            storing
        );
    }

    #[test]
    fn backspace_takes_off_the_last_letter_and_with_none_does_nothing() {
        let word = tap(
            tap(Seed::Start(None), Button::Restore.into()),
            Button::TwelveWords.into(),
        );
        let zo = "zo"
            .chars()
            .filter_map(letter)
            .fold(word.clone(), |seed, letter| {
                tap(seed, Target::Letter(letter))
            });
        let backspace = Target::Key(Key::Backspace);
        let z = tap(zo, backspace);
        assert_eq!(typing(&z).map(|typing| typing.letters.as_str()), Some("z"));
        let empty = tap(z, backspace);
        assert_eq!(empty, word);
        assert_eq!(tap(empty, backspace), word);
    }

    /// Types the first live letter until words are offered, then takes the first of them.
    fn first_offered(seed: Seed) -> Seed {
        let typed = (0..LONGEST).fold(seed, |seed, _| {
            let next = match &seed {
                Seed::Word(typing) if matches!(typing.offer(), Offer::Count(_)) => {
                    let live = typing.live();
                    Letter::all().find(|&letter| live.contains(letter))
                }
                _ => None,
            };
            next.map_or(seed.clone(), |letter| tap(seed, Target::Letter(letter)))
        });
        tap(typed, Target::Offered(0))
    }

    #[test]
    fn the_last_words_candidates_follow_an_earlier_word_changed_on_review() {
        let review = restored(ZEROS_12, Button::TwelveWords);
        let changed = typed(tap(review.clone(), Target::Word(3)), "ability");
        assert_eq!(changed.bar(), Bar::One(Shown::Muted(Button::Import)));
        let pool = |seed: &Seed| typing(seed).map(|typing| typing.pool.clone());
        let before = tap(review, Target::Word(11));
        let after = tap(changed, Target::Word(11));
        assert_ne!(pool(&after), pool(&before));
        assert_eq!(first_offered(after).bar(), Bar::one(Button::Import));
    }

    #[test]
    fn a_muted_letter_takes_no_tap() {
        let zo = "zo".chars().filter_map(letter).fold(
            tap(
                tap(Seed::Start(None), Button::Restore.into()),
                Button::TwelveWords.into(),
            ),
            |seed, letter| tap(seed, Target::Letter(letter)),
        );
        let centre = |char| {
            keys()
                .find(|(target, _)| letter(char).is_some_and(|l| *target == Target::Letter(l)))
                .map(|(_, area)| area.center())
        };
        assert_eq!(centre('a').and_then(|point| zo.at(point)), None);
        assert_eq!(
            centre('o').and_then(|point| zo.at(point)),
            letter('o').map(Target::Letter)
        );
    }

    #[test]
    fn a_refused_acknowledgement_says_why_and_back_returns_to_the_backup() {
        let backup = Seed::Backup(Backup::new(Entropy::Twelve([0; 16])));
        let (storing, _) = backup.clone().tapped(Button::Written.into(), NOW);
        assert_eq!(
            storing.clone().took(Answer::Import(NoStore::Differs), NOW),
            storing
        );
        let failed = storing.took(Answer::Acknowledge(NoStore::Absent), NOW);
        assert_eq!(failed.bar(), Bar::one(Button::Back));
        assert_eq!(tap(failed, Button::Back.into()), backup);
    }

    #[test]
    fn an_import_unanswered_for_15_s_is_given_up_on() {
        let (storing, _) =
            restored(ZEROS_12, Button::TwelveWords).tapped(Button::Import.into(), NOW);
        let late = Time(NOW.0 + ANSWER_WITHIN);
        assert!(matches!(
            storing.ticked(late),
            Seed::Storing(Storing {
                state: Stored::Unanswered,
                ..
            })
        ));
    }

    #[test]
    fn every_key_and_offered_word_is_inside_the_screen_above_the_button_and_apart() {
        let areas: Vec<Rectangle> = keys()
            .map(|(_, area)| area)
            .chain((0..OFFERED).map(offered_area))
            .collect();
        let inside = |area: &Rectangle| {
            area.top_left.x >= MARGIN
                && area.top_left.x + area.size.width.cast_signed() <= WIDTH.cast_signed() - MARGIN
                && area.top_left.y >= NOTE + LINE_HEIGHT
                && area.top_left.y + area.size.height.cast_signed() <= crate::button::ABOVE
        };
        assert!(areas.iter().all(inside));
        assert!(areas.iter().enumerate().all(|(at, area)| {
            areas[at + 1..]
                .iter()
                .all(|other| area.intersection(other).is_zero_sized())
        }));
    }

    #[test]
    fn review_cached_validity_tracks_entropy_across_12_and_24_word_edits() {
        const ZEROS_24: &str = "abandon abandon abandon abandon abandon abandon abandon abandon \
                                abandon abandon abandon abandon abandon abandon abandon abandon \
                                abandon abandon abandon abandon abandon abandon abandon art";
        let check = |seed: &Seed, expected_valid: bool| {
            let Seed::Review(review) = seed else {
                panic!("expected Review, got {seed:?}");
            };
            assert_eq!(review.valid, expected_valid);
            assert_eq!(review.entropy().is_some(), expected_valid);
        };
        for (phrase, count_btn, fix_word) in [
            (ZEROS_12, Button::TwelveWords, "abandon"),
            (ZEROS_24, Button::TwentyFourWords, "abandon"),
        ] {
            let valid = restored(phrase, count_btn);
            check(&valid, true);
            let paged = tap(valid.clone(), Button::More.into());
            check(&paged, true);
            let broken = typed(tap(valid, Target::Word(3)), "ability");
            check(&broken, false);
            assert_eq!(broken.clone().tapped(Button::Import.into(), NOW).1, None);
            let fixed = typed(tap(broken, Target::Word(3)), fix_word);
            check(&fixed, true);
            assert!(fixed.tapped(Button::Import.into(), NOW).1.is_some());
        }
    }
}
