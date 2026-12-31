//! `emob`, the command line: checks a charging session's signed meter values, offline.
//!
//! - `emob verify <transparency-file>` checks every value of the S.A.F.E. container a
//!   receipt page hands out against the key it carries (`[MessEG §33]`: the driver must
//!   be able to check the value), with [`emob_verify::check`], the same function the
//!   receipt page runs in the browser.
//! - `emob mcp` serves the same check to an MCP host over stdio; see [`mcp`].
//! - `emob security-txt [estate]` drafts the deployment's security.txt from the estate's
//!   `[security]` section, with a `Canonical` for every public URL its daemons answer on,
//!   for the operator to read and sign [RFC 9116].
//! - `emob subject <issuer> <sub>` prints how journals name that person, to find who
//!   `operator:<id>` is.
//! - `emob accounts import --id <id> --on <date> --total <amount> items.csv` writes the
//!   account system's import body for another ledger's open items; see [`accounts`].
//!
//! Exit status: `0` every value verified · `1` at least one did not · `2` none failed but
//! one could not be checked · `64` usage · `65` an import that was refused · `66` the
//! file is unreadable or not a transparency file.

use std::io::Write as _;
use std::process::ExitCode;

use emob_verify::Verdict;

mod accounts;
mod mcp;

const USAGE: &str = "usage: emob verify <transparency-file>\n       emob mcp\n       emob security-txt [estate]\n       emob subject <issuer> <sub>\n       \
    emob accounts import --id <id> --on <date> --total <amount> <items.csv>\n\n\
    verify  Checks every signed meter value in a S.A.F.E. transparency file against\n\
            the key it carries, offline. Exit 0 = all verified, 1 = one did not\n\
            verify, 2 = one could not be checked here.\n\
    mcp     Serves the same check to an MCP host over stdio.\n\
    security-txt  Drafts security.txt from the estate's [security] section (default:\n\
            $EMOB_ESTATE or ./estate.toml), to sign with gpg --clearsign.\n\
    subject  Prints the id journals and the desk hold for a person: a digest of\n\
            the provider's issuer and the person's `sub` there.\n\
    accounts import  Writes the account system's import body for open items\n\
            (account,key,contract,due,amount,text) to stdout. Items that do not\n\
            sum to --total write nothing.\n";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut out = std::io::stdout().lock();
    let mut err = std::io::stderr().lock();
    let code = match args.as_slice() {
        [command] if command == "mcp" => {
            drop((out, err));
            return match mcp::serve() {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("emob mcp: {error}");
                    ExitCode::FAILURE
                }
            };
        }
        [command, path] if command == "verify" => verify(path, &mut out, &mut err),
        [command] if command == "security-txt" => {
            security_txt(&emob_service::estate::path(), &mut out, &mut err)
        }
        [command, path] if command == "security-txt" => {
            security_txt(std::path::Path::new(path), &mut out, &mut err)
        }
        [command, issuer, sub] if command == "subject" => {
            let _ = writeln!(out, "{}", emob_service::oidc::subject(issuer, sub));
            0
        }
        [command, action, rest @ ..] if command == "accounts" && action == "import" => {
            accounts_import(rest, &mut out, &mut err)
        }
        [flag] if flag == "-h" || flag == "--help" => {
            let _ = out.write_all(USAGE.as_bytes());
            0
        }
        _ => {
            let _ = err.write_all(USAGE.as_bytes());
            64
        }
    };
    ExitCode::from(code)
}

/// One value's outcome, before it is printed.
enum Outcome {
    Checked(emob_verify::Check),
    NotOcmf(String),
    NoKey,
}

