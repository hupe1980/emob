//! The HTTP surface a peer registers with and pushes to.
//!
//! Two modules, and the first is not optional: `[OCPI 2.3.0 §credentials]`
//! makes Credentials symmetric and required of every implementation. The second
//! is the one this node exists for — a partner's charge detail record, through
//! the four gates `Roamd::receive` already applies, in the order that makes them
//! mean something.
//!
//! Every module is served once per version in [`crate::peering::versions`],
//! under `/ocpi/<version>/`, by the same handlers: the kit carries an older body
//! onto the 2.3.0 model and back. A partner is registered in the version whose
//! credentials endpoint it called, and may call no other.
//!
//! OCPI 2.1.1 writes no role, so one connection is one CPO and one eMSP. A
//! 2.1.1 eMSP registers at `/ocpi`, a 2.1.1 CPO at [`LEGACY_EMSP`] below it.
//!
//! Nothing here decides anything. Every rule is [`crate::Roamd`]'s and every document
//! is `emob-roam`'s; what is added is the socket, and the one fact a socket
//! brings with it — **who** is calling.

use std::sync::{Arc, Mutex};

use ocpi_kit::VersionNumber;
use ocpi_kit::client::{ClientConfig, Discovered, OcpiClient, Selected};
use ocpi_kit::server::{
    CdrsReceiver, CredentialsHandler, Handled, OcpiErrorResponse, OcpiRouter, RequestContext,
    ServerConfig,
};
use ocpi_kit::transport::{CredentialsToken, OcpiError, RequestIds};
use ocpi_kit::types::Url;
use ocpi_kit::v2_3_0::credentials::{Credentials, PartyRole};
use ocpi_kit::v2_3_0::types::Role;

use crate::peering::{Registration, Registry, versions};
use crate::{Node, Verdict};
use emob_roam::crossing::AbsorbLossy as _;
use emob_service::Actor;

/// How a registration's own token is minted.
///
/// An argument rather than a `rand` call inside the handler, for the reason
/// every instant in this workspace is one: a handshake replayed in a test has to
/// produce the same bytes, and a token generator reached through ambient
/// randomness is the one thing in a handshake that cannot be replayed.
pub type MintToken = Arc<dyn Fn(&str) -> String + Send + Sync>;

/// The credentials module: registration, rotation and unregistration.
pub struct Handshake<J: emob_service::journal::Journal> {
    /// This node's own credentials, as it hands them to a peer.
    me: Credentials,
    node: Arc<Mutex<Node<J>>>,
    client: OcpiClient,
    mint: MintToken,
    reach: crate::reach::ReachBack,
}

impl<J: emob_service::journal::Journal> Clone for Handshake<J> {
    fn clone(&self) -> Self {
        Self {
            me: self.me.clone(),
            node: Arc::clone(&self.node),
            client: self.client.clone(),
            mint: Arc::clone(&self.mint),
            reach: self.reach.clone(),
        }
    }
}

/// Where, below the OCPI root, this node is an OCPI 2.1.1 eMSP: a CPO partner
/// on 2.1.1 reads its versions here.
pub const LEGACY_EMSP: &str = "emsp";

/// The refusal of a partner no served version reaches `[OCPI 2.2.1
/// §credentials]`, naming what it offered.
fn nothing_common(peer_id: &str, discovered: &Discovered) -> String {
    let offered: Vec<_> = discovered
        .versions()
        .iter()
        .map(|v| v.version.to_string())
        .collect();
    format!("no common version: {peer_id} offers {}", offered.join(", "))
}

/// The newest version both sides serve.
fn common(peer_id: &str, discovered: &Discovered) -> Result<VersionNumber, String> {
    versions()
        .into_iter()
        .find(|ours| discovered.versions().iter().any(|v| v.version == *ours))
        .ok_or_else(|| nothing_common(peer_id, discovered))
}

/// The version whose credentials endpoint a request arrived at.
fn called(context: &RequestContext) -> Result<VersionNumber, OcpiError> {
    versions()
        .into_iter()
        .find(|version| {
            context
                .endpoint
                .as_str()
                .ends_with(&format!("/{version}/credentials"))
        })
        .ok_or_else(|| OcpiError::NotFound("no such credentials endpoint".into()))
}

impl<J: emob_service::journal::Journal> Handshake<J> {
    /// A handler over this node's own credentials object.
    ///
    /// # Errors
    ///
    /// The `reqwest` failure when no TLS backend is available, as text — see
    /// `dispatch::DispatchSetupError` for why the type is not named.
    /// `reach` is the guard every reach-back passes before a request is made
    /// (SR-037): the router is never mounted without one.
    pub fn new(
        me: Credentials,
        node: Arc<Mutex<Node<J>>>,
        mint: MintToken,
        config: ClientConfig,
        reach: crate::reach::ReachBack,
    ) -> Result<Self, String> {
        Ok(Self {
            me,
            node,
            client: OcpiClient::with_config(config).map_err(|error| error.to_string())?,
            mint,
            reach,
        })
    }

