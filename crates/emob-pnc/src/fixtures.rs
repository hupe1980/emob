//! A V2G test PKI, minted by OpenSSL, embedded as the bytes it produced.
//!
//! # Why these and not a published pool's
//!
//! `emob-pnc` validates certificate paths, and a path validation checked only
//! against DER this repository produced is checked against its own opinions —
//! the same argument `emob-eichrecht` makes about running S.A.F.E.'s records
//! rather than its own. So every certificate here is encoded by **OpenSSL**,
//! to the same ASN.1, with the Annex F fields where Annex F says they go.
//!
//! What that is *not* is interoperability with a live ecosystem. Hubject's own
//! open test PKI is in `concepts/reference/roaming/openplugncharge-master.zip` — a real V2G
//! Root, real OEM sub-CAs and real provisioning certificates — and
//! `tests/a_contract_is_installed.rs` runs the provisioning chain against it
//! where the working copy has that archive, saying by name when it does not.
//! The archive is third-party and unlicensed for redistribution, which is why
//! it is indexed rather than embedded.
//!
//! # Re-minting
//!
//! `just pnc-fixtures`, which runs `scripts/make-test-pki.sh` and prints this
//! file. The validity windows are absolute — 2020 to 2050, and 2060 for the
//! roots — so nothing here rots and every test names the instant it judges at,
//! which is the property the whole workspace is built on.

/// Decode one of this module's certificates to DER.
///
/// # Panics
///
/// Never: every constant here is base64 this module emitted.
#[must_use]
pub fn der(pem_body: &str) -> Vec<u8> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(pem_body)
        .expect("a constant this module emitted")
}

/// The V2G root of the ecosystem this platform is connected to.
pub const ROOT: &str = concat!(
    "MIIBpzCCAU6gAwIBAgIUI7YLQlhzqRJoIxIXsJIuxqFulg4wCgYIKoZIzj0EAwIwPzES",
    "MBAGA1UECgwJZW1vYiB0ZXN0MRMwEQYKCZImiZPyLGQBGRYDVjJHMRQwEgYDVQQDDAtW",
    "MkcgUm9vdCBDQTAgFw0yMDAxMDEwMDAwMDBaGA8yMDYwMDEwMTAwMDAwMFowPzESMBAG",
    "A1UECgwJZW1vYiB0ZXN0MRMwEQYKCZImiZPyLGQBGRYDVjJHMRQwEgYDVQQDDAtWMkcg",
    "Um9vdCBDQTBZMBMGByqGSM49AgEGCCqGSM49AwEHA0IABN0Enal8B43ITuOpoW15WFhz",
    "3Qyfy7k6oTwIOqjuAitVpsWIpbO77ARKJF9kg3EXuxJ0Sz51Kp6J5cO3tIS9+CGjJjAk",
    "MBIGA1UdEwEB/wQIMAYBAf8CAQIwDgYDVR0PAQH/BAQDAgEGMAoGCCqGSM49BAMCA0cA",
    "MEQCIA59e21+Ydgir6X7gzQ1Uy1u6mAcCTLrjec9Eo+gxlydAiBVNCyg0SzWn1ydcjFM",
    "xOwGdqKGwSkQAxP4SfSXF0q5pg==",
);

/// The Mobility Operator's first sub-CA, under [`ROOT`].
pub const MO_SUB_CA_1: &str = concat!(
    "MIIBlDCCATmgAwIBAgIUZS2kKwdIdipY/PWaks4dmd92McIwCgYIKoZIzj0EAwIwPzES",
    "MBAGA1UECgwJZW1vYiB0ZXN0MRMwEQYKCZImiZPyLGQBGRYDVjJHMRQwEgYDVQQDDAtW",
    "MkcgUm9vdCBDQTAgFw0yMDAxMDEwMDAwMDBaGA8yMDUwMDEwMTAwMDAwMFowKjESMBAG",
    "A1UECgwJZW1vYiB0ZXN0MRQwEgYDVQQDDAtNTyBTdWIgQ0EgMTBZMBMGByqGSM49AgEG",
    "CCqGSM49AwEHA0IABB/YlLQsHj5F1bv9XDkvJybvmf/wOCSIgPp822DdGT2PY7gP5dSC",
    "UpIH+Eo+hhJHmFvkGdzQPyiIS03FfNXYNO6jJjAkMBIGA1UdEwEB/wQIMAYBAf8CAQEw",
    "DgYDVR0PAQH/BAQDAgEGMAoGCCqGSM49BAMCA0kAMEYCIQCSDR7fryd6GpOeo48KIc7S",
    "mmfEgvgM33M8/I4Ne0peUAIhAJYbpy/zcjMsZ4Rfzd7iFjGefgGgfLahGHaOBBdfIsdH",
);

