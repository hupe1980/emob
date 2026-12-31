//! The facts about a charge point, a provider and an undertaking that the law asks about.
//!
//! Not a station model; that is `emob-poi`, keyed to OCPI's
//! `Location`/`EVSE`/`Connector`. There are three profiles because the law binds three
//! parties, and [`crate::obligation`] knows which one each duty reads:
//!
//! - [`ChargePointProfile`]: `[AFIR Art. 5]` paragraphs 1, 2, 3, 4, 7, 8 and 10 bind the
//!   operator of a recharging point. Paragraph 11 binds the owner of a point someone else
//!   operates; see [`Ownership`].
//! - [`ProviderProfile`]: `[AFIR Art. 5(5)]` binds the mobility service provider.
//! - [`UndertakingProfile`]: `[NIS2 Anh. I]` and `[CRA Art. 13]` bind the company: its
//!   size, its governance, its incident reporting.

use metering::time::calendar::berlin;
use metering::vee::eichfrist::{Eichfrist, Fristbeginn, Messgeraet};
use metering::{DayBoundary, jiff};
use rust_decimal::Decimal;
use time::Date;

use crate::ids::{EvseId, PartyId};

pub use metering::vee::eichfrist::{Beginnregel, EichfristError, Endregel, Gueltigkeit};

/// A `time` date as `metering`'s civil date.
fn civil(day: Date) -> Result<jiff::civil::Date, EichfristError> {
    let year = i16::try_from(day.year()).map_err(|_| EichfristError::Calendar)?;
    let month = i8::try_from(u8::from(day.month())).map_err(|_| EichfristError::Calendar)?;
    let dom = i8::try_from(day.day()).map_err(|_| EichfristError::Calendar)?;
    jiff::civil::Date::new(year, month, dom).map_err(|_| EichfristError::Calendar)
}

/// `metering`'s civil date as a `time` date. `None` is a period without an
/// end, which `[MessEV Anl. 7 Nr. 6.7]` never gives a charge point.
fn dated(day: Option<jiff::civil::Date>) -> Result<Date, EichfristRefusal> {
    let day = day.ok_or(EichfristError::Calendar)?;
    let month = u8::try_from(day.month())
        .ok()
        .and_then(|m| time::Month::try_from(m).ok())
        .ok_or(EichfristError::Calendar)?;
    let dom = u8::try_from(day.day()).map_err(|_| EichfristError::Calendar)?;
    Ok(Date::from_calendar_date(i32::from(day.year()), month, dom)
        .map_err(|_| EichfristError::Calendar)?)
}

/// The first instant of a Berlin calendar day, which is where a fact the
/// profile states by its day takes effect.
fn day_start(day: Date) -> Result<jiff::Timestamp, EichfristError> {
    DayBoundary::Strom
        .day(civil(day)?)
        .map(|period| period.start())
        .ok_or(EichfristError::Calendar)
}

/// Who may use a charge point.
///
/// AFIR binds almost only publicly accessible points `[AFIR Art. 2(48)]`; the 2027 ISO
/// 15118-20 duty also binds private ones `[DA-656 Anh. 2.1.3]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum Accessibility {
    /// Publicly accessible in the AFIR sense.
    Public,
    /// Restricted to a defined group — a depot, a workplace, a home.
    Private,
}

/// The grid level a point's connection hangs off.
///
/// `[EnWG §14a]` reaches only *"einem unmittelbaren oder mittelbaren Anschluss in der
/// Niederspannung (Netzebene 6 oder 7)"* `[BK6-22-300 Ziff. 2.4.1]`. On medium voltage
/// the connection contract governs load management.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum GridLevel {
    /// Netzebene 6 or 7 — low voltage, directly or through a transformer
    /// station the site does not own.
    #[default]
    LowVoltage,
    /// Medium voltage or above.
    Above,
}

/// How a point hangs off the grid, for the one duty that turns on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct GridConnection {
    /// Which level.
    pub level: GridLevel,
    /// The **Netzanschlussleistung**: what the point is connected at, not what it is
    /// rated to deliver. A 22 kW wall box on an 11 kW supply is an 11 kW device to
    /// `[EnWG §14a]`.
    pub capacity_kw: Decimal,
    /// `[BK6-22-300 Ziff. 4.6]` S. 1: the operator has to equip the device so
    /// that it *"stets steuerbar ist"*.
    pub always_controllable: bool,
    /// Where the grid operator's reduction competes with market-driven load control, the
    /// reduction wins technically `[BK6-22-300 Ziff. 4.6]` S. 3.
    ///
    /// Separate from being controllable: a site whose dynamic tariff overrides a setpoint
    /// is controllable and in breach.
    pub grid_reduction_takes_priority: bool,
}

impl Default for GridConnection {
    /// The ordinary 11 kW three-phase connection, equipped for neither duty —
    /// which is what a profile that claims nothing should say.
    fn default() -> Self {
        Self {
            level: GridLevel::LowVoltage,
            capacity_kw: Decimal::from(11),
            always_controllable: false,
            grid_reduction_takes_priority: false,
        }
    }
}

/// Why a charge point is **not** a steuerbare Verbrauchseinrichtung.
///
/// A public point is always outside `[EnWG §14a]`, a small one comes under it when it is
/// uprated, and a medium-voltage site answers to its connection contract.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum NotSteuVe {
    /// `[BK6-22-300 Ziff. 2.4.1]` excludes a publicly accessible point by name.
    #[error(
        "{evse_id} is a publicly accessible charge point, which [BK6-22-300 Ziff. 2.4.1] excludes \
         from [EnWG §14a] by name"
    )]
    PubliclyAccessible {
        /// Which point.
        evse_id: String,
    },

    /// At or below the threshold `[BK6-22-300 Ziff. 2.4.1]`.
    #[error(
        "{evse_id} is connected at {capacity_kw} kW, and [BK6-22-300 Ziff. 2.4.1] reaches one of \
         **more than** 4.2 kW"
    )]
    AtOrBelowThreshold {
        /// Which point.
        evse_id: String,
        /// What it is connected at.
        capacity_kw: Decimal,
    },

    /// Not in low voltage `[BK6-22-300 Ziff. 2.4.1]`.
    #[error(
        "{evse_id} is not connected in low voltage, and [BK6-22-300 Ziff. 2.4.1] reaches \
         Netzebene 6 and 7: a medium-voltage site answers to its connection contract instead"
    )]
    NotLowVoltage {
        /// Which point.
        evse_id: String,
    },
}

/// The connection capacity a point has to be **over** to be controllable
/// `[BK6-22-300 Ziff. 2.4.1]`. A 4.2 kW wall box is outside, so compare with `>`.
pub const STEUVE_THRESHOLD_KW: Decimal = Decimal::from_parts(42, 0, 0, false, 1);

/// Alternating or direct current.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "UPPERCASE"))]
pub enum CurrentType {
    /// AC — Type 2.
    Ac,
    /// DC — Combo 2.
    Dc,
}

/// A charging interface a point offers.
///
/// Stated to the national access point `[DATEX-II-Profil Tab. A.88]` and judged as a duty
/// `[AFIR Anh. II 1.1]` `[AFIR Anh. II 1.2]` over which `[LSV26 §5(3)]` can close a
/// point; one type serves both.
///
/// These are the members of Tab. A.88 a European public point can carry.
/// [`ConnectorType::as_profile_str`] gives the profile's spelling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
#[non_exhaustive]
pub enum ConnectorType {
    /// IEC 62196 Type 2, the European AC socket.
    Iec62196T2,
    /// IEC 62196 Type 2 with the DC pins — CCS2, the European DC standard.
    Iec62196T2Combo,
    /// IEC 62196 Type 1, the North American and Japanese AC plug.
    Iec62196T1,
    /// IEC 62196 Type 1 with DC pins — CCS1.
    Iec62196T1Combo,
    /// `CHAdeMO`.
    Chademo,
    /// IEC 62196 Type 3A — the interface `[AFIR Anh. II 1.3]` names for
    /// L-category vehicles, and the reason that point is not held to Type 2.
    Iec62196T3A,
    /// A domestic socket of type F, the German *Schuko*, to IEC 60884-1.
    /// `[AFIR Anh. II 1.3]` admits it on an L-category point in Mode 1 or 2.
    DomesticF,
    /// CEE 400 V industrial, three phase, 16 A.
    Cee5,
}

impl ConnectorType {
    /// The spelling `[DATEX-II-Profil Tab. A.88]` uses.
    #[must_use]
    pub const fn as_profile_str(self) -> &'static str {
        match self {
            Self::Iec62196T2 => "iec62196T2",
            Self::Iec62196T2Combo => "iec62196T2COMBO",
            Self::Iec62196T1 => "iec62196T1",
            Self::Iec62196T1Combo => "iec62196T1COMBO",
            Self::Chademo => "chademo",
            Self::Iec62196T3A => "iec62196T3A",
            Self::DomesticF => "domesticF",
            Self::Cee5 => "cee5",
        }
    }

    /// Whether this interface carries direct current.
    #[must_use]
    pub const fn is_dc(self) -> bool {
        matches!(
            self,
            Self::Iec62196T2Combo | Self::Iec62196T1Combo | Self::Chademo
        )
    }

    /// Whether this is the interface `[AFIR Anh. II 1.1]` and `[AFIR Anh. II 1.2]`
    /// require of an **AC** point for motor vehicles: *"socket outlets or vehicle
    /// connectors of Type 2 as described in standard EN 62196-2:2017"*. CCS2 contains
    /// Type 2 and counts.
    #[must_use]
    pub const fn is_afir_ac_interface(self) -> bool {
        matches!(self, Self::Iec62196T2 | Self::Iec62196T2Combo)
    }

    /// Whether this is the interface `[AFIR Anh. II 1.2]` requires of a **DC** point:
    /// *"connectors of the combined charging system 'Combo 2' as described in standard EN
    /// 62196-3:2014"*.
    ///
    /// `CHAdeMO` and CCS1 are lawful in addition and do not meet the duty alone.
    #[must_use]
    pub const fn is_afir_dc_interface(self) -> bool {
        matches!(self, Self::Iec62196T2Combo)
    }

    /// Whether this is one of the two interfaces `[DA-656 Anh. 1.3.1]` admits on a
    /// publicly accessible AC point reserved for L-category vehicles up to 3.7 kW: Type
    /// 3A for Mode 3, or an IEC 60884-1 socket for Mode 1/2.
    ///
    /// Above 3.7 kW such a point needs Type 2 `[DA-656 Anh. 1.3.2]`, and a DC one Combo 2
    /// `[DA-656 Anh. 1.3.3]`.
    #[must_use]
    pub const fn is_afir_l_category_interface(self) -> bool {
        matches!(self, Self::Iec62196T3A | Self::DomesticF)
    }

    /// Whether this is a household socket-outlet compliant with IEC 60884-1.
    ///
    /// `[DA-656 Anh. 1.1]` admits one on an AC normal-power point of at most 3.7 kW *"if
    /// their primary purpose is the recharging of electric vehicles in Mode 2"*. A CEE
    /// industrial socket is IEC 60309 and is not one.
    #[must_use]
    pub const fn is_iec60884_socket(self) -> bool {
        matches!(self, Self::DomesticF)
    }
}

