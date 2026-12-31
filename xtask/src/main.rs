//! Workspace guards, and the estate tools ([`tools`]).
//!
//! A guard checks what no compiler or lint sees: a count in a document, a citation
//! without a source, an API the prose names and the code does not have.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

mod account_system;
mod actions;
use actions::check_actions;

mod check;
mod check_feed;
mod conformance;
mod demo;
mod lint_ui;
mod qr;
mod recovery;
mod subscribers;
mod tools;
mod witness;

fn main() -> Result<std::process::ExitCode> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(feature = "local-idp")]
    if args.first().map(String::as_str) == Some("idp") {
        return idp(&args[1..]);
    }
    if let Some((command, rest)) = args.split_first()
        && let Some(code) = tools::run(command, rest)
    {
        return Ok(code);
    }
    guards()?;
    Ok(std::process::ExitCode::SUCCESS)
}

#[cfg(feature = "local-idp")]
const IDP_USAGE: &str = "usage: cargo xtask idp [--listen 127.0.0.1:<port>] [--person <sub>:<Name>:<roles>]… \
    [--agent <client id>]… [--portal <origin>] [--desk <origin>] [--tokens]\n\
    roles: read, write, finance, privacy, comma-separated; none for a customer";

/// `cargo xtask idp`: the local identity provider on its own, for `just dev`
/// and for a test kit that is not Rust.
///
/// Prints the `[portal.sign_in]` and `[staff]` sections and the client secrets,
/// then serves until killed. `--portal` and `--desk` are told when a session
/// ends. `--tokens` adds an access token per member of staff and agent, good
/// for a day, for calls no browser makes. An address that is not loopback is
/// refused.
#[cfg(feature = "local-idp")]
fn idp(args: &[String]) -> Result<std::process::ExitCode> {
    use emob_service::idp::{DESK_SECRET_ENV, Options, Person, SECRET_ENV, start};
    const ROLES: [&str; 4] = ["read", "write", "finance", "privacy"];
    let mut options = Options::local(emob_service::system_clock());
    let (mut portal, mut desk, mut tokens) = (None, None, false);
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        if flag == "--tokens" {
            tokens = true;
            continue;
        }
        let value = args.next().context(IDP_USAGE)?;
        match flag.as_str() {
            "--listen" => options.listen = value.parse().context("--listen")?,
            "--person" => {
                let mut parts = value.splitn(3, ':');
                let (Some(sub), Some(name)) = (parts.next(), parts.next()) else {
                    bail!(IDP_USAGE);
                };
                let roles = parts.next().unwrap_or_default().split(',');
                let roles = roles
                    .filter(|role| !role.is_empty())
                    .map(|role| ROLES.into_iter().find(|known| *known == role))
                    .collect::<Option<Vec<_>>>()
                    .context(IDP_USAGE)?;
                options.people.push(Person::new(sub, name, &roles));
            }
            "--agent" => options.agents.push(value.clone()),
            "--portal" => portal = Some(format!("{value}/customer/backchannel-logout")),
            "--desk" => desk = Some(format!("{value}/backchannel-logout")),
            _ => bail!(IDP_USAGE),
        }
    }
    if options.people.is_empty() {
        options.people = vec![
            Person::new("mika", "Mika", &[]),
            Person::new("ada", "Ada Muster", &ROLES),
            Person::new("ben", "Ben Beispiel", &["read"]),
        ];
    }
    let (staff, agents) = (options.people.clone(), options.agents.clone());
    tokio::runtime::Runtime::new()?.block_on(async {
        let idp = start(options).await?;
        idp.behave(|b| (b.backchannel, b.desk_backchannel) = (portal, desk));
        println!("{}{}", idp.section(), idp.staff_section());
        for name in [SECRET_ENV, DESK_SECRET_ENV] {
            println!("{name}={}", idp.client_secret());
        }
        if tokens {
            idp.behave(|b| b.access_seconds = 86_400);
            for person in staff.iter().filter(|person| !person.roles.is_empty()) {
                let token = idp.staff_token(&person.sub, &person.roles);
                println!("token:{}={token}", person.sub);
            }
            for agent in &agents {
                println!("token:{agent}={}", idp.agent_token(agent));
            }
            idp.behave(|b| {
                b.access_seconds = emob_service::idp::Behaviour::default().access_seconds
            });
        }
        std::future::pending::<()>().await;
        Ok(std::process::ExitCode::SUCCESS)
    })
}

/// The workspace guards: `cargo xtask check-all` and each check on its own.
fn guards() -> Result<()> {
    let root = workspace_root()?;
    match std::env::args().nth(1).as_deref() {
        Some("no-floats") => no_floats(&root),
        Some("check-citations") => check_citations(&root),
        Some("check-manifests") => check_manifests(&root),
        Some("check-graph") => check_graph(&root),
        Some("check-tree") => check_tree(&root),
        Some("check-wire") => check_wire(&root),
        Some("check-prose") => check_prose(&root),
        Some("check-concepts") => check_concepts(&root),
        Some("check-reach") => check_reach(&root),
        Some("check-api") => check_api(&root),
        Some("check-constructors") => check_constructors(&root),
        Some("check-actions") => check_actions(&root),
        Some("check-docs") => check_docs(&root),
        Some("check-edge") => check_edge(&root),
        Some("check-words") => check_words(&root),
        Some("lint-ui") => lint_ui::lint_ui(&root),
        Some("check-conformance") => conformance::check_conformance(
            &root,
            std::env::args().nth(2).as_deref() == Some("--write"),
        ),
        Some("check-all") => {
            no_floats(&root)?;
            check_actions(&root)?;
            check_citations(&root)?;
            check_manifests(&root)?;
            check_wire(&root)?;
            check_prose(&root)?;
            check_concepts(&root)?;
            check_reach(&root)?;
            check_api(&root)?;
            check_constructors(&root)?;
            check_docs(&root)?;
            check_edge(&root)?;
            check_words(&root)?;
            conformance::check_conformance(&root, false)?;
            lint_ui::lint_ui(&root)?;
            check_tree(&root)?;
            check_graph(&root)
        }
        Some("help" | "--help" | "-h") | None => {
            print_help();
            Ok(())
        }
        Some(other) => {
            print_help();
            bail!("unknown task: {other}")
        }
    }
}

fn print_help() {
    println!(
        "\
cargo xtask <task>

  no-floats         no f32/f64 anywhere in the workspace: every quantity here
                    either is money or becomes money, and a binary float
                    cannot represent 0.10
  check-docs        every /v1/… route a public document names is served by a
                    daemon's router, and every emob release a document names
                    has a git tag — the 404 and the release that never existed
                    were the two findings spec 012 started from
  check-edge        no code outside `roamd` names an OCPI version: a partner's
                    version is translated at the edge and nowhere else
  check-words       only the changelog still names the deleted ledger and the
                    customer sign-in that preceded the identity provider
  check-conformance every `// OCA TC_…_CSMS` marker above a test names an Open
                    Charge Alliance test case, and the site's conformance
                    table is what the markers say (`--write` rewrites it)
  check-citations   every regulatory citation in the code *and the docs* names a
                    document that concepts/REFERENCES.md actually indexes
  check-manifests   every publishable crate can be packaged *and accepted*: the
                    files its manifest promises exist, and its keywords and
                    categories are within what the registry takes
  check-graph       no domain crate has a clock, a socket or a database in its
                    dependency graph — the half of `just purity` that greps
                    cannot see, because a dependency is not our source
  check-wire        every date, time and instant in a serialisable type names
                    the spelling it crosses the wire in: `time`'s own derived
                    form is a nine-element array a partner cannot read
  check-prose       no string a user reads carries a lost line continuation:
                    a run of spaces inside a literal is a `\\` somebody
                    dropped, and the sentence reaches an operator with a hole
                    in it
  check-concepts    every count the documentation states about itself is the
                    count something holds: the decision log's own total, the
                    numbered list of rules concepts/README.md says how many of
                    there are, the size of the test suite four documents open
                    by quoting, and the per-crate column beside the suite total —
                    because a guard on a sum is not a guard on its terms. Also
                    that every Markdown table row has its header's columns:
                    a surplus cell is dropped and a missing one is blanked,
                    silently, so a sentence moves rows and disappears
  check-reach       every public function in a crate's source is named
                    somewhere other than its own definition: `pub` tells the
                    compiler a downstream may call it, and in this workspace
                    the downstream is this workspace — a rule with no caller
                    is a rule that is not enforced
  check-api         the mirror of check-reach: every API this workspace's
                    published prose names is one it has. A removed function
                    leaves a documentation page that still teaches it, and no
                    compiler reads a Markdown file
  check-constructors
                    no type with a fallible `new` derives `Deserialize`: a
                    constructor that states a rule has to be the door the wire
                    comes through, or the rule is enforced everywhere except
                    where the values arrive from
  check-actions     every `uses:` in a workflow names a commit SHA, every
                    `FROM` in the Dockerfile a digest, and every workflow
                    declares its token `permissions:` — a tag is a pointer its
                    owner can move under a release
  lint-ui           the stack design in emob's own pages: no raw colour, raw
                    duration or font size off the ramp in a stylesheet (the
                    copied stack.css aside), no inline style, and no aria-label
                    that is a literal rather than a word from the catalogue
  check-tree        what is linked into a release: no `rsa`, no `openidconnect`,
                    `ring` in tests only, and `portald` without its local
                    identity provider, also in the image
  check-all         all of the above
"
    );
    print!("\n{}", tools::USAGE);
}

/// Every count `concepts/` states about itself is the count it holds: the number of
/// decisions, their numbering, the rules, the size of the calendar and of the test suite,
/// and the shape of every table.
///
/// `concepts/` is **gitignored**, so a clone, and CI, does not have it. What reads it is
/// skipped there and **named** in the summary line; the test counts across the tracked
/// documents and the tables are always checked.
fn check_concepts(root: &Path) -> Result<()> {
    let concepts = root.join("concepts");
    let internal = concepts.is_dir();

    let mut problems: Vec<String> = Vec::new();
    let mut decisions_held = 0;
    let mut rules_held = 0;

    if internal {
        // ── The decision log ────────────────────────────────────────────────────
        let decisions = std::fs::read_to_string(concepts.join("DECISIONS.md"))
            .context("reading concepts/DECISIONS.md")?;
        let numbers = decision_numbers(&decisions);
        if numbers.is_empty() {
            bail!("concepts/DECISIONS.md holds no `**D<n> — …**` entries at all");
        }
        let held = numbers.len();
        match stated_count(&decisions) {
            Some(stated) if stated == held => {}
            Some(stated) => problems.push(format!(
                "concepts/DECISIONS.md opens by claiming {stated} entries and holds {held}"
            )),
            None => problems.push(
                "concepts/DECISIONS.md does not open with a spelled-out count of its entries"
                    .to_owned(),
            ),
        }
        // `D` numbers are cited, so a repeat is two entries answering to one citation and
        // a gap is a citation with nothing behind it. The order in the file is not
        // checked: the log is grouped by topic.
        let mut sorted = numbers.clone();
        sorted.sort_unstable();
        for pair in sorted.windows(2) {
            if pair[1] == pair[0] {
                problems.push(format!(
                    "concepts/DECISIONS.md records D{} twice: two entries answer to one citation",
                    pair[0]
                ));
            } else if pair[1] != pair[0] + 1 {
                problems.push(format!(
                    "concepts/DECISIONS.md has no D{}..=D{}: a `D` number is a stable identifier \
                 and a gap is a citation with nothing behind it",
                    pair[0] + 1,
                    pair[1] - 1
                ));
            }
        }
        if sorted.first() != Some(&1) {
            problems.push(format!(
                "concepts/DECISIONS.md starts at D{:?} rather than D1",
                sorted.first()
            ));
        }

        // ── The rules the design keeps re-learning ──────────────────────────────
        let readme = std::fs::read_to_string(concepts.join("README.md"))
            .context("reading concepts/README.md")?;
        let (heading, items) = numbered_rules(&readme);
        match (heading, items.len()) {
            (Some(stated), held) if stated == held => {}
            (Some(stated), held) => problems.push(format!(
                "concepts/README.md heads {stated} rules and lists {held}"
            )),
            (None, _) => problems
                .push("concepts/README.md has no '## <spelled-out> rules …' heading".to_owned()),
        }
        for (index, number) in items.iter().enumerate() {
            let expected = index + 1;
            if *number != expected {
                problems.push(format!(
                    "concepts/README.md's rule list reaches {number} where {expected} was due: a \
                 reader counting down the list finds a different rule than a reference to it does"
                ));
            }
        }
        decisions_held = held;
        rules_held = items.len();
    }

    // ── The tables, which lose content without failing anything ─────────────
    let tables = check_table_shapes(root, &mut problems)?;

    // ── The suite every document opens by counting ──────────────────────────
    let suite = check_test_count(root, &mut problems, internal)?;

    // ── …and the calendar, which is the same drift one document further in ──
    let duties = check_duty_count(root, &mut problems, internal)?;

    // ── …and the five numbers on the landing page, which is further out still
    check_site_stats(root, &mut problems, duties, suite)?;

    if !problems.is_empty() {
        for problem in &problems {
            eprintln!("❌ {problem}");
        }
        bail!(
            "{} claim{} the documents do not hold",
            problems.len(),
            if problems.len() == 1 { "" } else { "s" }
        );
    }

    if internal {
        println!(
            "✅ check-concepts: {decisions_held} decisions, {rules_held} rules, {suite} tests, \
             {duties} duties, {tables} tables, each the number stated"
        );
    } else {
        // Named rather than silent, so a skipped half does not read as a pass.
        println!(
            "✅ check-concepts: {suite} tests, {tables} tables, each \
             the number stated (concepts/ is absent, so the decision log, the rule list and the \
             per-crate column were not read)"
        );
    }
    Ok(())
}

