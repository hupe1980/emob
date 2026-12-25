# AGENTS.md

How to work in this repository, for a coding agent. People start at
[CONTRIBUTING.md](CONTRIBUTING.md); the rules are the same.

## Build and test

```console
just doctor   # what is missing on this machine
just test     # every test in the workspace
just fuzz 60  # hostile stations and partners against csmsd and roamd, 60 s each
just lint     # clippy, warnings as errors
just fmt      # rustfmt
just ci       # everything CI runs: fmt, lint, purity, tests, desk, guards, deny, docs
just desk-check # the React desk: types, lint, tests, audit, and that dist/ is its build
just ui-check # every page in Chromium: accessibility, axe, the gallery
just demo     # the seeded estate in one command
just dev      # the ten daemons from source
```

`tools/emobtest` (the Python toolkit) builds with `just emobtest`. The receipt
verifier's WebAssembly is rebuilt with `just wasm` and committed; CI fails when it
differs.

The operator desk is `web/desk` (React). `deskd` compiles in `web/desk/dist`, which is
committed: run `just desk-build` after a change there. Its types come from
`services/deskd/desk-api.schema.json`; a changed answer is written there with
`UPDATE_SCHEMAS=1 cargo test -p deskd typed_from`.

## Rules

- **Domain crates do no I/O.** No clock, socket, file or environment in
  `crates/emob-*` except `emob` and `emob-service`; every instant is an argument
  (`just purity`).
- **No binary floats.** Money and energy are exact decimals.
- **A regulatory rule cites its source** in brackets (`[AFIR Art. 5(4)]`), indexed
  in `concepts/REFERENCES.md`.
- **A daemon's state is its journal.** A decision is a fact appended through
  `emob_service::journal`; a field that names a person is `Personal<T>`.
- **Every event is built by `cloudevent::Emitter::event`** from a catalogue entry
  in `emob-events`, with its partition key, cause and instant.
- **Refuse rather than guess.** Unknown input is refused with a reason that names it.
- **Hard cuts.** Nothing is deprecated first; a breaking change says so in
  `CHANGELOG.md`.
- **Docs are not backlogs.** READMEs and the site describe what exists, briefly.

## Never touch

- `schemas/contracts/`: the umbrella's role contracts, vendored unchanged.
- `services/csmsd/assets/emob_verify.wasm` by hand: run `just wasm`.
- `crates/emob-service/src/stack.css` and `icons.svg`: the umbrella's design
  files, copied unchanged; copy them again to update.
- `web/desk/dist/` and `web/desk/src/api/schema.ts` by hand: run `just desk-build`.
- Signed fixtures and test vectors (`*.pem`, OCMF samples, recovery fixtures).
- The gitignored folders: `concepts/`, `specs/`, `.specify/`, `FEEDBACK_*.md`.
- Secrets: `.env`, keys under `target/dev-tls/`. Never commit them.
