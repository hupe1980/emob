//! Which obligation year a kilowatt-hour belongs to.
//!
//! `[38k §5(1)]` counts electricity withdrawn **in the obligation year**, and
//! that is a German calendar year: it begins at 23:00 UTC on 31 December. A
//! quarter hour belongs to the day it **began** on, so the one running 23:45
//! to 00:00 local time is still the old year's — though metrology labels it
//! `01-01T00:00` `[PTB-A 50.7 §3.1.7.2]`.

use std::sync::LazyLock;

use emob_core::TimeZone;
use time::{Date, OffsetDateTime};

static GERMANY: LazyLock<TimeZone> =
    LazyLock::new(|| TimeZone::new("Europe/Berlin").expect("the bundled database holds it"));

/// The day an instant falls on in Germany.
#[must_use]
pub fn german_day(at: OffsetDateTime) -> Date {
    GERMANY.local(at).date
}
