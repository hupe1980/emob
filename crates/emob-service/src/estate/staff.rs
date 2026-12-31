//! `[staff]`: where the operator's staff sign in, and what their roles allow.

use super::{EstateError, SignIn};
use crate::authority::OperatorAccess;

/// `[staff]`: the provider the operator's staff sign in at.
///
/// `deskd` is its client. Every daemon checks a person's access token against
/// `sign_in.audience` and reads their roles from it. An agent's token comes from
/// the same provider, for `agent_audience`.
#[derive(Debug, Clone, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Staff {
    /// The provider, the desk's client there, and the audience of staff tokens.
    pub sign_in: SignIn,
    /// The claim of the access token that lists a person's roles: a name, or a
    /// path such as Keycloak's `realm_access.roles`.
    #[serde(default = "roles_claim")]
    pub roles_claim: String,
    /// Which of the provider's roles allow what.
    pub roles: Roles,
    /// Whom an agent's token is for: an absolute URI, never the staff audience.
    /// Required when the estate lists `[[agents]]`.
    #[serde(default)]
    pub agent_audience: Option<String>,
}

/// `[staff.roles]`: the provider's name of the role that allows each thing.
///
/// Any of them lets a person read. Somebody with none of them is refused: there
/// is no default role.
#[derive(Debug, Clone, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Roles {
    /// Read the desk and the read models.
    pub read: String,
    /// Act on stations, contracts and partners.
    #[serde(default)]
    pub write: Option<String>,
    /// Read what is billed; together with `write`, correct it.
    #[serde(default)]
    pub finance: Option<String>,
    /// Review and confirm the erasure of a customer.
    #[serde(default)]
    pub privacy: Option<String>,
}

fn roles_claim() -> String {
    "roles".to_owned()
}

impl Staff {
    /// Check the section without reading the secret.
    ///
    /// # Errors
    /// What [`SignIn::validate`] refuses, an empty role or claim name, one role
    /// name for two things, and an agent audience that is the staff audience or
    /// no absolute URI.
    pub fn validate(&self) -> Result<(), EstateError> {
        let invalid = |field: &str, reason: &str| EstateError::Invalid {
            key: format!("staff.{field}"),
            reason: reason.to_owned(),
        };
        self.sign_in.validate("staff.sign_in")?;
        if self.roles_claim.is_empty() {
            return Err(invalid("roles_claim", "expected the name of a claim"));
        }
        let mut names = std::collections::BTreeSet::new();
        for (field, name) in self.named() {
            if name.is_empty() {
                return Err(invalid(
                    &format!("roles.{field}"),
                    "expected the provider's name of a role",
                ));
            }
            if !names.insert(name) {
                return Err(invalid(
                    &format!("roles.{field}"),
                    "names a role that already allows something else",
                ));
            }
        }
        if let Some(audience) = &self.agent_audience {
            if audience == &self.sign_in.audience {
                return Err(invalid(
                    "agent_audience",
                    "is the staff audience: an agent's token would open the desk's routes",
                ));
            }
            if !url::Url::parse(audience).is_ok_and(|uri| uri.fragment().is_none()) {
                return Err(invalid(
                    "agent_audience",
                    "expected an absolute URI without fragment [RFC 8707 §2]",
                ));
            }
        }
        Ok(())
    }

    /// Refuse an audience customers' tokens are issued for as well: a customer
    /// with a like-named role would be staff.
    ///
    /// # Errors
    /// The two sections share an audience at one issuer.
    pub fn apart_from(&self, customers: &SignIn) -> Result<(), EstateError> {
        let ours = [Some(&self.sign_in.audience), self.agent_audience.as_ref()];
        if self.sign_in.issuer == customers.issuer
            && ours.into_iter().flatten().any(|a| a == &customers.audience)
        {
            return Err(EstateError::Invalid {
                key: "staff.sign_in.audience".to_owned(),
                reason: "is the audience of portal.sign_in: a customer's token would be taken here"
                    .to_owned(),
            });
        }
        Ok(())
    }

    fn named(&self) -> impl Iterator<Item = (&'static str, &str)> {
        let Roles {
            read,
            write,
            finance,
            privacy,
        } = &self.roles;
        [
            ("read", Some(read)),
            ("write", write.as_ref()),
            ("finance", finance.as_ref()),
            ("privacy", privacy.as_ref()),
        ]
        .into_iter()
        .filter_map(|(field, name)| Some((field, name?.as_str())))
    }

    /// What these roles allow; `None` when none of them is listed.
    pub(crate) fn grant(&self, roles: &[&str]) -> Option<OperatorAccess> {
        let held: Vec<&str> = self
            .named()
            .filter(|(_, name)| roles.contains(name))
            .map(|(field, _)| field)
            .collect();
        (!held.is_empty()).then(|| {
            OperatorAccess::new(
                held.contains(&"write"),
                held.contains(&"finance"),
                held.contains(&"privacy"),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECTION: &str = r#"
agent_audience = "https://emob.example/agents"
[sign_in]
issuer            = "https://id.example/realms/betreiber"
client_id         = "emob-desk"
client_secret_env = "EMOB_DESK_CLIENT_SECRET"
audience          = "https://emob.example/staff"
[roles]
read    = "emob-read"
write   = "emob-write"
finance = "emob-finance"
"#;

    fn section(change: impl FnOnce(&mut Staff)) -> Result<(), String> {
        let mut staff: Staff = toml::from_str(SECTION).unwrap();
        change(&mut staff);
        staff.validate().map_err(|e| e.to_string())
    }

    #[test]
    fn sr_473_a_role_allows_what_the_section_says_and_none_allows_nothing() {
        let staff: Staff = toml::from_str(SECTION).unwrap();
        let of = |roles: &[&str]| staff.grant(roles);
        assert_eq!(of(&[]), None);
        assert_eq!(of(&["admin", "emob-privacy"]), None);
        assert_eq!(of(&["emob-read"]), Some(OperatorAccess::default()));
        assert_eq!(
            of(&["emob-finance", "x"]),
            Some(OperatorAccess::new(false, true, false))
        );
        assert_eq!(
            of(&["emob-write", "emob-finance"]),
            Some(OperatorAccess::new(true, true, false))
        );
    }

    #[test]
    fn sr_472_audiences_and_roles_are_told_apart() {
        section(|_| {}).unwrap();
        let refused = |change: fn(&mut Staff), key: &str| {
            let error = section(change).unwrap_err();
            assert!(error.contains(key), "{error}");
        };
        refused(
            |s| s.agent_audience = Some(s.sign_in.audience.clone()),
            "staff.agent_audience",
        );
        refused(|s| s.roles.write = Some("emob-read".into()), "roles.write");
        refused(|s| s.roles.read = String::new(), "roles.read");
        refused(
            |s| s.sign_in.issuer = "http://id.example".into(),
            "staff.sign_in.issuer",
        );
        let staff: Staff = toml::from_str(SECTION).unwrap();
        let mut customers = staff.sign_in.clone();
        assert!(staff.apart_from(&customers).is_err());
        customers.audience = "https://emob.example/customer".into();
        staff.apart_from(&customers).unwrap();
    }
}
