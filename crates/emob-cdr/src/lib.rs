//! Charge detail records: the claim two companies settle against.
//!
//! ```
//! use emob_cdr::CdrLedger;
//!
//! // A ledger accepts each record exactly once; an empty one holds nothing.
//! let ledger = CdrLedger::new();
//! assert_eq!(ledger.iter().count(), 0);
//! ```
//!
//! # What is here
//!
//! - [`cdr`]: the record and its builder. The periods sum to the total, the signed evidence is
//!   referenced by digest, and the record is immutable: a correction is a new record.
//! - [`ledger`]: accepts each record once and tells a retransmission from a conflict.
//! - [`mod@validate`]: checks a partner's record and lists every problem, blocking or not.
//!
//! # Checks against the signed evidence
//!
//! The builder compares what the session says with what the meter signed. It reads the evidence
//! through [`EvidenceRef::from_evidence`](cdr::EvidenceRef::from_evidence).
//!
//! - Energy: when the signatures or the chain fail, the energy is not billable.
//! - Direction: `[OCMF Tab. 25]` reserves `B*` for import and `C*` for export, so a draw
//!   claimed over a `C2` register is refused.
//! - Identification: a session that claims Plug & Charge while its signed record reports a bare
//!   RFID UID is refused `[OCMF Tab. 11]`.
//! - Duration: a price per minute, such as the occupancy fee of `[AFIR Art. 5(4)]`, needs a
//!   clock the signed record supports `[OCMF Tab. 19]`. A price per kWh does not.
//!
//! # No I/O, no clock
//!
//! Every instant is an argument. The ledger is in memory; a service persists it.

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::pedantic)]
#![allow(clippy::module_name_repetitions)]

pub mod cdr;
pub mod error;
pub mod feed_back;
pub mod ledger;
pub mod validate;

pub use cdr::{Cdr, CdrBuilder, CdrKey, ChargingPeriod, Cost, EvidenceRef};
pub use error::CdrError;
pub use feed_back::FeedBackCredit;
pub use ledger::{Acceptance, CdrLedger};
pub use validate::{Finding, Report, Severity, validate};
