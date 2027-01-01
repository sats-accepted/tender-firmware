# Spec 06: Camera and QR scanning

## Motivation

To send a Lightning payment from the board, you need a way to read a BOLT 11
invoice or BIP 321 URI without typing a long bech32 string on a 3.5-inch
screen. Wi-Fi setup reads a network's QR code the same way (spec 02). The board includes a MIPI-CSI connector wired to an OV5647 sensor. The
sensor shares `I2C0` with the FT6336 touch controller.

The camera runs only while the scan screen is open. If the pipeline stayed alive
for the whole boot, it would hold roughly 2.6 MB of PSRAM, 24 to 28 KB of
internal DRAM, and the MIPI D-PHY LDO continuously, for a screen that most boots
never open.

**Rejected: permanent camera initialisation.** It holds ~2.6 MB PSRAM, 24 to
28 KB internal DRAM, and continuous LDO power even when no scan is active. A
transient RAII session keeps steady-state camera RAM at zero.

**Rejected: disabling the CSI backup buffer (`bk_buffer_dis = 1`).** It would
save the 1.02 MB backup buffer, but it triggers `assert(false)` inside
ESP-IDF's DMA ISR whenever the single frame buffer is held during `quirc` decode
at 50 fps (External evidence).

**Rejected: keeping legacy `driver/i2c.h` beside `esp_sccb_intf`.** ESP-IDF
v5.5.6 refuses to run both legacy `driver/i2c.h` and `driver/i2c_master.h` in
the same image and aborts on startup (External evidence). `tender-fw-board` drives
touch through `driver/i2c_master.h`, so both devices share one `I2C0` bus
handle.

**Rejected: an intermediate 512x512 ROI copy buffer.** The Y channel is copied
directly into the buffer that `quirc_begin` returns, avoiding an extra 256 KB
allocation.

**Rejected: a single thread priority for both I2C and `quirc` decode.** `quirc`
at priority 3 can starve Lightning tasks at priority 0 and the idle task
watchdog. SCCB I2C calls at priority 0 risk priority inversion on
`i2c_master`'s binary semaphore against priority-5 UI touch reads (External
evidence).

## Behaviour

- **Transient RAII lifecycle:** camera hardware is initialised only when the UI
  enters a camera screen: `PayScreen::Camera` (spec 01), `SweepScreen::Camera`
  (spec 01), or setup's camera (spec 02). It is torn down immediately on QR
  decode, on leaving the screen (`Back`, `Networks`, `Type address`, a lock), on
  the send or auto-sweep screen's 60 s scan timeout or a remote `scan` command
  (spec 05), or on a node halt. Steady-state camera RAM is zero when not
  scanning.
- **Capture pipeline:** OV5647 (`0x36` on shared `I2C0` SCCB at 100 kHz)
  streams 800x640 RAW8 at 50 fps over MIPI-CSI into the ESP32-P4 ISP (80 MHz,
  full-range BT.601). The ISP outputs YUV422 into a 64-byte-aligned PSRAM DMA
  buffer (`800 * 640 * 2 = 1,024,000 B`). The central 512x512 Y-channel ROI
  (`x = 144..656`, `y = 64..576`) is written directly into `quirc_begin` before
  `quirc_end`, `quirc_extract`, and `quirc_decode`.
- **Bracketed exposure:** the session cycles OV5647 `CID_EXPOSURE_VAL`
  (`AE_TARGET`) across `[20, 45, 80]` every two captured frames, letting one
  frame settle after each step so bright phone screens and matte paper QRs both
  decode without manual adjustment.
- **CSI backup buffer and cache invalidation:** the CSI controller keeps its
  internal backup buffer enabled (`bk_buffer_dis = 0`). Before every
  `esp_cam_ctlr_receive` call, `trans.received_size` is set to `frame_bytes` so
  the DMA ISR invalidates the full frame buffer before the CPU reads it
  (External evidence).
- **Bounded QR payload:** `SCAN_TEXT_MAX = 2048` bytes. Payloads over 2,048
  bytes fail cleanly as `CameraError::TooLong`, and invalid UTF-8 as
  `CameraError::NotUtf8`.
- **Priority split around decode:** the camera thread spawns with a 64 KiB
  PSRAM stack at priority 3 (below UI priority 5 and remote priority 4) and
  immediately restores `ThreadSpawnConfiguration::default().set()`. It runs
  SCCB setup, AE updates, frame capture, and teardown at priority 3, lowering
  to priority 0 via `vTaskPrioritySet(null_mut(), 0)` only around CPU-bound
  `quirc_end`, `quirc_extract`, and `quirc_decode`, with an RAII guard
  restoring priority 3 afterward.
