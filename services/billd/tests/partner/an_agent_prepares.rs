//! emob's own agent at the proposal route: `agentd` reads that a billed record
//! was corrected and prepares the case, and a person decides.
use super::*;
use agentd::worker::Rhythm;
use emob_service::agent::{Call, Proof};
use emob_service::idp::{agent_key, agent_seed};
use emob_service::{Identity, Shutdown};

const PATH: &str = "invoices/R-2026-0001/cancellation/proposals";

/// Post `body` to the agent's route with these headers.
async fn posts(case: &Case, headers: axum::http::HeaderMap, body: &str) -> (StatusCode, Value) {
    let answer = reqwest::Client::new()
        .post(format!("http://{}/v1/billd/{PATH}", case.running.http))
        .bearer_auth(agent_bearer(AGENT))
        .headers(headers)
        .body(body.to_owned())
        .send()
        .await
        .unwrap();
    (answer.status(), answer.json().await.unwrap())
}

/// The facts of one kind in billd's journal.
fn facts(case: &Case, kind: &str) -> Vec<Value> {
    use emob_service::journal::Journal as _;
    let books = case.running.books.lock().unwrap();
    let records = books.journal().records().unwrap();
    let of_kind = records.iter().filter(|record| record.kind == kind);
    of_kind
        .map(|record| serde_json::from_str(&record.body).unwrap())
        .collect()
}

// 071-agents-do-the-work/SR-500, SR-499
#[tokio::test]
async fn sr_500_billd_takes_a_proposal_only_from_the_agent_that_signed_it() {
    let case = Case::invoiced("cancel-signed", NOWHERE).await;
    let body = json!({"case": "c-1", "reason": "Zählerwert berichtigt", "reissue": true});
    let (path, body) = (format!("/v1/billd/{PATH}"), body.to_string());
    let own = agent_signs(AGENT, &path, "run/1", body.as_bytes());
    let mut missing = own.clone();
    missing.remove("signature");
    let call = Call {
        path: &path,
        once: "run/1",
        body: body.as_bytes(),
    };
    let old = time::OffsetDateTime::now_utc() - time::Duration::minutes(6);
    let expired = agent_key(AGENT).sign(AGENT, &call, old);
    let expired = expired
        .into_iter()
        .map(|(name, value)| (name.parse().unwrap(), value.parse().unwrap()));
    let refusals = [
        (missing, "signature_missing"),
        (
            agent_signs("station_recovery", &path, "run/1", body.as_bytes()),
            "signature_invalid",
        ),
        (
            agent_signs(AGENT, &path, "run/1", b"{}"),
            "signature_invalid",
        ),
        (expired.collect(), "signature_expired"),
    ];
    for (headers, reason) in &refusals {
        let (status, answer) = posts(&case, headers.clone(), &body).await;
        assert_eq!(
            (status, &answer["code"]),
            (StatusCode::FORBIDDEN, &json!(reason))
        );
    }
    let kept = facts(&case, "agent_refused");
    assert_eq!(kept.len(), refusals.len());
    for (fact, (_, reason)) in kept.iter().zip(&refusals) {
        assert_eq!(
            (&fact["reason"], &fact["sent"]),
            (&json!(reason), &json!(body))
        );
    }
    let mut keyless = own.clone();
    keyless.remove("idempotency-key");
    assert_eq!(
        posts(&case, keyless, &body).await.0,
        StatusCode::BAD_REQUEST
    );
    assert!(facts(&case, "cancellation_proposed").is_empty());

    assert_eq!(posts(&case, own, &body).await.0, StatusCode::CREATED);
    let kept = facts(&case, "cancellation_proposed");
    let proof: Proof = serde_json::from_value(kept[0]["signed"]["proof"].clone()).unwrap();
    assert!(proof.holds(kept[0]["signed"]["sent"].as_str().unwrap().as_bytes()));
    assert_eq!(proof.public_key, agent_key(AGENT).public());
}

// 071-agents-do-the-work/SR-500, SR-498
#[tokio::test]
async fn sr_500_billd_keeps_nothing_of_a_paused_agent_or_when_nobody_can_say() {
    let case = Case::invoiced("cancel-paused", NOWHERE).await;
    let ask = json!({"case": "c-1", "reason": "Zählerwert berichtigt", "reissue": true});
    let says = |answer| *case.says.lock().unwrap() = answer;
    says(Some((200, json!({ "agent": AGENT, "paused": true }))));
    let (status, refused) = case
        .asks(agent_bearer(AGENT), PATH, Some(ask.clone()))
        .await;
    assert_eq!(
        (status, &refused["code"]),
        (StatusCode::FORBIDDEN, &json!("paused"))
    );
    assert_eq!(facts(&case, "agent_refused")[0]["reason"], "paused");

    // Unknown there, broken, about another agent, not an answer, and silent.
    for unknown in [
        Some((404, Value::Null)),
        Some((500, Value::Null)),
        Some((200, json!({ "agent": "station_recovery", "paused": false }))),
        Some((200, json!({ "agent": AGENT }))),
        None,
    ] {
        says(unknown.clone());
        let (status, refused) = case
            .asks(agent_bearer(AGENT), PATH, Some(ask.clone()))
            .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{unknown:?}");
        assert_eq!(refused["code"], "unavailable");
    }
    assert!(facts(&case, "cancellation_proposed").is_empty());
    says(Some((200, json!({ "agent": AGENT, "paused": false }))));
    let (status, _) = case.asks(agent_bearer(AGENT), PATH, Some(ask)).await;
    assert_eq!(status, StatusCode::CREATED);
}

