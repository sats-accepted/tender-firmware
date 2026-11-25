//! Spec 01, the iteration loop: every sample's screen matches its golden PNG.

use std::error::Error;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter};
use std::path::{Path, PathBuf};

use emlit_ui::{Frame, HEIGHT, WIDTH, draw, samples, write_png};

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

#[test]
fn every_sample_matches_its_golden() -> Result<(), Box<dyn Error>> {
    let dir = golden_dir();
    let mut frame = Frame::new();
    let failures = samples()
        .iter()
        .map(|sample| -> Result<Option<String>, Box<dyn Error>> {
            draw(&sample.model, &mut frame);
            let actual = dir.join(format!("{}.actual.png", sample.name));
            let failure = match read_rgb888(&dir.join(format!("{}.png", sample.name))) {
                Ok(golden) if golden == frame.to_rgb888() => {
                    return match fs::remove_file(&actual) {
                        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error.into()),
                        _ => Ok(None),
                    };
                }
                Ok(_) => format!("{} differs from its golden", sample.name),
                Err(error) => format!("{}: {error}", sample.name),
            };
            write_png(&frame, BufWriter::new(File::create(actual)?))?;
            Ok(Some(failure))
        })
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    assert!(
        failures.is_empty(),
        "{failures:#?}\ncompare tests/golden/<name>.actual.png, and run `just golden` if the \
         change is meant"
    );
    Ok(())
}

#[test]
fn a_redraw_leaves_nothing_of_the_last_screen() {
    let fresh = |model| {
        let mut frame = Frame::new();
        draw(model, &mut frame);
        frame
    };
    let mut reused = Frame::new();
    assert!(
        samples()
            .iter()
            .rev()
            .chain(samples().iter())
            .all(|sample| {
                draw(&sample.model, &mut reused);
                reused == fresh(&sample.model)
            })
    );
}
