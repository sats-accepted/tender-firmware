//! Spec 00, Behavior: the RNG's SAR ADC noise source, which ESP-IDF's bootloader turns off (spec
//! 00, Evidence).

pub fn enable() {
    // SAFETY: main calls this once, before it starts a thread, as its clock and reset writes take
    // no lock (ESP-IDF v5.5.2 `components/bootloader_support/src/bootloader_random_esp32p4.c:27`).
    #[allow(unsafe_code)]
    unsafe {
        esp_idf_svc::sys::bootloader_random_enable();
    }
}
