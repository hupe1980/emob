# emob

Check a charging session's signed meter values offline: `emob verify` reads
the transparency file a receipt hands out, and `emob mcp` offers the same check
to an AI assistant.

[![crates.io](https://img.shields.io/crates/v/emob.svg)](https://crates.io/crates/emob) [![MSRV 1.96](https://img.shields.io/badge/MSRV-1.96-blue)](#) [![License](https://img.shields.io/crates/l/emob.svg)](#license)

```console
cargo install emob
```

```console
$ emob verify transparenz-1.xml
transparenz-1.xml: 2 signed value(s)
  ✓  1  B 10.000 kWh 2026-01-02T10:00:00,000+0100 S
        verified: this key signed exactly these bytes
  ✓  2  E 25.000 kWh 2026-01-02T10:30:00,000+0100 S
        verified: this key signed exactly these bytes
2 verified, 0 not verified, 0 not checkable here
```

It reads the S.A.F.E. transparency file a receipt page offers for download and
checks every value against the key the file carries, offline, with
`emob_verify::check` — the same function the receipt page runs in the browser.

Exit status: `0` all verified · `1` one did not verify · `2` one could not be
checked here (brainpool/secp192k1, a non-OCMF value, no key) · `64` usage ·
`66` unreadable file.

The file says which key signed; whether that is the key printed on the charge
point is a comparison only the driver can make.

## `emob mcp`

Configure a local MCP host to launch the `emob` executable with the argument `mcp`. For a host using `mcpServers` configuration:

```json
{
  "mcpServers": {
    "emob": { "command": "emob", "args": ["mcp"] }
  }
}
```

Ask the host to verify one signed meter record. The `verify_meter_record` tool takes the verbatim OCMF string as `record` and the independently obtained meter key as `public_key`. Copy the public key from the charge point or another trusted source. The tool checks the signature with the same offline verifier as the receipt page. Its structured answer gives `verified`, `mismatch` or `inconclusive` and a short explanation. A mismatched key or altered signature produces `mismatch`. Unsupported curves and unreadable inputs produce `inconclusive`.

For an isolated container, configure the host command as `docker` with arguments `["run", "--rm", "-i", "--network", "none", "ghcr.io/hupe1980/emob:<version>", "mcp"]`, replacing `<version>` with the selected image tag. Keep stdin attached with `-i` and leave the terminal unallocated so the host receives the protocol bytes.

The host communicates over standard input and output. The verifier reads only the supplied strings, performs the check locally and returns the verdict without echoing the record or key. It needs no estate configuration. The record accepts up to 65,536 characters, the public key up to 1,024, and a protocol message up to 512 KiB. The MCP host's own policy determines whether it sends the supplied record to a model.

Check an installed server from another process:

```console
emobtest conformance mcp emob mcp
```

The estate tools — `demo`, `check`, `witness` and the rest — run the daemons
and live in the workspace as [`cargo xtask`](../../xtask/README.md).

## `emob security-txt`

For an operator: drafts the deployment's `security.txt` from the estate's
`[security]` section, with a `Canonical` line for every public URL the
internet reaches it on (`[portal]`, `[receipts]`, `[billing]`). Read it, sign it, and name the signed file in
`[security] file`:

```console
emob security-txt estate.toml > draft.txt
gpg --clearsign --output security.txt draft.txt
```

## License

MIT OR Apache-2.0. Part of [emob](../../README.md); see
[Run the estate](https://hupe1980.github.io/emob/docs/run-the-estate/).
