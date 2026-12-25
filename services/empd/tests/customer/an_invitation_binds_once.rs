//! An invitation code binds exactly one grant to the person who redeems it (SR-442).
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use serde_json::json;

use super::customer_access::{
    ACCOUNT, OTHER, SUBJECT, WRITER, api, fixture, fixture_on, invite, scopes,
};
use super::{journal_path, start_with, start_with_clock};

async fn redeem(addr: std::net::SocketAddr, token: &str, code: &str) -> u16 {
    api(
        addr,
        "invitations/redeem",
        Some(token),
        json!({"code":code}),
    )
    .await
    .0
}

#[tokio::test]
async fn a_code_is_redeemed_once_by_one_person() {
    let path = journal_path("invitation-once");
    let people = fixture().await;
    let owner = start_with(&path, people.estate.clone()).await;
    let addr = owner.http;
    let (token, other) = (people.token(SUBJECT), people.token(OTHER));

    // Only for what exists.
    for (kind, reference, status) in [
        ("account", "NO-SUCH", 404),
        ("agreement", "no-such", 400),
        ("card", ACCOUNT, 400),
    ] {
        let asked = json!({"kind":kind,"reference":reference});
        assert_eq!(
            api(addr, "invitations", Some(WRITER), asked).await.0,
            status,
            "{kind}"
        );
    }
    let (status, invited) = api(
        addr,
        "invitations",
        Some(WRITER),
        json!({"kind":"account","reference":ACCOUNT}),
    )
    .await;
    assert_eq!(status, 200);
    let code = invited["code"].as_str().unwrap().to_owned();
    // 128 bits: 32 hex digits in eight groups, and fourteen days to use them.
    assert_eq!(code.len(), 39);
    assert_eq!(code.chars().filter(char::is_ascii_hexdigit).count(), 32);
    let expires = time::OffsetDateTime::parse(
        invited["expires_at"].as_str().unwrap(),
        &time::format_description::well_known::Rfc3339,
    )
    .unwrap();
    let days = (expires - time::OffsetDateTime::now_utc()).whole_hours();
    assert!((14 * 24 - 1..=14 * 24).contains(&days), "{days}");
    assert_ne!(
        invite(addr, "account", ACCOUNT).await,
        code,
        "every code is new"
    );

    // Two requests at once: one person gets it.
    let (one, two) = tokio::join!(redeem(addr, &token, &code), redeem(addr, &other, &code));
    let mut answers = [one, two];
    answers.sort_unstable();
    assert_eq!(answers, [204, 404]);
    let (winner, loser) = if one == 204 {
        (&token, &other)
    } else {
        (&other, &token)
    };
    scopes(addr, winner, json!([ACCOUNT])).await;
    scopes(addr, loser, json!([])).await;
    // Redeemed twice: gone, also for the person who has it.
    assert_eq!(redeem(addr, winner, &code).await, 404);
    // However it is typed, it is the same code.
    let typed = invite(addr, "account", ACCOUNT)
        .await
        .replace('-', " ")
        .to_lowercase();
    assert_eq!(redeem(addr, loser, &format!("  {typed} ")).await, 204);
    scopes(addr, loser, json!([ACCOUNT])).await;
    owner.kill().await;

    // The journal holds the hash of each code and the sealed grant, never a code or a person.
    let raw = std::fs::read_to_string(path.join("journal.jsonl")).unwrap();
    assert!(!raw.contains(&code) && !raw.contains(&code.replace('-', "")));
    assert!(!raw.to_lowercase().contains(&typed.replace(' ', "")));
    let facts = |kind: &str| raw.lines().filter(|line| line.contains(kind)).count();
    assert_eq!(
        (facts("\"invited\""), facts("\"invitation_redeemed\"")),
        (3, 2)
    );
    for person in [SUBJECT, OTHER] {
        assert!(
            !raw.contains(&people.subject(person)),
            "the subject is sealed"
        );
    }
    assert!(!raw.contains(SUBJECT) && !raw.contains(&people.idp.issuer));

    // An open invitation survives a restart; a spent one stays spent.
    let open = {
        let owner = start_with(&path, people.estate.clone()).await;
        let open = invite(owner.http, "account", ACCOUNT).await;
        owner.kill().await;
        open
    };
    let owner = start_with(&path, people.estate.clone()).await;
    assert_eq!(redeem(owner.http, &token, &code).await, 404);
    let third = people.token("third-test-034");
    assert_eq!(redeem(owner.http, &third, &open).await, 204);
    scopes(owner.http, &third, json!([ACCOUNT])).await;
    owner.kill().await;
    std::fs::remove_dir_all(super::fixture_root(&path)).unwrap();
}

