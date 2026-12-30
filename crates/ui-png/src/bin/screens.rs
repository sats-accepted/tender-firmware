//! Spec 01, UI-only image and frame dumps: writes every sample's screen as `<dir>/<name>.png`.

use std::fs::{self, File};
use std::io::BufWriter;
use std::path::PathBuf;
use std::process::ExitCode;

use tender_fw_ui::{Frame, chain, draw, draw_updater, samples, updater_samples};
use tender_fw_ui_png::write_png;

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("creating {path}")]
    Create {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("creating the directory {path}")]
    CreateDir {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("writing {path} as a PNG")]
    Encode {
        path: PathBuf,
        #[source]
        source: png::EncodingError,
    },
    #[error("usage: tender-fw-screens <dir>")]
    Usage,
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {}", chain(&error));
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Error> {
    let dir = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .ok_or(Error::Usage)?;
    fs::create_dir_all(&dir).map_err(|source| Error::CreateDir {
        path: dir.clone(),
        source,
    })?;
    let mut frame = Frame::new();
    let save = |name: &str, frame: &Frame| {
        let path = dir.join(format!("{name}.png"));
        let file = File::create(&path).map_err(|source| Error::Create {
            path: path.clone(),
            source,
        })?;
        write_png(frame, BufWriter::new(file)).map_err(|source| Error::Encode { path, source })
    };
    samples().iter().try_for_each(|sample| {
        draw(&sample.model, &mut frame);
        save(sample.name, &frame)
    })?;
    updater_samples().iter().try_for_each(|(name, updater)| {
        draw_updater(updater, &mut frame);
        save(name, &frame)
    })
}
