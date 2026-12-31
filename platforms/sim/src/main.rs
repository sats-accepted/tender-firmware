//! Specs 01 and 05: the simulator's command line.

use std::num::ParseIntError;
use std::path::PathBuf;
use std::process::ExitCode;

use tender_fw_sim::{Config, Error, web};
use tender_fw_ui::{Network, chain};

const USAGE: &str = "usage: tender-fw-sim [--state-dir <dir>] [--network <mutinynet|regtest>] \
                     [--port <port>] [--headless] [--fresh] [--no-sleep]";

#[derive(Debug, Eq, PartialEq, thiserror::Error)]
enum Usage {
    #[error("{flag} takes a value")]
    Missing { flag: &'static str },
    #[error("--network takes mutinynet or regtest, not {given:?}")]
    Network { given: String },
    #[error("--port takes a port number, not {given:?}")]
    Port {
        given: String,
        #[source]
        source: ParseIntError,
    },
    #[error("unknown argument {given:?}")]
    Unknown { given: String },
}

fn parse(mut args: impl Iterator<Item = String>) -> Result<Config, Usage> {
    let mut config = Config {
        state_dir: PathBuf::from("target/sim-state"),
        network: Network::Mutinynet,
        fresh: false,
        no_sleep: false,
        http: None,
    };
    let mut port = web::DEFAULT_PORT;
    let mut headless = false;
    while let Some(arg) = args.next() {
        let mut value = |flag| args.next().ok_or(Usage::Missing { flag });
        match arg.as_str() {
            "--fresh" => config.fresh = true,
            "--headless" => headless = true,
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
            "--port" => {
                let given = value("--port")?;
                port = given
                    .parse()
                    .map_err(|source| Usage::Port { given, source })?;
            }
            "--state-dir" => config.state_dir = value("--state-dir")?.into(),
            _ => return Err(Usage::Unknown { given: arg }),
        }
    }
    config.http = (!headless).then_some(port);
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
        Error::Bind(_) | Error::Lock(_) | Error::Web(_) => ExitCode::from(2),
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
                http: Some(8090),
            })
        );
    }

    #[test]
    fn a_port_is_taken_unless_headless() {
        let http = |args: &[&str]| parsed(args).map(|config| config.http);
        assert_eq!(http(&["--port", "0"]), Ok(Some(0)));
        assert_eq!(http(&["--port", "0", "--headless"]), Ok(None));
        assert!(matches!(
            http(&["--port", "65536"]),
            Err(Usage::Port { given, .. }) if given == "65536"
        ));
        assert_eq!(http(&["--port"]), Err(Usage::Missing { flag: "--port" }));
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
                http: None,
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
            parsed(&["--socket"]),
            Err(Usage::Unknown {
                given: "--socket".to_owned()
            })
        );
    }
}
