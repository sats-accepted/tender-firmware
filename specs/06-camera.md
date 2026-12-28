# Spec 06: Camera and QR scanning

## Motivation

To send a Lightning payment from the board, you need a way to read a BOLT 11
invoice or BIP 321 URI without typing a long bech32 string on a 3.5-inch
screen. The board includes a MIPI-CSI connector wired to an OV5647 sensor. The
sensor shares `I2C0` with the FT6336 touch controller.

The camera runs only while the scan screen is open. If the pipeline stayed alive
for the whole boot, it would hold roughly 2.6 MB of PSRAM, 24 to 28 KB of
internal DRAM, and the MIPI D-PHY LDO continuously, for a screen that most boots
never open.

**Rejected: permanent camera initialization.** It holds ~2.6 MB PSRAM, 24 to
28 KB internal DRAM, and continuous LDO power even when no scan is active. A
transient RAII session keeps steady-state camera RAM at zero.

**Rejected: disabling the CSI backup buffer (`bk_buffer_dis = 1`).** It would
save the 1.02 MB backup buffer. But it triggers `assert(false)` inside
ESP-IDF's DMA ISR whenever the single frame buffer is held during `quirc` decode
at 50 fps (Evidence).

**Rejected: keeping legacy `driver/i2c.h` beside `esp_sccb_intf`.** ESP-IDF
v5.5.6 refuses to run both legacy `driver/i2c.h` and `driver/i2c_master.h` in
the same image and aborts on startup (Evidence). `emlit-board` drives touch
through `driver/i2c_master.h`, so both devices share one `I2C0` bus handle.

**Rejected: an intermediate 512x512 ROI copy buffer.** The Y channel is copied
directly into the buffer that `quirc_begin` returns, which avoids an extra
256 KB allocation.

**Rejected: a single thread priority for both I2C and `quirc` decode.** `quirc`
at priority 3 can starve Lightning tasks at priority 0 and the idle task
watchdog. SCCB I2C calls at priority 0 risk priority inversion on
`i2c_master`'s binary semaphore against priority-5 UI touch reads (Evidence).

## Behavior

- **Transient RAII lifecycle:** Camera hardware is initialized only when the
  UI enters `PayScreen::Camera` (spec 01). It is torn down immediately on QR
  decode, `Back`, the 60 s scan timeout, a remote `scan` command (spec 05), or
  a node halt. Steady-state camera RAM is zero when not scanning.
- **Capture pipeline:** OV5647 (`0x36` on shared `I2C0` SCCB at 100 kHz)
  streams 800x640 RAW8 at 50 fps over MIPI-CSI into the ESP32-P4 ISP (80 MHz,
  full range BT.601). The ISP outputs YUV422 into a 64-byte-aligned PSRAM DMA
  buffer (`800 * 640 * 2 = 1,024,000 B`). The central 512x512 Y-channel ROI
  (`x = 144..656`, `y = 64..576`) is written directly into `quirc_begin` before
  `quirc_end`, `quirc_extract`, and `quirc_decode`.
- **Bracketed exposure:** The session cycles OV5647 `CID_EXPOSURE_VAL`
  (`AE_TARGET`) across `[20, 45, 80]` every two captured frames, and lets one
  frame settle after each step. Bright phone screens and matte paper QRs then
  both decode without manual adjustment.
- **CSI backup buffer and cache invalidation:** The CSI controller keeps its
  internal backup buffer enabled (`bk_buffer_dis = 0`). Before every
  `esp_cam_ctlr_receive` call, `trans.received_size` is set to `frame_bytes`,
  so that the DMA ISR invalidates the full frame buffer before the CPU reads it
  (Evidence).
- **Bounded QR payload:** `SCAN_TEXT_MAX = 2048` bytes. A payload longer than
  2,048 bytes is rejected cleanly as `CameraError::TooLong`, and a payload that
  contains invalid UTF-8 as `CameraError::NotUtf8`.
