//! What Heute answers: which facts, in which order, and what it leaves out.

use super::{Cursors, Page, ROWS, Reading, Snapshot, Today, today};
use crate::fetch::Source;
use crate::model::{
    self, Billd, Collision, Consignment, Csmsd, Document, Handover, Point, Refusal, Roamd, Station,
    Submission, Tap, Windows,
};
use emob_core::TimeZone;
use emob_eichrecht::{Disqualifies, Finding, FindingKind};
use emob_service::authority::OperatorAccess;
use emob_session::success::{Cause, Ending, Tally};
use time::macros::datetime;

const NOW: time::OffsetDateTime = datetime!(2026-11-18 09:42 UTC);

fn zone() -> TimeZone {
    TimeZone::new("Europe/Berlin").unwrap()
}

fn tampered(identity: &str, transaction: &str) -> Refusal {
    Refusal {
        position: transaction.parse().unwrap_or(0),
        omitted_findings: 0,
        omitted_reasons: 0,
        identity: identity.into(),
        transaction: transaction.into(),
        reasons: vec!["record 2: the signature does not verify".into()],
        findings: vec![Finding {
            kind: FindingKind::Signature,
            takes: Disqualifies::Both,
            detail: "record 2: the signature does not verify".into(),
        }],
    }
}

fn station(identity: &str, silent_since: time::OffsetDateTime) -> Station {
    Station {
        identity: identity.into(),
        evse: format!("DE*ABC*E{identity}"),
        heartbeat_secs: 300,
        silent_since,
        network: Some("26201".into()),
        carrier: Some("Telekom Deutschland".into()),
        note: Some("Zugang über <b>Tor 3</b>".into()),
        reserved_until: Some("14:30".into()),
    }
}

fn page<T>(items: Vec<T>) -> Page<T> {
    Page {
        total: items.len() as u64,
        items,
        older: None,
    }
}

/// A window as `csmsd` serves it: the estate and its weakest three.
fn window(tally: &Tally) -> model::Window {
    model::Window {
        estate: tally.estate.clone(),
        worst: tally
            .worst(3)
            .into_iter()
            .map(|(point, rate)| Point {
                point: point.to_owned(),
                rate: rate.clone(),
            })
            .collect(),
    }
}

fn tally() -> Tally {
    let mut tally = Tally::default();
    tally.record("CP-1", Ending::Billed);
    tally.record("CP-1", Ending::Failed(Cause::Evidence));
    tally.record("CP-2", Ending::Failed(Cause::Authorisation));
    tally
}

fn week() -> Tally {
    let mut week = tally();
    for _ in 0..9 {
        week.record("CP-1", Ending::Billed);
    }
    week
}

fn busy() -> Snapshot {
    Snapshot {
        access: emob_service::authority::OperatorAccess::default(),
        csmsd: Source::Up(Csmsd {
            agent_holds: Page::default(),
            certificates: crate::model::Certificates::default(),
            quota: None,
            feed_back: Vec::new(),
            station_count: 2,
            success: Windows {
                days: Vec::new(),
                today: window(&tally()),
                week: window(&week()),
            },
            refused: page(vec![tampered("CP-1", "2")]),
            silent: page(vec![station("CP-2", datetime!(2026-11-18 08:58 UTC))]),
            networks: Vec::new(),
        }),
        billd: Source::Up(Billd {
            invoices: page(vec![Document {
                number: "R-2026-11-0001".into(),
                total: "6.56 EUR".into(),
                submission: Submission::Issued,
            }]),
            handovers: page(vec![Handover {
                reference: "month/PAYER-1/2026-10/1".into(),
                account: "PAYER-1".into(),
                kind: "month".into(),
                period: Some("2026-10".into()),
                state: "refused".into(),
                reason: Some("<script>alert(5)</script> unknown account".into()),
            }]),
            cancellations: page(vec![crate::model::Proposed {
                proposal: "a".repeat(64),
                number: "R-2026-10-0001".into(),
                partner: "DE*MSP".into(),
                corrections: 1,
                prepared_by: None,
            }]),
        }),
        roamd: Source::Up(Roamd {
            consignments: page(vec![Consignment {
                key: "DE*ABC/CP-1-1".into(),
                recipient: "DE*MSP".into(),
                delivery: "refused".into(),
                reason: Some("unknown token".into()),
            }]),
            collisions: page(vec![Collision {
                card: "ab".repeat(32),
                last4: "AB12".into(),
                holders: vec!["DE*EMT".into(), "NL*<b>".into()],
                since: NOW - time::Duration::days(2),
                last: Some(Tap {
                    outcome: "refused".into(),
                    party: None,
                    at: NOW - time::Duration::minutes(5),
                }),
            }]),
        }),
        now: NOW,
        zone: zone(),
        journals: Vec::new(),
        publication: None,
        sites: Vec::new(),
        agents: None,
    }
}

