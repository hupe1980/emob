//! `[account_system]`: the system that keeps the customers' accounts and issues their bills.

use serde::Deserialize;

use super::{EnvRef, EstateError, RetailAccount, Subscription};
use crate::webhook;

/// `[account_system]`: the system that keeps the customers' accounts and issues their bills.
///
/// `billd` hands closed retail months to it and reads its feed; `portald`
/// links the customer to its portal. Both secrets are named by variable.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AccountSystem {
    /// Its API base, such as `https://konto.example/v1`. `https`, or `http` on loopback.
    pub url: String,
    /// The variable holding the Standard Webhooks secret (`whsec_…`) that signs handed-over months.
    pub signing_secret_env: EnvRef,
    /// The variable holding the producer token for holders and the feed.
    pub producer_token_env: EnvRef,
    /// Where a customer reads bills and balance.
    pub portal_url: String,
}

/// The account system's two secrets, resolved.
#[derive(Clone)]
pub struct AccountCredentials {
    /// Signs every batch of events.
    pub signing: webhook::Secret,
    /// The bearer for holders and the feed.
    pub token: crate::Secret,
}

impl core::fmt::Debug for AccountCredentials {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("AccountCredentials").finish_non_exhaustive()
    }
}

fn invalid(field: &str, reason: impl Into<String>) -> EstateError {
    EstateError::Invalid {
        key: format!("account_system.{field}"),
        reason: reason.into(),
    }
}

