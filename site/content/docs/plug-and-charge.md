+++
title = "Plug & Charge: ISO 15118-2 and -20 in the CSMS"
weight = 9
description = "How emob's CSMS checks ISO 15118 contract certificates from OCPP Authorize: PKI roots per pool, eMAID, revocation, OCSP relay, and the limits."

[extra]
nav = "Plug & Charge"
+++

With Plug & Charge (ISO 15118) a driver plugs in and charges without a card: the car presents a contract certificate, and the CSMS checks it. `csmsd` does this for ISO 15118-2 and -20, against the PKI roots you configure.

New and comprehensively renovated public AC points must support ISO 15118 from 8 January 2026 `[DA-656 Anh. 2.1.1]`. From 1 January 2027, points with automatic authentication must support both -2 and -20 `[DA-656 Anh. 2.1.2]`.

## How does csmsd authorise a Plug & Charge contract?

The station forwards the car's certificate chain in OCPP `Authorize`. Name the PKI pools you accept:

```toml
[[csms.plug_and_charge]]
pool  = "hubject"
roots = ["pki/hubject-v2g-root.pem", "pki/hubject-v2g-root-20.pem"]
ocsp  = ["http://ocsp.example-pool.com/"]   # optional
```

1. `csmsd` tries the chain in each pool, by the rules of -20 and then of -2. It must pass one of them whole.
2. The eMAID is read from the certificate `[V2G2-108]` and must equal the token the station sent.
3. The contract's provider then decides, as for a card.

A refused chain gets `Invalid` with a `certificateStatus` (`CertificateExpired`, `CertificateRevoked`, `SignatureError`, `CertChainError`) and never reaches the provider. A contract the provider blocked gets `ContractCancelled`. Without a pool every chain is refused. A station that checked the chain itself sends only the eMAID, which is handled like a card.

The journal keeps the pool, the root and the expiry date, so a disputed session can be explained.

## Why roots belong to a pool

Several Plug & Charge ecosystems exist, and a contract from a foreign one can be perfectly valid: every signature holds, but its driver has no contract you can bill. `[V2G2-925]` therefore asks for the right root, not any root. emob has no global trust store and ships no production root; each pool names its own.

| | ISO 15118-2 | ISO 15118-20 |
|---|---|---|
| Curve | secp256r1 `[V2G2-007]` | secp521r1 |
| Ed448 | refused | allowed by the standard, refused by emob |

## Revocation

`csmsd` itself fetches no revocation status for contracts: the provider's answer decides. A station that staples OCSP for its own handshake asks with `GetCertificateStatus`. `csmsd` relays that request only to responders listed under `ocsp`, follows no redirect and waits at most five seconds. Without `ocsp`, the answer is `Failed`.

## In Rust: `emob-pnc`

[`emob-pnc`](https://crates.io/crates/emob-pnc) has no I/O and no clock: you pass the certificates, the revocation status and the instant.

```rust
use emob_pnc::{Generation, Pool, PoolId, PoolRegistry, TrustAnchor, verify_contract};

let platform = PoolRegistry::new()
    .with("hubject-ccp", Pool::new().with(TrustAnchor::unbounded(root, "over OFTP2")));

verify_contract(&platform, &PoolId::new("hubject-ccp"), Generation::Iso2, &chain, &revocations, at, None)?;
```

Revocation has four answers, not two: `Good`, `Revoked`, `Unknown` (nothing is known about the issuer) and `Stale` (the status is too old). A car can hold several contracts, so `ContractBook` is keyed by pool and eMAID.

The tests use certificates made by OpenSSL and, where present, Hubject's public test PKI. EXI, the message sets and the sessions are in [`iso15118`](https://crates.io/crates/iso15118).

## Limits

- emob never issues a contract certificate, and it does not call the provisioning services of the OPCP pools.
- A relay attack, in which a car's signed authorisation is used at another station, cannot be seen by a CSMS (Löw et al., *Charge It to My Neighbor*, USENIX VehicleSec 2026). The journal shows where each contract was used.

**Related:** [OCPP](@/docs/ocpp.md) · [Roaming](@/docs/roaming.md) · [Compliance](@/docs/compliance.md)