#[tokio::test]
async fn a_code_expires_after_fourteen_days() {
    let path = journal_path("invitation-expiry");
    let now = Arc::new(AtomicI64::new(1_800_000_000));
    let read = now.clone();
    let clock: emob_service::Clock = Arc::new(move || {
        time::OffsetDateTime::from_unix_timestamp(read.load(Ordering::SeqCst)).unwrap()
    });
    let people = fixture_on(clock.clone()).await;
    people.idp.behave(|b| b.access_seconds = 30 * 86_400);
    let owner = start_with_clock(&path, people.estate.clone(), clock).await;
    let token = people.token(SUBJECT);
    let (late, in_time) = (
        invite(owner.http, "account", ACCOUNT).await,
        invite(owner.http, "account", ACCOUNT).await,
    );
    now.fetch_add(14 * 86_400 - 1, Ordering::SeqCst);
    assert_eq!(redeem(owner.http, &token, &in_time).await, 204);
    now.fetch_add(1, Ordering::SeqCst);
    assert_eq!(redeem(owner.http, &token, &late).await, 404);
    owner.kill().await;
    std::fs::remove_dir_all(super::fixture_root(&path)).unwrap();
}

#[tokio::test]
async fn failed_redemptions_are_limited_per_subject_not_per_address() {
    let path = journal_path("invitation-limit");
    let people = fixture().await;
    let owner = start_with(&path, people.estate.clone()).await;
    let addr = owner.http;
    let (token, other) = (people.token(SUBJECT), people.token(OTHER));
    let code = invite(addr, "account", ACCOUNT).await;
    for wrong in [
        "",
        "x",
        "0000-0000-0000-0000-0000-0000-0000-0000",
        "nonsense",
        "G".repeat(32).as_str(),
    ] {
        assert_eq!(redeem(addr, &token, wrong).await, 404, "{wrong}");
    }
    // The sixth try in a minute is refused, also with the right code, and with another token of the same person.
    assert_eq!(redeem(addr, &token, &code).await, 429);
    assert_eq!(redeem(addr, &people.token(SUBJECT), &code).await, 429);
    scopes(addr, &token, json!([])).await;
    // Another person, from the same address, is not held up.
    assert_eq!(redeem(addr, &other, &code).await, 204);
    owner.kill().await;
    std::fs::remove_dir_all(super::fixture_root(&path)).unwrap();
}

// Worker threads, so the tries truly meet: on one thread a handler runs from check to count unbroken.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn tries_sent_at_once_are_counted_like_tries_sent_in_turn() {
    let path = journal_path("invitation-limit-at-once");
    let people = fixture().await;
    let owner = start_with(&path, people.estate.clone()).await;
    let addr = owner.http;
    let token = people.token(SUBJECT);
    // The first call reads the provider's keys; the tries after it only meet each other.
    scopes(addr, &token, json!([])).await;
    let tries: Vec<_> = (0..64)
        .map(|_| {
            let token = token.clone();
            tokio::spawn(async move {
                redeem(addr, &token, "0000-0000-0000-0000-0000-0000-0000-0000").await
            })
        })
        .collect();
    let mut answers = Vec::new();
    for answer in tries {
        answers.push(answer.await.unwrap());
    }
    let count = |status: u16| answers.iter().filter(|answer| **answer == status).count();
    assert_eq!((count(404), count(429)), (5, 59), "{answers:?}");
    owner.kill().await;
    std::fs::remove_dir_all(super::fixture_root(&path)).unwrap();
}
