//! `agentd` runs emob's agents.
//!
//! An agent is a manifest in `agents/` and the code behind it. `agentd` wakes
//! it by an event or an interval, runs it durably, and keeps what it did, what
//! it prepared and what a person has to do.
//!
//! What an agent may do is in its manifest and is checked twice: here before a
//! call leaves, and by the service that owns the effect, which knows the agent
//! by its own token. `csmsd` refuses a reset while somebody charges, and
//! `billd` keeps a proposal that a person confirms.
//!
//! | Module | Purpose |
//! |---|---|
//! | [`manifest`] | the agents emob brings, and the check of their files |
//! | [`skills`] | what each of them does |
//! | [`worker`] | the runs, the reviews, the switch |
//! | [`webhook`] | the events that wake them |
//! | [`gate`] | their calls to the services |
//! | [`ledger`] | the signed journal |
//! | [`read`] | what the desk reads |

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::pedantic)]

pub mod daemon;
pub mod estate;
pub mod finding;
pub mod gate;
pub mod ledger;
pub mod manifest;
pub mod read;
pub mod skills;
pub mod webhook;
pub mod worker;
