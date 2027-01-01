//! Specs 01 and 05: the simulator's command line.

use std::convert::Infallible;
use std::ffi::OsString;
use std::num::ParseIntError;
use std::path::PathBuf;
use std::process::{Command, ExitCode};

use tender_fw_pin::PinPolicy;
use tender_fw_sim::child::{self, ChildError};
#[cfg(feature = "live")]
use tender_fw_sim::live::{self, LiveError};
use tender_fw_sim::{Config, Error, supervisor, web};
use tender_fw_ui::{Network, SupportEmailError, chain};

const USAGE: &str = "usage: tender-fw-sim [--state-dir <dir>] [--network <mutinynet|regtest>] \
                     [--port <port>] [--support-email <email>] [--headless] [--fresh] [--fused] \
                     [--no-sleep] [--supervise] [--live]";

/// Not for a person: what the supervisor starts its board child with.
const CHILD_FLAG: &str = "--supervised-child";

/// Which process this is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Mode {
    /// A supervisor's board child.
    Child,
    /// The whole simulator, its restarts done in process.
    Single,
    /// The simulator with the board in a child that a restart kills.
    Supervisor,
}

#[derive(Debug, Eq, PartialEq, thiserror::Error)]
enum Usage {
    #[error("--live takes its network only from an explicit --network <mutinynet|regtest>")]
    LiveNetwork,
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
    #[error("--support-email takes a valid ASCII email address, not {given:?}")]
    SupportEmail {
        given: String,
        #[source]
        source: SupportEmailError,
    },
    #[error("unknown argument {given:?}")]
    Unknown { given: String },
}

#[derive(Debug, Eq, PartialEq)]
struct Cli {
    config: Config,
    mode: Mode,
}

