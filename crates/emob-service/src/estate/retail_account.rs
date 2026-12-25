//! Private bill-to identities for native retail agreements.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::EstateError;

/// How bills reach the payer, as the account system knows it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum Delivery {
    /// On paper, to the postal address.
    #[default]
    Post,
    /// By e-mail, to `electronic_address`.
    Email,
    /// In the account system's portal.
    Portal,
    /// Over PEPPOL, to `peppol_id`.
    Peppol,
}

impl Delivery {
    /// The word the contract carries.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Post => "post",
            Self::Email => "email",
            Self::Portal => "portal",
            Self::Peppol => "peppol",
        }
    }

    /// The channel a contract word names.
    #[must_use]
    pub fn parse(word: &str) -> Option<Self> {
        [Self::Post, Self::Email, Self::Portal, Self::Peppol]
            .into_iter()
            .find(|channel| channel.as_str() == word)
    }
}

fn default_language() -> String {
    "de".to_owned()
}

/// A civil date, written `2026-11-02` in the estate (bare or quoted) and in JSON.
mod civil_date {
    use serde::de::{Error, MapAccess, Visitor};
    use time::Date;
    use time::macros::format_description;

    pub(super) fn parse(text: &str) -> Option<Date> {
        Date::parse(text, format_description!("[year]-[month]-[day]")).ok()
    }

    struct Seen;

    impl<'de> Visitor<'de> for Seen {
        type Value = Option<Date>;

        fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            f.write_str("a date as YYYY-MM-DD")
        }
        fn visit_str<E: Error>(self, text: &str) -> Result<Self::Value, E> {
            parse(text)
                .map(Some)
                .ok_or_else(|| E::custom("expected a date as YYYY-MM-DD"))
        }
        // A bare TOML date arrives as a one-entry map holding its text.
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let (_, text) = map
                .next_entry::<String, String>()?
                .ok_or_else(|| A::Error::custom("expected a date as YYYY-MM-DD"))?;
            self.visit_str(&text)
        }
        fn visit_none<E: Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_unit<E: Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_some<D: serde::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
            d.deserialize_any(self)
        }
    }

    pub(super) fn deserialize<'de, D: serde::Deserializer<'de>>(
        d: D,
    ) -> Result<Option<Date>, D::Error> {
        d.deserialize_option(Seen)
    }

    #[allow(
        clippy::ref_option,
        clippy::trivially_copy_pass_by_ref,
        reason = "serde hands a `with` module the field by reference"
    )]
    pub(super) fn serialize<S: serde::Serializer>(
        date: &Option<Date>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        match date {
            Some(date) => s.serialize_str(&date.to_string()),
            None => s.serialize_none(),
        }
    }
}

/// How an operator identifies the payer during enrolment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum RetailAccountKind {
    /// One private bill-to party.
    Private,
    /// A business that pays for its drivers.
    Fleet,
}

/// Private invoice particulars configured by the provider.
#[derive(Clone, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct RetailAccount {
    /// Stable, opaque bill-to identifier, shared by agreements with the same payer.
    #[cfg_attr(
        feature = "schema",
        schemars(regex(pattern = "^[A-Z0-9][A-Z0-9-]{0,31}$"))
    )]
    pub id: String,
    /// Individual or fleet payer.
    pub kind: RetailAccountKind,
    /// Legal name on the invoice.
    pub name: String,
    /// Street and building number.
    pub street: String,
    /// Postal code.
    pub post_code: String,
    /// Postal locality.
    pub city: String,
    /// Two-letter country code.
    #[cfg_attr(feature = "schema", schemars(regex(pattern = "^[A-Z]{2}$")))]
    pub country: String,
    /// Business VAT identifier, when applicable.
    pub vat_id: Option<String>,
    /// Electronic invoice address, when available.
    pub electronic_address: Option<String>,
    /// The language of bills and letters: `de`, `de-DE`, `en`.
    #[serde(default = "default_language")]
    #[cfg_attr(
        feature = "schema",
        schemars(regex(pattern = "^[a-z]{2,3}(-[A-Z]{2})?$"))
    )]
    pub language: String,
    /// How bills reach the payer.
    #[serde(default)]
    pub delivery: Delivery,
    /// The day the payer agreed to electronic bills `[UStG §14(1)]`; with
    /// `email` and `portal` only, never in the future.
    #[serde(default, with = "civil_date", skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub consented_on: Option<time::Date>,
    /// The PEPPOL participant id as `<scheme>:<id>`, with `delivery = "peppol"` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(regex(pattern = "^[0-9]{4}:\\S{1,128}$")))]
    pub peppol_id: Option<String>,
}