- **Priority split around decode:** The camera thread spawns with a 64 KiB
  PSRAM stack at priority 3 (below UI priority 5 and remote priority 4) and
  immediately restores `ThreadSpawnConfiguration::default().set()`. It runs
  SCCB setup, AE updates, frame capture, and teardown at priority 3. Only
  around CPU-bound `quirc_end`, `quirc_extract`, and `quirc_decode` does it
  lower to priority 0 via `vTaskPrioritySet(null_mut(), 0)`. An RAII guard
  restores priority 3 afterward.
- **PSRAM stack flash rule:** Because its stack lives in PSRAM, the camera
  thread must call no NVS or SPI-flash API (spec 00, Constraints). Its driver
  boundary is limited to `i2c_master`, `esp_cam_sensor`, `esp_cam_ctlr`,
  `esp_isp`, `esp_ldo`, and `quirc` (Evidence).
- **Single-owner panel and non-blocking reap:** The UI thread keeps exclusive
  ownership of the panel and touch controller. When the UI leaves
  `PayScreen::Camera`, it sets the stop flag and moves the `CameraHandle` into a
  reaping slot without blocking on `join()`. Later 20 ms UI passes poll
  `is_finished()` and join when done. `CameraHandle::Drop` also sets the stop
  flag, so an early UI error return shuts down the camera thread cleanly.
  If the UI re-enters `PayScreen::Camera` while a prior session is still
  reaping, it shows the same `"Point at a QR code"` placeholder as when no
  camera is attached, until the reap completes. This keeps `PayScreen::Camera`
  single-state and pure (spec 01). `FRAME_TIMEOUT = 1 s` bounds only the
  frame-capture wait. If the camera thread is mid-`quirc` decode at priority 0,
  higher-priority tasks can delay thread exit past 1 s.
- **Viewfinder preview rate cap:** The UI composites the camera screen in this
  order: base screen, 320x256 grayscale preview at `y = 64..320`, and the ROI
  corner guide. Preview blits are capped at `PREVIEW_INTERVAL = 250 ms`
  (4 fps max), so that they do not interfere with C6 Wi-Fi over SPI2 (spec 01,
  Constraints).

## Boundaries

Owns: the transient camera session; the MIPI-CSI, ISP, LDO, OV5647, and `quirc`
integration; preview frame generation; and the camera thread lifecycle.

Does not own: `I2C0` master bus creation and teardown (`emlit-board`), the
FT6336 touch controller, panel ownership, UI state transitions (spec 01), or
BOLT 11 and BIP 321 parsing (Tender).

Shares: `I2C0` on GPIO 7 (SDA) and GPIO 8 (SCL) with the FT6336 touch
controller (`0x38`) through `driver/i2c_master.h` with a 100 ms transaction
timeout. `emlit_board::i2c::BusInner::io_lock` serializes `sccb_new_i2c_io` and
`esp_sccb_del_i2c_io` (via `Bus::with_bus_idle`) against FT6336 touch
transfers, because `i2c_master_bus_rm_device` checks bus status before it takes
`bus_lock_mux` (Evidence). SCCB register transfers rely on ESP-IDF's internal
`bus_lock_mux` with `CONFIG_ESP_SCCB_TRANS_TIMEOUT_DEFAULT=100`.

Assumes: an OV5647 MIPI-CSI camera module, internal LDO channel 3 at 2,500 mV
supplying `VDD_MIPI_DPHY`, and no concurrent SPI-flash call from the camera
thread. The UI-only binary passes no bus (`bus: None`). `emlit-updater` is a
separate crate and links no camera components.

## Failure Modes

- **State-tracked CSI teardown (`CsiGuard`):** The guard tracks `Created`,
  `Enabled`, and `Started`:
  - It calls `esp_cam_ctlr_stop` only when `Started`, which avoids
    `ESP_ERR_INVALID_STATE` (Evidence).
  - It calls `esp_cam_ctlr_disable` only when `Enabled` or after a clean stop
    from `Started`.
  - It calls `esp_cam_ctlr_del` unless `stop` failed on a `Started` controller.
    If `del` fails after a clean stop, it sets global `CAMERA_LATCHED_OFF`,
    because the controller remains claimed in ESP-IDF's platform table
    (Evidence).
