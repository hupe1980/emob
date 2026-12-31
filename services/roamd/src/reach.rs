//! Where this node may be pointed by a partner.
//!
//! `[OCPI 2.3.0 §credentials]` makes the receiver of a registration **fetch** the
//! versions URL the registrant supplied, then the URLs that document names. Anybody
//! holding a Token A could so point this node at the cloud metadata endpoint or an
//! internal port.
//!
//! So [`ReachBack::to`] is the only way to a client. It admits `https` only; `http`, and
//! an address that resolves to loopback, a private or link-local range, the unspecified
//! address or a multicast group, only for a host the estate allowlists.
//!
//! This check gives the reason for the log. The kit enforces the same rule (the IANA
//! special-purpose registries) on every connection, redirect hop and `next` page, so a
//! name that rebinds after this lookup is refused there.

use std::net::IpAddr;

use ocpi_kit::client::{ClientConfig, OcpiClient};
use ocpi_kit::types::UrlPolicy;

/// The guard, and the two clients behind it.
#[derive(Debug, Clone)]
pub struct ReachBack {
    allow: Vec<String>,
    /// For every partner: `https`, public addresses.
    public: OcpiClient,
    /// For the allowlisted hosts alone; `None` when the estate names none.
    listed: Option<OcpiClient>,
}

impl ReachBack {
    /// A guard that allows nothing internal.
    ///
    /// # Errors
    ///
    /// No usable TLS backend.
    pub fn strict() -> Result<Self, String> {
        Self::allowing(Vec::<String>::new())
    }

    /// A guard that allows these hosts over `http` and at internal addresses.
    ///
    /// # Errors
    ///
    /// No usable TLS backend.
    pub fn allowing<I, S>(hosts: I) -> Result<Self, String>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let client = |policy: UrlPolicy| {
            OcpiClient::with_config(ClientConfig::default().with_url_policy(policy))
                .map_err(|error| format!("the OCPI client could not be built: {error}"))
        };
        let allow: Vec<String> = hosts
            .into_iter()
            .map(|host| host.into().to_ascii_lowercase())
            .filter(|host| !host.is_empty())
            .collect();
        // The kit reads an empty list as "any host", and writes an IPv6 host
        // in its brackets.
        let listed = if allow.is_empty() {
            None
        } else {
            let hosts = allow.iter().map(|host| {
                host.parse::<std::net::Ipv6Addr>()
                    .map_or_else(|_| host.clone(), |ip| format!("[{ip}]"))
            });
            Some(client(UrlPolicy::permissive().with_allowed_hosts(hosts))?)
        };
        Ok(Self {
            allow,
            public: client(UrlPolicy::default())?,
            listed,
        })
    }

    /// The client that may call `url`, whose host is resolved here once.
    ///
    /// # Errors
    ///
    /// Why it may not be called. Not for the partner that named it: what a name
    /// resolves to in here is not its business.
    pub async fn to(&self, url: &str) -> Result<&OcpiClient, String> {
        let uri: http::Uri = url
            .parse()
            .map_err(|error| format!("{url} is not a URL this node will reach back to: {error}"))?;
        let host = uri
            .host()
            .ok_or_else(|| format!("{url} names no host"))?
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_ascii_lowercase();
        let listed = self.listed.as_ref().filter(|_| self.allow.contains(&host));
        let port = match uri.scheme_str() {
            Some("https") => uri.port_u16().unwrap_or(443),
            Some("http") if listed.is_some() => uri.port_u16().unwrap_or(80),
            Some("http") => {
                return Err(format!(
                    "{url} is not https: a credentials token sent in clear is one anybody on the \
                     path can present, and {host} is not on this estate's allowlist"
                ));
            }
            _ => return Err(format!("{url} is neither https nor http")),
        };
        if let Some(client) = listed {
            return Ok(client);
        }
        let addresses: Vec<IpAddr> = tokio::net::lookup_host((host.as_str(), port))
            .await
            .map_err(|error| format!("{host} does not resolve: {error}"))?
            .map(|socket| socket.ip())
            .collect();
        if addresses.is_empty() {
            return Err(format!("{host} resolves to nothing"));
        }
        if let Some(internal) = addresses.iter().find(|address| is_internal(**address)) {
            return Err(format!(
                "{host} resolves to {internal}, an internal address: this node does not reach \
                 into its own network on a registrant's say-so"
            ));
        }
        Ok(&self.public)
    }
}

/// Anything that is not a globally reachable unicast address, by the IANA
/// special-purpose registries — the rule `ocpi-kit`'s resolver enforces on the
/// connection itself.
#[must_use]
pub fn is_internal(address: IpAddr) -> bool {
    !UrlPolicy::default().permits_address(address)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sr_045_sr_037_the_metadata_endpoint_is_never_reached() {
        let guard = ReachBack::strict().unwrap();
        let refusal = guard
            .to("http://169.254.169.254/latest/meta-data")
            .await
            .expect_err("plain http to a link-local address");
        assert!(refusal.contains("not https"), "{refusal}");
        let refusal = guard
            .to("https://169.254.169.254/ocpi/versions")
            .await
            .expect_err("https does not make an internal address external");
        assert!(refusal.contains("internal address"), "{refusal}");
    }

    #[tokio::test]
    async fn sr_045_sr_037_loopback_and_private_ranges_are_refused_unless_allowlisted() {
        let guard = ReachBack::strict().unwrap();
        for url in [
            "https://127.0.0.1:8443/ocpi/versions",
            "https://10.0.0.7/ocpi/versions",
            "https://[::1]/ocpi/versions",
            "https://[::ffff:192.168.1.1]/ocpi/versions",
        ] {
            assert!(guard.to(url).await.is_err(), "{url}");
        }
        let demo = ReachBack::allowing(["127.0.0.1", "::1"]).unwrap();
        for url in [
            "http://127.0.0.1:9583/ocpi/versions",
            "http://[::1]:9583/ocpi/versions",
        ] {
            let client = demo.to(url).await.unwrap();
            let policy = &client.config().url_policy;
            assert!(policy.check(&url.parse().unwrap()).is_ok(), "{url}");
            // The client that reaches the listed host reaches no other.
            let other = "https://10.0.0.7/ocpi/versions".parse().unwrap();
            assert!(policy.check(&other).is_err());
        }
        assert!(
            demo.to("http://10.0.0.7/ocpi/versions").await.is_err(),
            "the allowlist names hosts, not a licence for http"
        );
    }

    #[test]
    fn a_public_address_is_not_internal() {
        assert!(!is_internal("8.8.8.8".parse().unwrap()));
        assert!(!is_internal("2a00:1450:4001::1".parse().unwrap()));
        assert!(is_internal("100.64.0.1".parse().unwrap()));
        // Ranges the registries name that a hand-written list missed.
        assert!(is_internal("198.18.0.1".parse().unwrap()), "benchmarking");
        assert!(
            is_internal("192.0.0.8".parse().unwrap()),
            "IETF protocol assignments"
        );
    }
}