/// Its second, which signs contracts.
pub const MO_SUB_CA_2: &str = concat!(
    "MIIBfzCCASSgAwIBAgIUTaqP6hbMznLWP6M89dsrXOeEy94wCgYIKoZIzj0EAwIwKjES",
    "MBAGA1UECgwJZW1vYiB0ZXN0MRQwEgYDVQQDDAtNTyBTdWIgQ0EgMTAgFw0yMDAxMDEw",
    "MDAwMDBaGA8yMDUwMDEwMTAwMDAwMFowKjESMBAGA1UECgwJZW1vYiB0ZXN0MRQwEgYD",
    "VQQDDAtNTyBTdWIgQ0EgMjBZMBMGByqGSM49AgEGCCqGSM49AwEHA0IABEwBKiO027sI",
    "w7boFTmaBFoC1cw6Y88bx1vmyU+APpYiWLq9Bgx6czC9VMLHIbcbNaB4ARxsAFRH8YBv",
    "d7mNeuCjJjAkMBIGA1UdEwEB/wQIMAYBAf8CAQAwDgYDVR0PAQH/BAQDAgEGMAoGCCqG",
    "SM49BAMCA0kAMEYCIQCMzMAUB2O/MPKfWnLpoaMvNV4RLV7X7fd3F2XNAfAGlwIhAPWE",
    "IuYWBxNUp8rr0zpC5TbORkBqo4JcR3qjHRz11od2",
);

/// A contract certificate — `CN=DE8AACA2B3C4D5L`, which `[V2G2-108]` makes the EMAID.
pub const CONTRACT: &str = concat!(
    "MIIBezCCASKgAwIBAgIUCGFHgDFPfItJzksokrB1o8uc+c4wCgYIKoZIzj0EAwIwKjES",
    "MBAGA1UECgwJZW1vYiB0ZXN0MRQwEgYDVQQDDAtNTyBTdWIgQ0EgMjAgFw0yMDAxMDEw",
    "MDAwMDBaGA8yMDUwMDEwMTAwMDAwMFowLjESMBAGA1UECgwJZW1vYiB0ZXN0MRgwFgYD",
    "VQQDDA9ERThBQUNBMkIzQzRENUwwWTATBgcqhkjOPQIBBggqhkjOPQMBBwNCAAQejel0",
    "IKdN0k799csif7JzveV9pPLkc2T4A/Vp7Fy50gvyD2ECn7446K9JT+TVh4BX7Hei9Kxs",
    "HrHLc+v9GXO+oyAwHjAMBgNVHRMBAf8EAjAAMA4GA1UdDwEB/wQEAwIDyDAKBggqhkjO",
    "PQQDAgNHADBEAiAWXnkyLLtiArcsZY5OlrU0t7944VHOdLwnwKI2TwIcnQIgcvBTKQ6z",
    "MoWQ52VwmsD8uj4pHeQUQOa8lKmwWW7uyXo=",
);

/// The manufacturer's first sub-CA, under [`ROOT`].
pub const OEM_SUB_CA_1: &str = concat!(
    "MIIBlDCCATqgAwIBAgIUZS2kKwdIdipY/PWaks4dmd92McMwCgYIKoZIzj0EAwIwPzES",
    "MBAGA1UECgwJZW1vYiB0ZXN0MRMwEQYKCZImiZPyLGQBGRYDVjJHMRQwEgYDVQQDDAtW",
    "MkcgUm9vdCBDQTAgFw0yMDAxMDEwMDAwMDBaGA8yMDUwMDEwMTAwMDAwMFowKzESMBAG",
    "A1UECgwJZW1vYiB0ZXN0MRUwEwYDVQQDDAxPRU0gU3ViIENBIDEwWTATBgcqhkjOPQIB",
    "BggqhkjOPQMBBwNCAATsM8uTK5VaorLXs1S2QrMZllqKEJ0K4w25rpEHSUfFIHQUKdI9",
    "dsEAWaNBO08TkQCF8zz/bL9gju380mgYjO5yoyYwJDASBgNVHRMBAf8ECDAGAQH/AgEB",
    "MA4GA1UdDwEB/wQEAwIBBjAKBggqhkjOPQQDAgNIADBFAiEAtbtwf/CygEg9Kp3nKRg0",
    "FrpEEBun+yiOzT/aLpVh6JUCIGQbL+FE+HvnSc/dyf/ZWfmgAK9zMK75pWC9SAfBU3zS",
);

