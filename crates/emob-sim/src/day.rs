//! A reference day: a fleet, its sessions, and what the chain made of them.
//!
//! [`DayOutcome::reconciles`] is the check of a run: every kilowatt-hour a
//! meter moved either reached a settled record or was refused with a reason.
//! "No errors" would also hold for a run that threw sessions away.

use emob_cdr::{Acceptance, Cdr, CdrBuilder, CdrLedger, EvidenceRef};
use emob_core::{Currency, Direction, Energy, EvseId, PartyId, SessionId};
use emob_eichrecht::{Evidence, KeyRegistry};
use emob_ocpp::Transaction;
use emob_session::Authorization;
use emob_tariff::{
    Dimension, PriceComponent, Restrictions, Tariff, TariffElement, TariffKind, TaxIncluded,
    check_afir,
};
use rust_decimal::Decimal;

use crate::fault::{Fault, FaultPlan};
use crate::rng::Rng;
use crate::station::{SessionPlan, VirtualStation};

/// The operator every simulated post belongs to.
fn operator() -> PartyId {
    PartyId::new("DE", "SIM").expect("a valid party id")
}

/// The two tariff shapes of the fleet: energy only, and energy with the
/// occupancy fee `[AFIR Art. 5(4)]` permits from 50 kW.
///
/// A fee per minute prices a duration, so that half of the fleet runs into the
/// clock rules. It is `6.00` an hour, `0.10` a minute.
///
/// Both carry a night rate and so cross a tariff boundary. `22:00` and `06:00`
/// lie on the quarter-hour grid, so no period spans one; the subdivision of a
/// period is tested in `emob_tariff::rating`. The night element comes first,
/// because the unrestricted one shadows what is behind it.
fn tariff(prices_occupancy: bool) -> Tariff {
    let components = |energy_price: &str| {
        let mut components = vec![
            PriceComponent::new(
                Dimension::Energy,
                Decimal::from_str_exact(energy_price).unwrap(),
            )
            .with_vat(Decimal::from(19)),
        ];
        if prices_occupancy {
            components.push(
                PriceComponent::new(
                    Dimension::ParkingTime,
                    Decimal::from_str_exact("6.00").unwrap(),
                )
                .with_vat(Decimal::from(19)),
            );
        }
        components
    };

    Tariff {
        id: if prices_occupancy {
            "sim-ad-hoc-dc".parse().expect("a valid tariff id")
        } else {
            "sim-ad-hoc-ac".parse().expect("a valid tariff id")
        },
        currency: Currency::EUR,
        kind: TariffKind::AdHoc,
        time_zone: emob_core::TimeZone::new("Europe/Berlin").unwrap(),
        tax_included: TaxIncluded::Yes,
        elements: vec![
            TariffElement {
                components: components("0.39"),
                restrictions: Restrictions {
                    start_time: Some(time::macros::time!(22:00)),
                    end_time: Some(time::macros::time!(06:00)),
                    ..Restrictions::default()
                },
            },
            TariffElement::unrestricted(components("0.49")),
        ],
        min_price: None,
        max_price: None,
        valid_from: None,
        valid_until: None,
        feed_back: None,
    }
}

/// The tariff `Fault::UnlawfulTariff` swaps in: an occupancy fee and no price
/// per kWh. Lawful at a 22 kW post, unlawful at a 150 kW charger.
fn per_minute_only() -> Tariff {
    Tariff::simple(
        "sim-ad-hoc-minute".parse().expect("a valid tariff id"),
        Currency::EUR,
        TariffKind::AdHoc,
        emob_core::TimeZone::new("Europe/Berlin").unwrap(),
        vec![
            PriceComponent::new(
                Dimension::ParkingTime,
                Decimal::from_str_exact("6.00").unwrap(),
            )
            .with_vat(Decimal::from(19)),
        ],
    )
}

/// A day's worth of a simulated fleet.
#[derive(Debug, Clone)]
pub struct ReferenceDay {
    seed: u64,
    stations: u32,
    sessions_per_station: u32,
    day_start: time::OffsetDateTime,
    faults: FaultPlan,
}

impl ReferenceDay {
    /// Start describing a day.
    #[must_use]
    pub fn builder() -> ReferenceDayBuilder {
        ReferenceDayBuilder::default()
    }

    /// How many posts.
    #[must_use]
    pub const fn stations(&self) -> u32 {
        self.stations
    }