/// The power ceiling `[AFIR Anh. II 1.3]` puts on the L-category exception: *"reserved
/// for L-category electric vehicles up to 3,7 kW"*.
const L_CATEGORY_CEILING_KW: Decimal = Decimal::from_parts(37, 0, 0, false, 1);

/// `[DA-656 Art. 2]` — the day the delegated regulation applies, and with it the replaced
/// points 1.1 to 1.4 of `[AFIR Anh. II]`, for points *"installed or renovated from 8
/// January 2026"*. Older points keep the 2023 text.
pub(crate) const DA656_APPLIES: Date = time::macros::date!(2026 - 01 - 08);

/// Why a charge point's Eichfrist cannot be established.
///
/// Every variant fails `eichrecht-verification-period`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum EichfristRefusal {
    /// `metering` refused the facts `[MessEV §34, §35]`.
    #[error("{0}")]
    Rule(#[from] EichfristError),
    /// An application for verification that predates the re-verification:
    /// it belongs to the period before, and read against the new one its check
    /// would end the new period on the day it began `[MessEG §38]`.
    #[error(
        "the application for verification of {applied_on} predates the re-verification of {reverified_on}; state only the current period's application"
    )]
    StaleApplication {
        /// The day the application was filed.
        applied_on: Date,
        /// The day of the re-verification.
        reverified_on: Date,
    },
}

/// The IEC 61851-1 charging mode a point offers, derived from its other facts.
///
/// `[DA-656 Anh. 2.1.3]` asks Mode 2 private points for EN IEC 61851-1 and Mode 3/4
/// private points for EN ISO 15118-20.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum ChargingMode {
    /// Mode 2 — an ordinary socket with an in-cable control box.
    Mode2,
    /// Mode 3 — AC through a dedicated EVSE.
    Mode3,
    /// Mode 4 — DC.
    Mode4,
}

/// How a driver without a contract can pay: the three instruments of `[AFIR Art. 5(1)]`.
/// An internet-connected device such as a QR code (c) counts only below 50 kW; from 50 kW
/// the duty needs a card reader or a contactless device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum AdHocPayment {
    /// Nothing: a contract is the only way in.
    None,
    /// `[AFIR Art. 5(1)(c)]` — a device using an internet connection allowing secure
    /// payment, such as one generating a QR code. Qualifies only below 50 kW.
    QrCode,
    /// `[AFIR Art. 5(1)(a)–(b)]` — a payment card reader, or a contactless device able to
    /// read payment cards. Qualifies at any power.
    ///
    /// A terminal may serve several points of one recharging pool: set this for every
    /// point it serves.
    CardReader,
}

impl AdHocPayment {
    /// Whether this instrument satisfies `[AFIR Art. 5(1)]` at a given power. A QR code
    /// does only below 50 kW.
    #[must_use]
    pub fn satisfies_afir_at(self, rated_power_kw: Decimal) -> bool {
        match self {
            Self::None => false,
            Self::QrCode => rated_power_kw < Decimal::from(50),
            Self::CardReader => true,
        }
    }
}

/// Which vehicle-communication generations a point implements.
///
/// `pwm` alone is the basic signalling of IEC 61851 and not an exemption:
/// `[DA-656 Anh. 2.1.1–2.1.3]` bind points "installed or renovated from" a date, so a
/// PWM-only point installed in 2026 is non-compliant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[allow(
    clippy::struct_excessive_bools,
    reason = "each flag is one document a charger either implements or does \
              not, and they are independent: a point can speak DIN and -20 and \
              not -2. An enum would force a total order these do not have"
)]
pub struct V2gCommunication {
    /// Basic signalling only (IEC 61851 PWM).
    pub pwm: bool,
    /// DIN SPEC 70121: high-level DC communication over PLC, EIM only, no TLS; common on
    /// DC points commissioned before about 2020.
    ///
    /// Satisfies none of `[DA-656 Anh. 2.1.1–2.1.3]`, which name EN ISO 15118.
    pub din70121: bool,
    /// EN ISO 15118-2:2016 and the -1/-3/-4/-5 set around it.
    pub iso15118_2: bool,
    /// EN ISO 15118-20:2022 — the generation AFIR requires from 2027.
    pub iso15118_20: bool,
}

impl V2gCommunication {
    /// A point that can only do basic PWM signalling.
    #[must_use]
    pub const fn pwm_only() -> Self {
        Self {
            pwm: true,
            din70121: false,
            iso15118_2: false,
            iso15118_20: false,
        }
    }

    /// A DC point that speaks DIN SPEC 70121 and nothing newer.
    #[must_use]
    pub const fn din_only() -> Self {
        Self {
            pwm: true,
            din70121: true,
            iso15118_2: false,
            iso15118_20: false,
        }
    }

    /// A point that speaks both high-level generations.
    #[must_use]
    pub const fn both_generations() -> Self {
        Self {
            pwm: true,
            din70121: false,
            iso15118_2: true,
            iso15118_20: true,
        }
    }

    /// `true` when the point does high-level communication at all, DIN SPEC 70121
    /// included. For the `[DA-656]` duties ask [`is_iso15118`](Self::is_iso15118).
    #[must_use]
    pub const fn is_high_level(self) -> bool {
        self.din70121 || self.iso15118_2 || self.iso15118_20
    }

    /// `true` when the point implements a generation of EN ISO 15118, which every
    /// `[DA-656 Anh. 2.1.x]` duty asks. DIN SPEC 70121 does not count.
    #[must_use]
    pub const fn is_iso15118(self) -> bool {
        self.iso15118_2 || self.iso15118_20
    }

    /// The generations this point implements, as values a session record can carry.
    /// [`Self::protocol_names`] gives the names. See [`V2gProtocol`].
    pub fn protocols(self) -> impl Iterator<Item = V2gProtocol> {
        [
            (self.din70121, V2gProtocol::Din70121),
            (self.iso15118_2, V2gProtocol::Iso15118_2),
            (self.iso15118_20, V2gProtocol::Iso15118_20),
        ]
        .into_iter()
        .filter_map(|(present, protocol)| present.then_some(protocol))
    }

    /// The high-level generations this point implements, by their stable names:
    /// `din70121`, `iso15118-2`, `iso15118-20`.
    ///
    /// These are the names of the `iso15118` crate, checked in `tests/the_kits_agree.rs`.
    /// They are not the profile's: `[DATEX-II-Profil Tab. A.130]` defines the bare
    /// literal `iso15118` as -20 and has none for -2, so publishing it for a -2 point
    /// claims the duty of `[DA-656 Anh. 2.1.2–2.1.3]`.
    ///
    /// PWM is not listed, because it is not high-level communication.
    pub fn protocol_names(self) -> impl Iterator<Item = &'static str> {
        [
            (self.din70121, "din70121"),
            (self.iso15118_2, "iso15118-2"),
            (self.iso15118_20, "iso15118-20"),
        ]
        .into_iter()
        .filter_map(|(present, name)| present.then_some(name))
    }
}

/// A vehicle-communication generation, as a value.
///
/// [`V2gCommunication`] is what a charger implements; this is which generation the two
/// parties of one session negotiated. A point that implements -2 and -20 may negotiate -2
/// with an older car.
///
/// `as_str` and [`FromStr`](core::str::FromStr) use the tokens of `iso15118::Protocol`,
/// checked in `crates/emob-core/tests/the_kits_agree.rs`. A bare `iso15118` is refused,
/// because it names no generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "kebab-case"))]
#[non_exhaustive]
pub enum V2gProtocol {
    /// DIN SPEC 70121: high-level DC, external identification only. `din70121` on the
    /// wire. It satisfies no `[DA-656 Anh. 2.1.x]` duty.
    #[cfg_attr(feature = "serde", serde(rename = "din70121"))]
    Din70121,
    /// EN ISO 15118-2:2016 — `iso15118-2`.
    #[cfg_attr(feature = "serde", serde(rename = "iso15118-2"))]
    Iso15118_2,
    /// EN ISO 15118-20:2022 — `iso15118-20`.
    #[cfg_attr(feature = "serde", serde(rename = "iso15118-20"))]
    Iso15118_20,
}

impl V2gProtocol {
    /// The stable token, as `iso15118::Protocol` spells it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Din70121 => "din70121",
            Self::Iso15118_2 => "iso15118-2",
            Self::Iso15118_20 => "iso15118-20",
        }
    }

    /// Whether this generation is one `[DA-656 Anh. 2.1.x]` names. DIN SPEC 70121 is not.
    #[must_use]
    pub const fn is_iso15118(self) -> bool {
        matches!(self, Self::Iso15118_2 | Self::Iso15118_20)
    }

    /// Whether a contract certificate can authorise a session on it.
    ///
    /// Plug & Charge is ISO 15118's; DIN SPEC 70121 is external identification only.
    /// `emob_session::Session::negotiated` uses this to find a record that contradicts
    /// itself.
    #[must_use]
    pub const fn carries_plug_and_charge(self) -> bool {
        self.is_iso15118()
    }
}

impl core::fmt::Display for V2gProtocol {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl core::str::FromStr for V2gProtocol {
    type Err = crate::CoreError;

