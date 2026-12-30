//! Spec 01, Boundaries & constraints: the panel, an ST7796 on SPI2, and its backlight.

use core::ptr;

use esp_idf_svc::hal::delay::{BLOCK, Delay};
use esp_idf_svc::hal::gpio::{
    Gpio20, Gpio21, Gpio23, Gpio26, Gpio27, Gpio28, GpioError, Output, PinDriver,
};
use esp_idf_svc::hal::spi::config::{Config, DriverConfig, MODE_3};
use esp_idf_svc::hal::spi::{Dma, SPI2, SpiDeviceDriver, SpiDriver};
use esp_idf_svc::hal::units::FromValueType;
use esp_idf_svc::sys::{
    EspError, SPI_TRANS_USE_TXDATA, esp, spi_device_get_trans_result, spi_device_handle_t,
    spi_device_polling_transmit, spi_device_queue_trans, spi_transaction_t,
    spi_transaction_t__bindgen_ty_1, spi_transaction_t__bindgen_ty_2,
};
use mipidsi::interface::{SpiError, SpiInterface};
use mipidsi::models::ST7796;
use mipidsi::options::{ColorInversion, ColorOrder, Orientation, Rotation};
use mipidsi::{Builder, InitError};
use tender_fw_ui::{BePacker, Slot, TransferQueue, Update, stream_double_buffered};

use crate::dma::{self, DmaBuf};

/// The bytes per DMA transfer: 64-byte-aligned and within the P4's 32,767 B DMA limit
/// (`spi_reg.h:495`).
const TRANSFER: usize = 16 * 1024;
const SPI_QUEUE_DEPTH: usize = 2;
/// MIPI DCS commands sent directly after `mipidsi` initialises the ST7796 (`mipidsi 0.10.0`
/// `src/models.rs:63-112`).
const CMD_SLPIN: u8 = 0x10;
const CMD_SLPOUT: u8 = 0x11;
const CMD_CASET: u8 = 0x2A;
const CMD_RASET: u8 = 0x2B;
const CMD_RAMWR: u8 = 0x2C;
/// Required wait after `SLPIN` / `SLPOUT` (`mipidsi 0.10.0` `src/models.rs:81-103`).
const SLEEP_WAIT_US: u32 = 120_000;

type Spi = SpiDeviceDriver<'static, SpiDriver<'static>>;
type Pin = PinDriver<'static, Output>;
type PanelError = SpiError<esp_idf_svc::hal::spi::SpiError, GpioError>;

/// The panel's pins, as the board's schematic wires them (spec 01, External evidence).
pub struct Pins {
    pub backlight: Gpio28<'static>,
    pub cs: Gpio23<'static>,
    pub dc: Gpio26<'static>,
    pub mosi: Gpio20<'static>,
    pub reset: Gpio27<'static>,
    pub sclk: Gpio21<'static>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommandPhase {
    Args,
    DcHigh,
    DcLow,
    Opcode,
}

