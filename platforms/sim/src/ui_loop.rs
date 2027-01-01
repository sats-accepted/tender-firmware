//! Specs 01 and 05: the simulator's UI loop, the board's passes over the real model, with its
//! frames published for a viewer and its restarts done in process.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tender_fw_remote::{Act, Ask, PanelState, Script};
use tender_fw_ui::{
    Answer, Battery, DiagnosticsContext, Frames, Model, Point, PowerTransition, Preferences,
    RateTable, Rendered, Report, Request, ScanText, ScreenPower, Step, SupportEmail, Time,
    TzOffset, chain, draw, render,
};

use crate::backend::{Backend, Clock, Node, Options, Output as Effect};
use crate::nvs::StateDir;
use crate::remote_sock::{Desk, FromRemote, FromUi, Output};

/// The most pointer transitions waiting, the oldest dropping off.
pub const POINTER_QUEUE_MAX: usize = 64;
/// The most controls waiting before a sender blocks.
pub const CONTROLS_MAX: usize = 64;
const POLL: Duration = Duration::from_millis(20);
const SLEEP_POLL: Duration = Duration::from_millis(50);
/// Longer than any screen's timeout, to sleep it at once.
const IDLE_LONG: Duration = Duration::from_secs(3_600);

/// What a viewer does to the simulated board. A `client` names one viewer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Control {
    Battery(Option<Battery>),
    Disconnect {
        client: u64,
    },
    /// The client's finger, `None` as it lifts.
    Pointer {
        client: u64,
        point: Option<Point>,
    },
    Reboot,
    /// A QR code's text shown to the camera, taken only by an open camera screen.
    Scan(ScanText),
    Sleep,
    Wake,
    /// Erase the simulated NVS and restart.
    Wipe,
}

/// The viewers' one finger, its moves coalesced, so that no tap is lost between two passes.
#[derive(Debug, Default)]
pub struct PointerQueue {
    queue: VecDeque<Option<Point>>,
    /// The client whose finger is down.
    owner: Option<u64>,
}

impl PointerQueue {
    /// Takes a transition of `client`, ignored while another client's finger is down.
    pub fn push(&mut self, client: u64, point: Option<Point>) {
        if self.owner.is_some_and(|owner| owner != client)
            || (self.owner.is_none() && point.is_none())
        {
            return;
        }
        self.owner = point.map(|_| client);
        if let (Some(Some(last)), Some(moved)) = (self.queue.back_mut(), point) {
            *last = moved;
        } else {
            if self.queue.len() == POINTER_QUEUE_MAX {
                self.queue.pop_front();
            }
            self.queue.push_back(point);
        }
    }

    /// Lifts the finger if `client` holds it.
    pub fn disconnect(&mut self, client: u64) {
        self.push(client, None);
    }

    pub fn pop(&mut self) -> Option<Option<Point>> {
        self.queue.pop_front()
    }
}

/// What a viewer shows beside the frame.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct SimStatus {
    pub network: String,
    /// Whether the node behind the screens is the real one.
    pub live: bool,
    pub asleep: bool,
    /// Whether a camera screen is open, and so takes a scan.
    pub camera: bool,
    /// Restarts since the simulator started.
    pub boot: u64,
    /// Each NVS key and its length in bytes, never a value.
    pub nvs: Vec<(String, usize)>,
}

#[derive(Debug)]
pub struct FrameSnapshot {
    /// From 1, one more for each snapshot.
    pub seq: u64,
    /// The panel's pixels row by row, little-endian RGB565.
    pub rgb565: Vec<u8>,
    pub status: SimStatus,
}

/// The latest frame, which a slow viewer reads late without holding up the loop.
#[derive(Debug, Default)]
pub struct FrameHub {
    latest: Mutex<Option<Arc<FrameSnapshot>>>,
    changed: Condvar,
}

