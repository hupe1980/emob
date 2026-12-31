//! The DATEX II AFIR Recharging profile, version 01-00-00: what the German national
//! access point (Mobilithek) requires from 14 April 2026 `[AFIR Art. 20]`,
//! `[DATEX-II-Profil]`.
//!
//! | | [`table`] | [`status`] |
//! |---|---|---|
//! | Carries | the infrastructure and its prices | references and live state |
//! | Changes when | the infrastructure changes | a vehicle plugs in |
//! | AFIR | Art. 20(2)(a)–(b) | Art. 20(2)(f) |
//! | Wrapper | a bare `payload` | a `messageContainer` with exchange metadata |
//!
//! This module decides what the documents say. [`datex2`] models DATEX II version 3 and
//! writes them; it refuses what the profile's schemas would reject, naming the member and
//! the rule.

pub mod status;
pub mod table;
pub mod wire;

pub use status::{Delivery, PointUpdate, PriceUpdate, StatusPublication};
pub use table::{InformationStatus, Published, Publisher, TablePublication};

use datex2::v3::afir_energy_infrastructure::{
    AuthenticationAndIdentificationEnum as Authentication, ConnectorTypeEnum, CurrentTypeEnum,
    PriceTypeEnum, RatePolicyEnum, RefillPointStatusEnum,
    VehicleToGridCommunicationTypeEnum as V2gType,
};
use emob_core::{AdHocPayment, ConnectorType, CurrentType, V2gCommunication};

use crate::rate::{PriceType, RatePolicy};
use crate::status::PointStatus;

/// How `[AFIR Art. 5(1)]`'s payment instruments are spelled in the profile
/// (`[DATEX-II-Profil]`, `AuthenticationAndIdentificationEnum`):
///
/// - a card reader is `creditCard`, `debitCard` and `nfc`, because the terminal reads
///   cards contactlessly too;
/// - a QR code is `website`, not `apps`: `[AFIR Art. 5(1)(c)]` requires payment without
///   an app.
#[must_use]
pub fn authentication_methods(payment: AdHocPayment) -> Vec<Authentication> {
    match payment {
        AdHocPayment::None => Vec::new(),
        AdHocPayment::QrCode => vec![Authentication::Website],
        AdHocPayment::CardReader => vec![
            Authentication::CreditCard,
            Authentication::DebitCard,
            Authentication::Nfc,
        ],
    }
}

/// The `VehicleToGridCommunicationTypeEnum` value for a point's generations.
///
/// The profile defines its `iso15118` literal as "Communication according to ISO15118-20"
/// `[DATEX-II-Profil Tab. A.130]`. So it is written only for a point that does -20; a
/// point with only -2 is `other`, or it would claim the duty of `[DA-656 Anh. 2.1.3]`.
#[must_use]
pub const fn v2g_type(v2g: V2gCommunication) -> V2gType {
    if v2g.iso15118_20 {
        V2gType::Iso15118
    } else if v2g.iso15118_2 || v2g.din70121 {
        // Neither has a literal. DIN SPEC 70121 is high-level communication over PLC, so
        // `none` would be false.
        V2gType::Other
    } else {
        // PWM is signalling, not a vehicle-to-grid exchange. The enumeration's
        // own definition of `none` — "No communication between vehicle and the
        // grid" — is what a basic-signalling point does.
        V2gType::None
    }
}

/// A connector, as `[DATEX-II-Profil Tab. A.88]` names it.
///
/// `datex2` holds the CEN model's `domesticFType` and writes the profile's
/// `domesticF`.
pub(crate) fn connector_type(kind: ConnectorType) -> ConnectorTypeEnum {
    match kind {
        ConnectorType::Iec62196T2 => ConnectorTypeEnum::Iec62196T2,
        ConnectorType::Iec62196T2Combo => ConnectorTypeEnum::Iec62196T2COMBO,
        ConnectorType::Iec62196T1 => ConnectorTypeEnum::Iec62196T1,
        ConnectorType::Iec62196T1Combo => ConnectorTypeEnum::Iec62196T1COMBO,
        ConnectorType::Chademo => ConnectorTypeEnum::Chademo,
        ConnectorType::Iec62196T3A => ConnectorTypeEnum::Iec62196T3A,
        ConnectorType::DomesticF => ConnectorTypeEnum::DomesticFType,
        ConnectorType::Cee5 => ConnectorTypeEnum::Cee5,
        // `ConnectorType` is non-exhaustive; a variant added upstream without a
        // line here is published as the profile's own escape, not guessed at.
        _ => ConnectorTypeEnum::Other,
    }
}

