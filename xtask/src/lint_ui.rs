//! `lint-ui`: the stack design's lint over emob's own page sources.
//!
//! Every colour, size of type and duration on a page is a token of the
//! umbrella's `stack.css`, which is copied unchanged and so exempt. The lint
//! refuses, in emob's own stylesheets:
//!
//! - a raw colour: `#…`, `rgb(`, `hsl(` and their kin, or a named colour;
//! - a raw duration: a number of `s` or `ms`;
//! - a font size off the ramp: `font-size` other than `var(--text-…)`, and a
//!   `font` shorthand other than `inherit`;
//! - a custom property that redefines a token of `stack.css`;
//!
//! and, in the Rust and JavaScript that write pages:
//!
//! - an inline `style=` attribute (the policy's `style-src 'self'` refuses it
//!   anyway, and a raw value would hide there);
//! - an `aria-label` that is a string literal rather than a value from the
//!   catalogue (`Lang::pick`, a catalogue function) or the data it names.

use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Result, bail};

/// The stack's own file: generated upstream, copied unchanged, never linted.
const EXEMPT: &str = "stack.css";

/// Colour functions a stack token replaces.
const COLOUR_FUNCTIONS: [&str; 10] = [
    "rgb(", "rgba(", "hsl(", "hsla(", "hwb(", "lab(", "lch(", "oklab(", "oklch(", "color(",
];

/// Named colours a hand reaches for; `transparent`, `currentColor` and
/// `inherit` are no colour of their own and stay allowed.
const NAMED: [&str; 24] = [
    "black", "white", "red", "green", "blue", "gray", "grey", "orange", "yellow", "purple", "pink",
    "brown", "navy", "silver", "maroon", "teal", "olive", "lime", "aqua", "fuchsia", "cyan",
    "magenta", "gold", "indigo",
];

/// Runs the lint over the workspace.
pub fn lint_ui(root: &Path) -> Result<()> {
    let stack = std::fs::read_to_string(root.join("crates/emob-service/src").join(EXEMPT))
        .map_err(|e| {
            anyhow::anyhow!(
                "lint-ui reads the stack's tokens from crates/emob-service/src/{EXEMPT}: {e}"
            )
        })?;
    let tokens = stack_tokens(&stack);
    let mut problems = Vec::new();
    let mut checked = 0;
    for dir in ["crates", "services", "xtask/src/demo"] {
        let mut files = Vec::new();
        walk(&root.join(dir), &mut files);
        files.sort();
        for path in files {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let relative = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .display()
                .to_string();
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let found = if name == EXEMPT || name == "tests.rs" {
                continue;
            } else if name.ends_with(".css") {
                css(&text, &tokens)
            } else if relative.contains("/src/")
                && (name.ends_with(".rs") || name.ends_with(".js"))
                && writes_pages(&text)
            {
                source(&text)
            } else {
                continue;
            };
            checked += 1;
            problems.extend(
                found
                    .into_iter()
                    .map(|(line, what)| format!("{relative}:{line}: {what}")),
            );
        }
    }
    if !problems.is_empty() {
        let mut out = String::new();
        for problem in &problems {
            let _ = writeln!(out, "  {problem}");
        }
        bail!(
            "lint-ui: {} finding(s) — use a stack token or a catalogue word:\n{out}",
            problems.len()
        );
    }
    println!(
        "✓ lint-ui: {checked} page sources and stylesheets take every colour, type size and duration from stack.css, and every aria-label from the catalogue"
    );
    Ok(())
}

fn walk(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if path.is_dir() {
            if !matches!(
                name.as_ref(),
                "target" | "tests" | "fixtures" | "node_modules"
            ) {
                walk(&path, out);
            }
        } else {
            out.push(path);
        }
    }
}

/// A source writes pages when it writes markup or a page's script.
fn writes_pages(text: &str) -> bool {
    text.contains("emob_service::ui")
        || text.contains("ui::page")
        || text.contains("document.")
        || text.contains("aria-label")
        || text.contains("style=")
}

/// The line `at` (a byte offset) is on, counted from 1.
fn line_of(text: &str, at: usize) -> usize {
    text[..at].matches('\n').count() + 1
}

/// The custom properties `stack.css` defines: `--accent`, `--text-body`, ….
fn stack_tokens(stack: &str) -> Vec<String> {
    let mut tokens: Vec<String> = stack
        .lines()
        .filter_map(|line| line.trim().strip_prefix("--"))
        .filter_map(|rest| rest.split_once(':'))
        .map(|(name, _)| format!("--{}", name.trim()))
        .collect();
    tokens.sort();
    tokens.dedup();
    tokens
}

