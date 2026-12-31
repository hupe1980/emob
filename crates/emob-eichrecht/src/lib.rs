//! German calibration law (Eichrecht) for EV charging: signed meter values, verified from
//! the station's signature to the invoice line.
//!
//! A customer may be billed for a measured value only if they can verify it, long after
//! the session `[MessEG §33]`, `[PTB-A 50.7]`, `[REA 6-A]`. So:
//!
//! > **A value that does not verify does not bill.**
//!
//! The only way to a billable quantity is [`Evidence::billable_energy`], which returns
//! `None` when a finding disqualifies it, and an [`Evidence`] can only be built by
//! running the whole check.
//!
//! | Question | Answered by |
//! |---|---|
//! | Did this key produce these bytes? | [`ocmf::verify()`] |
//! | Are any records missing from the session? | [`ocmf::session`] |
//! | Is this key this charge point's key? | [`registry::KeyRegistry`] |
//! | Which quantity does each failure take away? | [`chain::validate()`] |
//! | May the energy be billed? | [`Evidence::billable_energy`] |
//! | May the duration be billed too? | [`Evidence::billable_duration`] |
//! | Can the customer repeat all of that? | [`mod@transparency`] |
//!
//! [`transparency::to_xml`] writes the file the S.A.F.E. Transparenzsoftware reads: each
//! record verbatim beside the key it was checked against. [`transparency::from_xml`]
//! reads one back when a driver disputes a bill, so the operator can check it against its
//! own registry.
//!
//! # A whole session
//!
//! ```
//! use emob_eichrecht::{Evidence, KeyRegistry};
//! # let raw_records: Vec<String> = vec![];
//! # let registry = KeyRegistry::new();
//! # let session_start = time::OffsetDateTime::UNIX_EPOCH;
//!
//! // The texts outlive the records: a `Record` borrows the bytes its signature
//! // covers, which is the format's central rule rather than an inconvenience.
//! let records = raw_records
//!     .iter()
//!     .map(|r| ocmf::Record::parse(r))
//!     .collect::<Result<Vec<_>, _>>()?;
//! let evidence = Evidence::assemble(&records, &registry, session_start);
//!
//! match evidence.billable_energy() {
//!     Some(energy) => println!("bill {energy}"),
//!     None => for reason in evidence.reasons() {
//!         eprintln!("blocked: {reason}");  // and the session goes to an operator
//!     },
//! }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # No I/O, no clock
//!
//! The key registry is passed in populated and every instant is an argument, so an old
//! dispute replays to the same answer.
//!
//! # Limits
//!
//! [`ocmf`] reads the whole format and verifies four of the seven algorithms of
//! `[OCMF Tab. 22]` in pure Rust. The brainpool pair and secp192k1 need OpenSSL, which
//! this crate does not link; they are recognised and refused by name.

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::pedantic)]
#![allow(clippy::module_name_repetitions)]

pub mod chain;
pub mod error;
pub mod evidence;
pub mod findings;
pub mod registry;
pub mod transparency;

pub use chain::{ChainFinding, ChainReport, Disqualifies, SignedMarker};
pub use error::{EichrechtError, KeyLookupError};
pub use evidence::{Evidence, EvidenceProblem, VerifiedRecord};
pub use findings::{Finding, FindingKind};
// Re-exported so that the `ocmf` version a caller parses with is the one this crate
// validates against.
pub use ocmf::{
    Curve, ObisCode, ParseError, Profile, PublicKey, Record, SignatureAlgorithm, VerifyError,
};
pub use registry::{ComponentRef, KeyRegistry, RegisteredKey, RegistryError};
pub use transparency::TransparencyError;
