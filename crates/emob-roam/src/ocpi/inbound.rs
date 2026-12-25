//! A partner's CDR, read back into the canonical model.
//!
//! [`super::cdr::to_ocpi`] carries a record out; this reads one in. The two are
//! not mirror images, and the asymmetry is the whole content of this module.
//!
//! # Read the document, then convert it — never the other way round
//!
//! [`super::preflight::preflight`] asks OCPI's own questions of the document that
//! arrived: do the periods sum to the total, do the durations agree with the
//! timestamps, does the contract identifier survive its own check digit. Those
//! questions have to be asked **first**, because every conversion makes
//! decisions and every decision *repairs* something. A record whose periods run
//! backwards has an obvious canonical form and no honest one.
//!
//! So [`from_ocpi`] assumes nothing about the document's coherence and refuses
//! rather than repairs: what it cannot read, it names.
//!
//! # What OCPI does not carry, and what this does about it
//!
//! | Canonical | OCPI | What happens |
//! |---|---|---|
//! | a period's `end` | periods have a start only | taken from the next period's start, and the last from `end_date_time` — the reading the specification prescribes, and `ocpi-kit`'s `period_spans` implements |
//! | `charging` | a period's *dimensions* | `TIME` says charging, `PARKING_TIME` says not. A period stating neither states nothing, and is reported rather than guessed |
//! | `provenance` | nothing at all | [`Provenance::Interpolated`], because a number whose provenance nobody stated is not one this side may call measured |
//! | `auth_path` | three `auth_method` values for six paths | narrowed with the token type, and noted where it cannot be |
//! | `cost` | totals, with no unit prices | **not** reconstructed. See below |
//!
//! # The cost does not come back
//!
//! A canonical [`Cost`](emob_cdr::Cost) carries a [`Rated`](emob_tariff::Rated)
//! — one line per distinct price, each reproducing its own amount from its own
//! quantity and unit price. OCPI carries totals and no unit prices at all, so
//! rebuilding one would mean inventing the numbers that make it add up, and
//! `emob_cdr::validate` would then check the arithmetic of a document this
//! crate wrote rather than of the one that arrived.
//!
//! An eMSP re-rates anyway: what it owes its driver is its own retail tariff,
//! and what it owes the CPO is a comparison. So the canonical record comes back
//! **unpriced**, and [`Inbound::stated_net`] carries what the partner says it
//! costs, for exactly that comparison.

use emob_cdr::{Cdr, ChargingPeriod, EvidenceRef};
use emob_core::{Activity, Currency, Direction, Energy, Money, QuarterHour};
use emob_session::{AuthPath, Provenance};
use ocpi_kit::v2_3_0::cdrs::{AuthMethod, CdrDimensionType};
use ocpi_kit::v2_3_0::tokens::TokenType;
use rust_decimal::Decimal;

use crate::crossing::Crossing;
use crate::error::RoamError;

/// A partner's record in the canonical model, with what the partner says it
/// costs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inbound {
    /// The record, **unpriced** — see the module documentation.
    pub cdr: Cdr,
    /// What the partner's own document says the session came to, before tax.
    ///
    /// Kept beside the record rather than inside it, because it is the
    /// partner's claim rather than this side's computation. Re-rating produces
    /// the other number, and the pair is what a settlement conversation is
    /// about.
    pub stated_net: Money,
    /// The same with the tax it states; `None` where it states none, which
    /// is every record from OCPI 2.1.1: a net total is never read as gross.
    pub stated_gross: Option<Money>,
}

