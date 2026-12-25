//! Build a month's candidate from the two owners' evidence.
use std::collections::BTreeMap;

use emob_billing::handover;
use emob_billing::{Counterparty, InvoiceBuilder, Subscription, TaxStatus};
use emob_cdr::Cdr;
use emob_core::{Currency, Money, PartyId};
use emob_service::estate::{Billing, RetailAccountKind};
use rust_decimal::Decimal;
use sha2::{Digest as _, Sha256};

use super::{Agreement, Invoice, Line, Period, Profile, SectionKey, Summary, money};

pub(super) struct Candidate {
    pub summary: Summary,
    /// Over everything but the revision: the same month is the same content.
    pub content: String,
    /// Section keys this month gives for the first time.
    pub sections: Vec<SectionKey>,
}

fn digest(value: &impl serde::Serialize) -> String {
    let bytes = serde_json::to_vec(value).expect("invoice facts are serializable");
    hex::encode(Sha256::digest(bytes))
}

/// `sha256:<hex>` over what a line was rated from, never over how it reads:
/// for a session the record, its signed payloads and the offer.
fn session_evidence(record: &str, payloads: &[[u8; 32]], offer: &str) -> String {
    let payloads: Vec<String> = payloads.iter().map(hex::encode).collect();
    format!("sha256:{}", digest(&("session/1", record, payloads, offer)))
}

/// For a fee: the agreement, the offer and the month's first day.
fn fee_evidence(agreement: &str, offer: &str, month: time::Date) -> String {
    let month = month.to_string();
    format!("sha256:{}", digest(&("fee/1", agreement, offer, month)))
}

impl Candidate {
    pub(super) fn confirmation(&self, actor: &emob_service::Actor, revision: u32) -> String {
        digest(&("retail-confirm/2", actor, &self.content, revision))
    }

    /// Name the close: every line gets the reference it is handed over under.
    pub(super) fn stamp(&mut self, revision: u32) {
        self.summary.revision = Some(revision);
        if let Some(lines) = self.summary.handed_over(revision) {
            for (shown, line) in self.summary.lines.iter_mut().zip(lines) {
                shown.reference = Some(line.reference);
            }
        }
    }
}

struct Item<'a> {
    /// Whether the document carries it.
    billed: bool,
    description: String,
    /// The digest of what it was rated from.
    evidence: String,
    agreement: &'a Agreement,
    source: String,
    monthly: bool,
    /// A partner record's CPO and stated gross (spec 043).
    roamed: Option<&'a crate::Roamed>,
    gross: Decimal,
    net: Decimal,
}

fn rounded(value: Decimal) -> Decimal {
    Money::new(value, Currency::EUR)
        .round_to_minor_unit()
        .amount()
}

fn rated(
    agreement: &Agreement,
    received: &crate::Received,
    provider: &PartyId,
    rate: Decimal,
) -> Result<Cdr, &'static str> {
    let original = &received.cdr;
    let terms = &agreement.offer.terms;
    let bound = received.retail.as_ref().ok_or("missing_authorization")?;
    // A partner's record names the agreement only through the reference
    // emob gave the partner when it authorised the card (spec 043); a local
    // record carries the agreement and its offer from `csmsd`.
    let named = if received.roamed.is_some() {
        bound.emaid == agreement.emaid
            && original.authorization_reference.as_deref()
                == Some(emob_service::estate::roaming_reference(&agreement.id).as_str())
    } else {
        bound.agreement == agreement.id
            && bound.emaid == agreement.emaid
            && bound.reference == agreement.offer.reference
    };
    if !named {
        return Err(if received.roamed.is_some() {
            "unknown_authorization"
        } else {
            "authorization_mismatch"
        });
    }
    if &received.partner != provider
        || original.key.party != terms.operator
        || agreement.at > original.started_at
        || agreement
            .ended_at
            .is_some_and(|end| original.started_at >= end)
        || !agreement.offer.matches(
            &original.evse_id,
            provider,
            &terms.code,
            original.started_at,
        )
        // A partner's record is unpriced here: its own amount is kept beside it.
        || (received.roamed.is_none() && !original.was_priced_with(&terms.base))
    {
        return Err("authorization_mismatch");
    }
    if terms.fees.vat != rate || terms.point.country_code() != "DE" {
        return Err("unsupported_tax_evidence");
    }
    if original.supersedes.is_some() {
        return Err("cdr_correction_requires_review");
    }
    if original
        .evidence
        .as_ref()
        .is_none_or(|e| !e.energy_billable || e.payload_digests.is_empty())
        || !emob_cdr::validate(original).is_settleable()
    {
        return Err("unverified_evidence");
    }
    original
        .rerated_with(&terms.retail_tariff().map_err(|_| "unsupported_offer")?)
        .map_err(|_| "unrateable_evidence")
}