    /// Reads back what [`Self::as_str`] writes. A bare `iso15118` is refused:
    /// `[DATEX-II-Profil Tab. A.130]` defines it as -20, and a sender may mean -2.
    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw {
            "din70121" => Ok(Self::Din70121),
            "iso15118-2" => Ok(Self::Iso15118_2),
            "iso15118-20" => Ok(Self::Iso15118_20),
            other => Err(crate::CoreError::UnknownV2gProtocol {
                given: other.to_owned(),
            }),
        }
    }
}

/// The operator's declarations about publication at a public charge point.
///
/// The operator or owner by arrangement declares the static and dynamic classes
/// independently. These flags record neither delivery receipts nor update times.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[allow(
    clippy::struct_excessive_bools,
    reason = "each flag declares a distinct publication duty"
)]
pub struct DataPublication {
    /// Static information including the point's identity, connectors, power
    /// and whether electricity supplied is 100% renewable
    /// `[AFIR Art. 20(2)(a)–(b)]`.
    pub static_data: bool,
    /// Operational status, availability and ad-hoc price `[AFIR Art. 20(2)(f)]`.
    /// An unknown tariff supplies no evidence of a zero price.
    pub dynamic_data: bool,
    /// A free and unrestricted API, registered with the national access point
    /// — `[AFIR Art. 20(3)]`.
    pub open_api: bool,
    /// The feed speaks the DATEX II Recharging profile the German national
    /// access point requires `[DATEX-II-Profil]`.
    pub datex2: bool,
}

/// Something that happened to a point, and the notice the regulator is owed for it.
///
/// `[LSV26 §4(1)]` names three notifiable events. § 5(3) lets the Bundesnetzagentur
/// forbid the operation of a point whose notice was not made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Notice {
    /// When the event happened.
    #[cfg_attr(feature = "serde", serde(with = "crate::wire::date"))]
    pub happened_on: Date,
    /// When it was reported to the regulator, if it has been.
    #[cfg_attr(feature = "serde", serde(with = "crate::wire::date::option"))]
    pub notified_on: Option<Date>,
}

impl Notice {
    /// An event that has not been reported.
    #[must_use]
    pub const fn unreported(happened_on: Date) -> Self {
        Self {
            happened_on,
            notified_on: None,
        }
    }

    /// An event reported on a date.
    #[must_use]
    pub const fn reported_on(happened_on: Date, notified_on: Date) -> Self {
        Self {
            happened_on,
            notified_on: Some(notified_on),
        }
    }

    /// Whether the notice was filed inside the window.
    #[must_use]
    pub fn is_timely(&self, window_days: i64) -> bool {
        self.notified_on
            .is_some_and(|on| on <= self.happened_on + time::Duration::days(window_days))
    }

    /// How many days late the notice was, when it was filed at all. Negative for a notice
    /// filed before the event, which is allowed.
    #[must_use]
    pub fn delay_days(&self, window_days: i64) -> Option<i64> {
        self.notified_on
            .map(|on| (on - (self.happened_on + time::Duration::days(window_days))).whole_days())
    }
}

/// A change of operator, which needs two notices `[LSV26 §4(1) S. 2]`:
///
/// "Bei einem Betreiberwechsel haben Anzeigen nach Satz 1 durch den bisherigen und den
/// neuen Betreiber zu erfolgen."
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct OperatorChange {
    /// When the operator changed.
    #[cfg_attr(feature = "serde", serde(with = "crate::wire::date"))]
    pub happened_on: Date,
    /// When the outgoing operator filed, if it did.
    #[cfg_attr(feature = "serde", serde(with = "crate::wire::date::option"))]
    pub notified_by_previous_operator_on: Option<Date>,
    /// When the incoming operator filed, if it did.
    #[cfg_attr(feature = "serde", serde(with = "crate::wire::date::option"))]
    pub notified_by_new_operator_on: Option<Date>,
}

impl OperatorChange {
    /// Whether both notices were filed inside the window.
    #[must_use]
    pub fn both_filed_timely(&self, window_days: i64) -> bool {
        [
            self.notified_by_previous_operator_on,
            self.notified_by_new_operator_on,
        ]
        .into_iter()
        .all(|on| {
            Notice {
                happened_on: self.happened_on,
                notified_on: on,
            }
            .is_timely(window_days)
        })
    }
}

/// The register state of a point under `[LSV26 §4]`: notifications with their dates,
/// because a late one also lets the regulator act (§ 5(3)).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Registration {
    /// When commissioning was reported to the regulator, if it has been
    /// `[LSV26 §4(1) Nr. 1]`.
    #[cfg_attr(feature = "serde", serde(with = "crate::wire::date::option"))]
    pub commissioning_notified_on: Option<Date>,
    /// A decommissioning and its notice `[LSV26 §4(1) Nr. 2]`, when the point
    /// has been taken out of service.
    pub decommissioning: Option<Notice>,
    /// A change of operator and the two notices it requires `[LSV26 §4(1) Nr. 3]`.
    pub operator_change: Option<OperatorChange>,
    /// Whether the operator can produce the documents `[LSV26 §4(2)]` lets the regulator
    /// demand: evidence that the point meets § 3.
    pub technical_documentation_available: bool,
}

impl Registration {
    /// The window `[LSV26 §4(1) Nr. 1]` states: two weeks after commissioning.
    pub const NOTIFICATION_DAYS: i64 = 14;

    /// The window the other two notices are judged against.
    ///
    /// `[LSV26 §4(1)]` Nr. 2 and Nr. 3 say `unverzüglich` (without undue delay,
    /// `[BGB §121]`) and give no number. This uses the number the same paragraph gives
    /// for commissioning. It is a choice of this crate, not a statutory figure.
    pub const PROMPT_NOTIFICATION_DAYS: i64 = Self::NOTIFICATION_DAYS;

    /// A point whose commissioning was reported on a date.
    #[must_use]
    pub const fn notified_on(date: Date) -> Self {
        Self {
            commissioning_notified_on: Some(date),
            decommissioning: None,
            operator_change: None,
            technical_documentation_available: false,
        }
    }

    /// Whether the commissioning notice was made, and made in time.
    ///
    /// `from` is the date the deadline runs from: commissioning, or the day the point
    /// became publicly accessible when that is later `[LSV26 §4(3)]`. Use
    /// [`ChargePointProfile::notifiable_commissioning_date`].
    #[must_use]
    pub fn is_timely_for(&self, from: Date) -> bool {
        Notice {
            happened_on: from,
            notified_on: self.commissioning_notified_on,
        }
        .is_timely(Self::NOTIFICATION_DAYS)
    }
}

/// How the ad-hoc price is indicated at a point.
///
/// `[AFIR Art. 5(4)]` asks for different things below and from 50 kW. `[PAngV §14(2)]`
/// asks at any power for the *Arbeitspreis* at or beside every publicly accessible point
/// that takes an ad-hoc payment, by one of three named media, per kilowatt-hour
/// `[PAngV §14(4)]`; a failure is an Ordnungswidrigkeit `[PAngV §20]`. A 22 kW post
/// priced by the minute alone meets the first and breaches the second.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[allow(
    clippy::struct_excessive_bools,
    reason = "each flag is one regulatory fact"
)]
pub struct PriceTransparency {
    /// The ad-hoc price is based on a price per kWh for the electricity delivered.
    ///
    /// Mandatory from 50 kW: "the ad hoc price charged by the operator shall be based on
    /// the price per kWh".
    pub energy_based: bool,
    /// The price per kWh, and any occupancy fee per minute, are shown at the
    /// station before the session starts.
    pub shown_at_station: bool,
    /// Every price component is available before the session starts, in the
    /// order `[AFIR Art. 5(4)]` prescribes — per kWh, per minute, per session,
    /// then anything else.
    pub components_in_prescribed_order: bool,
    /// How the *Arbeitspreis* is indicated at or beside the point
    /// `[PAngV §14(2)]`.
    pub arbeitspreis: ArbeitspreisIndication,
    /// Whether a web-based system is used for ad-hoc charging here.
    ///
    /// Then the last sentence of `[PAngV §14(2)]` applies: an app or a QR-code checkout
    /// shows the Arbeitspreis *"spätestens vor dem Start des Ladevorgangs"* through that
    /// system, whatever is printed on the post.
    pub web_based_ad_hoc: bool,
    /// …and whether it states the Arbeitspreis before the session starts.
    pub arbeitspreis_stated_before_start: bool,
    /// Whether prices beyond the Arbeitspreis are charged, and whether they are
    /// stated where `[PAngV §14(3)]` requires.
    pub additional_prices: AdditionalPrices,
}

/// How the *Arbeitspreis* reaches the driver at the point `[PAngV §14(2)]`.
///
/// Any one of the three media is enough: *"Die Preisangabe hat mindestens zu erfolgen
/// mittels"*. None is a breach `[PAngV §20]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum ArbeitspreisIndication {
    /// Not indicated at or beside the point at all.
    #[default]
    NotIndicated,
    /// Nr. 1 — *"eines Aufdrucks, Aufklebers oder Preisaushangs"*.
    Printed,
    /// Nr. 2 — *"einer Anzeige auf einem Display des Ladepunktes"*.
    PointDisplay,
    /// Nr. 3 — a registration-free, free-of-charge mobile page, signposted at or beside
    /// the point: *"auf die am Ladepunkt oder in dessen unmittelbarer Nähe hingewiesen
    /// wird"*. A page the post does not point to does not count.
    SignpostedMobilePage,
}

impl ArbeitspreisIndication {
    /// Whether the Arbeitspreis reaches the driver by one of the three media.
    #[must_use]
    pub const fn is_indicated(self) -> bool {
        !matches!(self, Self::NotIndicated)
    }
}

/// Whether anything is charged beyond the Arbeitspreis, and where it is stated.
///
/// `[PAngV §14(3)]`: *"Wer … zusätzlich leistungsabhängige oder nicht verbrauchsabhängige
/// Preise fordert, hat diese vollständig in unmittelbarer Nähe der Angabe des Arbeits-
/// oder Mengenpreises oder des Ladepunktes anzugeben."*
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum AdditionalPrices {
    /// Nothing is charged beyond the Arbeitspreis, so the duty does not arise.
    #[default]
    None,
    /// There are some, stated completely and beside the Arbeitspreis.
    StatedAdjacent,
    /// There are some, and they are not.
    NotStated,
}