/// Read a partner's OCPI CDR into the canonical model.
///
/// `evidence` is supplied by the caller because producing it means **verifying**
/// the signed records against the receiver's own key registry — which is
/// `emob-eichrecht`'s job and needs a registry this crate has no business
/// holding. [`super::cdr::inbound_payloads`] hands over the payloads to verify;
/// `EvidenceRef::from_evidence` turns the result into the argument.
///
/// Passing `None` is admissible and means what it says: no signed records back
/// this claim. `emob_cdr::validate` grades that against the regime the billing
/// layer is in.
///
/// # Errors
///
/// [`RoamError::NoPeriods`] for a record with nothing behind its total;
/// [`RoamError::UnreadableField`] for an identifier, currency or quantity this
/// side's types refuse — which is a refusal rather than a repair, because every
/// repair is a number invented on behalf of somebody who will be invoiced for
/// it.
pub fn from_ocpi(
    cdr: &ocpi_kit::v2_3_0::Cdr,
    evidence: Option<EvidenceRef>,
) -> Result<Crossing<Inbound>, RoamError> {
    if cdr.charging_periods.is_empty() {
        return Err(RoamError::NoPeriods);
    }
    // A Credit CDR is the original's energy repeated with `total_cost`
    // negated: an instruction about a record already held, not a session.
    // Reading it in would put the same kilowatt-hours in the ledger twice.
    if cdr.is_credit() {
        return Err(RoamError::CreditCdr {
            credit_reference_id: cdr
                .credit_reference_id
                .as_ref()
                .map_or_else(|| "(unnamed)".to_owned(), |id| id.as_str().to_owned()),
        });
    }

    let mut crossing = Crossing::lossless(());

    let key = super::cdr::key_of(cdr).ok_or_else(|| RoamError::UnreadableField {
        field: "id".to_owned(),
        detail: format!(
            "{}*{}/{} is not a party and a record id this side can key a ledger on",
            cdr.country_code.as_str(),
            cdr.party_id.as_str(),
            cdr.id.as_str()
        ),
    })?;

    let periods = periods_of(cdr, &mut crossing)?;
    let total_energy =
        Energy::from_kwh(cdr.total_energy.get()).map_err(|error| RoamError::UnreadableField {
            field: "total_energy".to_owned(),
            detail: error.to_string(),
        })?;

    let token_type = cdr.cdr_token.token_type.clone();
    let auth_path =
        auth_path_of(&cdr.auth_method, &token_type).ok_or_else(|| RoamError::UnreadableField {
            field: "auth_method".to_owned(),
            detail: format!(
                "`{}` is not an authorisation method this side has a path for [OCPI 2.3.0 \
                 §mod_cdrs_authmethod_enum]. The value decides whether a contract was presented, \
                 which decides who is invoiced and which identification level the signed record \
                 may claim, so the record is refused rather than read back under the nearest \
                 path this side does know",
                custom_auth_method(&cdr.auth_method).unwrap_or("(unnamed)")
            ),
        })?;
    if let Some(reason) = auth_path_note(&cdr.auth_method, &token_type) {
        crossing.note("/auth_method", reason);
    }

    // `total_reservation_cost` is an amount with no window: OCPI states what a
    // reservation cost and never states when it ran, so this side cannot place
    // it in time, re-rate it, or give an invoice line the dates BT-134 asks
    // for. It is named rather than restored — the rule the whole of this
    // read-back keeps — because the figure is inside the partner's own
    // `total_cost`, which does cross, and a reader comparing the two totals has
    // to know where the difference went (D250).
    if let Some(reserved) = cdr.total_reservation_cost.as_ref() {
        crossing.note(
            "/total_reservation_cost",
            format!(
                "the partner charged {} for a reservation and OCPI carries no window for it, so \
                 this side holds the amount as part of the stated total and prices no reservation \
                 of its own: a re-rating covers the session only",
                reserved.after_taxes().get()
            ),
        );
    }

    // Nothing states a provenance, so nothing may claim one — and a settlement
    // process that treats an interpolated slot as authoritative is the reason
    // the field exists. Said once here rather than once per period.
    crossing.note(
        "/charging_periods",
        "OCPI has no field for how a period's energy was arrived at, so every period comes back \
         interpolated. That is the weaker answer and the only honest one: a number whose \
         provenance nobody stated is not one this side may call measured",
    );

    let currency =
        Currency::new(cdr.currency.as_str()).map_err(|error| RoamError::UnreadableField {
            field: "currency".to_owned(),
            detail: error.to_string(),
        })?;

    let inbound = Inbound {
        cdr: Cdr {
            // OCPI carries `total_reservation_cost` and nothing that says when
            // the reservation ran, so a partner's record cannot be read back
            // into a window this side could re-rate. The cost that crossed is
            // reported rather than reconstructed — the same rule the rest of
            // this read-back keeps, which leaves a partner's record unpriced.
            reservation: None,
            key: key.clone(),
            session_id: session_id_of(cdr, &key_hint(cdr))?,
            evse_id: emob_core::EvseId::parse(cdr.cdr_location.evse_id.as_str()).map_err(
                |error| RoamError::UnreadableField {
                    field: "cdr_location/evse_id".to_owned(),
                    detail: error.to_string(),
                },
            )?,
            started_at: cdr.start_date_time.into(),
            ended_at: cdr.end_date_time.into(),
            auth_path,
            // The provider's own reference for the authorisation it granted,
            // straight back out of the field OCPI carries it in.
            authorization_reference: cdr
                .authorization_reference
                .as_ref()
                .map(|reference| reference.as_str().to_owned()),
            periods,
            total_energy,
            // OCPI's `ENERGY_EXPORT` is Session-only and `total_energy` carries
            // no sign, so every CDR that arrives is a draw. `preflight` blocks
            // a record that reports an export volume anyway, rather than this
            // silently reading it as one.
            direction: Direction::Import,
            // No roaming wire carries the station's type approval, so the
            // resolution a duration is judged against is the worst case the
            // regulation permits `[REA 6-A §3.1]` rather than a figure this
            // side made up. A bilateral agreement that states a better one
            // states it on the record.
            clock: emob_core::ClockResolution::conforming(),
            evidence,
            cost: None,
            // OCPI's replacement record carries no link to what it replaces:
            // the correction is a Credit CDR *followed by* "a new CDR with a
            // new unique ID and the fields `credit` and `credit_reference_id`
            // omitted" `[OCPI 2.3.0 §mod_cdrs_cdr_object]`. So a record that
            // arrives is a record, and which one it supersedes is a fact the
            // receiving ledger establishes from the Credit CDR it saw first —
            // a service's pairing rather than a field this side can read.
            supersedes: None,
        },
        stated_net: Money::new(cdr.total_cost.before_taxes.get(), currency),
        stated_gross: (!cdr.total_cost.taxes.is_empty())
            .then(|| Money::new(cdr.total_cost.after_taxes().get(), currency)),
    };

    Ok(crossing.map(|()| inbound))
}

