//! Real provider startup, scoped encryption and a restore from a cut taken before erasure.
use super::{
    customer_access::{
        ACCOUNT, OTHER, People, SUBJECT as DRIVER, WRITER, api, fixture, grant, invite, scopes,
    },
    journal_path, start_with,
};
use emob_service::{
    estate::{EnvRef, Operator},
    vault::DataKey,
};
use serde_json::{Value, json};
use std::net::SocketAddr;

const PRIVACY: &str = "privacy-token";
const FLEET: &str = "PAYER-FLEET";

async fn people() -> People {
    let mut people = fixture().await;
    for (name, variable) in [
        ("privacy reviewer", "PRIVACY_TEST"),
        ("second reviewer", "PRIVACY_SECOND"),
    ] {
        people.estate.operators.push(Operator {
            name: name.into(),
            token_env: EnvRef::new(variable),
            finance: false,
            write: false,
            privacy: true,
        });
    }
    people
}

async fn review(addr: SocketAddr, subject: &str) -> Value {
    let (status, result) = api(
        addr,
        "erasure/review",
        Some(PRIVACY),
        json!({"subject":subject}),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(result["state"], "ready");
    assert_eq!(result["policy"], "portal_access_v1");
    result
}

fn request(review: &Value) -> Value {
    json!({"subject":review["subject"],"operation":review["operation"]})
}

fn assert_envelopes_under_subject_keys(cut: &str, people: &People) {
    let master = DataKey::from_bytes(&[1; 32]);
    let mut seen = 0;
    for line in cut.lines() {
        let record: Value = serde_json::from_str(line).unwrap();
        if record["kind"] == "invitation_redeemed" {
            let event: empd::Event =
                serde_json::from_value(record["json"]["body"].clone()).unwrap();
            let empd::Event::InvitationRedeemed { change, .. } = event else {
                panic!("expected a redemption")
            };
            assert!(master.open("empd/customer-grant/v2", &change).is_err());
            seen += 1;
        }
    }
    assert_eq!(seen, 2);
    // Neither issuer nor `sub`, nor the hash that names the pair (SR-443).
    for sub in [DRIVER, OTHER] {
        assert!(!cut.contains(sub) && !cut.contains(&people.subject(sub)));
    }
    assert!(!cut.contains(&people.idp.issuer));
}

async fn reject_rolled_back_custody(
    path: &std::path::Path,
    estate: empd::daemon::Estate,
    obsolete: &[u8],
) {
    let registry = super::fixture_root(path)
        .join("custody")
        .join("subjects.json");
    let current = std::fs::read(&registry).unwrap();
    std::fs::write(&registry, obsolete).unwrap();
    let result = empd::daemon::run(empd::daemon::Options {
        http: "127.0.0.1:0".parse().unwrap(),
        ops: "127.0.0.1:0".parse().unwrap(),
        journal: path.to_owned(),
        custody: super::fixture_root(path).join("custody"),
        estate,
        env: super::env(),
        shutdown: emob_service::Shutdown::new(),
        identity: emob_service::Identity::new("empd", "test"),
    })
    .await;
    let Err(error) = result else {
        panic!("obsolete custody reopened a witnessed erasure")
    };
    assert!(format!("{error:#}").contains("opening customer grants"));
    std::fs::write(registry, current).unwrap();
}

async fn redeem(addr: SocketAddr, token: &str, code: &str) -> u16 {
    let body = json!({"code":code});
    api(addr, "invitations/redeem", Some(token), body).await.0
}

// 064-the-estate-among-others/SR-443
#[tokio::test]
async fn erasure_survives_a_pre_erasure_journal_and_preserves_the_other_customer() {
    let path = journal_path("customer-erasure");
    let signed_head = path.join("head.note");
    let people = people().await;
    let first = start_with(&path, people.estate.clone()).await;
    let addr = first.http;
    let (driver, other) = (people.token(DRIVER), people.token(OTHER));
    let hash = people.subject(DRIVER);
    grant(addr, &driver, "account", ACCOUNT).await;
    grant(addr, &other, "account", ACCOUNT).await;
    let cut = std::fs::read_to_string(path.join("journal.jsonl")).unwrap();
    let stale_custody = std::fs::read(
        super::fixture_root(&path)
            .join("custody")
            .join("subjects.json"),
    )
    .unwrap();
    let head = std::fs::read(&signed_head).unwrap();
    assert_envelopes_under_subject_keys(&cut, &people);
    // A second code to what the driver holds is still open, and one to something else.
    let open = invite(addr, "account", ACCOUNT).await;
    let elsewhere = invite(addr, "account", FLEET).await;
    let query = json!({"subject":hash});
    let (_, active) = api(addr, "erasure/status", Some(PRIVACY), query.clone()).await;
    assert_eq!(active["state"], "active");
    assert_eq!(active["accounts"], 1);
    // The desk names a person by the hash: issuer and `sub` find nobody.
    for clear in [DRIVER, people.idp.issuer.as_str()] {
        let asked = json!({"subject":clear});
        assert_eq!(
            api(addr, "erasure/status", Some(PRIVACY), asked).await.0,
            404
        );
    }
    let selection = request(&review(addr, &hash).await);
    let (left, right) = tokio::join!(
        api(addr, "erasure/confirm", Some(PRIVACY), selection.clone()),
        api(addr, "erasure/confirm", Some(PRIVACY), selection.clone())
    );
    assert_eq!(left, right);
    assert_eq!(left.0, 200);
    let receipt = left.1;
    assert_eq!(receipt["state"], "erased");
    assert_eq!(receipt["policy"], "portal_access_v1");
    assert_eq!(receipt["actor"], "operator:privacy reviewer");
    assert_eq!(receipt["accounts"], 1);
    // The erased person still signs in, and sees nothing.
    scopes(addr, &driver, json!([])).await;
    scopes(addr, &people.token(DRIVER), json!([])).await;
    scopes(addr, &other, json!([ACCOUNT])).await;
    assert_eq!(
        api(addr, "access", Some(WRITER), query.clone()).await.0,
        404
    );
    // The grant went, and with it the open invitation to the same account; no other.
    assert_eq!(redeem(addr, &driver, &open).await, 404);
    assert_eq!(
        redeem(addr, &people.token("third-test-034"), &open).await,
        404
    );
    assert_eq!(redeem(addr, &other, &elsewhere).await, 204);
    assert_ne!(
        std::fs::read_to_string(path.join("journal.jsonl")).unwrap(),
        cut
    );
    first.kill().await;
    let journal = std::fs::read_to_string(path.join("journal.jsonl")).unwrap();
    let erased = journal
        .lines()
        .filter(|row| row.contains(r#""kind":"customer_erased""#));
    assert_eq!(erased.count(), 1);
    for clear in [DRIVER, hash.as_str(), people.idp.issuer.as_str()] {
        assert!(!journal.contains(clear), "{clear}");
    }
    // A spent invitation stays spent across a restart.
    let again = start_with(&path, people.estate.clone()).await;
    assert_eq!(redeem(again.http, &driver, &open).await, 404);
    scopes(again.http, &driver, json!([])).await;
    again.kill().await;

    reject_rolled_back_custody(&path, people.estate.clone(), &stale_custody).await;
    std::fs::write(path.join("journal.jsonl"), cut).unwrap();
    std::fs::write(&signed_head, head).unwrap();
    let restored = start_with(&path, people.estate.clone()).await;
    let addr = restored.http;
    assert_eq!(
        api(addr, "erasure/status", Some(PRIVACY), query.clone()).await,
        (200, receipt.clone())
    );
    assert_eq!(
        api(addr, "erasure/confirm", Some(PRIVACY), selection.clone()).await,
        (200, receipt.clone())
    );
    assert_eq!(
        api(addr, "access", Some(WRITER), query.clone()).await.0,
        404
    );
    scopes(addr, &driver, json!([])).await;
    scopes(addr, &other, json!([ACCOUNT])).await;

    // A new invitation shows only the new contract: the journal's older grant stays shut.
    grant(addr, &driver, "account", FLEET).await;
    scopes(addr, &driver, json!([FLEET])).await;
    let (_, held) = api(addr, "access", Some(WRITER), query.clone()).await;
    assert_eq!(
        (&held["revision"], &held["accounts"]),
        (&json!(1), &json!([FLEET]))
    );
    // The first receipt answers no second erasure: what was granted since is erased on its own.
    assert_eq!(
        api(addr, "erasure/confirm", Some(PRIVACY), selection)
            .await
            .0,
        409
    );
    scopes(addr, &driver, json!([FLEET])).await;
    let (status, second) = api(
        addr,
        "erasure/confirm",
        Some(PRIVACY),
        request(&review(addr, &hash).await),
    )
    .await;
    assert_eq!((status, &second["state"]), (200, &json!("erased")));
    assert_ne!(second["operation"], receipt["operation"]);
    scopes(addr, &driver, json!([])).await;
    restored.kill().await;
    let restored = start_with(&path, people.estate.clone()).await;
    scopes(restored.http, &driver, json!([])).await;
    scopes(restored.http, &other, json!([ACCOUNT])).await;
    assert_eq!(
        api(restored.http, "erasure/status", Some(PRIVACY), query).await,
        (200, second)
    );
    restored.kill().await;
    std::fs::remove_dir_all(super::fixture_root(&path)).unwrap();
}

// 064-the-estate-among-others/SR-443
#[tokio::test]
async fn an_erasure_cut_off_before_the_journal_still_withdraws_the_open_invitations() {
    let path = journal_path("erasure-cut-off");
    let people = people().await;
    let first = start_with(&path, people.estate.clone()).await;
    let driver = people.token(DRIVER);
    grant(first.http, &driver, "account", ACCOUNT).await;
    let open = invite(first.http, "account", ACCOUNT).await;
    let selection = request(&review(first.http, &people.subject(DRIVER)).await);
    // The journal as a crash leaves it: custody has erased, the fact was never appended.
    let cut = std::fs::read(path.join("journal.jsonl")).unwrap();
    let head = std::fs::read(path.join("head.note")).unwrap();
    let confirmed = api(
        first.http,
        "erasure/confirm",
        Some(PRIVACY),
        selection.clone(),
    )
    .await;
    assert_eq!(confirmed.0, 200);
    first.kill().await;
    std::fs::write(path.join("journal.jsonl"), cut).unwrap();
    std::fs::write(path.join("head.note"), head).unwrap();

    // The operator confirms again: the same receipt, and the invitation goes with it.
    let again = start_with(&path, people.estate.clone()).await;
    assert_eq!(
        api(again.http, "erasure/confirm", Some(PRIVACY), selection).await,
        confirmed
    );
    let third = people.token("third-test-034");
    assert_eq!(redeem(again.http, &third, &open).await, 404);
    again.kill().await;
    let restarted = start_with(&path, people.estate.clone()).await;
    assert_eq!(redeem(restarted.http, &third, &open).await, 404);
    scopes(restarted.http, &third, json!([])).await;
    restarted.kill().await;
    std::fs::remove_dir_all(super::fixture_root(&path)).unwrap();
}

#[tokio::test]
async fn a_review_is_private_and_bound_to_one_actor_subject_and_grant_revision() {
    let path = journal_path("erasure-review");
    let people = people().await;
    let provider = start_with(&path, people.estate.clone()).await;
    let addr = provider.http;
    let (driver, other) = (people.token(DRIVER), people.token(OTHER));
    let (hash, other_hash) = (people.subject(DRIVER), people.subject(OTHER));
    let query = json!({"subject":hash});
    for route in ["erasure/status", "erasure/review", "erasure/confirm"] {
        assert_eq!(api(addr, route, Some(WRITER), query.clone()).await.0, 403);
        assert_eq!(api(addr, route, None, query.clone()).await.0, 401);
        assert_eq!(api(addr, route, Some(&driver), query.clone()).await.0, 401);
    }
    // Nobody to erase before a redemption: signing in alone leaves nothing.
    scopes(addr, &driver, json!([])).await;
    assert_eq!(
        api(addr, "erasure/review", Some(PRIVACY), query.clone())
            .await
            .0,
        404
    );
    grant(addr, &driver, "account", ACCOUNT).await;
    grant(addr, &other, "account", ACCOUNT).await;
    let first = request(&review(addr, &hash).await);
    let cross = json!({"subject":other_hash,"operation":first["operation"]});
    assert_eq!(
        api(addr, "erasure/confirm", Some(PRIVACY), cross).await.0,
        409
    );
    assert_eq!(
        api(
            addr,
            "erasure/confirm",
            Some("second-privacy"),
            first.clone()
        )
        .await
        .0,
        409
    );
    // What was reviewed is no longer what is held.
    grant(addr, &driver, "account", FLEET).await;
    assert_eq!(
        api(addr, "erasure/confirm", Some(PRIVACY), first).await.0,
        409
    );
    let second = request(&review(addr, &other_hash).await);
    let (code, receipt) = api(addr, "erasure/confirm", Some(PRIVACY), second.clone()).await;
    assert_eq!(code, 200);
    assert_eq!(receipt["accounts"], 1);
    assert_eq!(
        api(addr, "erasure/confirm", Some("second-privacy"), second)
            .await
            .0,
        409
    );
    scopes(addr, &driver, json!([FLEET, ACCOUNT])).await;
    scopes(addr, &other, json!([])).await;
    provider.kill().await;
    std::fs::remove_dir_all(super::fixture_root(&path)).unwrap();
}