impl AdditionalPrices {
    /// Whether `[PAngV §14(3)]` binds this point at all.
    #[must_use]
    pub const fn are_charged(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// Who owns the hardware, and whether the arrangement lets the operator comply.
///
/// `[AFIR Art. 5(11)]`: "Where the operator of a recharging point is not the owner of
/// that point, the owner shall make available to the operator, in accordance with the
/// arrangements between them, a recharging point with the technical characteristics which
/// enable the operator to comply with the obligations set out in paragraphs 2, 7, 8 and
/// 10."
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum Ownership {
    /// The operator owns the point, so the duty does not arise.
    #[default]
    OperatorOwned,
    /// A third party owns it and the arrangement delivers the technical
    /// characteristics Art. 5(11) names.
    ThirdPartyEnabling,
    /// A third party owns it and the arrangement does not.
    ThirdPartyWithholding,
}

impl Ownership {
    /// Whether a party other than the operator owns the point.
    #[must_use]
    pub const fn is_third_party(self) -> bool {
        matches!(self, Self::ThirdPartyEnabling | Self::ThirdPartyWithholding)
    }
}

/// How the operator's prices behave toward providers and end users.
///
/// `[AFIR Art. 5(3)]`: "Operators … shall not discriminate, through the prices charged,
/// between end users and mobility service providers or between different mobility service
/// providers. However, the level of prices may be differentiated, but only if the
/// differentiation is proportionate and objectively justified." Authorities monitor it
/// regularly `[AFIR Art. 5(6)]`.
///
/// The price display of Art. 5(4) and `emob-tariff`'s shape check cover comparability and
/// transparency.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PriceConduct {
    /// Prices differ between end users and mobility service providers, or between
    /// different providers.
    pub differentiates_between_providers: bool,
    /// The operator holds a proportionate, objectively justified reason for it.
    ///
    /// Read only when [`Self::differentiates_between_providers`] is set.
    pub differentiation_is_justified: bool,
}

impl PriceConduct {
    /// Whether the pricing satisfies `[AFIR Art. 5(3)]`'s non-discrimination
    /// limb.
    #[must_use]
    pub const fn is_non_discriminatory(self) -> bool {
        !self.differentiates_between_providers || self.differentiation_is_justified
    }
}

/// Where in a DC station the energy is measured.
///
/// `[REA 6-A §3.2]` permits two arrangements. Measured after the rectifier, the value is
/// the energy that reached the vehicle. Measured on the AC side before it, the value
/// includes the rectification losses, which is allowed only on legacy hardware and only
/// if the customer is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum EnergyMeasurementPoint {
    /// After the rectifier — the DC energy that reached the vehicle.
    #[default]
    DcAfterRectifier,
    /// Immediately before the rectifier, on the AC side.
    ///
    /// Allowed only "in bis zum 31. Dezember 2017 in Verkehr gebrachten
    /// Gleichstromladestationen mit einer Nennleistung von bis zu 50 kW", and only where
    /// the rectification can be attributed to a single charging session `[REA 6-A §3.2]`.
    AcBeforeRectifier,
}

/// The Eichrecht posture of a point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[allow(
    clippy::struct_excessive_bools,
    reason = "each flag is one Eichrecht fact with its own citation and its own duty"
)]
pub struct MeteringPosture {
    /// The meter carries a conformity assessment under the MID.
    pub mid_conformity_assessed: bool,
    /// The point emits signed measured values (OCMF or equivalent).
    pub signed_values: bool,
    /// Sessions are billed by energy. A point that bills by time or not at all
    /// is a different Eichrecht case.
    pub bills_by_energy: bool,
    /// Where in the energy path the meter sits `[REA 6-A §3.2]`.
    pub measurement_point: EnergyMeasurementPoint,
    /// Whether the rectification a measured value covers belongs to exactly one charging
    /// session, the second condition for AC metering `[REA 6-A §3.2]`: "die durchgeführte
    /// Gleichrichtung … kann einem einzelnen Ladevorgang ausschließlich und eindeutig
    /// zugeordnet werden." A multi-outlet cabinet sharing one rectifier fails it.
    pub rectification_attributable_to_one_session: bool,
    /// Whether the customer is told at the point that rectification losses are inside the
    /// measured value.
    ///
    /// "Die von einem Messwert oder einer Rechnung Betroffenen sind in geeigneter Weise
    /// darauf hinzuweisen, dass die … Energie für die Gleichrichtung … Bestandteil des
    /// angegebenen Messwerts ist" `[REA 6-A §3.2]`.
    ///
    /// This is the notice on the screen or in the app. The invoice carries its own:
    /// `emob_billing` prints a compensated loss from the signed record
    /// `[OCMF Tab. 7, CL]` on the line of the measured value (BT-127).
    pub rectification_loss_disclosed: bool,
    /// The meter was verified again (geeicht) after it was placed on the market.
    ///
    /// `None` is the ordinary case: an instrument placed on the market under the MID
    /// *"entspricht geeichten Messgeräten"* for a period that begins with the placing on
    /// the market `[MessEG §37(1) S. 2]`, at
    /// [`ChargePointProfile::placed_on_market_date`]. Otherwise [`Reverification`] says
    /// where the period starts `[MessEV §34(1) S. 2–4]`.
    pub reverification: Option<Reverification>,
    /// The period a Bauartzulassung of the PTB issued up to 31 December 2014 states for
    /// this meter, in whole years `[MessEV §34(1) Nr. 2]`.
    ///
    /// `None` means the eight years `[MessEV Anl. 7 Nr. 6.7]` gives charging equipment.
    /// Zero is refused. An extension of a lot is [`Self::extended_until`], not a longer
    /// period.
    pub approval_period_years: Option<u8>,
    /// The last day the authority extended the period to, for the lot the meter belongs
    /// to, after a sampling procedure `[MessEV §35]`.
    ///
    /// The day the decision states, not a number of years. It must be later than the
    /// period's own last day, or the Eichfrist is refused.
    #[cfg_attr(feature = "serde", serde(with = "crate::wire::date::option"))]
    pub extended_until: Option<Date>,
    /// The day the period ended early `[MessEG §37(2)]`: the meter failed its
    /// requirements, an intervention may have affected what it measures, its markings
    /// were removed, or it was connected to a device that may not be attached. That day
    /// is no longer covered.
    ///
    /// A firmware update of the meter can be such an intervention and a record under
    /// [`Self::intervention_records_retained`].
    #[cfg_attr(feature = "serde", serde(with = "crate::wire::date::option"))]
    pub ended_early_on: Option<Date>,
    /// Verification was applied for `[MessEG §38]`.
    ///
    /// Applied for at least ten weeks before the period ends, with the operator's own
    /// part done or offered, the meter counts as verified until the authority checks it.
    /// A later application changes nothing.
    pub application: Option<VerificationApplication>,
    /// Whether the records `[MessEG §31(2) Nr. 4]` asks for are kept: *"Nachweise über
    /// erfolgte Wartungen, Reparaturen oder sonstige Eingriffe am Messgerät,
    /// einschließlich solcher durch elektronisch vorgenommene Maßnahmen"*. A remote
    /// firmware update counts.
    ///
    /// Kept up to three months past the verification period, at most five years.
    pub intervention_records_retained: bool,
}

/// A verification after the placing on the market `[MessEV §34(1) S. 2–4]`.
///
/// A meter verified after its period ran out starts the new one *"mit Ablauf der
/// vorausgegangenen Eichfrist"* (S. 3), unless it was demonstrably unused for more than a
/// year after that end (S. 4). So the last day of the previous period is part of the
/// fact; take it from the certificate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Reverification {
    /// The day of the new verification.
    #[cfg_attr(feature = "serde", serde(with = "crate::wire::date"))]
    pub on: Date,
    /// The last day of the period this verification follows, extensions
    /// included, as the previous certificate states it.
    #[cfg_attr(feature = "serde", serde(with = "crate::wire::date"))]
    pub previous_last_day: Date,
    /// Evidence is held that the meter was not used for more than a year after
    /// [`Self::previous_last_day`] (S. 4). Claimed for a verification less than
    /// a year after that day, the Eichfrist is refused.
    pub unused_for_over_a_year: bool,
}

/// An application for verification `[MessEG §38]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct VerificationApplication {
    /// The day the application was filed, with the operator's own part of the
    /// verification done or offered — *"das zur Eichung seinerseits
    /// Erforderliche getan oder angeboten"*.
    #[cfg_attr(feature = "serde", serde(with = "crate::wire::date"))]
    pub applied_on: Date,
    /// The day the authority checked the meter; `None` while it has not.
    ///
    /// The timely application covers the meter up to, not including, this day. From then
    /// on it is verified by a [`Reverification`] or not at all.
    #[cfg_attr(feature = "serde", serde(with = "crate::wire::date::option"))]
    pub checked_on: Option<Date>,
}

/// Whether the register entry is public `[38k §6(3) Nr. 1]`: the regulator has published
/// the point, or the third party has told the regulator it may.
///
/// Not the commissioning notice of § 4(1) Ladesäulenverordnung: a notified point can
/// still be unpublishable, and its energy then does not count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum RegisterPublication {
    /// Neither published nor consented to. The default, because a point that
    /// has said nothing has not consented to anything.
    #[default]
    Withheld,
    /// Consent to publication has been given to the regulator.
    ConsentGiven,
    /// The regulator has published the notified point.
    Published,
}

impl RegisterPublication {
    /// Whether `[38k §6(3) Nr. 1]` is met.
    #[must_use]
    pub const fn is_public(self) -> bool {
        matches!(self, Self::ConsentGiven | Self::Published)
    }
}

/// Whether the further identifying features are at the point `[38k §6(3) Nr. 4]`.
///
/// The duty exists only once the competent authority has announced features in the
/// Bundesanzeiger `[38k §6(4)]`, so "nothing announced" and "announced and missing" are
/// separate states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum FurtherIdentifiers {
    /// The authority has announced none, so none are owed.
    #[default]
    NoneAnnounced,
    /// The announced features are present at the point.
    Present,
    /// Features were announced and this point does not carry them.
    Missing,
}

