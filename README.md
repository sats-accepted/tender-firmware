# Tender Firmware

Firmware for a standalone Bitcoin Lightning node running on an ESP32-P4, written in Rust (`std` on ESP-IDF) and backed by [Tender](https://github.com/sats-accepted/tender) and LDK.

> **Pre-mainnet software.** This firmware currently targets **signet (mutinynet)** and **regtest** only. Do not use it with mainnet funds. Secure boot and flash encryption eFuses are not enabled in development images, so NVS flash (including the seed) is readable over USB.

## Screenshots

| Status | Receive (BOLT 11) | Activity | Owner PIN |
| :---: | :---: | :---: | :---: |
| ![Status](crates/ui-png/tests/golden/status-battery-charging.png) | ![Receive](crates/ui-png/tests/golden/invoice-jit.png) | ![Activity](crates/ui-png/tests/golden/activity-list.png) | ![PIN](crates/ui-png/tests/golden/pin-enter.png) |

## Hardware

Targets the **Waveshare ESP32-P4-WIFI6-Touch-LCD-3.5** (ESP32-P4 chip revision v1.3, 16 MB QIO flash, 32 MB PSRAM):

- **Display:** 320x480 portrait ST7796 over 80 MHz SPI2 (double-buffered DMA)
- **Touch:** FT6336 / FT6236U over shared I2C0 with GPIO 50 sleep-wake interrupt
- **Wi-Fi:** onboard ESP32-C6 coprocessor over ESP-Hosted SDIO
- **Camera:** OV5647 MIPI-CSI module for scanning BOLT 11 invoices and BIP 321 URIs
- **Power:** read-only AXP2101 PMIC telemetry over shared I2C0 (battery level, charging state, VBUS-aware sleep power-save)
- **Storage:** microSD slot (SDMMC) for signed offline updates (`TENDER/UPDATE.BIN`; requires `TENDER_FW_UPDATE_KEY` at updater build time, otherwise the updater embeds an empty key and refuses updates)

## Quickstart

The development shell is NixOS-native (`flake.nix` pins the nightly Rust toolchain, ESP-IDF v5.5.6, `espflash`, `just`, and OpenSSL 3.5+):

```sh
nix develop
just --list
```

1. **Run verification checks (no hardware required):**

   ```sh
   just pre-commit
   just check
   ```

   `just pre-commit` runs offline guards, formatting, host tests, and firmware cross-lints; `just check` adds dev-shell flake evaluation and a network `cargo-deny` audit.

2. **Configure your node environment** in a gitignored `.env.local` (single-quote all values so `$` is not expanded). Flashing writes these into the board's config partition; `just build` needs no `.env.local`, and the node halts on boot without a valid configuration:

   ```sh
   TENDER_FW_VSS_URL='https://...'
   TENDER_FW_ESPLORA_URL='https://...'
   TENDER_FW_RGS_URL='https://...'
   TENDER_FW_LSP_NODE_ID='02...'
   TENDER_FW_LSP_ADDRESS='host:9735'
   ```

3. **Build and flash the updater and node images:**

   ```sh
   just build-updater
   just build
   just flash-updater /dev/ttyACM0
   just flash /dev/ttyACM0
   just monitor /dev/ttyACM0
   ```

`just flash` writes the configuration along with the node; `just flash-config /dev/ttyACM0` changes it without reflashing the node. Changing the VSS URL of a board that already has a seed points it at another store and can lose funds ([00-overview.md](specs/00-overview.md), Configuration).

On first boot with a blank `tender` NVS namespace, the board guides you through 12- or 24-word BIP 39 seed creation or restore, restarts, then guides you through Wi-Fi setup and restarts into the node.

## Host simulator

The board's screens run on Linux without hardware, by default over a made-up node that holds no funds and reaches no network ([01-ui.md](specs/01-ui.md), Host simulator):

```sh
just sim                                # then open http://127.0.0.1:8090
just sim --headless --network regtest   # no browser viewer, for scripts
just remote target/sim-state/remote.sock
```

Click the screen to touch it, and paste QR text where the board would use its camera. `--port <port>` moves the viewer, and `--fresh` erases the simulated storage first.

With `--live` the simulator runs the board's own node, against real endpoints ([05-remote.md](specs/05-remote.md), The simulator):

```sh
just sim-live      # mutinynet, with .env.local's endpoints
just sim-regtest   # regtest, with .env.regtest's endpoints, checked against .env.local
```

> **Test seeds only. Never import a mainnet seed into the simulator**, which keeps its seed in a plain file under `target/sim-state`. Never run one test seed on `platforms/sim --live` and on a physical board at the same time: both would contend for the same VSS store.

## Reproducible Nix builds

Nix builds both device images from pinned inputs ([04-updates.md](specs/04-updates.md), The Nix build):

```sh
nix build .#tender-fw-node                        # into result/
nix build .#tender-fw-updater -o result-updater   # no update key: refuses updates
sha256sum result/tender-fw-node.bin
```

To check a published update, build the commit its release is tagged at and compare the hash with the SHA-256 on the updater's confirm screen, which shows it as four lines of four groups of four hex digits. A match on a machine other than the publisher's has not been confirmed yet.

`just flash-prebuilt result /dev/ttyACM0`, run in `nix develop`, flashes the node with its bootloader, partition table and your `.env.local` configuration. It leaves NVS and the updater alone.

Maintainers build an unsigned release bundle, with an updater holding the public key, through `lib.<system>.mkReleaseBundle`. It takes the revision from a clean tree; a dirty one needs `gitRev`.

```sh
nix build --impure --expr \
  '(builtins.getFlake (toString ./.)).lib.x86_64-linux.mkReleaseBundle { updateKey = ./path/to/update-key.der; }'
```

## Flashing from the browser (Web Serial)

`web/` is a static flasher for Chromium-based browsers, using a vendored copy of [`@espressif/esptool-js`](https://github.com/espressif/esptool-js) 0.8.3 (Apache-2.0). It loads no third-party code, and your seed, Owner PIN and Wi-Fi password are never entered in it.

```sh
just release-bundle path/to/update-key.der
mkdir -p web/bundle && cp target/release-bundle/* web/bundle/
just serve-flasher
```

Open <http://127.0.0.1:8080>. It verifies the bundle, shows the node's SHA-256 fingerprint, and writes the images and your endpoint configuration. NVS is left alone unless you check **Erase NVS**, which wipes the seed, Wi-Fi credentials, PIN and version floor. To flash a rebuild of the node alone, choose **Local files** and pick its `tender-fw-node.bin`.

A bundle URL on another origin must allow cross-origin requests. `just test-web` runs the flasher's tests (Node 24).

## Flashing a release bundle via CLI (`espflash`)

For browsers without Web Serial (Firefox, Safari) and for air-gapped machines. You need the bundle directory, this checkout, and its `nix develop` shell (fetched beforehand if the machine is offline). A bundle is made with `just release-bundle <update-key.der> [out-dir] [signing-key.pem]` ([04-updates.md](specs/04-updates.md), The release bundle). Run the commands below from the checkout.

1. **Verify.** Pass the public key you expect `UPDATE.BIN` to be signed with, or drop `--update-key` for an unsigned bundle:

   ```sh
   BUNDLE=target/release-bundle
   python3 scripts/release-bundle.py verify --dir "$BUNDLE" --update-key path/to/update-key.der
   for f in bootloader partition-table otadata-node tender-fw-updater tender-fw-node; do
       echo "$f"; sha256sum < "$BUNDLE/$f.bin" | grep -oE '[0-9a-f]{4}' | paste -sd ' ' | fold -sw 20; echo
   done
   ```

   Compare the fingerprints with a copy published separately from the download. `manifest.json` is not signed, and the signature covers only the node.

2. **Encode your configuration** (single-quote the values):

   ```sh
   cargo run -q -p tender-fw-config-host -- --network mutinynet --out config.bin \
       --vss-url 'https://...' --esplora-url 'https://...' --rgs-url 'https://...' \
       --lsp-node-id '02...' --lsp-address 'host:9735'
   ```

   On a board that already has a seed, a different VSS URL can lose funds.

3. **Write the five images and the configuration.** Nothing here writes or erases `nvs`, which holds the seed and Wi-Fi credentials:

   ```sh
   PORT=/dev/ttyACM0
   write() { espflash write-bin --chip esp32p4 --port "$PORT" --baud 2000000 --after no-reset "$1" "$2"; }
   write 0x2000   "$BUNDLE/bootloader.bin" &&
   write 0x8000   "$BUNDLE/partition-table.bin" &&
   write 0xEFE000 "$BUNDLE/otadata-node.bin" &&
   write 0xF00000 "$BUNDLE/tender-fw-updater.bin" &&
   write 0x10000  "$BUNDLE/tender-fw-node.bin" &&
   write 0xEFC000 config.bin &&
   espflash reset --chip esp32p4 --port "$PORT"
   ```

## Workspace layout

- `crates/boot`: pure node lifecycle, balance and activity projection, send and follow state machines, Wi-Fi power-save policy
- `crates/config` / `crates/config-host`: flash-time config partition codec (`TENDERCF` v1 + CRC-32) and host encoder CLI
- `crates/frames`: stack-frame budget checker run against the built RISC-V ELF images
- `crates/pin`: salted PBKDF2-HMAC-SHA256 owner PIN hashing, constant-time verification, and lockout schedule
- `crates/remote` / `crates/remote-host`: gated serial remote-control protocol and host runner for hardware tests
- `crates/runtime`: the node's loop over `tender-node` and its start-mode rules, shared by the firmware and the live simulator
- `crates/seed`: BIP 39 entropy, mnemonic generation and import, and NVS encoding
- `crates/ui` / `crates/ui-png`: pure view model, RGB565 renderer, screen-sleep state machine, and host golden PNG runner
- `crates/update`: signed update container (`TENDERUP`), SLH-DSA-SHA2-128s verification, and version-floor checks
- `crates/wifi`: Wi-Fi credential validation and NVS encoding
- `platforms/esp32p4`: ESP32-P4 node firmware shell, board support crate (`board/`), and standalone signed updater (`updater/`)
- `platforms/sim`: host simulator of the board's screens and remote control, with a browser viewer and an optional live node

## Design specifications

Mechanism specifications live in [`specs/`](specs/00-overview.md):

- [00-overview.md](specs/00-overview.md): architecture, memory and stack budgets, durability invariants
- [01-ui.md](specs/01-ui.md): screens, touch input, screen sleep, battery indicator, display DMA
- [02-wifi-setup.md](specs/02-wifi-setup.md): Wi-Fi provisioning, link recovery, battery power-save
- [03-seed-setup.md](specs/03-seed-setup.md): seed generation, backup, import, and NVS storage
- [04-updates.md](specs/04-updates.md): signed microSD updates (`TENDER/UPDATE.BIN`) and rollback floor
- [05-remote.md](specs/05-remote.md): gated serial remote control for automated hardware testing
- [06-camera.md](specs/06-camera.md): transient OV5647 MIPI-CSI camera and `quirc` QR scanner
- [07-pin.md](specs/07-pin.md): optional 6-digit owner PIN gate and persistent lockout

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
