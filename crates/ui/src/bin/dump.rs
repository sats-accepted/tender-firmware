//! Spec 01, the iteration loop: reads a console on stdin and saves the next `count` frames dumped
//! in it as `<dir>/<name>.png`, each compared with the host's render of the sample of that name.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufRead, BufWriter, Read};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use emlit_ui::dump::Decoder;
use emlit_ui::{Frame, draw, samples, write_png};

/// The longest console line read; a dump's lines are 109 B.
const MAX_LINE: u64 = 4096;

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("creating {path}")]
    Create {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("creating the directory {path}")]
    CreateDir {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("writing {path} as a PNG")]
    Encode {
        path: PathBuf,
        #[source]
        source: png::EncodingError,
    },
    #[error("a console line longer than {MAX_LINE} B")]
    LongLine,
    #[error("reading the console from stdin")]
    Read(#[source] io::Error),
    #[error("usage: emlit-dump <dir> <count>")]
    Usage,
}

/// What became of the dumps read, and how often each name has been saved.
#[derive(Default)]
struct Tally {
    failed: usize,
    read: usize,
    saved: HashMap<String, usize>,
}

fn main() -> ExitCode {
    match run() {
        Ok(Tally { failed: 0, .. }) => ExitCode::SUCCESS,
        Ok(Tally { failed, read, .. }) => {
            eprintln!("{failed} of {read} dumps failed");
            ExitCode::FAILURE
        }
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

fn run() -> Result<Tally, Error> {
    let mut args = std::env::args_os().skip(1);
    let (Some(dir), Some(count)) = (args.next().map(PathBuf::from), args.next()) else {
        return Err(Error::Usage);
    };
    let count: usize = count
        .to_str()
        .and_then(|count| count.parse().ok())
        .ok_or(Error::Usage)?;
    fs::create_dir_all(&dir).map_err(|source| Error::CreateDir {
        path: dir.clone(),
        source,
    })?;
    let mut decoder = Decoder::default();
    let mut stdin = io::stdin().lock();
    let tally = core::iter::from_fn(|| read_line(&mut stdin).transpose())
        .filter_map(|line| match line {
            Err(error) => Some(Err(error)),
            Ok(line) => decoder.feed(&line).map(Ok),
        })
        .take(count)
        .try_fold(Tally::default(), |mut tally, dump| {
            let good = match dump? {
                Err(error) => {
                    eprintln!("{error}");
                    false
                }
                Ok((name, frame)) => {
                    let times = tally.saved.entry(name.clone()).or_default();
                    *times += 1;
                    save(&dir, &name, *times, &frame)?
                }
            };
            Ok::<_, Error>(Tally {
                failed: tally.failed + usize::from(!good),
                read: tally.read + 1,
                saved: tally.saved,
            })
        })?;
    if tally.read < count {
        eprintln!("the console ended after {} of {count} dumps", tally.read);
        return Ok(Tally {
            failed: tally.failed + count - tally.read,
            read: count,
            ..tally
        });
    }
    Ok(tally)
}

/// The next console line, lossily as UTF-8, as the boot ROM's bytes need not be; `None` at the
/// end of the input.
fn read_line(input: &mut impl BufRead) -> Result<Option<String>, Error> {
    let mut line = Vec::new();
    let read = input
        .take(MAX_LINE)
        .read_until(b'\n', &mut line)
        .map_err(Error::Read)?;
    match (read, line.last()) {
        (0, _) => Ok(None),
        (_, Some(b'\n')) => Ok(Some(String::from_utf8_lossy(&line).into_owned())),
        _ if read < usize::try_from(MAX_LINE).unwrap_or(usize::MAX) => {
            Ok(Some(String::from_utf8_lossy(&line).into_owned()))
        }
        _ => Err(Error::LongLine),
    }
}

/// Writes the frame as `<dir>/<name>.png`, or `<name>-<times>.png` after the first time the name
/// is saved; whether it matches the host's render of its sample.
fn save(dir: &Path, name: &str, times: usize, frame: &Frame) -> Result<bool, Error> {
    let path = match times {
        1 => dir.join(format!("{name}.png")),
        _ => dir.join(format!("{name}-{times}.png")),
    };
    let file = File::create(&path).map_err(|source| Error::Create {
        path: path.clone(),
        source,
    })?;
    write_png(frame, BufWriter::new(file)).map_err(|source| Error::Encode {
        path: path.clone(),
        source,
    })?;
    let matches = samples()
        .into_iter()
        .find(|sample| sample.name == name)
        .map(|sample| {
            let mut host = Frame::new();
            draw(&sample.model, &mut host);
            host == *frame
        });
    let verdict = match matches {
        Some(true) => "matches the host's render",
        Some(false) => "DIFFERS from the host's render",
        None => "has no sample to compare with",
    };
    println!("{}: {verdict}", path.display());
    Ok(matches.unwrap_or(true))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(input: &[u8]) -> Vec<Result<Option<String>, String>> {
        let mut input = input;
        core::iter::repeat_with(|| read_line(&mut input).map_err(|error| error.to_string()))
            .take(4)
            .collect()
    }

    #[test]
    fn lines_end_at_newlines_and_at_the_input_end() {
        assert_eq!(
            lines(b"a\nb"),
            [
                Ok(Some("a\n".to_owned())),
                Ok(Some("b".to_owned())),
                Ok(None),
                Ok(None)
            ]
        );
    }

    #[test]
    fn a_line_past_the_limit_is_refused() {
        let long = vec![b'x'; 5000];
        assert_eq!(
            lines(&long).first(),
            Some(&Err(Error::LongLine.to_string()))
        );
    }
}