- **PSRAM stack flash rule:** because its stack lives in PSRAM, the camera
  thread calls no NVS or SPI-flash API (spec 00, Boundaries & constraints). Its
  driver boundary is limited to `i2c_master`, `esp_cam_sensor`, `esp_cam_ctlr`,
  `esp_isp`, `esp_ldo`, and `quirc` (External evidence).
- **Single-owner panel and non-blocking reap:** the UI thread keeps exclusive
  ownership of the panel and touch controller. Leaving a camera screen sets
  the stop flag and moves `CameraHandle` into a reaping slot without blocking
  on `join()`; subsequent 20 ms UI passes poll `is_finished()` and join when
  done. `CameraHandle::Drop` also sets the stop flag, so an early UI error
  return shuts down the camera thread cleanly. Re-entering a camera screen
  while a prior session is still reaping shows the `"Point at a QR code"`
  placeholder until the reap completes, keeping the screen single-state and
  pure (spec 01). `FRAME_TIMEOUT = 1 s` bounds only the
  frame-capture wait; if the thread is mid-`quirc` decode at priority 0,
  higher-priority tasks can delay exit past 1 s.
- **Viewfinder preview rate cap:** the UI composites the camera screen in
  order: base screen, 320x256 greyscale preview at `y = 64..320`, and ROI
  corner guide. A new preview on an unchanged model is patched, under the
  guide, into the preview rows of the frame last sent, and only those rows are
  sent (spec 01). Preview blits are capped at `PREVIEW_INTERVAL = 250 ms`
  (4 fps max) so they do not interfere with C6 Wi-Fi over SPI2 (spec 01,
  Boundaries & constraints).

## Failure modes

- **State-tracked CSI teardown (`CsiGuard`):** tracks `Created`, `Enabled`, and
  `Started`:
  - calls `esp_cam_ctlr_stop` only when `Started`, avoiding
    `ESP_ERR_INVALID_STATE` (External evidence);
  - calls `esp_cam_ctlr_disable` only when `Enabled` or after a clean stop
    from `Started`;
  - calls `esp_cam_ctlr_del` unless `stop` failed on a `Started` controller.
    If `del` fails after a clean stop, sets global `CAMERA_LATCHED_OFF` because
    the controller remains claimed in ESP-IDF's platform table (External
    evidence).
- **DMA-active stop failure:** if `esp_cam_ctlr_stop` fails on a `Started`
  controller, the session logs an error and sets global `CAMERA_LATCHED_OFF`,
  so all subsequent opens return `CameraError::LatchedOff` until reboot. The
  session leaves `isp`, `ldo`, and `frame_buf` inside `ManuallyDrop` without
  dropping them so live DMA never writes into freed PSRAM or unpowered ISP or
  D-PHY hardware; `sensor` and `quirc` are dropped safely.
- **Normal teardown order:**
  1. `csi` (`stop`, `disable`, `del`)
  2. `isp` (`esp_isp_disable`, `esp_isp_del_processor`)
  3. `ldo` (`esp_ldo_release_channel`)
  4. `sensor` (`IOC_S_STREAM = 0`, `esp_cam_sensor_del_dev`,
     `esp_sccb_del_i2c_io`)
  5. `frame_buf` (`heap_caps_free`)
  6. `quirc` (`quirc_destroy` and `heap_caps_free` of PSRAM-allocated
     `quirc_code` and `quirc_data`) (External evidence)
- **Sensor missing or init failure:** returns a structured `CameraError`, and
  the UI moves to `CameraFailed` (`"Can't scan"`) with `Back`, `Type address`,
  and `Scan again` on send (spec 01), `Back` and `Scan again` on auto-sweep
  (spec 01), or `Back` and `Networks` in setup (spec 02).
- **Frame timeout (`FRAME_TIMEOUT = 1 s`):** keeps the CSI receive transaction
  in flight and never requeues `frame_buf` until `FRAME_COUNT` advances,
  preventing DMA from overwriting memory the CPU is reading. A stalled sensor
  retries until the screen is left.
- **Scan timeout (60 s, send and auto-sweep screens):** the UI stops the camera
  thread without blocking and moves to `CameraFailed` (`"No QR code found"`).
- **Oversized or non-UTF-8 QR:** tears down the session and moves to
  `CameraFailed`, without truncating or passing invalid bytes to the parser.
- **Early UI exit:** `CameraHandle::Drop` signals `stop`, winding down the
  camera thread even if the panel fails and `run_observed` returns early.

## Boundaries & constraints