    /// How many sessions the day will attempt in total.
    #[must_use]
    pub const fn planned_sessions(&self) -> u32 {
        self.stations * self.sessions_per_station
    }

    /// Run the day through the chain an operator's backend runs: meter, signed
    /// OCMF, evidence, session, quarter-hour split, CDR, ledger.
    ///
    /// # Panics
    ///
    /// Never, for a day this builder can produce: identifiers are assembled
    /// from indices and the simulated series never runs backwards.
    #[must_use]
    pub fn run(&self) -> DayOutcome {
        let mut station_rng = Rng::stream(self.seed, "stations");
        let mut session_rng = Rng::stream(self.seed, "sessions");
        let mut fault_rng = Rng::stream(self.seed, "faults");

        let mut fleet: Vec<VirtualStation> = (0..self.stations)
            .map(|index| VirtualStation::new(index, &mut station_rng))
            .collect();

        // The registry a provisioning run would have written.
        // `Fault::UnregisteredStation` withholds an entry per session, so one
        // post can be reachable and then not.
        let mut registry = KeyRegistry::new();
        for station in &fleet {
            registry
                .insert(station.component(), station.registered_key())
                .expect("each virtual station is registered once, unbounded");
        }
        let empty_registry = KeyRegistry::new();

        let mut outcome = DayOutcome::default();

        for round in 0..self.sessions_per_station {
            for (index, station) in fleet.iter_mut().enumerate() {
                let faults = self.faults.draw(&mut fault_rng);
                let plan = SessionPlan::draw(self.day_start, &mut session_rng);
                let charged = station.charge(&plan, &faults);

                let moved = charged
                    .series
                    .total()
                    .expect("a simulated series never runs backwards");
                outcome.metered += moved;
                outcome.attempted += 1;

                let session_id: SessionId = format!("sim-{index:05}-{round:03}")
                    .parse()
                    .expect("a valid session id");
                let refusal = |reasons: Vec<String>| Refused {
                    evse_id: station.evse_id.clone(),
                    session_id: session_id.clone(),
                    energy: moved,
                    faults: faults.clone(),
                    reasons,
                };

                // The session is assembled from OCPP transaction events and the
                // signed values inside them, as in a CSMS; `emob-ocpp` has no
                // numeric meter value.
                let transaction = Transaction {
                    id: session_id.clone(),
                    evse_id: station.evse_id.clone(),
                    authorization: Authorization::ad_hoc(),
                    events: charged.events.clone(),
                };
                let assembled = match transaction.assemble(Direction::Import) {
                    Ok(assembled) => assembled,
                    Err(error) => {
                        outcome.refuse(refusal(vec![error.to_string()]));
                        continue;
                    }
                };
                let (session, records) = (assembled.session, assembled.records);

                // A `Record` borrows the bytes its signature covers, so the
                // owned records outlive the view.
                let borrowed: Vec<ocmf::Record<'_>> =
                    records.iter().filter_map(|r| r.record().ok()).collect();
                let evidence = Evidence::assemble(
                    &borrowed,
                    if faults.contains(&Fault::UnregisteredStation) {
                        &empty_registry
                    } else {
                        &registry
                    },
                    charged.started_at,
                );

                // Refused before it prices anything: `[AFIR Art. 5(4)]` judges
                // a tariff together with the point it is offered at.
                let offered = if faults.contains(&Fault::UnlawfulTariff) {
                    per_minute_only()
                } else {
                    tariff(station.prices_occupancy())
                };
                let conformance = check_afir(&offered, station.rated_power_kw);
                if !conformance.is_lawful() {
                    outcome.refuse(refusal(conformance.reasons().collect()));
                    continue;
                }

                let cdr = CdrBuilder::from_session(&session, Direction::Import).and_then(|b| {
                    b.key(
                        operator(),
                        format!("sim-{index:05}-{round:03}")
                            .parse()
                            .expect("a valid CDR id"),
                    )
                    .evidence(EvidenceRef::from_evidence(&evidence, "OCMF"))
                    .rated_with(&offered)
                    .build()
                });

                match cdr {
                    Ok(cdr) => outcome.offer(cdr, &refusal),
                    Err(error) => {
                        let mut reasons = vec![error.to_string()];
                        reasons.extend(evidence.reasons());
                        outcome.refuse(refusal(reasons));
                    }
                }
            }
        }

        outcome
    }
}