/// A session as its line reads: where, how much and the day.
fn described(cdr: &Cdr) -> String {
    format!(
        "{} · {} kWh · {}",
        cdr.evse_id,
        cdr.total_energy.kwh().normalize(),
        cdr.ended_at.to_offset(time::UtcOffset::UTC).date()
    )
}

/// The digests of a record's signed payloads.
fn payloads(received: &crate::Received) -> &[[u8; 32]] {
    received
        .cdr
        .evidence
        .as_ref()
        .map_or(&[], |e| &e.payload_digests)
}

/// Rate a record whose signed values were not billed yet this month, and
/// remember them: one signed measurement bills once, so a second record
/// restating it under another id is set aside (spec 043, SR-030).
fn once(
    measured: &mut std::collections::BTreeSet<[u8; 32]>,
    received: &crate::Received,
    rate: impl FnOnce() -> Result<Cdr, &'static str>,
) -> Result<Cdr, &'static str> {
    let digests = payloads(received).to_vec();
    if digests.iter().any(|d| measured.contains(d)) {
        return Err("measurement_already_billed");
    }
    let record = rate()?;
    measured.extend(digests);
    Ok(record)
}

fn unsupported_account(seller: &Billing, profile: &Profile, expected_account: &str) -> bool {
    profile.account.id != expected_account
        || seller.country != "DE"
        || profile.account.country != "DE"
        || (profile.account.kind == RetailAccountKind::Fleet && profile.account.vat_id.is_none())
        || seller.vat_id.trim().is_empty()
        || seller.street.as_ref().is_none_or(|s| s.trim().is_empty())
        || seller
            .post_code
            .as_ref()
            .is_none_or(|s| s.trim().is_empty())
        || emob_service::estate::validate_retail_accounts(std::slice::from_ref(&profile.account))
            .is_err()
}

pub(super) fn prepare(
    state: &crate::Billd,
    provider: &PartyId,
    seller: &Billing,
    input: &super::http::Request,
    period: Period,
    profile: &Profile,
) -> Candidate {
    let rate = Decimal::from(19); // Domestic standard-rated retail supply (UStG §12(1)).
    let mut summary = Summary::empty(&input.account, &input.period);
    let mut records = Vec::new();
    let mut subs = Vec::new();
    let mut items = Vec::new();
    if unsupported_account(seller, profile, &input.account) {
        summary.hold(&input.account, "unsupported_tax_evidence");
    }
    let mut by_id = BTreeMap::new();
    let mut by_emaid = BTreeMap::new();
    let mut ordered: Vec<_> = profile.agreements.iter().collect();
    ordered.sort_unstable_by_key(|ag| &ag.id);
    for ag in ordered {
        if ag.account != input.account
            || ag.offer.terms.provider != *provider
            || by_id.insert(&ag.id, ag).is_some()
            || by_emaid.insert(&ag.emaid, ag).is_some()
        {
            summary.hold(&input.account, "conflicting_agreement");
            continue;
        }
        match monthly(ag, rate, period) {
            Ok(Some((sub, item))) => {
                subs.push(sub);
                items.push(item);
            }
            Ok(None) => {}
            Err(reason) => summary.hold(&ag.id, reason),
        }
    }
    // One signed measurement bills once: a second record carrying the same
    // signed values under another id is a partner restating a charge
    // (spec 043, SR-030).
    let mut measured = std::collections::BTreeSet::new();
    for received in state.received().filter(|r| period.contains(r.cdr.ended_at)) {
        let Some(binding) = received.retail.as_ref() else {
            continue;
        };
        let Some(&ag) = by_emaid
            .get(&binding.emaid)
            .or_else(|| by_id.get(&binding.agreement))
        else {
            continue;
        };
        let key = received.cdr.key.to_string();
        match once(&mut measured, received, || {
            rated(ag, received, provider, rate)
        }) {
            Ok(record) => {
                let gross = record
                    .cost
                    .as_ref()
                    .expect("rerating returns a rated CDR")
                    .gross()
                    .amount();
                items.push(Item {
                    billed: false,
                    description: described(&received.cdr),
                    evidence: session_evidence(&key, payloads(received), &ag.offer.reference),
                    agreement: ag,
                    source: key,
                    monthly: false,
                    roamed: received.roamed.as_ref(),
                    gross: rounded(gross),
                    net: Decimal::ZERO,
                });
                records.push(record);
            }
            // A partner's record that does not hold is not billed and does
            // not stop the month; a local one needs a person first.
            Err(reason) if received.roamed.is_some() => summary.set_aside(&key, reason),
            Err(reason) => summary.hold(&key, reason),
        }
    }
    if items.is_empty() && summary.withheld.is_empty() {
        summary.hold(&input.account, "no_billable_items");
    }
    let (keys, known) = section_keys(state, &mut summary, &items);
    if !items.is_empty() {
        match build(seller, profile, period, rate, &records, subs, &mut items) {
            Some(invoice) => totals(&mut summary, &items, &keys, rate, &invoice),
            None => summary.hold(&input.account, "invalid_invoice"),
        }
    }
    if summary.withheld.is_empty() {
        summary.state = "ready".into();
    }
    let content = digest(&("retail-month/2", provider, &summary));
    Candidate {
        summary,
        content,
        sections: keys
            .into_iter()
            .skip(known)
            .map(|(agreement, key)| SectionKey {
                account: input.account.clone(),
                agreement,
                key,
            })
            .collect(),
    }
}

