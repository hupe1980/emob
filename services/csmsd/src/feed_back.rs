//! Cars that feed energy back: what they fed back, who is paid for it, when they are asked to,
//! and what a month of it comes to.
//!
//! # Two records, never one difference
//!
//! A car that draws and feeds back moves two registers. What was fed back is a record of its
//! own, with [`Direction::Export`] and its own signed values. It is kept beside the ledger of
//! draws, so nothing that adds up draws can meet it.
//!
//! # Paid, or recorded with the reason
//!
//! A driver is paid where the point's site has an approved metering concept, the tariff shown
//! before the start states a price, and the driver has an agreement with this operator.
//! Everywhere else the energy is recorded with [`Unpaid`]. A discharge no meter signed is
//! [`Lost`]: recorded, and not paid `[MessEG §33]`.
//!
//! | Module | What it holds |
//! |---|---|
//! | [`plan`] | the schedule, the driver's limits and the order to the car |
//! | [`month`] | the grid operator's values and the month under `[MiSpeL]` |
//! | `receipt` | what the driver's receipt says of it |
//! | [`http`] | the routes of the desk and of a site's own system |

pub mod http;
pub mod month;
pub mod plan;
pub(crate) mod receipt;

use std::collections::BTreeMap;
use std::sync::Mutex;

use emob_cdr::{Cdr, CdrBuilder, EvidenceRef, FeedBackCredit};
use emob_core::{Direction, Energy, EvseId};
use emob_eichrecht::Evidence;
use emob_ocpp::Discharge;
use emob_ocpp::feed_back::Car;
use emob_service::estate::{Env, EstateError, FeedBackSite, Services};
use emob_service::journal::Journal;
use emob_service::{Actor, Token};
use ocpp_kit::types::Identity;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::journal::{Delivery, Event, Key, Open, State};
use crate::registry::ChargePoint;
use crate::{Csmsd, lock};

// ---------------------------------------------------------------- the facts

/// Why energy that was fed back and signed is not paid for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unpaid {
    /// The point is at no `[[feed_back]]` site: nobody declared that energy may
    /// be fed back here.
    NotDeclared,
    /// The site has no approved metering concept, so the energy has no lawful
    /// settlement.
    NoMeteringConcept,
    /// The tariff the driver was shown pays nothing.
    NoPrice,
    /// The driver has no agreement with this operator: an ad hoc charge or a
    /// partner's card.
    NoAgreement,
}

/// What became of the money.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Payment {
    /// Owed to the driver.
    Credited {
        /// How much, and by which tariff.
        credit: FeedBackCredit,
    },
    /// Recorded and shown.
    Unpaid {
        /// Why.
        why: Unpaid,
    },
}

/// A signed discharge.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Recorded {
    /// Which station.
    pub station: String,
    /// Which transaction.
    pub transaction: String,
    /// Where the station stood.
    pub location: Option<String>,
    /// The record: [`Direction::Export`], unpriced.
    pub cdr: Cdr,
    /// Who is paid what.
    pub payment: Payment,
    /// What it owes to other daemons.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deliveries: Vec<Delivery>,
    /// When.
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

/// A discharge no signed value supports.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Lost {
    /// Which station.
    pub station: String,
    /// Which transaction.
    pub transaction: String,
    /// Where the station stood.
    pub location: Option<String>,
    /// The point.
    pub evse: EvseId,
    /// The energy the protocol reported, when only it did.
    pub reported: Option<Energy>,
    /// What is wrong with the signed values.
    pub reasons: Vec<String>,
    /// When the session began.
    #[serde(with = "time::serde::rfc3339")]
    pub from: OffsetDateTime,
    /// When it ended.
    #[serde(with = "time::serde::rfc3339")]
    pub until: OffsetDateTime,
    /// When.
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

/// One fact about feeding back.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "entry", rename_all = "snake_case")]
pub enum Entry {
    /// A car fed back, and a meter signed it.
    Recorded(Box<Recorded>),
    /// A car fed back, and no signed value supports it.
    Lost(Lost),
    /// What the car of an open transaction said about itself.
    Car {
        /// Which station.
        station: String,
        /// Which transaction.
        transaction: String,
        /// The car's words.
        car: Car,
    },
    /// A site's plan was set, or taken back with no windows left.
    Planned {
        /// The site.
        site: String,
        /// The plan.
        plan: plan::Plan,
    },
    /// The grid operator's quarter-hour values of a month were taken in.
    Grid(Box<month::Grid>),
    /// A month was settled.
    Settled(Box<month::Settled>),
}

