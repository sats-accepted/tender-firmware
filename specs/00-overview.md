# Spec 00: Overview

## Motivation

A non-custodial Lightning node that runs on a microcontroller: the keys, the
signing and the channel state live on a device small enough to carry, and it
pays an invoice without a phone or a server holding funds for it. The node is
LDK, in Rust.

The first board is the Waveshare ESP32-P4-WIFI6-Touch-LCD-3.5: an ESP32-P4
with 32 MB of PSRAM, 16 MB of flash, a microSD slot and an ESP32-C6 for
Wi-Fi. The layout leaves room for other chip families, each under
`platforms/`.

The node manages its channels and signs for itself, persists channel state on
the device, reaches Lightning peers over Wi-Fi, takes chain data from a remote
source, and recovers from a crash at any point. It computes its own routes if
LDK's routing fits on the device (see Open Questions).

**Rejected: no_std on esp-hal.** Pure Rust on a stable toolchain, and the
simplest build. esp-hal does not support the board's chip revision (v1.3).
On a v3 chip, Wi-Fi through the C6 would rest on embassy-net-esp-hosted over
esp-hal's SDMMC driver, which esp-hal marks unstable and which has no public
example on a P4. ESP-IDF's ESP-Hosted is what the board's factory firmware
uses, and it joins a network from Rust.

**Rejected: forcing the core to no_std on ESP-IDF.** The device has std, and
LDK's std build changes no graph data layout, so a no_std core would save
nothing and would make desktop and device measurements incomparable.

## Behavior

- The node's keys never leave the device: no log, panic message, `Debug` impl
  or console output carries them.
- State that an outgoing message depends on is durable before the message
  leaves the device.
- The device reaches the network through the C6, on 2.4 GHz Wi-Fi only.
- The firmware runs on chip revision v1.x; an image for v3.x is a separate
  build.

## Boundaries

Owns: keys and signing, channel state, peer connections, route computation
(if it fits; see Open Questions).

Does not own: the Bitcoin chain. Chain data comes from a remote source, still
to be chosen.

Assumes: ESP-IDF and FreeRTOS underneath, the C6 running ESP-Hosted slave
firmware, a 2.4 GHz network in reach.

## Failure Modes

To be written as each mechanism gets its own spec. The rule every one of them
inherits: a reset can come at any instruction, and the node must come back
without losing what it signed.

## Constraints

- Chip revision v1.3; ESP-IDF v5.5.2 builds v1.x images by default, and from
  v6.0 needs `CONFIG_ESP32P4_SELECTS_REV_LESS_V3=y`.
- 768 KB of HP L2 memory and 32 MB of PSRAM; a firmware with Wi-Fi has about
  600 KiB of internal heap.
- 16 MB of flash.
- Wi-Fi is 2.4 GHz only, through ESP-Hosted over SDIO.
- Rust nightly, pinned, only to build std for `riscv32imafc-esp-espidf`.

## Evidence

- esp-hal supports no ESP32-P4 below v3.0. Checked 2026-11-14: esp-hal
  README, chip table, "Revisions below v3.0 are not supported";
  `esp_config.yml` sets `min-chip-revision` 300 for esp32p4; esp-hal #5968 and
  #6179 closed as not planned for v1.3 boards.
- The board's chip is ESP32-P4 v1.3, 16 MB flash, 40 MHz crystal, secure boot
  and flash encryption off. Checked 2026-11-14: `just board-info`.
- The ROM is `esp32p4-eco2-20240710`; the factory firmware was built
  2026-03-20 with ESP-IDF v5.5.2. Checked 2026-11-14: the factory image's boot
  log.
- From ESP-IDF v6.0 the P4's default revision is v3.0, and a v1.x build needs
  `CONFIG_ESP32P4_SELECTS_REV_LESS_V3=y`. Checked 2026-11-14: ESP-IDF v6.0
  release notes, "Default revision of ESP32-P4 is changed to v3.0" (also in
  v6.0-rc1).
- v1.x and v3.x need separate images, and v3 needs board changes (pin 54 to
  VDD_HP_1, DCDC parts). Checked 2026-11-14: Espressif's "ESP32-P4 Chip
  Revision v3.x User Guide", §2.1.1.
- The board has 32 MB of PSRAM in the chip package, 16 MB of NOR flash and
  768 KB of HP L2 memory. Checked 2026-11-14: Waveshare's product docs.
- With PSRAM off, the Wi-Fi firmware's heap starts at about 597 KiB
  (157 + 18 + 384 + 31 + 7 KiB). Checked 2026-11-14: `heap_init` in the boot
  log.
