//! The identity provider the demo's customer, staff and agents sign in at:
//! `emob-service`'s local one, in this process. A build without the feature
//! `local-idp` has none.

#[cfg(feature = "local-idp")]
pub(super) use emob_service::idp::Idp;

/// The customer on the provider's sign-in page.
pub(super) const PERSON: &str = "mika";
/// Who works at the desk and may do everything there; `ben` only reads.
pub(super) const CLERK: &str = "ada";
/// What the desk calls them.
pub(super) const CLERK_NAME: &str = "Ada Muster";
#[cfg(feature = "local-idp")]
const EVERY_ROLE: [&str; 4] = ["read", "write", "finance", "privacy"];

/// Start it, as the clients the demo's estate names. Its tokens are dated by
/// the real time, by which every daemon judges a sign-in, whatever morning the
/// demo plays.
#[cfg(feature = "local-idp")]
pub(super) async fn start(
    client_secret: &str,
    portal: std::net::SocketAddr,
    desk: std::net::SocketAddr,
) -> anyhow::Result<Idp> {
    use emob_service::idp::{Options, Person};
    let idp = emob_service::idp::start(Options {
        client_secret: client_secret.to_owned(),
        people: vec![
            Person::new(PERSON, "Mika", &[]),
            Person::new(CLERK, CLERK_NAME, &EVERY_ROLE),
            Person::new("ben", "Ben Beispiel", &["read"]),
        ],
        agents: super::agent::names(),
        ..Options::local(emob_service::system_clock())
    })
    .await?;
    idp.behave(|b| {
        b.backchannel = Some(format!("http://{portal}/customer/backchannel-logout"));
        b.desk_backchannel = Some(format!("http://{desk}/backchannel-logout"));
        // The demo's own calls hold one token through the morning.
        b.access_seconds = 8 * 3600;
    });
    Ok(idp)
}

/// The clerk's access token, for what the demo does in their name.
#[cfg(feature = "local-idp")]
pub(super) fn clerk(idp: &Idp) -> String {
    idp.staff_token(CLERK, &EVERY_ROLE)
}

/// How the desk names the demo's customer: the customer ID the portal shows.
#[cfg(feature = "local-idp")]
pub(super) fn customer(idp: &Idp) -> String {
    emob_service::oidc::subject(&idp.issuer, PERSON)
}

/// None is ever made: `start` refuses first.
#[cfg(not(feature = "local-idp"))]
pub(super) struct Idp {
    pub(super) issuer: String,
    never: std::convert::Infallible,
}

#[cfg(not(feature = "local-idp"))]
impl Idp {
    pub(super) fn access_token(&self, _: &str) -> String {
        match self.never {}
    }
    pub(super) fn agent_token(&self, _: &str) -> String {
        match self.never {}
    }
    pub(super) fn operator(&self, _: &str) -> emob_service::Actor {
        match self.never {}
    }
    pub(super) async fn enter(&self, _: &str, _: &str) -> std::io::Result<String> {
        match self.never {}
    }
}

#[cfg(not(feature = "local-idp"))]
#[expect(
    clippy::unused_async,
    reason = "the signature of the provider that is there"
)]
pub(super) async fn start(
    _: &str,
    _: std::net::SocketAddr,
    _: std::net::SocketAddr,
) -> anyhow::Result<Idp> {
    anyhow::bail!(
        "this build has no local identity provider: run `just demo`, or `cargo run -p xtask --features local-idp -- demo`"
    )
}

#[cfg(not(feature = "local-idp"))]
pub(super) fn clerk(idp: &Idp) -> String {
    match idp.never {}
}

#[cfg(not(feature = "local-idp"))]
pub(super) fn customer(idp: &Idp) -> String {
    match idp.never {}
}
