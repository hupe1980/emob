//! What `roamd` needs to keep a roaming partner current (spec 051): a
//! partner's session as it runs, and each point's status as it changes.
//!
//! Both leave through the outbox as catalogue events, like a record, so a
//! restart cannot lose one; unlike a record, each is gone from the outbox once
//! delivered. `de.emob.session.changed` is announced only for a card another
//! provider issued — emob's own drivers' sessions stay here — and at most once
//! every [`PACE`] while energy rises, so a long charge is a handful of facts.

use emob_core::Direction;
use emob_events::envelope::Cause;
use emob_events::{self as events, EventType, point, session};
use emob_poi::status::PointStatus;
use emob_service::Actor;

/// The two types this module emits, named in full for the catalogue's check.
const SESSION: &EventType = &emob_events::session::CHANGED;
const POINT: &EventType = &emob_events::point::CHANGED;
use emob_service::journal::Journal;
use ocpp_kit::rpc::CallError;

use crate::journal::{Delivery, Event, Target};
use crate::{Csmsd, Key, lock};

/// The least time between two energy updates of one session.
pub const PACE: time::Duration = time::Duration::minutes(5);

impl<J: Journal> Csmsd<J> {
    /// Owe `data` as one `kind` event to `roamd` and every subscriber taking
    /// the type.
    fn announce<D: serde::Serialize>(
        &self,
        by: &Actor,
        kind: &'static EventType,
        id: String,
        partition: String,
        data: D,
    ) -> Result<(), CallError> {
        let encoded = self
            .emitter
            .event(
                id.clone(),
                kind,
                partition,
                &Cause::by(by),
                self.now(),
                data,
            )
            .map_err(|error| error.to_string())
            .and_then(|event| serde_json::to_string(&event).map_err(|error| error.to_string()));
        let body = match encoded {
            Ok(body) => body,
            Err(error) => {
                tracing::error!(%error, kind = kind.kind, "an update could not be encoded");
                return Ok(());
            }
        };
        let deliveries = std::iter::once(Target::Roamd)
            .chain(
                self.announcing
                    .iter()
                    .filter(|(_, takes)| takes.iter().any(|t| events::matches(t, kind.kind)))
                    .map(|(name, _)| Target::Subscriber(name.clone())),
            )
            .map(|to| Delivery {
                id: id.clone(),
                to,
                kind: kind.kind.to_owned(),
                body: body.clone(),
            })
            .collect();
        self.record(by, Event::Announced { deliveries })
    }

    /// Announce `station`'s point status when it differs from the last one
    /// announced: after a connector report, and when the station comes or
    /// goes.
    pub(crate) fn point_changed(&self, by: &Actor, station: &str) -> Result<(), CallError> {
        let Some(registered) = self.registered(station) else {
            return Ok(());
        };
        let now = self.now();
        let status = lock(&self.folded)
            .state()
            .stations
            .get(station)
            .and_then(|known| known.public_status(now).0)
            .and_then(|seen| PointStatus::from_ocpp(&seen.status))
            .unwrap_or(PointStatus::Unknown)
            .as_profile_str();
        let mut statuses = lock(&self.statuses);
        if statuses.get(station).is_some_and(|said| said == status) {
            return Ok(());
        }
        statuses.insert(station.to_owned(), status.to_owned());
        drop(statuses);
        self.announce(
            by,
            POINT,
            format!("point/{}/{}", registered.evse, now.unix_timestamp_nanos()),
            format!("point/{}", registered.evse),
            point::Changed {
                station: station.to_owned(),
                evse: registered.evse,
                status: status.to_owned(),
                at: now,
            },
        )
    }

    /// Announce a partner card's session after the station said something
    /// about it: its start, energy at most every [`PACE`], its end.
    pub(crate) fn session_changed(
        &self,
        by: &Actor,
        key: &Key,
        ended: bool,
    ) -> Result<(), CallError> {
        let Some(provider) = &self.provider else {
            return Ok(());
        };
        let (answer, open) = {
            let folded = lock(&self.folded);
            let state = folded.state();
            (
                state.authorized.get(key).cloned(),
                state.inflight.get(key).cloned(),
            )
        };
        let (Some(answer), Some(open)) = (answer, open) else {
            return Ok(());
        };
        let Some(card) = answer.token.filter(|card| &card.issuer != provider) else {
            return Ok(());
        };
        let now = self.now();
        let first = {
            let paced = lock(&self.paced);
            let first = !paced.contains_key(key);
            let due = paced.get(key).is_none_or(|last| now - *last >= PACE);
            if !(first || ended || due) {
                return Ok(());
            }
            first
        };
        let assembled = open.transaction.assemble(Direction::Import).ok();
        let total = assembled
            .as_ref()
            .and_then(|a| a.session.total(Direction::Import))
            .map(emob_core::Energy::kwh);
        // Energy the signed readings do not yet state — none so far, or a
        // register that went backwards — is not an update: the start is
        // announced at zero, and the record stays the account of the energy.
        let unbillable = ended && total.is_none();
        let Some(kwh) = total.or((first || ended).then_some(rust_decimal::Decimal::ZERO)) else {
            return Ok(());
        };
        {
            let mut paced = lock(&self.paced);
            if ended {
                paced.remove(key);
            } else {
                paced.insert(key.clone(), now);
            }
        }
        let started_at = assembled.as_ref().map_or_else(
            || open.transaction.events.first().map_or(now, |e| e.at),
            |a| a.session.started_at,
        );
        let station = self.registered(&key.0);
        // No tariff in force, no price: the record will be refused, and a
        // session announced in a guessed currency would say otherwise.
        let Some(currency) = station
            .as_ref()
            .and_then(|s| self.tariffs.get(&s.tariff))
            .and_then(|history| history.in_force_at(started_at))
            .map(|tariff| tariff.currency.to_string())
        else {
            return Ok(());
        };
        let Some(station) = station else {
            return Ok(());
        };
        let record = crate::record_id(&key.0, &key.1);
        self.announce(
            by,
            SESSION,
            format!("session/{record}/{}", now.unix_timestamp_nanos()),
            format!("session/{record}"),
            session::Changed {
                session: key.1.clone(),
                station: key.0.clone(),
                location: station.location.id.clone(),
                evse: station.evse,
                card: session::Card {
                    issuer: card.issuer,
                    uid: card.uid,
                    token_type: serde_json::to_value(card.token_type)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_owned))
                        .unwrap_or_default(),
                    contract_id: card.contract_id.to_string(),
                },
                authorization_reference: answer.authorization_reference,
                state: match (ended, unbillable) {
                    (true, true) => session::State::Invalid,
                    (true, false) => session::State::Completed,
                    (false, _) => session::State::Active,
                },
                started_at,
                ended_at: ended.then(|| open.transaction.events.last().map_or(now, |e| e.at)),
                kwh,
                currency,
                at: now,
            },
        )
    }
}