impl Entry {
    /// What it owes to other daemons.
    pub(crate) fn deliveries(self) -> Vec<Delivery> {
        match self {
            Self::Recorded(recorded) => recorded.deliveries,
            _ => Vec::new(),
        }
    }
}

// ---------------------------------------------------------------- the fold

/// The feed-back part of the state.
#[derive(Debug, Clone, Default)]
pub struct FeedBack {
    /// The signed discharges, by transaction.
    pub records: BTreeMap<Key, Recorded>,
    /// …and the transaction of each record.
    of_record: BTreeMap<String, Key>,
    /// The discharges nobody signed.
    pub lost: BTreeMap<Key, Lost>,
    /// The cars of the open transactions.
    pub(crate) cars: BTreeMap<Key, Car>,
    pub(crate) plans: BTreeMap<String, plan::Plan>,
    pub(crate) grids: BTreeMap<(String, month::Ym), month::Grid>,
    /// Every settlement of a month, the last one last.
    pub(crate) months: BTreeMap<(String, month::Ym), Vec<month::Settled>>,
}

impl FeedBack {
    pub(crate) fn hear(&mut self, event: &Event) {
        match event {
            Event::FeedBack { entry } => self.apply(entry.as_ref().clone()),
            Event::Settled {
                station,
                transaction,
                ..
            } => {
                self.cars.remove(&(station.clone(), transaction.clone()));
            }
            Event::Noted {
                closes: Some(key), ..
            } => {
                self.cars.remove(key);
            }
            _ => {}
        }
    }

    fn apply(&mut self, entry: Entry) {
        match entry {
            Entry::Recorded(mut recorded) => {
                // The outbox holds them from here on.
                recorded.deliveries = Vec::new();
                let key = (recorded.station.clone(), recorded.transaction.clone());
                self.of_record
                    .insert(recorded.cdr.key.to_string(), key.clone());
                self.records.entry(key).or_insert(*recorded);
            }
            Entry::Lost(lost) => {
                let key = (lost.station.clone(), lost.transaction.clone());
                self.lost.entry(key).or_insert(lost);
            }
            Entry::Car {
                station,
                transaction,
                car,
            } => {
                self.cars.insert((station, transaction), car);
            }
            Entry::Planned { site, plan } => {
                self.plans.insert(site, plan);
            }
            Entry::Grid(grid) => {
                self.grids.insert((grid.site.clone(), grid.month), *grid);
            }
            Entry::Settled(settled) => self
                .months
                .entry((settled.site.clone(), settled.month))
                .or_default()
                .push(*settled),
        }
    }

    /// The transaction the discharge record `cdr` belongs to.
    pub(crate) fn of_record(&self, cdr: &str) -> Option<&Key> {
        self.of_record.get(cdr)
    }

    /// Whether this transaction's discharge is already on file: a settlement the
    /// station retries files it once.
    fn knows(&self, key: &Key) -> bool {
        self.records.contains_key(key) || self.lost.contains_key(key)
    }
}

// --------------------------------------------------------------- the estate

/// A feed-back site, and the token of its own system.
#[derive(Debug)]
struct SiteOf {
    site: FeedBackSite,
    token: Option<Token>,
}

/// The feed-back sites this CSMS steers and settles.
#[derive(Debug, Default)]
pub struct Sites {
    sites: Vec<SiteOf>,
    /// The state of charge each open transaction last reported, and when.
    soc: Mutex<BTreeMap<Key, (u8, OffsetDateTime)>>,
    /// The orders that are out.
    orders: Mutex<BTreeMap<Key, plan::Out>>,
    /// Why a car is not feeding back now.
    held: Mutex<BTreeMap<Key, plan::Held>>,
    /// Something an order depends on has changed.
    changed: tokio::sync::Notify,
}

