//! Specs 00 and 04: read-only eFuse hardware security state and startup gate for fused images.

use core::fmt;

use esp_idf_svc::sys::{
    ESP_EFUSE_DIS_DOWNLOAD_MANUAL_ENCRYPT, ESP_EFUSE_DIS_DOWNLOAD_MODE, ESP_EFUSE_DIS_PAD_JTAG,
    ESP_EFUSE_DIS_USB_JTAG, ESP_EFUSE_ENABLE_SECURITY_DOWNLOAD, ESP_EFUSE_SECURE_BOOT_EN,
    ESP_EFUSE_SPI_BOOT_CRYPT_CNT, ESP_EFUSE_SPI_DOWNLOAD_MSPI_DIS,
    ESP_EFUSE_WR_DIS_SPI_BOOT_CRYPT_CNT, esp, esp_efuse_desc_t, esp_efuse_read_field_bit,
    esp_efuse_read_field_cnt,
};

/// ESP32-P4 SPI boot flash encryption mode read directly from hardware eFuses.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FlashEncryptionMode {
    Development,
    Disabled,
    Release,
}

impl fmt::Display for FlashEncryptionMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Development => "development",
            Self::Disabled => "disabled",
            Self::Release => "release",
        })
    }
}

/// ROM UART/USB download mode read from hardware eFuses.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DownloadMode {
    Disabled,
    Open,
    Secure,
}

impl fmt::Display for DownloadMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Disabled => "disabled",
            Self::Open => "open",
            Self::Secure => "secure",
        })
    }
}

/// Read-only snapshot of ESP32-P4 security eFuses logged at startup.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HardwareSecurity {
    pub download_mode: DownloadMode,
    pub flash_encryption: FlashEncryptionMode,
    pub jtag_disabled: bool,
    pub secure_boot_v2: bool,
}

impl HardwareSecurity {
    /// Whether Secure Boot v2 and Release-mode Flash Encryption are both active in hardware.
    #[must_use]
    pub const fn is_fused_release(self) -> bool {
        self.secure_boot_v2 && matches!(self.flash_encryption, FlashEncryptionMode::Release)
    }
}

impl fmt::Display for HardwareSecurity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "secure_boot_v2={} flash_encryption={} jtag_disabled={} download_mode={}",
            self.secure_boot_v2, self.flash_encryption, self.jtag_disabled, self.download_mode
        )
    }
}

/// Why a fused image refused to boot on this hardware.
#[derive(Debug, thiserror::Error)]
pub enum SecurityError {
    #[error("reading ESP32-P4 flash encryption eFuse count")]
    EfuseRead(#[source] esp_idf_svc::sys::EspError),
    #[error(
        "fused release image refused to boot on unfused hardware ({state}): \
         Secure Boot v2 and Release-mode Flash Encryption are required"
    )]
    HardwareUnfused { state: HardwareSecurity },
}

fn read_bit(field: *mut *const esp_efuse_desc_t) -> bool {
    #[expect(
        unsafe_code,
        reason = "an ESP-IDF read-only eFuse call esp-idf-svc does not wrap"
    )]
    // SAFETY: `field` is a static ESP-IDF eFuse field descriptor table terminated by NULL.
    unsafe {
        esp_efuse_read_field_bit(field)
    }
}

/// Reads the ESP32-P4 hardware security eFuses without ever writing them.
///
/// Mirrors `esp_get_flash_encryption_mode` in ESP-IDF v5.5.6
/// `components/bootloader_support/src/flash_encrypt.c:114-168` (`SOC_EFUSE_DIS_DOWNLOAD_MSPI=1`).
pub fn read() -> Result<HardwareSecurity, SecurityError> {
    let mut crypt_cnt_ones: usize = 0;
    #[expect(
        unsafe_code,
        reason = "an ESP-IDF read-only eFuse call esp-idf-svc does not wrap"
    )]
    // SAFETY: static ESP-IDF eFuse descriptor table and valid writable `usize` output pointer.
    let rc = unsafe {
        esp_efuse_read_field_cnt(
            core::ptr::addr_of_mut!(ESP_EFUSE_SPI_BOOT_CRYPT_CNT).cast(),
            &raw mut crypt_cnt_ones,
        )
    };
    esp!(rc).map_err(SecurityError::EfuseRead)?;

    let secure_boot_v2 = read_bit(core::ptr::addr_of_mut!(ESP_EFUSE_SECURE_BOOT_EN).cast());
    let wr_dis_crypt_cnt =
        read_bit(core::ptr::addr_of_mut!(ESP_EFUSE_WR_DIS_SPI_BOOT_CRYPT_CNT).cast());
    let dis_dl_manual =
        read_bit(core::ptr::addr_of_mut!(ESP_EFUSE_DIS_DOWNLOAD_MANUAL_ENCRYPT).cast());
    let dis_dl_mspi = read_bit(core::ptr::addr_of_mut!(ESP_EFUSE_SPI_DOWNLOAD_MSPI_DIS).cast());
    let dis_pad_jtag = read_bit(core::ptr::addr_of_mut!(ESP_EFUSE_DIS_PAD_JTAG).cast());
    let dis_usb_jtag = read_bit(core::ptr::addr_of_mut!(ESP_EFUSE_DIS_USB_JTAG).cast());
    let dis_dl_mode = read_bit(core::ptr::addr_of_mut!(ESP_EFUSE_DIS_DOWNLOAD_MODE).cast());
    let sec_dl_mode = read_bit(core::ptr::addr_of_mut!(ESP_EFUSE_ENABLE_SECURITY_DOWNLOAD).cast());

    let flash_encryption = if crypt_cnt_ones % 2 == 0 {
        FlashEncryptionMode::Disabled
    } else if (wr_dis_crypt_cnt || crypt_cnt_ones == 3) && dis_dl_manual && dis_dl_mspi {
        FlashEncryptionMode::Release
    } else {
        FlashEncryptionMode::Development
    };
    let download_mode = if dis_dl_mode {
        DownloadMode::Disabled
    } else if sec_dl_mode {
        DownloadMode::Secure
    } else {
        DownloadMode::Open
    };

    Ok(HardwareSecurity {
        download_mode,
        flash_encryption,
        jtag_disabled: dis_pad_jtag && dis_usb_jtag,
        secure_boot_v2,
    })
}

/// Logs hardware security eFuses on every boot, and fails closed on `--features fused` builds if
/// Secure Boot v2 or Release-mode Flash Encryption is inactive.
pub fn verify() -> Result<HardwareSecurity, SecurityError> {
    let state = read()?;
    log::info!("hardware security: {state}");
    #[cfg(feature = "fused")]
    if !state.is_fused_release() {
        return Err(SecurityError::HardwareUnfused { state });
    }
    Ok(state)
}