/// The landing page's headline numbers, against the things that produced them.
///
/// It states them in **TOML** (`stat_tests = "662"`), which [`check_concepts`] does not
/// read. `stat_floats` is [`no_floats`]' answer and `stat_curves` a fact about the `ocmf`
/// crate; neither is checked here.
fn check_site_stats(
    root: &Path,
    problems: &mut Vec<String>,
    duties: usize,
    tests: usize,
) -> Result<()> {
    let path = root.join("site/config.toml");
    let config = std::fs::read_to_string(&path).context("reading site/config.toml")?;

    // One entry per publishable crate, which is what the landing page counts.
    let crates = std::fs::read_dir(root.join("crates"))
        .context("reading crates/")?
        .filter_map(std::result::Result::ok)
        .filter(|entry| entry.path().join("Cargo.toml").is_file())
        .count();

    // Every page's `description` is its meta description and its on-page lead paragraph;
    // a search engine truncates one past [`SERP_DESCRIPTION_LIMIT`].
    for entry in std::fs::read_dir(root.join("site/content"))?
        .chain(std::fs::read_dir(root.join("site/content/docs"))?)
    {
        let path = entry?.path();
        if path.extension().is_none_or(|ext| ext != "md") {
            continue;
        }
        let text = std::fs::read_to_string(&path)?;
        let Some(description) = front_matter_description(&text) else {
            problems.push(format!(
                "{} states no description, so it inherits the site's and shares a snippet with \
                 every other page",
                path.strip_prefix(root).unwrap_or(&path).display()
            ));
            continue;
        };
        if description.chars().count() > SERP_DESCRIPTION_LIMIT {
            problems.push(format!(
                "{} has a {}-character description: a search engine shows about {}",
                path.strip_prefix(root).unwrap_or(&path).display(),
                description.chars().count(),
                SERP_DESCRIPTION_LIMIT
            ));
        }
    }

    for (key, held) in [
        ("stat_obligations", duties),
        ("stat_tests", tests),
        ("stat_crates", crates),
    ] {
        match stated_stat(&config, key) {
            Some(stated) if stated == held => {}
            Some(stated) => problems.push(format!(
                "site/config.toml states {key} = \"{stated}\" and the workspace holds {held}: it \
                 is the first number a visitor reads"
            )),
            None => problems.push(format!("site/config.toml states no {key}")),
        }
    }
    Ok(())
}

/// What a search engine shows of a meta description before it truncates: about 155
/// characters on a phone, a little more on a desktop.
const SERP_DESCRIPTION_LIMIT: usize = 160;

/// The `description = "…"` of a page's TOML front matter, and not one in its body.
fn front_matter_description(page: &str) -> Option<String> {
    let body = page.strip_prefix("+++\n")?;
    let (front, _) = body.split_once("\n+++")?;
    front.lines().find_map(|line| {
        line.trim()
            .strip_prefix("description")?
            .trim_start()
            .strip_prefix('=')
            .map(|rest| rest.trim().trim_matches('"').to_owned())
    })
}

/// The value of a `stat_* = "<n>"` line in the site configuration.
fn stated_stat(config: &str, key: &str) -> Option<usize> {
    config.lines().find_map(|line| {
        let rest = line.trim().strip_prefix(key)?;
        rest.trim_start()
            .strip_prefix('=')?
            .trim()
            .trim_matches('"')
            .parse()
            .ok()
    })
}

/// The obligation calendar's size, against the figure `COMPLIANCE.md` and the other
/// documents state.
///
/// Counted off the source, so that this text check does not depend on the crate it
/// audits.
fn check_duty_count(root: &Path, problems: &mut Vec<String>, internal: bool) -> Result<usize> {
    let calendar = std::fs::read_to_string(root.join("crates/emob-core/src/obligation.rs"))
        .context("reading crates/emob-core/src/obligation.rs")?;
    // Sliced to the `CALENDAR` literal: the test module builds an `Obligation` of its
    // own.
    let Some(from) = calendar.find("pub const CALENDAR:") else {
        bail!("crates/emob-core/src/obligation.rs declares no `pub const CALENDAR`");
    };
    let body = &calendar[from..];
    let end = body.find("\n];").unwrap_or(body.len());
    let held = body[..end]
        .lines()
        .filter(|line| line.trim_start().starts_with("id: ObligationId::"))
        .count();
    if held == 0 {
        bail!("crates/emob-core/src/obligation.rs holds no `id: ObligationId::…` calendar entries");
    }

    // The figure is written **bold**, in prose and in Rust doc comments. The second sweep
    // reads the ones that are not.
    let mut sources = prose_sources(root)?;
    sources.extend(rust_sources(root)?);
    for file in sources {
        // This file states the wrong figures on purpose: they are the examples
        // in the guard's own explanation of what it is for.
        if file.ends_with("xtask/src/main.rs") {
            continue;
        }
        let text = std::fs::read_to_string(&file)
            .with_context(|| format!("reading {}", file.display()))?;
        for stated in stated_duty_counts(&text) {
            if stated != held {
                problems.push(format!(
                    "{} states **{stated} duties** and `obligation::CALENDAR` holds {held}",
                    file.strip_prefix(root).unwrap_or(&file).display(),
                ));
            }
        }
        // The decision log is about history, so a figure that was true when an entry was
        // written stays written.
        if file.ends_with("concepts/DECISIONS.md") {
            continue;
        }
        for (phrase, stated) in unbolded_calendar_counts(&text) {
            if stated != held {
                problems.push(format!(
                    "{} writes \"{phrase}\" and `obligation::CALENDAR` holds {held}: the figure \
                     goes in **bold** so the guard that checks it can find it",
                    file.strip_prefix(root).unwrap_or(&file).display(),
                ));
            }
        }
    }

    // `COMPLIANCE.md` has to state the count at all.
    if internal {
        let compliance = std::fs::read_to_string(root.join("concepts/COMPLIANCE.md"))
            .context("reading concepts/COMPLIANCE.md")?;
        if stated_duty_counts(&compliance).is_empty() {
            problems.push(
                "concepts/COMPLIANCE.md states no **<n> duties** count for the calendar".to_owned(),
            );
        }
    }
    Ok(held)
}

/// Every `**<n> duties**` a document states, spelled in words or in digits.
fn stated_duty_counts(text: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(index) = rest.find("**") {
        rest = &rest[index + 2..];
        let Some(end) = rest.find("**") else { break };
        let phrase = &rest[..end];
        let Some(head) = phrase.strip_suffix(" duties") else {
            continue;
        };
        let head = head.trim();
        if let Ok(count) = head.parse() {
            out.push(count);
        } else if let Some(count) = words_to_number(head) {
            out.push(count);
        }
    }
    out
}

/// Every claim about the calendar's size a document makes **without** the bold
/// [`stated_duty_counts`] reads, with the phrase it made it in.
///
/// Spelled in words only, because `[DA-656 Anh. 2.1.2]` reaches this sweep as "656 duty",
/// and only from ten up, because a small count is about something else (*"two duties from
/// the Cyber Resilience Act"*).
///
/// *Entries* counts only near the word `calendar` or `dut…`: other sets have entries too.
fn unbolded_calendar_counts(text: &str) -> Vec<(String, usize)> {
    const NOUNS: [&str; 3] = ["duty", "duties", "entries"];
    /// How far either side of an `entries` the sweep looks for its subject.
    const CONTEXT: usize = 240;

    let mut out = Vec::new();
    let lower = text.to_ascii_lowercase();
    for noun in NOUNS {
        let mut at = 0usize;
        while let Some(found) = lower[at..].find(noun) {
            let start = at + found;
            at = start + noun.len();
            // A whole word: `duty` must not match inside `duties`, and `entries`
            // must not match inside a longer word.
            if lower[at..].starts_with(|c: char| c.is_ascii_alphabetic()) {
                continue;
            }
            // The token before it, across the one space or hyphen that joins a
            // spelled-out number to its noun.
            let head = &text[..start];
            let Some(sep) = head.chars().next_back() else {
                continue;
            };
            if sep != ' ' && sep != '-' {
                continue;
            }
            let head = &head[..head.len() - sep.len_utf8()];
            // `char_indices` rather than `rfind`, because the boundary wanted is
            // the one *after* the character found and a `+ 1` past a multi-byte
            // one is not a char boundary — this prose is full of em dashes.
            let word_start = head
                .char_indices()
                .rev()
                .find(|&(_, c)| !c.is_ascii_alphabetic() && c != '-')
                .map_or(0, |(i, c)| i + c.len_utf8());
            let number = &head[word_start..];
            let Some(count) = words_to_number(number) else {
                continue;
            };
            if count < 10 {
                continue;
            }
            if noun == "entries" {
                let from = start.saturating_sub(CONTEXT);
                let to = (at + CONTEXT).min(lower.len());
                let window = &lower[floor_boundary(&lower, from)..floor_boundary(&lower, to)];
                if !window.contains("calendar") && !window.contains("dut") {
                    continue;
                }
            }
            out.push((format!("{number}{sep}{noun}"), count));
        }
    }
    out
}

/// The nearest char boundary at or below `index`, so a window cut around a
/// match cannot land inside an em dash.
fn floor_boundary(text: &str, mut index: usize) -> usize {
    index = index.min(text.len());
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// Every row of every Markdown table has the columns its header does.
///
/// Markdown silently **drops** a cell too many and renders a blank for one too few.
///
/// A table is a run of lines opening with `|` whose second line is the delimiter row.
/// Cells are split on pipes outside code spans and outside `\|`.
fn check_table_shapes(root: &Path, problems: &mut Vec<String>) -> Result<usize> {
    let mut tables = 0;
    for file in prose_sources(root)? {
        let text = std::fs::read_to_string(&file)
            .with_context(|| format!("reading {}", file.display()))?;
        let shown = file
            .strip_prefix(root)
            .unwrap_or(&file)
            .display()
            .to_string();

        let lines: Vec<&str> = text.lines().collect();
        let mut fenced = false;
        let mut index = 0;
        while index < lines.len() {
            if lines[index].trim_start().starts_with("```") {
                fenced = !fenced;
                index += 1;
                continue;
            }
            if fenced || !lines[index].trim_start().starts_with('|') {
                index += 1;
                continue;
            }
            // A header, then a delimiter row, then the body.
            let width = table_cells(lines[index]).len();
            let is_delimiter = lines.get(index + 1).is_some_and(|line| {
                let trimmed = line.trim();
                trimmed.starts_with('|')
                    && trimmed.chars().all(|c| matches!(c, '|' | '-' | ':' | ' '))
            });
            if !is_delimiter {
                index += 1;
                continue;
            }
            tables += 1;
            let mut row = index + 2;
            while row < lines.len() && lines[row].trim_start().starts_with('|') {
                let held = table_cells(lines[row]).len();
                if held != width {
                    problems.push(format!(
                        "{shown}:{}: this table row has {held} cell(s) and its header has \
                         {width}: Markdown drops the surplus and blanks the shortfall, so the \
                         difference is a sentence nobody will see",
                        row + 1
                    ));
                }
                row += 1;
            }
            index = row;
        }
    }
    Ok(tables)
}

/// One table row's cells. The outer pipes delimit, so they contribute no cell; a pipe
/// inside a code span or escaped as `\|` is content.
fn table_cells(line: &str) -> Vec<&str> {
    let line = line.trim();
    let mut cells = Vec::new();
    let mut start = 0;
    let mut in_code = false;
    let mut escaped = false;
    for (at, ch) in line.char_indices() {
        match ch {
            _ if escaped => escaped = false,
            // A backslash escapes the next character, but **not** inside a code span,
            // where Markdown takes it literally.
            '\\' if !in_code => escaped = true,
            '`' => in_code = !in_code,
            '|' if !in_code => {
                cells.push(&line[start..at]);
                start = at + 1;
            }
            _ => {}
        }
    }
    cells.push(&line[start..]);
    if cells.first().is_some_and(|c| c.trim().is_empty()) {
        cells.remove(0);
    }
    if cells.last().is_some_and(|c| c.trim().is_empty()) {
        cells.pop();
    }
    cells
}

/// Every count a prose file in this workspace states about the test suite is a count the
/// suite holds: the workspace total, and the per-package column of
/// `concepts/OVERVIEW.md`.
///
/// A row counts the tests in a package's own targets; doc tests are in the total and in
/// no row. Every workspace member has to have a row.
///
/// `cargo test -- --list` enumerates without running. The `Running …` lines that name a
/// target go to **stderr** and the test names to stdout, so the command runs through a
/// shell that merges the two into one ordered stream.
fn check_test_count(root: &Path, problems: &mut Vec<String>, internal: bool) -> Result<usize> {
    let suite = enumerate_suite(root)?;

    for file in prose_sources(root)? {
        let text = std::fs::read_to_string(&file)
            .with_context(|| format!("reading {}", file.display()))?;
        for stated in stated_test_counts(&text) {
            if stated != suite.total {
                problems.push(format!(
                    "{} states **{stated} tests** and the workspace holds {}",
                    file.strip_prefix(root).unwrap_or(&file).display(),
                    suite.total
                ));
            }
        }
    }

    // The per-crate column lives in `concepts/OVERVIEW.md`, which a clone does
    // not have. The total above does not: it is stated in tracked documents and
    // is checked either way.
    if internal {
        check_package_counts(root, &suite, problems)?;
    }
    Ok(suite.total)
}

/// The workspace's tests, as the total four documents quote and as the figure
/// each package's row in `concepts/OVERVIEW.md` states.
struct Suite {
    /// Every listed test, doc tests included.
    total: usize,
    /// One entry per workspace member, in manifest order, doc tests excluded.
    per_package: Vec<(String, usize)>,
}

/// Enumerate the suite once and attribute every test to the package that owns
/// it.
fn enumerate_suite(root: &Path) -> Result<Suite> {
    let members = workspace_members(root)?;
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let output = std::process::Command::new("sh")
        .current_dir(root)
        .arg("-c")
        // The merge is the point — see the function documentation above.
        .arg(format!(
            "{cargo} test --workspace --all-features -- --list 2>&1"
        ))
        .output()
        .context("running `cargo test -- --list`")?;
    let listing = String::from_utf8_lossy(&output.stdout).into_owned();
    if !output.status.success() {
        bail!("`cargo test -- --list` failed:\n{listing}");
    }

    let mut per_package: Vec<(String, usize)> =
        members.iter().map(|m| (m.name.clone(), 0)).collect();
    let mut total = 0;
    // `None` while the listing is inside a doc-test section, which belongs to no
    // row, or before the first `Running` line.
    let mut current: Option<usize> = None;

    for line in listing.lines() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("Running ") {
            let target = running_target(rest).with_context(|| {
                format!("reading the test binary out of `cargo test`'s line: {line}")
            })?;
            current = Some(owner_of(&target, &members).with_context(|| {
                format!("attributing the test target `{target}` to a workspace member")
            })?);
        } else if trimmed.starts_with("Doc-tests ") {
            current = None;
        } else if line.ends_with(": test") {
            // One line per test. Benchmarks end in `: bench`.
            total += 1;
            if let Some(index) = current {
                per_package[index].1 += 1;
            }
        }
    }

    Ok(Suite { total, per_package })
}

/// The test target's name, out of `unittests src/lib.rs (target/…/name-hash)`.
fn running_target(rest: &str) -> Option<String> {
    let path = rest.rsplit_once('(')?.1.trim_end_matches(')');
    let file = path.rsplit('/').next()?;
    // `<target>-<hash>`, and a target name may itself contain `-`.
    Some(file.rsplit_once('-')?.0.to_owned())
}