- esp-hal 1.2 lists `sdmmc`, `ethernet` and `psram` among the P4's unstable
  modules. Checked 2026-11-14: esp-hal 1.2.0-rc.0 docs for esp32p4.
- embassy-net-esp-hosted's examples are for an nRF52840 over SPI, and P4 radio
  support through it is an open issue. Checked 2026-11-14: the crate's README;
  esp-generate #353, open.
- ESP-IDF v5.5.2 builds v1.x images unless told otherwise: an sdkconfig with no
  revision settings comes out with `CONFIG_ESP32P4_SELECTS_REV_LESS_V3=y` and
  revisions v0.1 to v1.99. Checked 2026-11-14: the generated sdkconfig of a
  build with no revision defaults.
- esp-hal's SDMMC driver implements `sdio::MmcBus`, and embassy-net-esp-hosted
  0.3.0 has an SDIO transport over it that needs the C6 in packet mode, not
  ESP-Hosted-MCU's default streaming mode. Checked 2026-11-14:
  `esp-hal/src/sdmmc/mod.rs`, `embassy-net-esp-hosted/src/iface/sdio.rs`.
- esp-idf-svc's Wi-Fi works on the P4 through esp_wifi_remote. Checked
  2026-11-14: esp-idf-svc CHANGELOG, 0.52.0, "esp32p4: This chip has no radio,
  but can use wifi via esp_wifi_remote."
- Waveshare's example pins esp_wifi_remote 0.14.* and esp_hosted 1.4.* for
  ESP-IDF < 6.0, and states "The ESP32-C6 supports 2.4 GHz Wi-Fi 6". Checked
  2026-11-14: Waveshare's ESP-IDF page and `examples/esp-idf/04_wifistation`.
- The P4 and C6 link over 4-bit SDIO at 40 MHz on CLK 18, CMD 19, D0–D3
  14–17, with the C6's reset on GPIO 54. Checked 2026-11-14: the firmware's
  boot log (esp_hosted defaults).
- The factory firmware runs ESP-Hosted's host over SDIO with esp_wifi_remote.
  Checked 2026-11-14: its boot log ("ESP Hosted : Host chip_ip[18]",
  "add_esp_wifi_remote_channels").
- ESP-IDF's default partition table has nvs, phy_init and a single 1 MB
  factory app. Checked 2026-11-14: ESP-IDF v5.5.2
  `components/partition_table/partitions_singleapp.csv`.
- A 5 GHz-only network fails to join with `wifi_err_reason_t` 201,
  `NO_AP_FOUND`; a 2.4 GHz network joins and answers ping. Checked
  2026-11-14 on the board.
- Newer nightlies cannot build std for ESP-IDF after libc 0.2.191 renamed the
  `stat` fields; esp-rs pins nightly-2026-10-19. Checked 2026-11-14:
  esp-rs/esp-idf `ci.yml`.
- idf-component-manager 2.2.2 crashes with `MissingKconfigError` solving
  esp_hosted; 2.4.11 and 2.5.2 solve to esp_hosted 1.4.7 and esp_wifi_remote
  0.14.5. ESP-IDF 5.5 allows `>=2.2,<=2.5.2`. Checked 2026-11-14: runs in the
  dev shell; `espidf.constraints.v5.5.txt`.
- LDK's `std` feature changes the hash seed source, the lock type and clock
  access, not the graph's data layout. Checked 2026-11-14: rust-lightning
  66a73662b, `util/hash_tables.rs`, `sync/`, `routing/gossip.rs`.

## Open Questions

- **Does LDK's routing fit?** Can `NetworkGraph`, populated from a full Rapid
  Gossip Sync snapshot, and route computation run within 32 MB of PSRAM with
  room left for networking, channel state, cryptography and FreeRTOS? Settled
  by measuring it, on the desktop first and then on the board.
- **Chain source:** Esplora, Electrum, or a bitcoind the owner runs. Settled
  by what the device can afford in bandwidth and TLS.
- **Storage:** channel state on the microSD card (leaning, for flash wear) or
  in wear-levelled flash. Settled by write rate per payment and card
  reliability.
- **Entropy:** what the P4's RNG offers for key generation without a radio of
  its own. Settled by the TRM.
- **Time:** where the node gets wall-clock time for invoice expiry (SNTP or
  block headers).
- **Backups and recovery:** a remote backup (VSS) or a watchtower.
- **Provisioning:** how Wi-Fi credentials and other secrets reach the device.
  Compiled into the image, the password sits in plain text while flash
  encryption is off.
- **Partition table:** the default table has a single 1 MB app partition. Does
  an image with LDK fit, and how is the rest of the 16 MB laid out?
