//! The firmware: the shell that owns the board's peripherals.

fn main() {
    // Without it, esp-idf-sys's runtime patches are dropped at link time.
    esp_idf_svc::sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();
    log::info!("emlit {}", env!("CARGO_PKG_VERSION"));
}
