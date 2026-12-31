//! What a set of signed records proves together, and which quantity each failure takes
//! away.
//!
//! [`ocmf::session`] answers whether the records are a whole, unaltered sequence from one
//! meter `[OCMF §Signing and Verification Process]`. This module answers what a fault
//! costs.
//!
//! OCMF states three things separately, and so does this module: energy and time have
//! their own `EF` flags `[OCMF Tab. 7]`, the clock its own status `[OCMF Tab. 19]`, the
//! user assignment its own level `[OCMF Tab. 11]`. A session on an unsynchronised clock
//! has billable energy and no billable duration.
//!
//! [`ChainFinding::disqualifies`] maps every finding to what it takes. A sequence finding
//! it does not know takes both, so a new `ocmf` release can never widen what is billed.
//!
//! # Rules added to the sequence rules
//!
//! One row per [`ChainFinding`] variant other than [`ChainFinding::Sequence`]:
//!
//! | Rule | Source | Disqualifies |
//! |---|---|---|
//! | The billed register is not one `[OCMF Tab. 25]` reserved and never defined | `[OCMF Tab. 25]` | energy |
//! | The reading is in an energy unit | `[OCMF Tab. 7, RU]` | energy |
//! | Both ends of the subtraction are in the same unit | `[OCMF Tab. 7, RU]` | energy |
//! | Only one direction moved | `[OCMF Tab. 25]` | energy |
//! | Cable-loss compensation is reported against an accumulation register | `[OCMF Tab. 7, CL]` | both |
//! | It is reset at `TX=B`, so the session's own loss is `CL_end` | `[OCMF Tab. 7, CL]` | both |
//! | The identification level does not change mid-session | `[OCMF Tab. 11]` | both |
//! | Every `EF` character is known | `[OCMF Tab. 7, EF]` | both |
//! | There is a usable pair of readings on one register | `[OCMF Tab. 7]` | energy |

use emob_core::{Direction, Energy, IdentificationStrength};
use ocmf::obis::Register;
use ocmf::session::{self, Finding, SessionReport};
use ocmf::{IdentificationLevel, ObisCode, Record, TransactionMarker};
use rust_decimal::Decimal;

/// Which quantity a finding takes away.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum Disqualifies {
    /// The energy may not be billed; the duration may still be.
    Energy,
    /// The duration may not be billed; the energy may still be.
    Duration,
    /// Neither may be billed.
    Both,
}

impl Disqualifies {
    /// Whether this takes the energy away.
    #[must_use]
    pub const fn energy(self) -> bool {
        matches!(self, Self::Energy | Self::Both)
    }

    /// Whether this takes the duration away.
    #[must_use]
    pub const fn duration(self) -> bool {
        matches!(self, Self::Duration | Self::Both)
    }
}

/// Something that stands between a set of records and an invoice.
///
/// [`Self::Sequence`] wraps what `ocmf::session` found about the records; every other
/// variant is a rule of this crate about what may be billed.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ChainFinding {
    /// A rule about the sequence itself `[OCMF §Signing and Verification
    /// Process]`, from [`ocmf::session`].
    Sequence(Finding),

    /// The billed register is one `[OCMF Tab. 25]` reserved and never defined, so its
    /// value has no stated meaning.
    ReservedRegister {
        /// The register, as written.
        register: String,
    },

    /// The reading is not in an energy unit `[OCMF Tab. 7, RU]`. `mOhm` and `uOhm` are
    /// lawful `RU` values: a meter reporting cable resistance.
    NotAnEnergyUnit {
        /// The unit, as written.
        unit: String,
    },

    /// The two ends of the subtraction are counted in different units
    /// `[OCMF Tab. 7, RU]`.
    ///
    /// `RU` carries forward only within a record, so a station can open in `kWh` and
    /// close in `Wh`. Refused rather than converted: a conforming meter does not change
    /// its unit during a transaction, and the customer could not reproduce the value
    /// `[MessEG §33]`. Raised once per register.
    UnitChanged {
        /// The register it was measured on, canonically spelled.
        register: String,
        /// The unit the chain opened in, as written.
        expected: String,
        /// The unit that turned up, as written.
        found: String,
    },

    /// The chain measured energy in both directions, and only one of them can be the
    /// session `[OCMF Tab. 25]`.
    ///
    /// Raised only where the other direction's register moved: a bidirectional charger
    /// doing an ordinary import reports a `C` register that stood still. Ask
    /// [`validate_for`] for one direction of a session that did both.
    MixedDirections {
        /// The register the chain would otherwise have billed.
        billed: String,
        /// The register measuring the other direction.
        also: String,
        /// What that other register moved by, as written.
        moved: String,
    },

    /// Cable-loss compensation was reported against a register that does not accumulate
    /// `[OCMF Tab. 7, CL]`, so it cannot be traced to an energy value.
    LossOnNonAccumulationRegister {
        /// The register it was reported against.
        register: String,
    },

    /// The transaction opens with cumulated cable loss already on the meter. `CL` has to
    /// be reset at `TX=B`, so neither reading can be trusted.
    LossNotResetAtBegin {
        /// What the opening record already carried.
        cumulated: String,
    },

    /// The identification level changed mid-session `[OCMF Tab. 11]`, so the records
    /// cannot all be about the same authorisation.
    IdentificationChanged {
        /// The level the chain started with, as written.
        expected: String,
        /// The level that turned up.
        found: String,
    },

    /// A record carries an `EF` character this build does not know `[OCMF Tab. 7, EF]`.
    /// It might disqualify either quantity, so it takes both.
    UnknownErrorFlag {
        /// The flags, as written.
        flags: String,
    },

    /// No usable pair of energy readings on one register.
    NoBillableEnergy,
}

impl ChainFinding {
    /// What this finding takes away. An unclassified `ocmf::session::Finding` takes both.
    #[must_use]
    pub fn disqualifies(&self) -> Disqualifies {
        match self {
            Self::Sequence(finding) => sequence_disqualifies(finding),

            // The register and its unit say nothing about the clock.
            Self::ReservedRegister { .. }
            | Self::NotAnEnergyUnit { .. }
            | Self::UnitChanged { .. }
            | Self::MixedDirections { .. }
            | Self::NoBillableEnergy => Disqualifies::Energy,

            // A compensation that cannot be traced, a session that cannot be attributed,
            // and a flag that might mean either.
            Self::LossOnNonAccumulationRegister { .. }
            | Self::LossNotResetAtBegin { .. }
            | Self::IdentificationChanged { .. }
            | Self::UnknownErrorFlag { .. } => Disqualifies::Both,
        }
    }
}

