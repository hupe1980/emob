//! `emob accounts import`: an unbalanced file writes nothing (SR-425).

use std::process::Command;

fn import(total: &str, csv: &str) -> (Option<i32>, String, String) {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("emob-import-{}-{n}.csv", std::process::id()));
    std::fs::write(&path, csv).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_emob"))
        .args(["accounts", "import", "--id", "emob-2026-12"])
        .args(["--on", "2026-12-31", "--total", total])
        .arg(&path)
        .output()
        .unwrap();
    let _ = std::fs::remove_file(&path);
    (
        output.status.code(),
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

const ITEMS: &str = "account,key,contract,due,amount,text\n\
    ACC-1,R-1,emob:agreement/AG-1,2026-11-15,25.00,Laden Oktober\n\
    ACC-1,R-2,emob:agreement/AG-1,2026-12-15,10.00,Laden November\n\
    ACC-2,R-9,,2026-12-01,-5.00,Guthaben\n";

#[test]
fn a_balanced_file_is_the_import_body() {
    let (code, out, err) = import("30.00", ITEMS);
    assert_eq!(code, Some(0), "{err}");
    let body: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(body["id"], "emob-2026-12");
    assert_eq!(body["on"], "2026-12-31");
    assert_eq!(body["total"], "30.00");
    assert_eq!(body["accounts"].as_array().unwrap().len(), 2);
    assert_eq!(body["accounts"][0]["balance"], "35.00");
    assert_eq!(
        body["accounts"][0]["items"][0],
        serde_json::json!({
            "key": "R-1", "contract": "emob:agreement/AG-1",
            "due": "2026-11-15", "amount": "25.00", "text": "Laden Oktober",
        })
    );
}

#[test]
fn an_unbalanced_file_writes_nothing() {
    let (code, out, err) = import("30.01", ITEMS);
    assert_eq!(code, Some(65));
    assert!(out.is_empty(), "nothing is written: {out}");
    assert!(
        err.contains("sum to 30.00") && err.contains("30.01"),
        "{err}"
    );
}

#[test]
fn a_foreign_contract_and_another_currency_write_nothing() {
    let foreign = ITEMS.replace("emob:agreement/AG-1,2026-11-15", "telco:line/7,2026-11-15");
    let (code, out, err) = import("30.00", &foreign);
    assert_eq!(code, Some(65));
    assert!(out.is_empty());
    assert!(
        err.contains("line 2") && err.contains("telco:line/7"),
        "{err}"
    );

    let francs = ITEMS.replace("-5.00,", "-5.00 CHF,");
    let (code, out, err) = import("30.00", &francs);
    assert_eq!(code, Some(65));
    assert!(out.is_empty());
    assert!(err.contains("line 4") && err.contains("CHF"), "{err}");

    let (code, out, err) = import("30.00 USD", ITEMS);
    assert_eq!(code, Some(65));
    assert!(out.is_empty());
    assert!(err.contains("--total") && err.contains("USD"), "{err}");
}

#[test]
fn a_missing_argument_is_usage() {
    let output = Command::new(env!("CARGO_BIN_EXE_emob"))
        .args(["accounts", "import", "--id", "x"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(64));
    assert!(output.stdout.is_empty());
}
