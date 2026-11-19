//! Spec 00, Behavior: the hardware RNG's SAR ADC noise source, which ESP-IDF's bootloader turns off
//! before the firmware starts.

/// Turns the RNG's SAR ADC noise source on. It stays on until sleep, an ADC driver or a
/// temperature-sensor driver reconfigures the ADC; the firmware uses none of them.
pub fn enable() {
    // SAFETY: claims the SAR ADC for the RNG, as ESP-IDF's nvs_sec_provider does at run time; its
    // clock and reset writes take no peripheral lock, so it runs once, first thing in main.
    #[allow(unsafe_code)]
    unsafe {
        esp_idf_svc::sys::bootloader_random_enable();
    }
}
