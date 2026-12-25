//! What finance staff do: credit a handed-over line, and read what the account
//! system took.

mod credit;
mod handovers;

use std::sync::Arc;

use axum::Router;

use crate::Page;

#[cfg(test)] // The desk's schema names them.
pub(crate) use credit::{CreditDecision, MonthLines};
#[cfg(test)] // The desk's schema names them.
pub(crate) use handovers::HandoverList;

pub(crate) fn routes() -> Router<Arc<Page>> {
    credit::routes().merge(handovers::routes())
}
