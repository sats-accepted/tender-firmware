//! Spec 05, The host program: the QR codes a shot holds.

use tender_fw_ui::{Frame, HEIGHT, WIDTH};

/// Every QR code found in the frame's green channel, decoded or why not.
#[must_use]
pub fn codes(frame: &Frame) -> Vec<Result<String, rqrr::DeQRError>> {
    let pixels = frame.raw_pixels();
    let (width, height) = (WIDTH as usize, HEIGHT as usize);
    rqrr::PreparedImage::prepare_from_greyscale(width, height, |x, y| {
        pixels.get(y * width + x).copied().map_or(u8::MAX, green)
    })
    .detect_grids()
    .iter()
    .map(|grid| grid.decode().map(|(_, content)| content))
    .collect()
}

#[inline]
fn green(rgb565: u16) -> u8 {
    let [low, _] = (rgb565 >> 5).to_le_bytes();
    let g = low & 0x3f;
    (g << 2) | (g >> 4)
}

#[cfg(test)]
mod tests {
    use tender_fw_ui::{draw, samples};

    use super::*;

    fn read(name: &str) -> Vec<String> {
        let mut frame = Frame::new();
        for sample in samples().into_iter().filter(|sample| sample.name == name) {
            draw(&sample.model, &mut frame);
        }
        codes(&frame).into_iter().filter_map(Result::ok).collect()
    }

    #[test]
    fn a_receive_screens_code_reads_as_its_uri() {
        assert_eq!(
            read("receive"),
            ["bitcoin:TB1QGHFHMD4ZH7NCPMXL3QZHMQ566JK8CKQ4GAFNMG"]
        );
    }

    #[test]
    fn an_invoice_screens_code_reads_as_an_invoice() {
        let found = read("invoice-jit");
        assert!(
            matches!(found.as_slice(), [uri] if uri.starts_with("bitcoin:?lightning=LNTBS")),
            "{found:?}"
        );
    }

    #[test]
    fn a_screen_without_a_code_gives_none() {
        assert_eq!(read("status-running"), Vec::<String>::new());
    }

    #[test]
    fn green_matches_rgb888_widening_for_every_rgb565_value() {
        let mut pixels = vec![0u16; (WIDTH * HEIGHT) as usize];
        for (slot, raw) in pixels.iter_mut().zip(0..=u16::MAX) {
            *slot = raw;
        }
        let frame = Frame::try_from(pixels).unwrap();
        let rgb = tender_fw_ui_png::to_rgb888(&frame);
        for raw in 0..=u16::MAX {
            let expected = rgb[usize::from(raw) * 3 + 1];
            assert_eq!(green(raw), expected, "rgb565=0x{raw:04x}");
        }
    }
}
