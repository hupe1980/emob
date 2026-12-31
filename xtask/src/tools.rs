//! The estate tools: `cargo xtask <command>`, and the `emob` image's commands.
//!
//! They run the daemons in-process, so they live here and not in the published
//! `emob`, which only verifies meter values.

use std::process::ExitCode;

pub(crate) const USAGE: &str = "usage: cargo xtask check [--secrets] [--schema] <estate.toml>\n       cargo xtask subscribers test <name> [--estate PATH]\n       cargo xtask demo [--check] [--seed N] [--clock RFC3339] [--speed N|max] [--listen IP] [--tls DIR] [--links FILE] [--account-system ADDR]\n       cargo xtask witness [--file PATH] <url>...\n       cargo xtask check-feed <file>\n       cargo xtask qr <estate.toml> <evse-id>\n       cargo xtask recovery-drill | recovery-fixture\n       cargo xtask account-system [--listen ADDR] [--source PREFIX]\n\n\
    check   Checks an estate before a daemon reads it: every section, every\n\
            daemon's own checks, and with --secrets every *_env is set.\n\
            Errors point at the file, the line and the key.\n\
    subscribers test\n\
            Sends one signed sample of every event type a [[subscribers]]\n\
            entry takes, marked emobtest, and prints each answer.\n\
    demo    Runs seven services on loopback: three simulated stations, two roaming\n\
            partners, a seeded morning. --check plays it at full speed and asserts\n\
            what it prints.\n\
    witness Reads each daemon's signed journal head (EMOB_SERVICE_TOKEN) and\n\
            alarms when one went backwards, forked or changed key.\n\
    check-feed\n\
            Reads a DATEX II AFIR file (XML or JSON), lists what the reader\n\
            tolerated and holds every publication to the Mobilithek profile.\n\
    qr      Writes the QR code of a charge point's price page as SVG, for print.\n\
    account-system\n\
            Takes what billd hands over, checked as konto checks it, for tests.\n\
    recovery-drill   Checks a synthetic cold cut inside the isolated recovery launcher.\n\
    recovery-fixture Generates a fresh synthetic recovery fixture from the example estate.\n\
\n\
Meter values are checked by the published CLI: `emob verify`, `emob mcp`.\n";

/// Runs `command` if it is an estate tool; `None` leaves it to the guards.
pub(crate) fn run(command: &str, rest: &[String]) -> Option<ExitCode> {
    let mut out = std::io::stdout().lock();
    let mut err = std::io::stderr().lock();
    let code = match command {
        "recovery-drill" => crate::recovery::main(rest, &mut out),
        "recovery-fixture" => crate::recovery::fixture::main(rest, &mut out),
        "check" => crate::check::main(rest, &mut out, &mut err),
        "qr" => crate::qr::main(rest, &mut out, &mut err),
        "check-feed" => crate::check_feed::main(rest, &mut out, &mut err),
        "subscribers" => crate::subscribers::main(rest, &mut out, &mut err),
        "account-system" => {
            drop((out, err));
            return Some(crate::account_system::main(rest));
        }
        "witness" => {
            drop((out, err));
            return Some(crate::witness::main(rest));
        }
        "demo" => {
            drop((out, err));
            return Some(crate::demo::main(rest));
        }
        _ => return None,
    };
    Some(ExitCode::from(code))
}