impl FrameHub {
    pub fn publish(&self, rgb565: Vec<u8>, status: SimStatus) {
        let mut latest = self.latest.lock().unwrap_or_else(PoisonError::into_inner);
        let seq = latest.as_ref().map_or(0, |frame| frame.seq) + 1;
        *latest = Some(Arc::new(FrameSnapshot {
            seq,
            rgb565,
            status,
        }));
        self.changed.notify_all();
    }

    /// The latest frame after the `seen`th, waiting up to `timeout` for one.
    pub fn newer(&self, seen: u64, timeout: Duration) -> Option<Arc<FrameSnapshot>> {
        let latest = self.latest.lock().unwrap_or_else(PoisonError::into_inner);
        let (latest, _) = self
            .changed
            .wait_timeout_while(latest, timeout, |latest| {
                latest.as_ref().is_none_or(|frame| frame.seq <= seen)
            })
            .unwrap_or_else(PoisonError::into_inner);
        latest.clone().filter(|frame| frame.seq > seen)
    }
}

#[derive(Debug, thiserror::Error)]
#[error("the remote thread has stopped")]
pub struct Stopped;

/// Why a viewer's pasted scan changed nothing.
#[derive(Debug, thiserror::Error)]
enum Unpasted {
    #[error("ignoring a pasted scan, as no camera screen is open")]
    NoCamera,
}

/// The model after its camera reads `text`, as it takes a remote scan.
fn pasted(model: &Model, text: ScanText, now: Time) -> Result<(Model, Option<Request>), Unpasted> {
    if !model.is_camera_open() {
        return Err(Unpasted::NoCamera);
    }
    Ok(model.clone().scanned(text, now))
}

/// How a boot ends.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum End {
    Reboot,
    Wipe,
}

/// What the backend has published and the UI has not yet taken, as the board's slots hold it.
#[derive(Default)]
struct Published {
    answers: VecDeque<Answer>,
    backup_needed: Option<bool>,
    pin: Option<tender_fw_ui::PinStatus>,
    pin_mandatory: Option<bool>,
    preferences: Option<Preferences>,
    rates: Option<RateTable>,
    report: Option<Report>,
    sweep_configured: Option<bool>,
    time_zone: Option<TzOffset>,
}

pub struct UiLoop {
    pub state: Arc<StateDir>,
    pub options: Options,
    pub no_sleep: bool,
    pub support_email: Option<SupportEmail>,
    pub desk: Desk,
    pub output: Output,
    pub controls: Receiver<Control>,
    pub frames: Arc<FrameHub>,
}

/// One boot's state, all of which a restart drops.
struct Boot {
    began: Instant,
    backend: Backend,
    model: Model,
    shown: Option<Model>,
    published: Published,
    frames: Frames,
    power: ScreenPower,
    /// Whether the last pass ended on a camera screen.
    camera: bool,
    script: Script,
    pointer: PointerQueue,
    /// Where the finger is.
    finger: Option<Point>,
    battery: Option<Battery>,
    /// The script's command taken from the remote thread and not yet given to [`Script`].
    ask: Option<Ask>,
    /// The remote thread waits for one [`FromUi`].
    owed: bool,
    /// The remote thread was told to write this boot's end.
    handed_over: bool,
    end: Option<End>,
}

fn wall() -> Time {
    Time(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default(),
    )
}

impl Boot {
    fn new(ui: &UiLoop, node: Option<Node>, battery: Option<Battery>) -> Self {
        let began = Instant::now();
        let clock = Clock {
            mono: Duration::ZERO,
            wall: wall(),
        };
        let (backend, effects) = Backend::boot(Arc::clone(&ui.state), ui.options, node, clock);
        let mut model = Model::new(
            Some(ui.options.network),
            Report::Starting(Step::Wifi),
            clock.wall,
        );
        model.set_device_info(ui.options.fused, ui.support_email.clone());
        let mut boot = Self {
            began,
            backend,
            model,
            shown: None,
            published: Published::default(),
            frames: Frames::default(),
            power: ScreenPower::new(Duration::ZERO),
            camera: false,
            script: Script::default(),
            pointer: PointerQueue::default(),
            finger: None,
            battery,
            ask: None,
            owed: false,
            handed_over: false,
            end: None,
        };
        boot.publish(effects);
        boot
    }

