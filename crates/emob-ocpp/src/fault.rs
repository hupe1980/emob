//! What to do about a fault a station names.
//!
//! OCPP 1.6 sends an error code with every status `[OCPP 1.6 §7.6]`. Only the listed codes may
//! be tried with a restart or an unlock. Every other word, a new or a vendor's one included,
//! needs a person: a restart could hide a fault of the installation that endangers somebody.

/// What a named fault calls for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Remedy {
    /// Restart the station: a component of its own is stuck.
    Reset,
    /// Release the connector: its lock is stuck.
    Unlock,
    /// Somebody looks at it: nothing is sent.
    Person,
}

impl Remedy {
    /// The remedy for the error code `code`, as OCPP 1.6 spells it.
    #[must_use]
    pub fn of(code: &str) -> Self {
        match code {
            "EVCommunicationError" | "InternalError" | "ReaderFailure" => Self::Reset,
            "ConnectorLockFailure" => Self::Unlock,
            _ => Self::Person,
        }
    }

    /// The remedy in one word: `reset`, `unlock` or `person`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Reset => "reset",
            Self::Unlock => "unlock",
            Self::Person => "person",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 071-agents-do-the-work/SR-496
    #[test]
    fn sr_496_a_fault_of_the_installation_or_an_unknown_one_is_a_persons() {
        for code in [
            "GroundFailure",
            "HighTemperature",
            "LocalListConflict",
            "OtherError",
            "OverCurrentFailure",
            "OverVoltage",
            "PowerMeterFailure",
            "PowerSwitchFailure",
            "ResetFailure",
            "UnderVoltage",
            "WeakSignal",
            "",
            "EmergencyStop",
            "internalerror",
        ] {
            assert_eq!(Remedy::of(code), Remedy::Person, "{code}");
        }
        assert_eq!(Remedy::of("InternalError"), Remedy::Reset);
        assert_eq!(Remedy::of("ConnectorLockFailure"), Remedy::Unlock);
    }
}