/// Findings in a stylesheet.
fn css(text: &str, tokens: &[String]) -> Vec<(usize, String)> {
    // Comments go, with their newlines kept so lines still count.
    let mut plain = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("/*") {
        plain.push_str(&rest[..start]);
        let end = rest[start..]
            .find("*/")
            .map_or(rest.len(), |end| start + end + 2);
        plain.extend(
            rest[start..end]
                .chars()
                .map(|c| if c == '\n' { '\n' } else { ' ' }),
        );
        rest = &rest[end..];
    }
    plain.push_str(rest);

    let mut found = Vec::new();
    let mut start = 0;
    for (at, c) in plain.char_indices() {
        if !matches!(c, '{' | '}' | ';') {
            continue;
        }
        let piece = &plain[start..at];
        let offset = start + (piece.len() - piece.trim_start().len());
        start = at + 1;
        // A piece before `{` is a selector or an at-rule, never a declaration.
        if c == '{' {
            continue;
        }
        if let Some((property, value)) = piece.trim().split_once(':') {
            let property = property.trim().to_ascii_lowercase();
            if property.is_empty() {
                continue;
            }
            if tokens.contains(&property) {
                found.push((
                    line_of(&plain, offset),
                    format!("`{property}` redefines a stack token"),
                ));
            }
            for what in declaration(&property, value.trim()) {
                found.push((line_of(&plain, offset), what));
            }
        }
    }
    found
}

/// What is wrong with one declaration.
fn declaration(property: &str, value: &str) -> Vec<String> {
    let mut found = Vec::new();
    let lower = value.to_ascii_lowercase();
    if let Some(hash) = lower.find('#') {
        let digits = lower[hash + 1..]
            .chars()
            .take_while(char::is_ascii_hexdigit)
            .count();
        if matches!(digits, 3 | 4 | 6 | 8) {
            found.push(format!("raw colour in `{property}: {value}`"));
        }
    }
    if COLOUR_FUNCTIONS.iter().any(|f| lower.contains(f)) {
        found.push(format!("raw colour in `{property}: {value}`"));
    }
    let colour_property = [
        "color",
        "background",
        "border",
        "outline",
        "fill",
        "stroke",
        "shadow",
    ]
    .iter()
    .any(|p| property.contains(p));
    let words: Vec<&str> = lower
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '-'))
        .filter(|w| !w.is_empty())
        .collect();
    if colour_property && words.iter().any(|w| NAMED.contains(w)) {
        found.push(format!("named colour in `{property}: {value}`"));
    }
    if words.iter().any(|w| duration(w)) {
        found.push(format!("raw duration in `{property}: {value}`"));
    }
    let on_ramp = lower.starts_with("var(--text-") && !lower.contains("line-height");
    if property == "font-size" && !(on_ramp || lower == "inherit") {
        found.push(format!("font size off the ramp: `{property}: {value}`"));
    }
    if property == "font" && lower != "inherit" {
        found.push(format!(
            "`font` shorthand `{value}`: set `font-size: var(--text-…)` and the family from the stack"
        ));
    }
    found
}

/// `120ms`, `0.2s`, `3s`: a number of seconds or milliseconds.
fn duration(word: &str) -> bool {
    let number = word
        .strip_suffix("ms")
        .or_else(|| word.strip_suffix('s'))
        .unwrap_or("");
    !number.is_empty()
        && number.chars().all(|c| c.is_ascii_digit() || c == '.')
        && number.chars().any(|c| c.is_ascii_digit())
}

