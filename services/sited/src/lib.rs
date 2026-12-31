//! `sited`: the site controller. A grid operator limits a site over EEBUS; `sited` shares
//! the power among the site's charge points and has the CSMS tell each station what it
//! may draw.
//!
//! One process runs per site, at the site: the EEBUS session is on the local network, and
//! its state must not depend on the internet. It has the site's own certificate, journal
//! and token, so a box that is lost or fails concerns one site.
//!
//! # What decides what
//!
//! | Part | Decides |
//! |---|---|
//! | `eebus`'s `ControllableSystem` | the LPC state: heartbeats, failsafe, which write is refused |
//! | `emob-eebus` | the exact power, and the state as a ceiling |
//! | `emob-smart` | what each point may draw under it |
//! | [`steer`] | which station is told what next, and what an unreachable one may be drawing |
//! | `csmsd` | the OCPP message, in the station's version |
//!
//! # When something dies
//!
//! | What | What the stations do |
//! |---|---|
//! | the control box | `sited` holds the failsafe power for its hours `[LPC-912]` `[LPC-922]` |
//! | `sited`, `csmsd` or the link between them | the leased limit ends within five minutes and each station falls to its standing limit; together those are the failsafe power |
//! | `sited` restarts | a limit in force goes on until the control box speaks |

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::pedantic)]

pub mod control;
pub mod csms;
pub mod daemon;
pub mod http;
pub mod identity;
pub mod journal;
pub mod ship;
pub mod steer;