/// The workspace member a test target belongs to, as an index into `members`.
///
/// A `lib`/`bin` target is named for its package, with `-` spelled `_`; an integration
/// target is named for its file under the package's `tests/`. A target neither rule
/// places is an error, not a silent zero.
fn owner_of(target: &str, members: &[Member]) -> Option<usize> {
    let as_package = target.replace('_', "-");
    members
        .iter()
        .position(|m| m.name == as_package)
        .or_else(|| {
            members
                .iter()
                .position(|m| m.dir.join("tests").join(format!("{target}.rs")).exists())
        })
        .or_else(|| {
            // A binary's own unit tests run under the binary's name, which
            // its manifest's `[[bin]]` states.
            members.iter().position(|m| {
                std::fs::read_to_string(m.dir.join("Cargo.toml")).is_ok_and(|manifest| {
                    manifest.split("[[bin]]").skip(1).any(|bin| {
                        bin.lines().any(|line| {
                            line.split_once('=').is_some_and(|(key, value)| {
                                key.trim() == "name" && value.trim().trim_matches('"') == target
                            })
                        })
                    })
                })
            })
        })
}

/// A workspace member: the name `cargo` knows it by, and where its manifest is.
struct Member {
    name: String,
    dir: PathBuf,
}

/// The `[workspace] members` list, in the order the manifest states it. The directory's
/// last segment is the package name.
fn workspace_members(root: &Path) -> Result<Vec<Member>> {
    let manifest =
        std::fs::read_to_string(root.join("Cargo.toml")).context("reading Cargo.toml")?;
    let list = manifest
        .split_once("members")
        .and_then(|(_, rest)| rest.split_once('['))
        .and_then(|(_, rest)| rest.split_once(']'))
        .map(|(list, _)| list)
        .context("Cargo.toml has no `[workspace] members` list")?;

    let members: Vec<Member> = list
        .split(',')
        .filter_map(|entry| {
            let path = entry.trim().trim_matches('"');
            if path.is_empty() {
                return None;
            }
            Some(Member {
                name: path.rsplit('/').next()?.to_owned(),
                dir: root.join(path),
            })
        })
        .collect();
    if members.is_empty() {
        bail!("Cargo.toml's `members` list is empty");
    }
    Ok(members)
}

/// Every workspace member has a row in `concepts/OVERVIEW.md`, and the row opens with the
/// number of tests that member holds (`✅ <n> tests …`). The prose after the figure is not
/// checked.
fn check_package_counts(root: &Path, suite: &Suite, problems: &mut Vec<String>) -> Result<()> {
    let path = root.join("concepts/OVERVIEW.md");
    let text = std::fs::read_to_string(&path).context("reading concepts/OVERVIEW.md")?;

    let mut seen: Vec<&str> = Vec::new();
    for line in text.lines() {
        if !line.starts_with("| ") {
            continue;
        }
        let cells: Vec<&str> = line.trim_matches('|').split('|').collect();
        if cells.len() < 3 {
            continue;
        }
        let Some(name) = backticked(cells[0]) else {
            continue;
        };
        let Some((_, held)) = suite.per_package.iter().find(|(pkg, _)| pkg == name) else {
            continue;
        };
        seen.push(name);

        let verdict = cells[cells.len() - 1].trim();
        match verdict.strip_prefix("✅ ").and_then(stated_row_count) {
            Some(stated) if stated == *held => {}
            Some(stated) => problems.push(format!(
                "concepts/OVERVIEW.md gives `{name}` {stated} tests and it holds {held}"
            )),
            None => problems.push(format!(
                "concepts/OVERVIEW.md's row for `{name}` does not open `✅ <n> tests`, so the \
                 figure beside the guarded total is a claim nothing holds"
            )),
        }
    }

    for (name, held) in &suite.per_package {
        if !seen.contains(&name.as_str()) {
            problems.push(format!(
                "concepts/OVERVIEW.md has no row for `{name}`, which holds {held} tests: a crate \
                 the map does not carry is one nobody reviews"
            ));
        }
    }
    Ok(())
}

/// The first backticked token in a table cell — the crate a row is about.
fn backticked(cell: &str) -> Option<&str> {
    let (_, rest) = cell.split_once('`')?;
    rest.split_once('`').map(|(name, _)| name)
}

/// `123 tests …` as `123`, and anything else as `None`.
fn stated_row_count(verdict: &str) -> Option<usize> {
    let digits: String = verdict.chars().take_while(char::is_ascii_digit).collect();
    verdict[digits.len()..]
        .starts_with(" tests")
        .then(|| digits.parse().ok())
        .flatten()
}

/// Every `**N tests**` a document states, in digits.
fn stated_test_counts(text: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(index) = rest.find("**") {
        rest = &rest[index + 2..];
        let digits: String = rest
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == ' ' || *c == '\u{202f}')
            .filter(char::is_ascii_digit)
            .collect();
        if digits.is_empty() {
            continue;
        }
        let after = rest
            .char_indices()
            .find(|(_, c)| !(c.is_ascii_digit() || *c == ' ' || *c == '\u{202f}'))
            .map_or("", |(i, _)| &rest[i..]);
        if after.starts_with("tests**")
            && let Ok(count) = digits.parse()
        {
            out.push(count);
        }
    }
    out
}

/// The `D` numbers of the log's entries, in the order they appear.
///
/// An entry opens a line as `**D<n> — `. A *section* intro opens as
/// `**D<n>–D<m> came from …**` and is not one.
fn decision_numbers(text: &str) -> Vec<usize> {
    text.lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("**D")?;
            let end = rest.find(|c: char| !c.is_ascii_digit())?;
            if !rest[end..].starts_with(" — ") {
                return None;
            }
            rest[..end].parse().ok()
        })
        .collect()
}

/// The count a document opens by claiming, written out in words.
fn stated_count(text: &str) -> Option<usize> {
    // The opening sentence, which is the only place the total is claimed.
    let head: String = text.lines().take(12).collect::<Vec<_>>().join(" ");
    words_to_number(&head)
}

/// The heading's spelled-out count, and the numbers the list under it actually
/// reaches.
fn numbered_rules(text: &str) -> (Option<usize>, Vec<usize>) {
    let Some(start) = text.find(" rules this design keeps re-learning") else {
        return (None, Vec::new());
    };
    let line_start = text[..start].rfind('\n').map_or(0, |i| i + 1);
    let heading = words_to_number(&text[line_start..start]);

    let body = &text[start..];
    let end = body[1..].find("\n## ").map_or(body.len(), |i| i + 1);
    let items = body[..end]
        .lines()
        .filter_map(|line| {
            let digits: String = line.chars().take_while(char::is_ascii_digit).collect();
            if digits.is_empty() || !line[digits.len()..].starts_with(". **") {
                return None;
            }
            digits.parse().ok()
        })
        .collect();
    (heading, items)
}

/// A count written in English words, up to the low thousands — enough for a
/// decision log and a list of rules, and deliberately not a general parser.
fn words_to_number(text: &str) -> Option<usize> {
    const UNITS: [(&str, usize); 21] = [
        ("zero", 0),
        ("one", 1),
        ("two", 2),
        ("three", 3),
        ("four", 4),
        ("five", 5),
        ("six", 6),
        ("seven", 7),
        ("eight", 8),
        ("nine", 9),
        ("ten", 10),
        ("eleven", 11),
        ("twelve", 12),
        ("thirteen", 13),
        ("fourteen", 14),
        ("fifteen", 15),
        ("sixteen", 16),
        ("seventeen", 17),
        ("eighteen", 18),
        ("nineteen", 19),
        ("twenty", 20),
    ];
    const TENS: [(&str, usize); 8] = [
        ("twenty", 20),
        ("thirty", 30),
        ("forty", 40),
        ("fifty", 50),
        ("sixty", 60),
        ("seventy", 70),
        ("eighty", 80),
        ("ninety", 90),
    ];

    let lower = text.to_ascii_lowercase();
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphabetic())
        .filter(|t| !t.is_empty())
        .collect();

    let mut total = 0usize;
    let mut current = 0usize;
    let mut seen = false;
    for token in tokens {
        let word = token.trim_end_matches('s');
        if word == "hundred" || word == "thousand" {
            // "A hundred and seventy-four": the article is the multiplier.
            let scale = if word == "hundred" { 100 } else { 1000 };
            current = current.max(1) * scale;
            seen = true;
            continue;
        }
        if word == "and" || word == "a" || word == "an" {
            continue;
        }
        if let Some((_, tens)) = TENS.iter().find(|(w, _)| *w == word) {
            current += tens;
            seen = true;
            continue;
        }
        if let Some((_, unit)) = UNITS.iter().find(|(w, _)| *w == word) {
            current += unit;
            seen = true;
            continue;
        }
        // Hyphenated forms — "seventy-four" — arrive as two tokens above; any
        // other word ends the number.
        if seen {
            total += current;
            return Some(total);
        }
    }
    seen.then_some(total + current)
}

/// Every date, time and instant in a serialisable type pins the spelling it crosses the
/// wire in.
///
/// `time`'s derived `Serialize` writes its internal representation: an `OffsetDateTime`
/// becomes a nine-element array, a `Date` a year and an *ordinal day*. That round-trips
/// here and no partner can read it.
///
/// A field whose type mentions a `time` type, inside a struct that derives `Serialize`,
/// must carry `#[serde(with = …)]`, whichever module it names.
fn check_wire(root: &Path) -> Result<()> {
    let mut problems = Vec::new();
    let mut checked = 0usize;

    for file in rust_sources(root)? {
        let source = std::fs::read_to_string(&file)
            .with_context(|| format!("reading {}", file.display()))?;
        // Everything from the first `#[cfg(test)]` is a fixture, and a fixture
        // does not cross a wire.
        let body = source
            .split_once("#[cfg(test)]")
            .map_or(source.as_str(), |(before, _)| before);

        for (name, attrs, fields) in serialisable_structs(body) {
            for (field, ty, field_attrs) in struct_fields(&fields) {
                if !mentions_a_time_type(&ty) || has_wire_adapter(&field_attrs) {
                    continue;
                }
                checked += 1;
                problems.push(format!("  {}: {name}.{field}: {ty}", file.display()));
            }
            let _ = attrs;
        }
    }

    if !problems.is_empty() {
        bail!(
            "these fields cross a wire in `time`'s own derived form, which is a nine-element \
             array no partner can read — name the spelling with `#[serde(with = …)]`:\n{}",
            problems.join("\n")
        );
    }
    let _ = checked;
    println!(
        "🕰️  check-wire: every date and instant in a serialisable type names its wire spelling"
    );
    Ok(())
}

/// Struct declarations that derive `Serialize`, as `(name, attributes, body)`.
fn serialisable_structs(source: &str) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    for (index, _) in source.match_indices("struct ") {
        // The attributes are whatever precedes the declaration back to the
        // previous blank line — enough to see a `derive` or a `cfg_attr`.
        let head = &source[..index];
        let attrs_start = head.rfind("\n\n").map_or(0, |at| at + 2);
        let attrs = &head[attrs_start..];
        if !attrs.contains("Serialize") {
            continue;
        }
        let rest = &source[index + "struct ".len()..];
        let Some(brace) = rest.find('{') else {
            continue;
        };
        let name = rest[..brace].trim().to_owned();
        // A tuple struct or a generic bound is not a field list this reads.
        if name.contains('(') || name.is_empty() {
            continue;
        }
        let Some(end) = rest[brace..].find("\n}") else {
            continue;
        };
        out.push((
            name,
            attrs.to_owned(),
            rest[brace + 1..brace + end].to_owned(),
        ));
    }
    out
}

/// The public fields of a struct body, as `(name, type, its attributes)`.
fn struct_fields(body: &str) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    let mut attrs = String::new();
    // How deep inside an attribute's brackets the scan is. An attribute `rustfmt` wrapped
    // continues on lines that do **not** start with `#[`.
    let mut depth: i32 = 0;
    for line in body.lines() {
        let trimmed = line.trim();
        if depth > 0 {
            attrs.push_str(trimmed);
            depth += i32::try_from(trimmed.matches('[').count()).unwrap_or(0)
                + i32::try_from(trimmed.matches('(').count()).unwrap_or(0)
                - i32::try_from(trimmed.matches(']').count()).unwrap_or(0)
                - i32::try_from(trimmed.matches(')').count()).unwrap_or(0);
            continue;
        }
        if trimmed.starts_with("#[") {
            attrs.push_str(trimmed);
            depth = i32::try_from(trimmed.matches('[').count()).unwrap_or(0)
                + i32::try_from(trimmed.matches('(').count()).unwrap_or(0)
                - i32::try_from(trimmed.matches(']').count()).unwrap_or(0)
                - i32::try_from(trimmed.matches(')').count()).unwrap_or(0);
            continue;
        }
        if trimmed.starts_with("///") || trimmed.starts_with("//") || trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("pub ")
            && let Some((name, ty)) = rest.split_once(':')
            && !name.contains('(')
        {
            out.push((
                name.trim().to_owned(),
                ty.trim().trim_end_matches(',').to_owned(),
                std::mem::take(&mut attrs),
            ));
            continue;
        }
        attrs.clear();
    }
    out
}

/// Recognize the actual serde option wherever it appears in an attribute list.
fn has_wire_adapter(attributes: &str) -> bool {
    use syn::parse::Parser as _;
    use syn::punctuated::Punctuated;

    fn uses_adapter(meta: &syn::Meta) -> bool {
        let syn::Meta::List(list) = meta else {
            return false;
        };
        if !(list.path.is_ident("serde") || list.path.is_ident("cfg_attr")) {
            return false;
        }
        let Ok(args) =
            list.parse_args_with(Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated)
        else {
            return false;
        };
        if list.path.is_ident("cfg_attr") {
            return args.iter().skip(1).any(uses_adapter);
        }
        args.iter().any(
            |option| matches!(option, syn::Meta::NameValue(value) if value.path.is_ident("with")),
        )
    }
    syn::Attribute::parse_outer
        .parse_str(attributes)
        .is_ok_and(|attrs| attrs.iter().any(|attr| uses_adapter(&attr.meta)))
}

/// Whether a field's type mentions something `time` serialises structurally.
fn mentions_a_time_type(ty: &str) -> bool {
    [
        "OffsetDateTime",
        "time::Date",
        "time::Time",
        "time::Duration",
        "Weekday",
    ]
    .iter()
    .any(|needle| ty.contains(needle))
}

fn workspace_root() -> Result<PathBuf> {
    let mut dir = std::env::current_dir()?;
    loop {
        if dir.join("Cargo.toml").exists() && dir.join("crates").exists() {
            return Ok(dir);
        }
        if !dir.pop() {
            bail!("no workspace root above the current directory");
        }
    }
}

