//! A partner's CDR, read back into the canonical model.
//!
//! Run [`super::preflight::preflight`] on the document first: a conversion makes decisions, and
//! every decision could hide a fault. [`from_ocpi`] refuses what it cannot read and repairs
//! nothing.
//!
//! # What OCPI does not carry
//!
//! | Canonical | OCPI | What happens |
//! |---|---|---|
//! | a period's `end` | periods have a start only | the next period's start, and `end_date_time` for the last, as in `ocpi-kit`'s `period_spans` |
//! | `activity` | a period's *dimensions* | `TIME` means charging, `PARKING_TIME` means not; with neither, energy means charging and no energy means withheld |
//! | `provenance` | nothing | [`Provenance::Interpolated`]: nobody stated that it was measured |
//! | `auth_path` | three `auth_method` values for six paths | narrowed with the token type, with a note where it stays unclear |
//! | `cost` | totals without unit prices | not reconstructed |
//!
//! A canonical [`Cost`](emob_cdr::Cost) holds a [`Rated`](emob_tariff::Rated) with a unit price
//! per line, which OCPI does not carry. The record therefore comes back unpriced, and
//! [`Inbound::stated_net`] holds what the partner says it costs. The eMSP prices it with its
//! own retail tariff and compares.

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
    /// The record, unpriced — see the module documentation.
    pub cdr: Cdr,
    /// What the partner's own document says the session came to, before tax. It is the partner's
    /// claim, to compare with a price computed here.
    pub stated_net: Money,
    /// The same with the tax it states; `None` where it states none, which
    /// is every record from OCPI 2.1.1: a net total is never read as gross.
    pub stated_gross: Option<Money>,
}

/// Read a partner's OCPI CDR into the canonical model.
///
/// `evidence` comes from the caller, who verifies the signed records of
/// [`super::cdr::inbound_payloads`] against its own key registry and passes
/// `EvidenceRef::from_evidence`. `None` means that no signed records support the claim;
/// `emob_cdr::validate` reports it.
///
/// # Errors
///
/// [`RoamError::NoPeriods`] for a record with nothing behind its total;
/// [`RoamError::UnreadableField`] for an identifier, currency or quantity this side's types
/// refuse.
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

    // OCPI states what a reservation cost and not when it ran, so it cannot be re-rated or dated
    // on an invoice line (BT-134). It is noted, because the amount is inside the partner's
    // `total_cost`.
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

    // OCPI states no provenance, so every period is taken as interpolated. Noted once, not per
    // period.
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
            // OCPI does not say when the reservation ran; the note above names its cost.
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
            // `ENERGY_EXPORT` is Session-only and `total_energy` has no sign, so every CDR that
            // arrives is a draw. `preflight` blocks a record that reports an export volume.
            direction: Direction::Import,
            // No roaming wire carries the station's type approval, so the regulation's cap applies
            // `[REA 6-A §3.1]`. A bilateral agreement can state a better figure on the record.
            clock: emob_core::ClockResolution::conforming(),
            evidence,
            cost: None,
            // OCPI's replacement record has no link to what it replaces
            // `[OCPI 2.3.0 §mod_cdrs_cdr_object]`. The receiving service pairs it with the Credit
            // CDR it saw before.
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
            // `session_id` "can be omitted when the CPO has no Session object", and the canonical
            // model requires one. The record's own id stands in: it is unique within the sender.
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

        // Read from the dimensions and not from `energy == 0`: a car at 100 % state of charge can
        // draw nothing while still charging `[OCPI 2.3.0 §mod_cdrs_chargingperiod_class]`.
        //
        // A period with neither time dimension and no energy is one in which the point withheld
        // power. It is read as [`Activity::Withheld`] and costs the driver nothing.
        let activity = match (
            span.volume(CdrDimensionType::Time),
            span.volume(CdrDimensionType::ParkingTime),
        ) {
            (Some(_), None) => Activity::Charging,
            (None, Some(_)) => Activity::Parked,
            // The sender says the period was both. Energy is the only other evidence and it is
            // weak, so the occurrences are counted and reported.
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
/// `AD_HOC_USER` is "a one-time-use Token ID generated by a server or app", the ad-hoc session,
/// and `EMAID` on an `AUTH_REQUEST` is the vehicle presenting a contract. Plug & Charge and
/// `AutoCharge` look the same, so the weaker of the two is taken: over-reporting would bill a
/// contract that was never presented.
///
/// `None` for a value this build does not know, because the enum is open in OCPI 2.3.0. No path
/// is a safe default: [`AuthPath::LocalList`] says nobody was asked, [`AuthPath::Roaming`] says
/// somebody was, and that decides who is invoiced. The caller refuses the record by name.
#[must_use]
pub fn auth_path_of(method: &AuthMethod, token: &TokenType) -> Option<AuthPath> {
    Some(match (method, token) {
        (AuthMethod::Command, _) => AuthPath::RemoteCommand,
        // Nothing went out to a provider, and a one-time token says why.
        (AuthMethod::Whitelist, TokenType::AdHocUser) => AuthPath::AdHoc,
        (AuthMethod::Whitelist, _) => AuthPath::LocalList,
        // A provider answered for a contract. `AUTH_REQUEST` covers roaming, Plug & Charge and
        // AutoCharge, and roaming claims least.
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

        // Plug & Charge and AutoCharge are one value on this wire, so the weaker claim is taken,
        // with a note.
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

    /// `auth_method` is open in OCPI 2.3.0. No path is a safe default for an unknown value, so the
    /// record is refused and the refusal names the value.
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
