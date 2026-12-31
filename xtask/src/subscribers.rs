//! `cargo xtask subscribers test <name>`: send a test webhook.
//!
//! One signed sample of every type the subscriber takes, sent the way a daemon sends the
//! real one: a structured-mode `CloudEvent` with a Standard Webhooks signature under the
//! subscriber's own secret. A sample is marked `emobtest = true` and its id starts
//! `test-`; a receiver must not book it, and nothing is journalled. The URL is checked by
//! the estate's own rules first, and the secret is never printed.
//!
//! Exit status: `0` every sample answered `2xx` · `1` one did not · `2` usage or an
//! estate that names no such subscriber.

use std::io::Write;
use std::time::{Duration, Instant};

use emob_events as events;
use emob_service::cloudevent::Emitter;
use emob_service::estate::{self, Estate};
use emob_service::webhook::transport;
use empd::roles;

/// How far the receiver's own answer is indented under its line.
const INDENT: &str = "    ";

const USAGE: &str = "usage: cargo xtask subscribers test <name> [--estate PATH]";

/// `cargo xtask subscribers test <name> [--estate PATH]`.
pub fn main(args: &[String], out: &mut impl Write, err: &mut impl Write) -> u8 {
    let (name, path) = match args {
        [verb, name] if verb == "test" => (name.clone(), estate::path()),
        [verb, name, flag, path] if verb == "test" && flag == "--estate" => {
            (name.clone(), std::path::PathBuf::from(path))
        }
        _ => {
            let _ = writeln!(err, "{USAGE}");
            return 2;
        }
    };
    let whole: Estate = match estate::load(&path) {
        Ok(whole) => whole,
        Err(error) => {
            let _ = writeln!(err, "{error}");
            return 2;
        }
    };
    let Some(subscriber) = whole.subscribers.iter().find(|s| s.name == name).cloned() else {
        let names: Vec<&str> = whole.subscribers.iter().map(|s| s.name.as_str()).collect();
        let _ = writeln!(
            err,
            "error: the estate names no subscriber `{name}`\n  = help: its [[subscribers]] are: {}",
            if names.is_empty() {
                "none".to_owned()
            } else {
                names.join(", ")
            }
        );
        return 2;
    };
    let checked = estate::subscriptions(&[subscriber], &estate::process_env())
        .and_then(|list| estate::check_types(&list, &roles::every()).map(|()| list));
    let subscription = match checked {
        Ok(mut list) => list.remove(0),
        Err(error) => {
            let _ = writeln!(err, "error: {error}");
            return 2;
        }
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            let _ = writeln!(err, "error: {error}");
            return 2;
        }
    };
    let mut failed = false;
    for entry in roles::every()
        .into_iter()
        .filter(|entry| subscription.takes(entry.kind))
    {
        let kind = entry.kind;
        let mut nonce = [0_u8; 16];
        if let Err(error) = getrandom::fill(&mut nonce) {
            let _ = writeln!(err, "could not generate a test event id: {error}");
            return 2;
        }
        let id = format!("test-{}", hex::encode(nonce));
        let body = sample(&Emitter::new(&whole.deployment, entry.emitter), entry, &id);
        let at = time::OffsetDateTime::now_utc();
        let started = Instant::now();
        let answer = runtime.block_on(async {
            let client = transport::Client::new(Duration::from_secs(10))?;
            client
                .post(&subscription.url, &subscription.secret, &id, body, at)
                .await
        });
        let took = started.elapsed().as_millis();
        match answer {
            Ok(transport::Reply { status, text }) => {
                let ok = status.is_success();
                failed |= !ok;
                let said: String = text.chars().take(200).collect();
                let _ = writeln!(
                    out,
                    "{mark} → {url} {kind} … {status} ({took} ms){said}",
                    mark = if ok { "✓" } else { "✗" },
                    url = subscription.url,
                    said = if said.is_empty() {
                        String::new()
                    } else {
                        format!("\n{INDENT}{said}")
                    },
                );
            }
            Err(error) => {
                failed = true;
                let _ = writeln!(out, "✗ → {} {kind} … no answer ({error})", subscription.url);
            }
        }
    }
    u8::from(failed)
}