    fn clock(&self) -> Clock {
        Clock {
            mono: self.began.elapsed(),
            wall: wall(),
        }
    }

    fn publish(&mut self, effects: Vec<Effect>) {
        let published = &mut self.published;
        for effect in effects {
            match effect {
                Effect::Answer(answer) => published.answers.push_back(answer),
                Effect::BackupNeeded(needed) => published.backup_needed = Some(needed),
                Effect::PinMandatory(mandatory) => published.pin_mandatory = Some(mandatory),
                Effect::PinStatus(status) => published.pin = Some(status),
                Effect::Preferences(preferences) => published.preferences = Some(preferences),
                Effect::Rates(rates) => published.rates = Some(rates),
                Effect::Reboot => {
                    self.end.get_or_insert(End::Reboot);
                }
                Effect::Report(report) => published.report = Some(report),
                Effect::SweepConfigured(configured) => {
                    published.sweep_configured = Some(configured);
                }
                Effect::TimeZone(offset) => published.time_zone = Some(offset),
            }
        }
    }

    fn ask_backend(&mut self, request: Option<Request>, clock: Clock) {
        if let Some(request) = request {
            let effects = self.backend.request(request, clock);
            self.publish(effects);
        }
    }

    /// Takes what was published, the report first, as the board does.
    fn take_published(&mut self, clock: Clock) {
        if let Some(report) = self.published.report.take() {
            self.model = self.model.clone().reported(report, clock.wall);
        }
        if let Some(mandatory) = self.published.pin_mandatory.take() {
            self.model.set_pin_mandatory(mandatory);
        }
        if let Some(status) = self.published.pin.take() {
            self.model.pin_status(status, clock.mono);
        }
        if let Some(needed) = self.published.backup_needed.take() {
            self.model.set_backup_needed(needed);
        }
        if let Some(preferences) = self.published.preferences.take() {
            self.model.set_preferences(preferences);
        }
        if let Some(rates) = self.published.rates.take() {
            self.model.set_rates(rates);
        }
        if let Some(offset) = self.published.time_zone.take() {
            self.model.set_time_zone(offset);
        }
        if let Some(configured) = self.published.sweep_configured.take() {
            self.model.set_sweep_configured(configured);
        }
        for answer in std::mem::take(&mut self.published.answers) {
            let (model, request) = self.model.clone().answered(answer, clock.wall);
            self.model = model;
            self.ask_backend(request, clock);
        }
    }

    fn paste(&mut self, text: ScanText, clock: Clock) -> PowerTransition {
        match pasted(&self.model, text, clock.wall) {
            Ok((model, request)) => {
                self.model = model;
                self.ask_backend(request, clock);
                self.model.note_activity(clock.mono);
                self.power.note_activity(clock.mono)
            }
            Err(error) => {
                log::warn!("{}", chain(&error));
                PowerTransition::Unchanged
            }
        }
    }

