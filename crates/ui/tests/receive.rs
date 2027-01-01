//! Spec 01, Screens: the receive screen's QR code scans back to the address's URI, with its
//! amount, and the invoice screen's to the invoice's.

use core::time::Duration;
use std::error::Error;

use bech32::segwit::{self, VERSION_1};
use embedded_graphics::pixelcolor::RgbColor;
use tender_fw_ui::{
    Address, Button, Entry, Frame, HEIGHT, INVOICE_MAX, Invoice, InvoiceText, Invoicing, Kept,
    LocalRate, Model, Msat, Network, NoAddress, NoInvoice, Paid, ParseAddressError, PaymentHash,
    Pending, Phase, PinStatus, Readings, Receive, Report, Request, Sats, Screen, Step, Synced,
    Ticket, Time, Typed, WIDTH, draw,
};

/// Every QR code a decoder finds in the frame's green channel: its version, its error
/// correction level as the format bits write it, and its content.
#[expect(
    clippy::indexing_slicing,
    reason = "x < WIDTH, y < HEIGHT (rqrr 0.11); a frame holds WIDTH * HEIGHT pixels"
)]
fn scanned(frame: &Frame) -> Vec<Result<(usize, u16, String), rqrr::DeQRError>> {
    let pixels: Vec<_> = frame.pixels().collect();
    let (width, height) = (WIDTH as usize, HEIGHT as usize);
    let mut image = rqrr::PreparedImage::prepare_from_greyscale(width, height, |x, y| {
        pixels[y * width + x].g() << 2
    });
    image
        .detect_grids()
        .iter()
        .map(|grid| {
            grid.decode()
                .map(|(meta, content)| (meta.version.0, meta.ecc_level, content))
        })
        .collect()
}

/// A model showing `phase`, on a board with no PIN.
fn running(network: Network, phase: Phase) -> Model {
    let mut model = Model::new(
        Some(network),
        Report::Starting(Step::Wifi),
        Time(Duration::ZERO),
    );
    model.pin_status(PinStatus::Unset, Duration::ZERO);
    model.phase = phase;
    model
}

/// `model` on regtest.
fn regtest(mut model: Model) -> Model {
    model.network = Some(Network::Regtest);
    model
}

fn receiving(receive: Receive, amount: Option<Typed>) -> Model {
    running(
        Network::Mutinynet,
        Phase::Running {
            age: Synced::Never,
            readings: Readings {
                held: None,
                offline: false,
                peers: 0,
                pending: Pending {
                    closing: None,
                    incoming: None,
                    sending: None,
                },
                routing_paused: false,
                spendable: Sats(0),
                synced: None,
                uncounted: false,
            },
            screen: Screen::Receive { receive, amount },
        },
    )
}

/// The format bits' code for level M.
const LEVEL_M: u16 = 0;

#[test]
fn the_qr_code_scans_back_to_the_uri_at_version_3_level_m() -> Result<(), ParseAddressError> {
    let address = Address::new(
        "tb1qghfhmd4zh7ncpmxl3qzhmq566jk8ckq4gafnmg",
        Network::Mutinynet,
    )?;
    let mut frame = Frame::new();
    draw(&receiving(Receive::Address(address), None), &mut frame);
    assert_eq!(
        scanned(&frame),
        [Ok((
            3,
            LEVEL_M,
            "bitcoin:TB1QGHFHMD4ZH7NCPMXL3QZHMQ566JK8CKQ4GAFNMG".to_owned()
        ))]
    );
    Ok(())
}

#[test]
fn a_failed_handout_draws_no_qr_code() {
    let mut frame = Frame::new();
    draw(
        &receiving(
            Receive::Failed {
                error: NoAddress::Node {
                    reason: "Failed to conduct wallet operation.".into(),
                },
            },
            None,
        ),
        &mut frame,
    );
    assert_eq!(scanned(&frame), []);
}

