use super::*;

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
enum Fact {
    Added(u32),
    Removed(u32),
    Paid { amount: u32, card: Personal<String> },
}

impl Kinded for Fact {
    fn kind(&self) -> &'static str {
        match self {
            Self::Added(_) => "added",
            Self::Removed(_) => "removed",
            Self::Paid { .. } => "paid",
        }
    }
}

#[allow(clippy::needless_pass_by_value)] // the fold signature takes each fact by value
fn apply(total: &mut i64, fact: Fact) {
    match fact {
        Fact::Added(n) | Fact::Paid { amount: n, .. } => *total += i64::from(n),
        Fact::Removed(n) => *total -= i64::from(n),
    }
}

fn key() -> SigningKey {
    SigningKey::from_seed(&[3; 32], "testd")
}

fn data_key() -> Arc<DataKey> {
    Arc::new(DataKey::from_bytes(&[5; 32]))
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("emob-journal-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn signed(dir: &Path) -> Result<Store, JournalError> {
    Store::options()
        .signed(key())
        .sealed(data_key(), "testd/journal")
        .file(dir)
}

fn bytes_under(dir: &Path) -> Vec<u8> {
    let mut all = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            all.extend(bytes_under(&path));
        } else {
            all.extend(std::fs::read(&path).unwrap());
        }
    }
    all
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

#[test]
fn a_fold_over_a_memory_journal_is_the_sum_of_its_facts() {
    let mut folded = Folded::open(0_i64, Memory::new(), apply).expect("an empty journal folds");
    folded.record(&Actor::Timer, Fact::Added(7)).unwrap();
    folded.record(&Actor::Timer, Fact::Added(5)).unwrap();
    folded.record(&Actor::Timer, Fact::Removed(2)).unwrap();
    assert_eq!(*folded.state(), 10);
    assert_eq!(folded.journal().records().unwrap().len(), 3);
}