/// Every `.rs` file under `crates/`, `services/` and `xtask/`.
fn rust_sources(root: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for top in ["crates", "services", "xtask"] {
        collect(&root.join(top), "rs", &mut files)?;
    }
    files.sort();
    Ok(files)
}

/// Every prose file that makes regulatory claims: the crate and service READMEs, the
/// site, and the architecture notes when they are present.
///
/// `concepts/` is gitignored, so a clone skips it. The third-party corpus under
/// `concepts/reference/` and its index, `concepts/REFERENCES.md`, are not emob's prose
/// and are left out.
fn prose_sources(root: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let readme = root.join("README.md");
    if readme.exists() {
        files.push(readme);
    }
    for top in ["crates", "services", "site/content", "concepts"] {
        collect(&root.join(top), "md", &mut files)?;
    }
    let corpus = root.join("concepts/reference");
    let index = root.join("concepts/REFERENCES.md");
    files.retain(|file| !file.starts_with(&corpus) && *file != index);
    files.sort();
    Ok(files)
}

fn collect(dir: &Path, extension: &str, out: &mut Vec<PathBuf>) -> Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    for entry in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let path = entry?.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|n| n == "target") {
                continue;
            }
            collect(&path, extension, out)?;
        } else if path.extension().is_some_and(|e| e == extension) {
            out.push(path);
        }
    }
    Ok(())
}

/// Strip a line comment, so a `//` mentioning `f64` is prose rather than code.
fn code_part(line: &str) -> &str {
    let trimmed = line.trim_start();
    if trimmed.starts_with("//") || trimmed.starts_with("*") {
        return "";
    }
    match line.find("//") {
        Some(i) => &line[..i],
        None => line,
    }
}

// ── check-edge ──────────────────────────────────────────────────────────────

/// `roamd` translates a partner's OCPI version at its edge. Any other code that
/// names one is a second place to decide it. Tests are free to, and so are the
/// demo's partner platforms, which are not emob.
fn check_edge(root: &Path) -> Result<()> {
    let mut offenders = Vec::new();
    for file in rust_sources(root)? {
        let name = file.strip_prefix(root).unwrap_or(&file).to_owned();
        let free = name.starts_with("services/roamd")
            || name.starts_with("xtask/src")
            || name.components().any(|part| part.as_os_str() == "tests");
        if !free {
            for (line, code) in version_names(&std::fs::read_to_string(&file)?) {
                offenders.push(format!("{}:{line} — {code}", name.display()));
            }
        }
    }
    if offenders.is_empty() {
        println!("check-edge: only roamd names an OCPI version");
        return Ok(());
    }
    bail!(
        "{} place(s) outside roamd name an OCPI version:\n  {}",
        offenders.len(),
        offenders.join("\n  ")
    )
}

/// The lines of `source` before its test module that name an OCPI version. A
/// lone `#[cfg(test)]` item ends nothing: what follows it is still the daemon.
fn version_names(source: &str) -> Vec<(usize, String)> {
    let lines: Vec<&str> = source.lines().collect();
    let end = lines
        .windows(2)
        .position(|pair| pair[0].trim() == "#[cfg(test)]" && pair[1].trim().starts_with("mod "))
        .unwrap_or(lines.len());
    lines[..end]
        .iter()
        .enumerate()
        .filter(|(_, line)| {
            ["V2_1_1", "V2_2_1", "V2_3_0", "OcpiVersion", "VersionNumber"]
                .iter()
                .any(|name| find_type_token(code_part(line), name).is_some())
        })
        .map(|(n, line)| (n + 1, line.trim().to_owned()))
        .collect()
}

// ── check-words ─────────────────────────────────────────────────────────────

/// What only the changelog may still name.
const GONE: [&str; 7] = [
    "accountingd",
    "portal_users",
    "access key",
    "customer_key",
    "zugangsschlüssel",
    "emob_customer_local",
    "customer/login",
];

/// Refuse a file a contributor sees that names something [`GONE`].
fn check_words(root: &Path) -> Result<()> {
    let listed = std::process::Command::new("git")
        .current_dir(root)
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .output()
        .context("listing the repository's files")?;
    if !listed.status.success() {
        bail!("git could not list the repository's files");
    }
    let names = String::from_utf8_lossy(&listed.stdout);
    let found: Vec<String> = names
        .split('\0')
        .filter(|name| !name.is_empty() && !["CHANGELOG.md", "xtask/src/main.rs"].contains(name))
        // An image or a file already deleted has no words.
        .filter_map(|name| Some((name, std::fs::read_to_string(root.join(name)).ok()?)))
        .flat_map(|(name, text)| {
            gone_words(&text)
                .into_iter()
                .map(move |(line, word)| format!("{name}:{line} — {word}"))
        })
        .collect();
    if found.is_empty() {
        println!("check-words: nothing names what is gone");
        return Ok(());
    }
    bail!(
        "{} place(s) name what is gone:\n  {}",
        found.len(),
        found.join("\n  ")
    )
}

/// Each line of `text` that names something [`GONE`], in any case.
fn gone_words(text: &str) -> Vec<(usize, &'static str)> {
    text.lines()
        .enumerate()
        .flat_map(|(n, line)| {
            let line = line.to_lowercase();
            GONE.into_iter()
                .filter(move |word| line.contains(word))
                .map(move |word| (n + 1, word))
        })
        .collect()
}

// ── no-floats ───────────────────────────────────────────────────────────────

/// No binary float carries an energy or money value: in `f64` `10.1 - 0.1` is
/// `10.000000000000002`.
///
/// Refuses the tokens `f32` and `f64`, and **`Decimal::try_from`**, which accepts an
/// `f64` and would launder a dependency's float field into an exact type without the word
/// appearing here.
fn no_floats(root: &Path) -> Result<()> {
    let mut offenders = Vec::new();

    for file in rust_sources(root)? {
        // The guard itself has to name what it forbids. And a request's
        // latency is seconds in a histogram: written out as OpenMetrics text,
        // read back by nothing in this workspace, never money.
        if file.ends_with("xtask/src/main.rs")
            || file.ends_with("crates/emob-service/src/metrics.rs")
        {
            continue;
        }
        let text = std::fs::read_to_string(&file)?;
        let mut in_test_module = false;
        let mut test_depth: i32 = 0;
        let mut depth: i32 = 0;

        for (n, line) in text.lines().enumerate() {
            let code = code_part(line);

            // Tests may use floats freely: they are allowed to construct the
            // very values the domain refuses, in order to prove it refuses them.
            if code.contains("#[cfg(test)]") {
                in_test_module = true;
                test_depth = depth;
            }
            depth += code.matches('{').count() as i32;
            depth -= code.matches('}').count() as i32;
            if in_test_module && depth <= test_depth {
                in_test_module = false;
            }
            if in_test_module {
                continue;
            }

            for needle in ["f32", "f64"] {
                if let Some(col) = find_type_token(code, needle) {
                    offenders.push(format!(
                        "{}:{}:{} — {}",
                        file.strip_prefix(root).unwrap_or(&file).display(),
                        n + 1,
                        col + 1,
                        line.trim()
                    ));
                }
            }

            // `Decimal::try_from` accepts an `f64` without naming it. Every other
            // conversion has an infallible spelling (`Decimal::from` for the integers,
            // `from_str_exact` for text), so the whole name is refused.
            if let Some(col) = find_type_token(code, "Decimal::try_from") {
                offenders.push(format!(
                    "{}:{}:{} — {} (use Decimal::from or from_str_exact: try_from accepts an f64)",
                    file.strip_prefix(root).unwrap_or(&file).display(),
                    n + 1,
                    col + 1,
                    line.trim()
                ));
            }
        }
    }

    if !offenders.is_empty() {
        eprintln!("❌ binary floats found — every quantity here becomes money:");
        for o in &offenders {
            eprintln!("   {o}");
        }
        bail!("{} float(s) in the workspace", offenders.len());
    }
    println!("💶 no-floats: no f32/f64 outside tests — every quantity is exact");
    Ok(())
}

/// Find `f32`/`f64` where it means a binary float.
///
/// A match counts when no letter or digit is glued to it: `let x: f64`, `(f64, f64)` and
/// `Decimal::from_f64(x)`, which preserves whatever error the float had, but not `sf64x`
/// or `my_f64_helper`.
fn find_type_token(line: &str, needle: &str) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut from = 0;
    while let Some(rel) = line[from..].find(needle) {
        let at = from + rel;
        let before_ok = at == 0 || !bytes[at - 1].is_ascii_alphanumeric();
        let after = at + needle.len();
        let after_ok = after >= bytes.len() || !is_ident_byte(bytes[after]);
        if before_ok && after_ok {
            return Some(at);
        }
        from = at + needle.len();
    }
    None
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// The bracketed phrases in a line that look like regulatory citations.
///
/// A citation is `[` … `]` with no nesting, starting with an upper-case letter or a
/// digit, containing one of [`CITATION_MARKERS`], and holding no backtick, which tells
/// `[MessEG §33]` from a Rust doc link like ``[`Self::foo`]``.
fn citation_phrases(line: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = line;
    while let Some(open) = rest.find('[') {
        let after = &rest[open + 1..];
        let Some(close) = after.find(']') else { break };
        let phrase = &after[..close];
        rest = &after[close + 1..];

        let starts_right = phrase
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
        let looks_cited =
            CITATION_MARKERS.iter().any(|m| phrase.contains(m)) || is_requirement_id(phrase);
        if starts_right && looks_cited && !phrase.contains('`') && !phrase.contains('[') {
            found.push(phrase.to_owned());
        }
    }
    found
}

/// Whether a bracketed phrase is a numbered requirement rather than a section:
/// `[LPC-021]`, `[LPC-901/1]`.
///
/// An uppercase family, a hyphen, then digits and slashes and nothing else.
/// `[DA-656 Art. 3]` has a marker instead; `en16931-formats` is a crate name.
fn is_requirement_id(phrase: &str) -> bool {
    let Some((family, number)) = phrase.split_once('-') else {
        return false;
    };
    !family.is_empty()
        && family
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        && !number.is_empty()
        && number.chars().all(|c| c.is_ascii_digit() || c == '/')
}

// ── check-citations ─────────────────────────────────────────────────────────

/// Which document each citation prefix belongs to, and a string that must appear in
/// `concepts/REFERENCES.md` for that document to count as indexed.
///
/// Add a family only once its document is indexed, with a needle narrow enough to match
/// that document alone.
const CITATION_SOURCES: &[(&str, &str, &str)] = &[
    ("[RFC 9110 ", "HTTP Semantics", "rfc9110.txt"),
    ("[RFC 9421 ", "HTTP Message Signatures", "rfc9421.txt"),
    ("[RFC 6797", "HTTP Strict Transport Security", "rfc6797.txt"),
    ("[RFC 6585", "Additional HTTP Status Codes", "rfc6585.txt"),
    ("[RFC 9727", "api-catalog", "rfc9727.txt"),
    (
        "[RFC 6749",
        "The OAuth 2.0 Authorization Framework",
        "rfc6749.txt",
    ),
    ("[RFC 5280", "X.509 certificates", "rfc5280.txt"),
    ("[RFC 6750", "Bearer Token Usage", "rfc6750.txt"),
    ("[RFC 7636", "Proof Key for Code Exchange", "rfc7636.txt"),
    (
        "[RFC 9728",
        "OAuth 2.0 Protected Resource Metadata",
        "rfc9728.txt",
    ),
    (
        "[RFC 8707",
        "Resource Indicators for OAuth 2.0",
        "rfc8707.txt",
    ),
    (
        "[RFC 9068",
        "JWT Profile for OAuth 2.0 Access Tokens",
        "rfc9068.txt",
    ),
    (
        "[RFC 9207",
        "OAuth 2.0 Authorization Server Issuer Identification",
        "rfc9207.txt",
    ),
    (
        "[OIDC BCL 1.0",
        "OpenID Connect Back-Channel Logout 1.0",
        "openid-backchannel-1_0.html",
    ),
    (
        "[OIDC Core 1.0",
        "OpenID Connect Core 1.0",
        "openid-connect-core-1_0.html",
    ),
    (
        "[OIDC Discovery 1.0",
        "OpenID Connect Discovery 1.0",
        "openid-connect-discovery-1_0.html",
    ),
    (
        "[CSP 3",
        "Content Security Policy Level 3",
        "https://www.w3.org/TR/CSP3/",
    ),
    ("[BFSG ", "Barrierefreiheitsstärkungsgesetz", "bfsg.pdf"),
    ("[DDG ", "Digitale-Dienste-Gesetz", "ddg.pdf"),
    (
        "[RFC 9116",
        "A File Format to Aid in Security Vulnerability Disclosure",
        "rfc9116.txt",
    ),
    ("[AFIR ", "Regulation (EU) 2023/1804", "afir-2023-1804"),
    (
        "[DA-656",
        "Delegated Regulation (EU) 2025/656",
        "afir-da-2025-656",
    ),
    ("[LSV26", "Ladesäulenverordnung 2026", "lsv-2026"),
    (
        "[DATEX-II-Profil",
        "the Mobilithek AFIR DATEX II Recharging profile",
        "AFIR-DATEX-II-Recharging-Profil",
    ),
    ("[MessEG ", "MessEG", "messeg.pdf"),
    ("[MessEV", "MessEV", "messev.pdf"),
    ("[PTB-A ", "PTB-A 50.7", "ptb-a-50.7"),
    ("[REA ", "REA Dokument 6-A", "rea-dokument-6-a"),
    ("[38k", "38. BImSchV", "bimschv-38"),
    ("[UStG ", "UStG", "ustg.pdf"),
    ("[UStDV ", "UStDV", "ustdv-31.html"),
    (
        "[DSGVO ",
        "Regulation (EU) 2016/679 (GDPR)",
        "gdpr-2016-679",
    ),
    ("[AO ", "Abgabenordnung", "ao.pdf"),
    ("[HGB ", "Handelsgesetzbuch", "hgb.pdf"),
    ("[PAngV", "PAngV", "pangv.pdf"),
    // The statute above the Verordnung: since 01.01.2027 its § 3 is where a
    // breach of AFIR Article 5's price duties becomes a fine.
    (
        "[PAngG ",
        "Preisangabengesetz",
        "pangg-aenderung-bgbl-2026-i-314",
    ),
    ("[OCMF ", "OCMF", "ocmf-master.zip"),
    (
        "[OCA SMV",
        "the OCA application note on signed meter values",
        "oca-signed-meter-values",
    ),
    ("[NIS2", "NIS2", "nis2-2022-2555"),
    ("[CRA", "Cyber Resilience Act", "cra-2024-2847"),
    // The NZR-EMob corpus lives in the sibling `mako` workspace, which
    // concepts/REFERENCES.md points at rather than duplicating.
    ("[A6 ", "BK6-20-160 Anlage 6", "mako/regulatories"),
    ("[M2 ", "BDEW AWH „Zum Modell 2\"", "mako/regulatories"),
    // The protocol corpora live in the sibling kits, which concepts/REFERENCES.md
    // points at rather than duplicating.
    ("[OCPI ", "the OCPI specifications", "ocpi-kit/specs"),
    ("[OICP ", "the OICP specifications", "oicp-kit/specs"),
    (
        "[OCPP ",
        "the OCPP specifications",
        "ocpp-kit/concepts/reference",
    ),
    ("[BGB ", "Bürgerliches Gesetzbuch", "bgb.pdf"),
    // § 14a's dimmable consumer devices. The statute is in the sibling `ems` workspace,
    // which concepts/REFERENCES.md points at.
    (
        "[EnWG ",
        "Energiewirtschaftsgesetz",
        "ems/concepts/reference/law/enwg.pdf",
    ),
    // The Festlegung that says what § 14a means in numbers, in the sibling `ems`
    // workspace.
    (
        "[BK6-22-300 ",
        "BNetzA BK6-22-300 (§ 14a EnWG), Anlage 1",
        "ems/concepts/reference/bnetza/bk6-22-300-anlage1",
    ),
    // The statute beside it: `[EEG §9]` makes a curtailment a payment question. In the
    // sibling `ems` workspace.
    (
        "[EEG ",
        "Erneuerbare-Energien-Gesetz",
        "ems/concepts/reference",
    ),
    // MiSpeL, BNetzA 618-25-02 of 01.10.2026: what a bidirectional point's fed-back
    // kilowatt-hour is worth. Anlage 1 (Abgrenzungsoption), Anlage 2 (Pauschaloption) and
    // the Tenor in Amtsblatt 19/2026, in the sibling `ems` workspace.
    (
        "[MiSpeL",
        "BNetzA 618-25-02 (MiSpeL), Anlagen 1 and 2 and the Tenor",
        "bnetza/mispel-",
    ),
    // EEBUS's Limitation of Power Consumption, the use case the § 14a Festlegung is
    // carried over. In the sibling `eebus` workspace, which implements it.
    (
        "[LPC",
        "EEBUS UC TS Limitation of Power Consumption 1.0.0",
        "EEBus_UC_TS_LimitationOfPowerConsumption",
    ),
    // `[OPCP …]` is Hubject's Open Plug&Charge Protocol: the certificate pools and the
    // ecosystem's rules about PCIDs, per-MO separation and revocation.
    (
        "[OPCP",
        "Hubject's Open Plug&Charge Protocol",
        "opcp-main.zip",
    ),
    // `[V2G2-…]` are ISO 15118-2's numbered requirements. The standard is paywalled; the
    // sibling kit quotes each requirement beside the code that implements it.
    (
        "[V2G2-",
        "ISO 15118-2's numbered requirements",
        "iso15118/concepts/reference",
    ),
];