Owns: the transient camera session; MIPI-CSI, ISP, LDO, OV5647, and `quirc`
integration; preview frame generation; and camera thread lifecycle.

Does not own: `I2C0` master bus creation and teardown (`tender-fw-board`), the
FT6336 touch controller, panel ownership, UI state transitions (spec 01), or
BOLT 11 and BIP 321 parsing (Tender).

Shares: `I2C0` on GPIO 7 (SDA) and GPIO 8 (SCL) with the FT6336 touch
controller (`0x38`) through `driver/i2c_master.h` with a 100 ms transaction
timeout. `tender_fw_board::i2c::BusInner::io_lock` serialises `sccb_new_i2c_io` and
`esp_sccb_del_i2c_io` (via `Bus::with_bus_idle`) against FT6336 touch
transfers, because `i2c_master_bus_rm_device` checks bus status before taking
`bus_lock_mux` (External evidence). SCCB register transfers rely on ESP-IDF's
internal `bus_lock_mux` with `CONFIG_ESP_SCCB_TRANS_TIMEOUT_DEFAULT=100`.

Assumes: an OV5647 MIPI-CSI camera module, internal LDO channel 3 at 2,500 mV
supplying `VDD_MIPI_DPHY`, and no concurrent SPI-flash call from the camera
thread. The UI-only binary passes no bus (`bus: None`). `tender-fw-updater` is a
separate crate and links no camera components.

Constraints:
- Steady-state RAM when not scanning: 0 B.
- Estimated transient RAM while scanning:
  - ~2.6 MB PSRAM (1.02 MB DMA buffer, 1.02 MB CSI backup buffer, ~0.27 MB
    `quirc` 512x512 state, 0.25 MB three preview buffers, 0.06 MB thread stack);
  - ~24 to 28 KB internal DRAM (`quirc` struct ~12 KB, flood-fill ~5.5 KB,
    CSI/ISP/LDO handles ~6 to 10 KB).
- Camera thread stack: 64 KiB in PSRAM, zero SPI-flash calls. Because
  `just frames` does not measure C stack frames, the camera thread logs
  `uxTaskGetStackHighWaterMark` before exiting.
- `SCAN_TEXT_MAX = 2048` B; `PREVIEW_INTERVAL = 250 ms` (4 fps max);
  `FRAME_TIMEOUT = 1 s`.
- Component pins and licences (compatible with MIT OR Apache-2.0):
  - `espressif/esp_sccb_intf` `1.1.*` (Apache-2.0)
  - `espressif/esp_cam_sensor` `2.7.*` (Apache-2.0)
  - `espressif/quirc` `1.2.*` (ISC)
- Required `sdkconfig.defaults` entries: `CONFIG_CAMERA_OV5647=y`,
  `CONFIG_CAMERA_OV5647_MIPI_RAW8_800X640_50FPS=y`,
  `CONFIG_CAMERA_OV5647_MIPI_DEFAULT_FMT_RAW8_800X640_50FPS=y`,
  `CONFIG_ESP_SCCB_TRANS_TIMEOUT_DEFAULT=100`.

## External evidence

### ESP-IDF v5.5.6

- **I2C driver conflict and locking:** mixing legacy `driver/i2c.h` and
  `driver/i2c_master.h` aborts at startup (`CONFLICT! driver_ng is not allowed
  to be used with this old driver`, `components/driver/i2c/i2c.c:1726-1742`).
  `driver/i2c_master.h` uses `xSemaphoreCreateBinaryWithCaps` (no priority
  inheritance, `components/esp_driver_i2c/i2c_master.c:1099-1101`), and
  `i2c_master_bus_rm_device` checks `status > I2C_STATUS_START` before taking
  `bus_lock_mux` (`i2c_master.c:1218,1222`). Checked 2026-12-25.
- **OV5647 CSI reference pipeline and teardown:** ESP-IDF's CSI test uses LDO
  channel 3 at 2,500 mV, `I2C_NUM_0` (SDA GPIO 7, SCL GPIO 8), 2-lane MIPI-CSI
  `MIPI_2lane_24Minput_RAW8_800x640_50fps`, and an 80 MHz ISP clock, and tears
  down in order: CSI (`stop`, `disable`, `del`), ISP (`disable`, `del`), LDO
  release, sensor deinit, frame buffer free. Checked 2026-12-25: ESP-IDF v5.5.6
  `components/esp_driver_cam/test_apps/csi/main/test_csi_ov5647.c:17-31`,
  `:76-165`.