impl FurtherIdentifiers {
    /// Whether `[38k §6(3) Nr. 4]` is met.
    #[must_use]
    pub const fn is_met(self) -> bool {
        matches!(self, Self::NoneAnnounced | Self::Present)
    }
}

/// What `[38k §6(3)]` asks about a point before its kilowatt-hours may be counted towards
/// the greenhouse-gas quota: four cumulative conditions, one field each, in the
/// paragraph's order.
///
/// Public accessibility is judged by the obligation's applicability. The terms of use do
/// not matter to it: § 2 Nummer 2 of the Ladesäulenverordnung defines it "ungeachtet der
/// für die Nutzung des Ladepunkts geltenden Bedingungen".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct QuotaPosture {
    /// `[38k §6(3) Nr. 1]` — published by the regulator, or consented to.
    pub publication: RegisterPublication,
    /// `[38k §6(3) Nr. 2]` — the energy is determined in conformity with the measuring
    /// and calibration law, and the operator has signed the authority's declaration
    /// saying so `[38k §6(4)]`. The third party keeps that declaration for three years.
    pub conformity_declared: bool,
    /// `[38k §6(3) Nr. 3]` — the ID registration organisation has issued the operator an
    /// identification code `[AFIR Art. 20(1)]`.
    ///
    /// Not derivable from [`ChargePointProfile::evse_id`]: a well-formed identifier does
    /// not prove that the code was issued.
    pub operator_code_assigned: bool,
    /// `[38k §6(3) Nr. 4]` — the further identifying features, if any have
    /// been announced.
    pub further_identifiers: FurtherIdentifiers,
}

impl QuotaPosture {
    /// Whether all four of `[38k §6(3)]`'s conditions are met. Public accessibility is
    /// not asked here.
    #[must_use]
    pub const fn is_eligible(self) -> bool {
        self.publication.is_public()
            && self.conformity_declared
            && self.operator_code_assigned
            && self.further_identifiers.is_met()
    }
}

/// Everything an obligation may ask about one charge point.
///
/// `emob-poi` builds it from the OCPI model; hand it to [`crate::obligation::assess`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[allow(
    clippy::struct_excessive_bools,
    reason = "each flag is one regulatory fact"
)]
pub struct ChargePointProfile {
    /// Which point this is.
    pub evse_id: EvseId,
    /// Who may use it.
    pub accessibility: Accessibility,
    /// AC or DC.
    pub current_type: CurrentType,
    /// The interfaces this point offers.
    ///
    /// `[AFIR Art. 21(1)]` makes Annex II binding, and `[LSV26 §5]` lets the regulator
    /// close a point over it. A point may carry several `[AFIR Art. 2(48)]`; the Annex
    /// asks for one of them *"at least"*.
    ///
    /// Empty means the inventory did not state any; [`Self::afir_annex_ii_satisfied`]
    /// reports that as unmet.
    pub connectors: Vec<ConnectorType>,
    /// Whether this AC point is reserved for L-category vehicles: mopeds, motorcycles,
    /// quadricycles.
    ///
    /// Then `[AFIR Anh. II 1.3]` applies instead of the Type 2 duty of
    /// `[AFIR Anh. II 1.1]`, up to 3.7 kW.
    pub reserved_for_l_category: bool,
    /// An ordinary socket with an in-cable control box rather than a dedicated
    /// EVSE — IEC 61851-1 Mode 2. Only meaningful for AC.
    pub domestic_socket: bool,
    /// Rated power in kW. `Decimal` rather than a float because the 50 kW
    /// threshold is a legal boundary and `49.999999999999996 >= 50.0` is the
    /// kind of comparison that should never be able to go wrong.
    pub rated_power_kw: Decimal,
    /// When the point was put into service: AFIR's "deployed from 13 April 2024".
    ///
    /// A renovation is not a deployment. Only `[DA-656]` and `[AFIR Art. 5(8)]` count
    /// renovations.
    #[cfg_attr(feature = "serde", serde(with = "crate::wire::date"))]
    pub commissioned_on: Date,
    /// When it was last substantially renovated, if ever.
    #[cfg_attr(feature = "serde", serde(with = "crate::wire::date::option"))]
    pub renovated_on: Option<Date>,
    /// When the station was placed on the market ("in Verkehr gebracht"), if it is known
    /// separately from commissioning.
    ///
    /// `[REA 6-A §3.2]`'s AC-metering allowance and the Eichfrist turn on it. Unknown
    /// falls back to commissioning, which is later and makes the allowance harder to
    /// claim.
    #[cfg_attr(feature = "serde", serde(with = "crate::wire::date::option"))]
    pub placed_on_market_on: Option<Date>,
    /// When an existing point became publicly accessible, if that happened after it was
    /// commissioned.
    ///
    /// `[LSV26 §4(3)]` applies the notification régime "wenn ein bestehender Ladepunkt
    /// öffentlich zugänglich wird", so the notice is due two weeks from that day.
    #[cfg_attr(feature = "serde", serde(with = "crate::wire::date::option"))]
    pub became_publicly_accessible_on: Option<Date>,
    /// How the point hangs off the grid, and what it is equipped for.
    ///
    /// A non-public point over 4.2 kW in low voltage is a *steuerbare
    /// Verbrauchseinrichtung* `[EnWG §14a]`. See [`Self::steuve`].
    #[cfg_attr(feature = "serde", serde(default))]
    pub grid: GridConnection,
    /// Whether the point sits along the trans-European transport network.
    pub on_ten_t: bool,
    /// Whether the point is on a safe and secure parking area, which the 2027 retrofit
    /// duty names beside the TEN-T network `[AFIR Art. 5(1)]`.
    pub on_safe_secure_parking: bool,
    /// Whether the recharging service requires payment. This determines the
    /// payment-instrument duties in `[AFIR Art. 5(1)]`. All public points
    /// remain within the data-publication scope of `[AFIR Art. 20(2)]`.
    pub requires_payment: bool,
    /// How someone without a contract pays.
    pub ad_hoc_payment: AdHocPayment,
    /// Whether automatic authentication (Plug & Charge, `AutoCharge`) is
    /// offered here.
    pub offers_automatic_authentication: bool,
    /// Whether the right *not* to use automatic authentication is shown
    /// clearly and offered conveniently `[AFIR Art. 5(2)]`.
    pub automatic_authentication_opt_out_offered: bool,
    /// Whether the point is a digitally-connected recharging point
    /// `[AFIR Art. 5(7)]` — able to send and receive information in real time.
    pub digitally_connected: bool,
    /// Whether the point is capable of smart recharging `[AFIR Art. 5(8)]`.
    pub smart_recharging_capable: bool,
    /// Whether a DC point has a fixed (tethered) recharging cable installed
    /// `[AFIR Art. 5(10)]`.
    pub fixed_cable: bool,
    /// Whether the point meets the applicable technical requirements `[LSV26 §3]` —
    /// "insbesondere die Anforderungen an die technische Sicherheit von Energieanlagen
    /// nach § 49 Absatz 1 des Energiewirtschaftsgesetzes".
    ///
    /// The regulator may inspect it, demand a retrofit for it, and forbid the operation
    /// of a point over it (§ 5(1)–(3)).
    pub meets_technical_requirements: bool,
    /// How the ad-hoc price is built and shown.
    pub price_transparency: PriceTransparency,
    /// How the operator's prices behave toward providers and end users
    /// `[AFIR Art. 5(3)]`.
    pub price_conduct: PriceConduct,
    /// Who owns the hardware, and whether the arrangement lets the operator
    /// comply `[AFIR Art. 5(11)]`.
    pub ownership: Ownership,
    /// Which vehicle-communication generations it speaks.
    pub v2g: V2gCommunication,
    /// What is published about it, and where.
    pub data: DataPublication,
    /// Its register state under the Ladesäulenverordnung.
    pub registration: Registration,
    /// Its metering posture.
    pub metering: MeteringPosture,
    /// What `[38k §6(3)]` asks before its kilowatt-hours count towards the
    /// greenhouse-gas quota.
    pub quota: QuotaPosture,
    /// Whether it feeds back, and under which `MiSpeL` Formelsatz the fed-back energy is
    /// told apart from the drawn `[MiSpeL A1 3.2.5]`. Absent means not bidirectional.
    #[cfg_attr(feature = "serde", serde(default))]
    pub mispel: MispelPosture,
}

/// Which of Anlage 1's Formelsätze, with its Messkonzept, a bidirectional charging site
/// is settled under (Bundesnetzagentur 618-25-02).
///
/// A charge point without a stationary store can use **A2** "Ladepunkt", with the grid
/// meter Z1 and the meter Z2 behind the points `[MiSpeL A1 4.1.2]`, or the simplified
/// **A11** with Z1 alone, open only where no other generation sits behind the connection
/// `[MiSpeL A1 10.3.1]`. The choice is binding and changes at the earliest for the next
/// calendar year `[MiSpeL A1 3.2.3]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Formelsatz {
    /// Basisfall A2 — Z1 and Z2, formulas (1)–(21).
    A2,
    /// Sonderfall A11 — Z1 only, formulas (16)A11–(21)A11.
    A11,
}

impl core::fmt::Display for Formelsatz {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::A2 => "A2",
            Self::A11 => "A11",
        })
    }
}

/// What `MiSpeL` asks of a point before its fed-back energy is relieved of levies: an
/// entitlement, not a duty.
///
/// The default is a unidirectional point, ordinary consumption to the Festlegung
/// `[MiSpeL A1 3.2.5]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MispelPosture {
    /// Whether energy can be fed back from a vehicle through the point.
    pub bidirectional: bool,
    /// The Formelsatz its site is settled under, if one is approved.
    pub formelsatz: Option<Formelsatz>,
    /// Whether the grid and metering operators consented — what the rules
    /// need until 30.09.2027 `[MiSpeL Tenor 9]`.
    pub operator_consent: bool,
}

impl ChargePointProfile {
    /// The date the point counts as "installed or renovated" from: its renovation if it
    /// has had one, otherwise its commissioning.
    ///
    /// Only for the duties whose text says so: `[DA-656 Anh. 2.1]` and
    /// `[AFIR Art. 5(8)]`. The AFIR payment and price duties read
    /// [`Self::commissioned_on`].
    #[must_use]
    pub fn installed_or_renovated_on(&self) -> Date {
        self.renovated_on.unwrap_or(self.commissioned_on)
    }