/// The markers that make a bracketed phrase a citation rather than a doc link, an array
/// type or a markdown reference.
///
/// Narrow on purpose: a citation this misses is still checked by its prefix.
const CITATION_MARKERS: &[&str] = &["§", "Art. ", "Tab. ", "Anh. ", "Ziff. "];

/// Every regulatory claim cites its source in the form `[AFIR Art. 5(1)]` or
/// `[OCMF Tab. 7]`, in code and documentation, and the document it names is indexed in
/// `concepts/REFERENCES.md`, so it can be followed to a file and a retrieval URL.
fn check_citations(root: &Path) -> Result<()> {
    // `concepts/` is gitignored, so a clone has no index. Whether a citation's form is
    // known at all is asked of `CITATION_SOURCES` everywhere; whether its document is
    // indexed only where the index is, and the summary says when it was not.
    let index_path = root.join("concepts/REFERENCES.md");
    let index = match std::fs::read_to_string(&index_path) {
        Ok(index) => Some(index),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error).context("reading concepts/REFERENCES.md"),
    };

    let mut seen: BTreeSet<&'static str> = BTreeSet::new();
    let mut missing = Vec::new();
    let mut unknown = Vec::new();

    // Code and prose alike.
    let mut sources = rust_sources(root)?;
    sources.extend(prose_sources(root)?);
    let mut scanned = 0;

    for file in sources {
        if file.ends_with("xtask/src/main.rs") || file.ends_with("concepts/REFERENCES.md") {
            continue;
        }
        scanned += 1;
        let text = std::fs::read_to_string(&file)?;
        for (n, line) in text.lines().enumerate() {
            for (prefix, document, needle) in CITATION_SOURCES {
                if line.contains(prefix) {
                    seen.insert(needle);
                    if index.as_ref().is_some_and(|index| !index.contains(needle)) {
                        missing.push(format!(
                            "{}:{} cites {document}, which concepts/REFERENCES.md does not index (looking for {needle:?})",
                            file.strip_prefix(root).unwrap_or(&file).display(),
                            n + 1,
                        ));
                    }
                }
            }

            // A citation whose prefix is not in the table is a finding too.
            for phrase in citation_phrases(line) {
                if !CITATION_SOURCES
                    .iter()
                    .any(|(prefix, _, _)| phrase.starts_with(prefix.trim_start_matches('[')))
                {
                    unknown.push(format!(
                        "{}:{} cites [{phrase}], whose document is not in the source table",
                        file.strip_prefix(root).unwrap_or(&file).display(),
                        n + 1,
                    ));
                }
            }
        }
    }

    if !missing.is_empty() {
        eprintln!("❌ citations without an indexed source:");
        for m in &missing {
            eprintln!("   {m}");
        }
        bail!("{} unindexed citation(s)", missing.len());
    }
    if !unknown.is_empty() {
        unknown.sort();
        unknown.dedup();
        eprintln!("❌ citations to documents this guard does not know:");
        for u in &unknown {
            eprintln!("   {u}");
        }
        eprintln!(
            "   add the document to concepts/REFERENCES.md and its prefix to CITATION_SOURCES, or the \
             citation is a claim nobody can follow"
        );
        bail!("{} unrecognised citation(s)", unknown.len());
    }
    match index {
        Some(_) => println!(
            "📚 check-citations: {} document families cited across {scanned} files, every one \
             recognised and indexed in concepts/REFERENCES.md",
            seen.len()
        ),
        // Named rather than silent, for the reason `check_concepts` says at
        // length: a guard that skips without saying so reads as one that passed.
        None => println!(
            "📚 check-citations: {} document families cited across {scanned} files, every one a \
             form this guard recognises (concepts/REFERENCES.md is absent, so whether each is *indexed* \
             was not asked)",
            seen.len()
        ),
    }
    Ok(())
}

// ── check-manifests ─────────────────────────────────────────────────────────

/// What crates.io accepts. Enforced server-side, on upload, one crate at a time.
const MAX_KEYWORDS: usize = 5;
const MAX_KEYWORD_CHARS: usize = 20;
const MAX_CATEGORIES: usize = 5;

/// The string items of a TOML array field, whether it is written on one line or
/// several. Deliberately not a TOML parse: this guard reads the manifest as text
/// so that it keeps working on a field `cargo metadata` does not surface.
fn array_field(text: &str, field: &str) -> Option<Vec<String>> {
    let start = text
        .lines()
        .position(|l| l.trim_start().starts_with(field) && l.contains('='))?;
    let mut body = String::new();
    for line in text.lines().skip(start) {
        body.push_str(line);
        body.push('\n');
        if line.contains(']') {
            break;
        }
    }
    let inner = body.split_once('[')?.1;
    let inner = inner.rsplit_once(']')?.0;
    Some(
        inner
            .split(',')
            .map(|item| item.trim().trim_matches('"').to_owned())
            .filter(|item| !item.is_empty())
            .collect(),
    )
}

/// The crates that read no clock, open no socket and touch no filesystem: the same list
/// `just purity` greps.
const PURE_CRATES: [&str; 14] = [
    "emob-core",
    "emob-eichrecht",
    "emob-session",
    "emob-cdr",
    "emob-billing",
    "emob-tariff",
    "emob-thg",
    "emob-ocpp",
    "emob-poi",
    "emob-roam",
    "emob-sim",
    "emob-smart",
    // `emob-pnc` links ISO 15118's Annex F path validation, and `emob-eebus` links SHIP
    // and SPINE. Both have runtimes a feature flag away.
    "emob-eebus",
    "emob-pnc",
];

/// Crates whose presence in a graph means an ambient-state path was activated: an async
/// runtime, a database driver, a v7 or v4 identifier that reads the clock or the OS
/// random source, a system time-zone lookup.
///
/// Not everything that *could* do I/O: `libc` is in every graph, `time` formats an
/// instant it was handed, and `rand_core` is needed to *verify* a signature.
const AMBIENT: [(&str, &str); 16] = [
    (
        "tokio",
        "an async runtime, which exists to drive sockets and files",
    ),
    ("async-std", "an async runtime"),
    ("smol", "an async runtime"),
    ("mio", "the event loop under a socket"),
    ("socket2", "sockets"),
    ("reqwest", "an HTTP client"),
    ("hyper", "an HTTP implementation"),
    ("tungstenite", "a WebSocket implementation"),
    ("axum", "an HTTP server"),
    ("sqlx", "a database driver"),
    ("diesel", "a database driver"),
    ("rusqlite", "a database driver"),
    ("tokio-postgres", "a database driver"),
    (
        "uuid",
        "v4 reads the OS random source and v7 reads the clock",
    ),
    ("iana-time-zone", "reads `TZ` and the system zone file"),
    ("notify", "watches the filesystem"),
];

/// No string a user reads carries a lost line continuation.
///
/// Rust joins a `\`-continued string literal with no separator:
///
/// ```text
/// "the record is refused because \
///  the evidence does not verify"
/// ```
///
/// Without the backslash the second line's indentation moves **inside** the literal, and
/// the message reads "because ⟨eleven spaces⟩ the evidence". No lint or formatter sees
/// it.
///
/// Refused is a run of **three or more** spaces between two non-space characters of a
/// string literal, in a line that is not a comment. A literal that *starts* with spaces
/// is left alone.
fn check_prose(root: &Path) -> Result<()> {
    let mut problems = Vec::new();
    let mut scanned = 0;

    for file in rust_sources(root)? {
        let text = std::fs::read_to_string(&file)
            .with_context(|| format!("reading {}", file.display()))?;
        scanned += 1;
        // Only a crate's own source: a test's literals are fixtures, such as the blank id
        // a constructor has to refuse.
        let text = text
            .split_once("\n#[cfg(test)]")
            .map_or(text.as_str(), |(head, _)| head);
        for (number, line) in text.lines().enumerate() {
            if line.trim_start().starts_with("//") {
                continue;
            }
            for literal in string_literals(line) {
                if let Some(run) = lost_continuation(literal) {
                    problems.push(format!(
                        "{}:{}: a string literal reads {run:?} — {} spaces inside a sentence is a \
                         `\\` line continuation somebody dropped, and the message reaches a \
                         reader with a hole in it",
                        file.strip_prefix(root).unwrap_or(&file).display(),
                        number + 1,
                        run.len(),
                    ));
                    break;
                }
            }
        }
    }

    if !problems.is_empty() {
        eprintln!("❌ strings with a lost line continuation:");
        for problem in &problems {
            eprintln!("   {problem}");
        }
        bail!("{} broken string(s)", problems.len());
    }
    println!("✍️  check-prose: {scanned} files, every sentence a person reads in one piece");
    Ok(())
}

/// The contents of each double-quoted literal on a line.
///
/// Not a Rust lexer: it handles `\"` and treats anything else as content. A raw string
/// may be split in two, which does not hide a run of spaces.
fn string_literals(line: &str) -> Vec<&str> {
    let bytes = line.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'"' {
            i += 1;
            continue;
        }
        let start = i + 1;
        let mut j = start;
        while j < bytes.len() && bytes[j] != b'"' {
            j += if bytes[j] == b'\\' { 2 } else { 1 };
        }
        if j > bytes.len() {
            break;
        }
        out.push(&line[start..j.min(line.len())]);
        i = j + 1;
    }
    out
}

/// The run of spaces a dropped continuation left, if there is one.
fn lost_continuation(literal: &str) -> Option<&str> {
    let bytes = literal.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b' ' {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && bytes[i] == b' ' {
            i += 1;
        }
        // Interior: something before it and something after it. A leading run is
        // a literal that is *about* indentation, and a trailing one is a
        // deliberate separator.
        if i - start >= 3 && start > 0 && i < bytes.len() {
            return Some(&literal[start..i]);
        }
    }
    None
}

/// Names this guard does not ask about: trait methods and constructors, called through
/// the trait or through inference, where the textual search cannot see the caller.
const REACHED_BY_INFERENCE: &[&str] = &[
    "new",
    "default",
    "fmt",
    "from",
    "from_str",
    "clone",
    "eq",
    "cmp",
    "hash",
    "next",
    "serialize",
    "deserialize",
    "main",
    "drop",
    "into",
    "try_from",
    "as_ref",
    "add",
    "sub",
    "sum",
    "extend",
];

/// Every `pub fn` a domain crate exports is named somewhere other than its own
/// definition. The compiler does not report an unused `pub fn`, and one that states a
/// rule and has no caller is a rule nobody enforces.
///
/// A textual search: it can miss a dead function and never invents one. Doc comments and
/// Markdown count as references. Only the **tracked** prose is read, because CI builds a
/// clone without `concepts/`.
fn check_reach(root: &Path) -> Result<()> {
    let sources = rust_sources(root)?;
    let mut haystack = String::new();
    for file in &sources {
        haystack.push_str(&code_and_quoted(&std::fs::read_to_string(file)?));
    }
    // emobtest's bindings call the crates from outside the workspace: they
    // are callers, though nothing in them is held to having one.
    if let Ok(entries) = std::fs::read_dir(root.join("tools/emobtest/src")) {
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "rs") {
                haystack.push_str(&code_and_quoted(&std::fs::read_to_string(&path)?));
            }
        }
    }
    // Only the prose in backticks: a function name is also an English word.
    for file in prose_sources(root)? {
        if file.starts_with(root.join("concepts")) {
            continue;
        }
        haystack.push_str(&quoted_spans(&std::fs::read_to_string(&file)?));
    }

    let mut unreached = Vec::new();
    let mut checked = 0usize;
    for file in &sources {
        let relative = file
            .strip_prefix(root)
            .unwrap_or(file)
            .display()
            .to_string();
        if !relative.contains("/src/") {
            continue;
        }
        let text = std::fs::read_to_string(file)?;
        // The definitions inside a `#[cfg(test)]` module are the tests' own, and
        // a test helper nothing else calls is exactly what a test helper is.
        let body = text
            .split_once("\n#[cfg(test)]")
            .map_or(text.as_str(), |(head, _)| head);
        for (number, line) in body.lines().enumerate() {
            let Some(name) = public_fn_name(line) else {
                continue;
            };
            if REACHED_BY_INFERENCE.contains(&name) {
                continue;
            }
            checked += 1;
            if mentions(&haystack, name) <= 1 {
                unreached.push(format!(
                    "{relative}:{}: `{name}` is public and named nowhere but its own definition — \
                     a rule with no caller is a rule that is not enforced. Give it the caller it \
                     was written for, or delete it",
                    number + 1,
                ));
            }
        }
    }

    if !unreached.is_empty() {
        eprintln!("❌ public functions nothing reaches:");
        for problem in &unreached {
            eprintln!("   {problem}");
        }
        bail!("{} unreached public function(s)", unreached.len());
    }
    println!("🔗 check-reach: {checked} public functions, every one of them called");
    Ok(())
}
// ── check-docs ──────────────────────────────────────────────────────────────

