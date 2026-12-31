//! Specs 01 and 05: the simulator's command line.

use std::path::PathBuf;
use std::process::ExitCode;

use tender_fw_sim::{Config, Error};
use tender_fw_ui::{Network, chain};

const USAGE: &str = "usage: tender-fw-sim [--state-dir <dir>] [--network <mutinynet|regtest>] \
                     [--fresh] [--no-sleep] [--headless]";

#[derive(Debug, Eq, PartialEq, thiserror::Error)]
enum Usage {
    #[error("{flag} takes a value")]
    Missing { flag: &'static str },
    #[error("--network takes mutinynet or regtest, not {given:?}")]
    Network { given: String },
    #[error("unknown argument {given:?}")]
    Unknown { given: String },
}

fn parse(mut args: impl Iterator<Item = String>) -> Result<Config, Usage> {
    let mut config = Config {
        state_dir: PathBuf::from("target/sim-state"),
        network: Network::Mutinynet,
        fresh: false,
        no_sleep: false,
    };
    while let Some(arg) = args.next() {
        let mut value = |flag| args.next().ok_or(Usage::Missing { flag });
        match arg.as_str() {
            "--fresh" => config.fresh = true,
            // No HTTP server yet, so every run is headless.
            "--headless" => {}
            "--network" => {
                config.network = match value("--network")?.as_str() {
                    "mutinynet" => Network::Mutinynet,
                    "regtest" => Network::Regtest,
                    other => {
                        return Err(Usage::Network {
                            given: other.to_owned(),
                        });
                    }
                }
            }
            "--no-sleep" => config.no_sleep = true,
            "--state-dir" => config.state_dir = value("--state-dir")?.into(),
            _ => return Err(Usage::Unknown { given: arg }),
        }
    }
    Ok(config)
}

fn main() -> ExitCode {
    let config = match parse(std::env::args().skip(1)) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("{error}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let Err(error) = tender_fw_sim::run(&config);
    eprintln!("{}", chain(&error));
    match error {
        Error::Bind(_) | Error::Lock(_) => ExitCode::from(2),
        Error::Ui(_) | Error::Wipe(_) => ExitCode::from(1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(args: &[&str]) -> Result<Config, Usage> {
        parse(args.iter().map(ToString::to_string))
    }

    #[test]
    fn the_defaults_are_mutinynet_under_target() {
        assert_eq!(
            parsed(&[]),
            Ok(Config {
                state_dir: "target/sim-state".into(),
                network: Network::Mutinynet,
                fresh: false,
                no_sleep: false,
            })
        );
    }

    #[test]
    fn every_flag_is_taken() {
        assert_eq!(
            parsed(&[
                "--state-dir",
                "s",
                "--network",
                "regtest",
                "--fresh",
                "--no-sleep",
                "--headless"
            ]),
            Ok(Config {
                state_dir: "s".into(),
                network: Network::Regtest,
                fresh: true,
                no_sleep: true,
            })
        );
    }

    #[test]
    fn mainnet_and_unknown_arguments_are_refused() {
        assert_eq!(
            parsed(&["--network", "bitcoin"]),
            Err(Usage::Network {
                given: "bitcoin".to_owned()
            })
        );
        assert_eq!(
            parsed(&["--state-dir"]),
            Err(Usage::Missing {
                flag: "--state-dir"
            })
        );
        assert_eq!(
            parsed(&["--port"]),
            Err(Usage::Unknown {
                given: "--port".to_owned()
            })
        );
    }
}
