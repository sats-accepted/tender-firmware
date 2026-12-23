//! Spec 05, The host program: the QR codes a shot holds.

use emlit_ui::{Frame, HEIGHT, WIDTH};
use emlit_ui_png::to_rgb888;

/// Every QR code found in the frame's green channel, decoded or why not.
#[must_use]
pub fn codes(frame: &Frame) -> Vec<Result<String, rqrr::DeQRError>> {
    let green: Vec<u8> = to_rgb888(frame).into_iter().skip(1).step_by(3).collect();
    let (width, height) = (WIDTH as usize, HEIGHT as usize);
    rqrr::PreparedImage::prepare_from_greyscale(width, height, |x, y| {
        green.get(y * width + x).copied().unwrap_or(u8::MAX)
    })
    .detect_grids()
    .iter()
    .map(|grid| grid.decode().map(|(_, content)| content))
    .collect()
}

#[cfg(test)]
mod tests {
    use emlit_ui::{draw, samples};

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
}