- **DMA-active stop failure:** If `esp_cam_ctlr_stop` fails on a `Started`
  controller, the session logs an error and sets global `CAMERA_LATCHED_OFF`.
  All subsequent opens then return `CameraError::LatchedOff` until reboot. The
  session leaves `isp`, `ldo`, and `frame_buf` inside `ManuallyDrop` without
  dropping them, so that live DMA never writes into freed PSRAM or unpowered ISP
  or D-PHY hardware. `sensor` and `quirc` are dropped safely.
- **Normal teardown order:**
  1. `csi` (`stop`, `disable`, `del`)
  2. `isp` (`esp_isp_disable`, `esp_isp_del_processor`)
  3. `ldo` (`esp_ldo_release_channel`)
  4. `sensor` (`IOC_S_STREAM = 0`, `esp_cam_sensor_del_dev`,
     `esp_sccb_del_i2c_io`)
  5. `frame_buf` (`heap_caps_free`)
  6. `quirc` (`quirc_destroy` and `heap_caps_free` of PSRAM-allocated
     `quirc_code` and `quirc_data`) (Evidence)
- **Sensor missing or init failure:** The session returns a structured
  `CameraError`, and the UI moves to `CameraFailed` (`"Can't scan"`) with `Back`
  and `Scan again` (spec 01).
- **Frame timeout (`FRAME_TIMEOUT = 1 s`):** If a frame does not arrive within
  1 s, the capture loop keeps the CSI receive transaction in flight. It never
  requeues `frame_buf` until `FRAME_COUNT` advances, which prevents DMA from
  overwriting memory that the CPU is reading. A stalled sensor retries until the
  60 s scan timeout.
- **Scan timeout (60 s):** The UI stops the camera thread without blocking and
  moves to `CameraFailed` (`"No QR code found"`).
- **Oversized or non-UTF-8 QR:** The session is torn down and the UI moves to
  `CameraFailed`, without truncating the bytes or passing invalid bytes to the
  parser.
- **Early UI exit:** `CameraHandle::Drop` signals `stop`, so the camera thread
  winds down even if the panel fails and `run_observed` returns early.

## Constraints

- Steady-state RAM when not scanning: 0 B.
- Estimated transient RAM while scanning (Evidence):
  - ~2.6 MB PSRAM: 1.02 MB DMA buffer, 1.02 MB CSI backup buffer, ~0.27 MB
    `quirc` 512x512 state, 0.25 MB three preview buffers (slot, staging,
    worker), and 0.06 MB thread stack.
  - ~24 to 28 KB internal DRAM: `quirc` struct ~12 KB, flood-fill ~5.5 KB, and
    CSI, ISP, and LDO handles ~6 to 10 KB.
- Camera thread stack: 64 KiB in PSRAM, zero SPI-flash calls. `just frames`
  does not measure C stack frames, so the camera thread logs
  `uxTaskGetStackHighWaterMark` before it exits.
- `SCAN_TEXT_MAX = 2048` B; `PREVIEW_INTERVAL = 250 ms` (4 fps max);
  `FRAME_TIMEOUT = 1 s`.
- Component pins and licenses (all compatible with MIT OR Apache-2.0):
  - `espressif/esp_sccb_intf` `1.1.*` (Apache-2.0)
  - `espressif/esp_cam_sensor` `2.7.*` (Apache-2.0)
  - `espressif/quirc` `1.2.*` (ISC)
- Required `sdkconfig.defaults` entries: `CONFIG_CAMERA_OV5647=y`,
  `CONFIG_CAMERA_OV5647_MIPI_RAW8_800X640_50FPS=y`,
  `CONFIG_CAMERA_OV5647_MIPI_DEFAULT_FMT_RAW8_800X640_50FPS=y`,
  `CONFIG_ESP_SCCB_TRANS_TIMEOUT_DEFAULT=100`.

## Evidence

- ESP-IDF v5.5.6 refuses to mix legacy `driver/i2c.h` and
  `driver/i2c_master.h` in one image: `"CONFLICT! driver_ng is not allowed to
  be used with this old driver"`. Checked 2026-12-25: ESP-IDF v5.5.6
  `components/driver/i2c/i2c.c:1726-1742`.