/// Findings in Rust or JavaScript that writes pages. A Rust file's tests
/// (from `#[cfg(test)]` on) assert markup and are not read.
fn source(text: &str) -> Vec<(usize, String)> {
    let end = text.find("#[cfg(test)]").unwrap_or(text.len());
    let code = &text[..end];
    let mut found = Vec::new();
    for (at, _) in code.match_indices("style=") {
        // `<style>` is an element, and `data-style=` someone else's word.
        let before = code[..at].chars().next_back();
        if matches!(before, Some(c) if c.is_ascii_alphanumeric() || c == '-') {
            continue;
        }
        found.push((
            line_of(code, at),
            "inline `style=`: a page's look lives in ui.css, in stack tokens".to_owned(),
        ));
    }
    for (at, _) in code.match_indices("aria-label") {
        let rest = &code[at + "aria-label".len()..];
        // `aria-label="…"`, `aria-label=\"…\"`, and `setAttribute("aria-label", "…")`.
        let value = if let Some(rest) = rest.strip_prefix('=') {
            rest.trim_start_matches('\\')
                .strip_prefix(['"', '\''])
                .map(|v| v.trim_start_matches('\\'))
        } else if let Some(rest) = rest
            .strip_prefix("\", ")
            .or_else(|| rest.strip_prefix("', "))
        {
            rest.strip_prefix(['"', '\''])
        } else {
            None
        };
        let Some(value) = value else { continue };
        let literal =
            !(value.starts_with('{') || value.starts_with("${") || value.starts_with('"'));
        if literal {
            let shown: String = value
                .chars()
                .take_while(|c| !matches!(c, '"' | '\\' | '\''))
                .collect();
            found.push((
                line_of(code, at),
                format!(
                    "aria-label \"{shown}\" is a literal: take it from the catalogue (Lang::pick)"
                ),
            ));
        }
    }
    for (at, _) in code.match_indices("ariaLabel") {
        let rest = code[at + "ariaLabel".len()..].trim_start();
        if rest
            .strip_prefix('=')
            .is_some_and(|v| v.trim_start().starts_with(['"', '\'']))
        {
            found.push((
                line_of(code, at),
                "ariaLabel set to a literal: take it from the catalogue".to_owned(),
            ));
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKENS: &str =
        ":root {\n  --accent: light-dark(#0b6e66, #34d1bf);\n  --text-body: 13px;\n}";

    fn css_findings(text: &str) -> Vec<String> {
        css(text, &stack_tokens(TOKENS))
            .into_iter()
            .map(|(_, what)| what)
            .collect()
    }

    #[test]
    fn a_redefined_stack_token_and_an_own_raw_token_are_refused() {
        let found = css_findings(
            ":root { --accent: var(--done); --good: #1f7a3a; --tone: var(--critical); }",
        );
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found[0].contains("`--accent` redefines a stack token"));
        assert!(found[1].contains("raw colour in `--good: #1f7a3a`"));
    }

    #[test]
    fn a_stylesheet_in_stack_tokens_passes() {
        let ok = "/* #fff in a comment, 120ms too */\n\
                  #notes summary, a:hover { color: var(--accent); background: transparent; }\n\
                  .x { font-size: var(--text-callout); font: inherit; border: 1px solid currentColor; }\n\
                  @media (max-width: 58rem) { .y { stroke-opacity: 0.45; width: 1.5px; } }";
        assert_eq!(css_findings(ok), Vec::<String>::new());
    }

    #[test]
    fn a_raw_colour_is_refused() {
        for bad in [
            ".a { color: #b8410f; }",
            ".a { background: #fff }",
            ".a { box-shadow: 0 8px 24px rgb(0 0 0 / .2); }",
            ".a { color: hsl(10 50% 50%); }",
            ".a { border-color: white; }",
        ] {
            let found = css_findings(bad);
            assert_eq!(found.len(), 1, "{bad}: {found:?}");
            assert!(found[0].contains("colour"), "{bad}: {found:?}");
        }
    }

    #[test]
    fn a_raw_duration_is_refused() {
        for bad in [
            ".a { transition: opacity 120ms; }",
            ".a { animation-delay: .2s; }",
        ] {
            let found = css_findings(bad);
            assert_eq!(found.len(), 1, "{bad}: {found:?}");
            assert!(found[0].contains("duration"), "{bad}: {found:?}");
        }
        assert!(
            css_findings(".a { transition: opacity var(--dur-fade) var(--ease-out); }").is_empty()
        );
    }

    #[test]
    fn a_font_size_off_the_ramp_is_refused() {
        for bad in [
            ".a { font-size: .85rem; }",
            ".a { font-size: 14px; }",
            ".a { font: 600 1rem/1.7 ui-monospace, monospace; }",
            ".a { font-size: var(--text-title1--line-height); }",
        ] {
            let found = css_findings(bad);
            assert_eq!(found.len(), 1, "{bad}: {found:?}");
            assert!(found[0].contains("font"), "{bad}: {found:?}");
        }
    }

    #[test]
    fn the_finding_names_its_line() {
        let found = css(".a {\n  color: var(--text);\n  color: #000;\n}", &[]);
        assert_eq!(found[0].0, 3);
    }

    #[test]
    fn a_literal_aria_label_and_an_inline_style_are_refused() {
        let page = r##"format!("<a aria-label=\"Search\" href=\"/\">")
            format!("<a aria-label=\"{label}\">", label = lang.pick("Suche", "Search"))
            r#"<nav aria-label="Workspaces">"#
            el.setAttribute("aria-label", "Close");
            el.setAttribute("aria-label", text);
            el.ariaLabel = "Close";
            out.innerHTML = `<b aria-label="${word}">`;
            format!("<p style=\"color: red\">")
            "<style>{css}</style>""##;
        let found: Vec<String> = source(page).into_iter().map(|(_, what)| what).collect();
        assert_eq!(found.len(), 5, "{found:#?}");
        assert!(found.iter().any(|f| f.contains("\"Search\"")));
        assert!(found.iter().any(|f| f.contains("\"Workspaces\"")));
        assert!(found.iter().any(|f| f.contains("\"Close\"")));
        assert!(found.iter().any(|f| f.contains("ariaLabel")));
        assert!(found.iter().any(|f| f.contains("style=")));
    }

    #[test]
    fn a_rust_file_s_tests_are_not_read() {
        let page = "fn page() {}\n#[cfg(test)]\nmod tests { const X: &str = \"aria-label=\\\"Close\\\"\"; }";
        assert!(source(page).is_empty());
    }
}
