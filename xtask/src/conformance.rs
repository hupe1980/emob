//! `check-conformance`: the OCA test cases emob's own tests exercise.
//!
//! A test that exercises the Central System behaviour an Open Charge Alliance
//! test case describes carries a marker on the line above its attribute:
//!
//! ```text
//! // OCA TC_088_CSMS
//! #[tokio::test]
//! async fn a_station_offering_several_versions_speaks_its_own() { … }
//! ```
//!
//! The guard refuses a marker that names no test case in the OCA's lists, copied
//! unchanged under `xtask/oca/` (OCPP 1.6 and 2.0.1), and keeps one table per list
//! in `site/content/docs/ocpp-conformance.md` equal to what the markers say.
//! `cargo xtask check-conformance --write` rewrites the tables.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, bail};

/// One OCA list: where it is, what it is called, and where its table goes.
struct List {
    path: &'static str,
    name: &'static str,
    begin: &'static str,
    end: &'static str,
}

const LISTS: [List; 2] = [
    List {
        path: "xtask/oca/ocpp-1.6-csms.tsv",
        name: "OCPP 1.6 Central System",
        begin: "<!-- oca-1.6:begin -->",
        end: "<!-- oca-1.6:end -->",
    },
    List {
        path: "xtask/oca/ocpp-2.0.1-csms.tsv",
        name: "OCPP 2.0.1 CSMS",
        begin: "<!-- oca-2.0.1:begin -->",
        end: "<!-- oca-2.0.1:end -->",
    },
];
const PAGE: &str = "site/content/docs/ocpp-conformance.md";
const MARKER: &str = "// OCA ";

/// One test that exercises a test case: its file, relative to the root, and name.
struct Exercised {
    file: String,
    test: String,
}

/// Collects the markers in one file: a test per known ID, a problem otherwise.
fn scan(
    relative: &str,
    text: &str,
    cases: &[(&str, &str)],
    exercised: &mut BTreeMap<String, Vec<Exercised>>,
    problems: &mut Vec<String>,
) {
    let lines: Vec<&str> = text.lines().collect();
    for (at, line) in lines.iter().enumerate() {
        let Some(id) = line.trim().strip_prefix(MARKER) else {
            continue;
        };
        let id = id.trim();
        if !cases.iter().any(|(known, _)| *known == id) {
            problems.push(format!(
                "{relative}:{} names {id}, which no OCA list under xtask/oca/ holds",
                at + 1
            ));
            continue;
        }
        let test = lines[at + 1..]
            .iter()
            .take(4)
            .find_map(|l| l.trim().split("fn ").nth(1))
            .and_then(|rest| rest.split('(').next());
        match test {
            Some(test) => exercised.entry(id.to_owned()).or_default().push(Exercised {
                file: relative.to_owned(),
                test: test.to_owned(),
            }),
            None => problems.push(format!("{relative}:{} marks {id} above no test", at + 1)),
        }
    }
}

/// The table for one list.
fn table(
    name: &str,
    cases: &[(&str, &str)],
    exercised: &BTreeMap<String, Vec<Exercised>>,
) -> String {
    let count = cases
        .iter()
        .filter(|(id, _)| exercised.contains_key(*id))
        .count();
    let mut table = format!(
        "{count} of the {} {name} test cases.\n\n\
         | OCA test case | Title | emob test |\n|---|---|---|\n",
        cases.len()
    );
    for (id, title) in cases {
        if let Some(tests) = exercised.get(*id) {
            let tests: Vec<String> = tests
                .iter()
                .map(|t| {
                    format!(
                        "[`{}`](https://github.com/hupe1980/emob/blob/main/{})",
                        t.test, t.file
                    )
                })
                .collect();
            table.push_str(&format!("| `{id}` | {title} | {} |\n", tests.join("<br>")));
        }
    }
    table
}

pub fn check_conformance(root: &Path, write: bool) -> Result<()> {
    let mut texts = Vec::new();
    for list in &LISTS {
        texts.push(
            std::fs::read_to_string(root.join(list.path))
                .with_context(|| format!("reading {}", list.path))?,
        );
    }
    let lists: Vec<Vec<(&str, &str)>> = texts
        .iter()
        .map(|text| {
            text.lines()
                .filter(|line| !line.starts_with('#') && !line.is_empty())
                .filter_map(|line| line.split_once('\t'))
                .collect()
        })
        .collect();
    let every: Vec<(&str, &str)> = lists.iter().flatten().copied().collect();

    let mut exercised: BTreeMap<String, Vec<Exercised>> = BTreeMap::new();
    let mut problems = Vec::new();
    for file in super::rust_sources(root)? {
        let text = std::fs::read_to_string(&file)?;
        let relative = file
            .strip_prefix(root)
            .unwrap_or(&file)
            .display()
            .to_string();
        scan(&relative, &text, &every, &mut exercised, &mut problems);
    }
    if !problems.is_empty() {
        for problem in &problems {
            eprintln!("❌ {problem}");
        }
        bail!("{} OCA marker(s) name nothing", problems.len());
    }

    let path = root.join(PAGE);
    let page = std::fs::read_to_string(&path).with_context(|| format!("reading {PAGE}"))?;
    let mut updated = page.clone();
    let mut summary = Vec::new();
    for (list, cases) in LISTS.iter().zip(&lists) {
        let (Some(start), Some(end)) = (updated.find(list.begin), updated.find(list.end)) else {
            bail!("{PAGE} has no {} … {} block", list.begin, list.end);
        };
        let wanted = format!("\n{}", table(list.name, cases, &exercised));
        updated = format!(
            "{}{}{wanted}{}",
            &updated[..start],
            list.begin,
            &updated[end..]
        );
        summary.push(format!(
            "{} of {} {}",
            cases
                .iter()
                .filter(|(id, _)| exercised.contains_key(*id))
                .count(),
            cases.len(),
            list.name
        ));
    }
    if updated == page {
        println!(
            "🧪 check-conformance: {}; the tables current",
            summary.join(", ")
        );
        return Ok(());
    }
    if write {
        std::fs::write(&path, updated)?;
        println!("🧪 check-conformance: {PAGE} rewritten");
        return Ok(());
    }
    bail!("{PAGE} is not what the markers say: run `cargo xtask check-conformance --write`")
}

#[cfg(test)]
mod tests {
    use super::*;

    const CASES: &[(&str, &str)] = &[("TC_001_CSMS", "Cold Boot Charge Point")];

    // 059-ocpp-conformance/SR-422
    #[test]
    fn a_marker_counts_only_a_known_case_above_a_test() {
        let text = format!(
            "{MARKER}TC_001_CSMS\n#[test]\nfn boots() {{}}\n\
             {MARKER}TC_999_CSMS\n#[test]\nfn invented() {{}}\n\
             {MARKER}TC_001_CSMS\nconst X: u8 = 1;\n"
        );
        let mut exercised = BTreeMap::new();
        let mut problems = Vec::new();
        scan("t.rs", &text, CASES, &mut exercised, &mut problems);

        let tests: Vec<&str> = exercised["TC_001_CSMS"]
            .iter()
            .map(|t| t.test.as_str())
            .collect();
        assert_eq!(tests, ["boots"]);
        assert_eq!(
            problems,
            [
                "t.rs:4 names TC_999_CSMS, which no OCA list under xtask/oca/ holds".to_owned(),
                "t.rs:7 marks TC_001_CSMS above no test".to_owned(),
            ]
        );
    }
}