- **CSI controller state and DMA ISR hazards:** active controllers live in a
  fixed platform array (`s_platform.controllers`), returning `ESP_ERR_NOT_FOUND`
  when all slots remain claimed (`esp_cam_ctlr_csi.c:72-89`). With
  `bk_buffer_dis` set and no queued transaction buffer, the DMA ISR hits
  `assert(false)` ("no new buffer, and no driver internal buffer", `:393-402`).
  The DMA ISR calls `esp_cache_msync` using `ctlr->trans.received_size` before
  setting it to `ctlr->fb_size_in_bytes` (`:412-419`). `s_ctlr_csi_stop`
  returns `ESP_ERR_INVALID_STATE` unless `csi_fsm == CSI_FSM_STARTED`
  (`:608-617`). Checked 2026-12-25: ESP-IDF v5.5.6
  `components/esp_driver_cam/csi/src/esp_cam_ctlr_csi.c`.
- **Flash-call audit:** no runtime init, capture, AE, or teardown path in
  `esp_driver_i2c` (`i2c_master.c`, `i2c_common.c`), `esp_driver_cam`
  (`esp_cam_ctlr.c`, `csi/src/esp_cam_ctlr_csi.c`), `esp_driver_isp/src/`,
  `components/esp_hw_support/ldo/esp_ldo_regulator.c`, or
  `components/esp_mm/esp_cache_msync.c:95-158` (which only invalidates or
  writes back the DMA buffer range) calls SPI-flash, NVS, partition, mmap, or
  flash-cache-suspend APIs. Checked 2026-12-25: ESP-IDF v5.5.6.

### espressif/esp_sccb_intf 1.1.0

- Licence: Apache-2.0 (`espressif/esp-video-components` commit `595d71c4`,
  `LICENSE`). Checked 2026-12-25.
- `s_sccb_i2c_destroy` returns early without freeing `io_i2c` if device removal
  fails (`sccb_i2c/src/sccb_i2c.c:193-201`).
  `CONFIG_ESP_SCCB_TRANS_TIMEOUT_DEFAULT` defaults to 500 ms (`Kconfig:5-6`).
  No runtime path in `src/sccb.c` or `sccb_i2c/src/sccb_i2c.c` calls
  SPI-flash, NVS, partition, mmap, or flash-cache-suspend APIs. Checked
  2026-12-25: ESP Component Registry archive.

### espressif/esp_cam_sensor 2.7.0

- Licence: Apache-2.0 (`espressif/esp-video-components` commit `f9414be3`,
  `LICENSE`). Checked 2026-12-25.
- Defines `ESP_CAM_SENSOR_EXPOSURE_VAL` (`ESP_CAM_SENSOR_CID_CLASS_3A`, `0x02`)
  and `CONFIG_CAMERA_OV5647_MIPI_RAW8_800X640_50FPS`. OV5647 defaults
  `OV5647_AE_TARGET_DEFAULT` to `0x50` (80) and implements
  `ov5647_set_AE_target` over range 2 to 235 (registers `0x3a0f`, `0x3a10`,
  `0x3a1b`, `0x3a1e`, `0x3a11`, `0x3a1f`). No runtime path in
  `src/esp_cam_sensor.c` or `sensors/ov5647/ov5647.c` calls SPI-flash, NVS,
  partition, mmap, or flash-cache-suspend APIs. Checked 2026-12-25: ESP
  Component Registry archive (`include/esp_cam_sensor_types.h:167`,
  `sensors/ov5647/ov5647.c:24`, `:92-140`, `:356-400`, `:432-437`, `:616`).

### espressif/quirc 1.2.0~1

- Licence: ISC (`espressif/idf-extra-components` commit `1d9be763`,
  `quirc/LICENSE`). Checked 2026-12-25.
- Compiles only `quirc/lib/{decode.c,identify.c,quirc.c,version_db.c}` (no
  runtime path calls SPI-flash, NVS, partition, mmap, or flash-cache-suspend
  APIs; `CMakeLists.txt:1-5`). `quirc_decode` allocates an 8,896 B
  `struct datastream` on the stack (`lib/decode.c:406,887`, `lib/quirc.h:84`).
  Checked 2026-12-25: ESP Component Registry archive.

## Open questions

- **Exposure bracket tuning:** whether `[20, 45, 80]` is the optimal
  `AE_TARGET` sequence across dim and bright phone displays and printed paper
  QRs. Settled by timed lens scans on the board.
- **Live lens decode stack, latency, and streaming Wi-Fi coexistence:** camera
  thread `uxTaskGetStackHighWaterMark` with `quirc_decode` active, end-to-end
  lens-to-confirm decode latency across phone screens and paper QRs, and Wi-Fi
  coexistence during sustained multi-second streaming. Settled by manual lens
  scans on the board.
