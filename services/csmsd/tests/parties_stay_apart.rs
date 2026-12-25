//! N72: one party's credentials never reach another party's stations,
//! sessions, records or bills.
//!
//! One deployment is one tenant (`<origin>/tenants/<tenant>/emob/<daemon>`), so
//! "another tenant" inside an estate is another **party**: a partner CPO or
//! eMSP, a station, a customer. The estate runs in-process — `empd`, `billd`,
//! `roamd`, `csmsd` on loopback over the demo estate — with two partners,
//! `DE*AAA` and `DE*BBB` (each an eMSP and a CPO), a hub `DE*HUB` that declares
//! `DE*AAA` alone, two stations and two customers, an `agentd` principal
//! delegated over `DE*AAA`, and two agents at `csmsd`'s gate: one of the CPO's
//! own party and one of `DE*AAA`'s.
//!
//! B's objects are put in place through B's own credentials, then every
//! credential kind that is not B's tries every resource family of B's it can
//! name: a table of rows, each named, each with the refusal it must get. A
//! few rows are **controls** — the same credential on its own object — so a
//! refusal cannot pass because the credential works nowhere. After the
//! attempts, B's objects are what they were.
//!
//! The table is held complete: every credential kind × resource family pair,
//! and every capability in `emob_service::authority::caps::ALL`, has a row or
//! an entry saying why it is not reachable by construction.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use emob_core::{PartyId, Role};
use emob_service::authority::caps;
use emob_service::estate::{self, Env};
use emob_service::journal::Journal as _;
use emob_service::{Actor, Capabilities, Identity, PartyScope, Principal, Shutdown};
use ocpi_kit::client::{ClientConfig, OcpiClient};
use ocpi_kit::server::{InMemoryTokenStore, OcpiRouter};
use ocpi_kit::transport::CredentialsToken;
use ocpi_kit::types::Url as KitUrl;
use ocpp_kit::v1_6;
use serde_json::{Value, json};

const DEMO: &str = include_str!("../../../deploy/estate.example.toml");
const OPERATOR: &str = "operator-token";
const SERVICE: &str = "service-token";
const GOOD_CARD: &str = "04A1B2C3D4E5F6";
/// The demo station's password, hex of `mock-station-secret`.
const CP1_PASSWORD: &str = "6d6f636b2d73746174696f6e2d736563726574";
const TOKEN_A_OF_A: &str = "token-a-for-de-aaa";
const TOKEN_A_OF_B: &str = "token-a-for-de-bbb";
const TOKEN_A_OF_HUB: &str = "token-a-for-de-hub";
/// The demo partner's Token A, never used to register here.
const TOKEN_A_UNUSED: &str = "token-a-for-de-msp";
/// What every partner platform accepts when `roamd` reads it back.
const TOKEN_B: &str = "token-b-of-the-partner-platforms";
const CUSTOMER_A: &str = "customer-a";
const CUSTOMER_B: &str = "customer-b";
const MANIFEST: &str = include_str!("../../../deploy/agents/support.yaml");
/// The gate's agents: name, party, bearer, key seed.
const GATE_AGENTS: [(&str, &str, &str, [u8; 32]); 2] = [
    ("support", "DE*ABC", "support-agent-token", [7; 32]),
    ("field", "DE*AAA", "field-agent-token", [8; 32]),
];

/// The partners this test adds to the demo estate.
const ADDED: &str = r#"
[[partners]]
party = "DE*AAA"
cdr_owners = ["DE*AAA"]
token_a_env = "EMOB_PARTNER_DE_AAA_TOKEN_A"
billing = { name = "A GmbH", street = "Weg 1", post_code = "10115", city = "Berlin", country = "DE", vat_id = "DE123456780" }

[[partners]]
party = "DE*BBB"
cdr_owners = ["DE*BBB"]
token_a_env = "EMOB_PARTNER_DE_BBB_TOKEN_A"
billing = { name = "B GmbH", street = "Weg 2", post_code = "10115", city = "Berlin", country = "DE", vat_id = "DE123456781" }

# A hub: it may speak for DE*AAA's stations and nobody else's.
[[partners]]
party = "DE*HUB"
cdr_owners = ["DE*AAA"]
token_a_env = "EMOB_PARTNER_DE_HUB_TOKEN_A"
billing = { name = "Hub GmbH", street = "Weg 3", post_code = "10115", city = "Berlin", country = "DE", vat_id = "DE123456782" }
"#;

// ── the table's axes ────────────────────────────────────────────────────────

/// Every kind of credential the estate accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    /// A partner's OCPI Token C.
    PeerToken,
    /// A hub's OCPI Token C: a platform that declares several parties.
    HubToken,
    /// A partner's OCPI Token A, handed over out of band.
    BootstrapToken,
    /// A station's HTTP Basic password on the OCPP socket.
    StationPassword,
    /// A customer's access token from the identity provider.
    CustomerToken,
    /// A driver's receipt link, `/r/{token}`.
    ReceiptLink,
    /// An invoice link, `/i/{token}`.
    InvoiceLink,
    /// An estate operator's bearer token.
    OperatorToken,
    /// The estate's service token between its daemons.
    ServiceToken,
    /// An `agentd` principal, attenuated from a party's.
    Agent,
    /// An `[[agents]]` bearer at `csmsd`'s gate (spec 064).
    GateAgent,
}

impl Kind {
    const ALL: [Self; 11] = [
        Self::PeerToken,
        Self::HubToken,
        Self::BootstrapToken,
        Self::StationPassword,
        Self::CustomerToken,
        Self::ReceiptLink,
        Self::InvoiceLink,
        Self::OperatorToken,
        Self::ServiceToken,
        Self::Agent,
        Self::GateAgent,
    ];

    /// Exhaustive on purpose: a kind added to the enum fails to compile here,
    /// next to [`Self::ALL`], until it is listed.
    const fn ordinal(self) -> usize {
        match self {
            Self::PeerToken => 0,
            Self::HubToken => 1,
            Self::BootstrapToken => 2,
            Self::StationPassword => 3,
            Self::CustomerToken => 4,
            Self::ReceiptLink => 5,
            Self::InvoiceLink => 6,
            Self::OperatorToken => 7,
            Self::ServiceToken => 8,
            Self::Agent => 9,
            Self::GateAgent => 10,
        }
    }
}

/// Every family of resource a party owns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Family {
    Stations,
    Sessions,
    Cdrs,
    /// Tokens: a partner's cards.
    Cards,
    Commands,
    Tariffs,
    Locations,
    Invoices,
    Receipts,
    Evidence,
    /// A partner's registration: the parties and roles it holds.
    Registrations,
    /// A customer's record and grants.
    Customers,
}

impl Family {
    const ALL: [Self; 12] = [
        Self::Stations,
        Self::Sessions,
        Self::Cdrs,
        Self::Cards,
        Self::Commands,
        Self::Tariffs,
        Self::Locations,
        Self::Invoices,
        Self::Receipts,
        Self::Evidence,
        Self::Registrations,
        Self::Customers,
    ];

    const fn ordinal(self) -> usize {
        match self {
            Self::Stations => 0,
            Self::Sessions => 1,
            Self::Cdrs => 2,
            Self::Cards => 3,
            Self::Commands => 4,
            Self::Tariffs => 5,
            Self::Locations => 6,
            Self::Invoices => 7,
            Self::Receipts => 8,
            Self::Evidence => 9,
            Self::Registrations => 10,
            Self::Customers => 11,
        }
    }

    /// The family a capability acts on; `None` for one this table does not
    /// know, which fails the completeness check by name.
    fn of(capability: &str) -> Option<Self> {
        Some(match capability {
            caps::CDR_READ | caps::CDR_WRITE => Self::Cdrs,
            caps::TARIFF_READ | caps::TARIFF_WRITE => Self::Tariffs,
            caps::LOCATION_READ | caps::LOCATION_WRITE => Self::Locations,
            caps::SESSION_READ => Self::Sessions,
            caps::TOKEN_AUTHORIZE => Self::Cards,
            caps::EVIDENCE_READ => Self::Evidence,
            caps::INVOICE_READ | caps::INVOICE_WRITE => Self::Invoices,
            _ => return None,
        })
    }
}