- `driver/i2c_master.h` protects each bus with `xSemaphoreCreateBinaryWithCaps`,
  which does not provide priority inheritance. Checked 2026-12-25: ESP-IDF
  v5.5.6 `components/esp_driver_i2c/i2c_master.c:1099-1101`.
- ESP-IDF's OV5647 CSI test configures `TEST_USED_LDO_CHAN_ID 3` at
  `TEST_USED_LDO_VOLTAGE_MV 2500`, `I2C_NUM_0` with SDA GPIO 7 and SCL GPIO 8,
  2-lane MIPI-CSI `MIPI_2lane_24Minput_RAW8_800x640_50fps`, and an 80 MHz ISP
  clock. It then does these in order: stops, disables, and deletes the CSI
  controller, disables and deletes the ISP processor, releases the MIPI LDO
  channel, deinitializes the sensor, and frees the frame buffer. Checked
  2026-12-25: ESP-IDF v5.5.6
  `components/esp_driver_cam/test_apps/csi/main/test_csi_ov5647.c:17-31`,
  `:76-165`.
- `espressif/esp_cam_sensor` `2.7.0` defines `ESP_CAM_SENSOR_EXPOSURE_VAL` as
  `ESP_CAM_SENSOR_CLASS_ID(ESP_CAM_SENSOR_CID_CLASS_3A, 0x02)` and provides
  `CONFIG_CAMERA_OV5647_MIPI_RAW8_800X640_50FPS`
  (`MIPI_2lane_24Minput_RAW8_800x640_50fps`). Its OV5647 driver defaults
  `OV5647_AE_TARGET_DEFAULT` to `0x50` (80) and implements
  `ov5647_set_AE_target` over range 2 to 235, writing registers `0x3a0f`,
  `0x3a10`, `0x3a1b`, `0x3a1e`, `0x3a11`, and `0x3a1f`. Checked 2026-12-25:
  `espressif/esp_cam_sensor` `2.7.0` `include/esp_cam_sensor_types.h:167`,
  `sensors/ov5647/ov5647.c:24`, `:92-140`, `:356-400`, `:432-437`, `:616`.
- The CSI driver stores active controllers in a fixed platform array
  (`s_platform.controllers`) and returns `ESP_ERR_NOT_FOUND` when all slots
  remain claimed. Checked 2026-12-25: ESP-IDF v5.5.6
  `components/esp_driver_cam/csi/src/esp_cam_ctlr_csi.c:72-89`.
- With `bk_buffer_dis` set, when no new transaction buffer is ready, the CSI
  DMA ISR hits `assert(false && "no new buffer, and no driver internal
  buffer")`. Checked 2026-12-25: ESP-IDF v5.5.6
  `components/esp_driver_cam/csi/src/esp_cam_ctlr_csi.c:393-402`.
- The CSI DMA ISR calls `esp_cache_msync` using `ctlr->trans.received_size`
  before it sets `ctlr->trans.received_size = ctlr->fb_size_in_bytes`. Checked
  2026-12-25: ESP-IDF v5.5.6
  `components/esp_driver_cam/csi/src/esp_cam_ctlr_csi.c:412-419`.
- `s_ctlr_csi_stop` returns `ESP_ERR_INVALID_STATE` unless `ctlr->csi_fsm ==
  CSI_FSM_STARTED`. Checked 2026-12-25: ESP-IDF v5.5.6
  `components/esp_driver_cam/csi/src/esp_cam_ctlr_csi.c:608-617`.
- Managed component pins and licenses:
  - `espressif/esp_sccb_intf` `1.1.0` (pin `1.1.*`, Apache-2.0) from
    `espressif/esp-video-components` commit `595d71c4` (`idf_component.yml`,
    `LICENSE`)
  - `espressif/esp_cam_sensor` `2.7.0` (pin `2.7.*`, Apache-2.0) from
    `espressif/esp-video-components` commit `f9414be3` (`idf_component.yml`,
    `LICENSE`)
  - `espressif/quirc` `1.2.0~1` (pin `1.2.*`, ISC) from
    `espressif/idf-extra-components` commit `1d9be763` (`idf_component.yml`,
    `LICENSE`, `quirc/LICENSE`)

  Checked 2026-12-25: ESP Component Registry archives.
