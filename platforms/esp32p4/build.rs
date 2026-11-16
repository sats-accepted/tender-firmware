fn main() {
    embuild::espidf::sysenv::output();
    // The sdkconfig options the firmware reads as cfgs, which embuild sets without declaring.
    println!(
        "cargo::rustc-check-cfg=cfg(esp_idf_esp_task_wdt_check_idle_task_cpu0, \
         esp_idf_esp_task_wdt_check_idle_task_cpu1, esp_idf_esp_task_wdt_panic)"
    );
}
