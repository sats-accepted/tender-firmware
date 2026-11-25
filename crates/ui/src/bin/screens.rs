//! Spec 01, the iteration loop: writes every sample's screen as `<dir>/<name>.png`.

use std::fs::{self, File};
use std::io::BufWriter;
use std::path::PathBuf;
use std::process::ExitCode;

use emlit_ui::{Frame, draw, samples, write_png};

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
    #[error("usage: emlit-screens <dir>")]
    Usage,
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let causes = core::iter::successors(Some(&error as &dyn std::error::Error), |error| {
                error.source()
            });
            eprintln!(
                "error: {}",
                causes
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(": ")
            );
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
    samples().iter().try_for_each(|sample| {
        draw(&sample.model, &mut frame);
        let path = dir.join(format!("{}.png", sample.name));
        let file = File::create(&path).map_err(|source| Error::Create {
            path: path.clone(),
            source,
        })?;
        write_png(&frame, BufWriter::new(file)).map_err(|source| Error::Encode { path, source })
    })
}
