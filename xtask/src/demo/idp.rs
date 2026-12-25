//! The identity provider the demo's customers sign in at: `portald`'s local
//! one, in this process. A build without the feature `local-idp` has none.

#[cfg(feature = "local-idp")]
pub(super) use portald::idp::Idp;

/// The person on the provider's sign-in page.
pub(super) const PERSON: &str = "mika";

/// Start it on the demo's clock, as the client the demo's estate names.
#[cfg(feature = "local-idp")]
pub(super) async fn start(
    clock: emob_service::Clock,
    client_secret: &str,
    portal: std::net::SocketAddr,
) -> anyhow::Result<Idp> {
    let idp = portald::idp::start(portald::idp::Options {
        client_secret: client_secret.to_owned(),
        people: vec![(PERSON.into(), "Mika".into())],
        ..portald::idp::Options::local(clock)
    })
    .await?;
    idp.behave(|b| b.backchannel = Some(format!("http://{portal}/customer/backchannel-logout")));
    Ok(idp)
}

/// How the desk names the demo's person: the customer ID the portal shows.
#[cfg(feature = "local-idp")]
pub(super) fn customer(idp: &Idp) -> String {
    emob_service::oidc::subject(&idp.issuer, PERSON)
}

#[cfg(not(feature = "local-idp"))]
pub(super) fn customer(_idp: &Idp) -> String {
    String::new()
}

/// What a build without the provider has in its place: nothing that starts.
#[cfg(not(feature = "local-idp"))]
pub(super) struct Idp {
    pub(super) issuer: String,
}

#[cfg(not(feature = "local-idp"))]
impl Idp {
    pub(super) fn access_token(&self, _sub: &str) -> String {
        String::new()
    }
}

#[cfg(not(feature = "local-idp"))]
pub(super) async fn start(
    _clock: emob_service::Clock,
    _client_secret: &str,
    _portal: std::net::SocketAddr,
) -> anyhow::Result<Idp> {
    anyhow::bail!(
        "the demo's customers sign in at the local identity provider: build xtask with `--features local-idp` (`just demo` does)"
    )
}
