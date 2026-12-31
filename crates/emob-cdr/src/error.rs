//! What can go wrong building a CDR.

use emob_core::{Direction, Energy, IdentificationStrength};
use emob_session::{AuthPath, SessionError};

/// A CDR that could not be built.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum CdrError {
    /// The session is still running.
    #[error("a CDR cannot be built from a session that has not ended")]
    SessionNotEnded,

    /// No key was given.
    #[error("a CDR needs a key: a party and an id unique within it")]
    NoKey,

    /// The meter series covers time the session does not.
    ///
    /// OCPP delivers `MeterValues` asynchronously, so a `StopTransaction` can carry a time before
    /// the last reading. `validate` blocks periods outside the session, so the builder refuses to
    /// make them.
    #[error(
        "the meter series runs {} to {} but the session ran {} to {}: a CDR cannot claim measurement outside its own window, and clamping it would invent one",
        .metered.0, .metered.1, .session.0, .session.1
    )]
    ReadingsOutsideSession {
        /// The session's own window.
        session: (time::OffsetDateTime, time::OffsetDateTime),
        /// The window the readings cover.
        metered: (time::OffsetDateTime, time::OffsetDateTime),
    },

    /// The periods do not sum to the total.
    #[error("the periods sum to {periods} but the total is {total}")]
    DoesNotConserve {
        /// What the periods add up to.
        periods: Energy,
        /// What was claimed.
        total: Energy,
    },

    /// The signed record claims a stronger identification than the
    /// authorisation path can support.
    #[error(
        "the session claims {claimed} authorisation, which supports at most {ceiling} identification, but the signed record reports {signed}"
    )]
    AuthStrengthMismatch {
        /// The path the session claims.
        claimed: AuthPath,
        /// The strongest level that path can honestly support.
        ceiling: IdentificationStrength,
        /// What the signed record states.
        signed: IdentificationStrength,
    },

    /// The meter says energy moved in a period the session says it was not charging in.
    ///
    /// The split keeps the register flat over idle intervals, so this means that the meter itself
    /// moved without any charging time.
    #[error(
        "{energy} moved in the period beginning {at}, which the session records as {} rather than charging: the meter and the state machine disagree",
        state.map_or_else(|| "not yet started".to_owned(), |s| format!("{s:?}").to_lowercase())
    )]
    EnergyWhileNotCharging {
        /// When the period began.
        at: time::OffsetDateTime,
        /// The state the session was in.
        state: Option<emob_session::SessionState>,
        /// What the meter recorded.
        energy: Energy,
    },

    /// The record claims one direction and the signed register measured the
    /// other.
    #[error(
        "the record claims {claimed} but the signed register measured {signed} [OCMF Tab. 25]: import and export never net, and one of the two is a V2G discharge"
    )]
    DirectionMismatch {
        /// What the record claims.
        claimed: Direction,
        /// What the signed OBIS register says.
        signed: Direction,
    },

    /// A record of energy fed back was to be priced as a draw.
    #[error(
        "the record is energy fed back, and a price per session, kWh drawn or minute does not apply to it: it is paid at the tariff's feed-back price"
    )]
    FedBackNotPriced,

    /// A draw was to be credited as energy fed back.
    #[error("the record is a draw, and only energy fed back is credited")]
    NotFedBack,

    /// The tariff charges for time and the signed records do not support
    /// billing a duration.
    #[error(
        "the tariff charges for {dimension:?} but the signed records do not support billing a duration: the clock was not synchronised, or a fault flagged the time. The energy is unaffected — price this session per kWh"
    )]
    DurationNotBillable {
        /// Which time dimension the tariff prices.
        dimension: emob_tariff::Dimension,
    },

    /// The signed records do not support billing the energy at all.
    #[error(
        "the signed records this record rests on do not support billing its energy [MessEG §33]: a value that does not verify does not bill"
    )]
    EnergyNotBillable,

    /// The signed records mark a tariff change inside the session `[OCMF Tab. 7, TX]`.
    ///
    /// A CDR is priced by the one version in force when the session started `[AFIR Art. 5(4)]`, so
    /// the meter contradicts the price.
    #[error(
        "the signed records mark a tariff change at {at} [OCMF Tab. 7, TX=T], inside this \
         session, and a record is priced by the one version in force when it started          [AFIR Art. 5(4)]: the station says two prices applied and this record states one.          Split the session at the change, or price it with the version history{}",
        if *on_settlement_boundary {
            ""
        } else {
            " — and note that the change did not land on a settlement-period boundary, which [PTB-A 50.7 §3.1.7.2] does not permit: one quarter hour is then under two tariffs"
        }
    )]
    SignedTariffChangeInsideSession {
        /// When the meter says the price changed.
        at: time::OffsetDateTime,
        /// Whether that instant is a quarter-hour boundary — the only place
        /// `[PTB-A 50.7 §3.1.7.2]` allows a change to take effect.
        on_settlement_boundary: bool,
    },

    /// The tariff was not in force when the session started.
    #[error(
        "tariff {tariff_id} was not in force at {at} (valid {valid_from:?} to {valid_until:?}) [AFIR Art. 5(4)]: the price has to be known to the driver before the session starts, so the version in force then is the one that governs"
    )]
    TariffNotInForce {
        /// Which tariff.
        tariff_id: String,
        /// When the session started.
        at: time::OffsetDateTime,
        /// The first instant the tariff was in force, if bounded.
        valid_from: Option<time::OffsetDateTime>,
        /// The instant it stopped, if bounded.
        valid_until: Option<time::OffsetDateTime>,
    },

    /// No version of a tariff was in force when the session started.
    #[error(
        "no version of tariff {tariff_id} was in force at {at}: a gap in a price history is an interval nothing can be priced in, and guessing a price is not a fix"
    )]
    NoTariffInForce {
        /// Which tariff.
        tariff_id: String,
        /// When the session started.
        at: time::OffsetDateTime,
    },

    /// The session could not be split.
    #[error(transparent)]
    Session(#[from] SessionError),

    /// The record's periods do not form a session a tariff can price.
    #[error("the record cannot be priced: {0}")]
    NotChargeable(#[from] emob_tariff::ChargeableError),
}