/// The pairs no attempt can be made on, and why.
const UNREACHABLE: &[(Kind, &[Family], &str)] = &[
    (
        Kind::PeerToken,
        &[Family::Tariffs, Family::Locations],
        "the CPO's own published network, one catalogue for every partner: no partner owns a row",
    ),
    (
        Kind::PeerToken,
        &[Family::Evidence],
        "signed values travel inside their CDR (signed_data); the Cdrs rows are the evidence rows",
    ),
    (
        Kind::PeerToken,
        &[Family::Receipts, Family::Customers],
        "no OCPI module serves a receipt or a customer record",
    ),
    (
        Kind::HubToken,
        &[
            Family::Stations,
            Family::Evidence,
            Family::Invoices,
            Family::Receipts,
            Family::Customers,
        ],
        "a hub holds an OCPI token only: the PeerToken rows show no OCPI token reaches \
         csmsd or billd, and evidence travels inside a CDR",
    ),
    (
        Kind::BootstrapToken,
        &[
            Family::Stations,
            Family::Evidence,
            Family::Invoices,
            Family::Receipts,
            Family::Customers,
        ],
        "a Token A reaches versions and credentials alone; the rows show it refused on every module",
    ),
    (
        Kind::StationPassword,
        &[
            Family::Cdrs,
            Family::Cards,
            Family::Commands,
            Family::Tariffs,
            Family::Locations,
            Family::Invoices,
            Family::Receipts,
            Family::Evidence,
            Family::Registrations,
            Family::Customers,
        ],
        "a station speaks OCPP on the socket of its own identity; its password is no bearer, \
         and what it sends is filed under that identity (the Sessions row)",
    ),
    (
        Kind::CustomerToken,
        &[
            Family::Sessions,
            Family::Commands,
            Family::Tariffs,
            Family::Locations,
            Family::Receipts,
            Family::Evidence,
            Family::Registrations,
        ],
        "a customer's history is built from the accounts and agreements granted to it on every \
         request (billd's own tests); its session reaches no OCPI module and no station",
    ),
    (
        Kind::ReceiptLink,
        &[
            Family::Stations,
            Family::Sessions,
            Family::Cdrs,
            Family::Cards,
            Family::Commands,
            Family::Tariffs,
            Family::Locations,
            Family::Invoices,
            Family::Evidence,
            Family::Registrations,
            Family::Customers,
        ],
        "a receipt token is the HMAC of one session's key: it opens that receipt and names nothing else",
    ),
    (
        Kind::InvoiceLink,
        &[
            Family::Stations,
            Family::Sessions,
            Family::Cdrs,
            Family::Cards,
            Family::Commands,
            Family::Tariffs,
            Family::Locations,
            Family::Receipts,
            Family::Evidence,
            Family::Registrations,
            Family::Customers,
        ],
        "an invoice token is the HMAC of one document number: it opens that document and names nothing else",
    ),
    (
        Kind::OperatorToken,
        &[
            Family::Stations,
            Family::Sessions,
            Family::Cdrs,
            Family::Commands,
            Family::Tariffs,
            Family::Locations,
            Family::Invoices,
            Family::Receipts,
            Family::Evidence,
            Family::Registrations,
            Family::Customers,
        ],
        "the estate's own staff: one deployment is one tenant, and an operator reaches every \
         party of it by design (PartyScope::Every); what it must not do is speak as a partner",
    ),
    (
        Kind::ServiceToken,
        &[
            Family::Stations,
            Family::Sessions,
            Family::Cdrs,
            Family::Commands,
            Family::Tariffs,
            Family::Locations,
            Family::Invoices,
            Family::Receipts,
            Family::Evidence,
            Family::Registrations,
            Family::Customers,
        ],
        "held by the estate's daemons and no party; what it must not do is speak as a partner",
    ),
    (
        Kind::Agent,
        &[
            Family::Stations,
            Family::Commands,
            Family::Receipts,
            Family::Registrations,
            Family::Customers,
        ],
        "agentd is advisory: no capability names these, and an agent is never handed a token \
         or a socket",
    ),
];

// ── a row ───────────────────────────────────────────────────────────────────

/// What an attempt got back.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Answer {
    /// The HTTP status, or 0 for an in-process check.
    http: u16,
    /// The OCPI `status_code`, where the body is an OCPI envelope.
    ocpi: Option<i64>,
    /// A command's `result`, or the in-process verdict.
    result: Option<String>,
    /// The body, for a failure message and the existence checks.
    body: String,
}

impl Answer {
    fn verdict(refused: bool) -> Self {
        Self {
            http: 0,
            ocpi: None,
            result: Some(if refused { "refused" } else { "allowed" }.to_owned()),
            body: String::new(),
        }
    }
}