    /// The step `[OCPI 2.3.0 §credentials]` will not let a registration skip.
    ///
    /// > *When the initializing party requests data from the other party during
    /// > the open POST call to its credentials endpoint. If one of the GETs can
    /// > not be processed, the party should return this error in the POST
    /// > response.*
    ///
    /// A peer that hands over a token nobody can use has not registered, and
    /// recording it would leave this node holding a credential for a platform it
    /// cannot reach. The failure is `3001`, which is what the paragraph names.
    ///
    /// The registration is in `version`, the one whose endpoint was called, so
    /// the partner has to offer it.
    async fn reach_back(
        &self,
        peer_id: &str,
        version: &VersionNumber,
        credentials: &Credentials,
    ) -> Result<Selected, OcpiError> {
        // Before anything is sent: a registrant's URL is a request this node
        // makes on its behalf.
        self.reach
            .admit(credentials.url.as_str())
            .await
            .map_err(|why| OcpiError::Remote {
                status_code: ocpi_kit::transport::StatusCode::new(3001),
                status_message: Some(why),
            })?;
        let token = CredentialsToken::new(credentials.token.as_str())
            .map_err(|error| OcpiError::Unauthorized(error.to_string()))?;
        let discovered = ocpi_kit::client::Registration::new(credentials.url.clone(), token)
            .discover(self.client.transport())
            .await
            .map_err(|error| OcpiError::Remote {
                status_code: ocpi_kit::transport::StatusCode::new(3001),
                status_message: Some(format!(
                    "this node could not read {}'s versions with the token it was given, so \
                         the registration would leave it holding a credential for a platform it \
                         cannot reach: {error}",
                    credentials.url.as_str()
                )),
            })?;
        // Nothing in common is refused before anything is stored or issued.
        if !discovered.versions().iter().any(|v| v.version == *version) {
            return Err(OcpiError::Remote {
                status_code: ocpi_kit::transport::StatusCode::UNSUPPORTED_VERSION,
                status_message: Some(format!(
                    "registering in {version}: {}",
                    nothing_common(peer_id, &discovered)
                )),
            });
        }
        // `select` fetches the **version details**, which is where the
        // peer's endpoints are. Reading the versions list alone tells this node
        // where the peer's directory is and not where to push a record — and
        // this is the only moment the endpoints are on offer (D330).
        let selected = discovered
            .select(self.client.transport(), version)
            .await
            .map_err(|error| OcpiError::Remote {
                status_code: ocpi_kit::transport::StatusCode::new(3002),
                status_message: Some(format!(
                    "{} published no version details this node can use, so there is nothing to \
                     register at: {error}",
                    credentials.url.as_str()
                )),
            })?;
        Ok(selected)
    }

    /// Turn a peer's credentials, once reached, into the registration this node
    /// keeps — and the credentials it answers with.
    fn accept(
        &self,
        peer_id: &str,
        credentials: &Credentials,
        selected: &Selected,
        previous: Option<&emob_service::vault::Digest>,
    ) -> Handled<Credentials> {
        let issued = (self.mint)(peer_id);
        // Digested and sealed before anything is recorded: the journal holds
        // neither token (SR-044).
        let mut node = lock(&self.node);
        let peers = node.state().peers();
        let current = peers.registered().find(|r| r.peer_id == peer_id);
        if !peers.has_offer_for(peer_id) || current.map(|r| &r.incoming) != previous {
            return Err(OcpiError::Unauthorized(
                "registration changed during discovery".into(),
            ));
        }
        let key = node.key();
        let registration = Registration {
            peer_id: peer_id.to_owned(),
            incoming: key.digest(crate::peering::INCOMING, issued.as_bytes()),
            outgoing: key.seal_str(crate::peering::OUTGOING, credentials.token.as_str()),
            raw_token: selected.quirks().send_unencoded_token,
            versions_url: credentials.url.as_str().to_owned(),
            version: selected.version().clone(),
            endpoints: selected
                .details()
                .endpoints
                .iter()
                .map(|endpoint| crate::peering::Endpoint {
                    module: endpoint.identifier.to_string(),
                    role: endpoint.role.to_string(),
                    url: endpoint.url.as_str().to_owned(),
                })
                .collect(),
            roles: approved_roles(node.state(), peer_id, credentials)?,
        };
        // Journalled before the peer is told, and a journal that refuses halts
        // the node: a token this node has issued and cannot reproduce is one a
        // partner will present to a `401` for ever.
        let by = partner(peer_id)?;
        node.register(&by, registration)
            .map_err(|error| OcpiError::Remote {
                status_code: ocpi_kit::transport::StatusCode::new(3000),
                status_message: Some(format!(
                    "this node could not record the registration, so it will not issue a token it \
                     cannot reproduce: {error}"
                )),
            })?;
        let mut mine = self.me.clone();
        mine.token = issued.into();
        Ok(mine)
    }
}

