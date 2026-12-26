//! Spec 01, Boundaries: I2C0 master bus on GPIO 7 and 8 through ESP-IDF's `driver/i2c_master.h`.

use core::ptr;
use std::sync::{Arc, Mutex, PoisonError};

use embedded_hal::i2c::{ErrorKind, ErrorType, I2c, Operation, SevenBitAddress};
use esp_idf_svc::hal::gpio::{Gpio7, Gpio8};
use esp_idf_svc::hal::i2c::I2C0;
use esp_idf_svc::sys::{
    EspError, esp, i2c_addr_bit_len_t_I2C_ADDR_BIT_LEN_7, i2c_del_master_bus, i2c_device_config_t,
    i2c_device_config_t__bindgen_ty_1, i2c_master_bus_add_device, i2c_master_bus_config_t,
    i2c_master_bus_config_t__bindgen_ty_1, i2c_master_bus_config_t__bindgen_ty_2,
    i2c_master_bus_handle_t, i2c_master_bus_rm_device, i2c_master_dev_handle_t, i2c_master_receive,
    i2c_master_transmit, i2c_master_transmit_receive, i2c_new_master_bus, i2c_port_t_I2C_NUM_0,
    soc_periph_i2c_clk_src_t_I2C_CLK_SRC_DEFAULT,
};

/// Limit on each driver wait: 10 `FreeRTOS` ticks at ESP-IDF's 100 Hz default
/// (`i2c_master.c:1012`, `components/freertos/Kconfig:37`).
pub(crate) const I2C_TIMEOUT_MS: i32 = 100;
const SDA_PIN: i32 = 7;
const SCL_PIN: i32 = 8;
/// Standard I2C module clock glitch filter (`driver/i2c_master.h:31`).
const GLITCH_FILTER: u8 = 7;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("I2C0 device at {expected:#04x} addressed as {got:#04x}")]
    AddressMismatch { expected: u8, got: u8 },
    #[error("reading {len} B from I2C0 address {address:#04x}")]
    Read {
        address: u8,
        len: usize,
        #[source]
        source: EspError,
    },
    #[error("unsupported {operations}-operation I2C0 transaction at {address:#04x}")]
    UnsupportedTransaction { address: u8, operations: usize },
    #[error("writing {len} B to I2C0 address {address:#04x}")]
    Write {
        address: u8,
        len: usize,
        #[source]
        source: EspError,
    },
    #[error("writing {write_len} B and reading {read_len} B at I2C0 address {address:#04x}")]
    WriteRead {
        address: u8,
        read_len: usize,
        #[source]
        source: EspError,
        write_len: usize,
    },
}

impl embedded_hal::i2c::Error for Error {
    fn kind(&self) -> ErrorKind {
        ErrorKind::Other
    }
}

struct BusInner {
    handle: i2c_master_bus_handle_t,
    /// Serializes `Device` I/O and removal against `Bus::with_bus_idle` (`i2c_master.c:1218`).
    io_lock: Mutex<()>,
}

// SAFETY: bus_lock_mux is a binary semaphore with no owning thread (i2c_master.c:1099).
#[expect(unsafe_code, reason = "i2c_master_bus_handle_t is a raw C pointer")]
unsafe impl Send for BusInner {}

// SAFETY: Bus::add_device and Device ops take bus_lock_mux (i2c_master.c:1013,1202,1222).
#[expect(unsafe_code, reason = "i2c_master_bus_handle_t is a raw C pointer")]
unsafe impl Sync for BusInner {}

impl Drop for BusInner {
    fn drop(&mut self) {
        // SAFETY: `self.handle` came from `i2c_new_master_bus`; every `Device` holds an
        // `Arc<BusInner>`, so all devices run `i2c_master_bus_rm_device` before this drop.
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        let status = unsafe { i2c_del_master_bus(self.handle) };
        if let Err(error) = esp!(status) {
            log::warn!("deleting I2C0 bus: {error}");
        }
    }
}

/// Shared handle to I2C0 on GPIO 7 and 8; keeps the bus alive while any device uses it.
#[derive(Clone)]
pub struct Bus {
    inner: Arc<BusInner>,
}

impl Bus {
    pub(crate) fn new(
        _i2c: I2C0<'static>,
        _sda: Gpio7<'static>,
        _scl: Gpio8<'static>,
    ) -> Result<Self, EspError> {
        let mut flags = i2c_master_bus_config_t__bindgen_ty_2::default();
        // Match esp-idf-hal 0.47.0 `I2cConfig::default()` (`src/i2c.rs:164-173`), avoiding
        // ESP-IDF's missing-pullup boot warning (`i2c_master.c:1068-1070`).
        flags.set_enable_internal_pullup(1);
        let config = i2c_master_bus_config_t {
            i2c_port: i2c_port_t_I2C_NUM_0.cast_signed(),
            sda_io_num: SDA_PIN,
            scl_io_num: SCL_PIN,
            __bindgen_anon_1: i2c_master_bus_config_t__bindgen_ty_1 {
                clk_source: soc_periph_i2c_clk_src_t_I2C_CLK_SRC_DEFAULT,
            },
            glitch_ignore_cnt: GLITCH_FILTER,
            intr_priority: 0,
            trans_queue_depth: 0,
            flags,
        };
        let mut handle: i2c_master_bus_handle_t = ptr::null_mut();
        // SAFETY: `config` is initialized and `handle` receives the created bus handle.
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        let status = unsafe { i2c_new_master_bus(&raw const config, &raw mut handle) };
        esp!(status)?;
        Ok(Self {
            inner: Arc::new(BusInner {
                handle,
                io_lock: Mutex::new(()),
            }),
        })
    }