/// The account's section keys with this month's new ones, and how many
/// were known. An agreement keeps the key it was first given.
fn section_keys(
    state: &crate::Billd,
    summary: &mut Summary,
    items: &[Item<'_>],
) -> (Vec<(String, String)>, usize) {
    let account = summary.account.clone();
    let mut keys = state.retail.sections(&account).to_vec();
    let known = keys.len();
    let mut titled = std::collections::BTreeSet::new();
    for item in items {
        if !keys
            .iter()
            .any(|(agreement, _)| agreement == &item.agreement.id)
        {
            keys.push((item.agreement.id.clone(), handover::section_key(keys.len())));
        }
        // The offer's name heads the section: `bill-section@1` takes 80 characters.
        if item.agreement.offer.terms.name.chars().count() > 80 && titled.insert(&item.agreement.id)
        {
            summary.hold(&item.agreement.id, "offer_name_exceeds_80");
        }
    }
    // `account-holder@1` names at most 100 contracts.
    if keys.len() > 100 {
        summary.hold(&account, &format!("{}_agreements_exceed_100", keys.len()));
    }
    (keys, known)
}

fn totals(
    summary: &mut Summary,
    items: &[Item<'_>],
    keys: &[(String, String)],
    rate: Decimal,
    invoice: &Invoice,
) {
    summary.tax_rate = (rate / Decimal::ONE_HUNDRED).normalize().to_string();
    summary.net = money(invoice.taxable_total().amount());
    summary.tax = money(invoice.tax_total().amount());
    summary.gross = money(invoice.gross_total().amount());
    summary.rounding = money(invoice.payable_rounding().amount());
    summary.payable = money(invoice.payable_total().amount());
    for item in items {
        let kind = if item.monthly { "monthly" } else { "session" };
        summary.lines.push(Line {
            reference: None,
            kind: kind.into(),
            source: item.source.clone(),
            agreement: item.agreement.id.clone(),
            section: keys
                .iter()
                .find(|(agreement, _)| agreement == &item.agreement.id)
                .map(|(_, key)| key.clone())
                .unwrap_or_default(),
            offer: item.agreement.offer.reference.clone(),
            description: item.description.clone(),
            evidence: item.evidence.clone(),
            net: money(item.net),
            // The line is the agreed gross: the lines sum to the payable.
            tax: money(item.gross - item.net),
            gross: money(item.gross),
            cpo: item.roamed.map(|r| r.cpo.to_string()),
            cpo_net: item.roamed.map(|r| money(r.stated_net)),
            cpo_gross: item.roamed.and_then(|r| r.stated_gross).map(money),
        });
    }
    summary.sections = keys
        .iter()
        .filter(|(_, key)| summary.lines.iter().any(|line| &line.section == key))
        .filter_map(|(agreement, key)| {
            let item = items.iter().find(|i| &i.agreement.id == agreement)?;
            Some(super::Section {
                key: key.clone(),
                agreement: agreement.clone(),
                title: item.agreement.offer.terms.name.clone(),
            })
        })
        .collect();
}

fn monthly(
    ag: &Agreement,
    rate: Decimal,
    period: Period,
) -> Result<Option<(Subscription, Item<'_>)>, &'static str> {
    let terms = &ag.offer.terms;
    let first = period.start.midnight().assume_utc();
    let following = period.next.midnight().assume_utc();
    let ends = terms.until().into_iter().chain(ag.ended_at).min();
    if ag.at.max(terms.from()) >= following || ends.is_some_and(|at| at <= first) {
        return Ok(None);
    }
    if terms.fees.vat != rate
        || terms.point.country_code() != "DE"
        || terms.retail_tariff().is_err()
        || ag.offer.reference != terms.reference()
    {
        return Err("unsupported_offer");
    }
    let fee = terms.fees.monthly;
    if fee.is_zero() {
        return Ok(None);
    }
    if ag.at.max(terms.from()) > first || ends.is_some_and(|end| end < following) {
        return Err("partial_month");
    }
    if rounded(fee) != fee {
        return Err("fractional_monthly_fee");
    }
    let net = rounded(fee / (Decimal::ONE + rate / Decimal::ONE_HUNDRED));
    let subscription = Subscription::new(
        format!("{} — {}", terms.name, ag.emaid),
        net,
        period.start,
        period.end(),
    );
    Ok(Some((
        subscription,
        Item {
            billed: false,
            description: format!("{} · {} · {}", terms.name, ag.emaid, period.start),
            evidence: fee_evidence(&ag.id, &ag.offer.reference, period.start),
            agreement: ag,
            source: ag.id.clone(),
            monthly: true,
            roamed: None,
            gross: fee,
            net,
        },
    )))
}

fn build(
    seller: &Billing,
    profile: &Profile,
    period: Period,
    rate: Decimal,
    records: &[Cdr],
    subscriptions: Vec<Subscription>,
    items: &mut [Item<'_>],
) -> Option<Invoice> {
    let acct = &profile.account;
    let tax = match acct.kind {
        RetailAccountKind::Private => TaxStatus::consumer(&acct.country),
        RetailAccountKind::Fleet => TaxStatus::business(&acct.country, acct.vat_id.as_ref()?),
    };
    let mut buyer =
        Counterparty::new(&acct.name, &acct.city, tax).at(&acct.street, &acct.post_code);
    if let Some(address) = &acct.electronic_address {
        buyer = buyer.reachable_at(address, "EM");
    }
    let mut builder = InvoiceBuilder::new(
        "PREVIEW",
        period.next,
        (period.start, period.end()),
        crate::daemon::counterparty(seller),
        buyer,
    )
    .subscription_currency(Currency::EUR)
    .supplied_from("DE", rate)
    .buyer_reference(&acct.id)
    .payment_terms("Payment by separate arrangement.");
    for cdr in records {
        builder = builder.record(cdr);
    }
    for sub in subscriptions {
        builder = builder.subscription(sub);
    }
    let mut invoice = builder.build().ok()?.value;
    let mut by_record = BTreeMap::new();
    let mut monthly = Vec::new();
    for (index, item) in items.iter().enumerate() {
        if item.monthly {
            monthly.push(index);
        } else if by_record.insert(item.source.clone(), index).is_some() {
            return None;
        }
    }
    // The builder emits subscription lines in the order the subscriptions were added.
    let mut subscriptions = monthly.into_iter();
    for line in &invoice.lines {
        let item = match &line.cdr {
            Some(key) => {
                let item = &mut items[*by_record.get(&key.to_string())?];
                item.net += line.net;
                item
            }
            None => &mut items[subscriptions.next()?],
        };
        item.billed = true;
    }
    if subscriptions.next().is_some() || items.iter().any(|item| !item.billed) {
        return None;
    }
    let agreed: Decimal = items.iter().map(|i| i.gross).sum();
    invoice.payable_rounding = agreed - invoice.gross_total().amount();
    Some(invoice)
}

#[cfg(test)]
mod tests {
    use super::*;

    // 064-the-estate-among-others/FR-001
    #[test]
    fn a_lines_evidence_digest_is_over_what_it_was_rated_from() {
        let session =
            |record, payload: u8, offer| session_evidence(record, &[[payload; 32]], offer);
        let stands = session("DE*ABC/S-1", 1, "offer-1");
        assert!(stands.starts_with("sha256:") && stands.len() == 71);
        assert_eq!(stands, session("DE*ABC/S-1", 1, "offer-1"));
        for other in [
            session("DE*ABC/S-2", 1, "offer-1"),
            session("DE*ABC/S-1", 2, "offer-1"),
            session("DE*ABC/S-1", 1, "offer-2"),
            session_evidence("DE*ABC/S-1", &[[1; 32], [2; 32]], "offer-1"),
        ] {
            assert_ne!(stands, other);
        }
        let june = time::macros::date!(2026 - 06 - 01);
        let fee = fee_evidence("agreement", "offer-1", june);
        assert_ne!(
            fee,
            fee_evidence("agreement", "offer-1", june.next_day().unwrap())
        );
        assert_ne!(fee, fee_evidence("agreement", "offer-2", june));
        assert_ne!(fee, fee_evidence("other", "offer-1", june));
    }
}