/// A variable's name is upper case; a pasted secret is not.
pub(super) fn names_a_variable(reference: &EnvRef) -> bool {
    let name = reference.variable();
    name.bytes()
        .next()
        .is_some_and(|b| b.is_ascii_uppercase() || b == b'_')
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

impl AccountSystem {
    /// Check the section without reading a secret.
    ///
    /// # Errors
    /// A URL that is not `https` (or `http` on loopback), carries a query, or a
    /// secret written in place of its variable's name. The value is not repeated.
    pub fn validate(&self) -> Result<(), EstateError> {
        for (field, url) in [("url", &self.url), ("portal_url", &self.portal_url)] {
            if !webhook::secure_target(url) || url.contains('?') {
                return Err(invalid(
                    field,
                    "expected https://, or http:// on a loopback host, without credentials, query or fragment",
                ));
            }
        }
        for (field, reference) in [
            ("signing_secret_env", &self.signing_secret_env),
            ("producer_token_env", &self.producer_token_env),
        ] {
            if !names_a_variable(reference) {
                return Err(invalid(
                    field,
                    "expected the name of an environment variable (A-Z, 0-9, _), never the secret itself",
                ));
            }
        }
        Ok(())
    }

    /// Resolve both secrets. The signing secret is the account system's alone.
    ///
    /// # Errors
    /// What [`Self::validate`] refuses, an unset or malformed secret, and a
    /// signing secret that also signs for a subscriber or inside the estate.
    pub fn credentials(
        &self,
        env: &super::Env,
        subscribers: &[Subscription],
        internal: Option<&webhook::Secret>,
    ) -> Result<AccountCredentials, EstateError> {
        self.validate()?;
        let field = "signing_secret_env";
        let configured = self
            .signing_secret_env
            .resolve_in("account_system.signing_secret_env", env)?;
        let signing = webhook::Secret::standard(configured.expose()).map_err(|error| {
            invalid(
                field,
                format!("{} holds {error}", self.signing_secret_env.variable()),
            )
        })?;
        if internal == Some(&signing) || subscribers.iter().any(|s| s.secret == signing) {
            return Err(invalid(
                field,
                "the account system needs its own signing secret",
            ));
        }
        let token = self
            .producer_token_env
            .resolve_in("account_system.producer_token_env", env)?;
        Ok(AccountCredentials { signing, token })
    }
}

/// A retail account's bills are issued by the account system, so there is one.
///
/// # Errors
/// Retail accounts without `[account_system]`, and what [`AccountSystem::validate`] refuses.
pub fn led_accounts(
    system: Option<&AccountSystem>,
    accounts: &[RetailAccount],
) -> Result<(), EstateError> {
    match system {
        Some(system) => system.validate(),
        None if accounts.is_empty() => Ok(()),
        None => Err(EstateError::Invalid {
            key: "account_system".into(),
            reason: "[[retail_accounts]] are billed by the account system: name it".into(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::estate::Env;
    use std::sync::Arc;

    const SIGNING: &str = "whsec_YWNjb3VudC1zeXN0ZW0tc2lnbmluZy1rZXk=";
    const OTHER: &str = "whsec_YW5vdGhlci1yZWNpcGllbnRzLWtleS0wMDAw";

    fn system(change: &str) -> AccountSystem {
        let mut text = String::from(
            r#"
url = "https://konto.example/v1"
signing_secret_env = "EMOB_KONTO_SIGNING_SECRET"
producer_token_env = "EMOB_KONTO_PRODUCER_TOKEN"
portal_url = "https://konto.example/"
"#,
        );
        if let Some((key, _)) = change.split_once(" = ") {
            text = text
                .lines()
                .filter(|line| !line.starts_with(&format!("{key} =")))
                .collect::<Vec<_>>()
                .join("\n");
            text.push('\n');
        }
        text.push_str(change);
        toml::from_str(&text).unwrap()
    }

    fn env(signing: &'static str) -> Env {
        Arc::new(move |name| match name {
            "EMOB_KONTO_SIGNING_SECRET" => Some(signing.to_owned()),
            "EMOB_KONTO_PRODUCER_TOKEN" => Some("producer-token-0001".to_owned()),
            _ => None,
        })
    }

    #[test]
    fn the_section_resolves_both_secrets_and_shows_neither() {
        let credentials = system("").credentials(&env(SIGNING), &[], None).unwrap();
        assert_eq!(credentials.token.expose(), "producer-token-0001");
        let shown = format!("{credentials:?} {:?}", system(""));
        assert!(!shown.contains("producer-token-0001") && !shown.contains("YWNjb3VudC"));
    }

    #[test]
    fn plain_http_outside_loopback_is_refused() {
        let error = system(r#"url = "http://konto.example/v1""#)
            .validate()
            .unwrap_err()
            .to_string();
        assert!(error.contains("account_system.url"), "{error}");
        let error = system(r#"portal_url = "http://konto.example/""#)
            .validate()
            .unwrap_err()
            .to_string();
        assert!(error.contains("account_system.portal_url"), "{error}");
        system(r#"url = "http://127.0.0.1:9591/v1""#)
            .validate()
            .unwrap();
        system(r#"url = "http://localhost:9591/v1""#)
            .validate()
            .unwrap();
        for url in [
            "https://user:pw@konto.example/v1",
            "https://konto.example/v1?tenant=a",
            "konto.example",
        ] {
            assert!(system(&format!("url = \"{url}\"")).validate().is_err());
        }
    }

    #[test]
    fn a_secret_by_value_is_refused_and_not_repeated() {
        for (key, field) in [
            ("signing_secret_env", SIGNING),
            ("producer_token_env", "c2VjcmV0LXRva2Vu"),
        ] {
            let error = system(&format!("{key} = \"{field}\""))
                .credentials(&env(SIGNING), &[], None)
                .unwrap_err()
                .to_string();
            assert!(error.contains(&format!("account_system.{key}")), "{error}");
            assert!(error.contains("never the secret itself"), "{error}");
            assert!(!error.contains(field), "{error}");
        }
    }

    #[test]
    fn the_signing_secret_is_the_account_systems_alone() {
        let own = webhook::Secret::standard(SIGNING).unwrap();
        // Shared with the estate's own deliveries (`services.webhook_secret_env`).
        let error = system("")
            .credentials(&env(SIGNING), &[], Some(&own))
            .unwrap_err()
            .to_string();
        assert!(error.contains("its own signing secret"), "{error}");
        // Shared with a subscriber.
        let subscriber = Subscription {
            name: "erp".into(),
            url: "https://erp.example/in".into(),
            secret: own,
            types: vec!["de.emob.*".into()],
        };
        let error = system("")
            .credentials(&env(SIGNING), std::slice::from_ref(&subscriber), None)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("account_system.signing_secret_env"),
            "{error}"
        );
        assert!(!error.contains("YWNjb3VudC"), "{error}");
        let other = webhook::Secret::standard(OTHER).unwrap();
        system("")
            .credentials(&env(SIGNING), &[], Some(&other))
            .unwrap();
    }

    #[test]
    fn an_unset_or_malformed_secret_is_refused() {
        let nothing: Env = Arc::new(|_| None);
        let error = system("")
            .credentials(&nothing, &[], None)
            .unwrap_err()
            .to_string();
        assert!(error.contains("EMOB_KONTO_SIGNING_SECRET"), "{error}");
        let error = system("")
            .credentials(&env("not-a-webhook-secret"), &[], None)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("account_system.signing_secret_env"),
            "{error}"
        );
        assert!(!error.contains("not-a-webhook-secret"), "{error}");
    }

    #[test]
    fn a_retail_account_without_an_account_system_is_refused() {
        let config = include_str!("../../../../deploy/estate.example.toml");
        let estate = crate::estate::from_str::<crate::estate::Estate>(config).unwrap();
        assert!(!estate.retail_accounts.is_empty());
        let error = led_accounts(None, &estate.retail_accounts)
            .unwrap_err()
            .to_string();
        assert!(error.contains("account_system"), "{error}");
        led_accounts(None, &[]).unwrap();
        led_accounts(Some(&system("")), &estate.retail_accounts).unwrap();
        assert!(
            led_accounts(
                Some(&system(r#"url = "http://konto.example/v1""#)),
                &estate.retail_accounts
            )
            .is_err()
        );
    }
}
