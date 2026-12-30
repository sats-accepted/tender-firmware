//! Spec 06: transient OV5647 MIPI-CSI camera session, preview downscale, and `quirc` QR decode.

use core::ffi::{CStr, c_int, c_void};
use core::mem::{ManuallyDrop, size_of};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use core::time::Duration;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Instant;

use esp_idf_svc::hal::task::thread::{MallocCap, ThreadSpawnConfiguration};
use esp_idf_svc::sys::{
    MALLOC_CAP_8BIT, MALLOC_CAP_SPIRAM, UBaseType_t, cam_ctlr_color_t_CAM_CTLR_COLOR_YUV422,
    color_raw_element_order_t_COLOR_RAW_ELEMENT_ORDER_BGGR,
    color_raw_element_order_t_COLOR_RAW_ELEMENT_ORDER_GBRG,
    color_raw_element_order_t_COLOR_RAW_ELEMENT_ORDER_GRBG,
    color_raw_element_order_t_COLOR_RAW_ELEMENT_ORDER_RGGB, configTICK_RATE_HZ, esp,
    esp_cam_ctlr_csi_config_t, esp_cam_ctlr_csi_config_t__bindgen_ty_1, esp_cam_ctlr_del,
    esp_cam_ctlr_disable, esp_cam_ctlr_enable, esp_cam_ctlr_error_event_data_t,
    esp_cam_ctlr_evt_cbs_t, esp_cam_ctlr_handle_t, esp_cam_ctlr_receive,
    esp_cam_ctlr_register_event_callbacks, esp_cam_ctlr_start, esp_cam_ctlr_stop,
    esp_cam_ctlr_trans_t, esp_cam_new_csi_ctlr,
    esp_cam_sensor_bayer_pattern_t_ESP_CAM_SENSOR_BAYER_BGGR,
    esp_cam_sensor_bayer_pattern_t_ESP_CAM_SENSOR_BAYER_GBRG,
    esp_cam_sensor_bayer_pattern_t_ESP_CAM_SENSOR_BAYER_GRBG,
    esp_cam_sensor_bayer_pattern_t_ESP_CAM_SENSOR_BAYER_RGGB, esp_cam_sensor_config_t,
    esp_cam_sensor_del_dev, esp_cam_sensor_detect_fn_t, esp_cam_sensor_detect_get_array,
    esp_cam_sensor_device_t, esp_cam_sensor_format_array_t, esp_cam_sensor_format_t,
    esp_cam_sensor_get_name, esp_cam_sensor_ioctl,
    esp_cam_sensor_output_format_t_ESP_CAM_SENSOR_PIXFORMAT_RAW8,
    esp_cam_sensor_output_format_t_ESP_CAM_SENSOR_PIXFORMAT_RAW10,
    esp_cam_sensor_port_t_ESP_CAM_SENSOR_MIPI_CSI, esp_cam_sensor_query_format,
    esp_cam_sensor_set_format, esp_cam_sensor_set_para_value, esp_isp_del_processor,
    esp_isp_disable, esp_isp_enable, esp_isp_new_processor, esp_isp_processor_cfg_t,
    esp_isp_processor_cfg_t__bindgen_ty_1, esp_ldo_acquire_channel, esp_ldo_channel_config_t,
    esp_ldo_channel_config_t_ldo_extra_flags, esp_ldo_channel_handle_t, esp_ldo_release_channel,
    esp_sccb_del_i2c_io, esp_sccb_io_handle_t, heap_caps_aligned_calloc, heap_caps_calloc,
    heap_caps_free, i2c_addr_bit_len_t_I2C_ADDR_BIT_LEN_7, isp_color_range_t_ISP_COLOR_RANGE_FULL,
    isp_color_t_ISP_COLOR_RAW8, isp_color_t_ISP_COLOR_RAW10, isp_color_t_ISP_COLOR_YUV422,
    isp_input_data_source_t_ISP_INPUT_DATA_SOURCE_CSI, isp_proc_handle_t,
    isp_yuv_conv_std_t_ISP_YUV_CONV_STD_BT601, quirc, quirc_begin, quirc_code, quirc_count,
    quirc_data, quirc_decode, quirc_decode_error_t_QUIRC_SUCCESS, quirc_destroy, quirc_end,
    quirc_extract, quirc_new, quirc_resize, sccb_i2c_config_t, sccb_new_i2c_io,
    soc_periph_mipi_csi_phy_clk_src_t_MIPI_CSI_PHY_CLK_SRC_DEFAULT, uxTaskGetStackHighWaterMark,
    vTaskPrioritySet,
};
use tender_fw_board::i2c::Bus;
use tender_fw_ui::{
    CameraError, DecodedPayload, Frame, PREVIEW_PIXELS, PREVIEW_TOP, ROI_SIZE, SCAN_TEXT_MAX,
    ScanText, classify_qr_payload, copy_center_roi_y, downscale_preview_y,
};

const STACK: usize = 64 * 1024;
/// Below UI priority 5 and remote priority 4 (spec 06, Behaviour).
const PRIORITY: u8 = 3;
const SCCB_HZ: u32 = 100_000;
const MIPI_LDO_CHAN: i32 = 3;
const MIPI_LDO_MV: i32 = 2_500;
const ISP_CLK_HZ: u32 = 80_000_000;
const FRAME_ALIGN: usize = 64;
const RECEIVE_TIMEOUT_MS: u32 = 1_000;
const FRAME_TIMEOUT: Duration = Duration::from_secs(1);
/// Sleeps under 1 ms busy-spin (ESP-IDF v5.5.6 `components/newlib/src/time.c:207`).
const POLL_WAIT: Duration = Duration::from_millis(1);
const _: () = assert!(configTICK_RATE_HZ >= 1_000);
const AE_TARGETS: [c_int; 3] = [20, 45, 80];
const FRAMES_PER_AE: u32 = 2;

