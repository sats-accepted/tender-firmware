//! Specs 00, 01 and 05: the simulator's live node, the shared runtime on this host.

use std::convert::Infallible;
use std::ffi::{CStr, OsString};
use std::fmt;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use tender_fw_boot::sweep::SweepTarget;
use tender_fw_boot::sweep_loop::{SweepControl, SweepPolicy};
use tender_fw_config::{Config as Endpoints, ConfigError};
use tender_fw_runtime::asks::{self, Asker};
use tender_fw_runtime::config::{LoadedConfig, ParseError};
use tender_fw_runtime::host::{RuntimeHost, UiBridge};
use tender_fw_runtime::node::{self, NodeAsk, ProvisionError};
use tender_fw_runtime::start_mode::{
    self, DeviceIdError, StartModeError, request_new_store, request_takeover, settle_new_store,
};
use tender_fw_runtime::sweep::{PendingSweep, SweepInput};
use tender_fw_seed::Entropy;
use tender_fw_ui::{Answer, Halt, Network, ROOM, Recovery, Report, Unsent, chain};
use tender_node::VssLeaseLost;

use crate::backend::Node;
use crate::child::{self, ChildError};
use crate::freshness::FileFreshnessCell;
use crate::nvs::{NvsError, StateDir};

#[derive(Debug, thiserror::Error)]
pub enum EnvError {
    #[error("validating the TENDER_FW_* endpoints")]
    Invalid(#[source] ConfigError),
    #[error("{var} is not set")]
    Missing { var: &'static str },
    #[error("{var} is not UTF-8")]
    NotUnicode { var: &'static str },
    #[error("parsing the TENDER_FW_* endpoints")]
    Parse(#[source] ParseError),
}

/// The node's configuration, its endpoints read through `var`.
pub fn load(
    network: Network,
    var: impl Fn(&str) -> Option<OsString>,
) -> Result<LoadedConfig, EnvError> {
    let read = |name: &'static str| {
        var(name)
            .ok_or(EnvError::Missing { var: name })?
            .into_string()
            .map_err(|_| EnvError::NotUnicode { var: name })
    };
    let vss_url = read("TENDER_FW_VSS_URL")?;
    let esplora_url = read("TENDER_FW_ESPLORA_URL")?;
    let rgs_url = read("TENDER_FW_RGS_URL")?;
    let lsp_node_id = read("TENDER_FW_LSP_NODE_ID")?;
    let lsp_address = read("TENDER_FW_LSP_ADDRESS")?;
    let network = match network {
        Network::Mutinynet => tender_fw_config::Network::Mutinynet,
        Network::Regtest => tender_fw_config::Network::Regtest,
    };
    let endpoints = Endpoints::new(
        network,
        tender_fw_config::Endpoints {
            vss_url: &vss_url,
            esplora_url: &esplora_url,
            rgs_url: &rgs_url,
            lsp_node_id: &lsp_node_id,
            lsp_address: &lsp_address,
        },
    )
    .map_err(EnvError::Invalid)?;
    LoadedConfig::try_from(&endpoints).map_err(EnvError::Parse)
}

/// The host's side of the node.
#[derive(Clone, Copy, Debug)]
pub struct SimHost;

impl RuntimeHost for SimHost {
    type Error = Infallible;
    type Eventfs = ();
    const WORKER_STACK: usize = 2 * 1024 * 1024;

    fn current_task(&self) -> Option<usize> {
        None
    }

    fn fill_random(&self, bytes: &mut [u8]) {
        if let Err(error) = getrandom::fill(bytes) {
            // The caller cannot be told, and must not go on with bytes that are not random.
            log::error!("drawing {} random bytes: {error}", bytes.len());
            std::process::abort();
        }
    }

    fn log_telemetry(&self) {}

    fn mount_eventfs(&self, _descriptors: usize) -> Result<(), Infallible> {
        Ok(())
    }

    // Returning would panic only the store's tokio task, so end the process as the board resets.
    fn on_lease_lost(&self, lost: VssLeaseLost) {
        log::error!("VSS lease lost at epoch {}: resetting", lost.lease_epoch);
        std::process::abort();
    }

    fn on_worker_stop(&self) {}

    fn on_worker_unpark(&self) {}

    fn share_core_with_idle(&self) {}

    fn spawn_threads_in_psram(&self, _name: &'static CStr) -> Result<(), Infallible> {
        Ok(())
    }
}

/// The node's way to the UI loop, which drains it each pass.
#[derive(Clone, Debug)]
struct SimUi {
    answers: SyncSender<Answer>,
    /// The latest report not yet taken, as the board's slot holds it.
    report: Arc<Mutex<Option<Report>>>,
}

impl SimUi {
    fn new() -> (Self, Receiver<Answer>) {
        let (answers, answered) = mpsc::sync_channel(ROOM);
        let ui = Self {
            answers,
            report: Arc::default(),
        };
        (ui, answered)
    }

    fn take_report(&self) -> Option<Report> {
        self.report
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
}

impl UiBridge for SimUi {
    fn answer(&self, answer: Answer) -> Result<(), Unsent> {
        self.answers.try_send(answer).map_err(|error| match error {
            TrySendError::Disconnected(_) => Unsent::Closed,
            TrySendError::Full(_) => Unsent::Full,
        })
    }

    fn report(&self, report: Report) {
        *self.report.lock().unwrap_or_else(PoisonError::into_inner) = Some(report);
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum StartError {
    #[error("getting this board's device ID")]
    DeviceId(#[source] DeviceIdError<NvsError, getrandom::Error>),
    #[error("provisioning the node from its seed and configuration")]
    Provision(#[source] ProvisionError),
    #[error("starting the node's thread")]
    Spawn(#[source] io::Error),
    #[error("reading how to take the VSS store's lease")]
    StartMode(#[source] StartModeError<NvsError>),
}

impl StartError {
    pub(crate) const fn diagnostic_code(&self) -> tender_fw_ui::DiagnosticCode {
        match self {
            Self::DeviceId(_) | Self::StartMode(_) => tender_fw_ui::DiagnosticCode::HaltFreshness,
            Self::Provision(_) => tender_fw_ui::DiagnosticCode::HaltSeed,
            Self::Spawn(_) => tender_fw_ui::DiagnosticCode::HaltNodeStart,
        }
    }

    pub(crate) const fn halted_on(&self) -> Halt {
        match self {
            Self::DeviceId(_) | Self::StartMode(_) => Halt::Freshness,
            Self::Provision(_) => Halt::Seed,
            Self::Spawn(_) => Halt::Other,
        }
    }
}

/// A board's node: its configuration, its state directory and, once started, its thread.
pub struct LiveNode {
    config: LoadedConfig,
    forward: Option<Asker<NodeAsk>>,
    holds_sweeps: Arc<AtomicBool>,
    pending_sweep: Arc<PendingSweep>,
    state: Arc<StateDir>,
    sweep_control: Arc<SweepControl>,
    ui: SimUi,
    answered: Receiver<Answer>,
    /// Once set, by the node, its answers are dropped.
    fail_stopped: Arc<AtomicBool>,
    /// Set when `node::run` ends with `RunEnd::StartTimedOut`, so `Backend::heard` restarts.
    timed_out: Arc<AtomicBool>,
    /// What the shown halt is on, which alone says which recovery a request may ask for.
    pub(crate) halted_on: Option<Halt>,
}

impl fmt::Debug for LiveNode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LiveNode")
            .field("halted_on", &self.halted_on)
            .finish_non_exhaustive()
    }
}

impl LiveNode {
    fn new(state: Arc<StateDir>, config: LoadedConfig) -> Self {
        let (ui, answered) = SimUi::new();
        Self {
            config,
            forward: None,
            holds_sweeps: Arc::new(AtomicBool::new(false)),
            pending_sweep: Arc::new(PendingSweep::default()),
            state,
            sweep_control: Arc::new(SweepControl::new(None)),
            ui,
            answered,
            fail_stopped: Arc::default(),
            timed_out: Arc::default(),
            halted_on: None,
        }
    }

    /// `StoreIdentity` for `entropy` under this node's config.
    pub(crate) fn wallet_id(
        &self,
        entropy: &Entropy,
    ) -> Result<tender_fw_boot::sweep::SweepWalletId, node::ProvisionError> {
        node::store_identity(entropy, &self.config)
            .map(|id| tender_fw_boot::sweep::SweepWalletId(id.to_bytes()))
    }

    /// Publishes `policy` to the live node and wakes its serve loop without using a `NodeAsk` slot.
    pub(crate) fn publish_sweep_policy(&self, policy: SweepPolicy) -> (u64, bool) {
        let result = self.sweep_control.publish_policy(policy);
        self.wake();
        result
    }

    pub(crate) fn set_holds_sweeps(&self, held: bool) {
        self.holds_sweeps.store(held, Ordering::Release);
    }

    pub(crate) fn sweep_control(&self) -> &SweepControl {
        &self.sweep_control
    }

    pub(crate) fn pending_sweep(&self) -> &PendingSweep {
        &self.pending_sweep
    }

    pub(crate) fn wake(&self) {
        if let Some(forward) = &self.forward {
            forward.wake();
        }
    }

    pub(crate) fn request_manual_sweep(&self) -> bool {
        let triggered = self.sweep_control.request_manual_sweep();
        if triggered {
            self.wake();
        }
        triggered
    }

    /// Runs the node of the seed of `entropy` on a thread of its own, using up a takeover request.
    pub(crate) fn start(
        &mut self,
        state: &StateDir,
        entropy: &Entropy,
        initial_sweep: Option<SweepTarget>,
    ) -> Result<(), StartError> {
        let device_id = start_mode::device_id(state, || {
            let mut id = [0; tender_fw_boot::freshness::IDENTITY_LEN];
            getrandom::fill(&mut id).map(|()| id)
        })
        .map_err(StartError::DeviceId)?;
        let cell = FileFreshnessCell::spawn(Arc::clone(&self.state)).map_err(StartError::Spawn)?;
        let lease = node::Lease {
            cell: Arc::new(cell.clone()),
            device_id,
        };
        let provision =
            node::Provision::new(entropy, &self.config, lease).map_err(StartError::Provision)?;
        let identity = provision.identity();
        settle_new_store(state, &identity, || cell.is_seeded(&identity))
            .map_err(StartError::StartMode)?;
        let start_mode = start_mode::start_mode(state, &identity, || cell.is_seeded(&identity))
            .map_err(StartError::StartMode)?;
        let ready = node::Ready {
            provision,
            start_mode,
        };
        let (forward, asks) = asks::line();
        self.pending_sweep.clear();
        self.holds_sweeps.store(false, Ordering::Release);
        self.sweep_control = Arc::new(SweepControl::new(initial_sweep));
        let sweep_input = SweepInput {
            control: Arc::clone(&self.sweep_control),
            holds_sweeps: Arc::clone(&self.holds_sweeps),
            pending: Arc::clone(&self.pending_sweep),
        };
        let ui = self.ui.clone();
        let fail_stop =
            node::FailStopCell::new(Arc::new(Condvar::new()), Arc::clone(&self.fail_stopped));
        let timed_out = Arc::clone(&self.timed_out);
        std::thread::Builder::new()
            .name("node".to_owned())
            .stack_size(SimHost::WORKER_STACK)
            .spawn(move || {
                let ended = node::run(
                    ready,
                    &SimHost,
                    &ui,
                    &asks,
                    &AtomicBool::new(false),
                    &AtomicBool::new(false),
                    node::Hooks {
                        fail_stop,
                        halted: || false,
                        halting: |error| {
                            let on = node::halted_on(&error);
                            let code = node::diagnostic_code(&error);
                            let error = chain(&error);
                            log::error!("halted: {error}");
                            ui.report(Report::Halted { code, error, on });
                        },
                        started: || true,
                        sweep: sweep_input,
                    },
                );
                if matches!(ended, node::RunEnd::StartTimedOut) {
                    timed_out.store(true, Ordering::Release);
                }
            })
            .map_err(StartError::Spawn)?;
        self.forward = Some(forward);
        Ok(())
    }

    /// Hands `ask` to the node, or gives the answer `refused` makes of why it could not.
    pub(crate) fn ask(
        &self,
        ask: NodeAsk,
        refused: impl FnOnce(Unsent) -> Answer,
    ) -> Option<Answer> {
        self.forward
            .as_ref()
            .ok_or(Unsent::Closed)
            .and_then(|forward| forward.ask(ask))
            .err()
            .map(refused)
            .filter(|answer| !self.suppressed(answer))
    }

    fn suppressed(&self, answer: &Answer) -> bool {
        self.fail_stopped.load(Ordering::Acquire) && answer.is_node_owned()
    }

    /// Whether `node::run` ended with [`node::RunEnd::StartTimedOut`], clearing the latch.
    pub(crate) fn take_timed_out(&self) -> bool {
        self.timed_out.swap(false, Ordering::AcqRel)
    }

    pub(crate) fn is_fail_stopped(&self) -> bool {
        self.fail_stopped.load(Ordering::Acquire)
    }

    /// What the node has published since the last call.
    pub(crate) fn published(&self) -> (Option<Report>, Vec<Answer>) {
        let report = self.ui.take_report();
        // Each answer is received before the latch is read, so the queue always drains.
        let answers = self
            .answered
            .try_iter()
            .take(ROOM)
            .filter(|answer| !self.suppressed(answer))
            .collect();
        (report, answers)
    }

    /// Records that the store of a wallet about to be stored may be initialised.
    pub(crate) fn new_store(&self, state: &StateDir, entropy: &Entropy) -> Result<(), String> {
        let identity =
            node::store_identity(entropy, &self.config).map_err(|error| chain(&error))?;
        request_new_store(state, &identity).map_err(|error| chain(&error))
    }

    /// The identity of the seed's store and what a confirmed `recovery` asks of the next start.
    pub(crate) fn recover(
        &self,
        state: &StateDir,
        entropy: &Entropy,
        recovery: Recovery,
    ) -> Result<(), tender_fw_ui::NoRecovery> {
        let identity = node::store_identity(entropy, &self.config).map_err(|error| {
            tender_fw_ui::NoRecovery::Identity {
                reason: chain(&error),
            }
        })?;
        match recovery {
            Recovery::ForceTakeover { lease_epoch } => {
                request_takeover(state, &identity, lease_epoch)
            }
            Recovery::StartFresh => request_new_store(state, &identity),
        }
        .map_err(|error| tender_fw_ui::NoRecovery::Write {
            reason: chain(&error),
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LiveError {
    #[error(transparent)]
    Child(#[from] ChildError),
    #[error("loading the node's configuration")]
    Env(#[source] EnvError),
}

/// Serves as [`child::run`] does, with the board's node the real one.
pub fn run_child(config: &crate::Config) -> Result<Infallible, LiveError> {
    let loaded = load(config.network, |name| std::env::var_os(name)).map_err(LiveError::Env)?;
    child::serve(config, |state| {
        Some(Node::Live(Box::new(LiveNode::new(
            Arc::clone(state),
            loaded,
        ))))
    })
    .map_err(LiveError::Child)
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU64;
    use std::time::Duration;

    use tender_fw_pin::{Iterations, MARKER, Salt, StoredPin};
    use tender_fw_seed::words::Count;
    use tender_fw_seed::{Backup, Stored};
    use tender_fw_ui::{DeviceMode, NoAddress, NoJoin, NoRecovery, Pin, PinEpoch, Request, Time};

    use super::*;
    use crate::backend::{Backend, Clock, Options, Output};
    use crate::nvs::tests::Scratch;

    const CLOCK: Clock = Clock {
        mono: Duration::ZERO,
        wall: Time(Duration::from_hours(500_000)),
    };
    const NODE_ID: &str = "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";

    fn value(name: &str) -> OsString {
        OsString::from(match name {
            "TENDER_FW_LSP_ADDRESS" => "127.0.0.1:9735",
            "TENDER_FW_LSP_NODE_ID" => NODE_ID,
            _ => "http://127.0.0.1:3000",
        })
    }

    #[test]
    fn five_variables_make_a_configuration() {
        let loaded = load(Network::Regtest, |name| Some(value(name))).unwrap();
        assert_eq!(loaded.network, tender_fw_config::Network::Regtest);
    }

    #[test]
    fn a_missing_or_invalid_variable_is_named() {
        let without = |name: &str| (name != "TENDER_FW_RGS_URL").then(|| value(name));
        assert!(matches!(
            load(Network::Regtest, without),
            Err(EnvError::Missing {
                var: "TENDER_FW_RGS_URL"
            })
        ));
        let bad = |name: &str| match name {
            "TENDER_FW_ESPLORA_URL" => Some(OsString::from("ftp://h")),
            _ => Some(value(name)),
        };
        assert!(matches!(
            load(Network::Regtest, bad),
            Err(EnvError::Invalid(ConfigError::EsploraUrl(_)))
        ));
        let off_curve = |name: &str| match name {
            "TENDER_FW_LSP_NODE_ID" => Some(OsString::from(format!("02{}", "f".repeat(64)))),
            _ => Some(value(name)),
        };
        assert!(matches!(
            load(Network::Regtest, off_curve),
            Err(EnvError::Parse(ParseError::LspNodeId(_)))
        ));
    }

    fn write_seed(state: &StateDir, entropy: &Entropy) {
        let stored = Stored {
            backup: Backup::Acknowledged,
            entropy: entropy.clone(),
        };
        state.write("seed0", &Vec::from(&stored)).unwrap();
    }

    /// A live board's boot on `scratch`, which holds `seed`, and no network to start a node on.
    fn board(scratch: &Scratch, seed: Option<&Entropy>) -> (Backend, Arc<StateDir>, SimUi) {
        let state = Arc::new(scratch.open());
        if let Some(entropy) = seed {
            write_seed(&state, entropy);
        }
        let node = live_node(&state);
        let ui = node.ui.clone();
        let (backend, _) = boot(&state, node);
        (backend, state, ui)
    }

    fn live_node(state: &Arc<StateDir>) -> LiveNode {
        let loaded = load(Network::Regtest, |name| Some(value(name))).unwrap();
        LiveNode::new(Arc::clone(state), loaded)
    }

    fn boot(state: &Arc<StateDir>, node: LiveNode) -> (Backend, Vec<Output>) {
        let options = Options {
            fused: false,
            network: Network::Regtest,
            iterations: Iterations::default(),
            settle_after: Duration::ZERO,
        };
        let node = Some(Node::Live(Box::new(node)));
        Backend::boot(Arc::clone(state), options, node, CLOCK)
    }

    #[test]
    fn a_halted_node_takes_only_the_recovery_its_halt_offers() {
        let scratch = Scratch::new();
        let entropy = Entropy::Twelve([0; 16]);
        let (mut backend, state, ui) = board(&scratch, Some(&entropy));
        ui.report(Report::Halted {
            code: Halt::StoreNotFound.into(),
            error: "no store".to_owned(),
            on: Halt::StoreNotFound,
        });
        backend.poll(CLOCK);
        let epoch = PinEpoch(1);

        let takeover = Request::ForceTakeover {
            epoch,
            lease_epoch: NonZeroU64::MIN,
        };
        let out = backend.request(takeover, CLOCK);
        assert!(matches!(
            out.as_slice(),
            [Output::Answer(Answer::Recovery(NoRecovery::NotOffered))]
        ));
        assert_eq!(state.read("vss_tk").unwrap(), None);

        let out = backend.request(Request::StartFreshStore { epoch }, CLOCK);
        assert!(matches!(out.as_slice(), [Output::Reboot]));
        let config = load(Network::Regtest, |name| Some(value(name))).unwrap();
        let identity = node::store_identity(&entropy, &config).unwrap();
        assert_eq!(
            state.read("vss_new").unwrap(),
            Some(identity.to_bytes().to_vec())
        );
    }

    #[test]
    fn a_damaged_or_locked_pin_keeps_a_halted_node_from_recovery() {
        let locked = StoredPin::new(
            &Pin::try_from(*b"314159").unwrap(),
            Salt::from([0; 16]),
            Iterations::default(),
        );
        for (stored, refused) in [
            (None, NoRecovery::PinDamaged),
            (Some(locked.to_bytes()), NoRecovery::Locked),
        ] {
            let scratch = Scratch::new();
            let state = Arc::new(scratch.open());
            write_seed(&state, &Entropy::Twelve([0; 16]));
            if let Some(stored) = stored {
                state.write("pin", &stored).unwrap();
            }
            state.write("pin_on", &MARKER).unwrap();
            let node = live_node(&state);
            let ui = node.ui.clone();
            let (mut backend, _) = boot(&state, node);
            ui.report(Report::Halted {
                code: Halt::StoreNotFound.into(),
                error: "no store".to_owned(),
                on: Halt::StoreNotFound,
            });
            backend.poll(CLOCK);

            let epoch = PinEpoch(1);
            let out = backend.request(Request::StartFreshStore { epoch }, CLOCK);

            assert!(
                matches!(
                    out.as_slice(),
                    [Output::Answer(Answer::Recovery(error))] if *error == refused
                ),
                "{out:?}"
            );
            assert_eq!(state.read("vss_new").unwrap(), None);
        }
    }

    #[test]
    fn a_held_lease_is_taken_over_only_at_the_epoch_it_is_held_at() {
        let scratch = Scratch::new();
        let (mut backend, state, ui) = board(&scratch, Some(&Entropy::Twelve([0; 16])));
        let held = NonZeroU64::new(7).unwrap();
        ui.report(Report::Halted {
            code: Halt::LeaseHeld { epoch: held }.into(),
            error: "lease held".to_owned(),
            on: Halt::LeaseHeld { epoch: held },
        });
        backend.poll(CLOCK);
        let takeover = |lease_epoch| Request::ForceTakeover {
            epoch: PinEpoch(1),
            lease_epoch,
        };

        let out = backend.request(takeover(NonZeroU64::MIN), CLOCK);
        assert!(matches!(
            out.as_slice(),
            [Output::Answer(Answer::Recovery(NoRecovery::NotOffered))]
        ));
        assert_eq!(state.read("vss_tk").unwrap(), None);

        let out = backend.request(takeover(held), CLOCK);
        assert!(matches!(out.as_slice(), [Output::Reboot]), "{out:?}");
        assert!(state.read("vss_tk").unwrap().is_some());
    }

    #[test]
    fn a_live_boot_is_given_no_rates() {
        let scratch = Scratch::new();
        let state = Arc::new(scratch.open());

        let (_, out) = boot(&state, live_node(&state));

        assert!(!out.iter().any(|output| matches!(output, Output::Rates(_))));
    }

    #[test]
    fn a_fail_stopped_node_has_its_own_answers_dropped() {
        let scratch = Scratch::new();
        let node = live_node(&Arc::new(scratch.open()));
        let own = || Answer::Address(Err(NoAddress::Unsent(Unsent::Closed)));
        let main = || Answer::Setup(NoJoin::Showing);
        node.fail_stopped.store(true, Ordering::Release);
        node.ui.answer(own()).unwrap();
        let (_, dropped) = node.published();
        node.ui.answer(main()).unwrap();
        let (_, passed) = node.published();

        assert!(dropped.is_empty(), "{dropped:?}");
        assert!(
            matches!(passed.as_slice(), [Answer::Setup(NoJoin::Showing)]),
            "{passed:?}"
        );
        assert!(node.ask(NodeAsk::Address, |_| own()).is_none());
        assert!(node.ask(NodeAsk::Address, |_| main()).is_some());
    }

    #[test]
    fn a_new_seed_has_its_store_marked_as_new() {
        let scratch = Scratch::new();
        let (mut backend, state, _) = board(&scratch, None);
        backend.request(Request::ChooseMode(DeviceMode::Personal), CLOCK);
        assert_eq!(state.read("vss_new").unwrap(), None);

        let out = backend.request(Request::Create(Count::Twelve), CLOCK);

        let entropy = out
            .iter()
            .find_map(|output| match output {
                Output::Answer(Answer::Create(Ok(entropy))) => Some(entropy),
                _ => None,
            })
            .unwrap();
        let config = load(Network::Regtest, |name| Some(value(name))).unwrap();
        let identity = node::store_identity(entropy, &config).unwrap();
        assert_eq!(
            state.read("vss_new").unwrap(),
            Some(identity.to_bytes().to_vec())
        );
    }

    #[test]
    fn a_full_ui_queue_is_told_apart_from_a_closed_one() {
        let (ui, answered) = SimUi::new();
        let answer = || Answer::Setup(tender_fw_ui::NoJoin::Showing);
        for _ in 0..ROOM {
            assert_eq!(ui.answer(answer()), Ok(()));
        }
        assert_eq!(ui.answer(answer()), Err(Unsent::Full));
        drop(answered);
        assert_eq!(ui.answer(answer()), Err(Unsent::Closed));
    }

    #[test]
    fn start_timeout_writes_marker_reboots_and_halts_before_consuming_takeover() {
        let scratch = Scratch::new();
        let state = Arc::new(scratch.open());
        let entropy = Entropy::Twelve([0x11; 16]);
        write_seed(&state, &entropy);

        let node = live_node(&state);
        let timed_out = Arc::clone(&node.timed_out);
        let (mut backend, _) = boot(&state, node);
        timed_out.store(true, Ordering::Release);
        let out = backend.poll(CLOCK);
        assert!(matches!(out.as_slice(), [Output::Reboot]), "{out:?}");
        assert_eq!(state.read("start_to").unwrap(), Some(vec![1]));

        let wifi = tender_fw_wifi::Stored {
            credentials: tender_fw_wifi::Credentials {
                ssid: "ShopWifi".parse().unwrap(),
                password: "password123".parse().unwrap(),
            },
            proof: tender_fw_wifi::Proof::Proven,
            setup: tender_fw_wifi::Setup::Unasked,
        };
        state.write("wifi", &Vec::from(&wifi)).unwrap();
        state.write("vss_tk", &[0xAB; 40]).unwrap();
        let (_, respawned) = boot(&state, live_node(&state));
        assert!(
            respawned.iter().any(|output| matches!(
                output,
                Output::Report(Report::Halted {
                    error,
                    on: Halt::Other,
                    ..
                }) if error.contains("timed out starting the node after 60 s")
            )),
            "{respawned:?}"
        );
        assert_eq!(state.read("start_to").unwrap(), None);
        assert_eq!(state.read("vss_tk").unwrap(), Some(vec![0xAB; 40]));
    }

    #[test]
    fn a_timed_out_latch_does_not_overwrite_an_existing_halt_or_fail_stop() {
        let scratch = Scratch::new();
        let state = Arc::new(scratch.open());
        let node = live_node(&state);
        let ui = node.ui.clone();
        let timed_out = Arc::clone(&node.timed_out);
        let (mut backend, _) = boot(&state, node);
        ui.report(Report::Halted {
            code: Halt::Other.into(),
            error: "fail-stop".to_owned(),
            on: Halt::Other,
        });
        timed_out.store(true, Ordering::Release);
        let out = backend.poll(CLOCK);
        assert!(
            matches!(
                out.as_slice(),
                [Output::Report(Report::Halted { error, on: Halt::Other, .. })] if error == "fail-stop"
            ),
            "{out:?}"
        );
        assert_eq!(state.read("start_to").unwrap(), None);

        let scratch2 = Scratch::new();
        let state2 = Arc::new(scratch2.open());
        let node2 = live_node(&state2);
        let fail_stopped = Arc::clone(&node2.fail_stopped);
        let timed_out2 = Arc::clone(&node2.timed_out);
        let (mut backend2, _) = boot(&state2, node2);
        fail_stopped.store(true, Ordering::Release);
        timed_out2.store(true, Ordering::Release);
        let out2 = backend2.poll(CLOCK);
        assert!(
            matches!(
                out2.as_slice(),
                [Output::Report(Report::Halted { error, on: Halt::Other, .. })] if error.contains("fail-stopped")
            ),
            "{out2:?}"
        );
        assert_eq!(state2.read("start_to").unwrap(), None);
    }

    #[test]
    fn start_timeout_marker_write_failure_halts_in_place() {
        let scratch = Scratch::new();
        let state = Arc::new(scratch.open());
        std::fs::create_dir(scratch.0.join("nvs").join("start_to.bin.tmp")).unwrap();
        let node = live_node(&state);
        let timed_out = Arc::clone(&node.timed_out);
        let (mut backend, _) = boot(&state, node);
        timed_out.store(true, Ordering::Release);
        let out = backend.poll(CLOCK);
        assert!(
            matches!(
                out.as_slice(),
                [Output::Report(Report::Halted { error, on: Halt::Other, .. })]
                    if error.contains("timed out starting the node after 60 s")
            ),
            "{out:?}"
        );
    }
}
