//! How an account number is shown.
//!
//! An invoice names how it is paid ([`crate::PaymentDetails`]). Collecting is the account
//! system's business, and nothing here writes a payment file.

/// An IBAN held as text — an invoice's — as a log line may show it: the
/// country and the last four, e.g. `DE…3000`.
#[must_use]
pub fn mask_iban(iban: &str) -> String {
    let compact: Vec<char> = iban.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.len() < 8 {
        return "…".to_owned();
    }
    let country: String = compact[..2].iter().collect();
    let last: String = compact[compact.len() - 4..].iter().collect();
    format!("{country}…{last}")
}

#[cfg(test)]
mod tests {
    #[test]
    fn sr_049_neither_the_iban_nor_the_debtor_name_reaches_debug() {
        let iban = "DE89370400440532013000";
        let details = [
            crate::invoice::PaymentDetails::CreditTransfer {
                iban: iban.to_owned(),
                holder: Some("Erika Mustermann".to_owned()),
            },
            crate::invoice::PaymentDetails::DirectDebit {
                mandate_reference: "MANDATE-1".to_owned(),
                creditor_identifier: "DE98ZZZ09999999999".to_owned(),
                debited_iban: iban.to_owned(),
            },
        ];
        let printed = format!("{details:?}");
        assert!(!printed.contains(iban), "{printed}");
        assert!(!printed.contains("Erika"), "{printed}");
        assert!(
            printed.contains("DE…3000"),
            "masked, still tellable apart: {printed}"
        );
        assert!(
            printed.contains("MANDATE-1"),
            "the reference is not personal: {printed}"
        );
    }
}
