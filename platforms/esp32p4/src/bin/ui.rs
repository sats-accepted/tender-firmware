//! Spec 01, the iteration loop: the UI-only image. Runs the UI loop behind a fake node following
//! the scenario named at build in `EMLIT_UI_SCENARIO` (`boot` if unset), or, for `samples`, shows
//! and dumps each sample screen once and stays. No node, no Wi-Fi and nothing secret compiled in.

use core::time::Duration;
use std::io::Write;
use std::time::Instant;

use emlit_esp32p4::display::{self, Panel};
use emlit_esp32p4::heap;
use emlit_esp32p4::ui::{self, Backer};
use emlit_ui::{
    Fake, Frame, Model, Network, Report, Scenario, Time, Update, draw, dump, same, samples,
};
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::sys::EspError;

/// What the image shows.
#[derive(Clone, Copy)]
enum Image {
    Fake(Scenario),
    Samples,
}

const NAME: &str = match option_env!("EMLIT_UI_SCENARIO") {
    Some(name) => name,
    None => "boot",
};
/// Evaluated at build, so an unknown name fails the build.
const IMAGE: Image = match Scenario::named(NAME) {
    Some(scenario) => Image::Fake(scenario),
    None if same(NAME, "samples") => Image::Samples,
    None => panic!("EMLIT_UI_SCENARIO names no scenario: samples, boot, halted, address-fails"),
};
/// How long each sample stays on screen.
const SAMPLE_PERIOD: Duration = Duration::from_secs(5);
/// How often the fake node looks at the time when no request comes.
const FAKE_POLL: Duration = Duration::from_millis(50);

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("bringing up the panel")]
    Panel(#[source] display::Error),
    #[error("taking the peripherals")]
    Peripherals(#[source] EspError),
    #[error("sending sample {name} to the panel")]
    Sample {
        name: &'static str,
        #[source]
        source: display::Error,
    },
    #[error("starting the fake node's thread")]
    Spawn(#[source] std::io::Error),
    #[error("sending the UI's frame to the panel")]
    Ui(#[source] display::Error),
}

fn main() -> Result<(), Error> {
    let started = Instant::now();
    // Without it, esp-idf-sys's runtime patches are dropped at link time.
    esp_idf_svc::sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();
    log::info!("emlit {} UI-only, {NAME}", env!("CARGO_PKG_VERSION"));

    let peripherals = Peripherals::take().map_err(Error::Peripherals)?;
    let (mut panel, controller) =
        ui::devices(peripherals.spi2, peripherals.i2c0, peripherals.pins).map_err(Error::Panel)?;
    heap::log();

    match IMAGE {
        Image::Fake(scenario) => {
            let (ui, backer) = ui::boundary();
            let boot = Time(ui::now().0.saturating_sub(started.elapsed()));
            let fake = Fake::new(scenario, boot);
            std::thread::Builder::new()
                .name("fake-node".to_owned())
                .spawn(move || fake_node(fake, &backer, started))
                .map_err(Error::Spawn)?;
            let Err(error) = ui::run(panel, controller, &ui, Network::Mutinynet);
            Err(Error::Ui(error))
        }
        Image::Samples => {
            let mut frame = Frame::new();
            samples().iter().try_for_each(|sample| {
                show(&mut panel, &mut frame, &sample.model, sample.name)?;
                std::thread::sleep(SAMPLE_PERIOD);
                Ok(())
            })?;
            loop {
                std::thread::park();
            }
        }
    }
}

/// Runs `fake` against the time since `started`: takes the UI's requests as they come, and
/// passes on each new report and each answer as it falls due, until the UI stops.
fn fake_node(mut fake: Fake, backer: &Backer, started: Instant) {
    let reporter = backer.reporter();
    let mut last: Option<Report> = None;
    while let Ok(request) = backer.request(FAKE_POLL) {
        let elapsed = started.elapsed();
        if let Some(request) = request {
            fake = fake.asked(request, elapsed);
        }
        let (next, report, answer) = fake.at(elapsed);
        fake = next;
        if last.as_ref() != Some(&report) {
            reporter.report(report.clone());
            last = Some(report);
        }
        if let Some(answer) = answer
            && let Err(error) = backer.answer(answer)
        {
            log::warn!("answering the UI: {error}");
            return;
        }
    }
}

/// Draws `model`, sends it to the panel and dumps it under `name`.
fn show(
    panel: &mut Panel,
    frame: &mut Frame,
    model: &Model,
    name: &'static str,
) -> Result<(), Error> {
    let start = Instant::now();
    draw(model, frame);
    let drawn = start.elapsed();
    panel
        .show(Update::whole(frame))
        .map_err(|source| Error::Sample { name, source })?;
    let shown = start.elapsed();
    let mut console = std::io::stdout().lock();
    if let Err(error) = dump::encode(name, frame).try_for_each(|line| writeln!(console, "{line}")) {
        log::warn!("dumping {name} to the console: {error}");
    }
    drop(console);
    log::info!(
        "{name}: drawn in {drawn:?}, sent in {:?}, dumped in {:?}",
        shown.saturating_sub(drawn),
        start.elapsed().saturating_sub(shown)
    );
    Ok(())
}
