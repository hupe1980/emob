# emob-verify

Verifies an OCMF signed meter value (Eichrecht, S.A.F.E. transparency) against a public key, in Rust or in the browser as a WebAssembly module, for receipt pages, charging apps and auditors.

[![crates.io](https://img.shields.io/crates/v/emob-verify.svg)](https://crates.io/crates/emob-verify) [![docs.rs](https://img.shields.io/docsrs/emob-verify)](https://docs.rs/emob-verify) [![MSRV 1.96](https://img.shields.io/badge/MSRV-1.96-blue)](#) [![License](https://img.shields.io/crates/l/emob-verify.svg)](#license)

```console
cargo add emob-verify
```

```rust
use emob_verify::{Verdict, check};

/// `key` is a public key as SEC1 or SPKI, in hex or Base64.
fn show(record: &str, key: &str) {
    let checked = check(record, key);
    if checked.verdict == Verdict::Verified {
        for reading in &checked.readings {
            println!("{} {} {}", reading.marker, reading.value, reading.unit);
        }
    } else {
        println!("{}", checked.verdict.sentence());
    }
}
```

`Verified` means that this key signed exactly these bytes. Whether it is the key of the meter you charged at is for the reader to compare with the label on the charge point.

On the command line, [`emob verify`](https://crates.io/crates/emob) checks a whole transparency file.

## WebAssembly

The same function behind a C ABI, without `wasm-bindgen`, npm or imports:

| Export | Meaning |
|---|---|
| `buffer(len) -> ptr` | the input buffer: the record, then the key |
| `verify(record_len, key_len) -> code` | `0` verified · `1` not verified · `2` curve not checkable here · `3` record unreadable · `4` key unreadable · `5` the key's curve is not the record's |
| `output() -> ptr`, `output_len()` | the readings, one `TX\tRV\tRU\tTM` per line |

```console
cargo build --release -p emob-verify --target wasm32-unknown-unknown
```

[Try it in your browser](https://hupe1980.github.io/emob/verify/).

## Curves

secp192r1, secp256r1, secp384r1 and secp256k1 are checked. A record signed with a brainpool curve or secp192k1 is reported as not checkable, never as passed or failed. The verdicts equal OpenSSL's on all 256 records of the S.A.F.E. reference corpus (Apache-2.0, `tests/corpus/NOTICE`).

Part of [emob](https://github.com/hupe1980/emob), an open-source EV charging platform.

## License

MIT OR Apache-2.0