/// Describes a [`ReferenceDay`].
#[derive(Debug, Clone)]
pub struct ReferenceDayBuilder {
    seed: u64,
    stations: u32,
    sessions_per_station: u32,
    day_start: time::OffsetDateTime,
    faults: FaultPlan,
}

impl Default for ReferenceDayBuilder {
    fn default() -> Self {
        Self {
            seed: 0x00E4_0B15,
            stations: 100,
            sessions_per_station: 4,
            // A fixed day: a run that reads a clock cannot be replayed.
            day_start: time::macros::datetime!(2026-01-02 00:00 +1),
            faults: FaultPlan::none(),
        }
    }
}

impl ReferenceDayBuilder {
    /// The seed the whole day is a function of.
    #[must_use]
    pub const fn seed(mut self, seed: u64) -> Self {
        self.seed = seed;
        self
    }

    /// How many posts the fleet has.
    #[must_use]
    pub const fn stations(mut self, stations: u32) -> Self {
        self.stations = stations;
        self
    }

    /// How many sessions each post runs.
    #[must_use]
    pub const fn sessions_per_station(mut self, sessions: u32) -> Self {
        self.sessions_per_station = sessions;
        self
    }

    /// When the day begins.
    #[must_use]
    pub const fn day_start(mut self, at: time::OffsetDateTime) -> Self {
        self.day_start = at;
        self
    }

    /// Which faults to inject, and how often.
    #[must_use]
    pub fn faults(mut self, faults: FaultPlan) -> Self {
        self.faults = faults;
        self
    }

    /// Build it.
    #[must_use]
    pub fn build(self) -> ReferenceDay {
        ReferenceDay {
            seed: self.seed,
            stations: self.stations,
            sessions_per_station: self.sessions_per_station,
            day_start: self.day_start,
            faults: self.faults,
        }
    }
}

/// A session that did not reach a settled record, and why.
#[derive(Debug, Clone)]
pub struct Refused {
    /// Which post.
    pub evse_id: EvseId,
    /// Which session.
    pub session_id: SessionId,
    /// How much energy its meter moved, which nobody may bill.
    pub energy: Energy,
    /// What was injected.
    pub faults: Vec<Fault>,
    /// What the chain said, in the order it said it.
    pub reasons: Vec<String>,
}

/// What a day came to.
#[derive(Debug, Default)]
pub struct DayOutcome {
    /// The records that settled, in the order they were accepted.
    pub settled: Vec<Cdr>,
    /// The sessions that did not, each with its reasons.
    pub refused: Vec<Refused>,
    /// The ledger the settled records went into.
    pub ledger: CdrLedger,
    /// How many sessions were attempted.
    pub attempted: u32,
    /// Everything the meters moved, billable or not.
    pub metered: Energy,
    /// How many records the ledger already held when they were offered.
    ///
    /// Neither settled nor refused, because the first offer counted the energy.
    /// Zero for a reference day, which offers each session once.
    pub re_offered: u32,
    billed: Energy,
    unbilled: Energy,
}

impl DayOutcome {
    /// Offer a record to the ledger, and count what it answered.
    ///
    /// Only a record the ledger accepted is settled. A duplicate is neither
    /// settled nor refused: counting its energy again would break
    /// `billed + refused == metered`.
    fn offer(&mut self, cdr: Cdr, refusal: &dyn Fn(Vec<String>) -> Refused) {
        match self.ledger.accept(cdr.clone()) {
            Acceptance::Stored => self.settle(cdr),
            // Billed by the first offer, so not counted again.
            Acceptance::Duplicate => self.re_offered += 1,
            Acceptance::Conflict { difference } => self.refuse(refusal(vec![format!(
                "a different record is already settled under this key: {difference}"
            )])),
            // `Acceptance` is `#[non_exhaustive]`: an unknown answer is not
            // read as success.
            other => self.refuse(refusal(vec![format!(
                "the ledger answered {other:?}, which this build cannot interpret"
            )])),
        }
    }

    fn settle(&mut self, cdr: Cdr) {
        self.billed += cdr.total_energy;
        self.settled.push(cdr);
    }

    fn refuse(&mut self, refused: Refused) {
        self.unbilled += refused.energy;
        self.refused.push(refused);
    }

    /// The energy that reached a settled record.
    #[must_use]
    pub const fn billed(&self) -> Energy {
        self.billed
    }

    /// The energy a meter moved that no record billed. All of it belongs to a
    /// [`Refused`] that names its reasons.
    #[must_use]
    pub const fn unbilled(&self) -> Energy {
        self.unbilled
    }

