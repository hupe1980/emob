//! A control box on loopback: the Energy Guard of LPC, on `eebus`'s own actor.

use std::net::SocketAddr;
use std::time::Duration;

use anyhow::{Context as _, Result};
use eebus::cert::Identity;
use eebus::model::{AddressDevice, DeviceType, EntityType};
use eebus::runtime::{Hub, HubEvent, Node, TrustStore};
use eebus::ship::Ski;
use eebus::spine::{Engine, LocalDevice, LocalEntity};
use eebus::tls::ShipTls;
use eebus::usecases::limitation::{self, EnergyGuardActor, FailsafeValues, GuardEvent, LimitWrite};
use eebus::usecases::lpc;
use tokio::sync::{mpsc, watch};

/// The SHIP id it goes by.
pub const SHIP_ID: &str = "emob-control-box";

/// What the grid operator asks of the site.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Grid {
    /// Full power.
    Free,
    /// At most this many watts, for as long as it stands or for a time.
    AtMost(i64, Option<Duration>),
}

impl Grid {
    fn write(self) -> LimitWrite {
        match self {
            Self::Free => LimitWrite::deactivated(),
            Self::AtMost(watts, None) => LimitWrite::active(watts),
            Self::AtMost(watts, Some(valid)) => LimitWrite::active_for(watts, valid),
        }
    }
}

/// A simulated control box, dialling one site controller.
pub struct ControlBox {
    hub: Hub,
    guard: EnergyGuardActor,
    sites: Vec<AddressDevice>,
}

impl ControlBox {
    /// A box that trusts the controller `site` and dials it at `address`.
    ///
    /// `failsafe_watts` and two hours are the failsafe values it writes.
    ///
    /// # Errors
    ///
    /// An address off loopback: this box asks nobody before it limits a site.
    pub fn new(
        identity: Identity,
        site: Ski,
        address: SocketAddr,
        failsafe_watts: i64,
    ) -> Result<Self> {
        anyhow::ensure!(
            address.ip().is_loopback(),
            "the simulated control box speaks to loopback only, not to {address}"
        );
        let mut device = LocalDevice::new("n:emob", SHIP_ID, DeviceType::ElectricitySupplySystem)?;
        device.add_entity(
            LocalEntity::new([1], EntityType::GridGuard)
                .with_feature(limitation::client_feature(1))
                .with_feature(limitation::device_diagnosis_feature(2)),
        )?;
        let (client, diagnosis) = (device.address_of(&[1], 1), device.address_of(&[1], 2));
        let mut engine = Engine::new(device);
        engine.add_use_case([1], 1, &lpc::ENERGY_GUARD);
        let guard = EnergyGuardActor::new(
            client,
            diagnosis,
            FailsafeValues::new(Duration::from_secs(7_200)).consumption(failsafe_watts),
            Duration::ZERO,
        )?;
        let trust = TrustStore::new();
        trust.trust(site);
        let mut hub = Hub::new(Node::new(SHIP_ID, ShipTls::new(identity), trust), engine);
        anyhow::ensure!(
            hub.remember(site, address),
            "this box was told to dial itself"
        );
        Ok(Self {
            hub,
            guard,
            sites: Vec::new(),
        })
    }

    /// Hold the site to what `grid` says, until it is dropped. What happens is
    /// said on `told`.
    ///
    /// # Errors
    ///
    /// The node stopped.
    pub async fn run(
        mut self,
        mut grid: watch::Receiver<Grid>,
        told: mpsc::UnboundedSender<String>,
    ) -> Result<()> {
        let now = *grid.borrow_and_update();
        self.guard.require_all(lpc::DIRECTION, Some(now.write()))?;
        loop {
            self.hub.wake_at(self.guard.poll_timeout());
            self.hub.wake_at(self.hub.now() + Duration::from_secs(1));
            let event = tokio::select! {
                event = self.hub.next() => event.context("the control box's node stopped")?,
                Ok(()) = grid.changed() => {
                    let now = *grid.borrow_and_update();
                    self.guard.require_all(lpc::DIRECTION, Some(now.write()))?;
                    // The kit spaces writes by five minutes; whoever turns this
                    // knob wants to see it now.
                    for site in &self.sites {
                        self.guard.expedite(site, lpc::DIRECTION);
                    }
                    continue;
                }
            };
            let now = self.hub.now();
            let reports = match event {
                HubEvent::Spine(event) => {
                    self.guard.handle_event(self.hub.engine_mut(), &event, now)
                }
                HubEvent::Tick => self.guard.handle_timeout(self.hub.engine_mut(), now),
                HubEvent::Connected { .. } => {
                    let _ = told.send("connected".to_owned());
                    continue;
                }
                HubEvent::Disconnected { reason, .. } => {
                    let _ = told.send(format!("disconnected: {reason}"));
                    continue;
                }
                HubEvent::HandshakeFailed { error, .. } => {
                    let _ = told.send(format!("connection failed: {error}"));
                    continue;
                }
                _ => continue,
            };
            for report in reports {
                let said = match report {
                    GuardEvent::Ready { device, .. } => {
                        if !self.sites.contains(&device) {
                            self.sites.push(device);
                        }
                        "ready".to_owned()
                    }
                    GuardEvent::LimitAccepted { limit, .. } if limit.is_active => {
                        format!("accepted {} W", limit.watts())
                    }
                    GuardEvent::LimitAccepted { .. } => "accepted full power".to_owned(),
                    GuardEvent::LimitRefused { limit, error, .. } => {
                        format!("refused {} W: {error}", limit.watts())
                    }
                    _ => continue,
                };
                let _ = told.send(said);
            }
        }
    }
}
