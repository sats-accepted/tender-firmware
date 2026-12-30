//! Specs 00 and 01: the thread that fetches the local currencies' rates while a till's screen is
//! lit.

use core::time::Duration;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use esp_idf_svc::hal::task::thread::{MallocCap, ThreadSpawnConfiguration};
use esp_idf_svc::sys::EspError;
use tender_fw_boot::rate::{MAX_BODY, ParseRateError, RateSchedule, parse_yadio_exrates};
use tender_fw_esp32p4::ui::{self, Reporter};
use tender_fw_ui::{RateTable, chain};

const URL: &str = "https://api.yadio.io/exrates/BTC";
/// In PSRAM.
const STACK: usize = 64 * 1024;
// The lowest that sets one: ESP-IDF reads 0 as unset, and esp-idf-hal panics on it.
const PRIORITY: u8 = 1;
/// How often the gates are read.
const TICK: Duration = Duration::from_secs(1);
const TIMEOUT_SECS: u64 = 10;
const MAX_HEADERS: usize = 16 * 1024;
const MAX_STATUS_LINE: usize = 1024;

/// What the other threads say of whether to fetch.
pub struct Gates {
    pub active_fiat: Arc<AtomicBool>,
    pub link_up: Arc<AtomicBool>,
    pub screen_awake: Arc<AtomicBool>,
    pub stopping: Arc<AtomicBool>,
}

#[derive(Debug, thiserror::Error)]
pub enum SpawnError {
    #[error("configuring the rate thread")]
    Config(#[source] EspError),
    #[error("starting the rate thread")]
    Spawn(#[source] std::io::Error),
}

#[derive(Debug, thiserror::Error)]
enum FetchError {
    #[error("reading the response from {URL}")]
    Parse(#[source] ParseRateError),
    #[error("requesting {URL}")]
    Request(#[source] bitreq::Error),
    #[error("{URL} answered status {code}")]
    Status { code: i32 },
}

/// Starts the fetcher, which is never joined: a restart cuts off what it has in flight. Call only
/// once the node runs: TLS panics without the `rustls` provider the node's build installs, and
/// needs the clock set.
pub fn start(gates: Gates, reporter: Reporter) -> Result<(), SpawnError> {
    ThreadSpawnConfiguration {
        name: Some(c"rate"),
        priority: PRIORITY,
        // bitreq times a request out from a thread of its own, which panics if it cannot start:
        // this puts that stack in PSRAM too (spec 00, External evidence).
        inherit: true,
        stack_alloc_caps: MallocCap::Spiram | MallocCap::Cap8bit,
        ..Default::default()
    }
    .set()
    .map_err(SpawnError::Config)?;
    let spawned = std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(move || run(&gates, &reporter));
    if let Err(error) = ThreadSpawnConfiguration::default().set() {
        log::warn!("restoring default thread spawn config after rate spawn: {error}");
    }
    spawned.map(drop).map_err(SpawnError::Spawn)
}

fn run(gates: &Gates, reporter: &Reporter) {
    let began = Instant::now();
    let mut schedule = RateSchedule::default();
    let mut table = RateTable::default();
    loop {
        if schedule.due(
            began.elapsed(),
            gates.screen_awake.load(Ordering::Acquire),
            gates.link_up.load(Ordering::Acquire),
            gates.active_fiat.load(Ordering::Acquire),
            gates.stopping.load(Ordering::Acquire),
        ) {
            let fetched = fetch(&table);
            schedule = schedule.attempted(began.elapsed(), fetched.is_ok());
            match fetched {
                Ok(next) => {
                    table = next;
                    reporter.rates(next);
                }
                Err(error) => log::warn!("fetching exchange rates: {}", chain(&error)),
            }
        }
        std::thread::sleep(TICK);
    }
}

// Kept out of the thread's closure, which `bitreq`'s request would take past its frame limit
// (`just frames`).
#[inline(never)]
fn fetch(previous: &RateTable) -> Result<RateTable, FetchError> {
    let response = bitreq::get(URL)
        .with_timeout(TIMEOUT_SECS)
        .with_max_body_size(MAX_BODY)
        .with_max_redirects(0)
        .with_max_headers_size(MAX_HEADERS)
        .with_max_status_line_length(MAX_STATUS_LINE)
        .send()
        .map_err(FetchError::Request)?;
    match response.status_code {
        200 => {
            parse_yadio_exrates(response.as_bytes(), ui::now(), previous).map_err(FetchError::Parse)
        }
        code => Err(FetchError::Status { code }),
    }
}