/// A description of the record, for an error that cannot name a field.
fn key_hint(cdr: &ocpi_kit::v2_3_0::Cdr) -> String {
    format!(
        "{}*{}/{}",
        cdr.country_code.as_str(),
        cdr.party_id.as_str(),
        cdr.id.as_str()
    )
}

fn session_id_of(
    cdr: &ocpi_kit::v2_3_0::Cdr,
    hint: &str,
) -> Result<emob_core::SessionId, RoamError> {
    cdr.session_id
        .as_ref()
        .map_or_else(
            // OCPI makes `session_id` optional — *"can be omitted when the CPO
            // has no Session object"* — and the canonical model requires one,
            // because a record that cannot name its session cannot be
            // reconciled against one. The record's own id is the only other
            // identifier that is unique within the sender, so it stands in.
            || cdr.id.as_str(),
            ocpi_kit::types::CiString::as_str,
        )
        .parse()
        .map_err(|error: emob_core::IdError| RoamError::UnreadableField {
            field: "session_id".to_owned(),
            detail: format!("{hint}: {error}"),
        })
}

/// The periods, with the ends OCPI does not carry and the activity it states
/// in its dimensions.
fn periods_of(
    cdr: &ocpi_kit::v2_3_0::Cdr,
    crossing: &mut Crossing<()>,
) -> Result<Vec<ChargingPeriod>, RoamError> {
    let mut periods = Vec::with_capacity(cdr.charging_periods.len());
    let mut contradictory = 0_usize;
    let mut withheld = 0_usize;

    for (index, span) in cdr.period_spans().enumerate() {
        let kwh = span
            .volume(CdrDimensionType::Energy)
            .or_else(|| span.volume(CdrDimensionType::EnergyImport))
            .map_or(Decimal::ZERO, ocpi_kit::types::Number::get);
        let energy = Energy::from_kwh(kwh).map_err(|error| RoamError::UnreadableField {
            field: format!("charging_periods/{index}/dimensions"),
            detail: error.to_string(),
        })?;

        // The activity is **read**, not inferred from `energy == 0`: a car at
        // 100 % state of charge draws a rounding error, and a period that
        // genuinely measured nothing while still charging is a taper. OCPI
        // states the answer in the dimensions — `TIME` is time charging,
        // `PARKING_TIME` is "time during which the vehicle is not requesting
        // power" `[OCPI 2.3.0 §mod_cdrs_chargingperiod_class]`.
        //
        // A period stating **neither** and moving no energy is not a period
        // that says nothing: OCPI's dimensions are volumes, so a period with no
        // time volume is a period with no billable time, and the specification's
        // own erratum names the case it is for — the point withholding power
        // from a vehicle that is asking for it, which owes neither a charging
        // rate nor a loitering fee. Read as [`Activity::Withheld`] it costs the
        // driver nothing and round-trips this workspace's own outbound exactly.
        let activity = match (
            span.volume(CdrDimensionType::Time),
            span.volume(CdrDimensionType::ParkingTime),
        ) {
            (Some(_), None) => Activity::Charging,
            (None, Some(_)) => Activity::Parked,
            // The sender says the period was two things at once. Energy is the
            // only remaining evidence and it is weak — see above — so the count
            // is reported rather than each occurrence.
            (Some(_), Some(_)) => {
                contradictory += 1;
                if energy.is_zero() {
                    Activity::Parked
                } else {
                    Activity::Charging
                }
            }
            (None, None) => {
                if energy.is_zero() {
                    withheld += 1;
                    Activity::Withheld
                } else {
                    Activity::Charging
                }
            }
        };

        periods.push(ChargingPeriod {
            quarter_hour: QuarterHour::containing(span.start.into()),
            start: span.start.into(),
            end: span.end.into(),
            energy,
            activity,
            provenance: Provenance::Interpolated,
        });
    }

    if contradictory > 0 {
        crossing.note(
            "/charging_periods",
            format!(
                "{contradictory} of {} periods state a TIME **and** a PARKING_TIME volume, so \
                 what the vehicle was doing was taken from whether energy moved. That reads a \
                 taper — a full battery drawing a rounding error — as occupancy, and \
                 `[AFIR Art. 5(4)]` prices the two differently",
                cdr.charging_periods.len()
            ),
        );
    }
    if withheld > 0 {
        crossing.note(
            "/charging_periods",
            format!(
                "{withheld} of {} periods state no time volume at all and moved no energy, so \
                 they are read as time the point withheld power rather than as occupancy \
                 `[OCPI 2.3.0 §mod_cdrs_chargingperiod_class]`: a re-rating prices them at \
                 nothing rather than at this side's parking rate",
                cdr.charging_periods.len()
            ),
        );
    }

    Ok(periods)
}