#[test]
fn an_address_with_an_amount_decodes_to_its_uri() -> Result<(), Box<dyn Error>> {
    // Segwit's longest program, 40 bytes (spec 01, External evidence).
    let longest = segwit::encode(Network::Mutinynet.hrp(), VERSION_1, &[0; 40])?;
    let addresses = [
        ("tb1qghfhmd4zh7ncpmxl3qzhmq566jk8ckq4gafnmg", 4),
        (longest.as_str(), 5),
    ];
    let amounts = [(1, "0.00000001"), (999_999_999, "9.99999999")];
    let scans = addresses
        .iter()
        .flat_map(|&address| amounts.iter().map(move |&amount| (address, amount)))
        .map(|((address, version), (sats, btc))| {
            let shown = Address::new(address, Network::Mutinynet)?;
            let mut frame = Frame::new();
            draw(
                &receiving(Receive::Address(shown), Some(Typed::try_from(Sats(sats))?)),
                &mut frame,
            );
            let uri = format!("bitcoin:{}?amount={btc}", address.to_ascii_uppercase());
            Ok((scanned(&frame), vec![Ok((version, LEVEL_M, uri))]))
        })
        .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
    assert!(
        scans.iter().all(|(scanned, expected)| scanned == expected),
        "{scans:#?}"
    );
    Ok(())
}

fn invoicing(invoicing: Invoicing) -> Model {
    let mut model = receiving(Receive::Unanswered, None);
    if let Phase::Running { screen, .. } = &mut model.phase {
        *screen = Screen::Invoice {
            invoicing,
            kept: Kept::Nothing,
        };
    }
    model
}

#[test]
fn an_invoice_frame_decodes_to_its_uri() -> Result<(), Box<dyn Error>> {
    let amount = Typed::try_from(Sats(999_999_999))?;
    let head = "lntbs9999999990n1";
    let scans = [(387, 12), (INVOICE_MAX, 13)]
        .into_iter()
        .map(|(length, version)| {
            let bolt11 = format!(
                "{head}{}",
                "qpzry9x8"
                    .repeat(60)
                    .get(..length - head.len())
                    .unwrap_or("")
            );
            let uri = format!("bitcoin:?lightning={}", bolt11.to_ascii_uppercase());
            let invoice = Invoice::new(
                InvoiceText {
                    bolt11: &bolt11,
                    qr: &uri,
                },
                Some(Msat(999_999_999_000)),
                amount,
                Msat(10_000_000),
                Time(Duration::ZERO),
                PaymentHash([0; 32]),
                Network::Mutinynet,
            )?;
            let mut frame = Frame::new();
            draw(
                &invoicing(Invoicing::Shown {
                    ticket: Ticket(0),
                    invoice,
                    fiat: None,
                }),
                &mut frame,
            );
            Ok((scanned(&frame), vec![Ok((version, LEVEL_M, uri))]))
        })
        .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
    assert!(
        scans.iter().all(|(scanned, expected)| scanned == expected),
        "{scans:#?}"
    );
    Ok(())
}

#[test]
fn an_invoice_asked_for_draws_no_qr_code() -> Result<(), Box<dyn Error>> {
    let mut typed = receiving(Receive::Unanswered, None);
    if let Phase::Running { screen, .. } = &mut typed.phase {
        *screen = Screen::Amount {
            entry: Entry::Sats(Some(Typed::try_from(Sats(20_000))?)),
            local: LocalRate::Unwanted,
            kept: Kept::Nothing,
        };
    }
    let (asked, request) = typed.tapped(Button::Invoice, Time(Duration::ZERO));
    assert!(matches!(request, Some(Request::Invoice { .. })));
    for seconds in [0, 1, 89, 90] {
        let mut frame = Frame::new();
        draw(
            &asked.clone().ticked(Time(Duration::from_secs(seconds))),
            &mut frame,
        );
        assert_eq!(scanned(&frame), [], "{seconds} s");
    }
    Ok(())
}