fn quiet() -> Snapshot {
    let mut tally = Tally::default();
    tally.record("CP-1", Ending::Billed);
    Snapshot {
        access: emob_service::authority::OperatorAccess::default(),
        csmsd: Source::Up(Csmsd {
            agent_holds: Page::default(),
            certificates: crate::model::Certificates::default(),
            quota: None,
            feed_back: Vec::new(),
            station_count: 2,
            success: Windows {
                days: Vec::new(),
                today: window(&tally),
                week: window(&tally),
            },
            ..Csmsd::default()
        }),
        billd: Source::Up(Billd::default()),
        roamd: Source::Up(Roamd::default()),
        // A day with no duty within ninety days of it does not exist in this
        // calendar, so the calm day is far past its last entry.
        now: datetime!(2040-06-01 09:00 UTC),
        zone: zone(),
        journals: Vec::new(),
        publication: None,
        sites: Vec::new(),
        agents: None,
    }
}

fn fleet(view: &Today) -> &super::Fleet {
    view.csmsd.up().expect("csmsd answered")
}

#[test]
fn a_refused_session_says_why_with_its_paragraph() {
    let view = today(busy());
    let refusal = &fleet(&view).refused.items[0];
    assert_eq!((refusal.position, refusal.identity.as_str()), (2, "CP-1"));
    assert!(refusal.why.headline.de.contains("Signatur"));
    assert_eq!(refusal.why.cite.as_deref(), Some("[MessEG §33]"));
}

#[test]
fn us2_the_rate_is_today_and_the_seven_days_beside_it() {
    let view = today(busy());
    let (day, week) = (&fleet(&view).today, &fleet(&view).week);
    assert_eq!((day.estate.billed, day.estate.attempted), (1, 3));
    assert_eq!(day.estate.percent.as_deref(), Some("33.3"));
    assert_eq!((week.estate.billed, week.estate.attempted), (10, 12));
    let causes: Vec<_> = day
        .estate
        .failed
        .iter()
        .map(|failed| (failed.cause.de.as_str(), failed.count, failed.by_driver))
        .collect();
    assert_eq!(
        causes,
        [("Autorisierung", 1, false), ("Nachweis", 1, false)],
        "a cause nobody had is absent"
    );
    assert_eq!(day.worst[0].point, "CP-2");
}

#[test]
fn us2_a_quiet_morning_has_no_figure_rather_than_yesterdays() {
    let mut snapshot = busy();
    let Source::Up(csmsd) = &mut snapshot.csmsd else {
        unreachable!()
    };
    csmsd.success.today = model::Window::default();
    let view = today(snapshot);
    assert_eq!(fleet(&view).today.estate.percent, None);
    assert!(fleet(&view).week.estate.percent.is_some());
}

#[test]
fn a_refusal_comes_before_what_only_waits() {
    let mut snapshot = busy();
    let waiting = |key: &str, delivery: &str| Consignment {
        key: key.into(),
        recipient: "DE*MSP".into(),
        delivery: delivery.into(),
        reason: None,
    };
    let bill = |number: &str, submission| Document {
        number: number.into(),
        total: "6.56 EUR".into(),
        submission,
    };
    snapshot.roamd = Source::Up(Roamd {
        consignments: page(vec![waiting("a", "pending"), waiting("b", "refused")]),
        ..Roamd::default()
    });
    snapshot.billd = Source::Up(Billd {
        invoices: page(vec![
            bill("R-1", Submission::Issued),
            bill(
                "R-2",
                Submission::Rejected {
                    reason: "BR-DE-15".into(),
                },
            ),
        ]),
        ..Billd::default()
    });
    let view = today(snapshot);
    assert_eq!(view.roamd.up().unwrap().consignments.items[0].key, "b");
    assert_eq!(view.billd.up().unwrap().invoices.items[0].number, "R-2");
}