/// What a sequence finding takes away.
///
/// `Finding` is `#[non_exhaustive]`: the narrow answers below are all that is not fatal,
/// and everything else takes both quantities.
fn sequence_disqualifies(finding: &Finding) -> Disqualifies {
    match finding {
        // `EF` names its quantities separately: a record flagging `E` has a good clock,
        // one flagging `t` a good register.
        Finding::ErrorFlagged { flags, .. } => {
            match (flags.contains('E'), flags.contains('t')) {
                (true, false) => Disqualifies::Energy,
                (false, true) => Disqualifies::Duration,
                // Both flags, or a flag string this mapping cannot read — which
                // `ChainFinding::UnknownErrorFlag` reports separately and which
                // must not be allowed to fall through to a narrower answer.
                _ => Disqualifies::Both,
            }
        }

        // The clock, and nothing but the clock.
        Finding::ClockNotSynchronised { .. } => Disqualifies::Duration,

        // The register, and nothing but the register.
        Finding::MeterWentBackwards { .. }
        | Finding::RegisterEndWithoutBegin { .. }
        | Finding::UnitChanged { .. } => Disqualifies::Energy,

        // A hole in the sequence, a meter that was not working, a failed assignment, an
        // exception mid-charge, and any finding a later `ocmf` adds. Keep this the
        // fallback, so an unknown fault bills nothing.
        _ => Disqualifies::Both,
    }
}

impl core::fmt::Display for ChainFinding {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Sequence(finding) => write!(f, "{finding}"),
            Self::ReservedRegister { register } => write!(
                f,
                "the billed register is {register}, which [OCMF Tab. 25] reserves for future use: the specification has claimed the code and not said what it measures"
            ),
            Self::NotAnEnergyUnit { unit } => {
                write!(f, "the reading is not in an energy unit: {unit}")
            }
            Self::UnitChanged {
                register,
                expected,
                found,
            } => write!(
                f,
                "the readings on {register} are counted in more than one unit: {expected} then {found}. RU carries forward only within a record [OCMF Tab. 7], so the difference between the two ends is not a quantity"
            ),
            Self::MixedDirections {
                billed,
                also,
                moved,
            } => write!(
                f,
                "the chain measured energy in both directions — {billed} and {also}, which moved by {moved} — and only one of them is this session [OCMF Tab. 25]. Import and export never net, so which register is billed is a question a caller has to answer rather than one this crate answers by taking the first"
            ),
            Self::LossOnNonAccumulationRegister { register } => write!(
                f,
                "cable-loss compensation is reported against {register}, which is not an accumulation register"
            ),
            Self::LossNotResetAtBegin { cumulated } => write!(
                f,
                "the transaction opens with {cumulated} of cumulated cable loss already on the meter; CL must be reset at TX=B"
            ),
            Self::IdentificationChanged { expected, found } => write!(
                f,
                "the identification level changed mid-session: {expected} then {found}"
            ),
            Self::UnknownErrorFlag { flags } => write!(
                f,
                "a record carries error flags this build does not know: {flags:?}"
            ),
            Self::NoBillableEnergy => write!(f, "no usable pair of energy readings"),
        }
    }
}

/// One transaction marker a signed reading carried, and when.
///
/// Of the markers in `[OCMF Tab. 7, TX]`, `S` ("Suspended = Transaction active, but
/// currently not charging") and `T` (a tariff change) state facts about the session. `S`
/// is signed evidence for the occupancy fee of `[AFIR Art. 5(4)]`; OCPP's `chargingState`
/// is only the operator's own statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SignedMarker {
    /// The pagination counter of the record that carried it.
    pub pagination: u64,
    /// When the reading was taken.
    #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
    pub at: time::OffsetDateTime,
    /// Which marker. Serialised as the letter `[OCMF Tab. 7]` defines, not as a variant
    /// name.
    #[cfg_attr(feature = "serde", serde(with = "marker_letter"))]
    pub marker: TransactionMarker,
}

/// `TransactionMarker` on the wire, as its `[OCMF Tab. 7]` letter.
#[cfg(feature = "serde")]
mod marker_letter {
    use ocmf::TransactionMarker;
    use serde::{Deserializer, Serializer};

    #[allow(
        clippy::trivially_copy_pass_by_ref,
        reason = "serde's `with` contract passes the field by reference"
    )]
    pub(super) fn serialize<S: Serializer>(
        marker: &TransactionMarker,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_char(marker.letter())
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<TransactionMarker, D::Error> {
        let text = <std::borrow::Cow<'_, str> as serde::Deserialize>::deserialize(deserializer)?;
        Ok(TransactionMarker::parse(&text))
    }
}

/// What a chain of records adds up to.
#[derive(Debug, Clone, PartialEq)]
pub struct ChainReport {
    /// Everything standing between these records and an invoice.
    pub findings: Vec<ChainFinding>,
    /// The energy the session may be billed for. `None` whenever any finding disqualifies
    /// the energy.
    pub billable_energy: Option<Energy>,
    /// The duration the session may be billed for. `None` whenever any finding
    /// disqualifies the duration, such as an unsynchronised clock.
    pub billable_duration: Option<time::Duration>,
    /// How strongly the signed records say the user was identified: the weakest level any
    /// record asserted. `None` when no record carries a user assignment.
    pub identification: Option<IdentificationStrength>,
    /// Which way the energy this chain measured was flowing, when its register says so
    /// `[OCMF Tab. 25]`. `None` when it does not, which does not mean import.
    pub direction: Option<Direction>,
    /// The cable loss compensated out of this session's register, when the meter reported
    /// it `[OCMF Tab. 7, CL]`.
    ///
    /// Already inside `RV`: do not subtract it. Computed as `CL_end − CL_begin`, and
    /// converted from the register's unit.
    pub compensated_loss: Option<Energy>,
    /// The OBIS register the energy was taken from, canonically spelled.
    pub register: Option<String>,
    /// The signing component the chain belongs to.
    pub signing_component: Option<String>,
    /// Every transaction marker the readings carried, in the order they were signed
    /// `[OCMF Tab. 7, TX]`. See [`Self::suspended_intervals`].
    pub timeline: Vec<SignedMarker>,
    /// When the session began.
    pub started_at: Option<time::OffsetDateTime>,
    /// When it ended.
    pub ended_at: Option<time::OffsetDateTime>,
}