impl Sites {
    /// The estate's sites, each with its own token where it names one.
    ///
    /// # Errors
    ///
    /// [`EstateError`] naming `feed_back[index].plan_token_env` for a token that
    /// is not set, that another site has, or that is the estate's service token.
    pub fn of(
        sites: Vec<FeedBackSite>,
        services: &Services,
        env: &Env,
    ) -> Result<Self, EstateError> {
        let service = emob_service::estate::service_credential(services, env)?;
        let mut held: Vec<SiteOf> = Vec::new();
        for (index, site) in sites.into_iter().enumerate() {
            let token = match &site.spec.plan_token_env {
                None => None,
                Some(variable) => {
                    let key = format!("feed_back[{index}].plan_token_env");
                    let secret = variable.resolve_in(&key, env)?;
                    let token = Token::new(secret.expose());
                    if token.verify(service.expose())
                        || held
                            .iter()
                            .any(|other| other.token.as_ref() == Some(&token))
                    {
                        return Err(EstateError::Invalid {
                            key,
                            reason: format!(
                                "{} holds a token something else in this estate has: a site's token sets its own plan alone",
                                variable.variable()
                            ),
                        });
                    }
                    Some(token)
                }
            };
            held.push(SiteOf { site, token });
        }
        Ok(Self {
            sites: held,
            ..Self::default()
        })
    }

    /// Every site.
    pub fn all(&self) -> impl Iterator<Item = &FeedBackSite> {
        self.sites.iter().map(|held| &held.site)
    }

    /// The site `id`.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&FeedBackSite> {
        self.all().find(|site| site.spec.id == id)
    }

    /// The site a station feeds back at.
    #[must_use]
    pub fn at(&self, identity: &str) -> Option<&FeedBackSite> {
        self.all().find(|site| site.holds(identity))
    }

    fn admitted(&self, id: &str, offered: &str) -> Option<&FeedBackSite> {
        self.sites
            .iter()
            .find(|held| {
                held.site.spec.id == id
                    && held
                        .token
                        .as_ref()
                        .is_some_and(|token| token.verify(offered))
            })
            .map(|held| &held.site)
    }
}

// ----------------------------------------------------------- the settlement

impl<J: Journal> Csmsd<J> {
    /// The sites where cars may feed back.
    #[must_use]
    pub fn feeding_back(mut self, sites: Sites) -> Self {
        self.feed_back = sites;
        self
    }

    /// Whether a driver is paid for feeding back at this station today.
    #[must_use]
    pub fn pays_feed_back(&self, identity: &str) -> bool {
        self.feed_back
            .at(identity)
            .is_some_and(|site| site.approved(emob_thg::german_day(self.now())).is_some())
    }

    /// What a closing transaction fed back, as the fact to record before the
    /// draw's own. Nothing where the car only drew.
    pub(crate) fn fed_back(
        &self,
        identity: &Identity,
        key: &Key,
        point: &ChargePoint,
        open: &Open,
    ) -> Option<Event> {
        let discharge = open.transaction.discharge();
        if matches!(discharge, Ok(Discharge::None))
            || self.with_state(|state| state.closed_refused(key) || state.feed_back.knows(key))
        {
            return None;
        }
        let at = self.now();
        let location = open
            .station
            .as_deref()
            .map(|station| station.location.id.clone());
        let instants = || open.transaction.events.iter().map(|event| event.at);
        let lost = |reported: Option<Energy>, reasons: Vec<String>| {
            tracing::warn!(station = %key.0, transaction = %key.1, ?reasons, "energy fed back without a signed value");
            Entry::Lost(Lost {
                station: key.0.clone(),
                transaction: key.1.clone(),
                location: location.clone(),
                evse: point.evse_id.clone(),
                reported,
                reasons,
                from: instants().min().unwrap_or(at),
                until: instants().max().unwrap_or(at),
                at,
            })
        };
        let entry = match discharge {
            Ok(Discharge::None) => return None,
            Ok(Discharge::Unsigned(energy)) => lost(
                Some(energy),
                vec!["the station reported energy fed back, and the meter signed none".to_owned()],
            ),
            Err(error) => lost(None, vec![error.to_string()]),
            Ok(Discharge::Signed(assembled)) => {
                let records: Vec<ocmf::Record<'_>> = assembled
                    .records
                    .iter()
                    .filter_map(|record| record.record().ok())
                    .collect();
                let evidence = Evidence::assemble_for(
                    &records,
                    &self.registry,
                    assembled.session.started_at,
                    Direction::Export,
                );
                let id = crate::record_id(identity.as_str(), &format!("{}-V2G", key.1));
                let cdr = id
                    .parse()
                    .map_err(|_| "the transaction has no id a record could carry".to_owned())
                    .and_then(|id| {
                        CdrBuilder::from_session(&assembled.session, Direction::Export)
                            .and_then(|builder| {
                                builder
                                    .key(self.party.clone(), id)
                                    .evidence(EvidenceRef::from_evidence(&evidence, "OCMF"))
                                    .build()
                            })
                            .map_err(|error| error.to_string())
                    });
                match cdr {
                    Ok(cdr) => {
                        let signed = assembled
                            .records
                            .iter()
                            .map(|record| record.as_str().to_owned())
                            .collect();
                        match self.recorded(key, point, open, cdr, signed) {
                            Ok(recorded) => Entry::Recorded(Box::new(recorded)),
                            Err(reason) => lost(None, vec![reason]),
                        }
                    }
                    Err(error) => {
                        let mut reasons = vec![error];
                        reasons.extend(evidence.reasons());
                        lost(None, reasons)
                    }
                }
            }
        };
        Some(Event::FeedBack {
            entry: Box::new(entry),
        })
    }