impl core::fmt::Display for CommandPhase {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Args => f.write_str("arguments"),
            Self::DcHigh => f.write_str("DC high"),
            Self::DcLow => f.write_str("DC low"),
            Self::Opcode => f.write_str("opcode"),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CommandError {
    #[error("driving GPIO 26 ({phase}) for DCS command {cmd:#04x}")]
    Dc {
        cmd: u8,
        phase: CommandPhase,
        #[source]
        source: EspError,
    },
    #[error("sending DCS command {cmd:#04x} ({phase}) over SPI2")]
    Spi {
        cmd: u8,
        phase: CommandPhase,
        #[source]
        source: EspError,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum StreamError {
    #[error("SPI2 returned a DMA descriptor out of FIFO order")]
    OutOfOrder,
    #[error("attempted to reuse an in-flight SPI2 DMA slot")]
    SlotInFlight,
    #[error("streaming pixel DMA over SPI2")]
    Spi(#[source] EspError),
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("taking the backlight's pin, GPIO 28")]
    Backlight(#[source] EspError),
    #[error("allocating the panel's SPI DMA buffer")]
    Buffer(#[source] dma::Error),
    #[error("sending a panel command")]
    Command(#[source] CommandError),
    #[error("taking the data/command pin, GPIO 26")]
    Dc(#[source] EspError),
    #[error("initialising the ST7796: {0:?}")]
    Init(InitError<PanelError, GpioError>),
    #[error("streaming pixels to the panel")]
    Pixels(#[source] StreamError),
    #[error("taking the panel's reset pin, GPIO 27")]
    Reset(#[source] EspError),
    #[error("putting the panel to sleep")]
    Sleep(#[source] CommandError),
    #[error("starting SPI2 for the panel")]
    Spi(#[source] EspError),
    #[error("turning the backlight off")]
    TurnOff(#[source] EspError),
    #[error("turning the backlight on")]
    TurnOn(#[source] EspError),
    #[error("waking the panel")]
    Wake(#[source] CommandError),
}

#[derive(Clone, Copy)]
enum TxInline {
    Four([u8; 4]),
    One(u8),
}

/// Mutably borrows `Panel`'s DMA buffers and local `spi_transaction_t` descriptors; drains any
/// remaining queued SPI2 DMA transactions on drop before descriptors or buffers leave scope.
struct InFlight<'a> {
    buf_a: &'a mut DmaBuf,
    buf_b: &'a mut DmaBuf,
    handle: spi_device_handle_t,
    in_use_a: bool,
    in_use_b: bool,
    newest: Option<Slot>,
    oldest: Option<Slot>,
    queued: u8,
    trans_a: &'a mut spi_transaction_t,
    trans_b: &'a mut spi_transaction_t,
}

impl<'a> InFlight<'a> {
    const fn new(
        handle: spi_device_handle_t,
        buf_a: &'a mut DmaBuf,
        buf_b: &'a mut DmaBuf,
        trans_a: &'a mut spi_transaction_t,
        trans_b: &'a mut spi_transaction_t,
    ) -> Self {
        Self {
            buf_a,
            buf_b,
            handle,
            in_use_a: false,
            in_use_b: false,
            newest: None,
            oldest: None,
            queued: 0,
            trans_a,
            trans_b,
        }
    }

    const fn slot_in_use(&self, slot: Slot) -> bool {
        match slot {
            Slot::A => self.in_use_a,
            Slot::B => self.in_use_b,
        }
    }

    const fn set_slot_in_use(&mut self, slot: Slot, used: bool) {
        match slot {
            Slot::A => self.in_use_a = used,
            Slot::B => self.in_use_b = used,
        }
    }
}

impl TransferQueue for InFlight<'_> {
    type Error = StreamError;

    fn fill_and_queue(
        &mut self,
        slot: Slot,
        packer: &mut BePacker<'_>,
    ) -> Result<bool, Self::Error> {
        if self.slot_in_use(slot) {
            return Err(StreamError::SlotInFlight);
        }
        let (buf, trans) = match slot {
            Slot::A => (&mut *self.buf_a, &mut *self.trans_a),
            Slot::B => (&mut *self.buf_b, &mut *self.trans_b),
        };
        let len = packer.fill(buf);
        if len == 0 {
            return Ok(false);
        }
        // Full rebuild resets `rxlength = 0`: ESP-IDF full-duplex `check_trans_valid` writes
        // `rxlength = length` in place and rejects a shorter trailing chunk (`spi_master.c:1126,1151`).
        *trans = spi_transaction_t {
            flags: 0,
            length: len * 8,
            rxlength: 0,
            __bindgen_anon_1: spi_transaction_t__bindgen_ty_1 {
                tx_buffer: buf.as_ptr().cast(),
            },
            __bindgen_anon_2: spi_transaction_t__bindgen_ty_2 {
                rx_buffer: ptr::null_mut(),
            },
            ..Default::default()
        };
        // SAFETY: queue depth is 2 (`queued < 2`), `trans`/`buf` live until drained (`Drop`),
        // `spi_bus_lock_bg_request` always returns `ESP_OK` (`spi_bus_lock.c:826-830`), `user` is null.
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        let status = unsafe { spi_device_queue_trans(self.handle, ptr::from_mut(trans), BLOCK) };
        esp!(status).map_err(StreamError::Spi)?;
        self.set_slot_in_use(slot, true);
        if self.oldest.is_none() {
            self.oldest = Some(slot);
        } else {
            self.newest = Some(slot);
        }
        self.queued += 1;
        Ok(true)
    }

    fn wait_one(&mut self) -> Result<(), Self::Error> {
        let mut done = ptr::null_mut();
        // SAFETY: `queued > 0`, non-null `handle`, `NO_RETURN_RESULT` unset, `BLOCK` never times
        // out, so `xQueueReceive` always pops and cleans up one entry (`spi_master.c:1327-1338`).
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        let status = unsafe { spi_device_get_trans_result(self.handle, &raw mut done, BLOCK) };
        self.queued -= 1;
        let expected_slot = self.oldest.take();
        self.oldest = self.newest.take();
        if let Some(slot) = expected_slot {
            self.set_slot_in_use(slot, false);
        }
        esp!(status).map_err(StreamError::Spi)?;
        let expected_ptr = match expected_slot {
            None => return Err(StreamError::OutOfOrder),
            Some(Slot::A) => ptr::from_mut(&mut *self.trans_a),
            Some(Slot::B) => ptr::from_mut(&mut *self.trans_b),
        };
        if done != expected_ptr {
            return Err(StreamError::OutOfOrder);
        }
        Ok(())
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        while self.queued > 0 {
            let _ = self.wait_one();
        }
    }
}

/// Dark until its first frame is sent.
pub struct Panel {
    // Declared first so the backlight goes dark before SPI teardown.
    backlight: Pin,
    dc: Pin,
    lit: bool,
    // Held so GPIO 27 stays driven high instead of floating to its 10 kΩ pull-down.
    _reset: Option<Pin>,
    sleeping: bool,
    // Declared before `buf_a`/`buf_b`: Rust drops fields in order, so the SPI device is removed
    // before its DMA buffers are freed.
    spi: Spi,
    buf_a: DmaBuf,
    buf_b: DmaBuf,
}

impl Panel {
    /// Initialises the panel as Waveshare's BSP does (spec 01, External evidence), unlit.
    pub(crate) fn new(spi: SPI2<'static>, pins: Pins) -> Result<Self, Error> {
        let backlight = PinDriver::output(pins.backlight).map_err(Error::Backlight)?;
        let spi = SpiDeviceDriver::new_single(
            spi,
            pins.sclk,
            pins.mosi,
            Option::<esp_idf_svc::hal::gpio::AnyIOPin>::None,
            Some(pins.cs),
            &DriverConfig::new().dma(Dma::Auto(TRANSFER)),
            &Config::new()
                .baudrate(80.MHz().into())
                .data_mode(MODE_3)
                .polling(false)
                .queue_size(SPI_QUEUE_DEPTH)
                .write_only(true),
        )
        .map_err(Error::Spi)?;
        let dc = PinDriver::output(pins.dc).map_err(Error::Dc)?;
        let reset = PinDriver::output(pins.reset).map_err(Error::Reset)?;
        let mut buf_a = DmaBuf::zeroed(TRANSFER).map_err(Error::Buffer)?;
        let buf_b = DmaBuf::zeroed(TRANSFER).map_err(Error::Buffer)?;
        let (spi, dc, reset) = {
            let display = Builder::new(ST7796, SpiInterface::new(spi, dc, &mut buf_a))
                .reset_pin(reset)
                .color_order(ColorOrder::Bgr)
                .invert_colors(ColorInversion::Inverted)
                .orientation(Orientation {
                    rotation: Rotation::Deg0,
                    mirrored: true,
                })
                .init(&mut Delay::new_default())
                .map_err(Error::Init)?;
            let (di, _, reset) = display.release();
            let (spi, dc) = di.release();
            (spi, dc, reset)
        };
        Ok(Self {
            backlight,
            dc,
            lit: false,
            _reset: reset,
            sleeping: false,
            spi,
            buf_a,
            buf_b,
        })
    }

    /// Lights the backlight after the first update, which must be whole.
    pub fn show(&mut self, update: Update<'_>) -> Result<(), Error> {
        let region = update.region();
        self.send_command(CMD_CASET, Some(range_args(region.left(), region.right())))
            .map_err(Error::Command)?;
        self.send_command(CMD_RASET, Some(range_args(region.top(), region.bottom())))
            .map_err(Error::Command)?;
        self.send_command(CMD_RAMWR, None).map_err(Error::Command)?;
        self.stream_pixels(update).map_err(Error::Pixels)?;
        if !self.lit {
            self.backlight.set_high().map_err(Error::TurnOn)?;
            self.lit = true;
        }
        Ok(())
    }

    /// Turns the backlight off, then puts the panel to sleep.
    pub fn sleep(&mut self) -> Result<(), Error> {
        if !self.sleeping {
            self.backlight.set_low().map_err(Error::TurnOff)?;
            self.lit = false;
            self.send_command(CMD_SLPIN, None).map_err(Error::Sleep)?;
            Delay::new_default().delay_us(SLEEP_WAIT_US);
            self.sleeping = true;
        }
        Ok(())
    }

    /// Wakes the panel, still dark: the next [`Self::show`], which must be whole, lights it.
    pub fn wake(&mut self) -> Result<(), Error> {
        if self.sleeping {
            self.send_command(CMD_SLPOUT, None).map_err(Error::Wake)?;
            Delay::new_default().delay_us(SLEEP_WAIT_US);
            self.sleeping = false;
        }
        Ok(())
    }

    fn send_command(&mut self, cmd: u8, args: Option<[u8; 4]>) -> Result<(), CommandError> {
        let handle = self.spi.device();
        self.dc.set_low().map_err(|source| CommandError::Dc {
            cmd,
            phase: CommandPhase::DcLow,
            source,
        })?;
        send_inline(handle, TxInline::One(cmd)).map_err(|source| CommandError::Spi {
            cmd,
            phase: CommandPhase::Opcode,
            source,
        })?;
        self.dc.set_high().map_err(|source| CommandError::Dc {
            cmd,
            phase: CommandPhase::DcHigh,
            source,
        })?;
        if let Some(args) = args {
            send_inline(handle, TxInline::Four(args)).map_err(|source| CommandError::Spi {
                cmd,
                phase: CommandPhase::Args,
                source,
            })?;
        }
        Ok(())
    }

    fn stream_pixels(&mut self, update: Update<'_>) -> Result<(), StreamError> {
        let handle = self.spi.device();
        // Declared before `in_flight`: reverse drop order drains DMA before these leave scope.
        let mut trans_a = spi_transaction_t::default();
        let mut trans_b = spi_transaction_t::default();
        let mut in_flight = InFlight::new(
            handle,
            &mut self.buf_a,
            &mut self.buf_b,
            &mut trans_a,
            &mut trans_b,
        );
        stream_double_buffered(update.be_packer(), &mut in_flight)
    }
}

const fn range_args(start: u16, end: u16) -> [u8; 4] {
    let [start_hi, start_lo] = start.to_be_bytes();
    let [end_hi, end_lo] = end.to_be_bytes();
    [start_hi, start_lo, end_hi, end_lo]
}

fn send_inline(handle: spi_device_handle_t, payload: TxInline) -> Result<(), EspError> {
    let (data, length) = match payload {
        TxInline::Four(bytes) => (bytes, 32),
        TxInline::One(byte) => ([byte, 0, 0, 0], 8),
    };
    let mut trans = spi_transaction_t {
        flags: SPI_TRANS_USE_TXDATA,
        length,
        rxlength: 0,
        __bindgen_anon_1: spi_transaction_t__bindgen_ty_1 { tx_data: data },
        __bindgen_anon_2: spi_transaction_t__bindgen_ty_2 {
            rx_buffer: ptr::null_mut(),
        },
        ..Default::default()
    };
    // SAFETY: `handle` has no queued transactions in flight, `length` is 8 or 32 bits (within
    // `spi_master.c:1123,1145`), and `user` is null so `esp-idf-hal`'s `spi_notify` is a no-op.
    #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
    let status = unsafe { spi_device_polling_transmit(handle, &raw mut trans) };
    esp!(status)
}