/// A sample of `entry`, as its daemon would send it, marked as a test. Its
/// `data` is valid against the type's published schema and names nobody.
fn sample(emitter: &Emitter, entry: &'static events::EventType, id: &str) -> String {
    let now = time::OffsetDateTime::now_utc();
    let stamp = now
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default();
    let reference = serde_json::json!({"kind": "account", "id": id, "scheme": "emob"});
    let (subject, data, xml) = if entry == &events::invoice::ISSUED {
        (
            format!("invoice/{id}"),
            serde_json::Value::String(
                "<?xml version=\"1.0\"?><Invoice><!-- cargo xtask subscribers test: not an invoice --></Invoice>"
                    .to_owned(),
            ),
            true,
        )
    } else if entry == &roles::customer::ERASED {
        (
            format!("account/{id}"),
            serde_json::json!({
                "profile": "erasure@1",
                "subject": reference,
                "basis": "request",
                "erased_at": stamp,
            }),
            false,
        )
    } else if entry == &roles::erasure::ANSWERED {
        (
            format!("account/{id}"),
            serde_json::json!({
                "profile": "erasure@1",
                "subject": reference,
                "erasure": id,
                "consumer": "emob",
                "done_at": stamp,
                "outcome": "none-held",
            }),
            false,
        )
    } else if entry == &roles::order::CHANGED {
        (
            id.to_owned(),
            serde_json::json!({
                "profile": "order@1",
                "client_reference": id,
                "order": {"id": id},
                "state": "completed",
                "items": [{"id": "1", "action": "add", "state": "completed",
                           "product": {"id": id}}],
                "at": stamp,
            }),
            false,
        )
    } else if entry == &roles::agreement::CHANGED {
        let today = now.date().to_string();
        (
            format!("agreement/{id}"),
            serde_json::json!({
                "profile": "product-lifecycle@1",
                "product": {"id": id, "account": id},
                "contract": format!("emob:agreement/{id}"),
                "state": "active",
                "effective": {"date": today, "zone": "Europe/Berlin"},
                "sector": "charging",
            }),
            false,
        )
    } else if entry == &events::card::CHANGED {
        (
            format!("agreement/{id}"),
            serde_json::json!({"card": "EM-000000000000", "agreement": id,
                               "state": "activated", "at": stamp}),
            false,
        )
    } else if entry == &events::cdr::RECEIVED {
        (
            format!("cdr/{id}"),
            serde_json::json!({
                "cdr": {"key": {"party": "DE*TST", "id": id}},
                "token": {"issuer": "DE*TST", "contract_id": "DE-TST-C00000000"},
                "partner": "DE*TST", "stated_net": "0", "currency": "EUR",
            }),
            false,
        )
    } else if entry == &events::session::CHANGED {
        (
            format!("session/{id}"),
            serde_json::json!({
                "session": "TEST", "station": "TEST", "location": "TEST", "evse": "DE*TST*E0000",
                "card": {"issuer": "DE*TST", "uid": "TEST", "token_type": "Other",
                         "contract_id": "DE-TST-C00000000"},
                "state": "active", "started_at": stamp, "kwh": "0", "currency": "EUR", "at": stamp,
            }),
            false,
        )
    } else if entry == &events::session::REFUSED {
        (
            "point/DE*TST*E0000".to_owned(),
            serde_json::json!({"station": "TEST", "evse": "DE*TST*E0000", "at": stamp}),
            false,
        )
    } else if entry == &events::point::CHANGED {
        (
            "point/DE*TST*E0000".to_owned(),
            serde_json::json!({"station": "TEST", "evse": "DE*TST*E0000",
                               "status": "unknown", "at": stamp}),
            false,
        )
    } else {
        (
            format!("cdr/{id}"),
            serde_json::json!({
                "cdr": {
                    "key": {"party": "DE*TST", "id": id},
                    "session_id": id,
                    "evse_id": "DE*TST*E0000",
                    "started_at": stamp,
                    "ended_at": stamp,
                    "periods": [],
                    "total_energy": "0",
                    "direction": "import",
                    "auth_path": "cargo xtask subscribers test: not a record"
                },
                "token": {"uid": "", "token_type": "Other", "contract_id": id, "issuer": "DE*TST"},
                "signed": [],
                "station": "TEST"
            }),
            false,
        )
    };
    let cause = emob_events::envelope::Cause::by(&emob_service::Actor::Timer);
    let Ok(event) = emitter.event(id, entry, subject.clone(), &cause, now, data) else {
        return String::new();
    };
    let mut event = event.about(subject);
    if xml {
        event = event.content_type("application/xml");
    }
    event
        .extensions
        .insert("emobtest".to_owned(), serde_json::Value::Bool(true));
    serde_json::to_string(&event).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SR-143, SR-108: every sample is marked, carries its classification and
    /// schema, and both its envelope and its data validate against what is
    /// published for it.
    #[test]
    fn sr_143_a_sample_is_marked_and_matches_its_published_schemas() {
        let emitter = |daemon| {
            Emitter::new(
                &estate::Deployment::new("https://emob.example", "swm").unwrap(),
                daemon,
            )
        };
        let envelope = emob_service::dataschema::validator(
            "https://hupe1980.github.io/emob/schemas/events/v1/envelope.json",
        );
        for entry in roles::every() {
            let body: serde_json::Value =
                serde_json::from_str(&sample(&emitter(entry.emitter), entry, "test-example"))
                    .unwrap();
            assert_eq!(body["emobtest"], true, "{}", entry.kind);
            assert_eq!(
                body["dataclassification"],
                entry.classification.level.as_str(),
                "{}",
                entry.kind
            );
            let errors: Vec<String> = envelope.iter_errors(&body).map(|e| e.to_string()).collect();
            assert!(errors.is_empty(), "{} envelope: {errors:?}", entry.kind);
            let errors = roles::errors(body["dataschema"].as_str().unwrap(), &body["data"]);
            assert!(errors.is_empty(), "{} data: {errors:?}", entry.kind);
        }
    }
}
