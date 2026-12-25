//! `emob accounts import`: another ledger's open items as the account system's
//! import body.
//!
//! The account system (konto) proves an import by its total, so this refuses
//! before it: a file whose items do not sum to `--total` writes nothing.

use std::collections::BTreeMap;
use std::str::FromStr as _;

use rust_decimal::Decimal;
use serde_json::{Value, json};
use time::macros::format_description;

const HEADER: &str = "account,key,contract,due,amount,text";

/// What was asked on the command line.
pub struct Import<'a> {
    pub id: &'a str,
    pub on: &'a str,
    pub total: &'a str,
}

fn day(text: &str) -> Option<String> {
    time::Date::parse(text, format_description!("[year]-[month]-[day]"))
        .ok()
        .map(|_| text.to_owned())
}

/// A decimal to the cent, with `EUR` after it or no currency at all.
fn amount(text: &str) -> Result<Decimal, String> {
    let (number, currency) = text
        .trim()
        .split_once(' ')
        .map_or((text.trim(), None), |(n, c)| (n, Some(c.trim())));
    if let Some(currency) = currency.filter(|c| *c != "EUR") {
        return Err(format!(
            "currency {currency}: the account system keeps EUR only"
        ));
    }
    let exact = !number.contains(['e', 'E', '+']) && !number.is_empty();
    Decimal::from_str(number)
        .ok()
        .filter(|value| exact && value.scale() <= 2)
        .ok_or_else(|| format!("{number:?} is not an amount to the cent"))
}

/// `emob:<kind>/<id>`: an engine names only its own contracts.
fn own_contract(text: &str) -> bool {
    text.strip_prefix("emob:")
        .and_then(|rest| rest.split_once('/'))
        .is_some_and(|(kind, id)| {
            kind.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
                && kind
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                && !id.is_empty()
                && !id.chars().any(char::is_whitespace)
        })
}

/// One CSV record's fields, as RFC 4180 section 2 has them; a quoted field doubles its quotes.
fn fields(line: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut field = String::new();
    let mut chars = line.chars().peekable();
    let mut quoted = false;
    loop {
        match chars.next() {
            Some('"') if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                field.push('"');
            }
            Some('"') if quoted => {
                quoted = false;
                if !matches!(chars.peek(), None | Some(',')) {
                    return None;
                }
            }
            Some('"') if field.is_empty() => quoted = true,
            Some(',') if !quoted => out.push(std::mem::take(&mut field)),
            Some(c) => field.push(c),
            None if quoted => return None,
            None => {
                out.push(field);
                return Some(out);
            }
        }
    }
}