pub(crate) const fn current_type(current: CurrentType) -> CurrentTypeEnum {
    match current {
        CurrentType::Ac => CurrentTypeEnum::Ac,
        CurrentType::Dc => CurrentTypeEnum::Dc,
    }
}

/// `[DATEX-II-Profil Tab. A.116]`.
pub(crate) const fn price_type(price: PriceType) -> PriceTypeEnum {
    match price {
        PriceType::BasePrice => PriceTypeEnum::BasePrice,
        PriceType::FlatRate => PriceTypeEnum::FlatRate,
        PriceType::Free => PriceTypeEnum::Free,
        PriceType::Other => PriceTypeEnum::Other,
        PriceType::PricePerKwh => PriceTypeEnum::PricePerKWh,
        PriceType::PricePerMinute => PriceTypeEnum::PricePerMinute,
    }
}

/// `[DATEX-II-Profil Tab. A.118]`.
pub(crate) const fn rate_policy(policy: RatePolicy) -> RatePolicyEnum {
    match policy {
        RatePolicy::AdHoc => RatePolicyEnum::AdHoc,
        RatePolicy::Contract => RatePolicyEnum::Contract,
    }
}

/// `[DATEX-II-Profil Tab. B.45]`.
pub(crate) const fn point_status(status: PointStatus) -> RefillPointStatusEnum {
    match status {
        PointStatus::Unknown => RefillPointStatusEnum::Unknown,
        PointStatus::Available => RefillPointStatusEnum::Available,
        PointStatus::Blocked => RefillPointStatusEnum::Blocked,
        PointStatus::Charging => RefillPointStatusEnum::Charging,
        PointStatus::Faulted => RefillPointStatusEnum::Faulted,
        PointStatus::Inoperative => RefillPointStatusEnum::Inoperative,
        PointStatus::Occupied => RefillPointStatusEnum::Occupied,
        PointStatus::OutOfOrder => RefillPointStatusEnum::OutOfOrder,
        PointStatus::OutOfStock => RefillPointStatusEnum::OutOfStock,
        PointStatus::Planned => RefillPointStatusEnum::Planned,
        PointStatus::Removed => RefillPointStatusEnum::Removed,
        PointStatus::Reserved => RefillPointStatusEnum::Reserved,
        PointStatus::Unavailable => RefillPointStatusEnum::Unavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_point_that_speaks_only_the_2016_generation_does_not_claim_the_2027_one() {
        // The profile's `iso15118` means -20. Publishing it for a -2 point
        // claims compliance with the duty that is being phased in.
        let old = V2gCommunication {
            pwm: true,
            din70121: false,
            iso15118_2: true,
            iso15118_20: false,
        };
        assert_eq!(v2g_type(old), V2gType::Other);
        assert_eq!(
            v2g_type(V2gCommunication::both_generations()),
            V2gType::Iso15118
        );
        assert_eq!(v2g_type(V2gCommunication::pwm_only()), V2gType::None);

        // …and `none` says "No communication between vehicle and the grid",
        // which is false about a DIN SPEC 70121 charger: it talks to the car
        // over PLC, it just does not do it in a document AFIR names.
        assert_eq!(v2g_type(V2gCommunication::din_only()), V2gType::Other);
    }

    #[test]
    fn a_qr_code_is_a_website_and_never_an_app() {
        // `[AFIR Art. 5(1)(c)]` is satisfied by a device allowing secure
        // payment *without* an app. Publishing `apps` would advertise the one
        // thing the paragraph rules out.
        assert_eq!(
            authentication_methods(AdHocPayment::QrCode),
            [Authentication::Website]
        );
        assert!(authentication_methods(AdHocPayment::None).is_empty());
        assert!(
            authentication_methods(AdHocPayment::CardReader).contains(&Authentication::Nfc),
            "a contactless reader is a contactless reader"
        );
    }
}
