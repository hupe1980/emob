# emob-verify

Verify one OCMF signed meter value (Eichrecht, S.A.F.E. transparency) against
one public key, natively or as a WebAssembly module on a receipt page — for
drivers, auditors and charging apps. It is `ocmf::verify`, the function
`emob-eichrecht` runs before a session may bill, plus the words a person reads.

[![crates.io](https://img.shields.io/crates/v/emob-verify.svg)](https://crates.io/crates/emob-verify) [![docs.rs](https://img.shields.io/docsrs/emob-verify)](https://docs.rs/emob-verify) [![MSRV 1.96](https://img.shields.io/badge/MSRV-1.96-blue)](#) [![License](https://img.shields.io/crates/l/emob-verify.svg)](#license)

```console
cargo add emob-verify
```

```rust
use emob_verify::{Verdict, check};

let checked = check(record, key);       // key: SEC1 or SPKI, hex or Base64
assert_eq!(checked.verdict, Verdict::Verified);
for reading in &checked.readings {
    println!("{} {} {}", reading.marker, reading.value, reading.unit);
}
```

- **Natively**, `emob_verify::check(record, key)` is what `emob verify <file>`
  runs over a S.A.F.E. transparency file.
- **As WebAssembly** (`just wasm`), the same function behind a C ABI that the
  receipt page `csmsd` serves at `/r/{token}` calls on the driver's own phone —
  no `wasm-bindgen`, no npm, no imports.

| Export | Meaning |
|---|---|
| `buffer(len) -> ptr` | an input buffer: the record, then the key |
| `verify(record_len, key_len) -> code` | `0` verified · `1` not verified · `2` curve not checkable here · `3` record unreadable · `4` key unreadable · `5` key/algorithm curve mismatch |
| `output() -> ptr`, `output_len()` | the readings the checked bytes state, `TX\tRV\tRU\tTM` per line |

Brainpool P256/P384 and secp192k1 have no audited pure-Rust arithmetic; a record
signed with one is reported as not checkable here, never as passed or failed.

The tests run all 256 records of the S.A.F.E. reference corpus (Apache-2.0, see
`tests/corpus/NOTICE`) and require the verdict to equal OpenSSL's and
`emob-eichrecht`'s.

## License

MIT OR Apache-2.0. Part of [emob](../../README.md).