/// The import body, or the first refusal with its line.
///
/// # Errors
/// A malformed record, a foreign contract or currency, a repeated key, and
/// items that do not sum to the stated total.
pub fn body(import: &Import<'_>, csv: &str) -> Result<Value, String> {
    if import.id.trim().is_empty() {
        return Err("--id is empty".into());
    }
    let on = day(import.on).ok_or_else(|| format!("--on {:?} is not YYYY-MM-DD", import.on))?;
    let total = amount(import.total).map_err(|why| format!("--total: {why}"))?;
    let mut lines = csv.lines().enumerate();
    match lines.next() {
        Some((_, header)) if header.trim_start_matches('\u{feff}').trim() == HEADER => {}
        _ => return Err(format!("line 1: expected the header {HEADER}")),
    }
    let mut accounts: BTreeMap<String, (Decimal, Vec<Value>)> = BTreeMap::new();
    let mut keys = std::collections::BTreeSet::new();
    for (index, line) in lines {
        if line.trim().is_empty() {
            continue;
        }
        let refuse = |why: String| format!("line {}: {why}", index + 1);
        let record = fields(line).ok_or_else(|| refuse("unbalanced quotes".into()))?;
        let [account, key, contract, due, value, text] = record.as_slice() else {
            return Err(refuse(format!("expected 6 fields, found {}", record.len())));
        };
        if account.trim().is_empty() || key.trim().is_empty() {
            return Err(refuse("account and key are required".into()));
        }
        if !keys.insert((account.clone(), key.clone())) {
            return Err(refuse(format!(
                "key {key} is named twice on account {account}"
            )));
        }
        if !contract.is_empty() && !own_contract(contract) {
            return Err(refuse(format!(
                "contract {contract} is not emob:<kind>/<id>"
            )));
        }
        let due = day(due).ok_or_else(|| refuse(format!("due {due:?} is not YYYY-MM-DD")))?;
        let value = amount(value).map_err(refuse)?;
        let mut item = json!({ "key": key, "due": due, "amount": value.to_string() });
        if !contract.is_empty() {
            item["contract"] = json!(contract);
        }
        if !text.is_empty() {
            item["text"] = json!(text);
        }
        let entry = accounts.entry(account.clone()).or_default();
        entry.0 += value;
        entry.1.push(item);
    }
    let sum: Decimal = accounts.values().map(|(balance, _)| *balance).sum();
    if sum != total {
        return Err(format!(
            "the items sum to {sum}, --total says {total}: nothing written"
        ));
    }
    let accounts: Vec<Value> = accounts
        .into_iter()
        .map(|(account, (balance, items))| {
            json!({ "account": account, "balance": balance.to_string(), "items": items })
        })
        .collect();
    Ok(json!({
        "id": import.id,
        "on": on,
        "total": total.to_string(),
        "accounts": accounts,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const IMPORT: Import<'static> = Import {
        id: "emob-2026-12",
        on: "2026-12-31",
        total: "30.00",
    };

    #[test]
    fn a_quoted_text_keeps_its_comma_and_quote() {
        assert_eq!(
            fields(r#"A,k,,2026-01-01,1.00,"Laden, ""Depot""""#).unwrap(),
            ["A", "k", "", "2026-01-01", "1.00", r#"Laden, "Depot""#]
        );
        assert!(fields(r#"A,"open"#).is_none());
        assert!(fields(r#"A,"closed"x,b"#).is_none());
    }

    #[test]
    fn an_amount_is_exact_and_in_eur() {
        assert_eq!(amount("12.30 EUR").unwrap(), Decimal::new(1230, 2));
        assert_eq!(amount("-0.01").unwrap(), Decimal::new(-1, 2));
        assert!(amount("12.345").unwrap_err().contains("cent"));
        assert!(amount("1e2").is_err());
        assert!(amount("12.30 CHF").unwrap_err().contains("CHF"));
    }

    #[test]
    fn accounts_carry_their_balance_and_the_body_its_total() {
        let csv = "account,key,contract,due,amount,text\n\
            ACC-2,R-9,,2026-12-01,-5.00,Guthaben\n\
            ACC-1,R-1,emob:agreement/AG-1,2026-11-15,25.00,\n\
            ACC-1,R-2,emob:agreement/AG-1,2026-12-15,10.00 EUR,\"Laden, November\"\n";
        let body = body(&IMPORT, csv).unwrap();
        assert_eq!(body["total"], "30.00");
        assert_eq!(body["accounts"][0]["account"], "ACC-1");
        assert_eq!(body["accounts"][0]["balance"], "35.00");
        assert_eq!(body["accounts"][0]["items"][1]["text"], "Laden, November");
        assert_eq!(body["accounts"][1]["balance"], "-5.00");
        assert!(body["accounts"][1]["items"][0].get("contract").is_none());
    }

    #[test]
    fn a_repeated_key_and_a_wrong_header_are_refused_by_line() {
        let twice = "account,key,contract,due,amount,text\nA,k,,2026-01-01,15.00,\nA,k,,2026-01-01,15.00,\n";
        assert!(body(&IMPORT, twice).unwrap_err().starts_with("line 3:"));
        assert!(
            body(&IMPORT, "konto,key\n")
                .unwrap_err()
                .starts_with("line 1:")
        );
    }
}
