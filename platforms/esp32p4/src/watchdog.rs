//! Spec 00, "Does LDK's routing fit?": the task watchdog stops watching the idle tasks while the
//! workload holds the CPUs on purpose.

use esp_idf_svc::sys::{
    CONFIG_ESP_TASK_WDT_TIMEOUT_S, EspError, esp, esp_task_wdt_config_t, esp_task_wdt_reconfigure,
};

/// The idle tasks ESP-IDF's startup has the watchdog check, one bit per core (`app_startup.c`).
const IDLE_CORES: u32 = cfg!(esp_idf_esp_task_wdt_check_idle_task_cpu0) as u32
    | (cfg!(esp_idf_esp_task_wdt_check_idle_task_cpu1) as u32) << 1;

/// The watchdog would not stop watching the idle tasks.
#[derive(Debug, thiserror::Error)]
#[error("taking the idle tasks off the task watchdog")]
pub struct Unwatch(#[source] pub EspError);

/// The watchdog would not watch the idle tasks again.
#[derive(Debug, thiserror::Error)]
#[error("putting the idle tasks of cores {IDLE_CORES:#b} back under the task watchdog")]
pub struct Rewatch(#[source] pub EspError);

/// Runs `step` with no idle task watched, then restores the startup configuration. A failure to
/// restore it comes back beside `step`'s value, not in place of it.
///
/// # Errors
/// ESP-IDF's error when the watchdog will not stop watching.
pub fn idle_unwatched<T>(step: impl FnOnce() -> T) -> Result<(T, Result<(), Rewatch>), Unwatch> {
    reconfigure(0).map_err(Unwatch)?;
    let value = step();
    let rewatched = reconfigure(IDLE_CORES).map_err(Rewatch);
    Ok((value, rewatched))
}

fn reconfigure(idle_core_mask: u32) -> Result<(), EspError> {
    let config = esp_task_wdt_config_t {
        timeout_ms: CONFIG_ESP_TASK_WDT_TIMEOUT_S * 1000,
        idle_core_mask,
        trigger_panic: cfg!(esp_idf_esp_task_wdt_panic),
    };
    // SAFETY: `config` outlives the call, which copies it.
    #[allow(unsafe_code)]
    let code = unsafe { esp_task_wdt_reconfigure(&raw const config) };
    esp!(code)
}
