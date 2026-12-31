# emob

Command line tool and MCP server that checks the signed meter values of an EV charging session offline: `emob verify` reads the S.A.F.E. transparency file (OCMF, Eichrecht) a driver gets with the receipt.

[![crates.io](https://img.shields.io/crates/v/emob.svg)](https://crates.io/crates/emob) [![MSRV 1.96](https://img.shields.io/badge/MSRV-1.96-blue)](#) [![License](https://img.shields.io/crates/l/emob.svg)](#license)

```console
cargo install emob
```

## `emob verify`

```console
$ emob verify transparenz-1.xml
transparenz-1.xml: 2 signed value(s)
  ✓  1  B 10.000 kWh 2026-01-02T10:00:00,000+0100 S
        verified: this key signed exactly these bytes
  ✓  2  E 25.000 kWh 2026-01-02T10:30:00,000+0100 S
        verified: this key signed exactly these bytes
2 verified, 0 not verified, 0 not checkable here
```

Each value is checked against the key in the file. Compare that key with the one printed on the charge point: only you can.

| Exit | Meaning |
|---|---|
| `0` | every value verified |
| `1` | at least one did not |
| `2` | none failed, but one could not be checked (brainpool or secp192k1, no OCMF, no key) |
| `64` | wrong usage |
| `66` | the file is unreadable or no transparency file |

## `emob mcp`

The same check as a tool for an AI assistant, over standard input and output:

```json
{
  "mcpServers": {
    "emob": { "command": "emob", "args": ["mcp"] }
  }
}
```

`verify_meter_record` takes one OCMF record and a public key and answers `verified`, `mismatch` or `inconclusive`. It opens no file and no connection. A record may have 65,536 characters, a key 1,024. Your MCP host decides whether it sends the record to a model.

In a container without network: `docker run --rm -i --network none ghcr.io/hupe1980/emob:<version> mcp`.

## For the operator of an emob platform

| Command | Does |
|---|---|
| `emob security-txt estate.toml` | drafts the deployment's `security.txt` from the estate's `[security]` section; sign it with `gpg --clearsign` and name it in `[security] file` |
| `emob subject <issuer> <sub>` | prints the id the journals and the desk hold for a person, to find who did something |
| `emob accounts import --id <id> --on <date> --total <amount> items.csv` | writes open items of another ledger (`account,key,contract,due,amount,text`) as the account system's import; refuses a file whose items do not sum to the total (exit `65`) |

The tools that run a platform are in [the repository](https://github.com/hupe1980/emob/tree/main/xtask).

Part of [emob](https://github.com/hupe1980/emob), an open-source EV charging platform: [documentation](https://hupe1980.github.io/emob/docs/).

## License

MIT OR Apache-2.0