    /// Runs `f` with the raw bus handle while no `Device` transfer or removal is in flight.
    pub fn with_bus_idle<R>(&self, f: impl FnOnce(i2c_master_bus_handle_t) -> R) -> R {
        let _guard = self
            .inner
            .io_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        f(self.inner.handle)
    }

    pub(crate) fn add_device(
        &self,
        address: u8,
        scl_speed_hz: u32,
        timeout_ms: i32,
    ) -> Result<Device, EspError> {
        let _guard = self
            .inner
            .io_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let config = i2c_device_config_t {
            dev_addr_length: i2c_addr_bit_len_t_I2C_ADDR_BIT_LEN_7,
            device_address: u16::from(address),
            scl_speed_hz,
            scl_wait_us: 0,
            flags: i2c_device_config_t__bindgen_ty_1::default(),
        };
        let mut handle: i2c_master_dev_handle_t = ptr::null_mut();
        // SAFETY: `self.inner.handle` is live and `config` configures a 7-bit I2C device.
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        let status = unsafe {
            i2c_master_bus_add_device(self.inner.handle, &raw const config, &raw mut handle)
        };
        esp!(status)?;
        Ok(Device {
            address,
            bus: Arc::clone(&self.inner),
            handle,
            timeout_ms,
        })
    }
}

pub(crate) struct Device {
    address: u8,
    bus: Arc<BusInner>,
    handle: i2c_master_dev_handle_t,
    timeout_ms: i32,
}

// SAFETY: bus_lock_mux is a binary semaphore (i2c_master.c:1099) taken at :1013,1222.
#[expect(unsafe_code, reason = "i2c_master_dev_handle_t is a raw C pointer")]
unsafe impl Send for Device {}

impl Drop for Device {
    fn drop(&mut self) {
        let _guard = self
            .bus
            .io_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // SAFETY: self.handle belongs to bus, which Rust drops only after Drop::drop returns.
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        let status = unsafe { i2c_master_bus_rm_device(self.handle) };
        if let Err(error) = esp!(status) {
            log::warn!("removing I2C0 device {:#04x}: {error}", self.address);
        }
    }
}

impl Device {
    fn write_bytes(&self, bytes: &[u8]) -> Result<(), Error> {
        let _guard = self
            .bus
            .io_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // SAFETY: `self.handle` is live and `bytes` is readable for `bytes.len()`.
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        let status = unsafe {
            i2c_master_transmit(self.handle, bytes.as_ptr(), bytes.len(), self.timeout_ms)
        };
        esp!(status).map_err(|source| Error::Write {
            address: self.address,
            len: bytes.len(),
            source,
        })
    }

    fn read_bytes(&self, buf: &mut [u8]) -> Result<(), Error> {
        let _guard = self
            .bus
            .io_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // SAFETY: `self.handle` is live and `buf` is writable for `buf.len()`.
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        let status = unsafe {
            i2c_master_receive(self.handle, buf.as_mut_ptr(), buf.len(), self.timeout_ms)
        };
        esp!(status).map_err(|source| Error::Read {
            address: self.address,
            len: buf.len(),
            source,
        })
    }

    fn write_read_bytes(&self, write: &[u8], read: &mut [u8]) -> Result<(), Error> {
        let _guard = self
            .bus
            .io_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // SAFETY: `self.handle` is live and both slices are valid for their lengths.
        #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
        let status = unsafe {
            i2c_master_transmit_receive(
                self.handle,
                write.as_ptr(),
                write.len(),
                read.as_mut_ptr(),
                read.len(),
                self.timeout_ms,
            )
        };
        esp!(status).map_err(|source| Error::WriteRead {
            address: self.address,
            read_len: read.len(),
            source,
            write_len: write.len(),
        })
    }
}

impl ErrorType for Device {
    type Error = Error;
}

impl I2c<SevenBitAddress> for Device {
    fn transaction(
        &mut self,
        address: SevenBitAddress,
        operations: &mut [Operation<'_>],
    ) -> Result<(), Self::Error> {
        if address != self.address {
            return Err(Error::AddressMismatch {
                expected: self.address,
                got: address,
            });
        }
        match operations {
            [] => Ok(()),
            [Operation::Read(read)] => self.read_bytes(read),
            [Operation::Write(write)] => self.write_bytes(write),
            [Operation::Write(write), Operation::Read(read)] => self.write_read_bytes(write, read),
            _ => Err(Error::UnsupportedTransaction {
                address: self.address,
                operations: operations.len(),
            }),
        }
    }
}
