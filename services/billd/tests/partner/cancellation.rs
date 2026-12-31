//! An issued partner invoice is cancelled and issued again, by a person, after
//! a preview; an agent prepares; the account system collects both.
use super::a_month_reaches_the_account_system::{resend, until};
use super::account_system::Konto;
use super::{
    ESTATE, KONTO_TOKEN, NOWHERE, Scratch, dual, env, finance, journalled, reader, run_estate,
    second_finance_writer, session, signed_delivery, writer,
};
use axum::http::StatusCode;
use emob_cdr::{Cdr, CdrBuilder, EvidenceRef};
use emob_core::Direction;
use emob_service::estate::Env;
use emob_service::idp::{agent_bearer, agent_signs};
use serde_json::{Value, json};
use std::sync::Arc;
use time::macros::{date, datetime};

const PARTNER: &str = "DE*MSP";
/// In June, so that the calendar closes nothing while a test delivers.
const JUNE: time::OffsetDateTime = datetime!(2026-06-20 08:00 UTC);

/// emob's own agent, with the manifest it ships with.
const AGENT: &str = "invoice_correction";

/// The example estate with that agent alone and the account system at `konto`.
fn estate(konto: &str) -> billd::daemon::Estate {
    let mut estate: billd::daemon::Estate = emob_service::estate::from_str(&ESTATE).unwrap();
    estate.services.retry_secs = 1;
    estate.account_system.as_mut().unwrap().url = konto.to_owned();
    estate.agents.retain(|agent| agent.name == AGENT);
    estate
}

fn record(n: i64, id: &str, to: &str, corrects: Option<&str>) -> Cdr {
    let operator: emob_core::PartyId = "DE*ABC".parse().unwrap();
    let (s, e) = session(n, &format!("partner-{n}"), "150.0", to);
    let tariff = crate::tariff("0.49");
    let mut builder = CdrBuilder::from_session(&s, Direction::Import)
        .unwrap()
        .key(operator.clone(), id.parse().unwrap())
        .evidence(EvidenceRef::from_evidence(&e, "OCMF"))
        .rated_with(&tariff);
    if let Some(corrects) = corrects {
        builder = builder.supersedes(emob_cdr::CdrKey {
            party: operator,
            id: corrects.parse().unwrap(),
        });
    }
    builder.build().unwrap()
}

/// What `csmsd` answers when it is asked for an agent's standing: a status, and
/// the body. None: not within the time it is given.
type Standing = Arc<std::sync::Mutex<Option<(u16, Value)>>>;

/// The one route of `csmsd` that `billd` asks.
async fn standing() -> (String, Standing) {
    let says: Standing = Arc::new(std::sync::Mutex::new(Some((
        200,
        json!({ "agent": AGENT, "paused": false }),
    ))));
    let answer = Arc::clone(&says);
    let route = axum::routing::get(move |headers: axum::http::HeaderMap| {
        let said = answer.lock().unwrap().clone();
        async move {
            assert_eq!(headers["authorization"], "Bearer service-token");
            let Some((status, body)) = said else {
                return std::future::pending().await;
            };
            (StatusCode::from_u16(status).unwrap(), axum::Json(body))
        }
    });
    let routes = axum::Router::new().route("/v1/csmsd/agents/{agent}/standing", route);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    (url, says)
}

struct Case {
    /// What `csmsd` says about the agent.
    says: Standing,
    dir: Scratch,
    env: Env,
    estate: billd::daemon::Estate,
    now: time::OffsetDateTime,
    running: billd::daemon::Running,
}

impl Case {
    async fn start(
        name: &str,
        mut estate: billd::daemon::Estate,
        now: time::OffsetDateTime,
    ) -> Self {
        let dir = Scratch::new(name);
        let (csmsd, says) = standing().await;
        estate.services.csmsd = csmsd;
        let env = env();
        let running = run_estate(&dir, estate.clone(), Arc::clone(&env), now).await;
        Self {
            says,
            dir,
            env,
            estate,
            now,
            running,
        }
    }