#[test]
fn a_journal_on_disk_folds_to_the_same_state_after_a_restart() {
    let dir = scratch("restart");
    {
        let mut folded = Folded::open(0_i64, signed(&dir).unwrap(), apply).unwrap();
        folded.record(&Actor::Timer, Fact::Added(41)).unwrap();
        folded.record(&Actor::Timer, Fact::Added(1)).unwrap();
    }
    let reopened = Folded::open(0_i64, signed(&dir).unwrap(), apply).unwrap();
    assert_eq!(*reopened.state(), 42, "a restart is a replay");
    // The file is factlog's: anyone can verify it without emob.
    let file = std::fs::File::open(dir.join("journal.jsonl")).unwrap();
    assert!(factlog::verify(std::io::BufReader::new(file)).is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}

// 047-journal-on-factlog/SR-122
#[test]
fn sr_122_an_edited_record_does_not_open() {
    let dir = scratch("edited");
    {
        let journal = Store::open(&dir).unwrap();
        for _ in 0..3 {
            journal
                .append("added", &Actor::Timer, "{\"Added\":10}")
                .unwrap();
        }
    }
    let path = dir.join("journal.jsonl");
    let text = std::fs::read_to_string(&path).unwrap();
    let tampered = text.replacen("\"Added\":10", "\"Added\":99", 1);
    assert_ne!(tampered, text);
    std::fs::write(&path, tampered).unwrap();
    let refused = Store::open(&dir).expect_err("a rewritten journal is not opened");
    assert!(
        matches!(refused, JournalError::Broken { .. }),
        "{refused:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// 047-journal-on-factlog/SR-122
#[test]
fn sr_122_a_cut_journal_or_a_foreign_key_does_not_open() {
    let dir = scratch("cut");
    {
        let journal = signed(&dir).unwrap();
        for n in 0..3 {
            journal
                .append("added", &Actor::Timer, &format!("{{\"Added\":{n}}}"))
                .unwrap();
        }
        assert!(
            journal
                .latest()
                .note()
                .contains(&format!("\n{}\n", journal.head().unwrap().position))
        );
    }
    let foreign = Store::options()
        .signed(SigningKey::from_seed(&[9; 32], "testd"))
        .file(&dir)
        .expect_err("another key's signatures are not trusted");
    assert!(
        matches!(
            foreign,
            JournalError::Broken { .. } | JournalError::HeadUnreadable { .. }
        ),
        "{foreign:?}"
    );
    // The last fact and its signature are cut off.
    let path = dir.join("journal.jsonl");
    let text = std::fs::read_to_string(&path).unwrap();
    let kept: Vec<&str> = text.lines().take(4).collect();
    std::fs::write(&path, format!("{}\n", kept.join("\n"))).unwrap();
    let refused = signed(&dir).expect_err("a cut journal is refused");
    assert!(
        matches!(
            refused,
            JournalError::Truncated {
                journal: 4,
                signed: 6
            }
        ),
        "{refused:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sr_100_the_actor_is_read_back_and_readable_without_the_key() {
    let dir = scratch("actor");
    let station = Actor::station("CP-1").unwrap();
    {
        let journal = signed(&dir).unwrap();
        journal.append("added", &station, "{\"Added\":1}").unwrap();
        assert_eq!(journal.records().unwrap()[0].actor, station);
    }
    let text = std::fs::read_to_string(dir.join("journal.jsonl")).unwrap();
    assert!(text.contains("\"actor\":\"station:CP-1\""), "{text}");
    assert!(!text.contains("\"Added\""), "the fact is sealed: {text}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sr_101_an_actor_is_a_closed_kind_and_a_narrow_alphabet() {
    for text in [
        "station:CP-1",
        "partner:DE*MSP",
        "operator:demo operator",
        "service:csmsd",
        "timer",
        "estate",
        "station:urn:emob:cp=1",
    ] {
        let actor: Actor = text.parse().unwrap();
        assert_eq!(actor.to_string(), text);
        let json = serde_json::to_string(&actor).unwrap();
        assert_eq!(serde_json::from_str::<Actor>(&json).unwrap(), actor);
    }
    for refused in [
        "station:",
        "user:alice",
        "operator:Bearer abc/def",
        "station:CP-1\nforged",
        "operator:\"quoted\"",
        "timer:x",
        &format!("station:{}", "x".repeat(65)),
    ] {
        assert!(refused.parse::<Actor>().is_err(), "{refused}");
    }
}

// 047-journal-on-factlog/SR-123
#[test]
fn sr_123_personal_data_reaches_the_disk_only_sealed_in_the_spool() {
    let dir = scratch("spool");
    {
        let mut folded = Folded::open(0_i64, signed(&dir).unwrap(), apply).unwrap();
        let card = Personal::new("DE-EMP-C12345678-9", "04A1B2C3D4E5F6".to_owned());
        folded
            .record(&Actor::Timer, Fact::Paid { amount: 3, card })
            .unwrap();
    }
    let disk = bytes_under(&dir);
    assert!(!contains(&disk, "04A1B2C3D4E5F6"));
    assert!(!contains(&disk, "DE-EMP-C12345678-9"));
    // Read back, the value is there.
    let journal = signed(&dir).unwrap();
    let records = journal.records().unwrap();
    let fact: Fact = serde_json::from_str(&records[0].body).unwrap();
    let Fact::Paid { card, .. } = fact else {
        panic!()
    };
    assert_eq!(card.value().map(String::as_str), Some("04A1B2C3D4E5F6"));
    let _ = std::fs::remove_dir_all(&dir);
}

// 047-journal-on-factlog/SR-124
// 047-journal-on-factlog/SR-125
#[test]
fn sr_124_sr_125_an_erased_person_is_gone_and_the_journal_still_verifies() {
    let dir = scratch("erase");
    let today = time::macros::date!(2026 - 12 - 03);
    {
        let journal = signed(&dir).unwrap();
        let mut folded = Folded::open(0_i64, journal, apply).unwrap();
        let kept = Personal::new("DE-EMP-KEPT", "KEPTUID".to_owned());
        let asked = Personal::new("DE-EMP-ASKED", "ASKEDUID".to_owned());
        let expired = Personal::new("DE-EMP-OLD", "OLDUID".to_owned())
            .until(time::macros::date!(2026 - 01 - 01));
        for card in [kept, asked, expired] {
            folded
                .record(&Actor::Timer, Fact::Paid { amount: 1, card })
                .unwrap();
        }
        let journal = folded.journal();
        let _ = journal.records().unwrap();
        assert_eq!(journal.erase("DE-EMP-ASKED", &Actor::Timer).unwrap(), 1);
        assert_eq!(journal.sweep(today, &Actor::Timer).unwrap(), 1);
        assert_eq!(
            journal.sweep(today, &Actor::Timer).unwrap(),
            0,
            "idempotent"
        );
    }
    let disk = bytes_under(&dir);
    for gone in ["ASKEDUID", "OLDUID", "DE-EMP-ASKED", "DE-EMP-OLD"] {
        assert!(!contains(&disk, gone), "{gone}");
    }
    let file = std::fs::File::open(dir.join("journal.jsonl")).unwrap();
    assert!(factlog::verify(std::io::BufReader::new(file)).is_ok());
    let text = std::fs::read_to_string(dir.join("journal.jsonl")).unwrap();
    assert_eq!(text.matches(PERSONAL_ERASED).count(), 2, "{text}");
    assert!(text.contains("\"reason\":\"retention\""));

    let folded = Folded::open(0_i64, signed(&dir).unwrap(), apply).unwrap();
    assert_eq!(*folded.state(), 3, "the rest of every fact still folds");
    let cards: Vec<Personal<String>> = folded
        .journal()
        .records()
        .unwrap()
        .iter()
        .map(|r| match serde_json::from_str::<Fact>(&r.body).unwrap() {
            Fact::Paid { card, .. } => card,
            _ => unreachable!(),
        })
        .collect();
    assert_eq!(cards[0].value().map(String::as_str), Some("KEPTUID"));
    assert!(cards[1].is_erased() && cards[2].is_erased());
    let _ = std::fs::remove_dir_all(&dir);
}

/// One erasure of a person held three times and one sweep of three expired
/// values across two people: each is one `emob.personal-erased` fact naming
/// the blinded tags (never the subject), the count and the reason.
// 047-journal-on-factlog/SR-125
#[test]
fn sr_125_an_erasure_is_journalled_with_its_blinded_tags_count_and_reason() {
    let dir = scratch("erasure-fact");
    let lapsed = time::macros::date!(2026 - 01 - 01);
    let journal = signed(&dir).unwrap();
    let mut folded = Folded::open(0_i64, journal, apply).unwrap();
    let cards = [
        Personal::new("DE-EMP-THRICE", "THRICE1".to_owned()),
        Personal::new("DE-EMP-THRICE", "THRICE2".to_owned()),
        Personal::new("DE-EMP-THRICE", "THRICE3".to_owned()),
        Personal::new("DE-EMP-OLD-A", "OLDA1".to_owned()).until(lapsed),
        Personal::new("DE-EMP-OLD-A", "OLDA2".to_owned()).until(lapsed),
        Personal::new("DE-EMP-OLD-B", "OLDB1".to_owned()).until(lapsed),
    ];
    for card in cards {
        folded
            .record(&Actor::Timer, Fact::Paid { amount: 1, card })
            .unwrap();
    }
    let journal = folded.journal();
    assert_eq!(journal.erase("DE-EMP-THRICE", &Actor::Timer).unwrap(), 3);
    assert_eq!(
        journal
            .sweep(time::macros::date!(2026 - 12 - 03), &Actor::Timer)
            .unwrap(),
        3
    );

    // The fold never sees an erasure; the file holds it, readable.
    let erasures: Vec<serde_json::Value> = std::fs::read_to_string(dir.join("journal.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|line| line["kind"] == PERSONAL_ERASED)
        .map(|line| line["json"]["body"].clone())
        .collect();
    let key = data_key();
    let tag = |subject: &str| personal::tag(&key, subject);
    let mut swept = vec![tag("DE-EMP-OLD-A"), tag("DE-EMP-OLD-B")];
    swept.sort();
    assert_eq!(
        erasures,
        vec![
            serde_json::json!({ "tags": [tag("DE-EMP-THRICE")], "refs": 3, "reason": "request" }),
            serde_json::json!({ "tags": swept, "refs": 3, "reason": "retention" }),
        ]
    );
    let disk = bytes_under(&dir);
    assert!(
        contains(&disk, &tag("DE-EMP-THRICE")),
        "readable to an auditor"
    );
    for subject in ["DE-EMP-THRICE", "DE-EMP-OLD-A", "DE-EMP-OLD-B"] {
        assert!(!contains(&disk, subject), "{subject} is named in clear");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_personal_value_debug_prints_nothing_personal() {
    let card = Personal::new("DE-EMP-1", "04A1B2".to_owned());
    assert_eq!(format!("{card:?}"), "Personal(…)");
}

#[test]
fn a_cold_cut_opens_only_when_complete() {
    let journal = Memory::new();
    journal
        .append("added", &Actor::Timer, "{\"Added\":1}")
        .unwrap();
    let dir = scratch("cold");
    let copy = Store::open(&dir).unwrap();
    copy.append("added", &Actor::Timer, "{\"Added\":1}")
        .unwrap();
    drop(copy);
    let bytes = std::fs::read(dir.join("journal.jsonl")).unwrap();
    assert_eq!(
        Store::from_cold_cut(&bytes)
            .unwrap()
            .records()
            .unwrap()
            .len(),
        1
    );
    assert!(Store::from_cold_cut(&bytes[..bytes.len() - 1]).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

// 047-journal-on-factlog/SR-120
#[test]
fn sr_120_a_writer_taken_over_on_a_shared_store_is_deposed_and_told() {
    let dir = scratch("object");
    let location = Location::parse(&format!("file://{}", dir.display())).of("csmsd");
    let told = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let first = {
        let told = Arc::clone(&told);
        Store::options()
            .signed(key())
            .sealed(data_key(), "testd/journal")
            .on_deposed(Arc::new(move || {
                told.store(true, std::sync::atomic::Ordering::SeqCst);
            }))
            .at(&location)
            .unwrap()
    };
    let card = Personal::new("DE-EMP-1", "04A1B2".to_owned());
    let paid = serde_json::to_string(&Fact::Paid { amount: 2, card }).unwrap();
    first.append("paid", &Actor::Timer, &paid).unwrap();

    // Another instance opens the same journal: it claims the next segment.
    let second = Store::options()
        .signed(key())
        .sealed(data_key(), "testd/journal")
        .at(&location)
        .unwrap();
    let records = second.records().unwrap();
    assert_eq!(records.len(), 1, "nothing acknowledged is lost");
    let Fact::Paid { card, .. } = serde_json::from_str(&records[0].body).unwrap() else {
        panic!()
    };
    assert_eq!(
        card.value().map(String::as_str),
        Some("04A1B2"),
        "the spool is shared too"
    );

    let refused = first
        .append("added", &Actor::Timer, "{\"Added\":1}")
        .expect_err("the old writer may no longer write");
    assert!(
        matches!(refused, JournalError::Deposed { .. }),
        "{refused:?}"
    );
    assert!(told.load(std::sync::atomic::Ordering::SeqCst));
    second
        .append("added", &Actor::Timer, "{\"Added\":1}")
        .unwrap();
    assert_eq!(second.records().unwrap().len(), 2);
    let _ = std::fs::remove_dir_all(&dir);
}

// 047-journal-on-factlog/SR-126
#[tokio::test]
async fn sr_126_a_fresh_lease_keeps_another_instance_standing_by() {
    let dir = scratch("lease");
    let location = Location::parse(&format!("file://{}", dir.display())).of("csmsd");
    let writer = Lease::of(&location, "a").unwrap().unwrap();
    let standby = Lease::of(&location, "b")
        .unwrap()
        .unwrap()
        .lasting(std::time::Duration::from_secs(15));
    let now = time::OffsetDateTime::now_utc();
    assert!(!standby.held_by_another(now).await, "nobody holds it yet");
    writer.renew(now).await.unwrap();
    assert!(standby.held_by_another(now).await);
    assert!(
        !writer.held_by_another(now).await,
        "its own lease does not hold it back"
    );
    let later = now + time::Duration::seconds(16);
    assert!(
        !standby.held_by_another(later).await,
        "a stale lease is taken over"
    );
    assert!(!Location::Directory(dir.clone()).is_shared());
    let _ = std::fs::remove_dir_all(&dir);
}

// 047-journal-on-factlog/SR-124
#[test]
fn sr_124_a_daemon_running_past_midnight_sweeps_before_the_days_first_append() {
    let dir = scratch("daily");
    let mut folded = Folded::open(0_i64, signed(&dir).unwrap(), apply).unwrap();
    let today = time::OffsetDateTime::now_utc().date();
    let yesterday = today.previous_day().unwrap();
    let card = Personal::new("DE-EMP-LATE", "LATEUID".to_owned()).until(yesterday);
    folded
        .record(&Actor::Timer, Fact::Paid { amount: 1, card })
        .unwrap();
    let first_card = |folded: &Folded<i64, Fact, Store>| {
        let record = folded.journal().records().unwrap().remove(0);
        match serde_json::from_str::<Fact>(&record.body).unwrap() {
            Fact::Paid { card, .. } => card,
            _ => unreachable!(),
        }
    };
    assert!(!first_card(&folded).is_erased(), "today was swept at open");

    folded.swept = yesterday; // the clock passed midnight
    folded.record(&Actor::Timer, Fact::Added(1)).unwrap();
    assert!(first_card(&folded).is_erased());
    assert_eq!(folded.swept, today);
    let _ = std::fs::remove_dir_all(&dir);
}

// A value kept for the journal's retention is spooled like one with its own
// date: its record holds a reference, so an erasure and the sweep reach it.
#[test]
fn a_value_under_the_journals_retention_is_spooled_and_can_be_erased() {
    let dir = scratch("retained-erase");
    let retained = || {
        Store::options()
            .signed(key())
            .sealed(data_key(), "testd/journal")
            .retained(8)
            .file(&dir)
            .unwrap()
    };
    {
        let mut folded = Folded::open(0_i64, retained(), apply).unwrap();
        let card = Personal::new("DE-EMP-RETAINED", "RETAINEDUID".to_owned());
        folded
            .record(&Actor::Timer, Fact::Paid { amount: 1, card })
            .unwrap();
        let journal = folded.journal();
        let records = journal.records().unwrap();
        assert!(records[0].body.contains("RETAINEDUID"));
        assert_eq!(journal.erase("DE-EMP-RETAINED", &Actor::Timer).unwrap(), 1);
    }
    let records = retained().records().unwrap();
    assert!(
        !records[0].body.contains("RETAINEDUID"),
        "{}",
        records[0].body
    );
    let _ = std::fs::remove_dir_all(&dir);
}