    /// Takes the viewers' controls, and says whether one woke or slept the screen.
    fn take_controls(&mut self, controls: &Receiver<Control>, clock: Clock) -> PowerTransition {
        let at = clock.mono;
        // Bounded, so a viewer that sends without pause cannot hold up the pass.
        controls.try_iter().take(CONTROLS_MAX).fold(
            PowerTransition::Unchanged,
            |transition, control| {
                let next = match control {
                    Control::Battery(battery) => {
                        self.battery = battery;
                        PowerTransition::Unchanged
                    }
                    Control::Disconnect { client } => {
                        self.pointer.disconnect(client);
                        PowerTransition::Unchanged
                    }
                    Control::Pointer { client, point } => {
                        self.pointer.push(client, point);
                        PowerTransition::Unchanged
                    }
                    Control::Reboot => {
                        self.end.get_or_insert(End::Reboot);
                        PowerTransition::Unchanged
                    }
                    Control::Scan(text) => self.paste(text, clock),
                    Control::Sleep => {
                        let transition = self.power.observe(&self.model, true, at + IDLE_LONG);
                        if !self.power.is_asleep() {
                            // Keep a non-sleepable screen from pushing `last_active` into the future.
                            self.power.note_activity(at);
                        }
                        transition
                    }
                    Control::Wake => {
                        self.model.note_activity(at);
                        self.power.note_activity(at)
                    }
                    Control::Wipe => {
                        self.end = Some(End::Wipe);
                        PowerTransition::Unchanged
                    }
                };
                transition.then(next)
            },
        )
    }

    /// Takes the remote thread's next request, if it has one.
    fn take_remote(&mut self, desk: &Desk) -> Result<(), Stopped> {
        if self.owed {
            return Ok(());
        }
        match desk.asks.try_recv() {
            Ok(FromRemote::Ask(ask)) => {
                self.ask = Some(ask);
                self.owed = true;
            }
            Ok(FromRemote::Reset) => {
                self.owed = true;
                self.end.get_or_insert(End::Reboot);
            }
            Err(TryRecvError::Disconnected) => return Err(Stopped),
            Err(TryRecvError::Empty) => {}
        }
        Ok(())
    }

    /// The finger's and the script's sample of this pass, and what it did to the screen.
    fn hands(&mut self, clock: Clock) -> PowerTransition {
        if let Some(next) = self.pointer.pop() {
            self.finger = next;
        }
        let step = self.power.touch_input(self.finger, clock.mono);
        let panel = if step.swallowed {
            PanelState::Swallowing
        } else if self.power.is_asleep() {
            PanelState::Asleep
        } else {
            PanelState::Awake
        };
        let ask = &mut self.ask;
        let sampled = self
            .script
            .sampled(&self.model, Ok(self.finger), panel, || ask.take());
        if sampled.activity || self.finger.is_some() {
            self.model.note_activity(clock.mono);
        }
        let transition = if sampled.activity {
            step.transition.then(self.power.note_activity(clock.mono))
        } else {
            step.transition
        };
        let (model, request) = match sampled.act {
            None => return transition,
            Some(Act::Scanned(text)) => self.model.clone().scanned(text, clock.wall),
            Some(Act::Tapped(target)) => {
                self.model
                    .clone()
                    .tapped_with(target, clock.wall, || DiagnosticsContext {
                        heap: None,
                        uptime_secs: u32::try_from(clock.mono.as_secs()).unwrap_or(u32::MAX),
                    })
            }
        };
        self.model = model;
        self.ask_backend(request, clock);
        transition
    }

