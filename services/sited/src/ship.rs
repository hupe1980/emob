//! The EEBUS side: one SHIP node, the Controllable System of *Limitation of
//! Power Consumption*, for the site's one control box.
//!
//! # One state machine
//!
//! `eebus`'s `ControllableSystem` decides every state and every answer; this
//! module gives it the time and passes on what it decided. It lives as long as
//! the process: a connection that ends is silence, not a new start (LPC
//! implementation guide §2.17).
//!
//! # One peer
//!
//! The trust store holds the SKI the estate names. Whoever else asks is
//! refused, and nothing here pairs on request.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use eebus::cert::Identity;
use eebus::mdns::{Addresses, Mdns};
use eebus::model::{DeviceType, EntityType, IntoScaled, ScaledNumber};
use eebus::runtime::{Hub, HubEvent, Node, TrustStore};
use eebus::ship::{ConnectionCloseReason, ShipId, ShipTxtRecord, Ski};
use eebus::spine::{Engine, LocalDevice, LocalEntity};
use eebus::tls::ShipTls;
use eebus::usecases::limitation::{
    self, ControllableSystem, ControllableSystemActor, ControllableSystemBuilder, CsConfig,
    CsEvent, CsFeatures, LimitWrite, LocalDecision, RejectReason, WriteOutcome,
};
use eebus::usecases::lpc;
use emob_service::Shutdown;
use rust_decimal::Decimal;
use time::OffsetDateTime;

use crate::control::{Controller, Heard, Now};
use crate::journal::Failsafe;

/// How often the machine's timers are looked at, whatever it asked for.
const TICK: Duration = Duration::from_secs(1);

/// The site's node, listening.
pub struct Session {
    hub: Hub,
    actor: ControllableSystemActor,
    controller: Arc<Controller>,
    peer: Ski,
    /// When the limit in force ends.
    until: Option<OffsetDateTime>,
    /// Kept so that the announcement stays up.
    mdns: Option<Mdns>,
}

impl core::fmt::Debug for Session {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Session").finish_non_exhaustive()
    }
}

/// A power as SPINE carries it.
fn scaled(kw: Decimal) -> Option<ScaledNumber> {
    let watts = kw.checked_mul(Decimal::from(1_000))?.normalize();
    Some(ScaledNumber::new(
        i64::try_from(watts.mantissa()).ok()?,
        -i16::try_from(watts.scale()).ok()?,
    ))
}

/// The device: an energy manager with the features LPC asks of a Controllable
/// System.
fn device(
    unique: &str,
    failsafe: Failsafe,
    connection_kw: Decimal,
) -> Result<(Engine, ControllableSystemBuilder)> {
    let mut device = LocalDevice::new("n:emob", unique, DeviceType::EnergyManagementSystem)
        .context("the EEBUS device address")?;
    device
        .add_entity(
            LocalEntity::new([1], EntityType::CEM)
                .with_feature(limitation::load_control_feature(1))
                .with_feature(limitation::device_configuration_feature(2))
                .with_feature(limitation::device_diagnosis_feature(3))
                .with_feature(limitation::electrical_connection_feature(4))
                .with_feature(limitation::device_diagnosis_client_feature(5)),
        )
        .context("the EEBUS entity")?;
    let features = CsFeatures {
        load_control: device.address_of(&[1], 1),
        device_configuration: device.address_of(&[1], 2),
        device_diagnosis: device.address_of(&[1], 3),
        device_diagnosis_client: device.address_of(&[1], 5),
    };
    let electrical = device.address_of(&[1], 4);
    let mut engine = Engine::new(device);
    engine.add_use_case([1], 1, &lpc::CONTROLLABLE_SYSTEM);

    let power = |kw| scaled(kw).context("a power EEBUS can carry");
    let config = CsConfig::new(
        power(failsafe.kw)?.into_scaled(),
        Duration::from_secs(failsafe.seconds),
    )
    .on_cem()
    .with_contractual_max(power(connection_kw)?.into_scaled());
    let system =
        ControllableSystem::new(config, Duration::ZERO).context("the site's failsafe values")?;
    let actor = ControllableSystemActor::builder(features)
        .serving(lpc::DIRECTION, system)
        .with_electrical_connection(electrical);
    Ok((engine, actor))
}