fn verify(path: &str, out: &mut impl std::io::Write, err: &mut impl std::io::Write) -> u8 {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => {
            let _ = writeln!(err, "emob verify: {path}: {error}");
            return 66;
        }
    };
    let values = match emob_eichrecht::transparency::from_xml(&text) {
        Ok(values) => values,
        Err(error) => {
            let _ = writeln!(
                err,
                "emob verify: {path} is not a transparency file: {error}"
            );
            return 66;
        }
    };
    if values.entries.is_empty() {
        let _ = writeln!(err, "emob verify: {path} holds no value");
        return 66;
    }

    let (mut verified, mut failed, mut unchecked) = (0usize, 0usize, 0usize);
    let _ = writeln!(out, "{path}: {} signed value(s)", values.entries.len());
    for (index, entry) in values.entries.iter().enumerate() {
        let outcome = if !entry.is_ocmf() {
            Outcome::NotOcmf(entry.format.clone())
        } else if let Some(key) = &entry.public_key {
            Outcome::Checked(emob_verify::check(&entry.signed_data, key))
        } else {
            Outcome::NoKey
        };
        let (mark, what, sentence) = match &outcome {
            Outcome::Checked(check) => {
                let what = check
                    .readings
                    .iter()
                    .map(|r| format!("{} {} {} {}", r.marker, r.value, r.unit, r.time))
                    .collect::<Vec<_>>()
                    .join(" · ");
                match check.verdict {
                    Verdict::Verified => verified += 1,
                    Verdict::NotVerified | Verdict::KeyMismatch => failed += 1,
                    _ => unchecked += 1,
                }
                let mark = match check.verdict {
                    Verdict::Verified => "✓",
                    Verdict::NotVerified | Verdict::KeyMismatch => "✗",
                    _ => "?",
                };
                (mark, what, check.verdict.sentence().to_owned())
            }
            Outcome::NotOcmf(format) => {
                unchecked += 1;
                (
                    "?",
                    String::new(),
                    format!("not an OCMF value (format {format:?})"),
                )
            }
            Outcome::NoKey => {
                unchecked += 1;
                (
                    "?",
                    String::new(),
                    "the file carries no key for this value".to_owned(),
                )
            }
        };
        // The sentence sits under the value, indented past the mark and number.
        let indent = " ".repeat(8);
        let _ = writeln!(out, "  {mark} {:>2}  {what}", index + 1);
        let _ = writeln!(out, "{indent}{sentence}");
    }
    let _ = writeln!(
        out,
        "{verified} verified, {failed} not verified, {unchecked} not checkable here"
    );
    if failed > 0 {
        1
    } else if unchecked > 0 {
        2
    } else {
        0
    }
}

/// `--id`, `--on`, `--total` in any order, then the file.
fn accounts_import(
    args: &[String],
    out: &mut impl std::io::Write,
    err: &mut impl std::io::Write,
) -> u8 {
    let (mut id, mut on, mut total, mut path) = (None, None, None, None);
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let slot = match arg.as_str() {
            "--id" => &mut id,
            "--on" => &mut on,
            "--total" => &mut total,
            _ if path.is_none() && !arg.starts_with("--") => {
                path = Some(arg);
                continue;
            }
            _ => {
                let _ = err.write_all(USAGE.as_bytes());
                return 64;
            }
        };
        *slot = rest.next();
    }
    let (Some(id), Some(on), Some(total), Some(path)) = (id, on, total, path) else {
        let _ = err.write_all(USAGE.as_bytes());
        return 64;
    };
    let csv = match std::fs::read_to_string(path) {
        Ok(csv) => csv,
        Err(error) => {
            let _ = writeln!(err, "emob accounts import: {path}: {error}");
            return 66;
        }
    };
    match accounts::body(&accounts::Import { id, on, total }, &csv) {
        Ok(body) => {
            if writeln!(out, "{body:#}").is_err() {
                return 74;
            }
            0
        }
        Err(why) => {
            let _ = writeln!(err, "emob accounts import: {path}: {why}");
            65
        }
    }
}

fn security_txt(
    estate: &std::path::Path,
    out: &mut impl std::io::Write,
    err: &mut impl std::io::Write,
) -> u8 {
    let text = match std::fs::read_to_string(estate) {
        Ok(text) => text,
        Err(error) => {
            let _ = writeln!(err, "emob security-txt: {}: {error}", estate.display());
            return 66;
        }
    };
    match emob_service::security_txt::draft_estate(&text) {
        Ok(draft) => {
            if out.write_all(draft.as_bytes()).is_err() {
                return 74;
            }
            0
        }
        Err(error) => {
            let _ = writeln!(err, "emob security-txt: {}: {error}", estate.display());
            66
        }
    }
}
