//! The file the driver checks the bill with.
//!
//! `[MessEG §33]` requires that the affected party can check the measured value. The
//! S.A.F.E. Transparenzsoftware does that; it reads an XML container of `<value>`
//! elements, each with one signed record and the public key it verifies against.
//!
//! [`ocmf::xml`] writes the container. Do not number records with `transactionId`: the
//! verifier groups by it and demands exactly one `Transaction.Begin` and one
//! `Transaction.End` per group. A record that carries both has none.
//!
//! This module decides which records go in: only those whose signature verified against a
//! registered key, as [`Evidence`] found.

use ocmf::xml::{Values, XmlError};

use crate::evidence::Evidence;

/// The S.A.F.E. transparency container for a session's verified records, each beside the
/// key it verified against. Records that did not verify are left out.
///
/// # Errors
///
/// [`XmlError`] when a verified record cannot be re-borrowed, which cannot happen for a
/// record that already parsed once.
pub fn to_xml(evidence: &Evidence) -> Result<String, TransparencyError> {
    let parsed: Vec<_> = evidence
        .verified
        .iter()
        .map(|v| v.record.record().map(|record| (record, &v.key)))
        .collect::<Result<Vec<_>, _>>()
        .map_err(TransparencyError::Unreadable)?;

    Values::from_records(parsed.iter().map(|(record, key)| (record, Some(*key))))
        .to_xml()
        .map_err(TransparencyError::Xml)
}

/// Read a container back, for a dispute.
///
/// # Errors
///
/// [`TransparencyError::Xml`] when the document is malformed or is not a `<values>` file.
pub fn from_xml(xml: &str) -> Result<Values, TransparencyError> {
    Values::parse(xml).map_err(TransparencyError::Xml)
}

/// What can go wrong producing or reading a transparency container.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum TransparencyError {
    /// The container is malformed, or is not a `<values>` file.
    #[error(transparent)]
    Xml(XmlError),

    /// A verified record could not be re-borrowed from its own text.
    #[error("a verified record could not be read back: {0}")]
    Unreadable(ocmf::ParseError),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{ComponentRef, KeyRegistry, RegisteredKey};
    use ocmf::PublicKey;
    use p256::ecdsa::signature::hazmat::PrehashSigner;
    use time::macros::datetime;

    /// A record signed here with a real key.
    fn signed(pagination: &str, marker: &str, value: &str) -> (String, PublicKey) {
        use p256::ecdsa::SigningKey;
        use sha2::{Digest as _, Sha256};

        let signing = SigningKey::from_bytes(&[7u8; 32].into()).expect("a valid scalar");
        let payload = format!(
            r#"{{"FV":"1.0","PG":"{pagination}","MS":"M-1","IS":true,"IL":"VERIFIED","IF":[],"IT":"NONE","RD":[{{"TM":"2026-01-02T10:00:00,000+0100 S","TX":"{marker}","RV":{value},"RI":"01-00:B2.08.00*FF","RU":"kWh","EF":"","ST":"G"}}]}}"#
        );
        let digest: [u8; 32] = Sha256::digest(payload.as_bytes()).into();
        let signature: p256::ecdsa::DerSignature =
            signing.sign_prehash(&digest).expect("signing a digest");
        let text = format!(
            "OCMF|{payload}|{{\"SA\":\"ECDSA-secp256r1-SHA256\",\"SD\":\"{}\"}}",
            hex::encode(signature.as_bytes())
        );
        let key = PublicKey::from_sec1(
            ocmf::Curve::Secp256r1,
            p256::ecdsa::VerifyingKey::from(&signing)
                .to_sec1_point(false)
                .as_bytes(),
        )
        .expect("a valid key");
        (text, key)
    }

    fn evidence_of(texts: &[String], key: &PublicKey) -> Evidence {
        let mut registry = KeyRegistry::new();
        registry
            .insert(
                ComponentRef::Meter {
                    serial: "M-1".to_owned(),
                },
                RegisteredKey::unbounded(key.clone(), "test"),
            )
            .expect("one key, no overlap");
        let records: Vec<_> = texts
            .iter()
            .map(|t| ocmf::Record::parse(t).expect("a record this test signed"))
            .collect();
        Evidence::assemble(&records, &registry, datetime!(2026-01-02 10:00 +1))
    }

    #[test]
    fn the_file_holds_every_verified_record_and_the_key_it_verified_against() {
        let (begin, key) = signed("T1", "B", "10.0");
        let (end, _) = signed("T2", "E", "25.0");
        let evidence = evidence_of(&[begin.clone(), end.clone()], &key);
        assert!(evidence.is_billable(), "{:?}", evidence.problems);

        let xml = to_xml(&evidence).expect("a container");
        assert!(xml.contains(&begin), "the record goes in verbatim");
        assert!(xml.contains(&end));
        assert_eq!(from_xml(&xml).expect("readable").entries.len(), 2);

        // …and it reads back, which is what a dispute two years on needs.
        let back = from_xml(&xml).expect("the container this module wrote");
        assert_eq!(back.entries.len(), 2);
        assert_eq!(back.entries[0].signed_data, begin);
    }

    #[test]
    fn a_session_is_one_transaction_and_not_two() {
        // The verifier groups by `transactionId` and wants one begin and one end per
        // group; numbering the records `1, 2` produces a file it refuses.
        let (begin, key) = signed("T1", "B", "10.0");
        let (end, _) = signed("T2", "E", "25.0");
        let xml = to_xml(&evidence_of(&[begin, end], &key)).expect("a container");
        let back = from_xml(&xml).expect("readable");

        let ids: Vec<_> = back
            .entries
            .iter()
            .filter_map(|e| e.transaction_id.clone())
            .collect();
        assert_eq!(ids.len(), 2, "both halves carry an id");
        assert_eq!(ids[0], ids[1], "and it is the *same* id: one transaction");
    }

    #[test]
    fn a_record_that_did_not_verify_is_not_offered_as_evidence() {
        let (begin, key) = signed("T1", "B", "10.0");
        let (end, _) = signed("T2", "E", "25.0");
        // One digit of the closing register, changed after signing.
        let forged = end.replace("25.0", "99.0");

        let evidence = evidence_of(&[begin, forged], &key);
        assert!(!evidence.is_billable());
        let xml = to_xml(&evidence).expect("a container");
        assert_eq!(
            from_xml(&xml).expect("readable").entries.len(),
            1,
            "only the record that held up"
        );
        assert!(!xml.contains("99.0"));
    }
}