impl<J: emob_service::journal::Journal> Handshake<J> {
    /// Register with a partner from this side `[OCPI 2.3.0 §credentials]`:
    /// read its versions and details with the Token A it handed over, send
    /// this node's credentials with a fresh Token B, and keep the Token C it
    /// answers with. Every endpoint must be on the versions URL's origin, and
    /// on `https` unless it is loopback, before Token B is sent (SR-152).
    ///
    /// # Errors
    ///
    /// The clause that failed, never a token (SR-151).
    pub async fn initiate(
        &self,
        peer_id: &str,
        versions: &str,
        token_a: &str,
    ) -> Result<(), String> {
        self.reach.admit(versions).await?;
        let url = Url::new_lenient(versions.to_owned());
        let token = CredentialsToken::new(token_a)
            .map_err(|_| "credentials: Token A is not a token".to_owned())?;
        let discovered = ocpi_kit::client::Registration::new(url, token)
            .discover(self.client.transport())
            .await
            .map_err(|error| format!("versions: {}", clause(&error)))?;
        let version = common(peer_id, &discovered).map_err(|why| format!("versions: {why}"))?;
        let selected = discovered
            .select(self.client.transport(), &version)
            .await
            .map_err(|error| format!("version details: {}", clause(&error)))?;
        let origin = origin(versions).ok_or("versions: not an absolute URL")?;
        for endpoint in &selected.details().endpoints {
            let at = endpoint.url.as_str();
            if origin_of(at) != Some(origin.clone()) {
                return Err(format!(
                    "version details: the {} endpoint is outside {origin}",
                    endpoint.identifier
                ));
            }
            if at.starts_with("http://") && !loopback(at) {
                return Err(format!(
                    "version details: the {} endpoint is not https",
                    endpoint.identifier
                ));
            }
        }
        let issued = (self.mint)(peer_id);
        let mut mine = if version == VersionNumber::V2_1_1 {
            self.as_legacy(peer_id)?
        } else {
            self.me.clone()
        };
        mine.token = issued.clone().into();
        let endpoints = selected
            .details()
            .endpoints
            .iter()
            .map(|endpoint| crate::peering::Endpoint {
                module: endpoint.identifier.to_string(),
                role: endpoint.role.to_string(),
                url: endpoint.url.as_str().to_owned(),
            })
            .collect();
        let version = selected.version().clone();
        let peer = selected
            .register(self.client.transport(), &mine)
            .await
            .map_err(|error| format!("credentials: {}", clause(&error)))?;
        let mut node = lock(&self.node);
        let roles = granted_roles(node.state(), peer_id, peer.roles())?;
        let key = node.key();
        let registration = Registration {
            peer_id: peer_id.to_owned(),
            incoming: key.digest(crate::peering::INCOMING, issued.as_bytes()),
            outgoing: key.seal_str(crate::peering::OUTGOING, peer.token().expose_secret()),
            raw_token: peer.quirks().send_unencoded_token,
            versions_url: versions.to_owned(),
            version,
            endpoints,
            roles,
        };
        node.register(&Actor::Estate, registration)
            .map_err(|error| format!("this node could not record the registration: {error}"))
    }
}

impl<J: emob_service::journal::Journal> Handshake<J> {
    /// This node's credentials for a 2.1.1 partner: the one role the partner
    /// does not hold, and the versions URL that serves it.
    fn as_legacy(&self, peer_id: &str) -> Result<Credentials, String> {
        let party: emob_core::PartyId = peer_id
            .parse()
            .map_err(|_| format!("{peer_id} is not a party"))?;
        let (cpo, emsp) = {
            let node = lock(&self.node);
            let grant = node
                .state()
                .registry()
                .get(&party)
                .ok_or_else(|| format!("{peer_id} is not a partner in the estate"))?;
            (
                grant.has_role(emob_core::Role::Cpo) || !grant.cdr_owners.is_empty(),
                grant.has_role(emob_core::Role::Emsp),
            )
        };
        match (cpo, emsp) {
            (false, true) => Ok(self.only(Role::Cpo)),
            (true, false) => Ok(self.legacy_emsp()),
            _ => Err(format!(
                "credentials: an OCPI 2.1.1 connection has one CPO and one eMSP, and the estate \
                 does not grant {peer_id} exactly one of the two"
            )),
        }
    }

    fn only(&self, role: Role) -> Credentials {
        let mut mine = self.me.clone();
        mine.roles.retain(|held| held.role == role);
        mine
    }

    /// This node as an eMSP on 2.1.1, read at [`LEGACY_EMSP`].
    fn legacy_emsp(&self) -> Credentials {
        let mut mine = self.only(Role::Emsp);
        let root = mine.url.as_str().trim_end_matches("/versions").to_owned();
        mine.url = Url::new_lenient(format!("{root}/{LEGACY_EMSP}/versions"));
        mine
    }