/// What the public documents promise about the running system: a route a reader `curl`s
/// and a release they install.
///
/// A route is served when some router declares a path some code string names (a route, a
/// constant, a `format!` pattern) where `{param}` matches one segment. A release is real
/// when `git tag` lists `v<number>`. `concepts/` is not read.
fn check_docs(root: &Path) -> Result<()> {
    let mut routes = Vec::new();
    for file in rust_sources(root)? {
        // Every string in code that starts a `/v1/` path: a literal route, a
        // constant a router names, or a `format!` pattern whose `{…}` is one
        // segment.
        let text = code_only(&std::fs::read_to_string(&file)?);
        for piece in text.split("\"/v1/").skip(1) {
            if let Some(end) = piece.find('"') {
                routes.push(format!("/v1/{}", &piece[..end]));
            }
        }
    }
    let served = |path: &str| {
        let wanted: Vec<&str> = path.trim_end_matches('/').split('/').collect();
        routes.iter().any(|route| {
            let pattern: Vec<&str> = route.split('/').collect();
            pattern.len() == wanted.len()
                && pattern.iter().zip(&wanted).all(|(p, w)| {
                    p == w
                        || (p.starts_with('{') && p.ends_with('}'))
                        || (w.starts_with('{') || w.starts_with('<'))
                })
        })
    };
    // The releases are the changelog's dated headings (`## [0.4.0] - …`), not
    // `git tag`: a CI checkout is shallow and has no tags, and a guard that
    // passes only on a laptop is the failure this one exists to catch.
    let tags: BTreeSet<String> = std::fs::read_to_string(root.join("CHANGELOG.md"))
        .context("reading CHANGELOG.md")?
        .lines()
        .filter_map(|line| line.strip_prefix("## ["))
        .filter_map(|rest| rest.split_once("] - "))
        .map(|(version, _)| version.to_owned())
        .collect();

    let required = library_versions(&std::fs::read_to_string(root.join("Cargo.toml"))?);
    let mut problems = Vec::new();
    let (mut paths, mut releases, mut libraries) = (0usize, 0usize, 0usize);
    for file in prose_sources(root)? {
        if file.starts_with(root.join("concepts")) {
            continue;
        }
        let relative = file
            .strip_prefix(root)
            .unwrap_or(&file)
            .display()
            .to_string();
        let text = std::fs::read_to_string(&file)?;
        for (n, line) in text.lines().enumerate() {
            // Routes: every `/v1/…` the line names, up to the first character
            // a path does not hold.
            for piece in line.split("/v1/").skip(1) {
                let tail: String = piece
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || "-_/{}<>*%.".contains(*c))
                    .collect();
                let tail = tail.trim_end_matches(['.', '/']);
                if tail.is_empty() || tail.contains('*') && !tail.contains('{') {
                    continue;
                }
                let path = format!("/v1/{tail}");
                paths += 1;
                if !served(&path) {
                    problems.push(format!(
                        "{relative}:{}: {path} is served by no router",
                        n + 1
                    ));
                }
            }
            // Libraries: a table row naming a crate's crates.io page and a
            // version states what `Cargo.toml` requires (the architecture
            // page once named eebus 0.16 four releases after 0.19).
            if let Some((name, stated)) = library_row(line) {
                libraries += 1;
                match required.get(&name) {
                    Some(wanted) if *wanted == stated => {}
                    Some(wanted) => problems.push(format!(
                        "{relative}:{}: {name} {stated} is stated, Cargo.toml requires {wanted}",
                        n + 1
                    )),
                    None => problems.push(format!(
                        "{relative}:{}: {name} is not a workspace dependency",
                        n + 1
                    )),
                }
            }
            // Releases: "emob 0.4", "release 0.4.0", "0.4.0 release".
            let lower = line.to_ascii_lowercase();
            for marker in ["emob ", "release ", "released "] {
                for piece in lower.split(marker).skip(1) {
                    let number: String = piece
                        .chars()
                        .take_while(|c| c.is_ascii_digit() || *c == '.')
                        .collect();
                    let number = number.trim_end_matches('.');
                    if number.matches('.').count() == 0
                        || !number.starts_with("0.") && !number.starts_with("1.")
                    {
                        continue;
                    }
                    releases += 1;
                    let tagged = tags
                        .iter()
                        .any(|t| t == number || t.starts_with(&format!("{number}.")));
                    if !tagged {
                        problems.push(format!(
                            "{relative}:{}: emob {number} was never released (no dated heading in CHANGELOG.md)",
                            n + 1
                        ));
                    }
                }
            }
        }
    }
    // Links: a README's repository-relative link names a file that exists.
    // The site's own `@/` links are zola's to check; absolute URLs are not
    // fetched here.
    let mut links = 0usize;
    let mut readmes = vec![root.join("README.md"), root.join("CONTRIBUTING.md")];
    for top in ["crates", "services"] {
        for entry in std::fs::read_dir(root.join(top))? {
            let readme = entry?.path().join("README.md");
            if readme.exists() {
                readmes.push(readme);
            }
        }
    }
    for readme in &readmes {
        let text = std::fs::read_to_string(readme)?;
        let dir = readme.parent().unwrap_or(root);
        let relative = readme
            .strip_prefix(root)
            .unwrap_or(readme)
            .display()
            .to_string();
        for piece in text.split("](").skip(1) {
            let Some(end) = piece.find(')') else { continue };
            let target = piece[..end].split('#').next().unwrap_or_default().trim();
            if target.is_empty()
                || target.contains("://")
                || target.starts_with("mailto:")
                || target.contains(' ')
            {
                continue;
            }
            links += 1;
            if !dir.join(target).exists() {
                problems.push(format!("{relative}: the link {target} names no file"));
            }
        }
    }
    if !problems.is_empty() {
        for problem in &problems {
            eprintln!("   {problem}");
        }
        bail!(
            "{} documented claim(s) the code or the tags do not keep",
            problems.len()
        );
    }
    println!(
        "📖 check-docs: {paths} documented route(s), every one served; {releases} release(s) named, every one released; {libraries} library version(s), every one required; {links} README link(s), every one a file"
    );
    Ok(())
}

/// The workspace's dependency requirements: `name = "x.y"` or `name = { version = "x.y", … }`.
fn library_versions(manifest: &str) -> BTreeMap<String, String> {
    manifest
        .lines()
        .filter_map(|line| {
            let (name, rest) = line.split_once('=')?;
            let name = name.trim();
            if name.is_empty() || name.contains(' ') || name.starts_with('#') {
                return None;
            }
            let rest = rest.trim();
            let quoted = match rest.strip_prefix('"') {
                Some(quoted) => quoted,
                None => {
                    rest.strip_prefix('{')?
                        .split_once("version")?
                        .1
                        .split_once('"')?
                        .1
                }
            };
            let version = quoted.split('"').next()?;
            version
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_digit())
                .then(|| (name.to_owned(), version.to_owned()))
        })
        .collect()
}

/// A table row `| [`name`](https://crates.io/crates/name)… | x.y | … |`: the
/// crate and the version it states.
fn library_row(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("| [`")?;
    let (name, rest) = rest.split_once('`')?;
    if !rest.starts_with(&format!("](https://crates.io/crates/{name})")) {
        return None;
    }
    let version = rest.split('|').nth(1)?.trim();
    Some((name.to_owned(), version.to_owned()))
}

/// Every API the published prose names is one this workspace has: the root README, the
/// crate and service READMEs, and the site.
///
/// A path `A::B` counts when `A` is a type, enum, trait or module **this workspace
/// declares**, so `Vec::new` is left alone. `B` then has to appear in the workspace's own
/// source as a whole word. A textual search: it can miss a stale name and never invents
/// one. `concepts/` is not read; it also names what is gone.
fn check_api(root: &Path) -> Result<()> {
    let sources = rust_sources(root)?;
    let mut haystack = String::new();
    let mut declared: BTreeSet<String> = BTreeSet::new();
    for file in &sources {
        let text = std::fs::read_to_string(file)?;
        for line in text.lines() {
            if let Some(name) = declared_type_name(line) {
                declared.insert(name.to_owned());
            }
        }
        // Code only: a comment naming an API does not make it exist.
        haystack.push_str(&code_only(&text));
        haystack.push('\n');
    }

    let mut missing = Vec::new();
    let mut checked = 0usize;
    for file in prose_sources(root)? {
        if file.starts_with(root.join("concepts")) {
            continue;
        }
        let relative = file
            .strip_prefix(root)
            .unwrap_or(&file)
            .display()
            .to_string();
        let text = std::fs::read_to_string(&file)?;
        for (owner, name) in workspace_paths(&text, &declared) {
            checked += 1;
            if mentions(&haystack, &name) == 0 {
                missing.push(format!(
                    "{relative}: `{owner}::{name}` — `{owner}` is this workspace's and it has no \
                     `{name}`. A page that teaches an API the code does not have is the first \
                     thing a reader copies"
                ));
            }
        }
    }

    missing.dedup();
    if !missing.is_empty() {
        eprintln!("❌ documented APIs the workspace does not have:");
        for problem in &missing {
            eprintln!("   {problem}");
        }
        bail!("{} documented API(s) that do not exist", missing.len());
    }
    println!("🧭 check-api: {checked} documented API reference(s), every one of them real");
    Ok(())
}

/// The name a line declares, when it declares a public type, trait or module.
fn declared_type_name(line: &str) -> Option<&str> {
    let rest = line.trim_start().strip_prefix("pub ")?;
    let rest = rest
        .strip_prefix("struct ")
        .or_else(|| rest.strip_prefix("enum "))
        .or_else(|| rest.strip_prefix("trait "))
        .or_else(|| rest.strip_prefix("mod "))?;
    let end = rest.find(|c: char| !c.is_alphanumeric() && c != '_')?;
    (end > 0).then(|| &rest[..end])
}

/// Every `Owner::name` in a document whose owner this workspace declares, fenced code
/// blocks included.
fn workspace_paths(text: &str, declared: &BTreeSet<String>) -> Vec<(String, String)> {
    let bytes = text.as_bytes();
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';

    let mut out = Vec::new();
    let mut from = 0usize;
    while let Some(at) = text[from..].find("::") {
        let colons = from + at;
        from = colons + 2;

        // The identifier before the `::`, and the one after it.
        let mut start = colons;
        while start > 0 && word(bytes[start - 1]) {
            start -= 1;
        }
        let mut end = from;
        while end < bytes.len() && word(bytes[end]) {
            end += 1;
        }
        let owner = &text[start..colons];
        let name = &text[from..end];
        if owner.is_empty() || name.len() < 3 || !declared.contains(owner) {
            continue;
        }
        // A path that continues — `Foo::Bar::baz` — is answered by the pair that
        // starts at `Bar`, which the next iteration reaches.
        out.push((owner.to_owned(), name.to_owned()));
    }
    out.sort();
    out.dedup();
    out
}

/// Rust source with every comment removed: what [`check_api`] asks whether an item
/// exists. [`code_and_quoted`] is for whether anything refers to it.
fn code_only(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    for line in src.lines() {
        out.push_str(code_part(line));
        out.push('\n');
    }
    out
}

