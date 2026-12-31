//! The OICP wire: Hubject's hub-and-spoke roaming.
//!
//! OICP partners talk only to Hubject, over mutual TLS, and Hubject calls back for the reverse
//! direction. The canonical record is the same as for [`crate::ocpi`].
//!
//! # What differs from OCPI
//!
//! - An OICP charge detail record carries no money. It names a `PartnerProductID`, and the
//!   provider computes the price from the *pricing product* both sides agreed on
//!   `[OICP 2.3 §PricingProductData]`. [`cdr::to_oicp`] notes that on every record.
//! - It has four timestamps: `SessionStart`/`SessionEnd` and `ChargingStart`/`ChargingEnd`. The
//!   time a car is connected before it charges can be stated.
//!
//! # What is here
//!
//! - [`cdr`]: the canonical CDR onto OICP's `ChargeDetailRecord`, and back.
//! - [`pricing`]: the canonical tariff onto a `PricingProductDataRecord`, the only place a
//!   price crosses this wire.

pub mod cdr;
pub mod pricing;
