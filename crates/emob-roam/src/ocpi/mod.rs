//! The OCPI wire.
//!
//! The canonical version is 2.3.0, the richest of the three. A partner on 2.2.1 is reached by a
//! second translation where the document is sent, and its losses are added to the first account
//! ([`crate::crossing::AbsorbLossy`]).

pub mod cdr;
pub mod inbound;
pub mod location;
pub mod preflight;
pub mod tariff;