    /// The date `[REA 6-A §3.2]`'s AC-metering allowance is judged against: the stated
    /// placing-on-market date, or commissioning when it is unknown.
    #[must_use]
    pub fn placed_on_market_date(&self) -> Date {
        self.placed_on_market_on.unwrap_or(self.commissioned_on)
    }

    /// `true` for a point of at most 50 kW.
    ///
    /// Not the negation of [`Self::is_at_least_50_kw`]: both include 50 kW, where AFIR's
    /// fast-charger duties begin and `[REA 6-A §3.2]`'s AC-metering allowance still
    /// applies.
    #[must_use]
    pub fn is_at_most_50_kw(&self) -> bool {
        self.rated_power_kw <= Decimal::from(50)
    }

    /// The date the `[LSV26 §4(1) Nr. 1]` deadline runs from: commissioning, or the day
    /// the point became publicly accessible when that is later (§ 4(3)).
    #[must_use]
    pub fn notifiable_commissioning_date(&self) -> Date {
        self.became_publicly_accessible_on
            .filter(|on| *on > self.commissioned_on)
            .unwrap_or(self.commissioned_on)
    }

    /// Whether the point carries the interface `[AFIR Anh. II]` requires of it.
    ///
    /// `[AFIR Art. 21(1)]` makes Annex II binding, and `[LSV26 §5]` lets the regulator
    /// forbid the operation of a point over it. At every power, "at least":
    ///
    /// - AC ⇒ *"socket-outlets or vehicle connectors of Type 2"*;
    /// - DC ⇒ *"the combined charging system 'Combo 2'"*. `CHAdeMO` may be offered in
    ///   addition, not alone.
    ///
    /// `[DA-656]` replaces points 1.1 to 1.4 for points *"installed or renovated from 8
    /// January 2026"* and changes two things:
    ///
    /// - **Mode 2.** An AC point of at most 3.7 kW *"whose primary purpose is the
    ///   recharging of electric vehicles in Mode 2"* may carry an IEC 60884-1 socket
    ///   instead `[DA-656 Anh. 1.1]`. On an older point it fails.
    /// - **L-category.** Type 3A or an IEC 60884-1 socket up to 3.7 kW
    ///   `[DA-656 Anh. 1.3.1]`, Type 2 above `[DA-656 Anh. 1.3.2]`, Combo 2 for DC
    ///   `[DA-656 Anh. 1.3.3]`.
    ///
    /// Electric buses follow the same pair `[DA-656 Anh. 1.4]`.
    ///
    /// An empty list is `false`: an interface that is not recorded cannot be shown to the
    /// regulator `[LSV26 §5(1)]`.
    ///
    /// # Not judged
    ///
    /// - `[AFIR Anh. II 1.5]`, the automated connection device of an opportunity-charged
    ///   bus: a pantograph is not a connector type.
    /// - Socket or tethered cable. Point 1.2 names only *"vehicle connectors"* for high
    ///   power, so a 43 kW AC post with a socket is outside it, but the inventory does
    ///   not record which it is.
    #[must_use]
    pub fn afir_annex_ii_satisfied(&self) -> bool {
        let amended = self.installed_or_renovated_on() >= DA656_APPLIES;
        let has =
            |predicate: fn(ConnectorType) -> bool| self.connectors.iter().copied().any(predicate);

        // DC is one answer at every power, for every vehicle class the Annex
        // names — light-duty, L-category and buses alike.
        if self.current_type == CurrentType::Dc {
            return has(ConnectorType::is_afir_dc_interface);
        }

        // `[DA-656 Anh. 1.3.1]` and the 2023 text's 1.3. Above 3.7 kW 1.3.2 asks for Type
        // 2: the fall-through below.
        if self.reserved_for_l_category && self.rated_power_kw <= L_CATEGORY_CEILING_KW {
            return has(ConnectorType::is_afir_l_category_interface);
        }

        // `[DA-656 Anh. 1.1]`'s Mode 2 exemption, and only for the population
        // the amendment reaches.
        if amended
            && self.mode() == ChargingMode::Mode2
            && self.rated_power_kw <= L_CATEGORY_CEILING_KW
        {
            return has(ConnectorType::is_iec60884_socket);
        }

        has(ConnectorType::is_afir_ac_interface)
    }

    /// The meter's Eichfrist: the span in which its values may be used in commerce
    /// `[MessEG §37(1)]`, computed by `metering` for `[MessEV Anl. 7 Nr. 6.7]` from these
    /// facts:
    ///
    /// - **The period**: eight years for charging equipment, or the Bauartzulassung's own
    ///   `[MessEV §34(1) Nr. 2]` ([`MeteringPosture::approval_period_years`]).
    /// - **The start**: the placing on the market `[MessEG §37(1) S. 2]`, or a
    ///   [`Reverification`] — on its day, or at the end of the period before it when it
    ///   came late `[MessEV §34(1) S. 3, 4]`.
    /// - **The end**: the end of the calendar year the period arithmetically ends in
    ///   `[MessEV §34(2)]`, so a meter placed on the market in March 2018 may be used
    ///   until 31 December 2026; or the day the authority extended it to `[MessEV §35]`.
    /// - **Early end** `[MessEG §37(2)]` and **timely application** `[MessEG §38]`, which
    ///   move the first day the meter may not be used without moving the period's last
    ///   day.
    ///
    /// [`Gueltigkeit::start`] names the sentence that fixed the start,
    /// [`Gueltigkeit::end_rule`] the one that fixed the end.
    ///
    /// # Errors
    ///
    /// [`EichfristRefusal::Rule`] where `metering` refuses the facts — a zero period,
    /// disuse claimed for a verification less than a year after the previous end, an
    /// extension that is not later — and [`EichfristRefusal::StaleApplication`] for an
    /// application that predates the re-verification it would have to belong to.
    pub fn eichfrist(&self) -> Result<Gueltigkeit, EichfristRefusal> {
        let posture = &self.metering;
        let frist = posture
            .approval_period_years
            .map_or(Messgeraet::Ladeeinrichtung.eichfrist(), Eichfrist::Jahre);
        let beginn = match posture.reverification {
            Some(again) => Fristbeginn::Nacheichung {
                eichung: civil(again.on)?,
                bisheriges_ende: civil(again.previous_last_day)?,
                ungenutzt: again.unused_for_over_a_year,
            },
            None => Fristbeginn::Inverkehrbringen(civil(self.placed_on_market_date())?),
        };
        let mut span = Gueltigkeit::new(frist, beginn)?;
        // In this order: `metering` refuses an extension recorded after an
        // application, because the extension moves the deadline the
        // application was judged against.
        if let Some(day) = posture.extended_until {
            span = span.with_extension(civil(day)?)?;
        }
        if let Some(day) = posture.ended_early_on {
            span = span.ended_early(day_start(day)?);
        }
        if let Some(application) = posture.application {
            if let Some(again) = posture.reverification
                && application.applied_on <= again.on
            {
                return Err(EichfristRefusal::StaleApplication {
                    applied_on: application.applied_on,
                    reverified_on: again.on,
                });
            }
            let checked = application.checked_on.map(day_start).transpose()?;
            span = span.with_application(civil(application.applied_on)?, checked);
        }
        Ok(span)
    }

    /// The period's last day: the end of the year it arithmetically ends in
    /// `[MessEV §34(2)]`, or the day the authority extended it to
    /// `[MessEV §35]`. An early end or an application does not move it; see
    /// [`Self::verification_lapses_on`] for the day that counts.
    ///
    /// # Errors
    ///
    /// As [`Self::eichfrist`].
    pub fn verification_expires_on(&self) -> Result<Date, EichfristRefusal> {
        dated(self.eichfrist()?.last_day())
    }

    /// The last day an application for verification is timely
    /// `[MessEG §38]`: ten weeks before the period ends. Applied for by then,
    /// the meter stays in use until the authority checks it.
    ///
    /// # Errors
    ///
    /// As [`Self::eichfrist`].
    pub fn verification_application_due_on(&self) -> Result<Date, EichfristRefusal> {
        dated(self.eichfrist()?.latest_application_day())
    }

    /// The first day the meter may not be used `[MessEG §37(1)]`: the day after
    /// the period's last day, the day it ended early, or the day of the
    /// authority's check after a timely application. `None` while a timely
    /// application waits for its check.
    ///
    /// # Errors
    ///
    /// As [`Self::eichfrist`].
    pub fn verification_lapses_on(&self) -> Result<Option<Date>, EichfristRefusal> {
        self.eichfrist()?
            .end()
            .map(|end| dated(Some(berlin().to_datetime(end).date())))
            .transpose()
    }

    /// Whether the meter may be used for the whole of `on` `[MessEG §37(1)]`,
    /// judged per Berlin calendar day. A refused Eichfrist is never covered.
    #[must_use]
    pub fn verification_valid_on(&self, on: Date) -> bool {
        match (self.eichfrist(), civil(on)) {
            (Ok(span), Ok(day)) => span.covers_day(day),
            _ => false,
        }
    }

    /// `true` when the point is publicly accessible.
    #[must_use]
    pub fn is_public(&self) -> bool {
        self.accessibility == Accessibility::Public
    }

    /// Whether `[EnWG §14a]` reaches this point, and why not where it does not.
    ///
    /// Derived from the three conditions of `[BK6-22-300 Ziff. 2.4.1]`: not publicly
    /// accessible, over 4.2 kW, connected in low voltage. A depot, a workplace car park
    /// or a fleet yard can be inside; a public point is not.
    ///
    /// # Errors
    ///
    /// [`NotSteuVe`] with the condition that failed.
    pub fn steuve(&self) -> Result<(), NotSteuVe> {
        let evse_id = self.evse_id.to_string();
        if self.is_public() {
            return Err(NotSteuVe::PubliclyAccessible { evse_id });
        }
        if self.grid.capacity_kw <= STEUVE_THRESHOLD_KW {
            return Err(NotSteuVe::AtOrBelowThreshold {
                evse_id,
                capacity_kw: self.grid.capacity_kw,
            });
        }
        if self.grid.level != GridLevel::LowVoltage {
            return Err(NotSteuVe::NotLowVoltage { evse_id });
        }
        Ok(())
    }