/// Rust source with its comments reduced to the parts that quote code: a name in
/// backticks or an intra-doc link is a reference, one in running prose an English word.
fn code_and_quoted(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    for line in src.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("//") {
            out.push_str(&quoted_spans(line));
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

/// Only what a text puts in backticks.
fn quoted_spans(text: &str) -> String {
    let mut out = String::new();
    for quoted in text.split('`').skip(1).step_by(2) {
        out.push_str(quoted);
        out.push('\n');
    }
    out
}

/// The name a line defines, when the line defines a public function.
fn public_fn_name(line: &str) -> Option<&str> {
    let rest = line.trim_start().strip_prefix("pub ")?;
    let rest = rest.strip_prefix("const ").unwrap_or(rest);
    let rest = rest.strip_prefix("async ").unwrap_or(rest);
    let rest = rest.strip_prefix("unsafe ").unwrap_or(rest);
    let rest = rest.strip_prefix("fn ")?;
    let end = rest.find(|c: char| !c.is_alphanumeric() && c != '_')?;
    Some(&rest[..end])
}

/// How many times a name appears as a whole word.
fn mentions(haystack: &str, name: &str) -> usize {
    let mut count = 0;
    let bytes = haystack.as_bytes();
    let mut from = 0;
    while let Some(at) = haystack[from..].find(name) {
        let start = from + at;
        let end = start + name.len();
        let before_ok = start == 0 || !is_word_byte(bytes[start - 1]);
        let after_ok = end == bytes.len() || !is_word_byte(bytes[end]);
        if before_ok && after_ok {
            count += 1;
        }
        from = end;
    }
    count
}

const fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// A type with a fallible constructor does not **derive** `Deserialize`.
///
/// `Energy::from_kwh` refuses a negative and `TokenRef::new` anything that is not a keyed
/// digest. A derived `Deserialize` restores the value without asking, and that is how
/// values arrive from a store, an outbox or a partner's document. It may still derive
/// `Serialize`.
///
/// The search is textual: a derive attribute above a `pub struct`/`pub enum`, and an
/// `impl` block for that name with a constructor that returns `Result`, in the same file.
fn check_constructors(root: &Path) -> Result<()> {
    let mut problems = Vec::new();
    let mut checked = 0usize;

    for file in rust_sources(root)? {
        let relative = file
            .strip_prefix(root)
            .unwrap_or(&file)
            .display()
            .to_string();
        if !relative.contains("/src/") {
            continue;
        }
        let text = std::fs::read_to_string(&file)?;
        let head = text
            .split_once("\n#[cfg(test)]")
            .map_or(text.as_str(), |(head, _)| head);
        for name in derived_deserialize_types(head) {
            checked += 1;
            // A type whose fields are all public can be built field by field, so a
            // validating deserialiser would protect nothing.
            if has_private_field(head, &name) && has_fallible_constructor(head, &name) {
                problems.push(format!(
                    "{relative}: `{name}` has a fallible constructor and **derives** \
                     `Deserialize`, so the rule the constructor states is not asked of a value \
                     that arrives from a store, an outbox or a partner. Write the impl and go \
                     through the constructor, as `Currency` and `ClockResolution` do"
                ));
            }
        }
    }

    if !problems.is_empty() {
        eprintln!("❌ constructors the wire walks past:");
        for problem in &problems {
            eprintln!("   {problem}");
        }
        bail!("{} derived deserialiser(s) past a rule", problems.len());
    }
    println!("🚪 check-constructors: {checked} derived deserialiser(s), none of them past a rule");
    Ok(())
}

/// Every type whose `Deserialize` is derived rather than written: a derive attribute and
/// the item it applies to, with only further attributes and comments between them.
fn derived_deserialize_types(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (index, line) in src.lines().enumerate() {
        // A comment that names the attribute is prose.
        if line.trim_start().starts_with("//") {
            continue;
        }
        if !line.contains("derive(") || !line.contains("Deserialize") {
            continue;
        }
        for following in src.lines().skip(index + 1) {
            let trimmed = following.trim_start();
            if trimmed.starts_with("#[") || trimmed.starts_with("//") || trimmed.is_empty() {
                continue;
            }
            if let Some(rest) = trimmed
                .strip_prefix("pub struct ")
                .or_else(|| trimmed.strip_prefix("pub enum "))
            {
                let name: String = rest
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                if !name.is_empty() {
                    out.push(name);
                }
            }
            break;
        }
    }
    out
}

/// Whether a type declares a field the outside cannot set. A tuple struct's field is
/// private unless it says otherwise; a named field is private unless it opens with `pub`.
fn has_private_field(src: &str, name: &str) -> bool {
    for opener in [
        format!("pub struct {name} {{"),
        format!("pub struct {name}("),
    ] {
        let Some(at) = src.find(&opener) else {
            continue;
        };
        let body_start = at + opener.len();
        let close = if opener.ends_with('(') { ')' } else { '}' };
        let Some(end) = src[body_start..].find(close) else {
            continue;
        };
        let body = &src[body_start..body_start + end];
        if opener.ends_with('(') {
            return !body.trim_start().starts_with("pub ");
        }
        return body
            .lines()
            .map(str::trim_start)
            .filter(|line| {
                !line.is_empty()
                    && !line.starts_with("//")
                    && !line.starts_with("#[")
                    && !line.starts_with("///")
            })
            .any(|line| !line.starts_with("pub "));
    }
    false
}

/// Whether a type's own `impl` block states a constructor that can refuse: an associated
/// function without `self` that returns `Result`, whatever its name.
fn has_fallible_constructor(src: &str, name: &str) -> bool {
    for body in impl_bodies(src, name) {
        for (at, _) in body.match_indices("pub ") {
            let rest = &body[at..];
            let Some(after_fn) = signature_after_fn(rest) else {
                continue;
            };
            let Some(open) = after_fn.find('(') else {
                continue;
            };
            // A method, not a constructor. Read past the borrow, the **named lifetime**
            // and the `mut`: `&'a self` is a receiver too.
            if takes_self(&after_fn[open + 1..]) {
                continue;
            }
            // …and one that can refuse says so in the arrow, which may sit a few
            // lines down on a wrapped signature.
            let head: String = after_fn.lines().take(8).collect::<Vec<_>>().join(" ");
            let Some(arrow) = head.find("->") else {
                continue;
            };
            if head[arrow..].trim_start().starts_with("-> Result") {
                return true;
            }
        }
    }
    false
}

/// Whether a parameter list begins with a receiver: `self`, `&self`, `&mut self`,
/// `mut self`, and every spelling with a named lifetime.
fn takes_self(params: &str) -> bool {
    let mut rest = params.trim_start();
    rest = rest.strip_prefix('&').unwrap_or(rest).trim_start();
    if rest.starts_with('\'') {
        // A named lifetime, up to the whitespace that ends it.
        rest = rest
            .split_once(char::is_whitespace)
            .map_or("", |(_, after)| after)
            .trim_start();
    }
    rest = rest.strip_prefix("mut ").unwrap_or(rest).trim_start();
    rest.starts_with("self")
}

/// The text of every `impl <name>` block in a file, brace-matched.
fn impl_bodies<'a>(src: &'a str, name: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let needle = format!("impl {name} ");
    let mut from = 0;
    while let Some(at) = src[from..].find(&needle) {
        let start = from + at;
        let Some(open) = src[start..].find('{') else {
            break;
        };
        let body_start = start + open + 1;
        let mut depth = 1usize;
        let mut end = body_start;
        for byte in src[body_start..].bytes() {
            if byte == b'{' {
                depth += 1;
            } else if byte == b'}' {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            end += 1;
        }
        out.push(&src[body_start..end.min(src.len())]);
        from = end.max(start + needle.len());
    }
    out
}

/// What follows `fn` in a `pub [const] [async] fn …` signature, if this is one.
fn signature_after_fn(rest: &str) -> Option<&str> {
    let rest = rest.strip_prefix("pub ")?;
    let rest = rest.strip_prefix("const ").unwrap_or(rest);
    let rest = rest.strip_prefix("async ").unwrap_or(rest);
    rest.strip_prefix("fn ")
}

fn check_graph(root: &Path) -> Result<()> {
    let mut problems = Vec::new();
    let mut checked = 0;

    for crate_name in PURE_CRATES {
        if !root.join("crates").join(crate_name).exists() {
            continue;
        }
        let output =
            std::process::Command::new(std::env::var("CARGO").as_deref().unwrap_or("cargo"))
                .current_dir(root)
                .args([
                    "tree",
                    "-p",
                    crate_name,
                    "--edges",
                    "normal",
                    "--all-features",
                    "--prefix",
                    "none",
                ])
                .output()
                .with_context(|| format!("running `cargo tree` for {crate_name}"))?;
        if !output.status.success() {
            bail!(
                "`cargo tree -p {crate_name}` failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        checked += 1;

        let tree = String::from_utf8_lossy(&output.stdout).into_owned();
        let names: BTreeSet<&str> = tree
            .lines()
            .filter_map(|line| line.split_whitespace().next())
            .collect();
        for (dependency, why) in AMBIENT {
            if names.contains(dependency) {
                problems.push(format!(
                    "{crate_name} depends on `{dependency}` — {why}. A crate that promises to be \
                     replayable cannot carry one, whatever it happens to call: see D181"
                ));
            }
        }
    }

    if !problems.is_empty() {
        for problem in &problems {
            eprintln!("  {problem}");
        }
        bail!(
            "{} domain crate dependency(s) reach ambient state",
            problems.len()
        );
    }
    println!(
        "🧊 check-graph: {checked} domain crate(s) carry no clock, socket or database in their dependency graphs"
    );
    Ok(())
}

/// Crates no build links: `rsa` has no constant-time private-key operation
/// (RUSTSEC-2023-0071) and `openidconnect` brings it in.
const NEVER_LINKED: [&str; 2] = ["rsa", "openidconnect"];

/// What is wrong in a dependency tree with one name per line. `released` holds the normal
/// and build edges, `tested` the dev edges too.
fn tree_problems(released: &str, tested: &str) -> Vec<String> {
    let names = |tree: &str| -> BTreeSet<String> {
        tree.lines()
            .filter_map(|line| line.split_whitespace().next())
            .map(str::to_owned)
            .collect()
    };
    let (released, tested) = (names(released), names(tested));
    let mut problems: Vec<String> = NEVER_LINKED
        .iter()
        .filter(|name| tested.contains(**name))
        .map(|name| format!("`{name}` is in the dependency tree"))
        .collect();
    if released.contains("ring") {
        problems
            .push("`ring` is linked outside tests: the estate's one backend is aws-lc-rs".into());
    }
    problems
}

/// Whether `cargo tree -e normal -f '{p} {f}'` shows `emob-service` with its local
/// identity provider.
fn local_idp_is_released(features: &str) -> bool {
    features.lines().any(|line| {
        let mut words = line.split_whitespace();
        words.next() == Some("emob-service")
            && words.any(|word| word.split(',').any(|f| f == "local-idp"))
    })
}

/// The one build that may carry the local identity provider: the estate tools,
/// whose demo signs everybody in there.
const TOOLS_BUILD: &str = "cargo build --release --locked -p xtask --features local-idp";

/// Whether the image's daemons are built in the default feature graph, which
/// has no local identity provider in it, and installed before the tools are.
fn daemons_are_built_plainly(dockerfile: &str) -> bool {
    let (daemons, tools) = dockerfile
        .split_once(TOOLS_BUILD)
        .unwrap_or((dockerfile, ""));
    let plain = |part: &str| !part.contains("local-idp") && !part.contains("features ");
    daemons.contains("cargo build --release --locked --workspace --bins")
        && daemons.contains("for service in services/*; do install")
        && !tools.contains("services/")
        && !tools.contains("cargo build")
        && plain(daemons)
        && plain(tools)
}

fn check_tree(root: &Path) -> Result<()> {
    let tree = |args: &[&str]| -> Result<String> {
        let output =
            std::process::Command::new(std::env::var("CARGO").as_deref().unwrap_or("cargo"))
                .current_dir(root)
                .args(["tree", "--workspace", "--prefix", "none"])
                .args(args)
                .output()
                .context("running `cargo tree`")?;
        if !output.status.success() {
            bail!(
                "`cargo tree` failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    };
    let mut problems = tree_problems(
        &tree(&["--all-features", "--edges", "normal,build"])?,
        &tree(&["--all-features"])?,
    );
    if local_idp_is_released(&tree(&["--edges", "normal", "--format", "{p} {f}"])?) {
        problems.push(
            "`emob-service` is built with `local-idp` by default: only xtask's own feature may turn it on"
                .into(),
        );
    }
    let dockerfile = std::fs::read_to_string(root.join("deploy/Dockerfile"))
        .context("reading deploy/Dockerfile")?;
    if !daemons_are_built_plainly(&dockerfile) {
        problems.push(
            "deploy/Dockerfile must build and install the daemons without features, before the \
             estate tools: only the tools may carry the local identity provider"
                .into(),
        );
    }
    if !problems.is_empty() {
        for problem in &problems {
            eprintln!("  {problem}");
        }
        bail!("{} problem(s) in what a release links", problems.len());
    }
    println!(
        "🌳 check-tree: no rsa, no openidconnect, ring in tests only, portald released without its local identity provider"
    );
    Ok(())
}

fn check_manifests(root: &Path) -> Result<()> {
    let crates_dir = root.join("crates");
    if !crates_dir.exists() {
        return Ok(());
    }
    let mut problems = Vec::new();
    let mut checked = 0;
    let mut publishable: Vec<String> = Vec::new();

    for entry in std::fs::read_dir(&crates_dir)? {
        let dir = entry?.path();
        let manifest = dir.join("Cargo.toml");
        if !manifest.exists() {
            continue;
        }
        checked += 1;
        let text = std::fs::read_to_string(&manifest)?;
        if !text
            .lines()
            .any(|l| l.trim_start().starts_with("publish") && l.contains("false"))
            && let Some(name) = dir.file_name().and_then(|n| n.to_str())
        {
            publishable.push(name.to_owned());
        }

        for field in ["readme", "description", "license", "repository", "keywords"] {
            let declared = text
                .lines()
                .any(|l| l.trim_start().starts_with(field) && l.contains('='));
            if !declared {
                problems.push(format!(
                    "{}: no `{field}`",
                    manifest.strip_prefix(root).unwrap_or(&manifest).display()
                ));
            }
        }

        if let Some(line) = text.lines().find(|l| l.trim_start().starts_with("readme"))
            && let Some(name) = line.split('=').nth(1)
        {
            {
                let name = name.trim().trim_matches('"');
                if !dir.join(name).exists() {
                    problems.push(format!(
                        "{}: readme = {name:?} does not exist",
                        manifest.strip_prefix(root).unwrap_or(&manifest).display()
                    ));
                }
            }
        }

        // The registry's own limits on `keywords` and `categories`: a field that breaks
        // one fails the upload, after the crates before it are published.
        let where_ = manifest.strip_prefix(root).unwrap_or(&manifest).display();
        if let Some(keywords) = array_field(&text, "keywords") {
            if keywords.len() > MAX_KEYWORDS {
                problems.push(format!(
                    "{where_}: {} keywords, and crates.io takes at most {MAX_KEYWORDS}",
                    keywords.len()
                ));
            }
            for keyword in &keywords {
                if keyword.chars().count() > MAX_KEYWORD_CHARS {
                    problems.push(format!(
                        "{where_}: keyword {keyword:?} is {} characters, and crates.io takes at most {MAX_KEYWORD_CHARS}",
                        keyword.chars().count()
                    ));
                }
                let shape = keyword
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphanumeric())
                    && keyword
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+'));
                if !shape {
                    problems.push(format!(
                        "{where_}: keyword {keyword:?} must begin with a letter or digit and hold only letters, digits, `_`, `-` or `+`"
                    ));
                }
            }
        }
        if let Some(categories) = array_field(&text, "categories")
            && categories.len() > MAX_CATEGORIES
        {
            problems.push(format!(
                "{where_}: {} categories, and crates.io takes at most {MAX_CATEGORIES}",
                categories.len()
            ));
        }
    }

    // The release workflow publishes every one of them. It has one step per crate, so
    // that a run that stops halfway can be resumed; the list is kept by hand.
    let release = root.join(".github/workflows/release.yml");
    if let Ok(workflow) = std::fs::read_to_string(&release) {
        for name in &publishable {
            // Each crate is one step: `./.github/publish.sh <crate>`, which
            // waits for a dependency the step before uploaded to reach the
            // index (the race that stopped 0.6.0 after `emob-core`).
            if !workflow.contains(&format!("publish.sh {name}\n")) {
                problems.push(format!(
                    ".github/workflows/release.yml never publishes `{name}`: a release that \
                     uploads some of the workspace succeeds, and the crates it skipped are \
                     indistinguishable from crates nobody wrote"
                ));
            }
        }
    }

    if !problems.is_empty() {
        eprintln!("❌ manifests that cannot be published:");
        for p in &problems {
            eprintln!("   {p}");
        }
        bail!("{} manifest problem(s)", problems.len());
    }
    println!(
        "📦 check-manifests: {checked} crate(s) can be packaged, and the release publishes all {} \
         that are publishable",
        publishable.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn check_edge_finds_a_version_outside_a_comment_and_a_test() {
        let source = "// VersionNumber::V2_2_1 in prose\n#[cfg(test)]\nlet v = VersionNumber::V2_2_1;\n#[cfg(test)]\nmod tests { use VersionNumber; }\n";
        let found = super::version_names(source);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0, 3);
    }

    #[test]
    fn check_words_finds_each_word_in_any_case() {
        for word in super::GONE {
            let text = format!("fine\nsee `{}` here\n", word.to_uppercase());
            assert_eq!(super::gone_words(&text), [(2, word)]);
        }
        assert!(super::gone_words("an accounting system, a customer signs in").is_empty());
    }

    #[test]
    fn check_tree_names_what_a_release_must_not_link() {
        use super::{TOOLS_BUILD, daemons_are_built_plainly, local_idp_is_released, tree_problems};
        let clean =
            "portald v0.18.0 (/src/services/portald)\njsonwebtoken v10.0.0\naws-lc-rs v1.13.0\n";
        assert!(tree_problems(clean, &format!("{clean}ring v0.17.14\n")).is_empty());
        // `ring` in a released binary, and either refused crate anywhere.
        let linked = format!("{clean}ring v0.17.14 (*)\n");
        assert_eq!(tree_problems(&linked, &linked).len(), 1);
        for name in ["rsa", "openidconnect"] {
            let tested = format!("{clean}{name} v1.0.0\n");
            let problems = tree_problems(clean, &tested);
            assert_eq!(problems.len(), 1, "{name}");
            assert!(problems[0].contains(name));
        }
        // A name that only contains one is another crate.
        assert!(
            tree_problems("ring-compat v0.8.0\nspring v1.0.0\n", "rsa-der v0.3.0\n").is_empty()
        );

        assert!(!local_idp_is_released(
            "emob-service v0.18.0 (/src/crates/emob-service) \nxtask v0.18.0 (/src/xtask) local-idp\n"
        ));
        assert!(local_idp_is_released(
            "emob-service v0.18.0 (/src/crates/emob-service) default,local-idp\n"
        ));
        assert!(local_idp_is_released(
            "emob-service v0.18.0 (/src/crates/emob-service) local-idp (*)\n"
        ));

        let daemons = "RUN cargo build --release --locked --workspace --bins \\\n \
             && for service in services/*; do install \"$service\" /out/bin/; done";
        let image = format!("{daemons} \\\n && {TOOLS_BUILD} \\\n && install xtask /out/bin/\n");
        assert!(daemons_are_built_plainly(&image));
        assert!(daemons_are_built_plainly(daemons));
        for broken in [
            image.replace("--bins", "--bins --all-features "),
            image.replace("--bins", "--bins --features xtask/local-idp"),
            // Daemons installed after the tools' build may be the ones it linked.
            format!("{image} && for service in services/*; do install \"$service\"; done\n"),
            format!("{image} && cargo build --release -p portald\n"),
            "RUN cargo build --release -p portald\n".to_owned(),
        ] {
            assert!(!daemons_are_built_plainly(&broken), "{broken}");
        }
    }

    #[test]
    fn wire_adapter_recognizes_reordered_serde_options() {
        assert!(super::has_wire_adapter(
            r#"#[serde(default, skip_serializing_if="Option::is_none", with="time::serde::rfc3339::option")]"#
        ));
        assert!(super::has_wire_adapter(
            r#"#[cfg_attr(feature="serde", serde(default, with="date"))]"#
        ));
        assert!(!super::has_wire_adapter(r#"#[serde(rename="serde(with")]"#));
    }

    use super::*;

    #[test]
    fn float_detection_is_token_aware() {
        assert!(find_type_token("let x: f64 = 1.0;", "f64").is_some());
        assert!(find_type_token("(f64, f64)", "f64").is_some());
        assert!(find_type_token("Decimal::from_f64(x)", "f64").is_some());

        // `try_from` takes an `f64` without naming it, so `no_floats` checks it by name.
        assert!(find_type_token("Decimal::try_from(x)", "f64").is_none());
        assert!(find_type_token("Decimal::try_from(value)", "Decimal::try_from").is_some());
        assert!(
            find_type_token(
                "Decimal::try_from_i128_with_scale(value, 2)",
                "Decimal::try_from"
            )
            .is_none()
        );
        // …but not a substring of a longer identifier.
        assert!(find_type_token("let sf64x = 1;", "f64").is_none());
        assert!(find_type_token("my_f64_helper()", "f64").is_none());
        assert!(find_type_token("let float64 = 1;", "f64").is_none());
    }

    #[test]
    fn a_manifest_field_that_exists_can_still_be_rejected_on_upload() {
        // The limits are the registry's, enforced server-side, one crate at a
        // time — so a keyword three characters too long fails the *upload*,
        // after every crate published ahead of it has already spent its version.
        assert_eq!(
            array_field(r#"keywords = ["ev-charging", "afir"]"#, "keywords"),
            Some(vec!["ev-charging".to_owned(), "afir".to_owned()])
        );
        // …written across several lines, which is how a long list is kept
        // readable and is exactly where a text guard usually stops looking.
        assert_eq!(
            array_field(
                "keywords = [\n  \"ocmf\",\n  \"eichrecht\",\n]\n",
                "keywords"
            ),
            Some(vec!["ocmf".to_owned(), "eichrecht".to_owned()])
        );
        assert_eq!(array_field("description = \"x\"", "keywords"), None);

        // The one that got through: 23 characters against a limit of 20.
        assert!("charging-infrastructure".chars().count() > MAX_KEYWORD_CHARS);
    }

    #[test]
    fn a_citation_is_told_apart_from_a_doc_link_and_an_array() {
        // The guard's second half only works if this is tight: a false
        // positive fails the build over a Rust doc link, which is how a guard
        // gets switched off rather than fixed.
        assert_eq!(
            citation_phrases("see [MessEG §33] for this"),
            ["MessEG §33"]
        );
        assert_eq!(citation_phrases("`[OCMF Tab. 25]`"), ["OCMF Tab. 25"]);
        assert_eq!(
            citation_phrases("[DA-656 Anh. 2.1.1] and [AFIR Art. 5(1)]"),
            ["DA-656 Anh. 2.1.1", "AFIR Art. 5(1)"]
        );

        for not_a_citation in [
            "[`Self::foo`] links to a method",
            "let bytes: [u8; 32] = digest;",
            "[a markdown link](https://example.com)",
            "[lower case prose]",
            "an unclosed [bracket",
            "[MessEG] with no section marker",
        ] {
            assert!(
                citation_phrases(not_a_citation).is_empty(),
                "{not_a_citation:?} is not a citation"
            );
        }
    }

    #[test]
    fn a_count_written_in_words_is_read_as_a_number() {
        // The spellings the documents actually use, including the article that
        // stands in for the multiplier.
        assert_eq!(
            words_to_number("A hundred and seventy-four things"),
            Some(174)
        );
        assert_eq!(
            words_to_number("Two hundred and thirteen things"),
            Some(213)
        );
        assert_eq!(words_to_number("## Ten rules this design"), Some(10));
        assert_eq!(words_to_number("## Nine rules"), Some(9));
        assert_eq!(words_to_number("Twenty-one entries"), Some(21));
        // …and prose with no count in it is not a count of zero.
        assert_eq!(
            words_to_number("Each is now a test rather than a paragraph."),
            None
        );
    }

    #[test]
    fn a_section_intro_is_not_an_entry() {
        // `**D34–D40 came from …**` introduces a run; `**D34 — …**` is one of them.
        let text = "\
**D34–D40 came from running a record this workspace did not write.** Every test
**D34 — secp192r1 is not a legacy curiosity.** The reference
**D35 — Something else.** More
not a decision at all
";
        assert_eq!(decision_numbers(text), vec![34, 35]);
    }

    #[test]
    fn the_rule_list_is_read_with_its_heading() {
        let text = "\
## Ten rules this design keeps re-learning

Some prose.

1. **First.** Body
   continued.
2. **Second.** Body

## Feedback to sibling crates
3. **Not a rule — this is past the section.**
";
        let (heading, items) = numbered_rules(text);
        assert_eq!(heading, Some(10));
        assert_eq!(items, vec![1, 2], "the list stops at the next heading");
    }

    #[test]
    fn comments_are_prose_not_code() {
        assert_eq!(code_part("// an f64 would round here"), "");
        assert_eq!(code_part("    /// f64 is forbidden"), "");
        assert_eq!(code_part("let x = 1; // f64"), "let x = 1; ");
        assert_eq!(code_part("let x: u8 = 1;"), "let x: u8 = 1;");
    }

    #[test]
    fn a_constructor_is_told_apart_from_a_method_by_its_first_parameter() {
        // Named by shape, not by a list of names: `Energy::from_kwh` and
        // `ClockResolution::stated` are constructors that can refuse.
        let src = "\
impl Energy {
    pub fn from_kwh(kwh: Decimal) -> Result<Self, QuantityError> { }
}
impl Money {
    pub fn checked_add(self, rhs: Self) -> Result<Self, QuantityError> { }
}
impl Plain {
    pub fn new(v: u8) -> Self { }
}
";
        assert!(has_fallible_constructor(src, "Energy"));
        assert!(
            !has_fallible_constructor(src, "Money"),
            "a method that can fail is not a constructor"
        );
        assert!(
            !has_fallible_constructor(src, "Plain"),
            "a constructor that cannot refuse states no rule"
        );
    }

    #[test]
    fn a_bag_of_public_fields_has_no_door_to_guard() {
        // A type anybody can build field by field gains nothing from a validating
        // deserialiser.
        let src = "\
pub struct Energy(Decimal);
pub struct Wrapper(pub Decimal);
pub struct Hidden {
    /// A doc comment.
    #[serde(default)]
    inner: u8,
    pub shown: u8,
}
pub struct Open {
    pub a: u8,
    pub b: u8,
}
";
        assert!(has_private_field(src, "Energy"));
        assert!(!has_private_field(src, "Wrapper"));
        assert!(has_private_field(src, "Hidden"));
        assert!(!has_private_field(src, "Open"));
    }

    #[test]
    fn a_derive_names_the_item_it_sits_above() {
        let src = "\
#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = \"snake_case\")]
pub enum Kind { A }

#[derive(Debug, Clone)]
pub struct NotDeserialised;

#[derive(serde::Deserialize)]
fn not_an_item() {}
";
        assert_eq!(derived_deserialize_types(src), vec!["Kind".to_owned()]);
    }

    #[test]
    fn a_public_function_is_recognised_however_it_is_qualified() {
        assert_eq!(
            public_fn_name("    pub fn split(&self) -> u8 {"),
            Some("split")
        );
        assert_eq!(
            public_fn_name("    pub const fn is_zero(self) -> bool {"),
            Some("is_zero")
        );
        assert_eq!(public_fn_name("pub async fn serve() {"), Some("serve"));
        // Not a definition, not a `pub fn`, and not this guard's business.
        assert_eq!(public_fn_name("    fn seconds_where(&self) -> u64 {"), None);
        assert_eq!(public_fn_name("    pub(crate) fn hidden() {"), None);
        assert_eq!(public_fn_name("    pub struct Thing {"), None);
        assert_eq!(public_fn_name("// pub fn in a comment"), None);
    }

    #[test]
    fn a_name_is_reached_only_as_a_whole_word() {
        // The failure a substring search would produce is the wrong direction:
        // `split` inside `splitter` would report a caller that is not one, and
        // the guard would pass over a function nothing calls.
        assert_eq!(mentions("fn split(); split(); splitter();", "split"), 2);
        assert_eq!(mentions("resplit(); split_at();", "split"), 0);
        assert_eq!(mentions("`split`", "split"), 1, "prose counts");
        assert_eq!(mentions("", "split"), 0);
    }

    #[test]
    fn a_test_binary_names_the_target_it_was_built_from() {
        // The hash is the last `-` segment and a target name may hold its own,
        // which is why this splits from the right rather than the left.
        assert_eq!(
            running_target("unittests src/lib.rs (target/debug/deps/emob_core-7edb93fa697813a7)")
                .as_deref(),
            Some("emob_core")
        );
        assert_eq!(
            running_target("tests/the_other_hat.rs (target/debug/deps/the_other_hat-cc9b7c27c3e4)")
                .as_deref(),
            Some("the_other_hat")
        );
        // A doc-test section carries no parenthesised path, and belongs to no
        // row: `enumerate_suite` recognises it by its own prefix and this by
        // returning nothing rather than a wrong owner.
        assert_eq!(running_target("Doc-tests emob_core"), None);
    }

    #[test]
    fn a_rows_verdict_is_read_only_where_it_opens_with_a_count() {
        // Only the leading count is taken, and a row that does not state one is a
        // finding.
        assert_eq!(
            stated_row_count("127 tests — 124 in the crate, 3 more"),
            Some(127)
        );
        assert_eq!(stated_row_count("20 tests over 2,594 lines"), Some(20));
        assert_eq!(stated_row_count("39 tests"), Some(39));
        assert_eq!(stated_row_count("124 + 3 agreeing with the kit"), None);
        assert_eq!(stated_row_count("published"), None);
    }

    #[test]
    fn a_table_row_is_split_on_the_pipes_that_separate_it() {
        // The outer pipes delimit rather than separate, so a three-column row
        // is three cells and not five.
        assert_eq!(table_cells("| a | b | c |").len(), 3);
        assert_eq!(table_cells("|---|---|---|").len(), 3);
        // A cell in this workspace routinely carries a pipe inside a code span
        // — `f32`/`f64`, `a|b` — and one escaped in prose.
        assert_eq!(table_cells("| `a|b` | c |").len(), 2);
        assert_eq!(table_cells(r"| a \| b | c |").len(), 2);
        // A backslash **inside** a code span is content, not an escape.
        assert_eq!(table_cells(r"| `\` | the escape | a cell |").len(), 3);
        // And the shape the guard exists for: a cell that belongs to the row
        // above, which Markdown renders by dropping it.
        assert_eq!(table_cells("| a | b | c | d |").len(), 4);
    }

    #[test]
    fn a_rows_subject_is_the_first_crate_it_names() {
        // The service rows carry their state marker in the same cell — `` `csmsd`
        // ✅ `` — so the name is the backticked token and not the whole cell.
        assert_eq!(backticked(" `emob-core` "), Some("emob-core"));
        assert_eq!(backticked(" `csmsd` ✅ "), Some("csmsd"));
        assert_eq!(backticked(" Crate "), None);
    }
}
