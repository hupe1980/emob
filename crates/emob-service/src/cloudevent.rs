//! The shell's half of the envelope: the deployment's `source`, the running
//! trace, and reading a CDR delivery.
//!
//! The envelope itself, the catalogue and the receiver's checks are
//! [`emob_events`], which a receiver uses without this crate. What is here
//! needs the shell: the `[deployment]` of the estate file, and the span a
//! daemon is running in.
//!
//! ```
//! use emob_events::{Actor, cdr};
//! use emob_events::envelope::Cause;
//! use emob_service::cloudevent::Emitter;
//! use emob_service::estate::Deployment;
//!
//! let deployment = Deployment::new("https://emob.example", "swm")?;
//! let csmsd = Emitter::new(&deployment, "csmsd");
//! let at = time::macros::datetime!(2026-11-19 12:00 UTC);
//! let event = csmsd.event("DE*ABC*E0001*1", &cdr::ISSUED, "session/S-1", &Cause::by(&Actor::Timer), at, 42)?;
//! assert_eq!(event.source, "https://emob.example/tenants/swm/emob/csmsd");
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

use emob_events::EventType;
use emob_events::envelope::{self, Cause, CloudEvent, Envelope, Refusal};
use serde::de::DeserializeOwned;

use crate::estate::Deployment;

/// The emitter of one daemon of a deployment.
///
/// [`envelope::Emitter`] with the `source` the deployment names, and the
/// running span's `traceparent` on every event whose cause carries none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Emitter {
    inner: envelope::Emitter,
}

impl Emitter {
    /// The emitter of `daemon` in this deployment.
    #[must_use]
    pub fn new(deployment: &Deployment, daemon: &str) -> Self {
        Self {
            inner: envelope::Emitter::new(deployment.source(daemon)),
        }
    }

    /// The `source` it stamps.
    #[must_use]
    pub fn source(&self) -> &str {
        self.inner.source()
    }

    /// An event of a catalogue type: [`envelope::Emitter::event`], traced.
    ///
    /// # Errors
    ///
    /// As [`envelope::Emitter::event`].
    pub fn event<D>(
        &self,
        id: impl Into<String>,
        entry: &'static EventType,
        partition: impl Into<String>,
        cause: &Cause<'_>,
        at: time::OffsetDateTime,
        data: D,
    ) -> Result<CloudEvent<D>, Envelope> {
        let current = cause.traceparent().is_none().then(trace::current).flatten();
        let cause = current
            .as_deref()
            .map_or(*cause, |traceparent| cause.traced(Some(traceparent)));
        self.inner.event(id, entry, partition, &cause, at, data)
    }
}

/// W3C trace context from the running span.
pub mod trace {
    /// The current span's `traceparent`, when a tracer is exporting.
    #[must_use]
    pub fn current() -> Option<String> {
        use opentelemetry::trace::TraceContextExt as _;
        use tracing_opentelemetry::OpenTelemetrySpanExt as _;
        let context = tracing::Span::current().context();
        let span = context.span();
        let span = span.span_context();
        span.is_valid().then(|| {
            format!(
                "00-{}-{}-{:02x}",
                span.trace_id(),
                span.span_id(),
                span.trace_flags().to_u8()
            )
        })
    }
}

/// Read a signed CDR from `csmsd` of this deployment.
///
/// A conforming dry run returns `None` and never reaches settlement. Call after verifying the
/// signature and freshness of the raw body.
///
/// # Errors
///
/// Refuses an unexpected source, schema, classification, delivery ID or malformed event.
pub fn open_cdr<D: DeserializeOwned>(
    body: &[u8],
    delivery_id: &str,
    csmsd: &str,
) -> Result<Option<D>, Refusal> {
    let event =
        envelope::open_as::<Box<serde_json::value::RawValue>>(body, &emob_events::cdr::ISSUED)?;
    if event.source != csmsd || event.id != delivery_id {
        return Err(Refusal::Malformed(
            "unexpected CDR source or event id".into(),
        ));
    }
    match event.extensions.get("emobtest") {
        Some(serde_json::Value::Bool(true)) => Ok(None),
        None | Some(serde_json::Value::Bool(false)) => serde_json::from_str(event.data.get())
            .map(Some)
            .map_err(|error| Refusal::Malformed(error.to_string())),
        Some(_) => Err(Refusal::Malformed("emobtest must be a boolean".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use emob_events::Actor;

    fn emitter(daemon: &str) -> Emitter {
        Emitter::new(
            &Deployment::new("https://emob.example", "swm").unwrap(),
            daemon,
        )
    }

    fn at() -> time::OffsetDateTime {
        time::macros::datetime!(2026-11-19 12:00 UTC)
    }

    const CSMSD: &str = "https://emob.example/tenants/swm/emob/csmsd";

    #[test]
    fn a_signed_sample_still_has_to_identify_its_source_schema_and_delivery() {
        let sample = |daemon: &str, entry: &'static EventType| {
            let mut event = emitter(daemon)
                .event(
                    "sample-1",
                    entry,
                    "session/S-1",
                    &Cause::by(&Actor::Timer),
                    at(),
                    (),
                )
                .unwrap();
            event.extensions.insert("emobtest".into(), true.into());
            serde_json::to_vec(&event).unwrap()
        };
        let body = sample("csmsd", &emob_events::cdr::ISSUED);
        assert!(
            open_cdr::<String>(&body, "sample-1", CSMSD)
                .unwrap()
                .is_none()
        );
        assert!(open_cdr::<String>(&body, "another", CSMSD).is_err());
        assert!(
            open_cdr::<String>(
                &sample("billd", &emob_events::cdr::ISSUED),
                "sample-1",
                CSMSD
            )
            .is_err()
        );
        assert!(
            open_cdr::<String>(
                &sample("csmsd", &emob_events::invoice::ISSUED),
                "sample-1",
                CSMSD
            )
            .is_err()
        );
    }

    /// SR-115: two deployments never share a source.
    // 045-classified-events-erasure/SR-115
    #[test]
    fn sr_115_source_names_the_deployment() {
        let other = Emitter::new(
            &Deployment::new("https://other.example", "swm").unwrap(),
            "csmsd",
        );
        assert_ne!(emitter("csmsd").source(), other.source());
        assert_eq!(emitter("csmsd").source(), CSMSD);
    }
}
