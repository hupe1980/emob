//! Starts on one feeder: under the grid operator's limit, and not all at once.
//!
//! # Why a price signal alone is a herd
//!
//! Every car on one tariff sees the same cheap hour, so every car starts at its first
//! second. Spot-price charging overloaded the transformers of 42 % of customers at full EV
//! share in Swedish low-voltage grids, and a household power tariff still 6.9 %
//! (arXiv 2611.35944). Two things are needed, and neither is enough alone:
//!
//! - **A cap.** The grid operator names what the feeder may carry. A start is admitted only
//!   into the power that is free under it, less a margin, and a start that does not fit is
//!   refused with the free power named, never admitted at a number the station cannot hold.
//! - **A randomised delay.** A random delay per start moves the herd's edge over a window
//!   instead of one second. It is the UK's rule for smart charge points (up to 600 s by
//!   default, at most 1800 s, `[SI 2021/1467 reg. 11]`) and OCPP 2.1's `randomizedDelay`
//!   `[OCPP 2.1 K01.FR.96]`. German law prescribes none; it is a design reference here.
//!   The delay alone only moves the herd ten minutes later, which is why it comes second.
//!
//! [`admit`](Feeder::admit) is the one entry point for every start on a feeder. The random
//! draw is an argument, like every instant in this crate: a start is reproduced from its
//! draw, and [`draw`] derives one from what names the start.

use rust_decimal::Decimal;

use crate::steuve::{PHASE_VOLTS, PILOT_FLOOR_AMPS, W_PER_KW};

/// The longest randomised delay a start may get, in seconds `[SI 2021/1467 reg. 11(1)(a)]`.
pub const MAX_DELAY_SECONDS: u32 = 1800;

/// The default randomised delay window, in seconds `[SI 2021/1467 reg. 11(2)(a)]`.
pub const DEFAULT_DELAY_SECONDS: u32 = 600;

/// The highest safety margin a feeder may keep, in percent of its rating.
const MAX_MARGIN_PERCENT: u32 = 50;

/// A feeder as the grid operator limits it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct Feeder {
    id: String,
    rating_kw: Decimal,
    margin_percent: u32,
    delay_seconds: u32,
}

/// Why a feeder could not be described.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FeederError {
    /// The id is empty.
    #[error("a feeder needs an id")]
    NoId,
    /// The rating is not above zero.
    #[error("feeder {id}: a rating of {rating_kw} kW carries nothing")]
    Rating {
        /// Which feeder.
        id: String,
        /// What was given.
        rating_kw: Decimal,
    },
    /// The margin is above 50 %.
    #[error("feeder {id}: a margin of {margin_percent} % is above {MAX_MARGIN_PERCENT} %")]
    Margin {
        /// Which feeder.
        id: String,
        /// What was given.
        margin_percent: u32,
    },
    /// The delay window is longer than 1800 s.
    #[error(
        "feeder {id}: a delay window of {delay_seconds} s is longer than {MAX_DELAY_SECONDS} s [SI 2021/1467 reg. 11(1)(a)]"
    )]
    Delay {
        /// Which feeder.
        id: String,
        /// What was given.
        delay_seconds: u32,
    },
}

/// What a start on a feeder is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case", tag = "admission"))]
pub enum Admission {
    /// Start, at most at `limit_kw`, after waiting `delay_seconds`.
    Start {
        /// The most this start may draw.
        limit_kw: Decimal,
        /// How long it waits before it draws anything.
        delay_seconds: u32,
    },
    /// The feeder cannot carry this start's floor.
    Full {
        /// What is free under the feeder's limit.
        free_kw: Decimal,
        /// What the start needs at least: its 6 A floor.
        needed_kw: Decimal,
    },
}

impl Feeder {
    /// A feeder rated `rating_kw`, keeping `margin_percent` of it free, with starts delayed
    /// by up to `delay_seconds`.
    ///
    /// # Errors
    ///
    /// An empty id, a rating not above zero, a margin above 50 % or a delay window above
    /// 1800 s.
    pub fn new(
        id: &str,
        rating_kw: Decimal,
        margin_percent: u32,
        delay_seconds: u32,
    ) -> Result<Self, FeederError> {
        if id.trim().is_empty() {
            return Err(FeederError::NoId);
        }
        let id = id.trim().to_owned();
        if rating_kw <= Decimal::ZERO {
            return Err(FeederError::Rating { id, rating_kw });
        }
        if margin_percent > MAX_MARGIN_PERCENT {
            return Err(FeederError::Margin { id, margin_percent });
        }
        if delay_seconds > MAX_DELAY_SECONDS {
            return Err(FeederError::Delay { id, delay_seconds });
        }
        Ok(Self {
            id,
            rating_kw,
            margin_percent,
            delay_seconds,
        })
    }

    /// The feeder's id.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The grid operator's rating, in kW.
    #[must_use]
    pub const fn rating_kw(&self) -> Decimal {
        self.rating_kw
    }

    /// The randomised delay window, in seconds.
    #[must_use]
    pub const fn delay_seconds(&self) -> u32 {
        self.delay_seconds
    }

    /// What starts may hold together: the rating less the margin.
    #[must_use]
    pub fn usable_kw(&self) -> Decimal {
        self.rating_kw * (Decimal::ONE_HUNDRED - Decimal::from(self.margin_percent))
            / Decimal::ONE_HUNDRED
    }