    /// Two sessions of June, delivered and invoiced on 1 July.
    async fn invoiced(name: &str, konto: &str) -> Self {
        Self::invoiced_in(name, estate(konto)).await
    }

    async fn invoiced_in(name: &str, estate: billd::daemon::Estate) -> Self {
        let case = Self::start(name, estate, JUNE).await;
        case.takes(&record(1, "s-1", "160.0", None)).await;
        case.takes(&record(2, "s-2", "170.0", None)).await;
        case.closes(date!(2026 - 07 - 01));
        case
    }

    async fn takes(&self, record: &Cdr) {
        let data = json!({"cdr": record, "token": {"issuer": PARTNER, "contract_id": "x"}});
        let status = signed_delivery(&self.running, &record.key.to_string(), data).await;
        assert!(status.is_success(), "{status}");
    }

    fn closes(&self, today: time::Date) {
        billd::daemon::close_what_is_due(&self.running.books, &self.running.estate, today);
    }

    async fn restarted(self) -> Self {
        self.running.kill().await;
        let running = run_estate(
            &self.dir,
            self.estate.clone(),
            Arc::clone(&self.env),
            self.now,
        )
        .await;
        Self { running, ..self }
    }

    async fn asks(&self, token: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let url = format!("http://{}/v1/billd/{path}", self.running.http);
        let client = reqwest::Client::new();
        let request = match body {
            Some(body) => {
                // Only the agent's own route reads the signature.
                let (path, body) = (format!("/v1/billd/{path}"), body.to_string());
                let signed = agent_signs(AGENT, &path, "run/1", body.as_bytes());
                let json = (axum::http::header::CONTENT_TYPE, "application/json");
                client
                    .post(url)
                    .headers(signed)
                    .header(json.0, json.1)
                    .body(body)
            }
            None => client.get(url),
        };
        let response = request.bearer_auth(token).send().await.unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        (
            status,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }

    /// The preview, and the body that confirms it.
    async fn preview(&self, number: &str, reissue: bool) -> (Value, Value) {
        let mut body = json!({"reason": "falscher Zählerstand", "reissue": reissue});
        let path = format!("invoices/{number}/cancellation/preview");
        let (status, preview) = self.asks(dual(), &path, Some(body.clone())).await;
        assert_eq!(status, 200, "{preview}");
        body["review"] = preview["review"].clone();
        (preview, body)
    }

    async fn confirm(&self, number: &str, body: &Value) -> (StatusCode, Value) {
        let path = format!("invoices/{number}/cancellation/confirm");
        self.asks(dual(), &path, Some(body.clone())).await
    }

    async fn invoice(&self, number: &str) -> Value {
        let (status, body) = self
            .asks(finance(), &format!("invoices/{number}"), None)
            .await;
        assert_eq!(status, 200, "{body}");
        body
    }

    fn numbers(&self) -> Vec<String> {
        self.running
            .books
            .lock()
            .unwrap()
            .state()
            .documents()
            .map(|d| d.invoice.number.clone())
            .collect()
    }
}

#[tokio::test]
async fn sr_483_the_month_and_the_year_are_cut_in_the_billing_zone() {
    // 23:30 UTC on the last day of a month is the next month in Berlin, and
    // the last hour of March is still March after the clocks changed.
    let zone = emob_core::TimeZone::new("Europe/Berlin").unwrap();
    for (at, day) in [
        (datetime!(2026-06-30 21:59:59 UTC), date!(2026 - 06 - 30)),
        (datetime!(2026-06-30 22:00 UTC), date!(2026 - 07 - 01)),
        (datetime!(2026-06-30 23:30 UTC), date!(2026 - 07 - 01)),
        (datetime!(2026-12-31 22:59:59 UTC), date!(2026 - 12 - 31)),
        (datetime!(2026-12-31 23:30 UTC), date!(2027 - 01 - 01)),
        (datetime!(2026-03-31 21:59:59 UTC), date!(2026 - 03 - 31)),
        (datetime!(2026-03-31 22:30 UTC), date!(2026 - 04 - 01)),
        (datetime!(2026-10-31 22:59:59 UTC), date!(2026 - 10 - 31)),
        (datetime!(2026-10-31 23:30 UTC), date!(2026 - 11 - 01)),
    ] {
        assert_eq!(zone.local(at).date, day, "{at}");
    }

    // The daemon's own calendar: at 23:30 UTC on 30 June it is July there, so
    // June closes, dated 1 July.
    let case = Case::start(
        "zone-calendar",
        estate(NOWHERE),
        datetime!(2026-06-30 21:30 UTC),
    )
    .await;
    case.takes(&record(1, "s-1", "160.0", None)).await;
    let mut case = case.restarted().await;
    assert!(case.numbers().is_empty(), "23:30 in Berlin is still June");
    case.now = datetime!(2026-06-30 23:30 UTC);
    let case = case.restarted().await;
    for _ in 0..200 {
        if !case.numbers().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let invoice = case.invoice("R-2026-0001").await;
    assert_eq!(invoice["issued_on"], "2026-07-01");
    assert_eq!(invoice["period"], "2026-06");
}

#[test]
fn sr_484_a_billing_zone_nobody_knows_refuses_the_estate() {
    let text = ESTATE.replace(
        "\ntime_zone = \"Europe/Berlin\"",
        "\ntime_zone = \"Europe/Bärlin\"",
    );
    assert_ne!(text, *ESTATE);
    let refused = emob_service::estate::from_str::<billd::daemon::Estate>(&text).unwrap_err();
    assert!(refused.to_string().contains("Bärlin"), "{refused}");

    let text = ESTATE.replace("\ntime_zone = \"Europe/Berlin\"", "");
    let estate: billd::daemon::Estate = emob_service::estate::from_str(&text).unwrap();
    assert_eq!(estate.billing.time_zone.name(), "Europe/Berlin");
}

#[tokio::test]
async fn sr_485_a_confirmation_holds_only_for_the_preview_it_was_given_for() {
    let case = Case::invoiced("cancel-review", NOWHERE).await;
    let (_, body) = case.preview("R-2026-0001", true).await;

    // Another reason, another choice, another person, no preview.
    let mut other = body.clone();
    other["reason"] = json!("ein anderer Grund");
    let mut without = body.clone();
    without["reissue"] = json!(false);
    let mut made_up = body.clone();
    made_up["review"] = json!("0".repeat(64));
    for wrong in [&other, &without, &made_up] {
        let (status, refused) = case.confirm("R-2026-0001", wrong).await;
        assert_eq!(
            (status, &refused["code"]),
            (StatusCode::CONFLICT, &json!("changed"))
        );
    }
    let path = "invoices/R-2026-0001/cancellation/confirm";
    let (status, _) = case
        .asks(second_finance_writer(), path, Some(body.clone()))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // A correction that arrives in between.
    case.takes(&record(1, "s-1-k1", "158.0", Some("s-1"))).await;
    let (status, refused) = case.confirm("R-2026-0001", &body).await;
    assert_eq!(
        (status, &refused["code"]),
        (StatusCode::CONFLICT, &json!("changed"))
    );
    assert_eq!(case.numbers(), ["R-2026-0001"], "nothing was issued");

    let (_, body) = case.preview("R-2026-0001", true).await;
    let (status, done) = case.confirm("R-2026-0001", &body).await;
    assert_eq!(status, 200, "{done}");
    // Pressed twice, or the answer was lost: what it issued, once.
    let (status, again) = case.confirm("R-2026-0001", &body).await;
    assert_eq!((status, again), (StatusCode::OK, done));
    assert_eq!(case.numbers().len(), 3);
}

#[tokio::test]
async fn sr_486_an_invoice_is_cancelled_in_full_and_issued_again_as_one_fact() {
    let case = Case::invoiced("cancel-reissue", NOWHERE).await;
    let before = case.invoice("R-2026-0001").await;
    case.takes(&record(1, "s-1-k1", "158.0", Some("s-1"))).await;

    let (preview, body) = case.preview("R-2026-0001", true).await;
    // 10 kWh became 8 at 0.49 with 19 % in it.
    assert_eq!(preview["original"]["net"], "12.35");
    assert_eq!(preview["cancellation"]["total"], "-14.70");
    assert_eq!(preview["invoice"]["net"], "11.53");
    assert_eq!(preview["difference"]["net"], "-0.82");
    assert_eq!(
        preview["changes"],
        json!([{"record": "DE*ABC/s-1", "by": "DE*ABC/s-1-k1", "before": "4.12", "after": "3.29"}])
    );
    let (_, done) = case.confirm("R-2026-0001", &body).await;
    assert_eq!(
        done,
        json!({"number": "R-2026-0001", "cancellation": "R-2026-0002", "invoice": "R-2026-0003"})
    );

    let check = |original: Value, cancellation: Value, new: Value| {
        assert_eq!(original["total"], before["total"], "it is not changed");
        assert_eq!(original["cancelled_by"], "R-2026-0002");
        assert_eq!(original["replaced_by"], "R-2026-0003");
        assert_eq!(cancellation["kind"], "cancellation");
        assert_eq!(cancellation["cancels"], "R-2026-0001");
        assert_eq!(cancellation["total"], "-14.70");
        assert_eq!(new["replaces"], "R-2026-0001");
        assert_eq!(new["net"], "11.53");
        assert_eq!(new["sessions"], 2);
    };
    check(
        case.invoice("R-2026-0001").await,
        case.invoice("R-2026-0002").await,
        case.invoice("R-2026-0003").await,
    );
    let facts = journalled(&case.running);
    assert_eq!(
        facts.matches("R-2026-0002").count() > 0,
        facts.contains("R-2026-0003")
    );
    assert_eq!(
        facts
            .lines()
            .filter(|fact| fact.contains("\"number\":\"R-2026-0002\"")
                && fact.contains("\"number\":\"R-2026-0003\""))
            .count(),
        1,
        "both documents are one record"
    );

    // Both, and only once, after a restart; the next close bills nothing again.
    let case = case.restarted().await;
    check(
        case.invoice("R-2026-0001").await,
        case.invoice("R-2026-0002").await,
        case.invoice("R-2026-0003").await,
    );
    case.closes(date!(2026 - 08 - 01));
    assert_eq!(case.numbers().len(), 3);
}

#[tokio::test]
async fn sr_487_an_invoice_is_cancelled_at_most_once_and_a_cancellation_never() {
    let case = Case::invoiced("cancel-once", NOWHERE).await;
    let (_, body) = case.preview("R-2026-0001", true).await;
    case.confirm("R-2026-0001", &body).await;

    let ask = json!({"reason": "noch einmal", "reissue": false});
    for (number, code) in [
        ("R-2026-0001", "already_cancelled"),
        ("R-2026-0002", "is_a_cancellation"),
        ("R-2026-0099", "not_found"),
    ] {
        let path = format!("invoices/{number}/cancellation/preview");
        let (_, refused) = case.asks(dual(), &path, Some(ask.clone())).await;
        assert_eq!(refused["code"], code, "{number}");
        let mut confirm = ask.clone();
        confirm["review"] = body["review"].clone();
        if number != "R-2026-0001" {
            let (_, refused) = case.confirm(number, &confirm).await;
            assert_eq!(refused["code"], code, "{number}");
        }
    }
    // The new one can be, and its sessions are then billed no more.
    let (_, body) = case.preview("R-2026-0003", false).await;
    let (status, done) = case.confirm("R-2026-0003", &body).await;
    assert_eq!(status, 200, "{done}");
    assert_eq!(done["cancellation"], "R-2026-0004");
    assert_eq!(done["invoice"], Value::Null);
    case.closes(date!(2026 - 08 - 01));
    assert_eq!(
        case.numbers(),
        ["R-2026-0001", "R-2026-0002", "R-2026-0003", "R-2026-0004"],
        "a withdrawn session is not billed again"
    );
}

#[tokio::test]
async fn sr_488_only_a_finance_writer_confirms_or_dismisses() {
    let case = Case::invoiced("cancel-roles", NOWHERE).await;
    let (_, body) = case.preview("R-2026-0001", true).await;
    let confirm = "invoices/R-2026-0001/cancellation/confirm";
    let dismiss = "invoices/R-2026-0001/cancellation/dismiss";
    for token in [finance(), writer(), reader()] {
        for (path, sent) in [
            (confirm, body.clone()),
            (dismiss, json!({"proposal": "0".repeat(64)})),
        ] {
            let (status, _) = case.asks(token, path, Some(sent)).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
        }
    }
    for token in [writer(), reader()] {
        for path in ["invoices", "invoices/R-2026-0001"] {
            let (status, _) = case.asks(token, path, None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
        }
    }
    assert_eq!(case.numbers(), ["R-2026-0001"]);
    // What a person writes is bounded and is one line of text.
    for reason in ["", "  ", "a\nb", &"ä".repeat(501)] {
        let (status, refused) = case
            .asks(
                dual(),
                "invoices/R-2026-0001/cancellation/preview",
                Some(json!({"reason": reason, "reissue": false})),
            )
            .await;
        assert_eq!(
            (status, &refused["code"]),
            (StatusCode::BAD_REQUEST, &json!("invalid"))
        );
    }
}

#[tokio::test]
async fn sr_489_an_agent_prepares_a_cancellation_and_never_issues_one() {
    let case = Case::invoiced("cancel-agent", NOWHERE).await;
    let agent = agent_bearer(AGENT);
    let path = "invoices/R-2026-0001/cancellation/proposals";
    let ask = json!({"case": "case-7", "reason": "Zählerwert berichtigt", "reissue": true});

    let (status, proposed) = case.asks(agent, path, Some(ask.clone())).await;
    assert_eq!(status, StatusCode::CREATED, "{proposed}");
    assert_eq!(proposed["prepared"]["by"], "agent:invoice_correction");
    assert_eq!(proposed["state"], "open");
    assert!(proposed.get("review").is_none());
    let (status, same) = case.asks(agent, path, Some(ask.clone())).await;
    assert_eq!(
        (status, &same["proposal"]),
        (StatusCode::OK, &proposed["proposal"])
    );
    let mut other = ask.clone();
    other["case"] = json!("case-8");
    let (_, refused) = case.asks(agent, path, Some(other)).await;
    assert_eq!(refused["code"], "already_proposed");
    let (_, listed) = case.asks(agent, "cancellations", None).await;
    assert_eq!(listed["items"][0]["number"], "R-2026-0001");
    assert_eq!(case.numbers(), ["R-2026-0001"], "it issued nothing");

    // Not at a person's routes, and a person and a stranger not at its own.
    let (_, body) = case.preview("R-2026-0001", true).await;
    for (step, sent) in [
        ("confirm", body.clone()),
        ("preview", json!({"reason": "x", "reissue": true})),
        ("dismiss", json!({"proposal": proposed["proposal"]})),
    ] {
        let path = format!("invoices/R-2026-0001/cancellation/{step}");
        let (status, _) = case.asks(agent, &path, Some(sent)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{step}");
    }
    let (status, _) = case.asks(dual(), path, Some(ask.clone())).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = case
        .asks(agent_bearer("stranger"), path, Some(ask.clone()))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // It stands after a restart; a person dismisses it, and it stays away.
    let case = case.restarted().await;
    let view = case.invoice("R-2026-0001").await;
    assert_eq!(view["proposal"]["prepared"]["case"], "case-7");
    let (status, _) = case
        .asks(
            dual(),
            "invoices/R-2026-0001/cancellation/dismiss",
            Some(json!({"proposal": view["proposal"]["proposal"]})),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, refused) = case.asks(agent, path, Some(ask)).await;
    assert_eq!(refused["code"], "dismissed");
}

#[tokio::test]
async fn sr_490_a_corrected_record_opens_a_proposal_and_is_never_billed_beside_it() {
    let case = Case::invoiced("cancel-proposal", NOWHERE).await;
    // One corrects a billed session, one is only late.
    case.takes(&record(1, "s-1-k1", "158.0", Some("s-1"))).await;
    case.takes(&record(3, "s-3", "155.0", None)).await;

    let today = "today";
    let (_, seen) = case.asks(finance(), today, None).await;
    let item = &seen["cancellations"]["items"][0];
    assert_eq!(item["number"], "R-2026-0001", "{seen}");
    assert_eq!(item["corrections"], 1);

    case.closes(date!(2026 - 08 - 01));
    let supplement = case.invoice("R-2026-0002").await;
    assert_eq!(supplement["sessions"], 1, "only the late one");
    assert_eq!(supplement["net"], "2.06");

    // Dismissed, it returns when the next correction comes.
    let first = case.invoice("R-2026-0001").await["proposal"].clone();
    let dismiss = "invoices/R-2026-0001/cancellation/dismiss";
    let sent = json!({"proposal": first["proposal"]});
    case.asks(dual(), dismiss, Some(sent.clone())).await;
    assert_eq!(case.invoice("R-2026-0001").await["proposal"], Value::Null);
    case.takes(&record(1, "s-1-k2", "156.0", Some("s-1-k1")))
        .await;
    let next = case.invoice("R-2026-0001").await["proposal"].clone();
    assert_eq!(
        next["corrections"],
        json!([{"record": "DE*ABC/s-1", "by": "DE*ABC/s-1-k2"}])
    );
    let (status, refused) = case.asks(dual(), dismiss, Some(sent)).await;
    assert_eq!(
        (status, &refused["code"]),
        (StatusCode::CONFLICT, &json!("changed"))
    );

    // The new invoice bills the last correction and not the late session.
    let (preview, body) = case.preview("R-2026-0001", true).await;
    assert_eq!(preview["invoice"]["net"], "10.71");
    case.confirm("R-2026-0001", &body).await;
    let (_, seen) = case.asks(finance(), today, None).await;
    assert_eq!(seen["cancellations"]["items"], json!([]));
}

#[tokio::test]
async fn sr_491_the_account_system_collects_the_invoice_and_takes_its_cancellation() {
    let konto = Konto::start().await;
    // The answer to the first is lost: the same content again is no second booking.
    konto.answer(503, &[], "");
    let mut estate = estate(&konto.url);
    estate.billing.creditor_id = Some("DE98ZZZ09999999999".to_owned());
    estate.partners[0].mandate = Some(emob_service::estate::MandateSeed {
        reference: "MSP-2026-01".to_owned(),
        iban: "DE02120300000000202051".to_owned(),
    });
    let case = Case::invoiced_in("receivable", estate).await;
    until(&case.running, "invoice/R-2026-0001", "accepted").await;
    let seen = konto.seen();
    assert_eq!(seen[0].path, "receivables");
    assert_eq!(seen[0].body, seen[1].body, "a retry says the same");
    let sent = seen[0].json();
    assert_eq!(sent["account"], "PARTNER-DE-MSP");
    assert_eq!(sent["mandate"], "MSP-2026-01");
    assert_eq!(sent["gross"], "14.70");
    assert_eq!(sent["issue_date"], "2026-07-01");
    assert_eq!(sent["due_date"], "2026-07-15");
    assert_eq!(sent["items"][0]["contract"], "emob:partner/DE-MSP");
    assert!(!seen[0].body.contains(KONTO_TOKEN));
    assert!(!seen[0].body.contains("DE0212030000"), "no IBAN");

    case.takes(&record(1, "s-1-k1", "158.0", Some("s-1"))).await;
    let (_, body) = case.preview("R-2026-0001", true).await;
    case.confirm("R-2026-0001", &body).await;
    until(&case.running, "invoice/R-2026-0002", "accepted").await;
    until(&case.running, "invoice/R-2026-0003", "accepted").await;
    let cancellation = konto
        .seen()
        .into_iter()
        .find(|s| s.id == "R-2026-0002")
        .unwrap()
        .json();
    assert_eq!(cancellation["cancels"], "R-2026-0001");
    assert_eq!(cancellation["gross"], "-14.70");
    assert!(cancellation.get("mandate").is_none());
    // Only the new invoice is owed.
    assert_eq!(konto.owed(), crate::dec("13.72"));
    let view = case.invoice("R-2026-0003").await;
    assert_eq!(view["collection"]["state"], "accepted");
}

#[tokio::test]
async fn sr_491_a_refused_invoice_is_shown_and_its_cancellation_stays_here() {
    let konto = Konto::start().await;
    let mut estate = estate(&konto.url);
    // The contract of another engine: konto's 403 is about this invoice.
    estate.partners[0].account_system = Some(emob_service::estate::PartnerAccount {
        account: "PARTNER-DE-MSP".to_owned(),
        contract: "emob:partner/DE-MSP".to_owned(),
    });
    konto.answer(
        403,
        &[],
        r#"{"type":"urn:konto:refusal:foreign_contract","title":"Fremder Vertrag","status":403}"#,
    );
    let case = Case::invoiced_in("receivable-refused", estate).await;
    until(&case.running, "invoice/R-2026-0001", "refused").await;
    let view = case.invoice("R-2026-0001").await;
    assert_eq!(view["collection"]["state"], "refused");

    let (_, body) = case.preview("R-2026-0001", true).await;
    case.confirm("R-2026-0001", &body).await;
    until(&case.running, "invoice/R-2026-0003", "accepted").await;
    let sent: Vec<_> = konto.seen().into_iter().map(|s| s.id).collect();
    assert_eq!(sent, ["R-2026-0001", "R-2026-0003"], "nothing to take back");
    assert_eq!(
        case.invoice("R-2026-0001").await["collection"]["state"],
        "superseded"
    );
    let status = resend(&case.running, "invoice/R-2026-0001", dual()).await;
    assert!(
        !status.is_success(),
        "a cancelled invoice is not sent again"
    );
}

#[tokio::test]
async fn sr_491_a_partner_without_an_account_is_not_handed_over() {
    let konto = Konto::start().await;
    let mut estate = estate(&konto.url);
    estate.partners[0].account_system = None;
    let case = Case::invoiced_in("receivable-none", estate).await;
    let view = case.invoice("R-2026-0001").await;
    assert_eq!(view["collection"]["state"], "no_account");
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(konto.seen().is_empty());
}

#[tokio::test]
async fn sr_492_a_cancellation_reverses_the_postings_of_its_invoice() {
    let case = Case::invoiced("cancel-books", NOWHERE).await;
    let ops = emob_service::Actor::operator("ops").unwrap();
    let day = date!(2026 - 07 - 02);
    let (_, body) = case.preview("R-2026-0001", false).await;
    case.confirm("R-2026-0001", &body).await;
    let mut books = case.running.books.lock().unwrap();
    // Taken before its original: nothing is reversed that was never posted.
    books.accepted(&ops, "R-2026-0002", day, None).unwrap();
    assert_eq!(books.book_accepted(&ops).unwrap(), 0);
    books.accepted(&ops, "R-2026-0001", day, None).unwrap();
    while books.book_accepted(&ops).unwrap() > 0 {}
    for number in ["R-2026-0001", "R-2026-0002"] {
        assert!(books.state().issued(number).unwrap().booked, "{number}");
    }
    assert_eq!(crate::receivable(books.state()), 0);
    assert!(crate::trial_balance(books.state()).is_balanced());
}

// emob's own agent at the same route.
#[path = "an_agent_prepares.rs"]
mod an_agent_prepares;