/// `ESP_CAM_SENSOR_IOC(0x04, sizeof(int))` (`esp_cam_sensor_types.h:126,209`).
const IOC_S_STREAM: u32 = 0x04 | (4 << 16);
/// `ESP_CAM_SENSOR_EXPOSURE_VAL` = `CLASS_ID(CLASS_3A=3, 0x02)` (`esp_cam_sensor_types.h:120,167`).
const CID_EXPOSURE_VAL: u32 = (3 << 16) | 0x02;

static CAMERA_LATCHED_OFF: AtomicBool = AtomicBool::new(false);
static FRAME_COUNT: AtomicU32 = AtomicU32::new(0);
static FRAME_BYTES: AtomicUsize = AtomicUsize::new(0);
static CSI_ERRORS: AtomicU32 = AtomicU32::new(0);

// SAFETY: only updates static lock-free atomics in ISR context.
#[expect(
    unsafe_code,
    reason = "CSI ISR callback required by esp_cam_ctlr_evt_cbs_t"
)]
unsafe extern "C" fn on_trans_finished(
    _handle: esp_cam_ctlr_handle_t,
    trans: *mut esp_cam_ctlr_trans_t,
    _user_data: *mut c_void,
) -> bool {
    if !trans.is_null() {
        // SAFETY: `trans` is valid for the duration of the callback (`esp_cam_ctlr_types.h`).
        let received = unsafe { (*trans).received_size };
        FRAME_BYTES.store(received, Ordering::Relaxed);
    }
    FRAME_COUNT.fetch_add(1, Ordering::Release);
    false
}

// SAFETY: only updates a static lock-free atomic in ISR context.
#[expect(
    unsafe_code,
    reason = "CSI ISR callback required by esp_cam_ctlr_evt_cbs_t"
)]
unsafe extern "C" fn on_error(
    _handle: esp_cam_ctlr_handle_t,
    edata: *const esp_cam_ctlr_error_event_data_t,
    _user_data: *mut c_void,
) -> bool {
    if !edata.is_null() {
        // SAFETY: `edata` is valid for the duration of the callback (`esp_cam_ctlr_types.h`).
        let flags = unsafe { (*edata).csi_host_err_evts };
        CSI_ERRORS.fetch_or(flags, Ordering::Relaxed);
    }
    false
}

/// Terminal event sent from the camera thread to the UI loop.
pub enum Event {
    Decoded(ScanText),
    Failed(CameraError),
}

struct PreviewSlot {
    pixels: Box<[u8]>,
    seq: u32,
}

/// Handle to a running transient camera thread; dropping it signals stop and joins.
pub struct CameraHandle {
    events: Receiver<Event>,
    join: Option<JoinHandle<()>>,
    last_seq: u32,
    preview: Arc<Mutex<PreviewSlot>>,
    staging: Box<[u8]>,
    stop: Arc<AtomicBool>,
}

impl CameraHandle {
    pub fn spawn(bus: Bus) -> Result<Self, CameraError> {
        if CAMERA_LATCHED_OFF.load(Ordering::Acquire) {
            return Err(CameraError::LatchedOff);
        }
        let (tx, events) = mpsc::sync_channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let preview = Arc::new(Mutex::new(PreviewSlot {
            pixels: alloc_preview_buf()?,
            seq: 0,
        }));
        let staging = alloc_preview_buf()?;
        let stop_flag = Arc::clone(&stop);
        let preview_slot = Arc::clone(&preview);
        if let Err(error) = (ThreadSpawnConfiguration {
            name: Some(c"camera"),
            priority: PRIORITY,
            stack_alloc_caps: MallocCap::Spiram | MallocCap::Cap8bit,
            ..Default::default()
        })
        .set()
        {
            log::error!("camera thread config failed: {error}");
            return Err(CameraError::StartFailed);
        }
        let spawned = std::thread::Builder::new()
            .stack_size(STACK)
            .spawn(move || camera_thread(&bus, &stop_flag, &preview_slot, &tx));
        if let Err(error) = ThreadSpawnConfiguration::default().set() {
            log::warn!("restoring default thread spawn config after camera spawn: {error}");
        }
        let join = spawned.map_err(|error| {
            log::error!("spawning camera thread: {error}");
            CameraError::StartFailed
        })?;
        Ok(Self {
            events,
            join: Some(join),
            last_seq: 0,
            preview,
            staging,
            stop,
        })
    }

    pub fn signal_stop(&self) {
        self.stop.store(true, Ordering::Release);
    }

    pub fn is_finished(&self) -> bool {
        self.join.as_ref().is_none_or(JoinHandle::is_finished)
    }

    pub fn try_event(&self) -> Option<Event> {
        self.events.try_recv().ok()
    }

    pub fn preview_seq(&self) -> u32 {
        self.preview
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .seq
    }

    /// Blits the latest grayscale preview into rows `PREVIEW_TOP..PREVIEW_TOP + PREVIEW_HEIGHT`.
    #[inline(never)]
    pub fn blit_preview(&mut self, frame: &mut Frame) -> u32 {
        {
            let mut slot = self.preview.lock().unwrap_or_else(PoisonError::into_inner);
            if slot.seq != 0 && slot.seq != self.last_seq {
                core::mem::swap(&mut slot.pixels, &mut self.staging);
                self.last_seq = slot.seq;
            }
        }
        if self.last_seq == 0 {
            return 0;
        }
        frame.blit_luma_rows(PREVIEW_TOP, &self.staging);
        self.last_seq
    }
}

