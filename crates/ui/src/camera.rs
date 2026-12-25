//! Spec 06: pure camera preview, ROI luma extraction, and QR payload classification.

use crate::frame::WIDTH;
use crate::pay::{CameraError, SCAN_TEXT_MAX, ScanText, ScanTextError};

pub const PREVIEW_WIDTH: usize = WIDTH as usize;
pub const PREVIEW_HEIGHT: usize = 256;
pub const PREVIEW_TOP: usize = 64;
pub const PREVIEW_PIXELS: usize = PREVIEW_WIDTH * PREVIEW_HEIGHT;
pub const ROI_SIZE: usize = 512;

/// Packs an 8-bit luma sample into a grayscale RGB565 pixel.
#[must_use]
pub const fn luma_to_rgb565(y: u8) -> u16 {
    let r5 = (y >> 3) as u16;
    let g6 = (y >> 2) as u16;
    (r5 << 11) | (g6 << 5) | r5
}

/// Copies the central `ROI_SIZE x ROI_SIZE` Y channel from UYVY pairs into `dst`.
pub fn copy_center_roi_y(yuv422: &[u8], width: usize, height: usize, dst: &mut [u8]) -> bool {
    let Some(frame_bytes) = width.checked_mul(height).and_then(|p| p.checked_mul(2)) else {
        return false;
    };
    if width < ROI_SIZE
        || height < ROI_SIZE
        || dst.len() < ROI_SIZE * ROI_SIZE
        || yuv422.len() < frame_bytes
    {
        return false;
    }
    let roi_x = (width - ROI_SIZE) / 2;
    let roi_y = (height - ROI_SIZE) / 2;
    let src_stride = width.saturating_mul(2);
    for row in 0..ROI_SIZE {
        let Some(src_start) = (roi_y + row)
            .checked_mul(src_stride)
            .and_then(|base| base.checked_add(roi_x * 2))
        else {
            return false;
        };
        let Some(src_end) = src_start.checked_add(ROI_SIZE * 2) else {
            return false;
        };
        let dst_start = row * ROI_SIZE;
        let (Some(src_row), Some(dst_row)) = (
            yuv422.get(src_start..src_end),
            dst.get_mut(dst_start..dst_start + ROI_SIZE),
        ) else {
            return false;
        };
        let (pairs, _) = src_row.as_chunks::<2>();
        pairs
            .iter()
            .zip(dst_row.iter_mut())
            .for_each(|(&[_chroma, y], out)| {
                *out = y;
            });
    }
    true
}

/// Nearest-neighbor downscales UYVY luma (`width x height`) into `PREVIEW_WIDTH x PREVIEW_HEIGHT`.
pub fn downscale_preview_y(yuv422: &[u8], width: usize, height: usize, dst: &mut [u8]) {
    if width == 0 || height == 0 {
        return;
    }
    let src_stride = width.saturating_mul(2);
    for py in 0..PREVIEW_HEIGHT {
        let sy = (py * height) / PREVIEW_HEIGHT;
        let row_base = sy.saturating_mul(src_stride);
        let dst_base = py * PREVIEW_WIDTH;
        for px in 0..PREVIEW_WIDTH {
            let sx = (px * width) / PREVIEW_WIDTH;
            let y = yuv422
                .get(
                    row_base
                        .saturating_add(sx.saturating_mul(2))
                        .saturating_add(1),
                )
                .copied()
                .unwrap_or(0);
            if let Some(out) = dst.get_mut(dst_base + px) {
                *out = y;
            }
        }
    }
}

/// Result of validating a raw QR byte payload against UTF-8 and size bounds.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DecodedPayload {
    Empty,
    Failed(CameraError),
    Valid(ScanText),
}