- Flash-call audit: no runtime camera init, capture, AE, decode, or teardown
  path makes any SPI-flash, NVS, partition, mmap, or flash-cache-suspend call.
  The audit covered
  `components/esp_driver_i2c/{i2c_master.c,i2c_common.c}`,
  `components/esp_driver_cam/{esp_cam_ctlr.c,csi/src/esp_cam_ctlr_csi.c}`,
  `components/esp_driver_isp/src/`,
  `components/esp_hw_support/ldo/esp_ldo_regulator.c`,
  `espressif/esp_sccb_intf` `1.1.0` (`src/sccb.c`, `sccb_i2c/src/sccb_i2c.c`),
  `espressif/esp_cam_sensor` `2.7.0` (`src/esp_cam_sensor.c`,
  `sensors/ov5647/ov5647.c`), and `espressif/quirc` `1.2.0~1`
  (`CMakeLists.txt:1-5`, compiling only
  `quirc/lib/{decode.c,identify.c,quirc.c,version_db.c}`).
  `esp_cache_msync` only invalidates or writes back the DMA buffer range
  (`components/esp_mm/esp_cache_msync.c:95-158`). Checked 2026-12-25:
  ESP-IDF v5.5.6 and managed component sources.
- `i2c_master_bus_rm_device` checks `status > I2C_STATUS_START` before it
  acquires `bus_lock_mux`
  (`components/esp_driver_i2c/i2c_master.c:1218,1222`), and
  `s_sccb_i2c_destroy` returns early without freeing `io_i2c` if removal fails
  (`espressif/esp_sccb_intf` `1.1.0` `sccb_i2c/src/sccb_i2c.c:193-201`).
  `CONFIG_ESP_SCCB_TRANS_TIMEOUT_DEFAULT` defaults to 500 ms
  (`espressif/esp_sccb_intf` `1.1.0` `Kconfig:5-6`). Checked 2026-12-25:
  ESP-IDF v5.5.6 and managed component sources.

- Live 5x 2.5 s-dwell camera open/close soak on the running mutinynet `remote`
  node image (`9,438,928 B`, 64.30% of the 14,680,064 B slot):
  - All 5 cycles detected `OV5647 at 0x36`, opened `800x640 YUV422
    (1024000 B)` in 70 to 90 ms from sensor detected to session open, and exited
    cleanly with `uxTaskGetStackHighWaterMark` of `62,852` to `62,984 B` free of
    `65,536 B` (2,552 to 2,684 B peak stack used) and zero CSI, I2C, touch, or
    Wi-Fi warnings or errors.
  - During the live `just regtest-send` run (over the first 5 camera sessions
    and 2 Lightning sends, with the node syncing and settling payments over
    Wi-Fi), internal DRAM moved from `258,623 B` free (`212,484 B` lowest) to
    `251,811 B` free (`200,808 B` lowest; low-water mark fell by ~11.7 KB,
    57.8 KB below starting free). PSRAM moved from `20,691,964 B` free
    (`20,627,524 B` lowest) to `20,341,984 B` free (`17,721,104 B` lowest;
    low-water mark fell by ~2.91 MB, 2.97 MB below starting free). Camera stack
    high-water marks were `62,856` to `62,988 B` free of `65,536 B`.

  No session decoded a QR through the lens, so these stack figures exclude
  `quirc_decode`, which holds an 8,896 B `struct datastream` buffer on the
  stack (`espressif/quirc` `1.2.0~1` `lib/decode.c:406,887`, `lib/quirc.h:84`).
  Checked 2026-12-26: board console logs (throwaway 5x open/close `just remote`
  script, not committed, and `just regtest-send`).

## Open Questions

- **Exposure bracket tuning:** whether `[20, 45, 80]` is the optimal
  `AE_TARGET` sequence across dim and bright phone displays and printed paper
  QRs. Settled by timed lens scans on the board.
- **Live lens decode stack, latency, and streaming Wi-Fi coexistence:** camera
  thread `uxTaskGetStackHighWaterMark` with `quirc_decode` active, end-to-end
  lens-to-confirm decode latency across phone screens and paper QRs, and Wi-Fi
  coexistence during sustained multi-second streaming. Settled by manual lens
  scans on the board.