fn parse(mut args: impl Iterator<Item = String>) -> Result<Cli, Usage> {
    let mut mode = Mode::Single;
    let mut network_given = false;
    let mut config = Config {
        state_dir: PathBuf::from("target/sim-state"),
        network: Network::Mutinynet,
        pin_policy: PinPolicy::Optional,
        live: false,
        fresh: false,
        no_sleep: false,
        http: None,
        support_email: None,
    };
    let mut port = web::DEFAULT_PORT;
    let mut headless = false;
    while let Some(arg) = args.next() {
        let mut value = |flag| args.next().ok_or(Usage::Missing { flag });
        match arg.as_str() {
            CHILD_FLAG => mode = Mode::Child,
            "--fresh" => config.fresh = true,
            "--fused" => config.pin_policy = PinPolicy::MandatoryBound,
            "--headless" => headless = true,
            "--live" => config.live = true,
            "--network" => {
                network_given = true;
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
            "--supervise" => mode = Mode::Supervisor,
            "--support-email" => {
                let given = value("--support-email")?;
                let email = given
                    .parse()
                    .map_err(|source| Usage::SupportEmail { given, source })?;
                config.support_email = Some(email);
            }
            _ => return Err(Usage::Unknown { given: arg }),
        }
    }
    config.http = (!headless).then_some(port);
    if config.live && !network_given {
        return Err(Usage::LiveNetwork);
    }
    if config.live && mode == Mode::Single {
        mode = Mode::Supervisor;
    }
    Ok(Cli { config, mode })
}

/// The child's arguments: never `--fresh`, which the supervisor applies once.
fn child_args(config: &Config) -> Vec<OsString> {
    let network = match config.network {
        Network::Mutinynet => "mutinynet",
        Network::Regtest => "regtest",
    };
    [CHILD_FLAG, "--network", network, "--state-dir"]
        .map(OsString::from)
        .into_iter()
        .chain([config.state_dir.clone().into_os_string()])
        .chain((config.pin_policy == PinPolicy::MandatoryBound).then(|| OsString::from("--fused")))
        .chain(config.no_sleep.then(|| OsString::from("--no-sleep")))
        .chain(config.live.then(|| OsString::from("--live")))
        .chain(config.support_email.iter().flat_map(|email| {
            [
                OsString::from("--support-email"),
                OsString::from(email.as_str()),
            ]
        }))
        .collect()
}

fn supervise(config: &Config) -> Result<Infallible, Error> {
    let args = child_args(config);
    supervisor::run(config, || {
        // This very image, even once a rebuild has replaced the file it was started from.
        let mut command = Command::new("/proc/self/exe");
        command.args(&args);
        command
    })
}

fn main() -> ExitCode {
    let Cli { config, mode } = match parse(std::env::args().skip(1)) {
        Ok(parsed) => parsed,
        Err(error) => {
            eprintln!("{error}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    // Before the supervisor takes anything, as no respawn would fix it.
    if config.live
        && let Err(error) = check_live(&config)
    {
        eprintln!("{error}");
        return ExitCode::from(2);
    }
    let ran = match mode {
        Mode::Child if config.live => return live_board(&config),
        Mode::Child => return board(&config),
        Mode::Single => tender_fw_sim::run(&config),
        Mode::Supervisor => supervise(&config),
    };
    let Err(error) = ran;
    eprintln!("{}", chain(&error));
    match error {
        Error::Bind(_) | Error::Lock(_) | Error::Refused | Error::Share(_) | Error::Web(_) => {
            ExitCode::from(2)
        }
        Error::Kill(_) | Error::Link(_) | Error::Spawn(_) | Error::Ui(_) | Error::Wipe(_) => {
            ExitCode::from(1)
        }
    }
}

#[cfg(feature = "live")]
fn check_live(config: &Config) -> Result<(), String> {
    live::load(config.network, |name| std::env::var_os(name))
        .map(drop)
        .map_err(|error| chain(&error))
}

#[cfg(not(feature = "live"))]
fn check_live(_: &Config) -> Result<(), String> {
    Err("--live needs a build with --features tender-fw-sim/live".to_owned())
}

/// Exits 2 on what would fail every time, which the supervisor does not respawn.
fn child_status(error: &ChildError) -> ExitCode {
    match error {
        ChildError::Socket(_) | ChildError::State(_) => ExitCode::from(2),
        ChildError::Spawn { .. } | ChildError::Ui(_) => ExitCode::from(1),
    }
}

fn board(config: &Config) -> ExitCode {
    let Err(error) = child::run(config);
    eprintln!("{}", chain(&error));
    child_status(&error)
}

#[cfg(feature = "live")]
fn live_board(config: &Config) -> ExitCode {
    let Err(error) = live::run_child(config);
    eprintln!("{}", chain(&error));
    match error {
        LiveError::Child(error) => child_status(&error),
        LiveError::Env(_) => ExitCode::from(2),
    }
}

/// Unreachable, as [`check_live`] refuses first.
#[cfg(not(feature = "live"))]
fn live_board(_: &Config) -> ExitCode {
    ExitCode::from(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(args: &[&str]) -> Result<Config, Usage> {
        parse(args.iter().map(ToString::to_string)).map(|cli| cli.config)
    }

    #[test]
    fn the_defaults_are_mutinynet_under_target() {
        assert_eq!(
            parsed(&[]),
            Ok(Config {
                state_dir: "target/sim-state".into(),
                network: Network::Mutinynet,
                pin_policy: PinPolicy::Optional,
                live: false,
                fresh: false,
                no_sleep: false,
                http: Some(8090),
                support_email: None,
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
                "--fused",
                "--no-sleep",
                "--support-email",
                "support@example.com",
                "--headless"
            ]),
            Ok(Config {
                state_dir: "s".into(),
                network: Network::Regtest,
                pin_policy: PinPolicy::MandatoryBound,
                live: false,
                fresh: true,
                no_sleep: true,
                http: None,
                support_email: Some("support@example.com".parse().unwrap()),
            })
        );
    }

    #[test]
    fn the_child_is_given_every_setting_but_fresh() {
        for live in [false, true] {
            let config = Config {
                state_dir: "s".into(),
                network: Network::Regtest,
                pin_policy: if live {
                    PinPolicy::MandatoryBound
                } else {
                    PinPolicy::Optional
                },
                live,
                fresh: true,
                no_sleep: true,
                http: Some(1),
                support_email: live.then(|| "support@example.com".parse().unwrap()),
            };
            let args = child_args(&config)
                .into_iter()
                .map(|arg| arg.into_string().unwrap());
            assert_eq!(
                parse(args),
                Ok(Cli {
                    mode: Mode::Child,
                    config: Config {
                        fresh: false,
                        http: Some(8090),
                        ..config
                    },
                })
            );
        }
    }

    #[test]
    fn live_takes_an_explicit_network_and_a_supervised_board() {
        let cli = |args: &[&str]| parse(args.iter().map(ToString::to_string));
        assert_eq!(cli(&["--live"]), Err(Usage::LiveNetwork));
        for network in ["mutinynet", "regtest"] {
            let found = cli(&["--live", "--network", network]).unwrap();
            assert_eq!((found.config.live, found.mode), (true, Mode::Supervisor));
        }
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
