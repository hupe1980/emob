//! `/.well-known/security.txt`: the operator's file, served as written [RFC 9116].
//!
//! The file names whoever runs the deployment, so the operator writes it and
//! signs it offline with an `OpenPGP` cleartext signature [RFC 9116 §2.3]. emob
//! drafts it from the estate's `[security]` section ([`draft`]) and checks it
//! ([`SecurityTxt::standing`]); it never writes or moves a field, and holds no
//! signing key. `Expires` is the operator's date: it exists to force a review.
//!
//! The check is a function of the file, the daemon's own public URL and an
//! instant, so a test can hold a signed fixture to any day.

use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

/// How long before `Expires` the health check turns to degraded.
pub const WARN_DAYS: i64 = 30;

/// The longest `Expires` may lie ahead [RFC 9116 §2.5.5]: "less than a year".
pub const MAX_DAYS_AHEAD: i64 = 365;

/// The path every served file names in its `Canonical` line.
pub const PATH: &str = "/.well-known/security.txt";

/// A security.txt as the operator wrote it, and the fields emob checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityTxt {
    bytes: Vec<u8>,
    contact: Vec<String>,
    expires: Vec<String>,
    canonical: Vec<String>,
}

/// What a daemon does with its file at an instant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Standing {
    /// Served; nothing to say.
    Good,
    /// Served, and the health check says it lapses soon.
    Expiring {
        /// The operator's `Expires`.
        expires: OffsetDateTime,
    },
    /// Past its `Expires`, still served, and the health check says so: a
    /// stale contact still beats none, and the date stays the operator's.
    Expired {
        /// The operator's `Expires`.
        expires: OffsetDateTime,
    },
    /// Not served: the route answers 404 and the health check says why.
    Refused {
        /// What an operator needs to read.
        reason: String,
    },
}

impl SecurityTxt {
    /// Read a file, signed or not. Only the fields are read here; whether they
    /// hold is [`standing`](Self::standing)'s question, so a file that fails is
    /// still reported, not refused at start.
    #[must_use]
    pub fn read(bytes: Vec<u8>) -> Self {
        let text = String::from_utf8_lossy(&bytes);
        let signed = signed_body(&text);
        let body = signed.as_deref().unwrap_or(&text);
        let (mut contact, mut expires, mut canonical) = (Vec::new(), Vec::new(), Vec::new());
        for line in body.lines() {
            let line = line.trim_end_matches('\r');
            let Some((name, value)) = line.split_once(':') else {
                continue;
            };
            let value = value.trim().to_owned();
            match name.trim().to_ascii_lowercase().as_str() {
                "contact" => contact.push(value),
                "expires" => expires.push(value),
                "canonical" => canonical.push(value),
                _ => {}
            }
        }
        Self {
            bytes,
            contact,
            expires,
            canonical,
        }
    }

    /// The file as the operator wrote it, byte for byte.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Whether the daemon at `own` (its public origin) serves this file at `now`.
    ///
    /// Refused when `Contact` is missing [RFC 9116 §2.5.3], when `Expires` is
    /// missing, repeated or a year or more ahead [RFC 9116 §2.5.5], when no
    /// `Canonical` names `own` [RFC 9116 §2.5.2], or when `own` is not HTTPS
    /// (`http://` is let through on loopback only, for a local estate). A file
    /// past its `Expires` is [`Standing::Expired`]: still served, since a
    /// stale contact still beats none.
    #[must_use]
    pub fn standing(&self, own: Option<&str>, now: OffsetDateTime) -> Standing {
        let refused = |reason: String| Standing::Refused { reason };
        if self.contact.is_empty() {
            return refused("security.txt names no Contact".into());
        }
        let expires = match self.expires.as_slice() {
            [one] => match OffsetDateTime::parse(one, &Rfc3339) {
                Ok(expires) => expires,
                Err(_) => return refused(format!("security.txt Expires {one:?} is not RFC 3339")),
            },
            [] => return refused("security.txt has no Expires".into()),
            _ => return refused("security.txt has more than one Expires".into()),
        };
        if expires - now >= time::Duration::days(MAX_DAYS_AHEAD) {
            return refused(format!(
                "security.txt Expires {} is a year or more ahead",
                day(expires)
            ));
        }
        let Some(own) = own.map(|own| own.trim_end_matches('/')) else {
            return refused(
                "this daemon has no public URL for the file's Canonical to name".into(),
            );
        };
        if !own.starts_with("https://") && !loopback(own) {
            return refused(format!(
                "{own} is not HTTPS; security.txt is served over HTTPS only"
            ));
        }
        let wanted = format!("{own}{PATH}");
        if !self.canonical.contains(&wanted) {
            return refused(format!("security.txt has no Canonical: {wanted}"));
        }
        if expires <= now {
            return Standing::Expired { expires };
        }
        if expires - now < time::Duration::days(WARN_DAYS) {
            return Standing::Expiring { expires };
        }
        Standing::Good
    }
}