impl core::fmt::Debug for RetailAccount {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("RetailAccount").finish_non_exhaustive()
    }
}

fn language(tag: &str) -> bool {
    let (primary, region) = tag
        .split_once('-')
        .map_or((tag, None), |(p, r)| (p, Some(r)));
    (2..=3).contains(&primary.len())
        && primary.bytes().all(|b| b.is_ascii_lowercase())
        && region.is_none_or(|r| r.len() == 2 && r.bytes().all(|b| b.is_ascii_uppercase()))
}

fn peppol(id: &str) -> bool {
    id.split_once(':').is_some_and(|(scheme, rest)| {
        scheme.len() == 4
            && scheme.bytes().all(|b| b.is_ascii_digit())
            && (1..=128).contains(&rest.chars().count())
            && !rest.chars().any(char::is_whitespace)
    })
}

/// The limits and delivery rules an account system sets for a bill's recipient.
fn holder_rules(
    account: &RetailAccount,
    invalid: &dyn Fn(&str, &str) -> EstateError,
) -> Result<(), EstateError> {
    for (key, value, limit) in [
        ("name", &account.name, 200),
        ("street", &account.street, 100),
        ("city", &account.city, 100),
    ] {
        if value.chars().count() > limit {
            return Err(invalid(
                key,
                &format!("the account system takes at most {limit} characters"),
            ));
        }
    }
    if !(3..=10).contains(&account.post_code.len())
        || !account
            .post_code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b' ' || b == b'-')
    {
        return Err(invalid(
            "post_code",
            "expected 3 to 10 letters, digits, spaces or hyphens",
        ));
    }
    if !language(&account.language) {
        return Err(invalid(
            "language",
            "expected a language tag such as de, de-DE or en",
        ));
    }
    let reachable = account.electronic_address.is_some();
    match account.delivery {
        Delivery::Email if !reachable => {
            return Err(invalid("delivery", "email needs electronic_address"));
        }
        Delivery::Post | Delivery::Portal
            if account.kind == RetailAccountKind::Fleet
                && account.country == "DE"
                && !reachable =>
        {
            return Err(invalid(
                "delivery",
                "a business in Germany receives an e-invoice: name electronic_address or deliver by peppol",
            ));
        }
        _ => {}
    }
    match (&account.peppol_id, account.delivery) {
        (None, Delivery::Peppol) => {
            return Err(invalid("peppol_id", "peppol needs peppol_id"));
        }
        (Some(_), channel) if channel != Delivery::Peppol => {
            return Err(invalid(
                "peppol_id",
                "peppol_id belongs to delivery = \"peppol\" only",
            ));
        }
        (Some(id), _) if !peppol(id) => {
            return Err(invalid(
                "peppol_id",
                "expected <scheme>:<id>, such as 0204:991-12345-67",
            ));
        }
        _ => {}
    }
    if account.consented_on.is_some()
        && matches!(account.delivery, Delivery::Post | Delivery::Peppol)
    {
        return Err(invalid(
            "consented_on",
            "consent to electronic bills belongs to email and portal only",
        ));
    }
    Ok(())
}