impl Session {
    /// Listen for the control box.
    ///
    /// # Errors
    ///
    /// The SKI, the address or the announcement is refused.
    pub async fn open(
        controller: Arc<Controller>,
        identity: Identity,
        ship_id: &str,
    ) -> Result<(Self, SocketAddr)> {
        let site = controller.site();
        let eebus = &site.spec.eebus;
        let peer: Ski = eebus
            .control_box_ski
            .parse()
            .context("the control box's SKI")?;
        let own = identity.ski;
        let trust = TrustStore::new();
        trust.trust(peer);
        let (engine, actor) = device(ship_id, controller.failsafe(), site.spec.connection_kw)?;
        let mut hub = Hub::new(Node::new(ship_id, ShipTls::new(identity), trust), engine);
        let bound = hub
            .listen(eebus.listen)
            .await
            .with_context(|| format!("binding the EEBUS socket {}", eebus.listen))?;
        let mdns = if eebus.announce {
            let id: ShipId = ship_id.parse().context("the SHIP id")?;
            let record = ShipTxtRecord::new(id, own)
                .with_brand("emob")
                .with_model("sited")
                .with_device_type("EnergyManagementSystem");
            let mut mdns = Mdns::new().context("starting mDNS")?;
            let addresses = if bound.ip().is_unspecified() {
                Addresses::auto()
            } else {
                Addresses::fixed([bound.ip()])
            };
            mdns.announce(ship_id, &record, bound.port(), addresses)
                .context("announcing the controller on the local network")?;
            Some(mdns)
        } else {
            None
        };
        let now = hub.now();
        let actor = actor
            .install(hub.engine_mut(), now)
            .context("installing the use case")?;
        let session = Self {
            hub,
            actor,
            controller,
            peer,
            until: None,
            mdns,
        };
        Ok((session, bound))
    }

    /// Serve the control box until `shutdown`.
    pub async fn run(mut self, shutdown: Shutdown) {
        loop {
            self.hub.wake_at(self.actor.poll_timeout());
            self.hub.wake_at(self.hub.now() + TICK);
            let event = tokio::select! {
                event = self.hub.next() => event,
                () = shutdown.wait() => break,
            };
            match event {
                Ok(event) => self.on(event),
                Err(error) => {
                    // The machine's timers must go on without a socket: the
                    // failsafe is theirs.
                    tracing::error!(%error, "the EEBUS node failed");
                    tokio::time::sleep(TICK).await;
                    self.tick();
                }
            }
        }
        if let Some(mdns) = &mut self.mdns {
            let _ = mdns.withdraw();
        }
        self.hub.shutdown(ConnectionCloseReason::Unspecific).await;
    }

    fn on(&mut self, event: HubEvent) {
        match event {
            HubEvent::TrustRequested { peer, .. } => {
                tracing::warn!(ski = %peer.ski.to_display_string(), "refused an EEBUS peer that is not this site's control box");
                self.hub.refuse(peer.ski);
            }
            HubEvent::HandshakeFailed { origin, error, .. } => {
                tracing::warn!(%origin, %error, "an EEBUS connection failed");
            }
            HubEvent::Connected { ski, .. } if ski == self.peer => {
                self.report(Heard::Connected(true));
            }
            HubEvent::Disconnected { ski, .. } if ski == self.peer => {
                self.report(Heard::Connected(false));
            }
            HubEvent::Spine(event) => {
                let now = self.hub.now();
                let decided =
                    self.actor
                        .handle_event_with(self.hub.engine_mut(), &event, now, |_, write| {
                            decide(write)
                        });
                self.decided(decided);
            }
            HubEvent::Tick => self.tick(),
            _ => {}
        }
    }

    fn tick(&mut self) {
        let now = self.hub.now();
        let decided = self.actor.handle_timeout(self.hub.engine_mut(), now);
        self.decided(decided);
    }

