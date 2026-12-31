//! What `agentd` reads of the estate.

use emob_service::estate::{Agent, Agentd, Parties, Services, Staff};

/// The estate's sections `agentd` reads.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct Estate {
    /// Which installation this is; `csmsd`'s events name it.
    pub deployment: emob_service::estate::Deployment,
    /// Who the operator is.
    pub parties: Parties,
    /// Where the staff and the agents sign in.
    #[serde(default)]
    pub staff: Option<Staff>,
    /// The agents; `agentd` runs those with a client secret.
    #[serde(default)]
    pub agents: Vec<Agent>,
    /// How they are run.
    #[serde(default)]
    pub agentd: Option<Agentd>,
    /// Where the services are.
    pub services: Services,
    /// The directory the estate file is in: manifests are relative to it.
    #[serde(skip)]
    pub dir: std::path::PathBuf,
}