    /// `true` when `[EnWG §14a]` reaches this point. [`Self::steuve`] gives the reason.
    #[must_use]
    pub fn is_steuve(&self) -> bool {
        self.steuve().is_ok()
    }

    /// `true` for a point of at least 50 kW — the AFIR threshold for card
    /// readers and for several reporting duties.
    #[must_use]
    pub fn is_at_least_50_kw(&self) -> bool {
        self.rated_power_kw >= Decimal::from(50)
    }

    /// The IEC 61851-1 mode this point offers.
    #[must_use]
    pub fn mode(&self) -> ChargingMode {
        match self.current_type {
            CurrentType::Dc => ChargingMode::Mode4,
            CurrentType::Ac if self.domestic_socket => ChargingMode::Mode2,
            CurrentType::Ac => ChargingMode::Mode3,
        }
    }

    /// A minimal profile for tests and fixtures: a public AC point, commissioned on the
    /// given date, with nothing enabled.
    ///
    /// Every flag defaults to the non-compliant value, so a fixture does not hide the
    /// obligation it should exercise.
    #[must_use]
    pub fn bare(evse_id: EvseId, commissioned_on: Date) -> Self {
        Self {
            evse_id,
            accessibility: Accessibility::Public,
            current_type: CurrentType::Ac,
            connectors: Vec::new(),
            reserved_for_l_category: false,
            domestic_socket: false,
            rated_power_kw: Decimal::from(11),
            commissioned_on,
            renovated_on: None,
            placed_on_market_on: None,
            became_publicly_accessible_on: None,
            grid: GridConnection::default(),
            on_ten_t: false,
            on_safe_secure_parking: false,
            requires_payment: true,
            ad_hoc_payment: AdHocPayment::None,
            offers_automatic_authentication: false,
            automatic_authentication_opt_out_offered: false,
            digitally_connected: false,
            smart_recharging_capable: false,
            fixed_cable: false,
            meets_technical_requirements: false,
            price_transparency: PriceTransparency::default(),
            // Not discriminating and owning your own hardware are the states
            // in which these duties are met or do not arise, which is what a
            // profile that claims nothing should say.
            price_conduct: PriceConduct::default(),
            ownership: Ownership::default(),
            v2g: V2gCommunication::pwm_only(),
            data: DataPublication::default(),
            registration: Registration::default(),
            metering: MeteringPosture::default(),
            quota: QuotaPosture::default(),
            mispel: MispelPosture::default(),
        }
    }
}

/// Everything an obligation may ask about a mobility service provider.
///
/// `[AFIR Art. 5(5)]`: every price component disclosed before the session, e-roaming
/// costs included, through freely available electronic means, and no extra charge for
/// cross-border e-roaming.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[allow(
    clippy::struct_excessive_bools,
    reason = "each flag is one regulatory fact"
)]
pub struct ProviderProfile {
    /// Which provider this is.
    pub party: PartyId,
    /// All price information specific to the session is made available before
    /// it starts.
    pub discloses_all_price_components: bool,
    /// …including the e-roaming costs, named separately rather than folded
    /// into the kWh price.
    pub discloses_e_roaming_costs: bool,
    /// The disclosure reaches the driver through freely available, widely
    /// supported electronic means.
    pub discloses_electronically: bool,
    /// Whether the provider adds a surcharge for cross-border e-roaming. The article
    /// forbids it, so the compliant value is `false`.
    pub surcharges_cross_border_roaming: bool,
    /// Whether the provider holds, from the operator of every meter whose values it bills
    /// on, the confirmation `[MessEG §33(2)]` requires:
    ///
    /// *"Wer Messwerte verwendet, hat sich im Rahmen seiner Möglichkeiten zu
    /// vergewissern, dass das Messgerät die gesetzlichen Anforderungen erfüllt und hat
    /// sich von der Person, die das Messgerät verwendet, bestätigen zu lassen, dass sie
    /// ihre Verpflichtungen erfüllt."*
    ///
    /// It is a document in the roaming agreement; a CDR does not carry it.
    pub holds_meter_operator_confirmation: bool,
}

impl ProviderProfile {
    /// A provider that discloses nothing — the fixture equivalent of
    /// [`ChargePointProfile::bare`].
    #[must_use]
    pub const fn bare(party: PartyId) -> Self {
        Self {
            party,
            discloses_all_price_components: false,
            discloses_e_roaming_costs: false,
            discloses_electronically: false,
            surcharges_cross_border_roaming: false,
            holds_meter_operator_confirmation: false,
        }
    }
}

/// The ten measures `[NIS2 Art. 21(2)]` lists as the floor, with the article's names in
/// its order. The measures "shall include at least the following", so all ten are
/// required.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[allow(
    clippy::struct_excessive_bools,
    reason = "each flag is one of the ten measures the article enumerates"
)]
pub struct RiskManagement {
    /// (a) Policies on risk analysis and information system security.
    pub risk_analysis_policies: bool,
    /// (b) Incident handling.
    pub incident_handling: bool,
    /// (c) Business continuity — backup management, disaster recovery, crisis
    /// management.
    pub business_continuity: bool,
    /// (d) Supply-chain security, including the security of the relationships
    /// with direct suppliers and service providers.
    pub supply_chain_security: bool,
    /// (e) Security in acquisition, development and maintenance, including
    /// vulnerability handling and disclosure.
    pub secure_development: bool,
    /// (f) Policies and procedures to assess the effectiveness of the measures.
    pub effectiveness_assessment: bool,
    /// (g) Basic cyber-hygiene practices and cybersecurity training.
    pub cyber_hygiene_and_training: bool,
    /// (h) Policies and procedures on the use of cryptography and, where
    /// appropriate, encryption.
    pub cryptography: bool,
    /// (i) Human-resources security, access-control policies and asset
    /// management.
    pub personnel_and_access_control: bool,
    /// (j) Multi-factor or continuous authentication, secured voice, video and
    /// text communication, and secured emergency communication.
    pub multi_factor_authentication: bool,
}

impl RiskManagement {
    /// Nothing in place — the state a profile that claims nothing should be in.
    #[must_use]
    pub const fn none() -> Self {
        Self {
            risk_analysis_policies: false,
            incident_handling: false,
            business_continuity: false,
            supply_chain_security: false,
            secure_development: false,
            effectiveness_assessment: false,
            cyber_hygiene_and_training: false,
            cryptography: false,
            personnel_and_access_control: false,
            multi_factor_authentication: false,
        }
    }

    /// All ten in place.
    #[must_use]
    pub const fn complete() -> Self {
        Self {
            risk_analysis_policies: true,
            incident_handling: true,
            business_continuity: true,
            supply_chain_security: true,
            secure_development: true,
            effectiveness_assessment: true,
            cyber_hygiene_and_training: true,
            cryptography: true,
            personnel_and_access_control: true,
            multi_factor_authentication: true,
        }
    }

    /// The measures that are missing, named the way the article names them.
    #[must_use]
    pub fn missing(self) -> Vec<&'static str> {
        [
            (self.risk_analysis_policies, "(a) risk analysis policies"),
            (self.incident_handling, "(b) incident handling"),
            (self.business_continuity, "(c) business continuity"),
            (self.supply_chain_security, "(d) supply-chain security"),
            (self.secure_development, "(e) secure development"),
            (
                self.effectiveness_assessment,
                "(f) effectiveness assessment",
            ),
            (
                self.cyber_hygiene_and_training,
                "(g) cyber hygiene and training",
            ),
            (self.cryptography, "(h) cryptography"),
            (
                self.personnel_and_access_control,
                "(i) personnel and access control",
            ),
            (
                self.multi_factor_authentication,
                "(j) multi-factor authentication",
            ),
        ]
        .into_iter()
        .filter_map(|(present, name)| (!present).then_some(name))
        .collect()
    }

    /// Whether all ten are in place.
    #[must_use]
    pub const fn is_complete(self) -> bool {
        self.risk_analysis_policies
            && self.incident_handling
            && self.business_continuity
            && self.supply_chain_security
            && self.secure_development
            && self.effectiveness_assessment
            && self.cyber_hygiene_and_training
            && self.cryptography
            && self.personnel_and_access_control
            && self.multi_factor_authentication
    }
}

/// Which NIS2 class an undertaking falls into.
///
/// It decides the supervision: proactive for an essential entity `[NIS2 Art. 32]`, on
/// evidence of a breach for an important one `[NIS2 Art. 33]`. Articles 20, 21 and 23
/// bind both alike.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum Nis2Class {
    /// An entity of an Annex I type that exceeds the medium-enterprise
    /// ceilings `[NIS2 Art. 3(1)]`.
    Essential,
    /// One that qualifies as medium-sized `[NIS2 Art. 3(2)]`.
    Important,
}