    fn decided(&mut self, events: Vec<CsEvent>) {
        for event in events {
            match event {
                CsEvent::LimitDecided { write, outcome, .. } => {
                    let accepted = outcome.is_accepted();
                    if accepted {
                        self.until = write
                            .duration
                            .filter(|_| write.is_active)
                            .and_then(|valid| time::Duration::try_from(valid).ok())
                            .and_then(|valid| self.controller.now().checked_add(valid));
                    }
                    self.report(Heard::Limit {
                        kw: emob_eebus::kilowatts_of(&write.value),
                        active: write.is_active,
                        seconds: write.duration.map(|valid| valid.as_secs()),
                        refused: refusal(outcome),
                    });
                }
                CsEvent::LimitUnreadable { outcome, .. } => self.report(Heard::Limit {
                    kw: None,
                    active: true,
                    seconds: None,
                    refused: refusal(outcome),
                }),
                CsEvent::FailsafeDecided { outcome, .. } => {
                    let failsafe = self.failsafe();
                    self.report(Heard::Failsafe {
                        failsafe,
                        refused: refusal(outcome),
                    });
                }
                CsEvent::GuardIdentified { .. } => {
                    tracing::info!("the control box took control of the limit");
                }
                CsEvent::StateChanged { .. } => {
                    if let Some(now) = self.now() {
                        self.controller.state(now);
                    }
                }
                _ => {}
            }
        }
    }

    fn report(&self, heard: Heard) {
        if let Some(now) = self.now() {
            self.controller.heard(heard, now);
        }
    }

    fn failsafe(&self) -> Failsafe {
        let held = self.controller.failsafe();
        self.actor.system(lpc::DIRECTION).map_or(held, |system| {
            let config = system.config();
            Failsafe {
                kw: emob_eebus::kilowatts_of(&config.failsafe).unwrap_or(held.kw),
                seconds: config.failsafe_duration.as_secs(),
            }
        })
    }

    fn now(&self) -> Option<Now> {
        let system = self.actor.system(lpc::DIRECTION)?;
        let state = system.state();
        Some(Now {
            state: state.into(),
            limit: emob_eebus::limit_of(system, self.controller.now())?,
            until: self
                .until
                .filter(|_| state == limitation::LimitationState::Limited),
        })
    }
}

/// A limit is followed. One this workspace cannot hold exactly is refused
/// rather than rounded: a limit nobody sent is not one to apply.
///
/// A limit below the site's Mindestleistung is acknowledged and held at it: the
/// allocation keeps the operator's claim `[BK6-22-300 Ziff. 4.5]`.
fn decide(write: &LimitWrite) -> LocalDecision {
    match emob_eebus::kilowatts_of(&write.value) {
        Some(_) => LocalDecision::Apply,
        None => LocalDecision::Reject(RejectReason::SelfProtection),
    }
}

fn refusal(outcome: WriteOutcome) -> Option<String> {
    match outcome {
        WriteOutcome::Accepted => None,
        WriteOutcome::Rejected(reason) => Some(reason.to_string()),
        other => Some(format!("{other:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_power_crosses_to_eebus_and_back_exactly() {
        for kw in ["4.2", "0", "7.56", "4.1405", "1000"] {
            let kw = Decimal::from_str_exact(kw).expect("a decimal");
            let there = scaled(kw).expect("in range");
            assert_eq!(emob_eebus::kilowatts_of(&there), Some(kw.normalize()));
        }
        assert_eq!(scaled(Decimal::MAX), None);
    }

    #[test]
    fn sr_506_a_limit_no_decimal_holds_is_refused_and_not_rounded() {
        let absurd = LimitWrite::active(ScaledNumber::new(1, 200));
        assert!(absurd.watts().is_finite(), "the kit would take it");
        assert!(matches!(decide(&absurd), LocalDecision::Reject(_)));
        assert_eq!(decide(&LimitWrite::active(4_200)), LocalDecision::Apply);
    }
}