    /// Admit a start that may draw up to `evse_kw` on `phases` phases, while the feeder
    /// already holds `holding_kw`.
    ///
    /// The start gets what is free, up to its EVSE's rating, and waits `draw` modulo the
    /// window plus one seconds. Free power below the start's 6 A floor is `Full`: a pilot
    /// signal below 6 A means stop, not charge slowly `[BK6-22-300 Ziff. 4.6]`.
    #[must_use]
    pub fn admit(&self, holding_kw: Decimal, evse_kw: Decimal, phases: u8, draw: u64) -> Admission {
        let free_kw = (self.usable_kw() - holding_kw).max(Decimal::ZERO);
        let needed_kw = floor_kw(phases);
        let limit_kw = free_kw.min(evse_kw);
        if limit_kw < needed_kw {
            return Admission::Full { free_kw, needed_kw };
        }
        let window = u64::from(self.delay_seconds) + 1;
        Admission::Start {
            limit_kw,
            // The remainder is below the window, which is at most 1801.
            delay_seconds: u32::try_from(draw % window).unwrap_or(self.delay_seconds),
        }
    }
}

/// The 6 A floor of a point on `phases` phases (one to three), in kW.
#[must_use]
pub fn floor_kw(phases: u8) -> Decimal {
    Decimal::from(phases.clamp(1, 3)) * PHASE_VOLTS * PILOT_FLOOR_AMPS / W_PER_KW
}

/// A draw derived from the words that name a start (the feeder, the start's id).
///
/// FNV-1a over the parts, finished by `SplitMix64`, so neighbouring ids land far apart. It is
/// a spreading function, not a secret: anyone who knows the start can predict its delay,
/// which is what makes a start reproducible in a dispute.
#[must_use]
pub fn draw(parts: &[&str]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for byte in part.bytes().chain(core::iter::once(0xff)) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }
    let mut z = hash.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kw(value: i64) -> Decimal {
        Decimal::from(value)
    }

    #[test]
    fn a_feeder_refuses_what_it_cannot_mean() {
        assert_eq!(Feeder::new(" ", kw(100), 10, 600), Err(FeederError::NoId));
        assert!(matches!(
            Feeder::new("F1", kw(0), 10, 600),
            Err(FeederError::Rating { .. })
        ));
        assert!(matches!(
            Feeder::new("F1", kw(100), 51, 600),
            Err(FeederError::Margin { .. })
        ));
        assert!(matches!(
            Feeder::new("F1", kw(100), 10, 1801),
            Err(FeederError::Delay { .. })
        ));
        assert!(Feeder::new("F1", kw(100), 50, 1800).is_ok());
    }

    #[test]
    fn a_start_gets_what_is_free_up_to_its_evse_and_waits_its_draw() {
        let feeder = Feeder::new("F1", kw(100), 10, 600).unwrap();
        assert_eq!(feeder.usable_kw(), kw(90));
        assert_eq!(
            feeder.admit(kw(80), kw(22), 3, 601),
            Admission::Start {
                limit_kw: kw(10),
                delay_seconds: 0,
            }
        );
        assert_eq!(
            feeder.admit(kw(0), kw(11), 3, 42),
            Admission::Start {
                limit_kw: kw(11),
                delay_seconds: 42,
            }
        );
    }

    #[test]
    fn a_start_whose_floor_does_not_fit_is_refused_with_what_is_free() {
        let feeder = Feeder::new("F1", kw(100), 10, 600).unwrap();
        // 4.14 kW is three-phase 6 A; 4 kW free is not enough for it.
        assert_eq!(
            feeder.admit(kw(86), kw(11), 3, 0),
            Admission::Full {
                free_kw: kw(4),
                needed_kw: Decimal::new(414, 2),
            }
        );
        // …and is enough for a single-phase car at 1.38 kW.
        assert!(matches!(
            feeder.admit(kw(86), kw(11), 1, 0),
            Admission::Start { .. }
        ));
        // Over the limit already: nothing is free, and nothing is negative.
        assert!(matches!(
            feeder.admit(kw(95), kw(11), 3, 0),
            Admission::Full { free_kw, .. } if free_kw == Decimal::ZERO
        ));
    }

    #[test]
    fn a_draw_is_the_same_for_the_same_start_and_spreads_neighbours() {
        assert_eq!(draw(&["F1", "17"]), draw(&["F1", "17"]));
        assert_ne!(draw(&["F1", "17"]), draw(&["F1", "18"]));
        // The separator keeps ["F1", "7"] and ["F17"] apart.
        assert_ne!(draw(&["F1", "7"]), draw(&["F17"]));
        let feeder = Feeder::new("F1", kw(1000), 0, 600).unwrap();
        let delays: std::collections::BTreeSet<u32> = (0..200)
            .filter_map(
                |n| match feeder.admit(kw(0), kw(11), 3, draw(&["F1", &n.to_string()])) {
                    Admission::Start { delay_seconds, .. } => Some(delay_seconds / 60),
                    Admission::Full { .. } => None,
                },
            )
            .collect();
        // 200 starts land in every full minute of the ten-minute window.
        assert!((0..10).all(|minute| delays.contains(&minute)), "{delays:?}");
    }
}