// 071-agents-do-the-work/SR-500, SR-499
#[tokio::test]
async fn sr_500_billd_holds_an_agent_to_the_manifest_it_started_with() {
    let shipped = include_str!("../../../agentd/agents/invoice_correction.yaml");
    let dir = Scratch::new("agent-manifest");
    let file = dir.0.join("agent.yaml");
    std::fs::create_dir_all(&dir.0).unwrap();
    let command = shipped.find("    - ref: \"tool://billd/propose").unwrap();
    std::fs::write(&file, &shipped[..command]).unwrap();
    let mut estate = estate(NOWHERE);
    estate.agents[0].manifest = Some(file.clone());
    let case = Case::invoiced_in("cancel-manifest", estate).await;
    let ask = json!({"case": "c-1", "reason": "Zählerwert berichtigt", "reissue": true});
    let agent = agent_bearer(AGENT);
    let (_, refused) = case.asks(agent, PATH, Some(ask.clone())).await;
    assert_eq!(refused["code"], "not_granted");
    assert_eq!(
        case.asks(agent, "cancellations", None).await.0,
        StatusCode::OK
    );

    std::fs::write(&file, shipped).unwrap();
    let case = case.restarted().await;
    std::fs::write(&file, shipped.replace("1.0.0", "1.0.1")).unwrap();
    let (_, refused) = case.asks(agent, PATH, Some(ask.clone())).await;
    assert_eq!(refused["code"], "manifest_changed");
    assert_eq!(
        case.asks(agent, "cancellations", None).await.0,
        StatusCode::FORBIDDEN
    );
    std::fs::write(&file, shipped).unwrap();
    let (status, _) = case.asks(agent, PATH, Some(ask)).await;
    assert_eq!(status, StatusCode::CREATED);
}

// 071-agents-do-the-work/SR-500
#[tokio::test]
async fn sr_500_agentd_prepares_the_correction_and_a_person_alone_confirms_it() {
    let case = Case::invoiced("cancel-agentd", NOWHERE).await;
    case.takes(&record(1, "s-1-k1", "158.0", Some("s-1"))).await;

    // agentd of the same estate, which asks the same csmsd whether it may begin.
    let text = ESTATE
        .replace("http://127.0.0.1:9001", &case.estate.services.csmsd)
        .replace(
            "http://127.0.0.1:9584",
            &format!("http://{}", case.running.http),
        );
    let signing = emob_service::head::SigningKey::generate();
    let inner = env();
    let agentd = agentd::daemon::run(agentd::daemon::Options {
        http: "127.0.0.1:0".parse().unwrap(),
        ops: "127.0.0.1:0".parse().unwrap(),
        journal: case.dir.0.with_file_name("agentd"),
        estate: emob_service::estate::from_str(&text).unwrap(),
        env: Arc::new(move |name| match name {
            "AGENTD_SIGNING_KEY" => Some(signing.clone()),
            "INVOICE_CORRECTION_SIGNING_KEY" => Some(agent_seed(AGENT).to_owned()),
            "STATION_RECOVERY_SIGNING_KEY" => Some(agent_seed("station_recovery").to_owned()),
            name if name.ends_with("_CLIENT_SECRET") => {
                Some(emob_service::idp::shared().client_secret().to_owned())
            }
            name => inner(name),
        }),
        shutdown: Shutdown::new(),
        identity: Identity::new("agentd", "test"),
        clock: emob_service::system_clock(),
        rhythm: Some(Rhythm {
            review: std::time::Duration::from_secs(1),
            tick: std::time::Duration::from_millis(100),
            ..Rhythm::default()
        }),
    })
    .await
    .expect("agentd starts");

    let mut proposal = Value::Null;
    for _ in 0..200 {
        proposal = case.invoice("R-2026-0001").await["proposal"].clone();
        if !proposal["prepared"].is_null() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(
        proposal["prepared"]["by"], "agent:invoice_correction",
        "{proposal}"
    );
    assert_eq!(case.numbers(), ["R-2026-0001"], "it issued nothing");
    // Later reviews see what is prepared and prepare nothing more.
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    let opened = agentd.agentd.with_state(|state| {
        let done = state.done.iter().filter(|done| done.agent == AGENT);
        assert_eq!(state.findings().count(), 0);
        done.count()
    });
    assert_eq!(opened, 1);

    // Its own token opens no person's route.
    let (_, body) = case.preview("R-2026-0001", true).await;
    let confirm = "invoices/R-2026-0001/cancellation/confirm";
    let (status, _) = case
        .asks(agent_bearer(AGENT), confirm, Some(body.clone()))
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(case.numbers(), ["R-2026-0001"]);
    let (status, answer) = case.confirm("R-2026-0001", &body).await;
    assert!(status.is_success(), "{answer}");
    assert_eq!(case.numbers().len(), 3, "the cancellation and the new one");
    agentd.kill().await;
}