/// Its second, which signs vehicles.
pub const OEM_SUB_CA_2: &str = concat!(
    "MIIBgDCCASagAwIBAgIUVOxI64FnZMINaeDCrBEVDWyMGCcwCgYIKoZIzj0EAwIwKzES",
    "MBAGA1UECgwJZW1vYiB0ZXN0MRUwEwYDVQQDDAxPRU0gU3ViIENBIDEwIBcNMjAwMTAx",
    "MDAwMDAwWhgPMjA1MDAxMDEwMDAwMDBaMCsxEjAQBgNVBAoMCWVtb2IgdGVzdDEVMBMG",
    "A1UEAwwMT0VNIFN1YiBDQSAyMFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEgguP76p3",
    "AQdnTXBKki3A0cyn497Up8GakIKX6FV14H1kV8VVLOFvtCkilOHwCruEmybzhl2Zxfew",
    "/INCOxhYFqMmMCQwEgYDVR0TAQH/BAgwBgEB/wIBADAOBgNVHQ8BAf8EBAMCAQYwCgYI",
    "KoZIzj0EAwIDSAAwRQIge7CS+DT4dpfx0ToP0pT2eCer+OfwPAaj2hVfzfzLKl0CIQCM",
    "EZU7c0lQb27o9F/hEJv+SiVLt9JJNrqy2+3KeYJMvw==",
);

/// An OEM provisioning certificate — `CN=WVW00000000000001`, which `[V2G2-933]` makes the `CertID`.
pub const PROVISIONING: &str = concat!(
    "MIIBgDCCASWgAwIBAgIUGGThwo5qjUmYAW2ijMvrvaOywGswCgYIKoZIzj0EAwIwKzES",
    "MBAGA1UECgwJZW1vYiB0ZXN0MRUwEwYDVQQDDAxPRU0gU3ViIENBIDIwIBcNMjAwMTAx",
    "MDAwMDAwWhgPMjA1MDAxMDEwMDAwMDBaMDAxEjAQBgNVBAoMCWVtb2IgdGVzdDEaMBgG",
    "A1UEAwwRV1ZXMDAwMDAwMDAwMDAwMDEwWTATBgcqhkjOPQIBBggqhkjOPQMBBwNCAARo",
    "3M8wFeda8iFSIa7z0cUyADqaANFe8wJ9BEphlpVVwJV4MabBhRV2xBYCvlhHCk0P96kA",
    "nl5YlZC32ihlQSCloyAwHjAMBgNVHRMBAf8EAjAAMA4GA1UdDwEB/wQEAwIDiDAKBggq",
    "hkjOPQQDAgNJADBGAiEAsVR0XQP47nuLVcrnMlyzco/giVrjKSJEFl2m6EdTo18CIQD0",
    "2ymxXe9JcZUmW6A4azFkt84zo4l6qz7y+cMJ4xPBEg==",
);