    /// The party this node is in `role`.
    fn party(&self, role: Role) -> Option<PartyRole> {
        self.me.party_roles().find(|held| held.role == role)
    }
}

/// An OCPI error as the clause it failed, without anything it carried.
pub(crate) fn clause(error: &OcpiError) -> String {
    match error {
        OcpiError::Remote { status_code, .. } => format!("the partner answered OCPI {status_code}"),
        OcpiError::Unauthorized(_) => "the partner refused the token".to_owned(),
        // The partner's own words are not repeated: a body can echo the token
        // it was sent (SR-151).
        OcpiError::MalformedJson(_) => "the partner answered HTTP 400".to_owned(),
        OcpiError::Status { code, .. } => format!("the partner answered HTTP {code}"),
        OcpiError::Decode { path, .. } => format!("the partner's answer does not decode at {path}"),
        OcpiError::Invalid(_) => "the partner's answer does not conform to OCPI".to_owned(),
        other => {
            let text = other.to_string();
            text.chars().take(200).collect()
        }
    }
}

fn origin(url: &str) -> Option<String> {
    origin_of(url)
}

fn origin_of(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let host = rest.split('/').next()?;
    Some(format!("{scheme}://{host}"))
}

fn loopback(url: &str) -> bool {
    origin_of(url).is_some_and(|o| {
        o.starts_with("http://127.")
            || o.starts_with("http://localhost")
            || o.starts_with("http://[::1]")
    })
}

/// The roles a partner declared that the estate grants it: what this side
/// approves when it starts the registration. A role the partner did not
/// declare is not granted, however the estate would allow it.
fn granted_roles(
    state: &crate::Roamd,
    peer_id: &str,
    declared: &[ocpi_kit::v2_3_0::credentials::PartyRole],
) -> Result<Vec<(emob_core::PartyId, emob_core::Role)>, String> {
    let grant = peer_id
        .parse()
        .ok()
        .and_then(|party| state.registry().get(&party))
        .ok_or_else(|| format!("{peer_id} is not a partner in the estate"))?;
    let mut roles = Vec::new();
    for held in declared {
        let Ok(party) = emob_core::PartyId::new(
            held.party.country_code.as_str(),
            held.party.party_id.as_str(),
        ) else {
            continue;
        };
        let role = match held.role {
            ocpi_kit::v2_3_0::types::Role::Cpo => emob_core::Role::Cpo,
            ocpi_kit::v2_3_0::types::Role::Emsp => emob_core::Role::Emsp,
            _ => continue,
        };
        if grant.permits_role(&party, role) && !roles.contains(&(party.clone(), role)) {
            roles.push((party, role));
        }
    }
    if roles.is_empty() {
        return Err("credentials: the partner registered no party the estate grants".to_owned());
    }
    Ok(roles)
}

fn approved_roles(
    state: &crate::Roamd,
    peer_id: &str,
    credentials: &Credentials,
) -> Result<Vec<(emob_core::PartyId, emob_core::Role)>, OcpiError> {
    let unavailable = || OcpiError::Unauthorized("unapproved business role".into());
    let grant = state
        .registry()
        .get(&peer_id.parse().map_err(|_| unavailable())?)
        .ok_or_else(unavailable)?;
    if credentials.roles.is_empty() {
        return Err(unavailable());
    }
    credentials
        .roles
        .iter()
        .map(|r| {
            let party = emob_core::PartyId::new(r.country_code.as_str(), r.party_id.as_str())
                .map_err(|_| unavailable())?;
            let role = match r.role {
                ocpi_kit::v2_3_0::types::Role::Cpo => emob_core::Role::Cpo,
                ocpi_kit::v2_3_0::types::Role::Emsp => emob_core::Role::Emsp,
                _ => return Err(unavailable()),
            };
            grant
                .permits_role(&party, role)
                .then_some((party, role))
                .ok_or_else(unavailable)
        })
        .collect()
}

/// Who a credentials call is from: the party the presented token resolved to
/// — an estate partner's `Token A`, or the token this node issued it — and
/// never one the request body names.
fn partner(peer_id: &str) -> Result<Actor, OcpiError> {
    peer_id
        .parse::<emob_core::PartyId>()
        .map(|party| Actor::partner(&party))
        .map_err(|error| {
            OcpiError::Unauthorized(format!("the credential's platform is not a party: {error}"))
        })
}

