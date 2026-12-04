//! What a daemon counts, in `OpenMetrics` text at `/metrics` on its operations listener.
//!
//! Every label value comes from a closed set: the daemon's name, the HTTP method,
//! the **route template** a request matched (`unmatched` for none, never the raw
//! path) and the status class. A path can carry a card UID, a receipt token or a
//! contract id; a template cannot. No label ever names a person, a card, a
//! contract or a site (OPS-1, SR-130).

use std::sync::LazyLock;
use std::time::Duration;

use prometheus_client::encoding::EncodeLabelSet;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::metrics::histogram::{Histogram, exponential_buckets};
use prometheus_client::registry::Registry;

/// The label set of an HTTP request.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct Request {
    /// The daemon that answered.
    pub daemon: &'static str,
    /// `GET`, `POST`, … or `other`.
    pub method: &'static str,
    /// The matched route template, or `unmatched`.
    pub route: String,
    /// `1xx` … `5xx`.
    pub status: &'static str,
}

/// The label set of a per-daemon metric.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct Daemon {
    /// The daemon.
    pub daemon: &'static str,
}

struct Metrics {
    registry: Registry,
    requests: Family<Request, Counter>,
    durations: Family<Request, Histogram>,
    appends: Family<Daemon, Histogram>,
    owed: Family<Daemon, Gauge>,
}

fn latency() -> Histogram {
    Histogram::new(exponential_buckets(0.001, 2.5, 12))
}

static METRICS: LazyLock<Metrics> = LazyLock::new(|| {
    let mut registry = Registry::with_prefix("emob");
    let requests = Family::<Request, Counter>::default();
    let durations =
        Family::<Request, Histogram>::new_with_constructor(latency as fn() -> Histogram);
    let appends = Family::<Daemon, Histogram>::new_with_constructor(latency as fn() -> Histogram);
    let owed = Family::<Daemon, Gauge>::default();
    registry.register(
        "http_server_requests",
        "HTTP requests answered",
        requests.clone(),
    );
    registry.register(
        "http_server_request_duration_seconds",
        "Time to answer an HTTP request",
        durations.clone(),
    );
    registry.register(
        "journal_append_duration_seconds",
        "Time to make one journal record durable",
        appends.clone(),
    );
    registry.register(
        "outbox_owed",
        "Deliveries owed and not yet settled",
        owed.clone(),
    );
    Metrics {
        registry,
        requests,
        durations,
        appends,
        owed,
    }
});

fn with<T>(f: impl FnOnce(&Metrics) -> T) -> T {
    f(&METRICS)
}

const METHODS: [&str; 7] = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];

/// Count one answered request.
pub fn request(
    daemon: &'static str,
    method: &str,
    route: Option<&str>,
    status: u16,
    took: Duration,
) {
    let labels = Request {
        daemon,
        method: METHODS
            .into_iter()
            .find(|m| *m == method)
            .unwrap_or("other"),
        route: route.unwrap_or("unmatched").to_owned(),
        status: match status {
            100..=199 => "1xx",
            200..=299 => "2xx",
            300..=399 => "3xx",
            400..=499 => "4xx",
            _ => "5xx",
        },
    };
    with(|m| {
        m.requests.get_or_create(&labels).inc();
        m.durations
            .get_or_create(&labels)
            .observe(took.as_secs_f64());
    });
}

/// Record one journal append.
pub fn appended(daemon: &'static str, took: Duration) {
    with(|m| {
        m.appends
            .get_or_create(&Daemon { daemon })
            .observe(took.as_secs_f64());
    });
}

/// Set how many deliveries a daemon owes.
pub fn owed(daemon: &'static str, count: usize) {
    with(|m| {
        m.owed
            .get_or_create(&Daemon { daemon })
            .set(i64::try_from(count).unwrap_or(i64::MAX));
    });
}

/// The registry as `OpenMetrics` text.
#[must_use]
pub fn render() -> String {
    let mut text = String::new();
    with(|m| prometheus_client::encoding::text::encode(&mut text, &m.registry))
        .unwrap_or_else(|_| unreachable!("writing to a String does not fail"));
    text
}

/// The media type `/metrics` answers with.
pub const CONTENT_TYPE: &str = "application/openmetrics-text; version=1.0.0; charset=utf-8";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_raw_path_never_becomes_a_label() {
        request("test", "GET", None, 404, Duration::from_millis(3));
        request(
            "test",
            "BREW",
            Some("/v1/test/{id}"),
            200,
            Duration::from_millis(3),
        );
        let text = render();
        assert!(text.contains("emob_http_server_requests_total{daemon=\"test\",method=\"GET\",route=\"unmatched\",status=\"4xx\"} 1"), "{text}");
        assert!(
            text.contains("method=\"other\",route=\"/v1/test/{id}\""),
            "{text}"
        );
        assert!(
            text.contains("emob_http_server_request_duration_seconds_bucket"),
            "{text}"
        );
    }
}