impl Drop for CameraHandle {
    fn drop(&mut self) {
        self.signal_stop();
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

struct DecodePriorityGuard;

impl DecodePriorityGuard {
    fn lower() -> Self {
        // SAFETY: `null_mut()` targets the calling task, and priority 0 is valid (`FreeRTOS.h`).
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        unsafe {
            vTaskPrioritySet(ptr::null_mut(), 0);
        }
        Self
    }
}

impl Drop for DecodePriorityGuard {
    fn drop(&mut self) {
        // SAFETY: `null_mut()` targets the calling task, and `PRIORITY` is within `configMAX_PRIORITIES`.
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        unsafe {
            vTaskPrioritySet(ptr::null_mut(), UBaseType_t::from(PRIORITY));
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum CsiState {
    Created,
    Enabled,
    Started,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum CsiTeardown {
    Clean,
    DmaStillActive,
}

struct CsiGuard {
    handle: esp_cam_ctlr_handle_t,
    state: CsiState,
}

impl CsiGuard {
    fn teardown(&mut self) -> CsiTeardown {
        if self.handle.is_null() {
            return CsiTeardown::Clean;
        }
        if self.state == CsiState::Started {
            // SAFETY: `self.handle` is in `CSI_FSM_STARTED` (`esp_cam_ctlr_csi.c:608-617`).
            #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
            let status = unsafe { esp_cam_ctlr_stop(self.handle) };
            if let Err(error) = esp!(status) {
                log::error!("stopping CSI controller failed; latching camera off: {error}");
                CAMERA_LATCHED_OFF.store(true, Ordering::Release);
                self.handle = ptr::null_mut();
                return CsiTeardown::DmaStillActive;
            }
            self.state = CsiState::Enabled;
        }
        if self.state == CsiState::Enabled {
            // SAFETY: `self.handle` is enabled and not started.
            #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
            let status = unsafe { esp_cam_ctlr_disable(self.handle) };
            if let Err(error) = esp!(status) {
                log::warn!("disabling CSI controller: {error}");
            }
            self.state = CsiState::Created;
        }
        // SAFETY: `self.handle` is stopped and disabled.
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        let status = unsafe { esp_cam_ctlr_del(self.handle) };
        if let Err(error) = esp!(status) {
            // Controller remains claimed in ESP-IDF's platform table (`esp_cam_ctlr_csi.c:72-89`).
            log::error!("deleting CSI controller failed; latching camera off: {error}");
            CAMERA_LATCHED_OFF.store(true, Ordering::Release);
        }
        self.handle = ptr::null_mut();
        CsiTeardown::Clean
    }
}

impl Drop for CsiGuard {
    fn drop(&mut self) {
        let _ = self.teardown();
    }
}

struct IspGuard {
    enabled: bool,
    handle: isp_proc_handle_t,
}

impl Drop for IspGuard {
    fn drop(&mut self) {
        if self.handle.is_null() {
            return;
        }
        if self.enabled {
            // SAFETY: `self.handle` is live and enabled.
            #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
            let status = unsafe { esp_isp_disable(self.handle) };
            if let Err(error) = esp!(status) {
                log::warn!("disabling ISP processor: {error}");
            }
        }
        // SAFETY: `self.handle` is live and disabled.
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        let status = unsafe { esp_isp_del_processor(self.handle) };
        if let Err(error) = esp!(status) {
            log::warn!("deleting ISP processor: {error}");
        }
    }
}

struct LdoGuard {
    handle: esp_ldo_channel_handle_t,
}

impl LdoGuard {
    fn acquire(chan_id: i32, voltage_mv: i32) -> Result<Self, CameraError> {
        let config = esp_ldo_channel_config_t {
            chan_id,
            voltage_mv,
            flags: esp_ldo_channel_config_t_ldo_extra_flags::default(),
        };
        let mut handle: esp_ldo_channel_handle_t = ptr::null_mut();
        // SAFETY: `config` selects LDO channel 3 at 2,500 mV for `VDD_MIPI_DPHY`.
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        let status = unsafe { esp_ldo_acquire_channel(&raw const config, &raw mut handle) };
        esp!(status).map_err(|error| {
            log::error!("acquiring MIPI D-PHY LDO channel {chan_id}: {error}");
            CameraError::StartFailed
        })?;
        Ok(Self { handle })
    }
}

impl Drop for LdoGuard {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `self.handle` came from `esp_ldo_acquire_channel`.
            #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
            let status = unsafe { esp_ldo_release_channel(self.handle) };
            if let Err(error) = esp!(status) {
                log::warn!("releasing MIPI D-PHY LDO channel: {error}");
            }
        }
    }
}

struct FrameBuf {
    len: usize,
    ptr: *mut c_void,
}

impl FrameBuf {
    fn alloc(len: usize) -> Result<Self, CameraError> {
        if len == 0 {
            log::error!("camera frame buffer length must be non-zero");
            return Err(CameraError::StartFailed);
        }
        // SAFETY: `FRAME_ALIGN` is a non-zero power of two and `len > 0` (`heap_caps.c:484-507`).
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        let ptr = unsafe {
            heap_caps_aligned_calloc(FRAME_ALIGN, 1, len, MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT)
        };
        if ptr.is_null() || !(ptr as usize).is_multiple_of(FRAME_ALIGN) {
            if !ptr.is_null() {
                // SAFETY: `ptr` came from `heap_caps_aligned_calloc` above.
                #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
                unsafe {
                    heap_caps_free(ptr);
                }
            }
            log::error!("allocating {len} B {FRAME_ALIGN}-byte-aligned PSRAM frame buffer failed");
            return Err(CameraError::StartFailed);
        }
        Ok(Self { len, ptr })
    }
}

impl Drop for FrameBuf {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` came from `heap_caps_aligned_calloc`.
            #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
            unsafe {
                heap_caps_free(self.ptr);
            }
        }
    }
}

struct SensorGuard {
    bus: Bus,
    dev: Option<*mut esp_cam_sensor_device_t>,
    sccb: Option<esp_sccb_io_handle_t>,
    streaming: bool,
}

impl SensorGuard {
    fn close(&mut self) {
        if self.streaming
            && let Some(dev) = self.dev
        {
            let mut off: i32 = 0;
            // SAFETY: `dev` is live and `IOC_S_STREAM` takes `*mut i32`.
            #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
            let status =
                unsafe { esp_cam_sensor_ioctl(dev, IOC_S_STREAM, ptr::from_mut(&mut off).cast()) };
            if let Err(error) = esp!(status) {
                log::warn!("stopping camera sensor stream: {error}");
            }
            self.streaming = false;
        }
        if let Some(dev) = self.dev.take() {
            // SAFETY: `dev` was returned by the sensor detect function.
            #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
            let status = unsafe { esp_cam_sensor_del_dev(dev) };
            if let Err(error) = esp!(status) {
                log::warn!("deleting camera sensor device: {error}");
            }
        }
        if let Some(sccb) = self.sccb.take() {
            // Serialize `i2c_master_bus_rm_device` against touch reads (`i2c_master.c:1218`).
            let status = self.bus.with_bus_idle(|_| {
                // SAFETY: `sccb` came from `sccb_new_i2c_io` and no sensor device owns it.
                #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
                unsafe {
                    esp_sccb_del_i2c_io(sccb)
                }
            });
            if let Err(error) = esp!(status) {
                log::warn!("deleting camera SCCB handle: {error}");
            }
        }
    }
}

impl Drop for SensorGuard {
    fn drop(&mut self) {
        self.close();
    }
}

struct QuircCtx {
    code: *mut quirc_code,
    data: *mut quirc_data,
    q: *mut quirc,
}

impl QuircCtx {
    fn new(width: usize, height: usize) -> Result<Self, CameraError> {
        let w = c_int::try_from(width).map_err(|_| CameraError::StartFailed)?;
        let h = c_int::try_from(height).map_err(|_| CameraError::StartFailed)?;
        // SAFETY: `quirc_new` takes no arguments and returns either null or a live recognizer.
        #[expect(unsafe_code, reason = "espressif/quirc C API")]
        let q = unsafe { quirc_new() };
        if q.is_null() {
            log::error!("quirc_new returned null");
            return Err(CameraError::StartFailed);
        }
        // SAFETY: `q` is live; resizes internal image buffers to `w x h`.
        #[expect(unsafe_code, reason = "espressif/quirc C API")]
        let rc = unsafe { quirc_resize(q, w, h) };
        if rc != 0 {
            // SAFETY: `q` was returned non-null by `quirc_new` and has not been destroyed.
            #[expect(unsafe_code, reason = "espressif/quirc C API")]
            unsafe {
                quirc_destroy(q);
            }
            log::error!("quirc_resize({w}, {h}) failed");
            return Err(CameraError::StartFailed);
        }
        // SAFETY: non-zero struct sizes; `heap_caps_calloc` returns zeroed aligned memory or null.
        #[expect(unsafe_code, reason = "PSRAM allocation for quirc scratch structs")]
        let (code, data) = unsafe {
            let code = heap_caps_calloc(
                1,
                size_of::<quirc_code>(),
                MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT,
            )
            .cast::<quirc_code>();
            let data = heap_caps_calloc(
                1,
                size_of::<quirc_data>(),
                MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT,
            )
            .cast::<quirc_data>();
            (code, data)
        };
        if code.is_null() || data.is_null() {
            // SAFETY: each non-null pointer was just allocated above and is freed once.
            #[expect(unsafe_code, reason = "cleanup after failed PSRAM allocation")]
            unsafe {
                if !code.is_null() {
                    heap_caps_free(code.cast());
                }
                if !data.is_null() {
                    heap_caps_free(data.cast());
                }
                quirc_destroy(q);
            }
            log::error!("allocating quirc scratch structs in PSRAM failed");
            return Err(CameraError::StartFailed);
        }
        Ok(Self { code, data, q })
    }
}

impl Drop for QuircCtx {
    fn drop(&mut self) {
        // SAFETY: all pointers came from `QuircCtx::new`.
        #[expect(unsafe_code, reason = "espressif/quirc cleanup")]
        unsafe {
            heap_caps_free(self.code.cast());
            heap_caps_free(self.data.cast());
            quirc_destroy(self.q);
        }
    }
}

struct CameraSession {
    csi: CsiGuard,
    frame_buf: ManuallyDrop<FrameBuf>,
    height: usize,
    in_flight: Option<u32>,
    isp: ManuallyDrop<IspGuard>,
    ldo: ManuallyDrop<LdoGuard>,
    quirc: QuircCtx,
    sensor: SensorGuard,
    width: usize,
}

impl Drop for CameraSession {
    fn drop(&mut self) {
        // Keep `isp`, `ldo`, and `frame_buf` alive if DMA could not be stopped.
        if self.csi.teardown() == CsiTeardown::DmaStillActive {
            return;
        }
        // SAFETY: CSI stopped cleanly, so DMA no longer touches ISP, LDO, or `frame_buf`.
        #[expect(
            unsafe_code,
            reason = "ordered ManuallyDrop teardown for DMA resources"
        )]
        unsafe {
            ManuallyDrop::drop(&mut self.isp);
            ManuallyDrop::drop(&mut self.ldo);
        }
        self.sensor.close();
        // SAFETY: CSI, ISP, LDO, and sensor are stopped before freeing the frame buffer.
        #[expect(unsafe_code, reason = "ordered ManuallyDrop teardown for DMA buffer")]
        unsafe {
            ManuallyDrop::drop(&mut self.frame_buf);
        }
    }
}

#[inline(never)]
fn camera_thread(
    bus: &Bus,
    stop: &AtomicBool,
    preview: &Mutex<PreviewSlot>,
    tx: &SyncSender<Event>,
) {
    let mut session = match open(bus) {
        Ok(session) => session,
        Err(error) => {
            let _ = tx.try_send(Event::Failed(error));
            log_stack_high_water();
            return;
        }
    };
    let outcome = run_session(&mut session, stop, preview);
    drop(session);
    if let Some(event) = outcome {
        let _ = tx.try_send(event);
    }
    log_stack_high_water();
}

#[inline(never)]
fn log_stack_high_water() {
    // SAFETY: null handle measures the calling camera thread's remaining stack bytes.
    #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
    let free = unsafe { uxTaskGetStackHighWaterMark(ptr::null_mut()) };
    log::info!("camera thread exiting: stack high-water mark {free} B free of {STACK} B");
}

fn alloc_preview_buf() -> Result<Box<[u8]>, CameraError> {
    let mut buf = Vec::new();
    buf.try_reserve_exact(PREVIEW_PIXELS).map_err(|error| {
        log::error!("allocating {PREVIEW_PIXELS} B preview buffer failed: {error}");
        CameraError::StartFailed
    })?;
    buf.resize(PREVIEW_PIXELS, 0);
    Ok(buf.into_boxed_slice())
}

#[inline(never)]
fn run_session(
    session: &mut CameraSession,
    stop: &AtomicBool,
    preview: &Mutex<PreviewSlot>,
) -> Option<Event> {
    CSI_ERRORS.store(0, Ordering::Relaxed);
    let mut preview_buf = match alloc_preview_buf() {
        Ok(buf) => buf,
        Err(error) => return Some(Event::Failed(error)),
    };
    let mut frames_seen: u32 = 0;
    let mut ae_idx: usize = 0;
    while !stop.load(Ordering::Acquire) {
        let Some(received) = session.capture_frame(stop) else {
            continue;
        };
        if stop.load(Ordering::Acquire) {
            return None;
        }
        // SAFETY: Acquire on `FRAME_COUNT` follows `esp_cache_msync(M2C)` (`esp_cam_ctlr_csi.c:413`),
        // `in_flight` is cleared (CSI uses its backup buffer), and `received <= frame_buf.len`.
        #[expect(unsafe_code, reason = "reading completed DMA frame buffer")]
        let yuv422 =
            unsafe { core::slice::from_raw_parts(session.frame_buf.ptr.cast::<u8>(), received) };
        downscale_preview_y(yuv422, session.width, session.height, &mut preview_buf);
        {
            let mut slot = preview.lock().unwrap_or_else(PoisonError::into_inner);
            core::mem::swap(&mut slot.pixels, &mut preview_buf);
            slot.seq = slot.seq.wrapping_add(1).max(1);
        }
        if let Some(event) = session.decode_roi(yuv422) {
            return Some(event);
        }
        frames_seen = frames_seen.wrapping_add(1);
        if frames_seen.is_multiple_of(FRAMES_PER_AE) {
            ae_idx = (ae_idx + 1) % AE_TARGETS.len();
            if let (Some(dev), Some(&target)) = (session.sensor.dev, AE_TARGETS.get(ae_idx)) {
                set_ae_target(dev, target);
            }
        }
    }
    None
}

#[inline(never)]
fn open(bus: &Bus) -> Result<CameraSession, CameraError> {
    let ldo = LdoGuard::acquire(MIPI_LDO_CHAN, MIPI_LDO_MV)?;
    let mut sensor = detect_sensor(bus)?;
    let dev = sensor.dev.ok_or(CameraError::SensorMissing)?;
    let fmt = pick_format(dev)?;
    let width = usize::from(fmt.width);
    let height = usize::from(fmt.height);
    if width < ROI_SIZE || height < ROI_SIZE {
        log::error!("camera format {width}x{height} smaller than {ROI_SIZE}x{ROI_SIZE} ROI");
        return Err(CameraError::StartFailed);
    }
    if let Some(&target) = AE_TARGETS.first() {
        set_ae_target(dev, target);
    }
    // SAFETY: selected format is MIPI-CSI.
    #[expect(unsafe_code, reason = "reading MIPI union variant for MIPI format")]
    let mipi = unsafe { fmt.__bindgen_anon_1.mipi_info };
    let (isp_in_color, bayer_order) = isp_input_from_format(&fmt)?;
    let lane_num = u8::try_from(mipi.lane_num)
        .ok()
        .filter(|&n| n > 0)
        .ok_or_else(|| {
            log::error!("invalid MIPI lane count: {}", mipi.lane_num);
            CameraError::StartFailed
        })?;
    let lane_mbps = i32::try_from(mipi.mipi_clk / 1_000_000)
        .ok()
        .filter(|&m| m > 0)
        .ok_or_else(|| {
            log::error!("invalid MIPI bitrate: {} Hz", mipi.mipi_clk);
            CameraError::StartFailed
        })?;
    let csi = open_csi(
        u32::from(fmt.width),
        u32::from(fmt.height),
        lane_num,
        lane_mbps,
    )?;
    let isp = open_isp(
        u32::from(fmt.width),
        u32::from(fmt.height),
        isp_in_color,
        bayer_order,
        mipi.line_sync_en,
    )?;
    let frame_bytes = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(2))
        .ok_or_else(|| {
            log::error!("camera frame size overflow for {width}x{height}");
            CameraError::StartFailed
        })?;
    let frame_buf = FrameBuf::alloc(frame_bytes)?;
    let quirc = QuircCtx::new(ROI_SIZE, ROI_SIZE)?;
    let mut stream_on: i32 = 1;
    // SAFETY: `dev` is live and `IOC_S_STREAM` reads a 4-byte `c_int` (`esp_cam_sensor_types.h:209`).
    #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
    let status =
        unsafe { esp_cam_sensor_ioctl(dev, IOC_S_STREAM, ptr::from_mut(&mut stream_on).cast()) };
    esp!(status).map_err(|error| {
        log::error!("starting camera sensor stream: {error}");
        CameraError::StartFailed
    })?;
    sensor.streaming = true;
    let mut csi = csi;
    // SAFETY: ISP and sensor are enabled before starting CSI DMA.
    #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
    let status = unsafe { esp_cam_ctlr_start(csi.handle) };
    esp!(status).map_err(|error| {
        log::error!("starting CSI controller: {error}");
        CameraError::StartFailed
    })?;
    csi.state = CsiState::Started;
    log::info!("camera session open: {width}x{height} YUV422 ({frame_bytes} B)");
    Ok(CameraSession {
        csi,
        frame_buf: ManuallyDrop::new(frame_buf),
        height,
        in_flight: None,
        isp: ManuallyDrop::new(isp),
        ldo: ManuallyDrop::new(ldo),
        quirc,
        sensor,
        width,
    })
}

#[inline(never)]
fn detect_sensor(bus: &Bus) -> Result<SensorGuard, CameraError> {
    let mut start: *mut esp_cam_sensor_detect_fn_t = ptr::null_mut();
    let mut end: *mut esp_cam_sensor_detect_fn_t = ptr::null_mut();
    // SAFETY: `start` and `end` are valid aligned out-pointers for the linker-section bounds.
    #[expect(unsafe_code, reason = "esp_cam_sensor C API")]
    unsafe {
        esp_cam_sensor_detect_get_array(&raw mut start, &raw mut end);
    }
    let mut cur = start;
    while cur < end {
        // SAFETY: `cur` lies within `[start, end)` from `esp_cam_sensor_detect_get_array`.
        #[expect(unsafe_code, reason = "iterating static sensor detect table")]
        let entry = unsafe {
            let item = *cur;
            cur = cur.add(1);
            item
        };
        if entry.port != esp_cam_sensor_port_t_ESP_CAM_SENSOR_MIPI_CSI {
            continue;
        }
        let sccb_cfg = sccb_i2c_config_t {
            dev_addr_length: i2c_addr_bit_len_t_I2C_ADDR_BIT_LEN_7,
            device_address: entry.sccb_addr,
            scl_speed_hz: SCCB_HZ,
            addr_bits_width: 0,
            val_bits_width: 0,
        };
        let mut sccb: esp_sccb_io_handle_t = ptr::null_mut();
        // Serialize `i2c_master_bus_rm_device` on OOM path against touch reads (`i2c_master.c:1210,1218`).
        let status = bus.with_bus_idle(|handle| {
            // SAFETY: `handle` is live for the lifetime of `bus`.
            #[expect(unsafe_code, reason = "esp_sccb_intf C API")]
            unsafe {
                sccb_new_i2c_io(handle, &raw const sccb_cfg, &raw mut sccb)
            }
        });
        if let Err(error) = esp!(status) {
            log::warn!("sccb_new_i2c_io({:#04x}): {error}", entry.sccb_addr);
            continue;
        }
        let mut cam_cfg = esp_cam_sensor_config_t {
            sccb_handle: sccb,
            reset_pin: -1,
            pwdn_pin: -1,
            xclk_pin: -1,
            xclk_freq_hz: 0,
            sensor_port: entry.port,
        };
        // SAFETY: union holds the `detect` callback registered by `ESP_CAM_SENSOR_DETECT_FN`.
        #[expect(unsafe_code, reason = "calling esp_cam_sensor detect callback")]
        let dev = unsafe {
            entry
                .__bindgen_anon_1
                .detect
                .map_or(ptr::null_mut(), |f| f(ptr::from_mut(&mut cam_cfg).cast()))
        };
        if !dev.is_null() {
            // SAFETY: `dev` is a valid device returned by `detect`.
            #[expect(unsafe_code, reason = "reading detected sensor name")]
            let name = unsafe {
                let raw = esp_cam_sensor_get_name(dev);
                if raw.is_null() {
                    "unknown"
                } else {
                    CStr::from_ptr(raw).to_str().unwrap_or("non-utf8")
                }
            };
            log::info!("camera sensor detected: {name} at {:#04x}", entry.sccb_addr);
            return Ok(SensorGuard {
                bus: bus.clone(),
                dev: Some(dev),
                sccb: Some(sccb),
                streaming: false,
            });
        }
        let del_status = bus.with_bus_idle(|_| {
            // SAFETY: `sccb` came from `sccb_new_i2c_io` and no device owns it.
            #[expect(unsafe_code, reason = "esp_sccb_intf cleanup")]
            unsafe {
                esp_sccb_del_i2c_io(sccb)
            }
        });
        if let Err(error) = esp!(del_status) {
            log::warn!("deleting unused camera SCCB handle: {error}");
        }
    }
    Err(CameraError::SensorMissing)
}

#[inline(never)]
fn pick_format(dev: *mut esp_cam_sensor_device_t) -> Result<esp_cam_sensor_format_t, CameraError> {
    let mut array = esp_cam_sensor_format_array_t {
        count: 0,
        format_array: ptr::null(),
    };
    // SAFETY: `dev` is live and `array` is initialized.
    #[expect(unsafe_code, reason = "esp_cam_sensor C API")]
    let status = unsafe { esp_cam_sensor_query_format(dev, &raw mut array) };
    esp!(status).map_err(|error| {
        log::error!("querying camera sensor formats: {error}");
        CameraError::StartFailed
    })?;
    if array.count == 0 || array.format_array.is_null() {
        log::error!("camera sensor reported no formats (count={})", array.count);
        return Err(CameraError::StartFailed);
    }
    // SAFETY: `format_array` holds `count` elements per `esp_cam_sensor_query_format`.
    #[expect(unsafe_code, reason = "slicing static sensor format table")]
    let formats = unsafe { core::slice::from_raw_parts(array.format_array, array.count as usize) };
    let selected = formats
        .iter()
        .find(|fmt| fmt.width == 800 && fmt.height == 640)
        .ok_or_else(|| {
            log::error!("camera sensor missing required 800x640 format");
            CameraError::StartFailed
        })?;
    // SAFETY: `selected` points into the sensor's static format table.
    #[expect(unsafe_code, reason = "esp_cam_sensor C API")]
    let status = unsafe { esp_cam_sensor_set_format(dev, ptr::from_ref(selected)) };
    esp!(status).map_err(|error| {
        log::error!("setting camera sensor format: {error}");
        CameraError::StartFailed
    })?;
    Ok(*selected)
}

fn set_ae_target(dev: *mut esp_cam_sensor_device_t, target: c_int) {
    let mut value = target;
    // SAFETY: `dev` is live and `CID_EXPOSURE_VAL` takes a `c_int` (`ov5647.c:432`).
    #[expect(unsafe_code, reason = "esp_cam_sensor C API")]
    let status = unsafe {
        esp_cam_sensor_set_para_value(
            dev,
            CID_EXPOSURE_VAL,
            ptr::from_mut(&mut value).cast(),
            size_of::<c_int>(),
        )
    };
    if let Err(error) = esp!(status) {
        log::warn!("setting OV5647 AE target {target}: {error}");
    }
}

#[inline(never)]
fn open_csi(
    width: u32,
    height: u32,
    lane_num: u8,
    lane_mbps: i32,
) -> Result<CsiGuard, CameraError> {
    // Keep default `bk_buffer_dis = 0`: disabling it asserts in the DMA ISR (`esp_cam_ctlr_csi.c:393-402`).
    let csi_cfg = esp_cam_ctlr_csi_config_t {
        ctlr_id: 0,
        clk_src: soc_periph_mipi_csi_phy_clk_src_t_MIPI_CSI_PHY_CLK_SRC_DEFAULT,
        h_res: width,
        v_res: height,
        data_lane_num: lane_num,
        lane_bit_rate_mbps: lane_mbps,
        input_data_color_type: cam_ctlr_color_t_CAM_CTLR_COLOR_YUV422,
        output_data_color_type: cam_ctlr_color_t_CAM_CTLR_COLOR_YUV422,
        queue_items: 2,
        __bindgen_anon_1: esp_cam_ctlr_csi_config_t__bindgen_ty_1::default(),
    };
    let mut handle: esp_cam_ctlr_handle_t = ptr::null_mut();
    // SAFETY: `csi_cfg` is initialized for MIPI-CSI controller 0.
    #[expect(unsafe_code, reason = "esp_driver_cam C API")]
    let status = unsafe { esp_cam_new_csi_ctlr(&raw const csi_cfg, &raw mut handle) };
    esp!(status).map_err(|error| {
        log::error!("creating CSI controller: {error}");
        CameraError::StartFailed
    })?;
    let mut csi = CsiGuard {
        handle,
        state: CsiState::Created,
    };
    let cbs = esp_cam_ctlr_evt_cbs_t {
        on_get_new_trans: None,
        on_trans_finished: Some(on_trans_finished),
        on_error: Some(on_error),
    };
    // SAFETY: callbacks only update static atomics and `user_data` is null.
    #[expect(unsafe_code, reason = "esp_driver_cam C API")]
    let status = unsafe {
        esp_cam_ctlr_register_event_callbacks(csi.handle, &raw const cbs, ptr::null_mut())
    };
    esp!(status).map_err(|error| {
        log::error!("registering CSI callbacks: {error}");
        CameraError::StartFailed
    })?;
    // SAFETY: `csi.handle` is initialized.
    #[expect(unsafe_code, reason = "esp_driver_cam C API")]
    let status = unsafe { esp_cam_ctlr_enable(csi.handle) };
    esp!(status).map_err(|error| {
        log::error!("enabling CSI controller: {error}");
        CameraError::StartFailed
    })?;
    csi.state = CsiState::Enabled;
    Ok(csi)
}

#[inline(never)]
fn open_isp(
    width: u32,
    height: u32,
    input_color: u32,
    bayer_order: u32,
    line_sync: bool,
) -> Result<IspGuard, CameraError> {
    let isp_cfg = esp_isp_processor_cfg_t {
        clk_src: 0,
        clk_hz: ISP_CLK_HZ,
        input_data_source: isp_input_data_source_t_ISP_INPUT_DATA_SOURCE_CSI,
        input_data_color_type: input_color,
        output_data_color_type: isp_color_t_ISP_COLOR_YUV422,
        has_line_start_packet: line_sync,
        has_line_end_packet: line_sync,
        h_res: width,
        v_res: height,
        bayer_order,
        yuv_range: isp_color_range_t_ISP_COLOR_RANGE_FULL,
        yuv_std: isp_yuv_conv_std_t_ISP_YUV_CONV_STD_BT601,
        dma_burst_size: 0,
        intr_priority: 0,
        flags: esp_isp_processor_cfg_t__bindgen_ty_1::default(),
    };
    let mut handle: isp_proc_handle_t = ptr::null_mut();
    // SAFETY: `isp_cfg` matches CSI input and YUV422 output on P4 rev v1.3.
    #[expect(unsafe_code, reason = "esp_driver_isp C API")]
    let status = unsafe { esp_isp_new_processor(&raw const isp_cfg, &raw mut handle) };
    esp!(status).map_err(|error| {
        log::error!("creating ISP processor: {error}");
        CameraError::StartFailed
    })?;
    let mut isp = IspGuard {
        enabled: false,
        handle,
    };
    // SAFETY: `isp.handle` is initialized.
    #[expect(unsafe_code, reason = "esp_driver_isp C API")]
    let status = unsafe { esp_isp_enable(isp.handle) };
    esp!(status).map_err(|error| {
        log::error!("enabling ISP processor: {error}");
        CameraError::StartFailed
    })?;
    isp.enabled = true;
    Ok(isp)
}

fn isp_input_from_format(fmt: &esp_cam_sensor_format_t) -> Result<(u32, u32), CameraError> {
    let isp_color = match fmt.format {
        x if x == esp_cam_sensor_output_format_t_ESP_CAM_SENSOR_PIXFORMAT_RAW8 => {
            isp_color_t_ISP_COLOR_RAW8
        }
        x if x == esp_cam_sensor_output_format_t_ESP_CAM_SENSOR_PIXFORMAT_RAW10 => {
            isp_color_t_ISP_COLOR_RAW10
        }
        other => {
            log::error!("unsupported camera sensor pixel format: {other}");
            return Err(CameraError::StartFailed);
        }
    };
    if fmt.isp_info.is_null() {
        log::error!("camera sensor format missing ISP metadata");
        return Err(CameraError::StartFailed);
    }
    // SAFETY: `isp_info` is non-null and points to static sensor ISP metadata.
    #[expect(unsafe_code, reason = "reading sensor Bayer pattern")]
    let pattern = unsafe { (*fmt.isp_info).isp_v1_info.bayer_type };
    let bayer = match pattern {
        x if x == esp_cam_sensor_bayer_pattern_t_ESP_CAM_SENSOR_BAYER_BGGR => {
            color_raw_element_order_t_COLOR_RAW_ELEMENT_ORDER_BGGR
        }
        x if x == esp_cam_sensor_bayer_pattern_t_ESP_CAM_SENSOR_BAYER_GBRG => {
            color_raw_element_order_t_COLOR_RAW_ELEMENT_ORDER_GBRG
        }
        x if x == esp_cam_sensor_bayer_pattern_t_ESP_CAM_SENSOR_BAYER_GRBG => {
            color_raw_element_order_t_COLOR_RAW_ELEMENT_ORDER_GRBG
        }
        x if x == esp_cam_sensor_bayer_pattern_t_ESP_CAM_SENSOR_BAYER_RGGB => {
            color_raw_element_order_t_COLOR_RAW_ELEMENT_ORDER_RGGB
        }
        other => {
            log::error!("unsupported camera sensor Bayer pattern: {other}");
            return Err(CameraError::StartFailed);
        }
    };
    Ok((isp_color, bayer))
}

impl CameraSession {
    #[inline(never)]
    fn capture_frame(&mut self, stop: &AtomicBool) -> Option<usize> {
        let prev_count = if let Some(prev) = self.in_flight {
            prev
        } else {
            let prev = FRAME_COUNT.load(Ordering::Acquire);
            // Set `received_size` before DMA ISR calls `esp_cache_msync` (`esp_cam_ctlr_csi.c:412-419`).
            let mut trans = esp_cam_ctlr_trans_t {
                buffer: self.frame_buf.ptr,
                buflen: self.frame_buf.len,
                received_size: self.frame_buf.len,
            };
            // SAFETY: `self.frame_buf.ptr` is 64-byte aligned in PSRAM for `self.frame_buf.len` bytes
            // and no receive transaction is currently in flight.
            #[expect(unsafe_code, reason = "esp_driver_cam C API")]
            let status = unsafe {
                esp_cam_ctlr_receive(self.csi.handle, &raw mut trans, RECEIVE_TIMEOUT_MS)
            };
            if let Err(error) = esp!(status) {
                log::warn!("camera receive failed: {error}");
                std::thread::sleep(POLL_WAIT);
                return None;
            }
            self.in_flight = Some(prev);
            prev
        };
        let waited = Instant::now();
        while FRAME_COUNT.load(Ordering::Acquire) == prev_count {
            if stop.load(Ordering::Acquire) {
                return None;
            }
            if waited.elapsed() >= FRAME_TIMEOUT {
                log::warn!(
                    "camera frame timed out (csi_err={:#x}); keeping receive in flight",
                    CSI_ERRORS.load(Ordering::Relaxed)
                );
                return None;
            }
            std::thread::sleep(POLL_WAIT);
        }
        self.in_flight = None;
        Some(FRAME_BYTES.load(Ordering::Relaxed).min(self.frame_buf.len))
    }

    #[inline(never)]
    fn decode_roi(&mut self, yuv422: &[u8]) -> Option<Event> {
        let mut w: c_int = 0;
        let mut h: c_int = 0;
        // SAFETY: `self.quirc.q` is resized to `ROI_SIZE x ROI_SIZE`.
        #[expect(unsafe_code, reason = "espressif/quirc C API")]
        let buf = unsafe { quirc_begin(self.quirc.q, &raw mut w, &raw mut h) };
        if buf.is_null()
            || w.cast_unsigned() as usize != ROI_SIZE
            || h.cast_unsigned() as usize != ROI_SIZE
        {
            return None;
        }
        let roi_pixels = ROI_SIZE * ROI_SIZE;
        // SAFETY: `buf` points to `ROI_SIZE * ROI_SIZE` writable bytes until `quirc_end`.
        #[expect(unsafe_code, reason = "copying ROI luma bytes into quirc buffer")]
        let dst = unsafe { core::slice::from_raw_parts_mut(buf, roi_pixels) };
        if !copy_center_roi_y(yuv422, self.width, self.height, dst) {
            return None;
        }
        let _prio = DecodePriorityGuard::lower();
        // SAFETY: `dst` was populated above and `self.quirc.q` is live.
        #[expect(unsafe_code, reason = "espressif/quirc C API")]
        let count = unsafe {
            quirc_end(self.quirc.q);
            quirc_count(self.quirc.q)
        };
        for idx in 0..count {
            // SAFETY: `idx` is in `0..count`; `code` and `data` are valid PSRAM structs.
            #[expect(unsafe_code, reason = "espressif/quirc C API")]
            let err = unsafe {
                quirc_extract(self.quirc.q, idx, self.quirc.code);
                quirc_decode(self.quirc.code, self.quirc.data)
            };
            if err != quirc_decode_error_t_QUIRC_SUCCESS {
                continue;
            }
            if let Some(event) = read_decoded_payload(self.quirc.data) {
                return Some(event);
            }
        }
        None
    }
}

fn read_decoded_payload(data: *const quirc_data) -> Option<Event> {
    // SAFETY: `data` was populated by `quirc_decode` returning `QUIRC_SUCCESS`.
    #[expect(unsafe_code, reason = "reading decoded quirc payload")]
    let (raw_len, payload_bytes) = unsafe {
        let raw_len = (*data).payload_len;
        (raw_len, &(*data).payload)
    };
    let Ok(len) = usize::try_from(raw_len) else {
        log::warn!("quirc returned negative payload length {raw_len}");
        return None;
    };
    if len > SCAN_TEXT_MAX || len > payload_bytes.len() {
        log::info!("camera decoded oversized QR ({len} B)");
        return Some(Event::Failed(CameraError::TooLong));
    }
    let slice = payload_bytes.get(..len)?;
    match classify_qr_payload(slice) {
        DecodedPayload::Empty => None,
        DecodedPayload::Failed(error) => {
            log::info!("camera rejected QR ({len} B): {error}");
            Some(Event::Failed(error))
        }
        DecodedPayload::Valid(scan) => {
            log::info!("camera decoded QR ({} B)", scan.as_str().len());
            Some(Event::Decoded(scan))
        }
    }
}