    /// Whether `billed + unbilled == metered`, exactly.
    #[must_use]
    pub fn reconciles(&self) -> bool {
        self.billed + self.unbilled == self.metered
    }

    /// Whether every session reached one outcome or the other.
    #[must_use]
    pub fn every_session_is_accounted_for(&self) -> bool {
        let settled = u32::try_from(self.settled.len()).unwrap_or(u32::MAX);
        let refused = u32::try_from(self.refused.len()).unwrap_or(u32::MAX);
        settled + refused == self.attempted
    }

    /// Whether every refusal says why.
    #[must_use]
    pub fn every_refusal_has_a_reason(&self) -> bool {
        self.refused
            .iter()
            .all(|r| r.reasons.iter().any(|reason| !reason.trim().is_empty()))
    }

    /// Whether every settled record's own periods sum to its total.
    #[must_use]
    pub fn every_record_conserves(&self) -> bool {
        self.settled.iter().all(Cdr::conserves)
    }

    /// How many sessions each fault was injected into.
    #[must_use]
    pub fn faults_seen(&self) -> Vec<(Fault, usize)> {
        Fault::ALL
            .iter()
            .map(|fault| {
                (
                    *fault,
                    self.refused
                        .iter()
                        .filter(|r| r.faults.contains(fault))
                        .count(),
                )
            })
            .collect()
    }

    /// A one-line summary for a run log.
    #[must_use]
    pub fn summary(&self) -> String {
        format!(
            "{} sessions: {} settled ({}), {} refused ({}), metered {}",
            self.attempted,
            self.settled.len(),
            self.billed,
            self.refused.len(),
            self.unbilled,
            self.metered,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quiet_day_settles_everything() {
        let day = ReferenceDay::builder()
            .stations(20)
            .sessions_per_station(3)
            .build();
        let outcome = day.run();

        assert_eq!(outcome.attempted, 60);
        assert!(
            outcome.refused.is_empty(),
            "{:?}",
            outcome.refused.first().map(|r| &r.reasons)
        );
        assert_eq!(outcome.settled.len(), 60);
        assert!(outcome.reconciles());
        assert_eq!(outcome.billed(), outcome.metered);
        assert!(outcome.every_record_conserves());
    }

    #[test]
    fn a_day_is_a_function_of_its_seed() {
        let build = |seed: u64| {
            ReferenceDay::builder()
                .seed(seed)
                .stations(8)
                .sessions_per_station(2)
                .faults(FaultPlan::everything(crate::Rate::one_in(4)))
                .build()
                .run()
        };
        let one = build(7);
        let two = build(7);
        assert_eq!(one.summary(), two.summary());
        assert_eq!(one.billed(), two.billed());
        assert_ne!(one.summary(), build(8).summary());
    }

    #[test]
    fn a_faulty_day_still_accounts_for_every_kilowatt_hour() {
        let day = ReferenceDay::builder()
            .stations(25)
            .sessions_per_station(4)
            .faults(FaultPlan::everything(crate::Rate::one_in(6)))
            .build();
        let outcome = day.run();

        assert!(!outcome.refused.is_empty(), "the faults have to bite");
        assert!(!outcome.settled.is_empty(), "…and not bite everything");
        assert!(outcome.reconciles(), "{}", outcome.summary());
        assert!(outcome.every_session_is_accounted_for());
        assert!(outcome.every_refusal_has_a_reason());
        assert!(outcome.every_record_conserves());
    }

    #[test]
    fn the_ledger_holds_exactly_the_settled_records() {
        let outcome = ReferenceDay::builder()
            .stations(10)
            .sessions_per_station(3)
            .faults(FaultPlan::everything(crate::Rate::one_in(5)))
            .build()
            .run();

        assert_eq!(outcome.ledger.len(), outcome.settled.len());
        let ledger_energy: Energy = outcome.ledger.iter().map(|c| c.total_energy).sum();
        assert_eq!(ledger_energy, outcome.billed());
    }

    #[test]
    fn a_day_with_no_sessions_is_a_day_and_not_a_panic() {
        let outcome = ReferenceDay::builder()
            .stations(0)
            .sessions_per_station(0)
            .build()
            .run();
        assert_eq!(outcome.attempted, 0);
        assert!(outcome.reconciles());
        assert_eq!(outcome.metered, Energy::ZERO);
    }
}
