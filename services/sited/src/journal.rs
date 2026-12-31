//! What `sited` keeps: each instruction with its answer, each state, each limit
//! a station was told with what it said.
//!
//! `[LPC §4.1.5]` makes the pair of instruction and answer the operator's
//! evidence, `[BK6-22-300 Anlage 1 Ziff. 7.2]` has the operator show that a
//! control command was carried out, and Ziff. 7.3 has it kept for at least two
//! years. Nothing here is ever pruned. No record names a person: a session is
//! "charging", never whose.

use std::collections::{BTreeMap, VecDeque};

use emob_core::EvseId;
use emob_service::journal::Kinded;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

/// How many entries the view shows; the export has them all.
const SHOWN: usize = 50;

/// The LPC state `[LPC §2.3.2]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LpcState {
    /// `init`: started, and the control box has not spoken yet.
    Init,
    /// `limited`: a limit is in force.
    Limited,
    /// `unlimited/controlled`: the control box is there and allows full power.
    Released,
    /// `failsafe state`: the control box is silent.
    Failsafe,
    /// `unlimited/autonomous`: silent for so long that the site runs on its own.
    Autonomous,
}

impl From<eebus::usecases::limitation::LimitationState> for LpcState {
    fn from(state: eebus::usecases::limitation::LimitationState) -> Self {
        use eebus::usecases::limitation::LimitationState as Kit;
        match state {
            Kit::Init => Self::Init,
            Kit::Limited => Self::Limited,
            Kit::UnlimitedControlled => Self::Released,
            Kit::FailsafeState => Self::Failsafe,
            Kit::UnlimitedAutonomous => Self::Autonomous,
        }
    }
}

/// A limit that a restart does not lift.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Held {
    /// The limit, in kW.
    pub kw: Decimal,
    /// When it ends by itself; `None` when only the control box ends it.
    #[serde(with = "time::serde::rfc3339::option")]
    pub until: Option<OffsetDateTime>,
}

/// The failsafe values in force.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failsafe {
    /// The power, in kW `[LPC-021]`.
    pub kw: Decimal,
    /// How long it is held, in seconds `[LPC-022]`.
    pub seconds: u64,
}

/// A fact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "event")]
pub enum Event {
    /// The controller started; `held` goes on until the control box speaks.
    Started {
        /// The limit that was in force before.
        held: Option<Held>,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: OffsetDateTime,
    },
    /// The control box wrote a limit, and this is what it was answered.
    Instructed {
        /// What it asked for, in kW; `None` for a value nobody could read.
        kw: Option<Decimal>,
        /// `false` for a release.
        active: bool,
        /// How long it is valid, in seconds.
        seconds: Option<u64>,
        /// Whether it was acknowledged (ACK).
        accepted: bool,
        /// Why not (NACK).
        reason: Option<String>,
        /// When it arrived.
        #[serde(with = "time::serde::rfc3339")]
        at: OffsetDateTime,
    },
    /// The control box wrote the failsafe values.
    FailsafeWritten {
        /// The values in force afterwards.
        failsafe: Failsafe,
        /// Whether the write was acknowledged.
        accepted: bool,
        /// Why not.
        reason: Option<String>,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: OffsetDateTime,
    },
    /// The site entered a state, or another limit in the same one.
    Entered {
        /// Which.
        state: LpcState,
        /// What the state states, in kW.
        limit_kw: Option<Decimal>,
        /// What the site keeps to: the stated limit, never below the
        /// Mindestleistung and never above the connection.
        ceiling_kw: Decimal,
        /// What a restart keeps.
        held: Option<Held>,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: OffsetDateTime,
    },
    /// The control box connected, or its connection ended.
    ControlBox {
        /// Whether it is connected.
        connected: bool,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: OffsetDateTime,
    },
    /// The CSMS answers, or does not.
    Csms {
        /// Whether it does.
        reachable: bool,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: OffsetDateTime,
    },
    /// A station was told what it may draw. Recorded when the limit or the
    /// answer differs from the last, not for every renewal.
    Told {
        /// Which station and what.
        #[serde(flatten)]
        told: Told,
        /// When it answered, or was given up on.
        #[serde(with = "time::serde::rfc3339")]
        at: OffsetDateTime,
    },
}

/// What a station was told, and what it said.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Told {
    /// Its OCPP identity.
    pub station: String,
    /// The point it is.
    pub evse: EvseId,
    /// What it may draw when nobody steers it, in kW.
    pub standing_kw: Decimal,
    /// What it may draw now, in kW; `None` when it was given its standing limit
    /// alone.
    pub now_kw: Option<Decimal>,
    /// Whether it confirmed both.
    pub confirmed: bool,
    /// Its own word, or why there is none.
    pub said: String,
}

impl Event {
    /// When it happened.
    #[must_use]
    pub const fn at(&self) -> OffsetDateTime {
        match self {
            Self::Started { at, .. }
            | Self::Instructed { at, .. }
            | Self::FailsafeWritten { at, .. }
            | Self::Entered { at, .. }
            | Self::ControlBox { at, .. }
            | Self::Csms { at, .. }
            | Self::Told { at, .. } => *at,
        }
    }
}

impl Kinded for Event {
    fn kind(&self) -> &'static str {
        match self {
            Self::Started { .. } => "started",
            Self::Instructed { .. } => "instructed",
            Self::FailsafeWritten { .. } => "failsafe_written",
            Self::Entered { .. } => "entered",
            Self::ControlBox { .. } => "control_box",
            Self::Csms { .. } => "csms",
            Self::Told { .. } => "told",
        }
    }
}

/// What the journal comes to.
#[derive(Debug, Clone, Default)]
pub struct State {
    /// The limit a restart keeps.
    pub held: Option<Held>,
    /// The failsafe values the control box wrote.
    pub failsafe: Option<Failsafe>,
    /// What each station was told last.
    pub told: BTreeMap<String, (Told, OffsetDateTime)>,
    /// When the control box was connected last, or its connection ended.
    pub control_box: Option<(bool, OffsetDateTime)>,
    /// The newest entries, newest last.
    pub recent: VecDeque<Event>,
}

/// Fold one fact.
pub fn apply(state: &mut State, event: Event) {
    match &event {
        Event::Started { held, .. } | Event::Entered { held, .. } => state.held = *held,
        Event::FailsafeWritten { failsafe, .. } => state.failsafe = Some(*failsafe),
        Event::ControlBox { connected, at } => state.control_box = Some((*connected, *at)),
        Event::Told { told, at } => {
            state.told.insert(told.station.clone(), (told.clone(), *at));
        }
        Event::Instructed { .. } | Event::Csms { .. } => {}
    }
    if state.recent.len() == SHOWN {
        state.recent.pop_front();
    }
    state.recent.push_back(event);
}
