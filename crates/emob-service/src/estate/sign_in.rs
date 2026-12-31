//! A `sign_in` section: the identity provider somebody signs in at.

use super::{Env, EnvRef, EstateError};
use crate::{Secret, webhook};

/// An `OpenID` Connect provider and this estate's client there:
/// `[portal.sign_in]` for customers, `[staff.sign_in]` for the operator's staff.
///
/// `portald` and `deskd` are the confidential clients and keep the tokens; the
/// daemons check the access token against `issuer` and `audience`.
#[derive(Debug, Clone, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SignIn {
    /// The provider's issuer, as its discovery document names it. `https`, or `http` on loopback.
    pub issuer: String,
    /// The client at the provider.
    pub client_id: String,
    /// The variable holding the client's secret.
    pub client_secret_env: EnvRef,
    /// Whom the access token is for: an absolute URI, never the client id [RFC 8707 §2].
    pub audience: String,
    /// The scopes asked for; `openid` is among them.
    #[serde(default = "openid")]
    pub scopes: Vec<String>,
    /// A session ends after this long without a request.
    #[serde(default = "idle_minutes")]
    pub idle_minutes: u32,
    /// A session ends this long after sign-in, whatever happened since.
    #[serde(default = "absolute_hours")]
    pub absolute_hours: u32,
}

fn openid() -> Vec<String> {
    vec!["openid".into()]
}

const fn idle_minutes() -> u32 {
    30
}

const fn absolute_hours() -> u32 {
    8
}

impl SignIn {
    /// Check the section, named `section` in a refusal, without reading the secret.
    ///
    /// # Errors
    /// An issuer over plain http outside loopback, a secret written in place of
    /// its variable's name, an audience that is the client id or no absolute URI
    /// without fragment, scopes without `openid`, a session that never lasts.
    pub fn validate(&self, section: &str) -> Result<(), EstateError> {
        let invalid = |field: &str, reason: &str| EstateError::Invalid {
            key: format!("{section}.{field}"),
            reason: reason.to_owned(),
        };
        if !webhook::secure_target(&self.issuer) || self.issuer.contains('?') {
            return Err(invalid(
                "issuer",
                "expected https://, or http:// on a loopback host, without credentials, query or fragment",
            ));
        }
        if self.client_id.is_empty() {
            return Err(invalid(
                "client_id",
                "expected the client id at the provider",
            ));
        }
        if !super::names_a_variable(&self.client_secret_env) {
            return Err(invalid(
                "client_secret_env",
                "expected the name of an environment variable (A-Z, 0-9, _), never the secret itself",
            ));
        }
        if self.audience == self.client_id {
            return Err(invalid(
                "audience",
                "names the client: a token for the client itself proves nothing to a daemon",
            ));
        }
        if !url::Url::parse(&self.audience).is_ok_and(|uri| uri.fragment().is_none()) {
            return Err(invalid(
                "audience",
                "expected an absolute URI without fragment [RFC 8707 §2]",
            ));
        }
        if !self.scopes.iter().any(|scope| scope == "openid")
            || self
                .scopes
                .iter()
                .any(|scope| scope.is_empty() || scope.contains(char::is_whitespace))
        {
            return Err(invalid(
                "scopes",
                "expected scope names with `openid` among them",
            ));
        }
        if self.idle_minutes == 0 {
            return Err(invalid("idle_minutes", "expected at least one minute"));
        }
        if self.absolute_hours == 0 {
            return Err(invalid("absolute_hours", "expected at least one hour"));
        }
        Ok(())
    }