/// Which authorisation path an `auth_method` names, narrowed by the token type.
///
/// OCPI has three values for six paths, so the mapping is one-to-many in the
/// direction that matters. The token type carries the one distinction that can
/// be recovered: `AD_HOC_USER` is *"a one-time-use Token ID generated by a
/// server or app"*, which is the ad-hoc session, and `EMAID` on an
/// `AUTH_REQUEST` is the vehicle presenting a contract.
///
/// What cannot be recovered is Plug & Charge from `AutoCharge` — both are
/// `AUTH_REQUEST` with a contract — so the weaker of the two is taken.
/// Under-reporting an authorisation is never a fault; over-reporting it bills
/// a contract that was never presented.
///
/// # Why this returns an option
///
/// OCPI 2.3.0 leaves this enum open, and `ocpi-kit` decodes a value it does not
/// know into `AuthMethod::Custom` and keeps the string rather than refusing the
/// document — right for a Locations page, where one odd EVSE should not cost a
/// CPO the other ninety-nine. It is not right here. There is no *weakest* path
/// to fall back to: [`AuthPath::LocalList`] asserts nobody was asked,
/// [`AuthPath::Roaming`] asserts somebody was, and one of those decides whether
/// a provider is invoiced while the other decides the identification level the
/// signed record may honestly claim. `None` is this function saying so, and the
/// caller refuses the record by name.
#[must_use]
pub fn auth_path_of(method: &AuthMethod, token: &TokenType) -> Option<AuthPath> {
    Some(match (method, token) {
        (AuthMethod::Command, _) => AuthPath::RemoteCommand,
        // Nothing went out to a provider. A one-time token says why: there was
        // nobody to ask.
        (AuthMethod::Whitelist, TokenType::AdHocUser) => AuthPath::AdHoc,
        (AuthMethod::Whitelist, _) => AuthPath::LocalList,
        // A request went out, so a provider answered for a contract.
        // `AUTH_REQUEST` covers roaming, Plug & Charge and AutoCharge alike;
        // roaming is the one that claims least.
        (AuthMethod::AuthRequest, _) => AuthPath::Roaming,
        _ => return None,
    })
}

