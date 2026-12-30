//! Spec 01, UI-only image and frame dumps: comparing a frame with its golden PNG.

use std::error::Error;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter};
use std::path::{Path, PathBuf};

use tender_fw_ui::{Frame, HEIGHT, WIDTH};
use tender_fw_ui_png::{to_rgb888, write_png};

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

/// The PNG's pixels as 8-bit RGB triples, refusing any other shape.
fn read_rgb888(path: &Path) -> Result<Vec<u8>, Box<dyn Error>> {
    let file = File::open(path).map_err(|error| {
        format!(
            "opening {}: {error}; `just golden` writes it",
            path.display()
        )
    })?;
    let mut reader = png::Decoder::new(BufReader::new(file)).read_info()?;
    let mut pixels = vec![0; reader.output_buffer_size().ok_or("PNG too large")?];
    let info = reader.next_frame(&mut pixels)?;
    if (info.width, info.height, info.color_type, info.bit_depth)
        != (WIDTH, HEIGHT, png::ColorType::Rgb, png::BitDepth::Eight)
    {
        return Err(format!("{} is not a 320x480 8-bit RGB PNG", path.display()).into());
    }
    pixels.truncate(info.buffer_size());
    Ok(pixels)
}

/// `None` if `frame` matches `<golden>.png`, removing any `<actual>.actual.png`; else writes the
/// frame as `<actual>.actual.png` and says how it failed.
pub fn compared(
    frame: &Frame,
    golden: &str,
    actual: &str,
) -> Result<Option<String>, Box<dyn Error>> {
    let dir = golden_dir();
    let actual_path = dir.join(format!("{actual}.actual.png"));
    let failure = match read_rgb888(&dir.join(format!("{golden}.png"))) {
        Ok(pixels) if pixels == to_rgb888(frame) => {
            return match fs::remove_file(&actual_path) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error.into()),
                _ => Ok(None),
            };
        }
        Ok(_) => format!("{actual} differs from {golden}.png"),
        Err(error) => format!("{actual}: {error}"),
    };
    write_png(frame, BufWriter::new(File::create(actual_path)?))?;
    Ok(Some(failure))
}
