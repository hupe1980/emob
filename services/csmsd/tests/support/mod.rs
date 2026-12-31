//! What every test that puts a real station on a real socket needs.

#![allow(dead_code, reason = "each test uses the part it needs")]

use std::net::SocketAddr;
use std::sync::Arc;

use csmsd::edge::Registry as _;
use csmsd::{Csmsd, Shared};
use emob_core::Currency;
use emob_service::journal::Journal;
use emob_tariff::{Dimension, PriceComponent, Tariff, TariffKind};
use ocpp_kit::transport::{
    Admission, Auth, AuthOutcome, BasicAuthPassword, Csms, Handle, SecurityProfile, Station,
};
use ocpp_kit::{RawValue, Version, v1_6};
use rust_decimal::Decimal;

/// A station that answers nothing, because these tests never ask it anything.
pub struct QuietStation;

impl ocpp_kit::transport::Handler for QuietStation {
    fn on_request(
        &self,
        _ctx: ocpp_kit::transport::Ctx,
        request: ocpp_kit::engine::IncomingRequest,
    ) -> ocpp_kit::transport::BoxFuture<'_, Result<Box<RawValue>, ocpp_kit::rpc::CallError>> {
        Box::pin(async move { Err(ocpp_kit::rpc::CallError::not_supported(&request.action)) })
    }
}

pub fn station() -> emob_service::estate::Station {
    serde_json::from_value(serde_json::json!({
        "identity": "CP-1", "security_profile": 1,
        "password_hash": "$argon2id$v=19$m=19456,t=2,p=1$q1iothavEHNDTeGVTzaU5A$FPoYufVFH6pj8V/ENPoPB3jm497gMXbSv9Y82oKyfYA",
        "ocpp": "1.6", "evse": "DE*ABC*E00001", "rated_power_kw": "150",
        "tariff": "ad-hoc", "connector": "iec62196_t2_combo",
        "location": {
            "id": "LOC-1", "name": "Depot Mitte", "street": "Invalidenstrasse",
            "house_number": "1", "postal_code": "10115", "city": "Berlin", "country": "DE",
            "latitude": "52.53", "longitude": "13.38", "time_zone": "Europe/Berlin"
        }
    }))
    .expect("a station")
}

/// The fleet as the estate seeds it: one station and the tariff it names.
pub fn seeded<J: Journal>(csmsd: Csmsd<J>) -> Arc<Csmsd<J>> {
    let csmsd = csmsd.pricing(std::collections::BTreeMap::from([(
        "ad-hoc".to_owned(),
        emob_tariff::TariffHistory::single(tariff()).unwrap(),
    )]));
    csmsd.seed(&[station()]).expect("the station registers");
    Arc::new(csmsd)
}

pub fn tariff() -> Tariff {
    Tariff::simple(
        "ad-hoc".parse().unwrap(),
        Currency::EUR,
        TariffKind::AdHoc,
        emob_core::TimeZone::new("Europe/Berlin").unwrap(),
        vec![
            PriceComponent::new(Dimension::Energy, Decimal::from_str_exact("0.49").unwrap())
                .with_vat(Decimal::from(19)),
        ],
    )
}

/// A CSMS on an ephemeral port, and the task serving it.
pub async fn serve<J: Journal>(csmsd: Arc<Csmsd<J>>) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let fleet = Arc::clone(&csmsd);
    let csms = Csms::builder()
        .bind("127.0.0.1:0".parse().unwrap())
        .versions([Version::V1_6])
        .authenticate(move |auth: Auth| {
            // 404 and not 401 for an identity nobody provisioned `[OCPP 2.0.1 Part 4 §3.1.1]`.
            let point = fleet.admit(auth.identity.as_str()).map(|(point, _)| point);
            async move {
                match point {
                    Some(point) => Admission::new().context(point).into(),
                    None => AuthOutcome::Unknown,
                }
            }
        })
        .handler(Shared(Arc::clone(&csmsd)))
        .build()
        .expect("a CSMS");
    csmsd.reaching(csms.handle());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port");
    let addr = listener.local_addr().expect("an address");
    let task = tokio::spawn(async move {
        let _ = csms.serve_on(listener).await;
    });
    (addr, task)
}

/// A real station, on the other end of a real socket.
pub fn connect(addr: &SocketAddr, identity: &str) -> Handle {
    Station::builder()
        .identity(identity)
        .expect("a valid identity")
        .url(format!("ws://{addr}/ocpp"))
        .versions([Version::V1_6])
        // Security profile 1 over loopback; the transport still runs the whole handshake.
        .security_profile(SecurityProfile::BasicAuth)
        .password(BasicAuthPassword::utf8("0123456789abcdef").expect("a password"))
        .reconnect(false)
        .handler(QuietStation)
        .build()
        .expect("a station")
        .spawn()
        .expect("the station connects")
}

pub fn boot() -> v1_6::BootNotificationRequest {
    v1_6::BootNotificationRequest::new("GSH01.1K2L".to_owned(), "DZG".to_owned())
}