#[test]
fn the_account_and_the_reason_of_a_handover_are_finances_to_read() {
    let view = today(busy());
    let handovers = &view.billd.up().unwrap().handovers;
    assert_eq!((handovers.total, handovers.items.len()), (1, 0));
    let cancellations = &view.billd.up().unwrap().cancellations;
    assert_eq!((cancellations.total, cancellations.items.len()), (1, 0));

    let mut snapshot = busy();
    snapshot.access = OperatorAccess::new(false, true, false);
    let view = today(snapshot);
    assert_eq!(
        view.billd.up().unwrap().handovers.items[0].account,
        "PAYER-1"
    );
}

#[test]
fn a_duty_says_how_far_off_it_is_whom_it_binds_and_where_it_is_written() {
    let view = today(busy());
    assert!(!view.duties.is_empty());
    for duty in &view.duties {
        assert!((-1..=90).contains(&duty.days), "{duty:?}");
        assert!(!duty.citation.is_empty() && duty.title.de != duty.title.en);
    }
    assert!(view.duties.is_sorted_by_key(|duty| duty.days));
    assert!(today(quiet()).duties.is_empty());
}

#[test]
fn sr_054_a_daemon_that_is_down_is_named_with_since_when_and_the_rest_answers() {
    let mut snapshot = busy();
    let since = NOW - time::Duration::minutes(12);
    snapshot.billd = Source::Down {
        since,
        why: crate::fetch::Why::Status(503),
    };
    let view = today(snapshot);
    let Reading::Down { since: at, why } = &view.billd else {
        panic!("billd is down")
    };
    assert_eq!(*at, since);
    assert_eq!(
        (why.de.as_str(), why.en.as_str()),
        ("antwortet 503", "answers 503")
    );
    assert_eq!(fleet(&view).refused.total, 1);
    assert!(view.roamd.up().is_some());
}

/// What `csmsd` serves for 10 000 refusals: the newest page and the count.
fn ten_thousand_refused(older_than: u64) -> Page<Refusal> {
    let items: Vec<Refusal> = (0..older_than)
        .rev()
        .take(ROWS)
        .map(|n| tampered("CP-1", &n.to_string()))
        .collect();
    let oldest = older_than.saturating_sub(items.len() as u64);
    Page {
        total: 10_000,
        items,
        older: (oldest > 0).then_some(oldest),
    }
}

#[test]
fn sr_055_ten_thousand_refusals_are_fifty_newest_first_the_count_and_a_cursor() {
    let mut snapshot = busy();
    snapshot.csmsd = Source::Up(Csmsd {
        refused: ten_thousand_refused(10_000),
        ..Csmsd::default()
    });
    let view = today(snapshot);
    let refused = &fleet(&view).refused;
    assert_eq!((refused.total, refused.items.len()), (10_000, ROWS));
    assert_eq!(refused.items[0].position, 9_999);
    assert_eq!(refused.older, Some(9_950));
    assert!(serde_json::to_vec(&view).unwrap().len() < 150 * 1024);
}

#[test]
fn sr_095_a_cursor_is_a_number_or_nothing() {
    let read = serde_json::from_str::<Cursors>;
    assert_eq!(read(r#"{"refused":7}"#).unwrap().refused, Some(7));
    assert!(read(r#"{"refused":"7&x=1"}"#).is_err());
}

#[test]
fn sr_053_sr_057_the_answer_names_no_token_and_no_card() {
    let text = serde_json::to_string(&today(busy())).unwrap();
    for forbidden in ["Bearer", "Authorization", "id_tag"] {
        assert!(!text.contains(forbidden), "{forbidden}");
    }
}

#[test]
fn sr_098_a_head_that_went_backwards_says_so_until_somebody_acts() {
    use emob_service::witness::{Seen, Verdict};
    let seen = |daemon: &str, alarm: Option<Verdict>| Seen {
        daemon: daemon.to_owned(),
        position: 57,
        hash: "ab".repeat(32),
        at: NOW,
        key: "emob/x+00000000+AQ==".to_owned(),
        key_from_estate: false,
        last: 41,
        alarm,
    };
    let mut snapshot = quiet();
    snapshot.journals = vec![
        seen("billd", None),
        seen("csmsd", Some(Verdict::Regressed { witnessed: 57 })),
    ];
    let view = today(snapshot);
    assert!(view.journals[0].alarm.is_none() && !view.journals[0].key_from_estate);
    let alarm = view.journals[1].alarm.as_ref().unwrap();
    assert_eq!(alarm.word.de, "zurückgegangen");
    assert!(alarm.says.de.contains("bezeugt bei 57, danach bei 41"));
    assert!(alarm.says.en.contains("witnessed at 57, then seen at 41"));
}