fn lock<T>(held: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    held.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

// The kit authenticates the header but omits the token from RequestContext.
// Scope it to this read so the peer can retrieve its credentials (§7.2.1)
// while the journal continues to hold only a digest of the issued token.
tokio::task_local! {
    static CREDENTIAL_READ_TOKEN: CredentialsToken;
}

impl<J: emob_service::journal::Journal> CredentialsHandler for Handshake<J> {
    async fn get(&self, _context: RequestContext) -> Handled<Credentials> {
        let mut mine = self.me.clone();
        mine.token = CREDENTIAL_READ_TOKEN
            .try_with(CredentialsToken::to_credentials_field)
            .map_err(|_| OcpiError::Unauthorized("credentials token required".into()))?;
        Ok(mine)
    }

    async fn post(
        &self,
        credentials: Credentials,
        context: RequestContext,
    ) -> Handled<Credentials> {
        if lock(&self.node)
            .state()
            .peers()
            .registered()
            .any(|held| held.peer_id == context.peer.peer_id)
        {
            return Err(OcpiError::MethodNotAllowed(
                "already registered: use PUT to rotate the credentials".into(),
            ));
        }
        approved_roles(
            lock(&self.node).state(),
            &context.peer.peer_id,
            &credentials,
        )?;
        let reached = self
            .reach_back(&context.peer.peer_id, &called(&context)?, &credentials)
            .await?;
        self.accept(&context.peer.peer_id, &credentials, &reached, None)
    }

    async fn put(&self, credentials: Credentials, context: RequestContext) -> Handled<Credentials> {
        let previous = {
            let node = lock(&self.node);
            let digest = node
                .state()
                .peers()
                .registered()
                .find(|r| r.peer_id == context.peer.peer_id)
                .map(|r| r.incoming.clone())
                .ok_or_else(|| OcpiError::MethodNotAllowed("registration required".into()))?;
            approved_roles(node.state(), &context.peer.peer_id, &credentials)?;
            digest
        };
        let reached = self
            .reach_back(&context.peer.peer_id, &called(&context)?, &credentials)
            .await?;
        self.accept(
            &context.peer.peer_id,
            &credentials,
            &reached,
            Some(&previous),
        )
    }

    async fn delete(&self, context: RequestContext) -> Handled<()> {
        let by = partner(&context.peer.peer_id)?;
        let mut node = lock(&self.node);
        if !node
            .state()
            .peers()
            .registered()
            .any(|r| r.peer_id == context.peer.peer_id)
        {
            return Err(OcpiError::MethodNotAllowed("registration required".into()));
        }
        node.unregister(&by, &context.peer.peer_id)
            .map_err(|error| OcpiError::Remote {
                status_code: ocpi_kit::transport::StatusCode::new(3000),
                status_message: Some(error.to_string()),
            })
    }
}

/// The CDRs module's receiving half. The `Location` it returns is under the
/// endpoint the record arrived at, so the sender can `GET` it (D333).
pub struct Inbox<J: emob_service::journal::Journal> {
    node: Arc<Mutex<Node<J>>>,
    handoff: Arc<Handoff>,
}

impl<J: emob_service::journal::Journal> Clone for Inbox<J> {
    fn clone(&self) -> Self {
        Self {
            node: Arc::clone(&self.node),
            handoff: Arc::clone(&self.handoff),
        }
    }
}

/// What a received record owes billing, for a charge by this provider's
/// driver (spec 043).
pub struct Handoff {
    /// This deployment's `roamd`, which emits `de.emob.cdr.received`.
    pub emitter: emob_service::cloudevent::Emitter,
    /// The provider whose drivers' records billing rates.
    pub provider: emob_core::PartyId,
    /// The meter keys emob provisioned: a partner's signed values count as
    /// evidence only against these, never against the key the record carries.
    pub keys: Arc<emob_eichrecht::KeyRegistry>,
}

impl Handoff {
    /// The signed-event body owed to billing for `inbound`, when its card is
    /// this provider's.
    #[must_use]
    pub fn owed(
        &self,
        by: &emob_service::Actor,
        document: &ocpi_kit::v2_3_0::cdrs::Cdr,
        inbound: &emob_roam::ocpi::inbound::Inbound,
        at: time::OffsetDateTime,
    ) -> Option<String> {
        let token = &document.cdr_token;
        let issuer =
            emob_core::PartyId::new(token.country_code.as_str(), token.party_id.as_str()).ok()?;
        if issuer != self.provider {
            return None;
        }
        let key = inbound.cdr.key.to_string();
        let mut data = serde_json::json!({
            "signed_values": verified_payloads(document, &inbound.cdr),
            "cdr": inbound.cdr,
            "token": { "issuer": issuer, "contract_id": token.contract_id.as_str() },
            "partner": inbound.cdr.key.party,
            "stated_net": inbound.stated_net.amount().to_string(),
            "currency": inbound.stated_net.currency().to_string(),
        });
        if let Some(gross) = inbound.stated_gross {
            data["stated_gross"] = gross.amount().to_string().into();
        }
        let event = self
            .emitter
            .event(
                key.clone(),
                &emob_events::cdr::RECEIVED,
                format!("cdr/{key}"),
                &emob_events::envelope::Cause::by(by),
                at,
                data,
            )
            .ok()?
            .about(format!("cdr/{key}"));
        serde_json::to_string(&event).ok()
    }
}

/// What a partner's signed values prove, verified against emob's own key
/// registry; `None` when none verify (spec 043, SR-030).
fn evidence(
    keys: &emob_eichrecht::KeyRegistry,
    cdr: &ocpi_kit::v2_3_0::cdrs::Cdr,
) -> Option<emob_cdr::EvidenceRef> {
    let records: Vec<ocmf::RecordBuf> = emob_roam::ocpi::cdr::inbound_payloads(cdr)
        .into_iter()
        .filter_map(|payload| {
            ocmf::RecordBuf::new(
                payload.signed_data,
                ocmf::Profile::Interop,
                ocmf::Limits::default(),
            )
            .ok()
        })
        .collect();
    if records.is_empty() {
        return None;
    }
    let borrowed: Vec<ocmf::Record<'_>> = records.iter().filter_map(|r| r.record().ok()).collect();
    let started =
        time::OffsetDateTime::from_unix_timestamp(cdr.start_date_time.unix_timestamp()).ok()?;
    let verified = emob_eichrecht::Evidence::assemble(&borrowed, keys, started);
    // Values emob cannot verify are the partner's claim, not evidence against it.
    verified
        .is_billable()
        .then(|| emob_cdr::EvidenceRef::from_evidence(&verified, "OCMF"))
}

/// The partner's signed values that verified against emob's keys, in the
/// record's order: what the driver checks in transparency software (spec 043,
/// FR-005). A value emob could not verify is left out.
fn verified_payloads(
    document: &ocpi_kit::v2_3_0::cdrs::Cdr,
    cdr: &emob_cdr::Cdr,
) -> Vec<serde_json::Value> {
    let Some(digests) = cdr.evidence.as_ref().map(|e| &e.payload_digests) else {
        return Vec::new();
    };
    emob_roam::ocpi::cdr::inbound_payloads(document)
        .into_iter()
        .filter(|payload| {
            ocmf::RecordBuf::new(
                payload.signed_data.clone(),
                ocmf::Profile::Interop,
                ocmf::Limits::default(),
            )
            .ok()
            .and_then(|buf| buf.record().ok().map(|r| r.payload_digest()))
            .is_some_and(|digest| digests.contains(&digest))
        })
        .map(|payload| {
            serde_json::json!({ "nature": payload.nature, "signed_data": payload.signed_data })
        })
        .collect()
}

// OCPI CDR ids are CiString<39>. Keep the original spelling in the document.
pub(crate) fn receipt_key(key: &emob_cdr::CdrKey) -> emob_cdr::CdrKey {
    emob_cdr::CdrKey {
        party: key.party.clone(),
        id: key
            .id
            .as_str()
            .to_ascii_uppercase()
            .parse()
            .expect("case folding preserves a validated id"),
    }
}

fn handle(key: &emob_cdr::CdrKey) -> String {
    format!(
        "r1.{}.{}",
        key.party,
        hex::encode(key.id.as_str().as_bytes())
    )
}

fn parse_handle(raw: &str) -> Option<emob_cdr::CdrKey> {
    let (owner, encoded) = raw.strip_prefix("r1.")?.split_once('.')?;
    if encoded.len() > 2 * ocpi_kit::types::CiString::<39>::MAX_LEN {
        return None;
    }
    let key = emob_cdr::CdrKey {
        party: owner.parse().ok()?,
        id: String::from_utf8(hex::decode(encoded).ok()?)
            .ok()?
            .parse()
            .ok()?,
    };
    (handle(&key) == raw).then_some(key)
}

fn cpo_principal(
    state: &crate::Roamd,
    context: &RequestContext,
    owner: &emob_core::PartyId,
    cap: &'static str,
) -> Option<emob_service::Principal> {
    let peer = &context.peer;
    if peer.role != ocpi_kit::transport::TokenRole::C {
        return None;
    }
    let registered = state
        .peers()
        .registered()
        .find(|r| r.peer_id == peer.peer_id)?;
    let grant = state.registry().get(&peer.peer_id.parse().ok()?)?;
    let matches_owner = |p: &ocpi_kit::types::PartyRef| {
        p.country_code
            .as_str()
            .eq_ignore_ascii_case(owner.country_code())
            && p.party_id.as_str().eq_ignore_ascii_case(owner.party_id())
    };
    if !grant.permits_role(owner, emob_core::Role::Cpo)
        || !registered
            .roles
            .contains(&(owner.clone(), emob_core::Role::Cpo))
        || !peer.parties().any(matches_owner)
        || context
            .routing
            .as_ref()
            .is_some_and(|r| !matches_owner(&r.from))
    {
        return None;
    }
    Some(emob_service::Principal::peer(
        owner.clone(),
        emob_core::Role::Cpo,
        emob_service::Capabilities::of([cap]),
    ))
}

impl<J: emob_service::journal::Journal> CdrsReceiver for Inbox<J> {
    async fn cdr(
        &self,
        cdr_id: String,
        context: RequestContext,
    ) -> Handled<ocpi_kit::v2_3_0::cdrs::Cdr> {
        let unavailable = || OcpiError::NotFound("record unavailable".into());
        let key = parse_handle(&cdr_id).ok_or_else(unavailable)?;
        let node = lock(&self.node);
        let state = node.state();
        let cap = emob_service::caps::CDR_READ;
        let principal = cpo_principal(state, &context, &key.party, cap).ok_or_else(unavailable)?;
        let document = state.document_received(&key).ok_or_else(unavailable)?;
        if node.is_halted()
            || state
                .may(
                    &principal,
                    cap,
                    &key.party,
                    document.id.as_str(),
                    time::OffsetDateTime::now_utc(),
                )
                .is_err()
        {
            return Err(unavailable());
        }
        Ok(document.clone())
    }

    async fn post_cdr(
        &self,
        cdr: ocpi_kit::v2_3_0::cdrs::Cdr,
        context: RequestContext,
    ) -> Handled<Url> {
        let at = time::OffsetDateTime::now_utc();
        let owner = emob_core::PartyId::new(cdr.country_code.as_str(), cdr.party_id.as_str())
            .map_err(|_| OcpiError::Unauthorized("unknown record owner".into()))?;
        let by = partner(&context.peer.peer_id)?;
        let verdict = {
            let mut node = lock(&self.node);
            let principal = cpo_principal(
                node.state(),
                &context,
                &owner,
                emob_service::caps::CDR_WRITE,
            )
            .ok_or_else(|| {
                OcpiError::Unauthorized(format!(
                    "the credential has no emob.cdr.write grant for {owner}"
                ))
            })?;
            let handoff = Arc::clone(&self.handoff);
            let mut arrived = emob_roam::Crossing::lossless(cdr);
            arrived.absorb("", &context.lossy);
            let evidence = evidence(&self.handoff.keys, &arrived.value);
            let document = arrived.value.clone();
            let actor = by.clone();
            node.receive_handing(&by, &principal, &arrived, evidence, at, move |inbound| {
                handoff.owed(&actor, &document, inbound, at)
            })
            .map_err(|error| OcpiError::Remote {
                status_code: ocpi_kit::transport::StatusCode::new(3000),
                status_message: Some(error.to_string()),
            })?
        };
        let key = match &verdict {
            Verdict::Accepted(inbound) => &inbound.cdr.key,
            Verdict::Duplicate { key } => key,
            Verdict::Unauthorised { reasons } => {
                return Err(OcpiError::Unauthorized(reasons.join("; ")));
            }
            other => {
                return Err(OcpiError::Remote {
                    status_code: ocpi_kit::transport::StatusCode::new(2001),
                    status_message: Some(format!("{other:?}")),
                });
            }
        };
        Ok(Url::new_lenient(format!(
            "{}/{}",
            context.endpoint.as_str(),
            handle(&receipt_key(key))
        )))
    }
}

/// The router this node serves: one `/versions`, and every module once per
/// version in [`versions`].
///
/// `base` is where partners reach this node and `path` where it is mounted; the
/// kit advertises exactly what is mounted below `base`, so the two have to
/// agree or every partner reads a document pointing at 404s.
///
/// # Panics
///
/// When `handshake`'s credentials name no CPO or no eMSP: this node is both.
pub fn router<J: emob_service::journal::Journal>(
    base: Url,
    path: &str,
    node: Arc<Mutex<Node<J>>>,
    handshake: Handshake<J>,
    tokens: crate::emsp::Tokens<J>,
    cpo: crate::cpo::Cpo<J>,
    handoff: Handoff,
) -> axum::Router {
    let path = path.trim_end_matches('/');
    debug_assert!(
        base.as_str().ends_with(path),
        "base {base:?} does not end with {path:?}"
    );
    let registry = Arc::new(Registry::new(Arc::clone(&node)));
    let sessions = crate::emsp::Sessions::new(Arc::clone(&node));
    let inbox = Inbox {
        node,
        handoff: Arc::new(handoff),
    };
    let as_cpo = handshake.party(Role::Cpo).expect("this node is a CPO");
    let as_emsp = handshake.party(Role::Emsp).expect("this node is an eMSP");
    let mut for_cpos = handshake.clone();
    for_cpos.me = handshake.legacy_emsp();

    // A 2.1.1 CPO's side: the eMSP's modules only.
    let emsp = OcpiRouter::new(base.join(LEGACY_EMSP), Arc::clone(&registry) as _)
        .versions([])
        .serve_2_1_1_as(as_emsp)
        .with_config(ServerConfig::default())
        .credentials(for_cpos)
        .cdrs_receiver(inbox.clone())
        .tokens_sender(tokens.clone())
        .sessions_receiver(sessions.clone())
        .build();
    let app = OcpiRouter::new(base, registry)
        .versions([VersionNumber::V2_3_0, VersionNumber::V2_2_1])
        .serve_2_1_1_as(as_cpo)
        .with_config(ServerConfig::default())
        .credentials(handshake)
        .cdrs_receiver(inbox)
        .tokens_sender(tokens)
        .sessions_receiver(sessions)
        // The CPO side (spec 051): a partner eMSP's app reads emob's
        // stations and prices, pushes its cards, reads its sessions and
        // records, and starts and stops a charge.
        .locations_sender(cpo.clone())
        .tariffs_sender(cpo.clone())
        .tokens_receiver(cpo.clone())
        .sessions_sender(cpo.clone())
        .cdrs_sender(cpo.clone())
        .commands_receiver(cpo)
        .build()
        .nest(&format!("/{LEGACY_EMSP}"), emsp)
        .layer(axum::middleware::from_fn(keep_read_token))
        .layer(axum::middleware::from_fn(refuse_a_number_no_decimal_holds));
    axum::Router::new().nest_service(path, app)
}

/// The longest body the kit translates between versions.
const MAX_BODY: usize = 8 * 1024 * 1024;

/// Refuse a body with a whole number beyond what a decimal holds, before the
/// kit reads it: `ocpi-kit` 0.12.2 panics on one it reads from a parsed value,
/// as a patch and every older version are.
async fn refuse_a_number_no_decimal_holds(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    let ids = RequestIds::from_headers_or_generate(request.headers());
    let refuse = |error| OcpiErrorResponse::new(error).with_ids(ids).into_response();
    let (parts, body) = request.into_parts();
    let bytes = match axum::body::to_bytes(body, MAX_BODY).await {
        Ok(bytes) => bytes,
        Err(error) => return refuse(OcpiError::MalformedJson(error.to_string())),
    };
    if holds_an_unholdable_integer(&bytes) {
        return refuse(OcpiError::Decode {
            path: "/".to_owned(),
            message: "a whole number has more digits than a decimal holds".to_owned(),
        });
    }
    next.run(axum::extract::Request::from_parts(parts, bytes.into()))
        .await
}

/// Whether the JSON text `body` has, outside its strings, an integer that
/// [`rust_decimal::Decimal`] cannot hold. Broken JSON is the kit's to refuse.
fn holds_an_unholdable_integer(body: &[u8]) -> bool {
    let mut rest = body;
    while let Some((&byte, after)) = rest.split_first() {
        rest = after;
        if byte == b'"' {
            while let Some((&inner, after)) = rest.split_first() {
                rest = after;
                match inner {
                    b'\\' => rest = rest.get(1..).unwrap_or_default(),
                    b'"' => break,
                    _ => {}
                }
            }
        } else if byte.is_ascii_digit() {
            let more = rest
                .iter()
                .take_while(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-'))
                .count();
            let start = body.len() - rest.len() - 1;
            let number = &body[start..=start + more];
            rest = &rest[more..];
            // 28 digits always fit.
            if number.len() > 28
                && number.iter().all(u8::is_ascii_digit)
                && !std::str::from_utf8(number)
                    .is_ok_and(|n| n.parse::<rust_decimal::Decimal>().is_ok())
            {
                return true;
            }
        }
    }
    false
}

/// Hold the presented token for a credentials read; see
/// [`CREDENTIAL_READ_TOKEN`].
async fn keep_read_token(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let path = request.uri().path();
    if request.method() == http::Method::GET
        && path.ends_with("/credentials")
        && let Some(token) = request
            .headers()
            .get(http::header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| {
                // A 2.1.1 partner sends its token as it was issued.
                let legacy = path.ends_with(&format!("/{}/credentials", VersionNumber::V2_1_1));
                CredentialsToken::parse_header(value, legacy).ok()
            })
    {
        return CREDENTIAL_READ_TOKEN.scope(token, next.run(request)).await;
    }
    next.run(request).await
}

#[cfg(test)]
mod tests {
    use super::holds_an_unholdable_integer as unholdable;

    #[test]
    fn only_a_whole_number_past_the_decimal_is_refused() {
        let largest = rust_decimal::Decimal::MAX.to_string();
        let past = "79228162514264337593543950336";
        for held in [
            largest.clone(),
            format!("-{largest}"),
            "1e30".to_owned(),
            format!("0.{past}"),
            format!("\"{past}\""),
            format!(r#""a \" {past} \\""#),
            String::new(),
            "\"".to_owned(),
        ] {
            assert!(!unholdable(held.as_bytes()), "{held}");
        }
        for refused in [
            past.to_owned(),
            format!("{{\"kwh\":-{past}}}"),
            format!("[1,\"x\\\\\",{past}]"),
            "9".repeat(60),
        ] {
            assert!(unholdable(refused.as_bytes()), "{refused}");
        }
    }
}