    /// Who is paid what for `cdr`.
    fn paid_for(
        &self,
        key: &Key,
        point: &ChargePoint,
        cdr: &Cdr,
        has_agreement: bool,
    ) -> Result<Payment, String> {
        let unpaid = |why| Ok(Payment::Unpaid { why });
        let Some(site) = self.feed_back.at(&key.0) else {
            return unpaid(Unpaid::NotDeclared);
        };
        if site
            .approved(emob_thg::german_day(cdr.started_at))
            .is_none()
        {
            return unpaid(Unpaid::NoMeteringConcept);
        }
        let Some(tariff) = point.tariff.in_force_at(cdr.started_at) else {
            return unpaid(Unpaid::NoPrice);
        };
        match FeedBackCredit::of(cdr, tariff).map_err(|error| error.to_string())? {
            None => unpaid(Unpaid::NoPrice),
            Some(_) if !has_agreement => unpaid(Unpaid::NoAgreement),
            Some(credit) => Ok(Payment::Credited { credit }),
        }
    }

    fn recorded(
        &self,
        key: &Key,
        point: &ChargePoint,
        open: &Open,
        cdr: Cdr,
        signed: Vec<String>,
    ) -> Result<Recorded, String> {
        let payer = self.payer_for(key);
        let has_agreement = payer.as_ref().is_some_and(|(_, retail)| retail.is_some());
        let payment = self.paid_for(key, point, &cdr, has_agreement)?;
        let deliveries = match (&payer, &payment) {
            (Some((token, retail)), Payment::Credited { credit }) => self
                .issue(
                    crate::CdrDelivery {
                        cdr: &cdr,
                        token,
                        retail: None,
                        feed_back: Some(credit),
                        signed,
                        station: &key.0,
                        point: open.station.as_deref().map(crate::CdrPoint::of),
                    },
                    retail.as_ref(),
                )
                .map_err(|error| format!("could not encode the record for delivery: {error}"))?,
            _ => Vec::new(),
        };
        Ok(Recorded {
            station: key.0.clone(),
            transaction: key.1.clone(),
            location: open
                .station
                .as_deref()
                .map(|station| station.location.id.clone()),
            cdr,
            payment,
            deliveries,
            at: self.now(),
        })
    }

    /// Decide one entry on the state it is about and journal it, in one step.
    fn feed_back_entry<T, E: From<Unrecorded>>(
        &self,
        by: &Actor,
        decide: impl FnOnce(&State) -> Result<(Entry, T), E>,
    ) -> Result<T, E> {
        let mut folded = lock(&self.folded);
        let (entry, answer) = decide(folded.state())?;
        folded
            .record(
                by,
                Event::FeedBack {
                    entry: Box::new(entry),
                },
            )
            .map_err(|error| {
                tracing::error!(%error, "the journal refused a fact about feeding back");
                E::from(Unrecorded)
            })?;
        Ok(answer)
    }
}

/// The journal took no fact: nothing was decided.
#[derive(Debug, Clone, Copy)]
pub struct Unrecorded;