    /// One pass of the board's UI loop; true if a viewer has a new frame to see.
    fn pass(&mut self, ui: &UiLoop) -> Result<bool, Stopped> {
        let clock = self.clock();
        let controlled = self.take_controls(&ui.controls, clock);
        self.take_remote(&ui.desk)?;
        let effects = self.backend.poll(clock);
        self.publish(effects);
        self.take_published(clock);
        self.model.set_battery(self.battery);
        let input = controlled.then(self.hands(clock));
        self.model = self.model.clone().ticked(clock.wall);
        self.model.tick_mono(clock.mono);
        // Not `can_sleep`, which would also wake a screen a viewer put to sleep.
        if ui.no_sleep && !self.power.is_asleep() {
            self.power.note_activity(clock.mono);
        }
        let can_sleep = !self.script.pressing();
        let transition = input.then(self.power.observe(&self.model, can_sleep, clock.mono));
        match transition {
            PowerTransition::Slept => {
                log::info!("screen asleep");
                self.model.lock_now();
            }
            PowerTransition::Unchanged => {}
            PowerTransition::Woke => {
                log::info!("screen awake");
                self.frames.invalidate();
                self.shown = None;
            }
        }
        self.backend.set_holds_sweeps(self.model.holds_sweeps());
        let mut redrawn = transition != PowerTransition::Unchanged;
        if self.power.is_asleep() {
            if self.script.shot_pending() {
                draw(&self.model, self.frames.drawn());
                self.reply(&ui.desk, true);
            } else {
                self.reply(&ui.desk, false);
            }
        } else {
            if let Rendered::Redrawn(_) = render(
                &mut self.frames,
                self.shown.as_ref(),
                &self.model,
                false,
                |_| false,
            ) {
                self.shown = Some(self.model.clone());
                redrawn = true;
            }
            self.reply(&ui.desk, false);
        }
        let camera = self.model.is_camera_open();
        if std::mem::replace(&mut self.camera, camera) && !camera {
            // The board's line as its camera thread ends, which the regtest driver waits for.
            log::info!("camera thread exiting");
        }
        Ok(redrawn)
    }

    /// Sends the answer due at the end of this pass, ahead of any restart.
    fn reply(&mut self, desk: &Desk, from_drawn: bool) {
        let shown = match &self.shown {
            Some(shown) if !self.power.is_asleep() => shown,
            _ => &self.model,
        };
        let frame = if from_drawn {
            self.frames.drawn()
        } else {
            self.frames.sent()
        };
        if let Some(answer) = self.script.passed(shown, frame) {
            self.send(
                desk,
                FromUi::Answer {
                    answer,
                    then_reboot: self.end.is_some(),
                },
            );
        }
    }

    fn send(&mut self, desk: &Desk, message: FromUi) {
        self.handed_over = matches!(
            message,
            FromUi::Answer {
                then_reboot: true,
                ..
            } | FromUi::Rebooted
        );
        // Before the send, or the remote thread stages its next line in the boot that is ending.
        if self.handed_over {
            desk.boot.fetch_add(1, Ordering::Release);
        }
        // One is owed at a time, so the channel has room; it fails only with the thread gone,
        // which the next pass finds.
        desk.answers.try_send(message).ok();
        self.owed = false;
    }

    /// Ends the boot, the banner following whatever reply is still owed.
    fn restart(mut self, ui: &UiLoop) -> (Node, Option<Battery>) {
        if !self.handed_over {
            if self.owed || ui.desk.asks.try_recv().is_ok() {
                self.send(&ui.desk, FromUi::Rebooted);
            } else {
                ui.desk.boot.fetch_add(1, Ordering::Release);
                ui.output.banner(None);
            }
        }
        self.backend.set_holds_sweeps(false);
        let mut node = self.backend.into_node();
        node.clear_in_flight();
        (node, self.battery)
    }
}

impl UiLoop {
    fn snapshot(&self, boot: &Boot, count: u64) {
        let rgb565 = boot
            .frames
            .sent()
            .raw_pixels()
            .iter()
            .flat_map(|pixel| pixel.to_le_bytes())
            .collect();
        let nvs = self.state.list_keys().unwrap_or_else(|error| {
            log::warn!("{}", chain(&error));
            Vec::new()
        });
        self.frames.publish(
            rgb565,
            SimStatus {
                network: self.options.network.to_string(),
                live: boot.backend.is_live(),
                asleep: boot.power.is_asleep(),
                camera: boot.model.is_camera_open(),
                boot: count,
                nvs,
            },
        );
    }

    /// One wait and pass, its frame published if it changed.
    fn turn(&self, boot: &mut Boot, count: u64) -> Result<(), Stopped> {
        std::thread::sleep(if boot.power.is_asleep() {
            SLEEP_POLL
        } else {
            POLL
        });
        if boot.pass(self)? {
            self.snapshot(boot, count);
        }
        Ok(())
    }

