//! What finance staff do: credit a handed-over line, cancel a partner invoice,
//! and read what the account system took.

mod credit;
mod handovers;
mod invoices;

use std::sync::Arc;

use axum::Router;

use crate::Page;

#[cfg(test)] // The desk's schema names them.
pub(crate) use credit::{CreditDecision, MonthLines};
#[cfg(test)] // The desk's schema names them.
pub(crate) use handovers::HandoverList;
#[cfg(test)] // The desk's schema names them.
pub(crate) use invoices::{CancellationPreview, Cancelled, InvoiceRow, InvoiceView};

pub(crate) fn routes() -> Router<Arc<Page>> {
    credit::routes()
        .merge(handovers::routes())
        .merge(invoices::routes())
}