/// Validate private invoice profiles before an operator assigns a card.
///
/// The limits are the account system's, so a holder composed from an
/// accepted account is one the account system takes.
///
/// # Errors
/// Identifies the section and field, excluding the bill-to particulars.
pub fn validate_retail_accounts(accounts: &[RetailAccount]) -> Result<(), EstateError> {
    let mut ids = BTreeSet::new();
    for (i, account) in accounts.iter().enumerate() {
        let invalid = |field: &str, reason: &str| EstateError::Invalid {
            key: format!("retail_accounts[{i}].{field}"),
            reason: reason.to_owned(),
        };
        if !valid_account_id(&account.id) || !ids.insert(&account.id) {
            return Err(invalid(
                "id",
                "expected a distinct uppercase account identifier (1–32 letters, digits or hyphens)",
            ));
        }
        if account.country.len() != 2 || !account.country.bytes().all(|b| b.is_ascii_uppercase()) {
            return Err(invalid(
                "country",
                "expected a two-letter uppercase country code",
            ));
        }
        for (key, value) in [
            ("name", Some(&account.name)),
            ("street", Some(&account.street)),
            ("post_code", Some(&account.post_code)),
            ("city", Some(&account.city)),
            ("vat_id", account.vat_id.as_ref()),
            ("electronic_address", account.electronic_address.as_ref()),
        ] {
            if value.is_some_and(|s| {
                s.is_empty() || s.trim() != s || s.len() > 254 || s.chars().any(char::is_control)
            }) {
                return Err(invalid(
                    key,
                    "expected a non-empty single-line value of up to 254 bytes",
                ));
            }
        }
        if account.kind == RetailAccountKind::Private && account.vat_id.is_some() {
            return Err(invalid(
                "vat_id",
                "only a business payer can declare a VAT identifier",
            ));
        }
        holder_rules(account, &invalid)?;
    }
    Ok(())
}

/// Refuse a consent dated after `today`: nobody has agreed tomorrow `[UStG §14(1)]`.
///
/// # Errors
/// Names the account's index, not the payer.
pub fn consents_are_past(accounts: &[RetailAccount], today: time::Date) -> Result<(), EstateError> {
    accounts
        .iter()
        .position(|account| account.consented_on.is_some_and(|day| day > today))
        .map_or(Ok(()), |i| {
            Err(EstateError::Invalid {
                key: format!("retail_accounts[{i}].consented_on"),
                reason: "the day is in the future".into(),
            })
        })
}