    /// Boots and runs the UI until the boot ends, calling `passed` after each pass, and leaves the
    /// restart to the caller.
    pub fn run_boot(&self, node: Option<Node>, mut passed: impl FnMut()) -> Result<(), Stopped> {
        let mut boot = Boot::new(self, node, None);
        while boot.end.is_none() {
            self.turn(&mut boot, 0)?;
            passed();
        }
        Ok(())
    }

    /// Boots and runs the UI, restarting it in process, until the remote thread stops.
    pub fn run(self) -> Result<Infallible, Stopped> {
        let mut boot = Boot::new(&self, None, None);
        let mut count = 0;
        loop {
            self.turn(&mut boot, count)?;
            let Some(end) = boot.end else {
                continue;
            };
            let (node, battery) = boot.restart(&self);
            let node = match end {
                End::Reboot => Some(node),
                End::Wipe => {
                    if let Err(error) = self.state.wipe_all() {
                        log::error!("{}", chain(&error));
                    }
                    None
                }
            };
            count += 1;
            boot = Boot::new(&self, node, battery);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{self, SyncSender};

    use tender_fw_pin::Iterations;
    use tender_fw_seed::{Backup, Entropy, Stored};
    use tender_fw_ui::DeviceMode;
    use tender_fw_wifi::{Credentials, Stored as Wifi};

    use super::*;
    use crate::logs;
    use crate::nvs::tests::Scratch;

    const A: Point = Point::new(1, 1);
    const B: Point = Point::new(2, 2);

    fn drained(queue: &mut PointerQueue) -> Vec<Option<Point>> {
        std::iter::from_fn(|| queue.pop()).collect()
    }

    #[test]
    fn moves_coalesce_and_a_tap_is_kept() {
        let mut queue = PointerQueue::default();
        for point in [Some(A), Some(B), None, Some(A), None] {
            queue.push(1, point);
        }
        assert_eq!(drained(&mut queue), [Some(B), None, Some(A), None]);
    }

    #[test]
    fn only_the_owner_moves_or_lifts_the_finger() {
        let mut queue = PointerQueue::default();
        queue.push(1, Some(A));
        queue.push(2, Some(B));
        queue.push(2, None);
        queue.disconnect(2);
        assert_eq!(drained(&mut queue), [Some(A)]);
        queue.disconnect(1);
        queue.disconnect(1);
        assert_eq!(drained(&mut queue), [None]);
    }

    #[test]
    fn a_full_queue_drops_the_oldest_and_keeps_the_last_release() {
        let mut queue = PointerQueue::default();
        for _ in 0..POINTER_QUEUE_MAX {
            queue.push(1, Some(A));
            queue.push(1, None);
        }
        let drained = drained(&mut queue);
        assert_eq!(drained.len(), POINTER_QUEUE_MAX);
        assert_eq!(drained.last(), Some(&None));
    }

    #[test]
    fn a_pasted_scan_reaches_only_an_open_camera() {
        let now = Time(Duration::from_hours(500_000));
        let networks = Model::new(
            Some(tender_fw_ui::Network::Regtest),
            Report::Starting(Step::Wifi),
            now,
        )
        .reported(
            Report::Setup {
                back: false,
                filled: None,
                scan: Err(tender_fw_ui::NoScan::Locked),
            },
            now,
        );
        let qr = || ScanText::new("WIFI:T:WPA;S:ShopWifi;P:correct horse;;").unwrap();
        assert!(matches!(
            pasted(&networks, qr(), now),
            Err(Unpasted::NoCamera)
        ));

        let (camera, _) = networks.tapped(tender_fw_ui::Button::ScanQr, now);
        assert!(camera.is_camera_open());
        let (read, request) = pasted(&camera, qr(), now).unwrap();
        assert!(!read.is_camera_open());
        assert_eq!(request, None);
    }

    /// A board on its running screen, and the ends its viewer holds.
    fn running_board() -> (Scratch, UiLoop, Boot, SyncSender<Control>) {
        let scratch = Scratch::new();
        let state = Arc::new(scratch.open());
        state
            .write("mode", &[u8::from(DeviceMode::Personal)])
            .unwrap();
        let seed = Stored {
            backup: Backup::Acknowledged,
            entropy: Entropy::Twelve([0; 16]),
        };
        state.write("seed0", &Vec::from(&seed)).unwrap();
        let credentials = Credentials {
            ssid: "shop".parse().unwrap(),
            password: "correct horse".parse().unwrap(),
        };
        let wifi = Wifi::joined(None, credentials);
        state.write("wifi", &Vec::from(&wifi)).unwrap();
        let (to_board, controls) = mpsc::sync_channel(CONTROLS_MAX);
        let ui = UiLoop {
            state,
            options: Options {
                fused: false,
                network: tender_fw_ui::Network::Regtest,
                iterations: Iterations::default(),
                settle_after: Duration::from_secs(3),
            },
            no_sleep: false,
            support_email: None,
            desk: Desk {
                asks: mpsc::sync_channel(1).1,
                answers: mpsc::sync_channel(1).0,
                boot: Arc::default(),
                written: mpsc::sync_channel(1).1,
            },
            output: Output::default(),
            controls,
            frames: Arc::default(),
        };
        // A closed channel of asks reads as the remote thread having stopped.
        let mut boot = Boot::new(&ui, None, None);
        boot.owed = true;
        (scratch, ui, boot, to_board)
    }

    #[test]
    fn a_screen_logs_as_it_sleeps_and_wakes() {
        logs::capture();
        let (_scratch, ui, mut boot, controls) = running_board();
        boot.pass(&ui).unwrap();
        logs::take();
        controls.send(Control::Sleep).unwrap();
        boot.pass(&ui).unwrap();
        assert_eq!(logs::take(), ["screen asleep"]);
        controls.send(Control::Wake).unwrap();
        boot.pass(&ui).unwrap();
        assert_eq!(logs::take(), ["screen awake"]);
    }

    #[test]
    fn leaving_the_camera_screen_logs_it_once_and_never_the_scan() {
        logs::capture();
        let (_scratch, ui, mut boot, controls) = running_board();
        let now = wall();
        boot.model = Model::new(
            Some(tender_fw_ui::Network::Regtest),
            Report::Starting(Step::Wifi),
            now,
        )
        .reported(
            Report::Setup {
                back: false,
                filled: None,
                scan: Err(tender_fw_ui::NoScan::Locked),
            },
            now,
        )
        .tapped(tender_fw_ui::Button::ScanQr, now)
        .0;
        boot.published = Published::default();
        boot.pass(&ui).unwrap();
        logs::take();
        let qr = ScanText::new("WIFI:T:WPA;S:ShopWifi;P:correct horse;;").unwrap();
        controls.send(Control::Scan(qr)).unwrap();
        boot.pass(&ui).unwrap();
        boot.pass(&ui).unwrap();
        assert_eq!(logs::take(), ["camera thread exiting"]);
    }

    #[test]
    fn a_viewer_gets_each_newer_frame_once() {
        let hub = FrameHub::default();
        let status = SimStatus {
            network: "regtest".to_owned(),
            live: false,
            asleep: false,
            camera: false,
            boot: 0,
            nvs: Vec::new(),
        };
        assert!(hub.newer(0, Duration::ZERO).is_none());
        hub.publish(vec![1], status.clone());
        hub.publish(vec![2], status);
        let frame = hub.newer(0, Duration::ZERO).unwrap();
        assert_eq!((frame.seq, frame.rgb565.clone()), (2, vec![2]));
        assert!(hub.newer(2, Duration::ZERO).is_none());
    }
}
