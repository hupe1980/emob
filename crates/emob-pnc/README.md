# emob-pnc

ISO 15118 Plug & Charge for the back office: validates contract certificate chains under ISO 15118-2 or ISO 15118-20 against the roots of one PKI ecosystem, checks revocation, and reads the eMAID off the certificate.

[![crates.io](https://img.shields.io/crates/v/emob-pnc.svg)](https://crates.io/crates/emob-pnc) [![docs.rs](https://img.shields.io/docsrs/emob-pnc)](https://docs.rs/emob-pnc) [![MSRV 1.96](https://img.shields.io/badge/MSRV-1.96-blue)](#) [![License](https://img.shields.io/crates/l/emob-pnc.svg)](#license)

```console
cargo add emob-pnc
```

With Plug & Charge the vehicle authorises with a certificate instead of a card. The protocol itself (EXI, messages, TLS) is [`iso15118`](https://crates.io/crates/iso15118) and runs on stations and vehicles; this crate is the platform's side.

## Example

```rust
use emob_pnc::{
    Generation, PncError, Pool, PoolId, PoolRegistry, RevocationList, TrustAnchor, verify_contract,
};

/// The contract a certificate chain (leaf first, DER) charges on.
fn contract_of(
    chain: &[&[u8]],
    root: Vec<u8>,
    revocations: &RevocationList,
    now: time::OffsetDateTime,
) -> Result<String, PncError> {
    let ecosystem = Pool::new().with(TrustAnchor::unbounded(root, "received 2026-01"));
    let pools = PoolRegistry::new().with("hubject", ecosystem);

    let contract = verify_contract(
        &pools,
        &PoolId::new("hubject"), // the ecosystem is named, never guessed
        Generation::Iso20,       // and so are the rules
        chain,
        revocations,
        now,
        None, // or Some("ABC") to accept that provider alone
    )?;
    Ok(contract.emaid.canonical())
}
```

## What it checks

- **One ecosystem at a time.** A chain is validated only against the roots of the pool you name `[V2G2-925]`. No root ships with the crate: you load yours, with a note where it came from.
- **The rules you name.** A chain for one generation is refused under the other.

  | `Generation` | Curve |
  |---|---|
  | `Iso2` | secp256r1 `[V2G2-007]` |
  | `Iso20` | secp521r1; Ed448 is refused with `PncError::UnsupportedAlgorithm` |

- **Revocation of the whole chain**, leaf and intermediates. You supply the status with the time it was compiled:

  | `Standing` | Meaning | Charges |
  |---|---|---|
  | `Good` | a fresh status does not list it | yes |
  | `Revoked` | a status lists it | no |
  | `Unknown` | no status for this issuer | no |
  | `Stale` | older than `RevocationList::fresh_for` (24 hours by default) | no |

- **The identity comes off the certificate.** The eMAID is the leaf's Common Name `[V2G2-108]`, its check digit included; a vehicle's PCID is the provisioning certificate's `[V2G2-933]`.

## API at a glance

| Item | Purpose |
|---|---|
| `PoolRegistry`, `Pool`, `PoolId`, `TrustAnchor` | ecosystems and their roots, each with an optional validity window |
| `verify_contract`, `VerifiedContract` | a contract chain and its eMAID |
| `verify_provisioning`, `VerifiedProvisioning` | an OEM provisioning chain and its PCID |
| `RevocationList`, `Withdrawals`, `Standing` | revocation |
| `ContractBook`, `Contract` | contracts by ecosystem and eMAID; `for_vehicle`, `renewals_due`, `retire_vehicle` |
| `may_publish_for` | whether a manufacturer account may act for a PCID |
| `Curves` | the ECDSA backend for `iso15118` |

No I/O, no clock, and it signs nothing. The feature `serde` (on by default) serialises the contract and pool types. The tests validate chains minted with OpenSSL.

Background: [Plug & Charge](https://hupe1980.github.io/emob/docs/plug-and-charge/). Part of [emob](https://github.com/hupe1980/emob), an open-source EV charging platform.

## License

MIT OR Apache-2.0