    /// The client's secret.
    ///
    /// # Errors
    /// What [`Self::validate`] refuses, and an unset variable.
    pub fn client_secret(&self, section: &str, env: &Env) -> Result<Secret, EstateError> {
        self.validate(section)?;
        self.client_secret_env
            .resolve_in(&format!("{section}.client_secret_env"), env)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::estate::Portal;

    const SECTION: &str = r#"
public_url = "https://portal.example"
[sign_in]
issuer            = "https://id.example/realms/kunden"
client_id         = "emob-portal"
client_secret_env = "EMOB_PORTAL_CLIENT_SECRET"
audience          = "https://emob.example/customer"
"#;

    fn section(change: impl FnOnce(&mut SignIn)) -> Result<(), String> {
        let mut portal: Portal = toml::from_str(SECTION).unwrap();
        change(&mut portal.sign_in);
        portal
            .sign_in
            .validate("portal.sign_in")
            .map_err(|e| e.to_string())
    }

    #[test]
    fn the_packaged_shape_is_taken_with_its_defaults() {
        let portal: Portal = toml::from_str(SECTION).unwrap();
        assert_eq!(portal.sign_in.scopes, ["openid"]);
        assert_eq!(
            (portal.sign_in.idle_minutes, portal.sign_in.absolute_hours),
            (30, 8)
        );
        section(|_| {}).unwrap();
        section(|s| s.issuer = "http://127.0.0.1:9000".into()).unwrap();
        section(|s| s.audience = "urn:emob:customer".into()).unwrap();
    }

    #[test]
    fn a_portal_without_a_provider_is_refused() {
        let error = toml::from_str::<Portal>("public_url = \"https://portal.example\"\n")
            .unwrap_err()
            .to_string();
        assert!(error.contains("sign_in"), "{error}");
    }

    #[test]
    fn an_issuer_over_plain_http_outside_loopback_is_refused() {
        for issuer in [
            "http://id.example",
            "https://user:pw@id.example",
            "https://id.example/?realm=a",
            "id.example",
        ] {
            let error = section(|s| s.issuer = issuer.into()).unwrap_err();
            assert!(error.contains("portal.sign_in.issuer"), "{error}");
        }
    }

    #[test]
    fn a_secret_by_value_is_refused_and_not_repeated() {
        let error = section(|s| s.client_secret_env = EnvRef::new("s3cret-Value")).unwrap_err();
        assert!(error.contains("client_secret_env"), "{error}");
        assert!(!error.contains("s3cret-Value"), "{error}");
        // The key that would hold the value does not exist.
        let by_value = SECTION.replace("client_secret_env", "client_secret");
        assert!(toml::from_str::<Portal>(&by_value).is_err());
    }

    #[test]
    fn an_audience_is_an_absolute_uri_and_never_the_client() {
        let error = section(|s| s.audience = s.client_id.clone()).unwrap_err();
        assert!(error.contains("names the client"), "{error}");
        for audience in ["emob", "/customer", "https://emob.example/customer#a", ""] {
            let error = section(|s| s.audience = audience.into()).unwrap_err();
            assert!(error.contains("RFC 8707"), "{audience}: {error}");
        }
    }

    #[test]
    fn scopes_without_openid_are_refused() {
        for scopes in [vec![], vec!["profile"], vec!["openid", "two words"]] {
            let error = section(|s| s.scopes = scopes.iter().map(|s| (*s).to_owned()).collect())
                .unwrap_err();
            assert!(error.contains("portal.sign_in.scopes"), "{error}");
        }
        section(|s| s.scopes = vec!["openid".into(), "offline_access".into()]).unwrap();
    }

    #[test]
    fn a_session_lasts() {
        assert!(section(|s| s.idle_minutes = 0).is_err());
        assert!(section(|s| s.absolute_hours = 0).is_err());
    }

    #[test]
    fn the_secret_is_read_from_its_variable() {
        let portal: Portal = toml::from_str(SECTION).unwrap();
        let env: Env = std::sync::Arc::new(|name| {
            (name == "EMOB_PORTAL_CLIENT_SECRET").then(|| "the-secret".to_owned())
        });
        assert_eq!(
            portal
                .sign_in
                .client_secret("portal.sign_in", &env)
                .unwrap()
                .expose(),
            "the-secret"
        );
        let unset: Env = std::sync::Arc::new(|_| None);
        assert!(
            portal
                .sign_in
                .client_secret("portal.sign_in", &unset)
                .is_err()
        );
    }
}