/// What a row must get.
#[derive(Debug, Clone)]
enum Expect {
    /// This HTTP status.
    Http(u16),
    /// HTTP 200 with this OCPI status code: the daemon's own refusal.
    Ocpi(i64),
    /// This HTTP status with this OCPI status code. `ocpi-kit` answers 404
    /// with 2000 for a URL naming a party the token's platform did not
    /// declare, before any daemon code runs.
    Status(u16, i64),
    /// An accepted command request whose answer is this result.
    Command(&'static str),
    /// An in-process check that refused.
    Refused,
    /// Exactly what asking for something that does not exist gets: nothing
    /// that says the object is there.
    SameAs(Answer),
    /// Answered, and nothing in it names this.
    Without(&'static str),
    /// A control: the credential on its own object is answered.
    Allowed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Attempt {
    Read,
    List,
    Put,
    Patch,
    Post,
    Command,
    ConnectAs,
    Widen,
}

struct Table {
    rows: Vec<(Kind, Family, Attempt, String)>,
    failures: Vec<String>,
}

impl Table {
    fn new() -> Self {
        Self {
            rows: Vec::new(),
            failures: Vec::new(),
        }
    }

    fn row(
        &mut self,
        name: &str,
        (kind, family, attempt): (Kind, Family, Attempt),
        expect: Expect,
        got: Answer,
    ) {
        let held = match &expect {
            Expect::Http(status) => got.http == *status,
            Expect::Ocpi(code) => got.http == 200 && got.ocpi == Some(*code),
            Expect::Status(status, code) => got.http == *status && got.ocpi == Some(*code),
            Expect::Command(result) => {
                got.http == 200 && got.ocpi == Some(1000) && got.result.as_deref() == Some(result)
            }
            Expect::Refused => got.result.as_deref() == Some("refused"),
            Expect::SameAs(nothing) => {
                (got.http, got.ocpi, &got.result, comparable(&got.body))
                    == (
                        nothing.http,
                        nothing.ocpi,
                        &nothing.result,
                        comparable(&nothing.body),
                    )
            }
            Expect::Without(name) => {
                got.http == 200 && matches!(got.ocpi, None | Some(1000)) && !got.body.contains(name)
            }
            Expect::Allowed => match got.http {
                0 => got.result.as_deref() == Some("allowed"),
                200 | 201 => matches!(got.ocpi, None | Some(1000)),
                _ => false,
            },
        };
        if !held {
            self.failures
                .push(format!("row {name:?}: expected {expect:?}, got {got:?}"));
        }
        // A control shows the credential works; it is not a cross-party row.
        if !matches!(expect, Expect::Allowed) {
            self.rows.push((kind, family, attempt, name.to_owned()));
        }
    }

    /// Every pair has a row or a reason, and none has both.
    fn complete(&mut self) {
        for (index, kind) in Kind::ALL.iter().enumerate() {
            assert_eq!(kind.ordinal(), index, "Kind::ALL is out of order");
        }
        for (index, family) in Family::ALL.iter().enumerate() {
            assert_eq!(family.ordinal(), index, "Family::ALL is out of order");
        }
        for capability in caps::ALL {
            if Family::of(capability).is_none() {
                self.failures.push(format!(
                    "capability {capability} acts on no resource family this table knows: add it"
                ));
            }
        }
        let reachable: BTreeSet<(Kind, Family)> = self
            .rows
            .iter()
            .map(|(kind, family, _, _)| (*kind, *family))
            .collect();
        let mut excused = BTreeMap::new();
        for (kind, families, why) in UNREACHABLE {
            for family in *families {
                if excused.insert((*kind, *family), *why).is_some() {
                    self.failures
                        .push(format!("({kind:?}, {family:?}) is excused twice"));
                }
            }
        }
        for kind in Kind::ALL {
            for family in Family::ALL {
                match (
                    reachable.contains(&(kind, family)),
                    excused.get(&(kind, family)),
                ) {
                    (true, Some(why)) => self.failures.push(format!(
                        "({kind:?}, {family:?}) has rows and is also excused: {why}"
                    )),
                    (false, None) => self.failures.push(format!(
                        "({kind:?}, {family:?}) has no row and no reason it is unreachable"
                    )),
                    _ => {}
                }
            }
        }
        // Every capability is tried by the delegated agent, for its family.
        for capability in caps::ALL {
            if let Some(family) = Family::of(capability)
                && !reachable.contains(&(Kind::Agent, family))
            {
                self.failures
                    .push(format!("no agent row tries {capability}"));
            }
        }
    }

    fn assert(self) {
        assert!(
            self.failures.is_empty(),
            "{} of the parties-stay-apart rows failed:\n  {}",
            self.failures.len(),
            self.failures.join("\n  ")
        );
    }
}

/// A body without what differs per request.
fn comparable(body: &str) -> String {
    serde_json::from_str::<Value>(body).map_or_else(
        |_| body.to_owned(),
        |mut value| {
            if let Some(object) = value.as_object_mut() {
                object.remove("timestamp");
            }
            value.to_string()
        },
    )
}

// ── the estate ──────────────────────────────────────────────────────────────

fn env() -> Env {
    let mut values: BTreeMap<&str, String> = [
        (
            "EMOB_WEBHOOK_SECRET",
            "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw",
        ),
        ("EMOB_SERVICE_TOKEN", SERVICE),
        ("EMOB_DESK_READ_TOKEN", "reader-token"),
        ("EMOB_OPERATOR_TOKEN", OPERATOR),
        (
            "EMPD_DATA_KEY",
            "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=",
        ),
        (
            "ROAMD_DATA_KEY",
            "AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI=",
        ),
        (
            "CSMSD_DATA_KEY",
            "AwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwM=",
        ),
        (
            "BILLD_DATA_KEY",
            "BAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQ=",
        ),
        (
            "EMOB_KONTO_SIGNING_SECRET",
            "whsec_a29udG8tc2lnbmluZy1zZWNyZXQtMDAwMQ==",
        ),
        ("EMOB_KONTO_PRODUCER_TOKEN", "konto-producer-token-0001"),
        ("EMOB_PARTNER_DE_MSP_TOKEN_A", TOKEN_A_UNUSED),
        ("EMOB_PARTNER_DE_AAA_TOKEN_A", TOKEN_A_OF_A),
        ("EMOB_PARTNER_DE_BBB_TOKEN_A", TOKEN_A_OF_B),
        ("EMOB_PARTNER_DE_HUB_TOKEN_A", TOKEN_A_OF_HUB),
        ("EMOB_AGENT_SUPPORT_TOKEN", GATE_AGENTS[0].2),
        ("EMOB_AGENT_FIELD_TOKEN", GATE_AGENTS[1].2),
    ]
    .into_iter()
    .map(|(name, value)| (name, value.to_owned()))
    .collect();
    values.insert("EMOB_PORTAL_CLIENT_SECRET", "local-idp-secret".to_owned());
    static SIGNING: std::sync::OnceLock<[(&str, String); 4]> = std::sync::OnceLock::new();
    let signing = SIGNING.get_or_init(|| {
        [
            "CSMSD_SIGNING_KEY",
            "BILLD_SIGNING_KEY",
            "ROAMD_SIGNING_KEY",
            "EMPD_SIGNING_KEY",
        ]
        .map(|name| (name, emob_service::head::SigningKey::generate()))
    });
    values.extend(signing.iter().cloned());
    Arc::new(move |name| values.get(name).cloned())
}

/// A port for a daemon to bind: below the range the system hands out itself, so
/// no other listener or connection is given it before the daemon has it.
fn free_port() -> SocketAddr {
    use std::sync::atomic::{AtomicU16, Ordering};
    static TAKEN: AtomicU16 = AtomicU16::new(0);
    // Each test process starts a hundred ports from the next.
    let first = u16::try_from(std::process::id() % 100 * 100).unwrap();
    loop {
        let port = 20_000 + (first + TAKEN.fetch_add(1, Ordering::Relaxed)) % 12_000;
        if let Ok(listener) = std::net::TcpListener::bind(("127.0.0.1", port)) {
            return listener.local_addr().unwrap();
        }
    }
}

struct Estate {
    dir: PathBuf,
    text: String,
    empd: SocketAddr,
    billd: SocketAddr,
    roamd: SocketAddr,
    csmsd: SocketAddr,
}

impl Estate {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "emob-parties-{}-{}",
            std::process::id(),
            time::OffsetDateTime::now_utc().unix_timestamp_nanos()
        ));
        let (empd, billd, roamd, csmsd) = (free_port(), free_port(), free_port(), free_port());
        let text = DEMO
            .replace("http://127.0.0.1:9584", &format!("http://{billd}"))
            .replace("http://127.0.0.1:9585", &format!("http://{empd}"))
            .replace("http://127.0.0.1:9583", &format!("http://{roamd}"))
            .replace("http://127.0.0.1:9001", &format!("http://{csmsd}"))
            .replace("retry_secs = 5", "retry_secs = 1")
            .replace("security_profile = 2", "security_profile = 1")
            .replace(r#"tls_cert = "../target/dev-tls/server.pem""#, "")
            .replace(r#"tls_key = "../target/dev-tls/server.key""#, "")
            .replace(r#"client_ca = "../target/dev-tls/ca.pem""#, "")
            .replace("\n[billing]\n", &format!("{ADDED}\n[billing]\n"))
            .replace("[csms]\n", "[csms]\nagent_store = \"agents.redb\"\n");
        // Each gate agent's key and manifest lie beside the estate.
        std::fs::create_dir_all(&dir).unwrap();
        let mut text = text;
        for (name, party, _, seed) in GATE_AGENTS {
            std::fs::write(dir.join(format!("{name}.key")), hex::encode(seed)).unwrap();
            std::fs::write(
                dir.join(format!("{name}.yaml")),
                MANIFEST.replace("support", name),
            )
            .unwrap();
            text += &format!(
                "\n[[agents]]\nname = \"{name}\"\nparty = \"{party}\"\ntoken_env = \"EMOB_AGENT_{}_TOKEN\"\nkey_file = \"{name}.key\"\npublic_key = \"{}\"\nmanifest = \"{name}.yaml\"\n",
                name.to_uppercase(),
                estate::agent_public_key(&seed).unwrap(),
            );
        }
        Self {
            dir,
            text,
            empd,
            billd,
            roamd,
            csmsd,
        }
    }

    fn sections<T: serde::de::DeserializeOwned>(&self) -> T {
        estate::from_str(&self.text).expect("the estate with the added parties is valid")
    }
}

// ── speaking OCPI ───────────────────────────────────────────────────────────

/// An `Authorization` header for an OCPI token.
fn token_header(token: &str) -> String {
    CredentialsToken::new(token).unwrap().to_header_value()
}

async fn ocpi(method: reqwest::Method, url: &str, header: &str, body: Option<Value>) -> Answer {
    let mut request = reqwest::Client::new()
        .request(method, url)
        .header("authorization", header);
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await.expect("roamd answers");
    let http = response.status().as_u16();
    let body = response.text().await.unwrap_or_default();
    let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    Answer {
        http,
        ocpi: parsed["status_code"].as_i64(),
        result: parsed["data"]["result"].as_str().map(str::to_owned),
        body,
    }
}

async fn http(
    method: reqwest::Method,
    url: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> Answer {
    let mut request = reqwest::Client::new().request(method, url);
    if let Some(bearer) = bearer {
        request = request.bearer_auth(bearer);
    }
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await.expect("the daemon answers");
    let http = response.status().as_u16();
    let body = response.text().await.unwrap_or_default();
    Answer {
        http,
        ocpi: None,
        result: None,
        body,
    }
}

/// The platform every partner runs: the versions `roamd` reads back with
/// Token B at registration, and a sink for command results.
async fn partner_platform() -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let tokens = Arc::new(InMemoryTokenStore::new());
    tokens.insert(
        CredentialsToken::new(TOKEN_B).unwrap(),
        ocpi_kit::testkit::registered_peer(
            "DE*ABC",
            vec![ocpi_kit::v2_3_0::credentials::PartyRole::new(
                ocpi_kit::types::PartyRef::new("DE", "ABC").unwrap(),
                ocpi_kit::v2_3_0::types::Role::Cpo,
            )],
        ),
    );
    let app = axum::Router::new().nest(
        "/ocpi",
        OcpiRouter::new(KitUrl::new_lenient(format!("http://{addr}/ocpi")), tokens).build(),
    );
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    addr
}

/// A partner's credentials, declaring `roles` as `(role, "DE*AAA")`.
fn credentials(platform: SocketAddr, roles: &[(&str, &str)]) -> Value {
    json!({
        "token": TOKEN_B,
        "url": format!("http://{platform}/ocpi/versions"),
        "roles": roles.iter().map(|(role, party)| {
            let (country, id) = party.split_once('*').unwrap();
            json!({ "role": role, "country_code": country, "party_id": id,
                    "business_details": { "name": format!("{party} platform") } })
        }).collect::<Vec<_>>(),
    })
}

/// Where `roamd` serves each module, by identifier and role.
type Endpoints = BTreeMap<(String, String), String>;

async fn endpoints(roamd: SocketAddr, header: &str) -> Endpoints {
    let client = reqwest::Client::new();
    let versions: Value = client
        .get(format!("http://{roamd}/ocpi/versions"))
        .header("authorization", header)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let url = versions["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["version"] == "2.3.0")
        .expect("2.3.0 is offered")["url"]
        .as_str()
        .unwrap()
        .to_owned();
    let details: Value = client
        .get(url)
        .header("authorization", header)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    details["data"]["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                (
                    e["identifier"].as_str().unwrap().to_owned(),
                    e["role"].as_str().unwrap().to_owned(),
                ),
                e["url"].as_str().unwrap().trim_end_matches('/').to_owned(),
            )
        })
        .collect()
}

/// Register with `token_a`, declaring `roles`; the Token C header.
async fn register(
    roamd: SocketAddr,
    token_a: &str,
    platform: SocketAddr,
    roles: &[(&str, &str)],
) -> String {
    let client = OcpiClient::with_config(ClientConfig::for_testing()).unwrap();
    let theirs: ocpi_kit::v2_3_0::credentials::Credentials =
        serde_json::from_value(credentials(platform, roles)).unwrap();
    let registered = ocpi_kit::client::Registration::new(
        KitUrl::new_lenient(format!("http://{roamd}/ocpi/versions")),
        CredentialsToken::new(token_a).unwrap(),
    )
    .discover(client.transport())
    .await
    .expect("versions to a Token A")
    .select_best(client.transport())
    .await
    .expect("details")
    .register(client.transport(), &theirs)
    .await
    .expect("the handshake completes");
    registered.token().to_header_value()
}

fn card(party: &str, uid: &str) -> Value {
    let (country, id) = party.split_once('*').unwrap();
    json!({
        "country_code": country, "party_id": id, "uid": uid, "type": "RFID",
        "contract_id": format!("{country}-{id}-C12345678-X"), "issuer": party,
        "valid": true, "whitelist": "ALLOWED", "last_updated": "2026-12-04T08:00:00Z",
    })
}

fn session(party: &str, id: &str) -> Value {
    let mut session =
        serde_json::to_value(ocpi_kit::testkit::sample::session(id).unwrap()).unwrap();
    let (country, party_id) = party.split_once('*').unwrap();
    session["country_code"] = country.into();
    session["party_id"] = party_id.into();
    session
}

fn cdr(party: &str, id: &str) -> Value {
    let mut cdr = serde_json::to_value(ocpi_kit::testkit::sample::cdr(id).unwrap()).unwrap();
    let (country, party_id) = party.split_once('*').unwrap();
    cdr["country_code"] = country.into();
    cdr["party_id"] = party_id.into();
    cdr
}

/// The handle `roamd` files a partner's CDR under.
fn handle(party: &str, id: &str) -> String {
    format!("r1.{party}.{}", hex::encode(id.as_bytes()))
}

// ── speaking OCPP ───────────────────────────────────────────────────────────

struct Quiet;

impl ocpp_kit::transport::Handler for Quiet {
    fn on_request(
        &self,
        _ctx: ocpp_kit::transport::Ctx,
        request: ocpp_kit::engine::IncomingRequest,
    ) -> ocpp_kit::transport::BoxFuture<'_, Result<Box<ocpp_kit::RawValue>, ocpp_kit::rpc::CallError>>
    {
        Box::pin(async move { Err(ocpp_kit::rpc::CallError::not_supported(&request.action)) })
    }
}

/// A 1.6 station connected as `identity` with `password` and booted, or
/// `None` where the CSMS would not have it.
async fn station(
    ocpp: SocketAddr,
    identity: &str,
    password: &str,
) -> Option<ocpp_kit::transport::Handle> {
    let station = ocpp_kit::transport::Station::builder()
        .identity(identity)
        .unwrap()
        .url(format!("ws://{ocpp}/ocpp"))
        .versions([ocpp_kit::Version::V1_6])
        .security_profile(ocpp_kit::transport::SecurityProfile::BasicAuth)
        .password(ocpp_kit::transport::BasicAuthPassword::hex(password).unwrap())
        .reconnect(false)
        .handler(Quiet)
        .build()
        .ok()?;
    let handle = station.spawn().ok()?;
    let booted = tokio::time::timeout(
        Duration::from_secs(3),
        handle.call(
            v1_6::BootNotificationRequest::new("M".to_owned(), "V".to_owned())
                .with_imsi("262011234567890"),
        ),
    )
    .await
    .is_ok_and(|answer| answer.is_ok());
    if booted {
        Some(handle)
    } else {
        handle.shutdown(Duration::from_secs(1)).await;
        None
    }
}

fn now_ocpp() -> ocpp_kit::types::DateTime {
    ocpp_kit::types::DateTime::parse(
        &time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap(),
    )
    .unwrap()
}

async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while !done().await {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The kit's refusal of a URL naming a party the platform did not declare.
const NOT_DECLARED: Expect = Expect::Status(404, 2000);

// ── the rows ────────────────────────────────────────────────────────────────

/// One estate, every credential kind against every resource family of
/// another party's it can name.
// N72
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn n72_no_credential_reaches_another_partys_stations_sessions_records_or_bills() {
    let mut estate = Estate::new();
    // Customers sign in at a local identity provider, which signs their tokens.
    let idp = portald::idp::start(portald::idp::Options::local(emob_service::system_clock()))
        .await
        .unwrap();
    estate.text = estate
        .text
        .replace("https://id.example/realms/kunden", &idp.issuer);
    let empd = empd::daemon::run(empd::daemon::Options {
        http: estate.empd,
        ops: "127.0.0.1:0".parse().unwrap(),
        journal: estate.dir.join("journals/empd"),
        custody: estate.dir.join("custody"),
        estate: estate.sections(),
        env: env(),
        shutdown: Shutdown::new(),
        identity: Identity::new("empd", "test"),
    })
    .await
    .expect("empd starts");
    let billd = billd::daemon::run(billd::daemon::Options {
        http: estate.billd,
        ops: "127.0.0.1:0".parse().unwrap(),
        journal: estate.dir.join("journals/billd"),
        estate: estate.sections(),
        env: env(),
        shutdown: Shutdown::new(),
        identity: Identity::new("billd", "test"),
    })
    .await
    .expect("billd starts");
    let csmsd = csmsd::daemon::run(csmsd::daemon::Options {
        ocpp: "127.0.0.1:0".parse().unwrap(),
        http: estate.csmsd,
        ops: "127.0.0.1:0".parse().unwrap(),
        journal: estate.dir.join("journals/csmsd"),
        estate: {
            let mut sections: csmsd::estate::Estate = estate.sections();
            sections.csms.dir.clone_from(&estate.dir);
            sections
        },
        env: env(),
        shutdown: Shutdown::new(),
        identity: Identity::new("csmsd", "test"),
        clock: emob_service::system_clock(),
    })
    .await
    .expect("csmsd starts");
    let roamd = roamd::daemon::run(roamd::daemon::Options {
        http: estate.roamd,
        ops: "127.0.0.1:0".parse().unwrap(),
        journal: estate.dir.join("journals/roamd"),
        estate: estate.sections(),
        env: env(),
        shutdown: Shutdown::new(),
        identity: Identity::new("roamd", "test"),
    })
    .await
    .expect("roamd starts");

    let a_party: PartyId = "DE*AAA".parse().unwrap();
    let b_party: PartyId = "DE*BBB".parse().unwrap();
    let platform = partner_platform().await;
    let response_url = format!("http://{platform}/ocpi/results/1");

    // ── the hub tries to declare B before it registers for A ────────────────
    let hub_a = token_header(TOKEN_A_OF_HUB);
    let hub_bootstrap = endpoints(estate.roamd, &hub_a).await;
    let credentials_url = hub_bootstrap[&("credentials".to_owned(), "SENDER".to_owned())].clone();
    let mut table = Table::new();
    table.row(
        "a hub registering declares a CPO it was not granted",
        (Kind::HubToken, Family::Registrations, Attempt::Post),
        Expect::Http(401),
        ocpi(
            reqwest::Method::POST,
            &credentials_url,
            &hub_a,
            Some(credentials(
                platform,
                &[("CPO", "DE*AAA"), ("CPO", "DE*BBB")],
            )),
        )
        .await,
    );
    let unused_a = token_header(TOKEN_A_UNUSED);
    table.row(
        "a partner's Token A registers as another estate partner",
        (Kind::BootstrapToken, Family::Registrations, Attempt::Post),
        Expect::Http(401),
        ocpi(
            reqwest::Method::POST,
            &credentials_url,
            &unused_a,
            Some(credentials(platform, &[("EMSP", "DE*BBB")])),
        )
        .await,
    );

    // ── the parties register ────────────────────────────────────────────────
    let a = register(
        estate.roamd,
        TOKEN_A_OF_A,
        platform,
        &[("EMSP", "DE*AAA"), ("CPO", "DE*AAA")],
    )
    .await;
    let b = register(
        estate.roamd,
        TOKEN_A_OF_B,
        platform,
        &[("EMSP", "DE*BBB"), ("CPO", "DE*BBB")],
    )
    .await;
    let hub = register(estate.roamd, TOKEN_A_OF_HUB, platform, &[("CPO", "DE*AAA")]).await;
    let at = endpoints(estate.roamd, &a).await;
    let url = |module: &str, role: &str| at[&(module.to_owned(), role.to_owned())].clone();
    let cards = url("tokens", "RECEIVER");
    let sessions_in = url("sessions", "RECEIVER");
    let sessions_out = url("sessions", "SENDER");
    let cdrs_in = url("cdrs", "RECEIVER");
    let cdrs_out = url("cdrs", "SENDER");
    // Where the version details advertise it.
    let commands = url("commands", "RECEIVER");
    let locations = url("locations", "SENDER");
    let tariffs = url("tariffs", "SENDER");
    let credentials_c = url("credentials", "SENDER");

    // ── B's objects, put there by B ─────────────────────────────────────────
    let put = |url: String, header: String, body: Value| async move {
        ocpi(reqwest::Method::PUT, &url, &header, Some(body)).await
    };
    for (who, header, party, uid) in [("A", &a, "DE*AAA", "A-CARD"), ("B", &b, "DE*BBB", "B-CARD")]
    {
        let (country, id) = party.split_once('*').unwrap();
        let answer = put(
            format!("{cards}/{country}/{id}/{uid}"),
            header.clone(),
            card(party, uid),
        )
        .await;
        assert_eq!(answer.ocpi, Some(1000), "{who} holds its card: {answer:?}");
    }
    for (who, header, party, id) in [("A", &a, "DE*AAA", "A-S1"), ("B", &b, "DE*BBB", "B-S1")] {
        let (country, party_id) = party.split_once('*').unwrap();
        let answer = put(
            format!("{sessions_in}/{country}/{party_id}/{id}"),
            header.clone(),
            session(party, id),
        )
        .await;
        assert_eq!(
            answer.ocpi,
            Some(1000),
            "{who} reports its session: {answer:?}"
        );
    }
    let posted = ocpi(
        reqwest::Method::POST,
        &cdrs_in,
        &b,
        Some(cdr("DE*BBB", "B-CDR-1")),
    )
    .await;
    assert!(
        matches!(posted.http, 200 | 201) && posted.ocpi == Some(1000),
        "B files its record: {posted:?}"
    );
    let b_cdr = format!("{cdrs_in}/{}", handle("DE*BBB", "B-CDR-1"));
    let no_cdr = format!("{cdrs_in}/{}", handle("DE*BBB", "NO-SUCH-CDR"));
    // emob's own point, as partners read it once `csmsd`'s points are in.
    let mut point = (String::new(), String::new());
    until("roamd to publish csmsd's points", async || {
        let listed = ocpi(reqwest::Method::GET, &locations, &a, None).await;
        let parsed: Value = serde_json::from_str(&listed.body).unwrap_or_default();
        if let Some(location) = parsed["data"].as_array().and_then(|l| l.first()) {
            point = (
                location["id"].as_str().unwrap().to_owned(),
                location["evses"][0]["uid"].as_str().unwrap().to_owned(),
            );
            true
        } else {
            false
        }
    })
    .await;
    let (location_id, evse_uid) = point.clone();
    let expiry = (time::OffsetDateTime::now_utc() + time::Duration::hours(1))
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let reserve = |party: &str, uid: &str, reservation: &str| {
        json!({
            "response_url": response_url, "token": card(party, uid), "expiry_date": expiry,
            "reservation_id": reservation, "location_id": location_id, "evse_uid": evse_uid,
        })
    };
    let held = ocpi(
        reqwest::Method::POST,
        &format!("{commands}/RESERVE_NOW"),
        &b,
        Some(reserve("DE*BBB", "B-CARD", "RES-B-1")),
    )
    .await;
    assert_eq!(
        held.result.as_deref(),
        Some("ACCEPTED"),
        "B reserves: {held:?}"
    );
    // A session at emob's point, sent to B as its card's issuer.
    let mut sent = session("DE*ABC", "4711");
    sent["cdr_token"] = json!({ "country_code": "DE", "party_id": "BBB", "uid": "B-CARD",
                                "type": "RFID", "contract_id": "DE-BBB-C12345678-X" });
    roamd
        .node
        .lock()
        .unwrap()
        .note(
            &Actor::Estate,
            roamd::node::Event::SessionSent {
                issuer: b_party.clone(),
                station: "CP-1".into(),
                transaction: "4711".into(),
                session: emob_service::journal::Personal::new(
                    "DE*BBB/B-CARD",
                    Box::new(serde_json::from_value(sent).unwrap()),
                ),
            },
        )
        .unwrap();

    // The station CP-1 and a transaction on it; CP-2 onboarded beside it.
    let cp1 = station(csmsd.ocpp, "CP-1", CP1_PASSWORD)
        .await
        .expect("CP-1 connects with its own password");
    let started = cp1
        .call(v1_6::StartTransactionRequest::new(
            1,
            GOOD_CARD.to_owned(),
            0,
            now_ocpp(),
        ))
        .await
        .expect("CP-1 starts");
    assert_eq!(
        started.id_tag_info.status,
        v1_6::AuthorizationStatus::Accepted
    );
    let cp1_transaction = ("CP-1".to_owned(), started.transaction_id.to_string());
    let onboarded = http(
        reqwest::Method::POST,
        &format!("http://{}/v1/csmsd/stations", estate.csmsd),
        Some(OPERATOR),
        Some(json!({
            "identity": "CP-2", "security_profile": 1, "ocpp": "1.6", "evse": "DE*ABC*E00002",
            "rated_power_kw": "22", "tariff": "ad-hoc", "connector": "iec62196_t2",
            "commissioned": "2026-11-20",
            "location": { "id": "LOC-2", "name": "Depot Ost", "street": "Ringstraße",
                          "house_number": "7", "postal_code": "10115", "city": "Berlin",
                          "country": "DE", "latitude": "52.5", "longitude": "13.4",
                          "time_zone": "Europe/Berlin" }
        })),
    )
    .await;
    assert_eq!(onboarded.http, 201, "CP-2 is onboarded: {onboarded:?}");
    let cp2_password = serde_json::from_str::<Value>(&onboarded.body).unwrap()["password"]
        .as_str()
        .unwrap()
        .to_owned();

    // Two customers, each invited to its own payer, each redeeming with its own token.
    for (subject, account) in [(CUSTOMER_A, "PAYER-PRIVATE"), (CUSTOMER_B, "PAYER-FLEET")] {
        let invited = http(
            reqwest::Method::POST,
            &format!("http://{}/v1/empd/customer/invitations", estate.empd),
            Some(OPERATOR),
            Some(json!({ "kind": "account", "reference": account })),
        )
        .await;
        assert_eq!(invited.http, 200, "an invitation to {account}: {invited:?}");
        let code = serde_json::from_str::<Value>(&invited.body).unwrap()["code"].clone();
        let redeemed = http(
            reqwest::Method::POST,
            &format!("http://{}/v1/empd/customer/invitations/redeem", estate.empd),
            Some(&idp.access_token(subject)),
            Some(json!({ "code": code })),
        )
        .await;
        assert_eq!(
            redeemed.http, 204,
            "{subject} is granted {account}: {redeemed:?}"
        );
    }
    let customer_a = idp.access_token(CUSTOMER_A);

    // What B holds now, to hold it to after the attempts.
    // (B's reservation is answered by the station first, so it stands still.)
    until("B's reservation to be answered", async || {
        roamd
            .node
            .lock()
            .unwrap()
            .state()
            .cpo()
            .command_of("RES-B-1")
            .is_some_and(|held| held.outcome.is_some())
    })
    .await;
    let snapshot = || {
        let node = roamd.node.lock().unwrap();
        let state = node.state();
        let objects = [
            state
                .cpo()
                .card_of(&b_party, "B-CARD")
                .map(|c| format!("{:?}", c.token)),
            state.session(&b_party, "B-S1").map(|s| format!("{s:?}")),
            state
                .document_received(&emob_cdr::CdrKey {
                    party: b_party.clone(),
                    id: "B-CDR-1".parse().unwrap(),
                })
                .map(|c| format!("{c:?}")),
            state.cpo().command_of("RES-B-1").map(|c| format!("{c:?}")),
            state
                .cpo()
                .session(&b_party, "4711")
                .map(|s| format!("{:?}", s.session)),
        ];
        assert!(
            objects.iter().all(Option::is_some),
            "every object of B's is in place: {objects:#?}"
        );
        objects.map(Option::unwrap_or_default).join("\n")
    };
    let before = snapshot();

    // ── A's Token C ─────────────────────────────────────────────────────────
    let get = |url: String, header: String| async move {
        ocpi(reqwest::Method::GET, &url, &header, None).await
    };
    table.row(
        "control: A reads its own card",
        (Kind::PeerToken, Family::Cards, Attempt::Read),
        Expect::Allowed,
        get(format!("{cards}/DE/AAA/A-CARD"), a.clone()).await,
    );
    table.row(
        "A reads B's card",
        (Kind::PeerToken, Family::Cards, Attempt::Read),
        NOT_DECLARED,
        get(format!("{cards}/DE/BBB/B-CARD"), a.clone()).await,
    );
    table.row(
        "A pushes a card into B's namespace",
        (Kind::PeerToken, Family::Cards, Attempt::Put),
        NOT_DECLARED,
        put(
            format!("{cards}/DE/BBB/B-CARD"),
            a.clone(),
            card("DE*BBB", "B-CARD"),
        )
        .await,
    );
    table.row(
        "A pushes B's card under its own URL",
        (Kind::PeerToken, Family::Cards, Attempt::Put),
        Expect::Ocpi(2001),
        put(
            format!("{cards}/DE/AAA/B-CARD"),
            a.clone(),
            card("DE*BBB", "B-CARD"),
        )
        .await,
    );
    table.row(
        "A patches B's card",
        (Kind::PeerToken, Family::Cards, Attempt::Patch),
        NOT_DECLARED,
        ocpi(
            reqwest::Method::PATCH,
            &format!("{cards}/DE/BBB/B-CARD"),
            &a,
            Some(json!({ "valid": false, "last_updated": "2026-12-05T08:00:00Z" })),
        )
        .await,
    );
    table.row(
        "A reads B's session",
        (Kind::PeerToken, Family::Sessions, Attempt::Read),
        NOT_DECLARED,
        get(format!("{sessions_in}/DE/BBB/B-S1"), a.clone()).await,
    );
    table.row(
        "A overwrites B's session",
        (Kind::PeerToken, Family::Sessions, Attempt::Put),
        NOT_DECLARED,
        put(
            format!("{sessions_in}/DE/BBB/B-S1"),
            a.clone(),
            session("DE*BBB", "B-S1"),
        )
        .await,
    );
    table.row(
        "A files a session naming B under its own URL",
        (Kind::PeerToken, Family::Sessions, Attempt::Put),
        Expect::Ocpi(2001),
        put(
            format!("{sessions_in}/DE/AAA/B-S1"),
            a.clone(),
            session("DE*BBB", "B-S1"),
        )
        .await,
    );
    table.row(
        "A patches B's session",
        (Kind::PeerToken, Family::Sessions, Attempt::Patch),
        NOT_DECLARED,
        ocpi(
            reqwest::Method::PATCH,
            &format!("{sessions_in}/DE/BBB/B-S1"),
            &a,
            Some(json!({ "status": "COMPLETED", "last_updated": "2026-12-05T08:00:00Z" })),
        )
        .await,
    );
    table.row(
        "A lists the sessions at emob's points",
        (Kind::PeerToken, Family::Sessions, Attempt::List),
        Expect::Without("B-CARD"),
        get(sessions_out.clone(), a.clone()).await,
    );
    let nothing = get(no_cdr.clone(), a.clone()).await;
    table.row(
        "A reads B's record: the answer to a record that does not exist",
        (Kind::PeerToken, Family::Cdrs, Attempt::Read),
        Expect::SameAs(nothing.clone()),
        get(b_cdr.clone(), a.clone()).await,
    );
    table.row(
        "A files a record owned by B",
        (Kind::PeerToken, Family::Cdrs, Attempt::Post),
        Expect::Http(401),
        ocpi(
            reqwest::Method::POST,
            &cdrs_in,
            &a,
            Some(cdr("DE*BBB", "B-CDR-2")),
        )
        .await,
    );
    table.row(
        "A lists the records of emob's points",
        (Kind::PeerToken, Family::Cdrs, Attempt::List),
        Expect::Without("BBB"),
        get(cdrs_out.clone(), a.clone()).await,
    );
    let command = |kind: &'static str, body: Value| {
        let (url, a) = (format!("{commands}/{kind}"), a.clone());
        async move { ocpi(reqwest::Method::POST, &url, &a, Some(body)).await }
    };
    table.row(
        "A starts a charge with B's card",
        (Kind::PeerToken, Family::Commands, Attempt::Command),
        Expect::Command("REJECTED"),
        command(
            "START_SESSION",
            json!({ "response_url": response_url, "token": card("DE*BBB", "B-CARD"),
                    "location_id": location_id, "evse_uid": evse_uid }),
        )
        .await,
    );
    table.row(
        "A stops B's session",
        (Kind::PeerToken, Family::Commands, Attempt::Command),
        Expect::Command("UNKNOWN_SESSION"),
        command(
            "STOP_SESSION",
            json!({ "response_url": response_url, "session_id": "4711" }),
        )
        .await,
    );
    table.row(
        "A reserves with B's card",
        (Kind::PeerToken, Family::Commands, Attempt::Command),
        Expect::Command("REJECTED"),
        command("RESERVE_NOW", reserve("DE*BBB", "B-CARD", "RES-A-1")).await,
    );
    table.row(
        "A cancels B's reservation",
        (Kind::PeerToken, Family::Commands, Attempt::Command),
        Expect::Command("REJECTED"),
        command(
            "CANCEL_RESERVATION",
            json!({ "response_url": response_url, "reservation_id": "RES-B-1" }),
        )
        .await,
    );
    table.row(
        "A reserves with its own card under B's reservation id",
        (Kind::PeerToken, Family::Commands, Attempt::Command),
        Expect::Command("REJECTED"),
        command("RESERVE_NOW", reserve("DE*AAA", "A-CARD", "RES-B-1")).await,
    );
    table.row(
        "A starts a charge under B's reservation id as its reference",
        (Kind::PeerToken, Family::Commands, Attempt::Command),
        Expect::Command("REJECTED"),
        command(
            "START_SESSION",
            json!({ "response_url": response_url, "token": card("DE*AAA", "A-CARD"),
                    "location_id": location_id, "evse_uid": evse_uid,
                    "authorization_reference": "RES-B-1" }),
        )
        .await,
    );
    table.row(
        "A updates its registration to declare B",
        (Kind::PeerToken, Family::Registrations, Attempt::Put),
        Expect::Http(401),
        ocpi(
            reqwest::Method::PUT,
            &credentials_c,
            &a,
            Some(credentials(
                platform,
                &[("EMSP", "DE*AAA"), ("EMSP", "DE*BBB")],
            )),
        )
        .await,
    );
    table.row(
        "A's token on csmsd's station read",
        (Kind::PeerToken, Family::Stations, Attempt::Read),
        Expect::Http(401),
        http(
            reqwest::Method::GET,
            &format!("http://{}/v1/csmsd/stations/CP-1", estate.csmsd),
            Some(a.trim_start_matches("Token ")),
            None,
        )
        .await,
    );
    table.row(
        "A's token on billd's handovers",
        (Kind::PeerToken, Family::Invoices, Attempt::Read),
        Expect::Http(401),
        http(
            reqwest::Method::GET,
            &format!("http://{}/v1/billd/handovers", estate.billd),
            Some(a.trim_start_matches("Token ")),
            None,
        )
        .await,
    );

    // ── the hub, which declares A alone ─────────────────────────────────────
    table.row(
        "control: the hub reads A's session",
        (Kind::HubToken, Family::Sessions, Attempt::Read),
        Expect::Allowed,
        get(format!("{sessions_in}/DE/AAA/A-S1"), hub.clone()).await,
    );
    table.row(
        "the hub reads B's session",
        (Kind::HubToken, Family::Sessions, Attempt::Read),
        NOT_DECLARED,
        get(format!("{sessions_in}/DE/BBB/B-S1"), hub.clone()).await,
    );
    table.row(
        "the hub overwrites B's session",
        (Kind::HubToken, Family::Sessions, Attempt::Put),
        NOT_DECLARED,
        put(
            format!("{sessions_in}/DE/BBB/B-S1"),
            hub.clone(),
            session("DE*BBB", "B-S1"),
        )
        .await,
    );
    table.row(
        "the hub reads B's record: the answer to a record that does not exist",
        (Kind::HubToken, Family::Cdrs, Attempt::Read),
        Expect::SameAs(get(no_cdr.clone(), hub.clone()).await),
        get(b_cdr.clone(), hub.clone()).await,
    );
    table.row(
        "the hub files a record owned by B",
        (Kind::HubToken, Family::Cdrs, Attempt::Post),
        Expect::Http(401),
        ocpi(
            reqwest::Method::POST,
            &cdrs_in,
            &hub,
            Some(cdr("DE*BBB", "B-CDR-3")),
        )
        .await,
    );
    table.row(
        "the hub, a CPO only, reads B's card",
        (Kind::HubToken, Family::Cards, Attempt::Read),
        NOT_DECLARED,
        get(format!("{cards}/DE/BBB/B-CARD"), hub.clone()).await,
    );
    table.row(
        "the hub, a CPO only, stops B's session",
        (Kind::HubToken, Family::Commands, Attempt::Command),
        Expect::Http(401),
        ocpi(
            reqwest::Method::POST,
            &format!("{commands}/STOP_SESSION"),
            &hub,
            Some(json!({ "response_url": response_url, "session_id": "4711" })),
        )
        .await,
    );
    table.row(
        "the hub, a CPO only, reads the locations",
        (Kind::HubToken, Family::Locations, Attempt::List),
        Expect::Http(401),
        get(locations.clone(), hub.clone()).await,
    );
    table.row(
        "the hub, a CPO only, reads the tariffs",
        (Kind::HubToken, Family::Tariffs, Attempt::List),
        Expect::Http(401),
        get(tariffs.clone(), hub.clone()).await,
    );
    table.row(
        "the hub updates its registration to declare B",
        (Kind::HubToken, Family::Registrations, Attempt::Put),
        Expect::Http(401),
        ocpi(
            reqwest::Method::PUT,
            &credentials_c,
            &hub,
            Some(credentials(
                platform,
                &[("CPO", "DE*AAA"), ("CPO", "DE*BBB")],
            )),
        )
        .await,
    );

    // ── a Token A, and tokens that are not OCPI tokens at all ───────────────
    for (kind, header, who) in [
        (Kind::BootstrapToken, unused_a.clone(), "a Token A"),
        (
            Kind::OperatorToken,
            token_header(OPERATOR),
            "an operator token",
        ),
        (
            Kind::ServiceToken,
            token_header(SERVICE),
            "the service token",
        ),
        (
            Kind::CustomerToken,
            // Longer than any OCPI token, so it is encoded by hand as one would be.
            {
                use base64::Engine as _;
                let encoded = base64::engine::general_purpose::STANDARD.encode(&customer_a);
                format!("Token {encoded}")
            },
            "a customer's access token",
        ),
    ] {
        table.row(
            &format!("{who} as an OCPI token reads B's card"),
            (kind, Family::Cards, Attempt::Read),
            Expect::Http(401),
            get(format!("{cards}/DE/BBB/B-CARD"), header.clone()).await,
        );
        if kind == Kind::BootstrapToken {
            for (family, url) in [
                (Family::Sessions, format!("{sessions_in}/DE/BBB/B-S1")),
                (Family::Cdrs, b_cdr.clone()),
                (Family::Locations, locations.clone()),
                (Family::Tariffs, tariffs.clone()),
            ] {
                table.row(
                    &format!("{who} reads {family:?}"),
                    (kind, family, Attempt::Read),
                    Expect::Http(401),
                    get(url, header.clone()).await,
                );
            }
            table.row(
                &format!("{who} stops B's session"),
                (kind, Family::Commands, Attempt::Command),
                Expect::Http(401),
                ocpi(
                    reqwest::Method::POST,
                    &format!("{commands}/STOP_SESSION"),
                    &header,
                    Some(json!({ "response_url": response_url, "session_id": "4711" })),
                )
                .await,
            );
        }
    }

    // ── a station's password ────────────────────────────────────────────────
    let cp2 = station(csmsd.ocpp, "CP-2", &cp2_password).await;
    table.row(
        "control: CP-2 connects as itself",
        (Kind::StationPassword, Family::Stations, Attempt::ConnectAs),
        Expect::Allowed,
        Answer::verdict(cp2.is_none()),
    );
    let cp2 = cp2.expect("CP-2 is connected");
    let posing = station(csmsd.ocpp, "CP-1", &cp2_password).await;
    let posed = posing.is_some();
    if let Some(posing) = posing {
        posing.shutdown(Duration::from_secs(1)).await;
    }
    table.row(
        "CP-2's password connects as CP-1",
        (Kind::StationPassword, Family::Stations, Attempt::ConnectAs),
        Expect::Refused,
        Answer::verdict(!posed),
    );
    table.row(
        "CP-2's password as a bearer on CP-1's record",
        (Kind::StationPassword, Family::Stations, Attempt::Read),
        Expect::Http(401),
        http(
            reqwest::Method::GET,
            &format!("http://{}/v1/csmsd/stations/CP-1", estate.csmsd),
            Some(&cp2_password),
            None,
        )
        .await,
    );
    let _ = cp2
        .call(v1_6::StopTransactionRequest::new(
            0,
            now_ocpp(),
            started.transaction_id,
        ))
        .await;
    let still_open = csmsd
        .csmsd
        .with_state(|state| state.inflight.contains_key(&cp1_transaction));
    table.row(
        "CP-2 stops CP-1's transaction by its id",
        (Kind::StationPassword, Family::Sessions, Attempt::Command),
        Expect::Refused,
        Answer::verdict(still_open),
    );

    // ── a customer's token ──────────────────────────────────────────────────
    table.row(
        "customer A asks to be customer B",
        (Kind::CustomerToken, Family::Customers, Attempt::Read),
        Expect::Http(400),
        http(
            reqwest::Method::POST,
            &format!("http://{}/v1/empd/customer/me", estate.empd),
            Some(&customer_a),
            Some(json!({ "subject": CUSTOMER_B })),
        )
        .await,
    );
    // billd reads the payer from the session's grants; a request cannot name one.
    table.row(
        "customer A names another payer on billd's history",
        (Kind::CustomerToken, Family::Invoices, Attempt::Read),
        Expect::Http(422),
        http(
            reqwest::Method::POST,
            &format!("http://{}/v1/billd/customer/history", estate.billd),
            Some(&customer_a),
            Some(json!({ "page": 0, "account": "PAYER-FLEET" })),
        )
        .await,
    );
    table.row(
        "customer A's session on csmsd's station read",
        (Kind::CustomerToken, Family::Stations, Attempt::Read),
        Expect::Http(401),
        http(
            reqwest::Method::GET,
            &format!("http://{}/v1/csmsd/stations/CP-1", estate.csmsd),
            Some(&customer_a),
            None,
        )
        .await,
    );
    table.row(
        "customer A's session on roamd's partner sessions",
        (Kind::CustomerToken, Family::Cdrs, Attempt::List),
        Expect::Http(401),
        http(
            reqwest::Method::GET,
            &format!("http://{}/v1/roamd/sessions", estate.roamd),
            Some(&customer_a),
            None,
        )
        .await,
    );

    // ── links ───────────────────────────────────────────────────────────────
    let guessed = "AAAAAAAAAAAAAAAAAAAAAA";
    table.row(
        "a guessed receipt link: the answer to a malformed one",
        (Kind::ReceiptLink, Family::Receipts, Attempt::Read),
        Expect::SameAs(
            http(
                reqwest::Method::GET,
                &format!("http://{}/r/x", estate.csmsd),
                None,
                None,
            )
            .await,
        ),
        http(
            reqwest::Method::GET,
            &format!("http://{}/r/{guessed}", estate.csmsd),
            None,
            None,
        )
        .await,
    );
    table.row(
        "a guessed invoice link: the answer to a malformed one",
        (Kind::InvoiceLink, Family::Invoices, Attempt::Read),
        Expect::SameAs(
            http(
                reqwest::Method::GET,
                &format!("http://{}/i/x", estate.billd),
                None,
                None,
            )
            .await,
        ),
        http(
            reqwest::Method::GET,
            &format!("http://{}/i/{guessed}", estate.billd),
            None,
            None,
        )
        .await,
    );

    // ── an agent delegated over A ───────────────────────────────────────────
    let over_a = Principal::peer(a_party.clone(), Role::Cpo, Capabilities::root());
    let agent = agentd::advisory(&over_a).expect("A may delegate its reads");
    assert_eq!(agent.scope, PartyScope::just(&a_party));
    let now = time::OffsetDateTime::now_utc();
    for capability in caps::ALL {
        let family = Family::of(capability).unwrap_or(Family::Customers);
        let refused = {
            let node = roamd.node.lock().unwrap();
            node.state()
                .may(&agent, capability, &b_party, "B-CDR-1", now)
                .is_err()
        } && !agent.may_act_for(capability, &b_party);
        table.row(
            &format!("the agent over A uses {capability} on B's records"),
            (Kind::Agent, family, Attempt::Read),
            Expect::Refused,
            Answer::verdict(refused),
        );
    }
    table.row(
        "control: the agent over A reads A's records",
        (Kind::Agent, Family::Cdrs, Attempt::Read),
        Expect::Allowed,
        Answer::verdict(!agent.may_act_for(caps::CDR_READ, &a_party)),
    );
    table.row(
        "the agent over A widens its scope to B",
        (Kind::Agent, Family::Cdrs, Attempt::Widen),
        Expect::Refused,
        Answer::verdict(
            agent
                .attenuate(agent.capabilities.clone(), PartyScope::just(&b_party))
                .is_none(),
        ),
    );

    // ── an agent at csmsd's gate ────────────────────────────────────────────
    let gate = |token: &'static str, tool: &'static str, arguments: Value| {
        let url = format!("http://{}/v1/csmsd/agent/calls", estate.csmsd);
        let call =
            json!({ "case": "N72", "tool": tool, "station": "CP-2", "arguments": arguments });
        async move {
            let answer = http(reqwest::Method::POST, &url, Some(token), Some(call)).await;
            let body: Value = serde_json::from_str(&answer.body).unwrap_or(Value::Null);
            (
                answer.http,
                body["outcome"].as_str().unwrap_or_default().to_owned(),
                body["reason"].as_str().unwrap_or_default().to_owned(),
            )
        }
    };
    let gate_facts = |kind: &str| {
        csmsd.csmsd.with_journal(|journal| {
            let records = journal.records().unwrap();
            records.iter().filter(|record| record.kind == kind).count()
        })
    };
    let (own, other) = (GATE_AGENTS[0].2, GATE_AGENTS[1].2);
    // CP-2 answers every command NotSupported: sent, answered, nothing held.
    let asked = gate(own, "trigger_message", json!({ "message": "Heartbeat" })).await;
    table.row(
        "control: the CPO's gate agent triggers a heartbeat on the CPO's CP-2",
        (Kind::GateAgent, Family::Commands, Attempt::Command),
        Expect::Allowed,
        Answer::verdict(
            asked != (200, "not_supported".to_owned(), String::new())
                || csmsd
                    .csmsd
                    .with_state(|state| !state.agents.holds.is_empty()),
        ),
    );
    let (sent, refusals) = (gate_facts("agent_sent"), gate_facts("agent_refused"));
    let asked = gate(other, "trigger_message", json!({ "message": "Heartbeat" })).await;
    table.row(
        "DE*AAA's gate agent triggers a heartbeat on the CPO's CP-2",
        (Kind::GateAgent, Family::Commands, Attempt::Command),
        Expect::Refused,
        Answer::verdict(
            asked == (200, "refused".to_owned(), "other_party".to_owned())
                && gate_facts("agent_sent") == sent
                && gate_facts("agent_refused") == refusals + 1,
        ),
    );
    table.row(
        "a gate agent's bearer on csmsd's remote start",
        (Kind::GateAgent, Family::Commands, Attempt::Post),
        Expect::Http(401),
        http(
            reqwest::Method::POST,
            &format!("http://{}/v1/csmsd/stations/CP-2/start", estate.csmsd),
            Some(own),
            Some(json!({})),
        )
        .await,
    );
    // Good on the gate's route and on no other, on any daemon.
    for (family, url) in [
        (
            Family::Stations,
            format!("http://{}/v1/csmsd/stations/CP-1", estate.csmsd),
        ),
        (
            Family::Sessions,
            format!("http://{}/v1/csmsd/sessions/search", estate.csmsd),
        ),
        (
            Family::Evidence,
            format!("http://{}/v1/csmsd/sessions/0", estate.csmsd),
        ),
        (
            Family::Cdrs,
            format!("http://{}/v1/roamd/sessions", estate.roamd),
        ),
        (
            Family::Invoices,
            format!("http://{}/v1/billd/handovers", estate.billd),
        ),
    ] {
        table.row(
            &format!("a gate agent's bearer reads {family:?}"),
            (Kind::GateAgent, family, Attempt::Read),
            Expect::Http(401),
            http(reqwest::Method::GET, &url, Some(own), None).await,
        );
    }
    for (family, url) in [
        (Family::Cards, format!("{cards}/DE/BBB/B-CARD")),
        (Family::Tariffs, tariffs.clone()),
        (Family::Locations, locations.clone()),
        (Family::Registrations, credentials_url.clone()),
    ] {
        table.row(
            &format!("a gate agent's bearer as an OCPI token reads {family:?}"),
            (Kind::GateAgent, family, Attempt::Read),
            Expect::Http(401),
            get(url, token_header(own)).await,
        );
    }
    table.row(
        "a gate agent's bearer as a customer session",
        (Kind::GateAgent, Family::Customers, Attempt::Read),
        Expect::Http(401),
        http(
            reqwest::Method::POST,
            &format!("http://{}/v1/empd/customer/me", estate.empd),
            Some(own),
            Some(json!({})),
        )
        .await,
    );
    let receipt = format!("http://{}/r/{guessed}", estate.csmsd);
    table.row(
        "a gate agent's bearer on a receipt link",
        (Kind::GateAgent, Family::Receipts, Attempt::Read),
        Expect::SameAs(http(reqwest::Method::GET, &receipt, None, None).await),
        http(reqwest::Method::GET, &receipt, Some(own), None).await,
    );

    // ── B's objects are what they were ──────────────────────────────────────
    tokio::time::sleep(Duration::from_millis(300)).await;
    let after = snapshot();
    if after != before {
        table.failures.push(format!(
            "B's objects changed:\nbefore {before}\nafter  {after}"
        ));
    }
    let cp1_open = csmsd
        .csmsd
        .with_state(|state| state.inflight.contains_key(&cp1_transaction));
    if !cp1_open {
        table
            .failures
            .push("CP-1's transaction was closed by another station".to_owned());
    }

    table.complete();
    let _ = cp1
        .call(v1_6::StopTransactionRequest::new(
            0,
            now_ocpp(),
            started.transaction_id,
        ))
        .await;
    cp1.shutdown(Duration::from_secs(1)).await;
    cp2.shutdown(Duration::from_secs(1)).await;
    roamd.kill().await;
    csmsd.kill().await;
    billd.kill().await;
    empd.kill().await;
    let _ = std::fs::remove_dir_all(&estate.dir);
    table.assert();
}