/// The signed text of an `OpenPGP` cleartext signature, dash-escaping undone, or
/// `None` for a file that is not one: the signature RFC 9116 asks for [RFC 9116 §2.3].
fn signed_body(text: &str) -> Option<String> {
    let rest = text.strip_prefix("-----BEGIN PGP SIGNED MESSAGE-----")?;
    // The armour headers (`Hash: …`) end at the first empty line.
    let (_, body) = rest
        .split_once("\n\n")
        .or_else(|| rest.split_once("\r\n\r\n"))?;
    let (body, _) = body.split_once("-----BEGIN PGP SIGNATURE-----")?;
    Some(
        body.lines()
            .map(|line| line.strip_prefix("- ").unwrap_or(line))
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

fn loopback(origin: &str) -> bool {
    let host = origin
        .strip_prefix("http://")
        .unwrap_or_default()
        .split([':', '/'])
        .next()
        .unwrap_or_default();
    matches!(host, "127.0.0.1" | "localhost") || origin.starts_with("http://[::1]")
}

fn day(at: OffsetDateTime) -> String {
    at.date().to_string()
}

/// A draft of the file from the estate's `[security]` section.
///
/// The operator reads it, signs it and names it in `[security] file`. It has one
/// `Canonical` per public URL the estate's daemons answer on [RFC 9116 §2.5.2].
#[cfg(feature = "serde")]
#[must_use]
pub fn draft(security: &crate::estate::Security, public_urls: &[String]) -> String {
    let mut text = String::from(
        "# Drafted by `emob security-txt`. Read it, then sign it:\n\
         #   gpg --clearsign --output security.txt draft.txt\n\
         # and name the signed file in [security] file.\n",
    );
    let mut field = |name: &str, value: &str| {
        text.push_str(name);
        text.push_str(": ");
        text.push_str(value);
        text.push('\n');
    };
    for uri in security.contact() {
        field("Contact", uri);
    }
    if let Some(expires) = security.expires() {
        field("Expires", expires);
    }
    for uri in security.encryption() {
        field("Encryption", uri);
    }
    if let Some(uri) = security.acknowledgments() {
        field("Acknowledgments", uri);
    }
    if let Some(uri) = security.policy() {
        field("Policy", uri);
    }
    if !security.preferred_languages().is_empty() {
        field(
            "Preferred-Languages",
            &security.preferred_languages().join(", "),
        );
    }
    for uri in security.csaf() {
        field("CSAF", uri);
    }
    for origin in public_urls {
        field(
            "Canonical",
            &format!("{}{PATH}", origin.trim_end_matches('/')),
        );
    }
    text
}

/// The estate sections a draft reads: `[security]` and every public URL.
#[cfg(feature = "serde")]
#[derive(serde::Deserialize)]
struct Draftable {
    #[serde(default)]
    security: Option<crate::estate::Security>,
    #[serde(default)]
    portal: Option<PublicUrl>,
    #[serde(default)]
    receipts: Option<PublicUrl>,
    #[serde(default)]
    billing: Option<PublicUrl>,
}

/// A section's `public_url`, and nothing else it holds.
#[cfg(feature = "serde")]
#[derive(serde::Deserialize)]
struct PublicUrl {
    #[serde(default)]
    public_url: Option<String>,
}

/// [`draft`] for an estate's text and the URLs the internet reaches it on.
///
/// Its `[security]` section, and a `Canonical` for each of `[portal]`,
/// `[receipts]` and `[billing]`; `deskd`, the internal desk, serves none.
///
/// # Errors
///
/// The estate does not parse, has no `[security]`, or lacks the `contact` or
/// `expires` without which a file is never served.
#[cfg(feature = "serde")]
pub fn draft_estate(text: &str) -> Result<String, String> {
    let draftable: Draftable = crate::estate::from_str(text).map_err(|error| error.to_string())?;
    let security = draftable
        .security
        .ok_or("the estate has no [security] section to draft from")?;
    if security.contact().is_empty() || security.expires().is_none() {
        return Err(
            "[security] needs contact and expires: a file without them is never served".into(),
        );
    }
    let mut urls: Vec<String> = [draftable.portal, draftable.receipts, draftable.billing]
        .into_iter()
        .flatten()
        .filter_map(|section| section.public_url)
        .collect();
    urls.sort();
    urls.dedup();
    Ok(draft(&security, &urls))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> OffsetDateTime {
        OffsetDateTime::parse(text, &Rfc3339).unwrap()
    }

    const OWN: Option<&str> = Some("https://receipts.example.org");

    fn file(fields: &str) -> SecurityTxt {
        SecurityTxt::read(fields.as_bytes().to_vec())
    }

    #[test]
    fn a_file_is_judged_on_its_contact_expiry_and_canonical() {
        let good = file(
            "Contact: mailto:security@example.org\nExpires: 2027-06-30T00:00:00Z\n\
             Canonical: https://receipts.example.org/.well-known/security.txt\n",
        );
        assert_eq!(
            good.standing(OWN, at("2027-01-01T00:00:00Z")),
            Standing::Good
        );
        assert_eq!(
            good.standing(OWN, at("2027-06-10T00:00:00Z")),
            Standing::Expiring {
                expires: at("2027-06-30T00:00:00Z")
            }
        );
        assert_eq!(
            good.standing(OWN, at("2027-07-01T00:00:00Z")),
            Standing::Expired {
                expires: at("2027-06-30T00:00:00Z")
            }
        );
        for (now, own, why) in [
            ("2026-06-30T00:00:00Z", OWN, "a year or more ahead"),
            (
                "2027-01-01T00:00:00Z",
                Some("https://desk.example.org"),
                "no Canonical: https://desk.example.org/.well-known/security.txt",
            ),
            (
                "2027-01-01T00:00:00Z",
                Some("http://receipts.example.org"),
                "not HTTPS",
            ),
            ("2027-01-01T00:00:00Z", None, "no public URL"),
        ] {
            match good.standing(own, at(now)) {
                Standing::Refused { reason } => assert!(reason.contains(why), "{reason}"),
                other => panic!("{now} {own:?}: {other:?}"),
            }
        }
        let anonymous = file("Expires: 2027-06-30T00:00:00Z\n");
        assert!(matches!(
            anonymous.standing(OWN, at("2027-01-01T00:00:00Z")),
            Standing::Refused { reason } if reason.contains("Contact")
        ));
    }

    #[test]
    fn a_cleartext_signature_is_read_through_and_served_as_written() {
        let signed = "-----BEGIN PGP SIGNED MESSAGE-----\nHash: SHA512\n\n\
                      Contact: mailto:security@example.org\nExpires: 2027-06-30T00:00:00Z\n\
                      - -- a dash-escaped line\n\
                      Canonical: https://receipts.example.org/.well-known/security.txt\n\
                      -----BEGIN PGP SIGNATURE-----\n\nAAAA\n-----END PGP SIGNATURE-----\n";
        let read = file(signed);
        assert_eq!(read.bytes(), signed.as_bytes());
        assert_eq!(
            read.standing(OWN, at("2027-01-01T00:00:00Z")),
            Standing::Good
        );
        // A field in the signature block is not a field of the file.
        let outside = "-----BEGIN PGP SIGNED MESSAGE-----\nHash: SHA512\n\nExpires: 2027-06-30T00:00:00Z\n\
                       -----BEGIN PGP SIGNATURE-----\nContact: mailto:x@example.org\n-----END PGP SIGNATURE-----\n";
        assert!(matches!(
            file(outside).standing(OWN, at("2027-01-01T00:00:00Z")),
            Standing::Refused { .. }
        ));
    }

    #[test]
    fn a_local_estate_on_loopback_is_let_through_over_http() {
        let local = file(
            "Contact: mailto:security@example.org\nExpires: 2027-06-30T00:00:00Z\n\
             Canonical: http://127.0.0.1:8081/.well-known/security.txt\n",
        );
        assert_eq!(
            local.standing(Some("http://127.0.0.1:8081"), at("2027-01-01T00:00:00Z")),
            Standing::Good
        );
    }
}