/// Whether the supplied text is an opaque native billing-account identifier.
#[must_use]
pub fn valid_account_id(id: &str) -> bool {
    let part = |b: u8| b.is_ascii_uppercase() || b.is_ascii_digit();
    id.len() <= 32
        && id.bytes().next().is_some_and(part)
        && id.bytes().all(|b| part(b) || b == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::estate::{Estate, from_str};
    use time::macros::date;

    const TODAY: time::Date = date!(2026 - 12 - 24);

    fn accounts() -> Vec<RetailAccount> {
        let config = include_str!("../../../../deploy/estate.example.toml");
        from_str::<Estate>(config).unwrap().retail_accounts
    }

    /// The refusal of the example's accounts after `change`, private first.
    fn refused(change: impl FnOnce(&mut [RetailAccount])) -> String {
        let mut accounts = accounts();
        change(&mut accounts);
        validate_retail_accounts(&accounts).unwrap_err().to_string()
    }

    #[test]
    fn duplicate_ids_and_private_diagnostics_reveal_no_billing_particulars() {
        let config = include_str!("../../../../deploy/estate.example.toml");
        let mut accounts = accounts();
        validate_retail_accounts(&accounts).unwrap();
        accounts[1].id = accounts[0].id.clone();
        let error = validate_retail_accounts(&accounts).unwrap_err().to_string();
        assert!(error.contains("retail_accounts[1].id"));
        assert!(!error.contains(&accounts[0].id));
        let err = from_str::<Estate>(
            &config.replace("kind = \"private\"", "kind = \"sensitive-person\""),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("invalid retail payer") && !err.contains("sensitive-person"));
    }

    #[test]
    fn a_date_is_read_bare_quoted_and_from_json() {
        #[derive(Deserialize)]
        struct Only {
            #[serde(default, with = "civil_date")]
            day: Option<time::Date>,
        }
        let day = Some(date!(2026 - 11 - 02));
        assert_eq!(toml::from_str::<Only>("day = 2026-11-02").unwrap().day, day);
        assert_eq!(
            toml::from_str::<Only>("day = \"2026-11-02\"").unwrap().day,
            day
        );
        assert_eq!(toml::from_str::<Only>("").unwrap().day, None);
        assert!(toml::from_str::<Only>("day = \"02.11.2026\"").is_err());
        assert!(toml::from_str::<Only>("day = 2026-11-02T10:00:00Z").is_err());
        let mut account = accounts().remove(0);
        account.delivery = Delivery::Portal;
        account.consented_on = day;
        let json = serde_json::to_string(&account).unwrap();
        assert!(json.contains("\"consented_on\":\"2026-11-02\""), "{json}");
        let back: RetailAccount = serde_json::from_str(&json).unwrap();
        assert_eq!(back.consented_on, day);
        assert_eq!(back.delivery, Delivery::Portal);
    }

    #[test]
    fn email_needs_an_address() {
        let error = refused(|a| a[0].delivery = Delivery::Email);
        assert!(error.contains("retail_accounts[0].delivery"), "{error}");
        assert!(error.contains("electronic_address"), "{error}");
    }

    #[test]
    fn a_german_business_on_paper_or_in_the_portal_needs_an_electronic_route() {
        for channel in [Delivery::Post, Delivery::Portal] {
            let error = refused(|a| {
                a[1].delivery = channel;
                a[1].electronic_address = None;
            });
            assert!(error.contains("retail_accounts[1].delivery"), "{error}");
        }
        // A private payer on paper needs none, and a business abroad neither.
        let mut accounts = accounts();
        accounts[1].delivery = Delivery::Post;
        accounts[1].consented_on = None;
        accounts[1].electronic_address = None;
        accounts[1].country = "AT".into();
        validate_retail_accounts(&accounts).unwrap();
    }

    #[test]
    fn peppol_and_its_id_come_together() {
        let error = refused(|a| a[1].delivery = Delivery::Peppol);
        assert!(error.contains("retail_accounts[1].peppol_id"), "{error}");
        let error = refused(|a| a[1].peppol_id = Some("0204:991-12345-67".into()));
        assert!(error.contains("peppol"), "{error}");
        let error = refused(|a| {
            a[1].delivery = Delivery::Peppol;
            a[1].peppol_id = Some("leitweg 991".into());
        });
        assert!(error.contains("<scheme>:<id>"), "{error}");
        let mut accounts = accounts();
        accounts[1].delivery = Delivery::Peppol;
        accounts[1].consented_on = None;
        accounts[1].peppol_id = Some("0204:991-12345-67".into());
        validate_retail_accounts(&accounts).unwrap();
    }

    #[test]
    fn consent_belongs_to_electronic_bills_and_is_never_in_the_future() {
        for channel in [Delivery::Post, Delivery::Peppol] {
            let error = refused(|a| {
                a[1].delivery = channel;
                a[1].peppol_id = (channel == Delivery::Peppol).then(|| "0204:1".into());
                a[1].consented_on = Some(TODAY);
            });
            assert!(error.contains("retail_accounts[1].consented_on"), "{error}");
        }
        let mut accounts = accounts();
        accounts[0].delivery = Delivery::Portal;
        accounts[0].consented_on = Some(TODAY);
        validate_retail_accounts(&accounts).unwrap();
        consents_are_past(&accounts, TODAY).unwrap();
        let error = consents_are_past(&accounts, TODAY.previous_day().unwrap())
            .unwrap_err()
            .to_string();
        assert!(error.contains("retail_accounts[0].consented_on"), "{error}");
        assert!(error.contains("future"), "{error}");
    }

    #[test]
    fn what_the_holder_contract_refuses_is_refused_here() {
        let error = refused(|a| a[0].name = "N".repeat(201));
        assert!(error.contains("retail_accounts[0].name"), "{error}");
        assert!(!error.contains("NNN"), "{error}");
        let error = refused(|a| a[0].street = "S".repeat(101));
        assert!(error.contains("retail_accounts[0].street"), "{error}");
        for code in ["10", "10115-123456", "10_115"] {
            let error = refused(|a| a[0].post_code = code.into());
            assert!(error.contains("retail_accounts[0].post_code"), "{error}");
        }
        for tag in ["DE", "deutsch", "de_DE", ""] {
            let error = refused(|a| a[0].language = tag.into());
            assert!(error.contains("retail_accounts[0].language"), "{error}");
        }
    }
}