/// Validates raw decoded QR bytes without retaining or echoing invalid input.
#[must_use]
pub fn classify_qr_payload(raw: &[u8]) -> DecodedPayload {
    if raw.len() > SCAN_TEXT_MAX {
        return DecodedPayload::Failed(CameraError::TooLong);
    }
    let Ok(text) = core::str::from_utf8(raw) else {
        return DecodedPayload::Failed(CameraError::NotUtf8);
    };
    match ScanText::new(text) {
        Err(ScanTextError::Empty) => DecodedPayload::Empty,
        Err(ScanTextError::TooLong { .. }) => DecodedPayload::Failed(CameraError::TooLong),
        Ok(scan) => DecodedPayload::Valid(scan),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{Frame, HEIGHT};

    fn synthetic_uyvy(width: usize, height: usize) -> Vec<u8> {
        let mut buf = vec![0xAA_u8; width * height * 2];
        for y in 0..height {
            for x in 0..width {
                let luma = u8::try_from((x.wrapping_mul(3) + y.wrapping_mul(7)) & 0xFF).unwrap();
                buf[(y * width + x) * 2 + 1] = luma;
            }
        }
        buf
    }

    #[test]
    fn classify_qr_payload_handles_empty_utf8_and_length_bounds() {
        assert_eq!(classify_qr_payload(b""), DecodedPayload::Empty);

        let exact = vec![b'a'; SCAN_TEXT_MAX];
        assert!(matches!(
            classify_qr_payload(&exact),
            DecodedPayload::Valid(scan) if scan.as_str().len() == SCAN_TEXT_MAX
        ));

        let over = vec![b'a'; SCAN_TEXT_MAX + 1];
        assert_eq!(
            classify_qr_payload(&over),
            DecodedPayload::Failed(CameraError::TooLong)
        );

        assert_eq!(
            classify_qr_payload(&[0xFF, 0xFE]),
            DecodedPayload::Failed(CameraError::NotUtf8)
        );

        let over_bad_utf8 = vec![0xFF; SCAN_TEXT_MAX + 1];
        assert_eq!(
            classify_qr_payload(&over_bad_utf8),
            DecodedPayload::Failed(CameraError::TooLong)
        );
    }

    #[test]
    fn luma_to_rgb565_packs_endpoints_and_midtone() {
        assert_eq!(luma_to_rgb565(0), 0x0000);
        assert_eq!(luma_to_rgb565(255), 0xFFFF);
        assert_eq!(luma_to_rgb565(0x80), (0x10 << 11) | (0x20 << 5) | 0x10);
    }

    #[test]
    fn copy_center_roi_y_extracts_luma_corners_and_rejects_bad_inputs() {
        let (width, height) = (800, 640);
        let uyvy = synthetic_uyvy(width, height);
        let mut roi = vec![0_u8; ROI_SIZE * ROI_SIZE];
        assert!(copy_center_roi_y(&uyvy, width, height, &mut roi));

        let expected = |x: usize, y: usize| u8::try_from((x * 3 + y * 7) & 0xFF).unwrap();
        assert_eq!(roi[0], expected(144, 64));
        assert_eq!(roi[ROI_SIZE - 1], expected(655, 64));
        assert_eq!(roi[(ROI_SIZE - 1) * ROI_SIZE], expected(144, 575));
        assert_eq!(roi[ROI_SIZE * ROI_SIZE - 1], expected(655, 575));

        assert!(!copy_center_roi_y(&uyvy, 511, 640, &mut roi));
        assert!(!copy_center_roi_y(&uyvy, 800, 511, &mut roi));
        assert!(!copy_center_roi_y(
            &uyvy[..uyvy.len() - 2],
            width,
            height,
            &mut roi
        ));
        let mut short_dst = vec![0_u8; ROI_SIZE * ROI_SIZE - 1];
        assert!(!copy_center_roi_y(&uyvy, width, height, &mut short_dst));
    }

    #[test]
    fn downscale_preview_y_and_blit_luma_rows_preserve_surrounding_rows() {
        let (width, height) = (800, 640);
        let uyvy = synthetic_uyvy(width, height);
        let mut preview = vec![0_u8; PREVIEW_PIXELS];
        downscale_preview_y(&uyvy, width, height, &mut preview);

        let sample = |px: usize, py: usize| {
            let sx = (px * width) / PREVIEW_WIDTH;
            let sy = (py * height) / PREVIEW_HEIGHT;
            u8::try_from((sx * 3 + sy * 7) & 0xFF).unwrap()
        };
        assert_eq!(preview[0], sample(0, 0));
        assert_eq!(preview[PREVIEW_WIDTH - 1], sample(PREVIEW_WIDTH - 1, 0));
        assert_eq!(
            preview[(PREVIEW_HEIGHT / 2) * PREVIEW_WIDTH + PREVIEW_WIDTH / 2],
            sample(PREVIEW_WIDTH / 2, PREVIEW_HEIGHT / 2)
        );
        assert_eq!(
            preview[PREVIEW_PIXELS - 1],
            sample(PREVIEW_WIDTH - 1, PREVIEW_HEIGHT - 1)
        );

        let mut frame = Frame::new();
        frame.blit_luma_rows(PREVIEW_TOP, &preview);
        let raw = frame.raw_pixels();
        assert!(raw[..PREVIEW_TOP * PREVIEW_WIDTH].iter().all(|&p| p == 0));
        assert_eq!(raw[PREVIEW_TOP * PREVIEW_WIDTH], luma_to_rgb565(preview[0]));
        assert_eq!(
            raw[(PREVIEW_TOP + PREVIEW_HEIGHT - 1) * PREVIEW_WIDTH + PREVIEW_WIDTH - 1],
            luma_to_rgb565(preview[PREVIEW_PIXELS - 1])
        );
        let after = (PREVIEW_TOP + PREVIEW_HEIGHT) * PREVIEW_WIDTH;
        assert!(
            raw[after..HEIGHT as usize * PREVIEW_WIDTH]
                .iter()
                .all(|&p| p == 0)
        );

        let mut clip_frame = Frame::new();
        let oversized = vec![0xFF_u8; (HEIGHT as usize + 10) * PREVIEW_WIDTH];
        clip_frame.blit_luma_rows(HEIGHT as usize - 2, &oversized);
        assert_eq!(
            clip_frame.raw_pixels()[(HEIGHT as usize - 2) * PREVIEW_WIDTH],
            luma_to_rgb565(0xFF)
        );
        assert_eq!(
            clip_frame.raw_pixels()[HEIGHT as usize * PREVIEW_WIDTH - 1],
            luma_to_rgb565(0xFF)
        );

        let mut oob_frame = Frame::new();
        oob_frame.blit_luma_rows(HEIGHT as usize, &oversized);
        assert!(oob_frame.raw_pixels().iter().all(|&p| p == 0));
    }
}