impl ChainReport {
    /// Whether the session's energy may be billed.
    #[must_use]
    pub const fn is_billable(&self) -> bool {
        self.billable_energy.is_some()
    }

    /// Whether a time-priced tariff may be applied to this session.
    #[must_use]
    pub const fn is_billable_for_time(&self) -> bool {
        self.billable_duration.is_some()
    }

    /// The findings that take a given quantity away.
    pub fn disqualifying(&self, what: Disqualifies) -> impl Iterator<Item = &ChainFinding> {
        self.findings.iter().filter(move |f| match what {
            Disqualifies::Energy => f.disqualifies().energy(),
            Disqualifies::Duration => f.disqualifies().duration(),
            Disqualifies::Both => f.disqualifies() == Disqualifies::Both,
        })
    }

    /// The intervals the signed records say the transaction was active and not charging
    /// `[OCMF Tab. 7, TX]`.
    ///
    /// An `S` marker opens one and the next reading with any other marker closes it. `TX`
    /// carries forward, so a reading without a marker is still suspended.
    ///
    /// Evidence for an occupancy fee `[AFIR Art. 5(4)]`, not a precondition: the marker
    /// is optional and most stations never send it.
    #[must_use]
    pub fn suspended_intervals(&self) -> Vec<(time::OffsetDateTime, time::OffsetDateTime)> {
        let mut intervals = Vec::new();
        let mut opened: Option<time::OffsetDateTime> = None;
        for entry in &self.timeline {
            match (opened, entry.marker) {
                // Already suspended and still suspended: one interval, not two.
                (Some(_), TransactionMarker::Suspended) => {}
                (None, TransactionMarker::Suspended) => opened = Some(entry.at),
                (Some(from), _) => {
                    if entry.at > from {
                        intervals.push((from, entry.at));
                    }
                    opened = None;
                }
                (None, _) => {}
            }
        }
        // A chain whose last marker is `S` has no closing reading, so the
        // session end closes it — and a chain with neither closes nothing
        // rather than inventing an end.
        if let (Some(from), Some(to)) = (opened, self.ended_at)
            && to > from
        {
            intervals.push((from, to));
        }
        intervals
    }

    /// The instants the signed records mark a tariff change at `[OCMF Tab. 7, TX]`.
    ///
    /// A tariff change has to land on a settlement boundary `[PTB-A 50.7 §3.1.7.2]`;
    /// compare these with the price versions.
    #[must_use]
    pub fn tariff_change_instants(&self) -> Vec<time::OffsetDateTime> {
        self.timeline
            .iter()
            .filter(|entry| entry.marker == TransactionMarker::TariffChange)
            .map(|entry| entry.at)
            .collect()
    }

    /// One line per finding, for an operator queue.
    pub fn reasons(&self) -> impl Iterator<Item = String> + '_ {
        self.findings.iter().map(ToString::to_string)
    }
}

