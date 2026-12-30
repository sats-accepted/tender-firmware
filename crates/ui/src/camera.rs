//! Spec 06: pure camera preview, ROI luma extraction, and QR payload classification.

use crate::frame::WIDTH;
use crate::pay::{CameraError, SCAN_TEXT_MAX, ScanText, ScanTextError};

pub const PREVIEW_WIDTH: usize = WIDTH as usize;
pub const PREVIEW_HEIGHT: usize = 256;
pub const PREVIEW_TOP: usize = 64;
pub const PREVIEW_PIXELS: usize = PREVIEW_WIDTH * PREVIEW_HEIGHT;
pub const ROI_SIZE: usize = 512;

const FAST_WIDTH: usize = 800;
const FAST_HEIGHT: usize = 640;
const FAST_ROW_BYTES: usize = FAST_WIDTH * 2;
const FAST_FRAME_BYTES: usize = FAST_ROW_BYTES * FAST_HEIGHT;
const _: () = assert!(ROI_SIZE.is_multiple_of(4));
const _: () = assert!(PREVIEW_WIDTH == 320 && PREVIEW_HEIGHT == 256);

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
        let (src_quads, _) = src_row.as_chunks::<8>();
        let (dst_quads, _) = dst_row.as_chunks_mut::<4>();
        src_quads.iter().zip(dst_quads.iter_mut()).for_each(
            |(&[_, y0, _, y1, _, y2, _, y3], out)| {
                *out = [y0, y1, y2, y3];
            },
        );
    }
    true
}

/// Nearest-neighbor downscales UYVY luma (`width x height`) into `PREVIEW_WIDTH x PREVIEW_HEIGHT`.
pub fn downscale_preview_y(yuv422: &[u8], width: usize, height: usize, dst: &mut [u8]) {
    if width == FAST_WIDTH
        && height == FAST_HEIGHT
        && let (Some(src), Some(out)) = (
            yuv422.get(..FAST_FRAME_BYTES),
            dst.get_mut(..PREVIEW_PIXELS),
        )
    {
        downscale_preview_y_800x640(src, out);
        return;
    }
    downscale_preview_y_fallback(yuv422, width, height, dst);
}

#[inline]
fn downscale_row_800(src_row: &[u8; FAST_ROW_BYTES], dst_row: &mut [u8; PREVIEW_WIDTH]) {
    let (src_groups, _) = src_row.as_chunks::<20>();
    let (dst_quads, _) = dst_row.as_chunks_mut::<4>();
    src_groups
        .iter()
        .zip(dst_quads.iter_mut())
        .for_each(|(g, out)| {
            *out = [g[1], g[5], g[11], g[15]];
        });
}

fn downscale_preview_y_800x640(yuv422: &[u8], dst: &mut [u8]) {
    let (src_rows, _) = yuv422.as_chunks::<FAST_ROW_BYTES>();
    let (src_groups, _) = src_rows.as_chunks::<5>();
    let (dst_rows, _) = dst.as_chunks_mut::<PREVIEW_WIDTH>();
    let (dst_pairs, _) = dst_rows.as_chunks_mut::<2>();
    src_groups
        .iter()
        .zip(dst_pairs.iter_mut())
        .for_each(|(sg, [d0, d1])| {
            downscale_row_800(&sg[0], d0);
            downscale_row_800(&sg[2], d1);
        });
}

fn downscale_preview_y_fallback(yuv422: &[u8], width: usize, height: usize, dst: &mut [u8]) {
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

    #[test]
    fn downscale_preview_y_fast_path_matches_fallback_and_handles_short_buffers() {
        let uyvy = synthetic_uyvy(FAST_WIDTH, FAST_HEIGHT);

        let mut fast = vec![0x55_u8; PREVIEW_PIXELS];
        let mut reference = vec![0x55_u8; PREVIEW_PIXELS];
        downscale_preview_y(&uyvy, FAST_WIDTH, FAST_HEIGHT, &mut fast);
        downscale_preview_y_fallback(&uyvy, FAST_WIDTH, FAST_HEIGHT, &mut reference);
        assert_eq!(fast, reference);

        let mut over_src = uyvy.clone();
        over_src.extend_from_slice(&[0x77; 4096]);
        let mut over_fast = vec![0xCC_u8; PREVIEW_PIXELS + 640];
        let mut over_ref = vec![0xCC_u8; PREVIEW_PIXELS + 640];
        downscale_preview_y(&over_src, FAST_WIDTH, FAST_HEIGHT, &mut over_fast);
        downscale_preview_y_fallback(&over_src, FAST_WIDTH, FAST_HEIGHT, &mut over_ref);
        assert_eq!(over_fast, over_ref);
        assert!(over_fast[PREVIEW_PIXELS..].iter().all(|&b| b == 0xCC));

        let mut trunc_fast = vec![0x55_u8; PREVIEW_PIXELS];
        let mut trunc_ref = vec![0x55_u8; PREVIEW_PIXELS];
        downscale_preview_y(
            &uyvy[..uyvy.len() - 1],
            FAST_WIDTH,
            FAST_HEIGHT,
            &mut trunc_fast,
        );
        downscale_preview_y_fallback(
            &uyvy[..uyvy.len() - 1],
            FAST_WIDTH,
            FAST_HEIGHT,
            &mut trunc_ref,
        );
        assert_eq!(trunc_fast, trunc_ref);

        let mut short_fast = vec![0x55_u8; PREVIEW_PIXELS - 17];
        let mut short_ref = vec![0x55_u8; PREVIEW_PIXELS - 17];
        downscale_preview_y(&uyvy, FAST_WIDTH, FAST_HEIGHT, &mut short_fast);
        downscale_preview_y_fallback(&uyvy, FAST_WIDTH, FAST_HEIGHT, &mut short_ref);
        assert_eq!(short_fast, short_ref);
    }

    #[test]
    fn copy_center_roi_y_is_bit_exact_across_dimensions_and_preserves_dst_tail() {
        for (width, height) in [(512, 512), (513, 517), (800, 640)] {
            let uyvy = synthetic_uyvy(width, height);
            let mut roi = vec![0xDD_u8; ROI_SIZE * ROI_SIZE + 19];
            assert!(copy_center_roi_y(&uyvy, width, height, &mut roi));
            let roi_x = (width - ROI_SIZE) / 2;
            let roi_y = (height - ROI_SIZE) / 2;
            for row in 0..ROI_SIZE {
                for col in 0..ROI_SIZE {
                    let expected =
                        u8::try_from(((roi_x + col) * 3 + (roi_y + row) * 7) & 0xFF).unwrap();
                    assert_eq!(roi[row * ROI_SIZE + col], expected);
                }
            }
            assert!(roi[ROI_SIZE * ROI_SIZE..].iter().all(|&b| b == 0xDD));
        }
        let mut roi = vec![0_u8; ROI_SIZE * ROI_SIZE];
        assert!(!copy_center_roi_y(&[], usize::MAX, 2, &mut roi));
    }
}