/// **Another ecosystem's** V2G root. The whole of R10 is that this one is not [`ROOT`].
pub const OTHER_ROOT: &str = concat!(
    "MIIBvjCCAWSgAwIBAgIUBHc9hgLr30nvOhCfiUkTt8rSCbcwCgYIKoZIzj0EAwIwSjEX",
    "MBUGA1UECgwOYW5vdGhlciBzY2hlbWUxEzARBgoJkiaJk/IsZAEZFgNWMkcxGjAYBgNV",
    "BAMMEU90aGVyIFYyRyBSb290IENBMCAXDTIwMDEwMTAwMDAwMFoYDzIwNjAwMTAxMDAw",
    "MDAwWjBKMRcwFQYDVQQKDA5hbm90aGVyIHNjaGVtZTETMBEGCgmSJomT8ixkARkWA1Yy",
    "RzEaMBgGA1UEAwwRT3RoZXIgVjJHIFJvb3QgQ0EwWTATBgcqhkjOPQIBBggqhkjOPQMB",
    "BwNCAASPyvSw+0pfCe97U5bEHE/0wTTRDszOc2XFZ+u0a4ucA8avPe5R+E7Bk1taBg0a",
    "GDupBnJPuReVSJR8O1rYwvrEoyYwJDASBgNVHRMBAf8ECDAGAQH/AgECMA4GA1UdDwEB",
    "/wQEAwIBBjAKBggqhkjOPQQDAgNIADBFAiEA3gV7NRNZ2a7hpZdC6dEU04MjVgodZCQk",
    "ENEDKUvWCLoCIEJiAxYW9rONVkf5d9S2b1s9yOPnyjOuh6j17/rtWQUw",
);

/// That ecosystem's Mobility Operator sub-CA.
pub const OTHER_MO_SUB_CA_1: &str = concat!(
    "MIIBqjCCAU+gAwIBAgIUWd47phApFB7AoeUjJnUrCT5E7BswCgYIKoZIzj0EAwIwSjEX",
    "MBUGA1UECgwOYW5vdGhlciBzY2hlbWUxEzARBgoJkiaJk/IsZAEZFgNWMkcxGjAYBgNV",
    "BAMMEU90aGVyIFYyRyBSb290IENBMCAXDTIwMDEwMTAwMDAwMFoYDzIwNTAwMTAxMDAw",
    "MDAwWjA1MRcwFQYDVQQKDA5hbm90aGVyIHNjaGVtZTEaMBgGA1UEAwwRT3RoZXIgTU8g",
    "U3ViIENBIDEwWTATBgcqhkjOPQIBBggqhkjOPQMBBwNCAASUe1PMG/dxeKc7diQ9hpH6",
    "4pSqwu46/G+Ii4Aqiy2R3YeCTgAMzqkxQT3+G6hxFwCHEce0qXyl0UDFWLQgT2zfoyYw",
    "JDASBgNVHRMBAf8ECDAGAQH/AgEBMA4GA1UdDwEB/wQEAwIBBjAKBggqhkjOPQQDAgNJ",
    "ADBGAiEA1k+Q1NXQuKOxTiNhDNdyVtwJvWYtLroyoNgLhX35F+ECIQD/l5PFWrrVijQP",
    "crJnQc81X/tpTVPc1ceUVHLj713l0A==",
);

/// A contract minted in the other ecosystem. Impeccable, and not this platform's.
pub const FOREIGN_CONTRACT: &str = concat!(
    "MIIBjDCCATKgAwIBAgIULcVjjc7c18G9SbRygswg2H0cjxEwCgYIKoZIzj0EAwIwNTEX",
    "MBUGA1UECgwOYW5vdGhlciBzY2hlbWUxGjAYBgNVBAMMEU90aGVyIE1PIFN1YiBDQSAx",
    "MCAXDTIwMDEwMTAwMDAwMFoYDzIwNTAwMTAxMDAwMDAwWjAzMRcwFQYDVQQKDA5hbm90",
    "aGVyIHNjaGVtZTEYMBYGA1UEAwwPREU4QkJDQTJCM0M0RDVNMFkwEwYHKoZIzj0CAQYI",
    "KoZIzj0DAQcDQgAEcrm5+P5k4II+BCbD9XDoTEZjpwcx0z7RLgXwD9TzPYZRSuFNaxZp",
    "z9N+2883c8WTjXAnc4Qu7Ia4owi4TAqL/KMgMB4wDAYDVR0TAQH/BAIwADAOBgNVHQ8B",
    "Af8EBAMCA8gwCgYIKoZIzj0EAwIDSAAwRQIhAIZetFXGGrvXTSM+PfsEOPrdKoTGCV6G",
    "9muTi8N25a8LAiBm3J8+xkmMnqEJboikWbRvXb5Lr+bj+852yJvstGlkGA==",
);

/// The ISO 15118-20 PKI: three ecosystems and an Ed448 one.
pub mod iso20;
