//! Customers named by the identity provider's access token, and their sealed,
//! revocable grants, through the actual HTTP owner.
use super::{demo, journal_path, post_to, raw_call, start_with};
use emob_service::idp::{self, Idp};
use serde_json::{Value, json};
use std::net::SocketAddr;

pub(super) const SUBJECT: &str = "driver-test-034";
pub(super) const OTHER: &str = "other-test-034";
pub(super) fn writer() -> &'static str {
    emob_service::idp::bearer("leitstelle", &["read", "write"])
}
fn reader() -> &'static str {
    emob_service::idp::bearer("leser", &["read"])
}
pub(super) const ACCOUNT: &str = "PAYER-PRIVATE";

pub(super) async fn api(
    addr: SocketAddr,
    action: &str,
    token: Option<&str>,
    body: Value,
) -> (u16, Value) {
    let raw = raw_call(
        addr,
        &post_to(
            addr,
            &format!("/v1/empd/customer/{action}"),
            token,
            &body.to_string(),
        ),
    )
    .await;
    assert!(
        raw.to_ascii_lowercase()
            .contains("cache-control: private, no-store")
    );
    let (header, text) = raw.split_once("\r\n\r\n").unwrap();
    let status = header[9..12].parse().unwrap();
    if status != 200 {
        assert!(text.is_empty());
    }
    (status, serde_json::from_str(text).unwrap_or(Value::Null))
}

/// The estate beside a local identity provider that signs its customers' tokens.
pub(super) struct People {
    pub(super) idp: Idp,
    pub(super) estate: empd::daemon::Estate,
}

impl People {
    /// An access token for `sub`, as the portal would present it.
    pub(super) fn token(&self, sub: &str) -> String {
        self.idp.access_token(sub)
    }

    /// How `empd` names `sub`: the hash of issuer and `sub`.
    pub(super) fn subject(&self, sub: &str) -> String {
        emob_service::oidc::subject(&self.idp.issuer, sub)
    }
}

pub(super) async fn fixture() -> People {
    // Real time: a sign-in is never judged by the clock a test moves.
    let idp = idp::start(idp::Options::local(emob_service::system_clock()))
        .await
        .unwrap();
    let mut estate = demo();
    let portal = format!(
        "public_url = \"http://localhost:9589\"\n{}",
        idp.section().replace("[portal.sign_in]", "[sign_in]")
    );
    estate.portal = Some(emob_service::estate::from_str(&portal).unwrap());
    People { idp, estate }
}

/// The desk invites, the person redeems: the only way to a grant.
pub(super) async fn invite(addr: SocketAddr, kind: &str, reference: &str) -> String {
    let (status, invited) = api(
        addr,
        "invitations",
        Some(writer()),
        json!({"kind":kind,"reference":reference}),
    )
    .await;
    assert_eq!(status, 200);
    invited["code"].as_str().unwrap().to_owned()
}

pub(super) async fn grant(addr: SocketAddr, token: &str, kind: &str, reference: &str) {
    let code = invite(addr, kind, reference).await;
    assert_eq!(
        api(
            addr,
            "invitations/redeem",
            Some(token),
            json!({"code":code})
        )
        .await
        .0,
        204
    );
}

pub(super) async fn scopes(addr: SocketAddr, token: &str, expected: Value) {
    let (status, me) = api(addr, "me", Some(token), json!({})).await;
    assert_eq!(status, 200);
    assert_eq!(me["accounts"], expected);
    assert_eq!(me["agreements"], json!([]));
}