#[test]
fn an_invoice_refused_or_ended_draws_no_qr_code() {
    for state in [
        Invoicing::Expired,
        Invoicing::Failed {
            error: NoInvoice::TooMany,
        },
        Invoicing::Lapsed {
            ticket: Ticket(0),
            payment_hash: PaymentHash([0; 32]),
            fiat: None,
        },
        Invoicing::Received {
            paid: Paid::new(Msat(19_800_000), Msat(200_000)),
            fiat: None,
        },
        Invoicing::Unwatched {
            reason: "offline".into(),
        },
    ] {
        let mut frame = Frame::new();
        draw(&invoicing(state.clone()), &mut frame);
        assert_eq!(scanned(&frame), [], "{state:?}");
    }
}

#[test]
fn a_regtest_address_qr_code_scans_back_to_its_uri() -> Result<(), Box<dyn Error>> {
    let p2wpkh = "bcrt1qw508d6qejxtdg4y5r3zarvary0c5xw7kygt080";
    let longest = segwit::encode(Network::Regtest.hrp(), VERSION_1, &[0; 40])?;
    for (address, version) in [(p2wpkh, 3), (longest.as_str(), 4)] {
        let mut frame = Frame::new();
        let plain = Address::new(address, Network::Regtest)?;
        draw(
            &regtest(receiving(Receive::Address(plain), None)),
            &mut frame,
        );
        assert_eq!(
            scanned(&frame),
            [Ok((
                version,
                LEVEL_M,
                format!("bitcoin:{}", address.to_ascii_uppercase())
            ))]
        );
    }
    for (address, version) in [(p2wpkh, 4), (longest.as_str(), 5)] {
        for (sats, btc) in [(1, "0.00000001"), (999_999_999, "9.99999999")] {
            let shown = Address::new(address, Network::Regtest)?;
            let mut frame = Frame::new();
            draw(
                &regtest(receiving(
                    Receive::Address(shown),
                    Some(Typed::try_from(Sats(sats))?),
                )),
                &mut frame,
            );
            let uri = format!("bitcoin:{}?amount={btc}", address.to_ascii_uppercase());
            assert_eq!(scanned(&frame), [Ok((version, LEVEL_M, uri))]);
        }
    }
    Ok(())
}

#[test]
fn a_regtest_invoice_frame_decodes_to_its_uri() -> Result<(), Box<dyn Error>> {
    let amount = Typed::try_from(Sats(999_999_999))?;
    let head = "lnbcrt9999999990n1";
    for (length, version) in [(387, 12), (INVOICE_MAX, 13)] {
        let bolt11 = format!(
            "{head}{}",
            "qpzry9x8"
                .repeat(60)
                .get(..length - head.len())
                .unwrap_or("")
        );
        let uri = format!("bitcoin:?lightning={}", bolt11.to_ascii_uppercase());
        let invoice = Invoice::new(
            InvoiceText {
                bolt11: &bolt11,
                qr: &uri,
            },
            Some(Msat(999_999_999_000)),
            amount,
            Msat(10_000_000),
            Time(Duration::ZERO),
            PaymentHash([0; 32]),
            Network::Regtest,
        )?;
        let mut frame = Frame::new();
        draw(
            &regtest(invoicing(Invoicing::Shown {
                ticket: Ticket(0),
                invoice,
                fiat: None,
            })),
            &mut frame,
        );
        assert_eq!(scanned(&frame), [Ok((version, LEVEL_M, uri))]);
    }
    Ok(())
}

#[test]
fn the_header_differs_between_mutinynet_and_regtest() {
    let status = |network| {
        running(
            network,
            Phase::Running {
                age: Synced::Never,
                readings: Readings {
                    held: None,
                    offline: false,
                    peers: 0,
                    pending: Pending {
                        closing: None,
                        incoming: None,
                        sending: None,
                    },
                    routing_paused: false,
                    spendable: Sats(0),
                    synced: None,
                    uncounted: false,
                },
                screen: Screen::Status(Kept::Nothing),
            },
        )
    };
    let mut mutinynet_frame = Frame::new();
    let mut regtest_frame = Frame::new();
    draw(&status(Network::Mutinynet), &mut mutinynet_frame);
    draw(&status(Network::Regtest), &mut regtest_frame);
    let region = regtest_frame.changed(&mutinynet_frame);
    assert!(region.is_some_and(|region| region.bottom() < 40));
}