/// Validate a chain of parsed records, in the order they were produced.
///
/// Signatures are not checked here, because that needs the key registry;
/// [`crate::Evidence`] does both.
///
/// ```
/// use emob_eichrecht::chain;
/// # let begin_raw = r#"OCMF|{"FV":"1.0","PG":"T1","MS":"M1","RD":[{"TM":"2026-01-02T10:00:00,000+0100 S","TX":"B","RV":10.0,"RI":"01-00:B2.08.00*FF","RU":"kWh","ST":"G"}]}|{"SD":"00"}"#;
/// # let end_raw = r#"OCMF|{"FV":"1.0","PG":"T2","MS":"M1","RD":[{"TM":"2026-01-02T11:00:00,000+0100 S","TX":"E","RV":25.0,"RI":"01-00:B2.08.00*FF","RU":"kWh","ST":"G"}]}|{"SD":"00"}"#;
///
/// let begin = ocmf::Record::parse(begin_raw)?;
/// let end = ocmf::Record::parse(end_raw)?;
/// let report = chain::validate(&[begin, end]);
///
/// if let Some(energy) = report.billable_energy {
///     println!("bill {energy}");
/// } else {
///     for reason in report.reasons() {
///         eprintln!("blocked: {reason}");
///     }
/// }
/// # Ok::<(), ocmf::ParseError>(())
/// ```
#[must_use]
pub fn validate(records: &[Record<'_>]) -> ChainReport {
    let refs: Vec<&Record<'_>> = records.iter().collect();
    validate_refs(&refs)
}

/// The same, over borrowed records — what [`crate::Evidence`] holds.
#[must_use]
pub fn validate_refs(records: &[&Record<'_>]) -> ChainReport {
    validated(records, None)
}

/// [`validate`], about the registers of one direction `[OCMF Tab. 25]`.
///
/// For a session that charged and fed back: the other direction having moved is no
/// [`ChainFinding::MixedDirections`]. The sequence rules still read every record. A
/// register whose code states no direction counts as a draw.
#[must_use]
pub fn validate_for(records: &[Record<'_>], direction: Direction) -> ChainReport {
    let refs: Vec<&Record<'_>> = records.iter().collect();
    validated(&refs, Some(direction))
}

/// Which way a register counts, when its code says so.
#[must_use]
pub fn direction_of(code: &ObisCode<'_>) -> Option<Direction> {
    code.register().is_import().map(|import| {
        if import {
            Direction::Import
        } else {
            Direction::Export
        }
    })
}

fn validated(records: &[&Record<'_>], asked: Option<Direction>) -> ChainReport {
    let sequence = session::validate_refs(records);
    let mut findings: Vec<ChainFinding> = sequence
        .findings()
        .iter()
        .cloned()
        .map(ChainFinding::Sequence)
        .collect();

    if records.is_empty() {
        return ChainReport {
            findings,
            billable_energy: None,
            billable_duration: None,
            identification: None,
            direction: None,
            compensated_loss: None,
            register: None,
            signing_component: None,
            timeline: Vec::new(),
            started_at: None,
            ended_at: None,
        };
    }

    check_error_flag_vocabulary(records, &mut findings);
    let identification = check_identification(records, &mut findings);
    let Energetics {
        energy,
        register,
        direction,
        compensated_loss,
        started_at,
        ended_at,
    } = billable_register(&sequence, records, asked, &mut findings);

    // A finding takes away the quantity it disqualifies and no more.
    let billable_energy = findings
        .iter()
        .all(|f| !f.disqualifies().energy())
        .then_some(energy)
        .flatten();
    let billable_duration = findings
        .iter()
        .all(|f| !f.disqualifies().duration())
        .then(|| match (started_at, ended_at) {
            (Some(from), Some(to)) if to >= from => Some(to - from),
            _ => None,
        })
        .flatten();

    ChainReport {
        findings,
        billable_energy,
        billable_duration,
        identification,
        direction,
        compensated_loss,
        register,
        signing_component: signing_component_of(records),
        timeline: timeline_of(records),
        started_at,
        ended_at,
    }
}

/// The signing component the chain belongs to: `MS`, or `GS` where the record carries no
/// meter serial. The first record answers for all, because `ocmf::session` refuses a
/// sequence whose source changes.
fn signing_component_of(records: &[&Record<'_>]) -> Option<String> {
    records.first().and_then(|record| {
        let payload = record.payload();
        payload
            .meter_serial()
            .or_else(|| payload.gateway_serial())
            .map(alloc_string)
    })
}

fn alloc_string(s: &str) -> String {
    s.to_owned()
}

/// Every transaction marker the readings carried, in signed order. Also for a chain that
/// does not bill, since a dispute needs it.
fn timeline_of(records: &[&Record<'_>]) -> Vec<SignedMarker> {
    records
        .iter()
        .flat_map(|record| {
            let pagination = record.payload().pagination().map_or(0, |p| p.number());
            record
                .payload()
                .readings()
                .iter()
                .filter_map(move |reading| {
                    let marker = reading.transaction()?;
                    let at = instant_of(reading.time()?)?;
                    Some(SignedMarker {
                        pagination,
                        at,
                        marker,
                    })
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

/// An `EF` character this build does not know `[OCMF Tab. 7, EF]`, which takes everything
/// away.
///
/// Reported once per distinct flag string, because `EF` carries forward to every later
/// reading.
fn check_error_flag_vocabulary(records: &[&Record<'_>], findings: &mut Vec<ChainFinding>) {
    let mut reported: Vec<&str> = Vec::new();
    for record in records {
        for reading in record.payload().readings() {
            let flags = reading.error_flags().as_str();
            if flags.is_empty() || flags.chars().all(|c| c == 'E' || c == 't') {
                continue;
            }
            if reported.contains(&flags) {
                continue;
            }
            reported.push(flags);
            findings.push(ChainFinding::UnknownErrorFlag {
                flags: flags.to_owned(),
            });
        }
    }
}

/// The weakest user assignment in the chain, and a finding when the level changed.
///
/// `ocmf::session` reports an error level `[OCMF Tab. 11]` but not a change. A record
/// without an assignment is skipped: many stations put the section on the opening record
/// only.
fn check_identification(
    records: &[&Record<'_>],
    findings: &mut Vec<ChainFinding>,
) -> Option<IdentificationStrength> {
    let mut first: Option<String> = None;
    let mut weakest: Option<IdentificationStrength> = None;

    for record in records {
        let Some(level) = record.payload().identification_level() else {
            continue;
        };
        let written = level.as_str().to_owned();
        match &first {
            None => first = Some(written.clone()),
            Some(expected) if *expected != written => {
                findings.push(ChainFinding::IdentificationChanged {
                    expected: expected.clone(),
                    found: written.clone(),
                });
            }
            Some(_) => {}
        }
        let strength = strength_of(level);
        weakest = Some(match weakest {
            Some(current) => current.min(strength),
            None => strength,
        });
    }
    weakest
}

/// How strongly a level says the user was identified: this crate's reading of
/// `[OCMF Tab. 11]`.
fn strength_of(level: IdentificationLevel<'_>) -> IdentificationStrength {
    match level {
        // The assignment was checked against something the operator does not
        // control: a certificate, a signed contract identifier.
        IdentificationLevel::Hearsay => IdentificationStrength::Hearsay,
        IdentificationLevel::Trusted => IdentificationStrength::Trusted,
        IdentificationLevel::Verified => IdentificationStrength::Verified,
        IdentificationLevel::Certified => IdentificationStrength::Certified,
        IdentificationLevel::Secure => IdentificationStrength::Secure,
        // `NONE`, every error state (already a sequence finding), and any level the table
        // does not define.
        _ => IdentificationStrength::None,
    }
}

/// What the register said.
struct Energetics {
    energy: Option<Energy>,
    register: Option<String>,
    direction: Option<Direction>,
    compensated_loss: Option<Energy>,
    started_at: Option<time::OffsetDateTime>,
    ended_at: Option<time::OffsetDateTime>,
}

/// Choose the register this session bills on, and judge it.
///
/// `ocmf::session` computes a [`RegisterTotal`](ocmf::session::RegisterTotal) per
/// register. This picks which one an invoice is for, and refuses a reserved register or a
/// reading that is not energy.
fn billable_register(
    sequence: &SessionReport,
    records: &[&Record<'_>],
    asked: Option<Direction>,
    findings: &mut Vec<ChainFinding>,
) -> Energetics {
    let (started_at, ended_at) = session_bounds(records);

    // The first energy register the sequence measured. Two registers of the same
    // direction, such as lifetime and transaction, state one quantity;
    // `check_one_direction` handles two directions.
    let asked_for = |total: &&ocmf::session::RegisterTotal| {
        asked.is_none_or(|asked| {
            ObisCode::parse(&total.obis)
                .as_ref()
                .and_then(direction_of)
                .unwrap_or(Direction::Import)
                == asked
        })
    };
    let Some(total) = sequence.totals().iter().find(asked_for) else {
        findings.push(ChainFinding::NoBillableEnergy);
        return Energetics {
            energy: None,
            register: None,
            direction: None,
            // Nothing was billed, so no register's compensation is this
            // chain's. Reading one anyway would attach a figure to a quantity
            // that does not exist.
            compensated_loss: None,
            started_at,
            ended_at,
        };
    };

    let unit = ocmf::Unit::parse(&total.unit);
    if !unit.is_energy() {
        findings.push(ChainFinding::NotAnEnergyUnit {
            unit: total.unit.clone(),
        });
    }

    let code = ObisCode::parse(&total.obis);
    let register = code.as_ref().map(ocmf::ObisCode::canonical);
    let kind = code.as_ref().map(ObisCode::register);
    if kind == Some(Register::Reserved) {
        findings.push(ChainFinding::ReservedRegister {
            register: total.obis.clone(),
        });
    }
    let direction = code.as_ref().and_then(direction_of);

    // …and `ocmf` compares the two ends' units, not the readings between them,
    // which the tariff periods are cut from.
    check_unit_consistency(records, register.as_deref(), &total.unit, findings);

    // No direction was asked for, so the other one must not have moved.
    if asked.is_none() {
        check_one_direction(sequence, register.as_deref(), direction, findings);
    }

    // `RV` is in `RU`, and `RU` is `Wh` on ordinary German hardware. Converting
    // here, once, is what keeps a `billable_energy` in kWh from sitting beside a
    // figure a thousand times too large.
    let energy = energy_in(total.delta, &total.unit);

    // The compensation belongs to this register; a meter that reports two carries a `CL`
    // on each.
    let loss = check_loss_compensation(records, register.as_deref(), &total.unit, findings);

    Energetics {
        energy,
        register,
        direction,
        compensated_loss: loss,
        started_at,
        ended_at,
    }
}

/// Whether exactly one direction moved across this chain `[OCMF Tab. 25]`.
///
/// A register of the other direction that stood still is no finding: a bidirectional
/// charger reports one on every ordinary import.
fn check_one_direction(
    sequence: &SessionReport,
    billed: Option<&str>,
    direction: Option<Direction>,
    findings: &mut Vec<ChainFinding>,
) {
    let Some(direction) = direction else {
        // A register whose code states no direction states none about the
        // others either, and `ChainReport::direction` already says so.
        return;
    };
    for total in sequence.totals().iter().skip(1) {
        if total.delta.is_zero() {
            continue;
        }
        let other = ObisCode::parse(&total.obis).as_ref().and_then(direction_of);
        if other.is_some_and(|other| other != direction) {
            findings.push(ChainFinding::MixedDirections {
                billed: billed.unwrap_or("(unparsed register)").to_owned(),
                also: total.obis.clone(),
                moved: total.delta.to_string(),
            });
            // One finding per chain: the question is which register the session
            // is, and a third register does not make it a different question.
            return;
        }
    }
}

/// Whether every reading between the two ends is counted in their unit
/// `[OCMF Tab. 7, RU]`.
///
/// `ocmf` compares only the begin and the end. The readings between them cut a session
/// into tariff periods, so their unit matters too. One that states no unit is passed
/// over.
fn check_unit_consistency(
    records: &[&Record<'_>],
    billed: Option<&str>,
    total_unit: &str,
    findings: &mut Vec<ChainFinding>,
) {
    for record in records {
        for reading in record.payload().readings() {
            // Only the register this chain bills. A meter reporting an import
            // and an export register reports two series, and one of them
            // changing its unit says nothing about the other.
            if let Some(billed) = billed
                && reading.obis().map(ObisCode::canonical).as_deref() != Some(billed)
            {
                continue;
            }
            let Some(unit) = reading.unit() else { continue };
            let found = unit.as_str();
            if found == total_unit {
                continue;
            }
            findings.push(ChainFinding::UnitChanged {
                register: billed.unwrap_or("(unparsed register)").to_owned(),
                expected: total_unit.to_owned(),
                found: found.to_owned(),
            });
            // One finding per register: the readings after the change are the
            // same fact restated, and a quarter-hourly session carries
            // ninety-six of them.
            return;
        }
    }
}

/// A decimal in `RU`, as an [`Energy`] in kWh.
fn energy_in(value: Decimal, unit: &str) -> Option<Energy> {
    match ocmf::Unit::parse(unit) {
        ocmf::Unit::KWh => Energy::from_kwh(value).ok(),
        ocmf::Unit::Wh => Energy::from_wh(value).ok(),
        _ => None,
    }
}

/// The first and last instant the readings carry.
fn session_bounds(
    records: &[&Record<'_>],
) -> (Option<time::OffsetDateTime>, Option<time::OffsetDateTime>) {
    let instants: Vec<time::OffsetDateTime> = records
        .iter()
        .flat_map(|record| record.payload().readings())
        .filter_map(|reading| reading.time().and_then(instant_of))
        .collect();
    (
        instants.iter().min().copied(),
        instants.iter().max().copied(),
    )
}

/// The cable loss the billed register compensated, and the two ways it can be unreadable
/// `[OCMF Tab. 7, CL]`.
///
/// `CL` belongs to the register beside it, so only readings of `billed` (the canonical
/// spelling [`billable_register`] chose) are read. `None` for `billed` is a register that
/// would not parse, and then every reading is read. The unit is the register's, on which
/// [`check_unit_consistency`] has made the readings agree.
///
/// Each fault is raised once per register, not once per reading.
fn check_loss_compensation(
    records: &[&Record<'_>],
    billed: Option<&str>,
    total_unit: &str,
    findings: &mut Vec<ChainFinding>,
) -> Option<Energy> {
    let mut opening: Option<Decimal> = None;
    let mut closing: Option<Decimal> = None;
    let mut not_an_accumulation: Option<String> = None;
    let mut not_reset: Option<Decimal> = None;

    for record in records {
        for reading in record.payload().readings() {
            let Some(loss) = reading.cumulated_loss() else {
                continue;
            };
            let code = reading.obis();
            // Only this chain's own register contributes. See above.
            if let Some(billed) = billed
                && code.map(ObisCode::canonical).as_deref() != Some(billed)
            {
                continue;
            }
            let value = loss.value();

            // `CL` compensates an accumulating energy register; against any other it
            // cannot be traced to a value.
            let accumulates = code
                .as_ref()
                .is_some_and(|code| is_accumulation_register(code));
            if !accumulates && not_an_accumulation.is_none() {
                not_an_accumulation =
                    Some(code.map_or_else(|| "(absent)".to_owned(), |c| c.as_str().to_owned()));
            }

            if reading.transaction() == Some(TransactionMarker::Begin) {
                opening = Some(value);
                if !value.is_zero() && not_reset.is_none() {
                    not_reset = Some(value);
                }
            }
            closing = Some(value);
        }
    }

    if let Some(register) = not_an_accumulation {
        findings.push(ChainFinding::LossOnNonAccumulationRegister { register });
    }
    if let Some(cumulated) = not_reset {
        findings.push(ChainFinding::LossNotResetAtBegin {
            cumulated: cumulated.to_string(),
        });
    }

    let end = closing?;
    energy_in(end - opening.unwrap_or(Decimal::ZERO), total_unit)
}

/// Whether an OBIS code names a register whose reading accumulates `[OCMF Tab. 7, CL]`:
/// *"may be reported only when RI is indicating an accumulation register reading"*.
///
/// True for `[OCMF Tab. 25]`'s own registers, which are totals, and for an IEC code whose
/// `D` group is 8, the time integral. `1.8.0` accumulates; `1.7.0` is instantaneous
/// power. A manufacturer register with a `D` group of 8 counts.
fn is_accumulation_register(code: &ObisCode<'_>) -> bool {
    match code.register() {
        Register::TotalImportMains
        | Register::TotalImportDevice
        | Register::TransactionImportMains
        | Register::TransactionImportDevice
        | Register::TotalExportMains
        | Register::TotalExportDevice
        | Register::TransactionExportMains
        | Register::TransactionExportDevice => true,
        // `[OCMF Tab. 25]` claimed these codes and never said what they measure,
        // so nothing can be said about what a compensation beside one means
        // either. `ChainFinding::ReservedRegister` is the finding that names it.
        Register::Reserved => false,
        // The ordinary IEC grammar, manufacturer codes included, and any variant a later
        // release of the `#[non_exhaustive]` `Register` adds: the `D` group decides.
        _ => code.processing() == "8",
    }
}

/// A `TM` as an instant, in the offset the meter wrote.
///
/// The offset and the milliseconds are kept. Without the milliseconds, a reading half a
/// second into a session would be stamped before its start.
#[must_use]
pub fn instant_of(time: ocmf::OcmfTime) -> Option<time::OffsetDateTime> {
    let offset = time::UtcOffset::from_whole_seconds(i32::from(time.offset_minutes) * 60).ok()?;
    time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(time.unix_millis()) * 1_000_000)
        .ok()
        .map(|at| at.to_offset(offset))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A record with a reading on one register, carrying a cumulated loss.
    fn record(pagination: &str, tx: &str, obis: &str, rv: &str, cl: &str) -> String {
        format!(
            r#"OCMF|{{"FV":"1.0","PG":"{pagination}","MS":"M1","RD":[{{"TM":"2026-01-02T10:00:00,000+0100 S","TX":"{tx}","RV":{rv},"RI":"{obis}","RU":"kWh","CL":{cl},"ST":"G"}}]}}|{{"SD":"00"}}"#
        )
    }

    /// A meter reporting two registers reports two cumulated-loss series
    /// `[OCMF Tab. 7, CL]`. Here the import register's loss runs 0 → 0.4 and the export
    /// register's 0 → 9.0; the import session's loss is 0.4.
    #[test]
    fn cable_loss_belongs_to_the_register_that_was_billed() {
        let raw = [
            record("T1", "B", "01-00:B2.08.00*FF", "10.0", "0.0"),
            record("T2", "C", "01-00:C2.08.00*FF", "0.0", "0.0"),
            record("T3", "E", "01-00:B2.08.00*FF", "25.0", "0.4"),
            record("T4", "E", "01-00:C2.08.00*FF", "3.0", "9.0"),
        ];
        let records: Vec<Record<'_>> = raw
            .iter()
            .map(|r| Record::parse(r).expect("a well-formed record"))
            .collect();

        let report = validate(&records);

        // The chain bills the first register the sequence measured, and the
        // loss it reports is that register's own.
        assert_eq!(
            report.compensated_loss,
            Some(
                Energy::from_kwh(Decimal::from_str_exact("0.4").expect("a decimal")).expect("kWh")
            ),
            "the export register's 9.0 is not this session's cable loss"
        );
    }

    /// A record with a reading whose unit is written however the caller says.
    fn reading(pagination: &str, tx: &str, rv: &str, ru: Option<&str>, minute: u8) -> String {
        let unit = ru.map_or_else(String::new, |u| format!(r#""RU":"{u}","#));
        format!(
            r#"OCMF|{{"FV":"1.0","PG":"{pagination}","MS":"M1","RD":[{{"TM":"2026-01-02T10:{minute:02}:00,000+0100 S","TX":"{tx}","RV":{rv},"RI":"01-00:B2.08.00*FF",{unit}"ST":"G"}}]}}|{{"SD":"00"}}"#
        )
    }

    fn report_over(raw: &[String]) -> ChainReport {
        let records: Vec<Record<'_>> = raw
            .iter()
            .map(|r| Record::parse(r).expect("a well-formed record"))
            .collect();
        validate(&records)
    }

    /// `RU` carries forward only within a record `[OCMF Tab. 7, RU]`, so a chain can open
    /// in kWh and close in Wh or without a unit.
    #[test]
    fn the_two_ends_have_to_be_counted_in_the_same_unit() {
        for end in [Some("Wh"), None] {
            let report = report_over(&[
                reading("T1", "B", "2935.600", Some("kWh"), 0),
                reading("T2", "E", "2965100", end, 30),
            ]);
            assert_eq!(report.billable_energy, None, "{end:?}");
            let found = report
                .findings
                .iter()
                .find(|f| {
                    matches!(
                        f,
                        ChainFinding::Sequence(ocmf::session::Finding::UnitChanged { .. })
                    )
                })
                .expect("the unit change is reported");
            // It takes the energy only: the clock said nothing.
            assert_eq!(found.disqualifies(), Disqualifies::Energy);
            assert!(report.billable_duration.is_some(), "{:?}", report.findings);
        }
    }

    /// A reading between the ends in another unit takes the energy too, once
    /// however many readings restate it.
    #[test]
    fn a_unit_changed_between_the_ends_is_reported_once_per_register() {
        let report = report_over(&[
            reading("T1", "B", "2935.600", Some("kWh"), 0),
            reading("T2", "C", "2940000", Some("Wh"), 10),
            reading("T3", "C", "2950000", Some("Wh"), 20),
            reading("T4", "E", "2965.100", Some("kWh"), 30),
        ]);
        assert_eq!(
            report
                .findings
                .iter()
                .filter(|f| matches!(f, ChainFinding::UnitChanged { .. }))
                .count(),
            1
        );
        assert_eq!(report.billable_energy, None);
    }

    /// A reading between the ends that states no unit contradicts nothing.
    #[test]
    fn an_intermediate_reading_without_a_unit_says_nothing() {
        let report = report_over(&[
            reading("T1", "B", "2935.600", Some("kWh"), 0),
            reading("T2", "C", "2950.000", None, 10),
            reading("T3", "E", "2965.100", Some("kWh"), 30),
        ]);
        assert_eq!(
            report.billable_energy.map(|e| e.to_string()),
            Some("29.500 kWh".to_owned()),
            "{:?}",
            report.findings
        );
    }

    /// A `CL` is stated in the register's unit `[OCMF Tab. 7, CL]`: a meter counting in
    /// `Wh` reports its cable loss in `Wh`.
    #[test]
    fn a_cable_loss_is_read_in_the_registers_own_unit() {
        let in_wh = |pagination: &str, tx: &str, rv: &str, cl: &str, minute: u8| {
            format!(
                r#"OCMF|{{"FV":"1.0","PG":"{pagination}","MS":"M1","RD":[{{"TM":"2026-01-02T10:{minute:02}:00,000+0100 S","TX":"{tx}","RV":{rv},"RI":"01-00:B2.08.00*FF","RU":"Wh","CL":{cl},"ST":"G"}}]}}|{{"SD":"00"}}"#
            )
        };
        let report = report_over(&[
            in_wh("T1", "B", "2935600", "0.0", 0),
            in_wh("T2", "E", "2965100", "400.0", 30),
        ]);
        assert_eq!(
            report.billable_energy.map(|e| e.to_string()),
            Some("29.500 kWh".to_owned())
        );
        assert_eq!(
            report.compensated_loss.map(|e| e.to_string()),
            Some("0.4000 kWh".to_owned()),
            "400.0 Wh of cable, not 400.0 kWh — and the meter's own scale survives"
        );
    }

    /// A bidirectional meter reports an import and an export register `[OCMF Tab. 25]`.
    /// When both moved, the chain is refused rather than billing one and dropping the
    /// other.
    #[test]
    fn a_chain_that_measured_both_directions_bills_neither() {
        let both = |pagination: &str, tx: &str, import: &str, export: &str, minute: u8| {
            format!(
                r#"OCMF|{{"FV":"1.0","PG":"{pagination}","MS":"M1","RD":[{{"TM":"2026-01-02T10:{minute:02}:00,000+0100 S","TX":"{tx}","RV":{import},"RI":"01-00:B2.08.00*FF","RU":"kWh","ST":"G"}},{{"TM":"2026-01-02T10:{minute:02}:00,000+0100 S","TX":"{tx}","RV":{export},"RI":"01-00:C2.08.00*FF","RU":"kWh","ST":"G"}}]}}|{{"SD":"00"}}"#
            )
        };
        let report = report_over(&[
            both("T1", "B", "100.000", "50.000", 0),
            both("T2", "E", "118.000", "55.000", 30),
        ]);

        assert_eq!(report.billable_energy, None);
        let found = report
            .findings
            .iter()
            .find(|f| matches!(f, ChainFinding::MixedDirections { .. }))
            .expect("the second direction is reported");
        assert_eq!(found.disqualifies(), Disqualifies::Energy);
        assert!(found.to_string().contains("5.000"), "{found}");

        // Asked for one direction, each register answers for itself.
        let texts = [
            both("T1", "B", "100.000", "50.000", 0),
            both("T2", "E", "118.000", "55.000", 30),
        ];
        let records: Vec<Record<'_>> = texts.iter().map(|t| Record::parse(t).unwrap()).collect();
        for (direction, kwh) in [(Direction::Import, "18.000"), (Direction::Export, "5.000")] {
            let report = validate_for(&records, direction);
            let energy = report
                .billable_energy
                .expect("one direction has one answer");
            assert_eq!(energy.kwh().to_string(), kwh, "{direction:?}");
        }
    }

    /// A `C` register that stood still all session is no ambiguity.
    #[test]
    fn an_export_register_that_did_not_move_is_not_an_ambiguity() {
        let both = |pagination: &str, tx: &str, import: &str, minute: u8| {
            format!(
                r#"OCMF|{{"FV":"1.0","PG":"{pagination}","MS":"M1","RD":[{{"TM":"2026-01-02T10:{minute:02}:00,000+0100 S","TX":"{tx}","RV":{import},"RI":"01-00:B2.08.00*FF","RU":"kWh","ST":"G"}},{{"TM":"2026-01-02T10:{minute:02}:00,000+0100 S","TX":"{tx}","RV":50.000,"RI":"01-00:C2.08.00*FF","RU":"kWh","ST":"G"}}]}}|{{"SD":"00"}}"#
            )
        };
        let report = report_over(&[
            both("T1", "B", "100.000", 0),
            both("T2", "E", "118.000", 30),
        ]);
        assert_eq!(
            report.billable_energy.map(|e| e.to_string()),
            Some("18.000 kWh".to_owned()),
            "{:?}",
            report.findings
        );
    }

    /// Every register finding of this module is raised by some chain.
    #[test]
    fn every_register_finding_this_module_raises_can_be_reached() {
        let with = |obis: &str, ru: &str, extra: &str| {
            let reading = |pagination: &str, tx: &str, rv: &str, minute: u8| {
                format!(
                    r#"OCMF|{{"FV":"1.0","PG":"{pagination}","MS":"M1","RD":[{{"TM":"2026-01-02T10:{minute:02}:00,000+0100 S","TX":"{tx}","RV":{rv},"RI":"{obis}","RU":"{ru}"{extra},"ST":"G"}}]}}|{{"SD":"00"}}"#
                )
            };
            report_over(&[
                reading("T1", "B", "10.000", 0),
                reading("T2", "E", "25.000", 30),
            ])
        };
        let raises = |report: &ChainReport, want: &ChainFinding| {
            report
                .findings
                .iter()
                .any(|found| std::mem::discriminant(found) == std::mem::discriminant(want))
        };
        // A begin/end pair on one register, with the compensation reset at
        // `TX=B` the way `[OCMF Tab. 7, CL]` asks.
        let compensated = |obis: &str| {
            let reading = |pagination: &str, tx: &str, rv: &str, cl: &str, minute: u8| {
                format!(
                    r#"OCMF|{{"FV":"1.0","PG":"{pagination}","MS":"M1","RD":[{{"TM":"2026-01-02T10:{minute:02}:00,000+0100 S","TX":"{tx}","RV":{rv},"RI":"{obis}","RU":"kWh","CL":{cl},"ST":"G"}}]}}|{{"SD":"00"}}"#
                )
            };
            report_over(&[
                reading("T1", "B", "10.000", "0.0", 0),
                reading("T2", "E", "25.000", "0.4", 30),
            ])
        };

        // `[OCMF Tab. 25]` claimed `B4`–`BF` and never said what they measure.
        let reserved = with("01-00:B4.08.00*FF", "kWh", "");
        assert!(
            raises(
                &reserved,
                &ChainFinding::ReservedRegister {
                    register: String::new()
                }
            ),
            "{:?}",
            reserved.findings
        );
        assert_eq!(reserved.billable_energy, None);

        // `mOhm` is a lawful `RU` — a meter reporting cable resistance — and a
        // difference of two of them is not electricity.
        let ohms = with("01-00:B2.08.00*FF", "mOhm", "");
        assert!(
            raises(
                &ohms,
                &ChainFinding::NotAnEnergyUnit {
                    unit: String::new()
                }
            ),
            "{:?}",
            ohms.findings
        );

        // `CL` accumulates across the transaction and is reset at `TX=B`, so a
        // transaction opening on a non-zero one is carrying the previous
        // session's compensation into this one.
        let carried = with("01-00:B2.08.00*FF", "kWh", r#","CL":3.0"#);
        assert!(
            raises(
                &carried,
                &ChainFinding::LossNotResetAtBegin {
                    cumulated: String::new()
                }
            ),
            "{:?}",
            carried.findings
        );

        // `1.7.0` is instantaneous power: `[OCMF Tab. 25]` classifies it by the `C`
        // group, but only a `D` group of 8 is a running total.
        let power = compensated("1-0:1.7.0*255");
        assert!(
            raises(
                &power,
                &ChainFinding::LossOnNonAccumulationRegister {
                    register: String::new()
                }
            ),
            "{:?}",
            power.findings
        );

        // A manufacturer register with a `D` of 8 accumulates, whatever its quantity
        // group says.
        let vendor = compensated("1-0:129.8.0*255");
        assert!(
            vendor.findings.is_empty(),
            "a manufacturer register is still evidence and still bills: {:?}",
            vendor.findings
        );
        assert_eq!(
            vendor.compensated_loss.map(|loss| loss.to_string()),
            Some("0.4 kWh".to_owned())
        );

        // Records without a pair of readings to subtract: the begin reading states no
        // unit, so no register total can be built.
        let unitless = |pagination: &str, tx: &str, rv: &str, minute: u8| {
            format!(
                r#"OCMF|{{"FV":"1.0","PG":"{pagination}","MS":"M1","RD":[{{"TM":"2026-01-02T10:{minute:02}:00,000+0100 S","TX":"{tx}","RV":{rv},"RI":"01-00:B2.08.00*FF","ST":"G"}}]}}|{{"SD":"00"}}"#
            )
        };
        let nothing = report_over(&[
            unitless("T1", "B", "10.000", 0),
            unitless("T2", "E", "25.000", 30),
        ]);
        assert!(
            raises(&nothing, &ChainFinding::NoBillableEnergy),
            "{:?}",
            nothing.findings
        );
        assert_eq!(nothing.billable_energy, None);
    }

    /// The same for the findings about a reading.
    #[test]
    fn every_reading_finding_this_module_raises_can_be_reached() {
        let raises = |report: &ChainReport, want: &ChainFinding| {
            report
                .findings
                .iter()
                .any(|found| std::mem::discriminant(found) == std::mem::discriminant(want))
        };
        let with = |obis: &str, ru: &str, extra: &str| {
            let reading = |pagination: &str, tx: &str, rv: &str, minute: u8| {
                format!(
                    r#"OCMF|{{"FV":"1.0","PG":"{pagination}","MS":"M1","RD":[{{"TM":"2026-01-02T10:{minute:02}:00,000+0100 S","TX":"{tx}","RV":{rv},"RI":"{obis}","RU":"{ru}"{extra},"ST":"G"}}]}}|{{"SD":"00"}}"#
                )
            };
            report_over(&[
                reading("T1", "B", "10.000", 0),
                reading("T2", "E", "25.000", 30),
            ])
        };

        // An `EF` character the specification does not define might disqualify
        // either quantity, so it disqualifies both.
        let unknown = with("01-00:B2.08.00*FF", "kWh", r#","EF":"Q""#);
        assert!(
            raises(
                &unknown,
                &ChainFinding::UnknownErrorFlag {
                    flags: String::new()
                }
            ),
            "{:?}",
            unknown.findings
        );
        // …once, however many readings restate it. `EF` carries forward, so a
        // quarter-hourly session reported the same character ninety-six times.
        assert_eq!(
            unknown
                .findings
                .iter()
                .filter(|found| matches!(found, ChainFinding::UnknownErrorFlag { .. }))
                .count(),
            1
        );

        // A session identified one way at its start and another at its end is
        // one whose records cannot all be about the same authorisation.
        let identified = |pagination: &str, tx: &str, level: &str, rv: &str, minute: u8| {
            format!(
                r#"OCMF|{{"FV":"1.0","PG":"{pagination}","MS":"M1","IS":true,"IL":"{level}","IT":"ISO14443","ID":"AB","RD":[{{"TM":"2026-01-02T10:{minute:02}:00,000+0100 S","TX":"{tx}","RV":{rv},"RI":"01-00:B2.08.00*FF","RU":"kWh","ST":"G"}}]}}|{{"SD":"00"}}"#
            )
        };
        let changed = report_over(&[
            identified("T1", "B", "TRUSTED", "10.000", 0),
            identified("T2", "E", "VERIFIED", "25.000", 30),
        ]);
        assert!(
            raises(
                &changed,
                &ChainFinding::IdentificationChanged {
                    expected: String::new(),
                    found: String::new()
                }
            ),
            "{:?}",
            changed.findings
        );
    }

    /// A `CL` belongs to a register, and this chain chose none.
    #[test]
    fn a_chain_with_no_billable_register_reports_no_loss() {
        let report = validate(&[]);
        assert_eq!(report.compensated_loss, None);
        assert!(report.findings.iter().any(
            |f| matches!(f, ChainFinding::Sequence(_)) || *f == ChainFinding::NoBillableEnergy
        ));
    }
}