// customer-invoice-access/SR-342
#[tokio::test]
async fn a_revoked_grant_is_effective_at_once_and_after_owner_restart() {
    let path = journal_path("customer-access");
    let people = fixture().await;
    let first = start_with(&path, people.estate.clone()).await;
    let addr = first.http;
    let (token, other) = (people.token(SUBJECT), people.token(OTHER));
    let hash = people.subject(SUBJECT);
    scopes(addr, &token, json!([])).await;
    let subject = json!({"subject":hash});
    let revoke = |revision: u64| json!({"subject":hash,"kind":"account","reference":ACCOUNT,"revision":revision});
    for denied in [None, Some(reader()), Some(token.as_str())] {
        assert!(matches!(
            api(addr, "access", denied, subject.clone()).await.0,
            401 | 403
        ));
        assert!(matches!(
            api(addr, "grants", denied, revoke(0)).await.0,
            401 | 403
        ));
        assert!(matches!(
            api(
                addr,
                "invitations",
                denied,
                json!({"kind":"account","reference":ACCOUNT})
            )
            .await
            .0,
            401 | 403
        ));
    }
    // Nobody the desk can name before a redemption, and nothing the desk can grant by hand.
    assert_eq!(
        api(addr, "access", Some(writer()), subject.clone()).await.0,
        404
    );
    assert_eq!(api(addr, "grants", Some(writer()), revoke(0)).await.0, 404);
    let by_hand =
        json!({"subject":hash,"kind":"account","reference":ACCOUNT,"revision":0,"granted":true});
    assert_eq!(api(addr, "grants", Some(writer()), by_hand).await.0, 400);

    grant(addr, &token, "account", ACCOUNT).await;
    scopes(addr, &token, json!([ACCOUNT])).await;
    scopes(addr, &other, json!([])).await;
    let (status, held) = api(addr, "access", Some(writer()), subject.clone()).await;
    assert_eq!(
        (status, &held["revision"], &held["accounts"]),
        (200, &json!(1), &json!([ACCOUNT]))
    );
    assert_eq!(api(addr, "grants", Some(writer()), revoke(2)).await.0, 409);
    assert_eq!(
        api(addr, "grants", Some(writer()), revoke(1)).await.1["revision"],
        2
    );
    // Revoking what is not held changes nothing.
    assert_eq!(
        api(addr, "grants", Some(writer()), revoke(2)).await.1["revision"],
        2
    );
    scopes(addr, &token, json!([])).await;
    first.kill().await;

    // The journal holds no token and names nobody: the grant is sealed under the person's key.
    let raw = std::fs::read_to_string(path.join("journal.jsonl")).unwrap();
    for secret in [
        token.as_str(),
        SUBJECT,
        hash.as_str(),
        people.idp.issuer.as_str(),
    ] {
        assert!(!raw.contains(secret), "{secret}");
    }
    assert!(raw.contains("customer_grant") && raw.contains("invitation_redeemed"));

    let restarted = start_with(&path, people.estate.clone()).await;
    let (status, readback) = api(restarted.http, "access", Some(writer()), subject).await;
    assert_eq!((status, &readback["revision"]), (200, &json!(2)));
    scopes(restarted.http, &token, json!([])).await;
    restarted.kill().await;
    std::fs::remove_dir_all(super::fixture_root(&path)).unwrap();
}

// customer-invoice-access/SR-342
#[tokio::test]
async fn an_account_grant_holds_for_the_recipient_profile_it_was_made_for() {
    let path = journal_path("customer-profile");
    let people = fixture().await;
    let token = people.token(SUBJECT);
    let initial = start_with(&path, people.estate.clone()).await;
    grant(initial.http, &token, "account", ACCOUNT).await;
    initial.kill().await;
    let restored = start_with(&path, people.estate.clone()).await;
    scopes(restored.http, &token, json!([ACCOUNT])).await;
    restored.kill().await;
    let mut changed = people.estate.clone();
    changed
        .retail_accounts
        .iter_mut()
        .find(|a| a.id == ACCOUNT)
        .unwrap()
        .name
        .push_str(" renamed");
    let restored = start_with(&path, changed).await;
    scopes(restored.http, &token, json!([])).await;
    restored.kill().await;
    std::fs::remove_dir_all(super::fixture_root(&path)).unwrap();
}