/// Everything a cybersecurity duty may ask about the undertaking: the company, not one of
/// its charge points or roles.
///
/// `[NIS2 Anh. I]` names *"Betreiber von Ladepunkten, die für die Verwaltung und den
/// Betrieb eines Ladepunkts zuständig sind und Endnutzern einen Aufladedienst erbringen,
/// auch im Namen und Auftrag eines Mobilitätsdienstleisters"*.
///
/// # Size decides the scope
///
/// `[NIS2 Art. 2(1)]` brings in entities that qualify as medium-sized under
/// Recommendation 2003/361/EC or exceed those ceilings, and `[NIS2 Art. 3(1)]` makes the
/// ones that exceed them essential. An SME employs fewer than 250 persons **and** has a
/// turnover of at most €50 M **and/or** a balance sheet of at most €43 M. So an
/// undertaking exceeds the ceilings with 250 or more people, **or** with a turnover above
/// €50 M **and** a balance sheet above €43 M. Turnover alone is not enough.
///
/// [`Self::exceeds_medium_ceilings`] computes that, and [`Self::qualifies_as_medium`] the
/// same for the small-enterprise ceilings (€10 M and €10 M).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[allow(
    clippy::struct_excessive_bools,
    reason = "each flag is one regulatory fact"
)]
pub struct UndertakingProfile {
    /// Which undertaking this is.
    pub party: PartyId,
    /// Headcount, as the Recommendation counts it.
    pub employees: u32,
    /// Annual turnover, in euro.
    pub annual_turnover_eur: Decimal,
    /// Annual balance-sheet total, in euro.
    pub balance_sheet_total_eur: Decimal,
    /// Whether the undertaking is responsible for the management and operation of a
    /// recharging point providing a recharging service to end users `[NIS2 Anh. I]`.
    ///
    /// `false` for a pure mobility service provider, which is not an Annex I type.
    pub operates_recharging_points: bool,
    /// Whether the undertaking places a product with digital elements on the Union market
    /// `[CRA Art. 13]`: station firmware, a CSMS, a driver app it publishes under its own
    /// name. Running third-party hardware and software does not count.
    pub places_digital_products_on_the_market: bool,
    /// Whether the undertaking has given the competent authority the details
    /// `[NIS2 Art. 3(4)]` requires.
    pub registered_with_the_authority: bool,
    /// The ten measures `[NIS2 Art. 21(2)]` requires.
    pub risk_management: RiskManagement,
    /// Whether the undertaking can send an early warning within twenty-four
    /// hours of becoming aware of a significant incident `[NIS2 Art. 23(4)]`.
    pub can_warn_within_24_hours: bool,
    /// Whether the management body has approved the risk-management measures
    /// and oversees their implementation `[NIS2 Art. 20(1)]`.
    pub management_approved_measures: bool,
    /// Whether the members of the management body attend cybersecurity
    /// training `[NIS2 Art. 20(2)]`.
    pub management_trained: bool,
    /// Whether the undertaking can report an actively exploited vulnerability
    /// to the coordinator CSIRT and ENISA within twenty-four hours
    /// `[CRA Art. 14]`.
    pub can_report_exploited_vulnerabilities: bool,
    /// Whether it operates a coordinated vulnerability disclosure policy and
    /// the rest of the vulnerability handling `[CRA Anh. I]` Part II requires.
    pub coordinated_vulnerability_disclosure: bool,
    /// Whether the products it places on the market have been through a
    /// conformity assessment and carry the CE marking `[CRA Art. 13]`.
    pub products_conformity_assessed: bool,
}

impl UndertakingProfile {
    /// An undertaking that has done nothing: the fixture equivalent of
    /// [`ChargePointProfile::bare`], and non-compliant on purpose. Its size is zero, so
    /// it is out of scope.
    #[must_use]
    pub const fn bare(party: PartyId) -> Self {
        Self {
            party,
            employees: 0,
            annual_turnover_eur: Decimal::ZERO,
            balance_sheet_total_eur: Decimal::ZERO,
            operates_recharging_points: false,
            places_digital_products_on_the_market: false,
            registered_with_the_authority: false,
            risk_management: RiskManagement::none(),
            can_warn_within_24_hours: false,
            management_approved_measures: false,
            management_trained: false,
            can_report_exploited_vulnerabilities: false,
            coordinated_vulnerability_disclosure: false,
            products_conformity_assessed: false,
        }
    }

    /// Whether the undertaking exceeds the ceilings for a medium-sized enterprise, the
    /// `[NIS2 Art. 3(1)]` test for an **essential** entity:
    /// `employees ≥ 250 OR (turnover > €50 M AND balance sheet > €43 M)`.
    #[must_use]
    pub fn exceeds_medium_ceilings(&self) -> bool {
        self.employees >= 250
            || (self.annual_turnover_eur > millions(50)
                && self.balance_sheet_total_eur > millions(43))
    }

    /// Whether it qualifies as medium-sized, the `[NIS2 Art. 3(2)]` test for an
    /// **important** entity once [`Self::exceeds_medium_ceilings`] is false:
    /// `employees ≥ 50 OR (turnover > €10 M AND balance sheet > €10 M)`.
    #[must_use]
    pub fn qualifies_as_medium(&self) -> bool {
        !self.exceeds_medium_ceilings()
            && (self.employees >= 50
                || (self.annual_turnover_eur > millions(10)
                    && self.balance_sheet_total_eur > millions(10)))
    }

    /// Which class the undertaking is in, if any.
    ///
    /// `None` for a micro or small undertaking, and for one that is not of an Annex I
    /// type. A Member State can designate a smaller entity `[NIS2 Art. 2(2)]`; that is
    /// not modelled.
    #[must_use]
    pub fn nis2_class(&self) -> Option<Nis2Class> {
        if !self.operates_recharging_points {
            return None;
        }
        if self.exceeds_medium_ceilings() {
            Some(Nis2Class::Essential)
        } else if self.qualifies_as_medium() {
            Some(Nis2Class::Important)
        } else {
            None
        }
    }

    /// Whether any NIS2 duty binds this undertaking.
    #[must_use]
    pub fn is_in_nis2_scope(&self) -> bool {
        self.nis2_class().is_some()
    }
}

/// A whole number of millions of euro, exactly.
fn millions(n: u32) -> Decimal {
    Decimal::from(n) * Decimal::from(1_000_000)
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    fn evse() -> EvseId {
        "DE*AB7*E840*6487".parse().unwrap()
    }

    #[cfg(feature = "serde")]
    #[test]
    fn a_recorded_profile_preserves_its_independent_publication_declarations() {
        use crate::obligation::{ObligationId, Status};
        // The publication object as stored before the Article 20(2) correction.
        let historical = serde_json::json!({
            "static_data": false, "dynamic_data": true, "open_api": true, "datex2": false
        });
        let mut recorded =
            serde_json::to_value(ChargePointProfile::bare(evse(), date!(2024 - 07 - 01))).unwrap();
        recorded["data"] = historical.clone();
        recorded["requires_payment"] = serde_json::Value::Bool(false);
        let point: ChargePointProfile = serde_json::from_value(recorded).unwrap();
        assert_eq!(serde_json::to_value(point.data).unwrap(), historical);
        let report = crate::obligation::assess(&point, date!(2025 - 04 - 14));
        assert_eq!(
            report.status_of(ObligationId::AfirStaticData),
            Some(Status::Failing)
        );
        assert_eq!(
            report.status_of(ObligationId::AfirDynamicData),
            Some(Status::Satisfied)
        );
    }

    #[test]
    fn a_renovation_is_a_second_birth_date_only_where_the_text_says_so() {
        let mut p = ChargePointProfile::bare(evse(), date!(2019 - 05 - 01));
        assert_eq!(p.installed_or_renovated_on(), date!(2019 - 05 - 01));
        p.renovated_on = Some(date!(2026 - 03 - 01));
        assert_eq!(p.installed_or_renovated_on(), date!(2026 - 03 - 01));
        assert_eq!(
            p.commissioned_on,
            date!(2019 - 05 - 01),
            "the deployment date is untouched: AFIR Art. 5(1) says 'deployed from', not 'renovated'"
        );
    }

    #[test]
    fn the_fifty_kilowatt_threshold_is_exact() {
        let mut p = ChargePointProfile::bare(evse(), date!(2026 - 01 - 01));
        p.rated_power_kw = Decimal::from(50);
        assert!(p.is_at_least_50_kw(), "50 kW is at least 50 kW");
        p.rated_power_kw = rust_decimal::Decimal::from_str_exact("49.999").unwrap();
        assert!(!p.is_at_least_50_kw());
    }

    #[test]
    fn a_bare_profile_is_non_compliant_on_purpose() {
        let p = ChargePointProfile::bare(evse(), date!(2026 - 01 - 01));
        assert_eq!(p.ad_hoc_payment, AdHocPayment::None);
        assert!(!p.data.datex2);
        assert!(!p.metering.signed_values);
        assert!(
            p.requires_payment,
            "…but it does charge for charging, or half the duties would not bind it"
        );
    }

    #[test]
    fn a_qr_code_qualifies_below_fifty_kilowatts_and_not_above() {
        // The same equipment, compliant on the 22 kW post and non-compliant on
        // the 150 kW charger beside it. [AFIR Art. 5(1)(c)]
        assert!(AdHocPayment::QrCode.satisfies_afir_at(Decimal::from(22)));
        assert!(!AdHocPayment::QrCode.satisfies_afir_at(Decimal::from(150)));
        assert!(!AdHocPayment::QrCode.satisfies_afir_at(Decimal::from(50)));

        // A card reader qualifies everywhere.
        assert!(AdHocPayment::CardReader.satisfies_afir_at(Decimal::from(22)));
        assert!(AdHocPayment::CardReader.satisfies_afir_at(Decimal::from(350)));

        assert!(!AdHocPayment::None.satisfies_afir_at(Decimal::from(22)));
    }

    #[test]
    fn the_mode_follows_from_the_current_and_the_socket() {
        let mut p = ChargePointProfile::bare(evse(), date!(2026 - 01 - 01));
        assert_eq!(p.mode(), ChargingMode::Mode3);
        p.domestic_socket = true;
        assert_eq!(p.mode(), ChargingMode::Mode2);
        p.current_type = CurrentType::Dc;
        assert_eq!(
            p.mode(),
            ChargingMode::Mode4,
            "a DC point is Mode 4 whatever the socket flag says"
        );
    }

    #[test]
    fn the_lsv_notification_deadline_is_two_weeks() {
        let commissioned = date!(2026 - 03 - 01);

        // Never reported at all.
        assert!(!Registration::default().is_timely_for(commissioned));
        // On the day, and on the last day of the window.
        assert!(Registration::notified_on(commissioned).is_timely_for(commissioned));
        assert!(Registration::notified_on(date!(2026 - 03 - 15)).is_timely_for(commissioned));
        // One day late is late — and § 5(3) LSV lets the regulator close the
        // point for it.
        assert!(!Registration::notified_on(date!(2026 - 03 - 16)).is_timely_for(commissioned));
    }

    #[test]
    fn pwm_is_a_fact_rather_than_an_exemption() {
        assert!(!V2gCommunication::pwm_only().is_high_level());
        assert!(V2gCommunication::both_generations().is_high_level());

        // DIN SPEC 70121 is high-level communication and not ISO 15118.
        let din = V2gCommunication::din_only();
        assert!(din.is_high_level());
        assert!(!din.is_iso15118());
        assert!(V2gCommunication::both_generations().is_iso15118());
    }
}