/// The wire value behind an `auth_method` this side has no path for.
///
/// Named in the refusal, because "not a method this side has a path for" is
/// unactionable without saying which one arrived.
fn custom_auth_method(method: &AuthMethod) -> Option<&str> {
    match method {
        AuthMethod::Custom(value) => Some(value.as_str()),
        _ => None,
    }
}

/// What the three values could not say about the six paths.
fn auth_path_note(method: &AuthMethod, token: &TokenType) -> Option<String> {
    match (method, token) {
        (AuthMethod::AuthRequest, TokenType::Emaid) => Some(
            "`AUTH_REQUEST` with an EMAID token is Plug & Charge or AutoCharge — a contract \
             certificate the vehicle presented, or a MAC address off the wire — and OCPI has one \
             value for both [OCPI 2.3.0 §mod_cdrs_authmethod_enum]. This record comes back as an \
             ordinary roaming authorisation, which is the weaker claim; the signed meter data is \
             where the distinction survives, in the identification strength"
                .to_owned(),
        ),
        (AuthMethod::AuthRequest, _) => Some(
            "`AUTH_REQUEST` says a provider was asked and not which path asked it. This record \
             comes back as roaming, the claim that assumes least"
                .to_owned(),
        ),
        (AuthMethod::Whitelist, TokenType::AdHocUser) | (AuthMethod::Command, _) => None,
        (AuthMethod::Whitelist, _) => Some(
            "`WHITELIST` says the CPO decided without asking anybody, which is both a local \
             authorisation list and an ad-hoc session. The token type is not `AD_HOC_USER`, so \
             this comes back as a local list"
                .to_owned(),
        ),
        // `Custom`, and any value a later OCPI adds: `auth_path_of` refuses the
        // record, so there is no crossing left to note it on.
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_token_type_recovers_the_one_distinction_auth_method_lost() {
        // `WHITELIST` says the CPO decided without asking anybody, which is
        // both a local list and an ad-hoc session. A one-time token says which.
        assert_eq!(
            auth_path_of(&AuthMethod::Whitelist, &TokenType::AdHocUser),
            Some(AuthPath::AdHoc)
        );
        assert_eq!(
            auth_path_of(&AuthMethod::Whitelist, &TokenType::Rfid),
            Some(AuthPath::LocalList)
        );
        assert_eq!(
            auth_path_of(&AuthMethod::Command, &TokenType::AppUser),
            Some(AuthPath::RemoteCommand)
        );

        // What cannot be recovered: Plug & Charge and AutoCharge are one value.
        // The weaker claim is the one taken, and the note says why — a contract
        // that was never presented is not one this side may bill.
        assert_eq!(
            auth_path_of(&AuthMethod::AuthRequest, &TokenType::Emaid),
            Some(AuthPath::Roaming)
        );
        let note = auth_path_note(&AuthMethod::AuthRequest, &TokenType::Emaid).expect("a note");
        assert!(note.contains("Plug & Charge or AutoCharge"), "{note}");
        assert!(note.contains("weaker claim"), "{note}");

        // The two that are exact say nothing.
        assert!(auth_path_note(&AuthMethod::Command, &TokenType::AppUser).is_none());
        assert!(auth_path_note(&AuthMethod::Whitelist, &TokenType::AdHocUser).is_none());
    }

    /// OCPI 2.3.0 leaves `auth_method` open, so a partner may send a value this
    /// side has never heard of. There is no weakest path to fall back to: one
    /// answer says a provider was asked and the other says nobody was, and they
    /// invoice different parties. The record is refused, and the refusal names
    /// the value that arrived.
    #[test]
    fn an_auth_method_this_side_does_not_know_is_refused_rather_than_guessed() {
        let unknown = AuthMethod::Custom("BIOMETRIC".to_owned());
        assert_eq!(auth_path_of(&unknown, &TokenType::Rfid), None);
        assert_eq!(auth_path_of(&unknown, &TokenType::AdHocUser), None);
        assert_eq!(auth_path_of(&unknown, &TokenType::Emaid), None);

        // And no crossing note pretends it was read: the refusal is the report.
        assert!(auth_path_note(&unknown, &TokenType::Rfid).is_none());
        assert_eq!(custom_auth_method(&unknown), Some("BIOMETRIC"));
        assert_eq!(custom_auth_method(&AuthMethod::Whitelist), None);
    }
}
