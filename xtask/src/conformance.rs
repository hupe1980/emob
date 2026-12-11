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
//! The guard refuses a marker that names no test case in
//! `xtask/oca/ocpp-1.6-csms.tsv` (the OCA's list, copied unchanged) and keeps the
//! table in `site/content/docs/ocpp-conformance.md` equal to what the markers
//! say. `cargo xtask check-conformance --write` rewrites the table.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, bail};

const LIST: &str = "xtask/oca/ocpp-1.6-csms.tsv";
const PAGE: &str = "site/content/docs/ocpp-conformance.md";
const BEGIN: &str = "<!-- oca:begin -->";
const END: &str = "<!-- oca:end -->";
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
                "{relative}:{} names {id}, which is not in {LIST}",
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

pub fn check_conformance(root: &Path, write: bool) -> Result<()> {
    let list =
        std::fs::read_to_string(root.join(LIST)).with_context(|| format!("reading {LIST}"))?;
    let cases: Vec<(&str, &str)> = list
        .lines()
        .filter(|line| !line.starts_with('#') && !line.is_empty())
        .filter_map(|line| line.split_once('\t'))
        .collect();

    let mut exercised: BTreeMap<String, Vec<Exercised>> = BTreeMap::new();
    let mut problems = Vec::new();
    for file in super::rust_sources(root)? {
        let text = std::fs::read_to_string(&file)?;
        let relative = file
            .strip_prefix(root)
            .unwrap_or(&file)
            .display()
            .to_string();
        scan(&relative, &text, &cases, &mut exercised, &mut problems);
    }
    if !problems.is_empty() {
        for problem in &problems {
            eprintln!("❌ {problem}");
        }
        bail!("{} OCA marker(s) name nothing", problems.len());
    }

    let mut table = format!(
        "{} of the {} OCPP 1.6 Central System test cases.\n\n\
         | OCA test case | Title | emob test |\n|---|---|---|\n",
        exercised.len(),
        cases.len()
    );
    for (id, title) in &cases {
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

    let path = root.join(PAGE);
    let page = std::fs::read_to_string(&path).with_context(|| format!("reading {PAGE}"))?;
    let (Some(start), Some(end)) = (page.find(BEGIN), page.find(END)) else {
        bail!("{PAGE} has no {BEGIN} … {END} block");
    };
    let current = &page[start + BEGIN.len()..end];
    let wanted = format!("\n{table}");
    if current == wanted {
        println!(
            "🧪 check-conformance: {} of {} OCPP 1.6 CSMS test cases exercised, the table current",
            exercised.len(),
            cases.len()
        );
        return Ok(());
    }
    if write {
        let updated = format!("{}{BEGIN}{wanted}{}", &page[..start], &page[end..]);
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
                format!("t.rs:4 names TC_999_CSMS, which is not in {LIST}"),
                "t.rs:7 marks TC_001_CSMS above no test".to_owned(),
            ]
        );
    }
}
