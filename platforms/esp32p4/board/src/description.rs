//! Spec 04, Images: the description an image carries.

use core::ffi::c_char;

use esp_idf_svc::sys::const_format::formatcp;
use esp_idf_svc::sys::{
    CONFIG_ESP_EFUSE_BLOCK_REV_MAX_FULL, CONFIG_ESP_EFUSE_BLOCK_REV_MIN_FULL, CONFIG_MMU_PAGE_SIZE,
    ESP_APP_DESC_MAGIC_WORD, ESP_IDF_VERSION_MAJOR, ESP_IDF_VERSION_MINOR, ESP_IDF_VERSION_PATCH,
    esp_app_desc_t,
};

/// Has the image's description name `$project` and the calling package's version.
#[macro_export]
macro_rules! describe {
    ($project:literal) => {
        // SAFETY: nothing else defines this symbol but ESP-IDF, as a weak one of this type in this
        // section (v5.5.2 `components/esp_app_format/esp_app_desc.c:26`).
        #[unsafe(no_mangle)]
        #[unsafe(link_section = ".rodata_desc")]
        #[used]
        static esp_app_desc: ::esp_idf_svc::sys::esp_app_desc_t =
            $crate::description::described($project, env!("CARGO_PKG_VERSION"));
    };
}

/// Panics on text too long for its field: in a `static`, that fails the build.
#[must_use]
pub const fn described(project: &str, version: &str) -> esp_app_desc_t {
    esp_app_desc_t {
        magic_word: ESP_APP_DESC_MAGIC_WORD,
        secure_version: 0,
        reserv1: [0; 2],
        version: terminated(version),
        project_name: terminated(project),
        time: [0; 16],
        date: [0; 16],
        idf_ver: terminated(formatcp!(
            "v{ESP_IDF_VERSION_MAJOR}.{ESP_IDF_VERSION_MINOR}.{ESP_IDF_VERSION_PATCH}"
        )),
        app_elf_sha256: [0; 32],
        min_efuse_blk_rev_full: narrowed(CONFIG_ESP_EFUSE_BLOCK_REV_MIN_FULL),
        max_efuse_blk_rev_full: narrowed(CONFIG_ESP_EFUSE_BLOCK_REV_MAX_FULL),
        mmu_page_size: CONFIG_MMU_PAGE_SIZE.ilog2().to_le_bytes()[0],
        reserv3: [0; 3],
        reserv2: [0; 18],
    }
}

const fn narrowed(n: u32) -> u16 {
    let [low, high, _, _] = n.to_le_bytes();
    assert!(n >> 16 == 0, "more than 16 bits");
    u16::from_le_bytes([low, high])
}

#[expect(
    clippy::indexing_slicing,
    reason = "at < bytes.len() < N, by the loop and the assert"
)]
const fn terminated<const N: usize>(text: &str) -> [c_char; N] {
    let bytes = text.as_bytes();
    assert!(bytes.len() < N, "no room for the terminating NUL");
    let mut padded: [c_char; N] = [0; N];
    let mut at = 0;
    while at < bytes.len() {
        padded[at] = bytes[at] as c_char;
        at += 1;
    }
    padded
}
