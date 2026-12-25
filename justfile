# emob — task runner (https://just.systems)
#
# `just` on its own lists every recipe.

set shell := ["bash", "-uc"]
set dotenv-load

# Keep in sync with rust-toolchain.toml and `rust-version` in Cargo.toml.
msrv := "1.96"

# The one version every publishable crate carries, from `[workspace.package]`.
version := `sed -n '/^\[workspace\.package\]/,/^\[/p' Cargo.toml | sed -n 's/^version *= *"\(.*\)"/\1/p' | head -1`

# 📋 List all recipes
default:
    @just --list

# ✅ Everything CI runs, in CI order
ci: fmt-check lint purity test desk-check guards deny doc
    @echo "✅ all checks passed"

# 🎨 Format the workspace
fmt:
    cargo fmt --all

# 🎨 Fail if anything is unformatted
fmt-check:
    cargo fmt --all --check

# 🔍 Clippy, warnings as errors
lint:
    cargo clippy --workspace --all-targets --all-features -- -D warnings

# A dispute about a session from two years ago is answered by replaying the
# check exactly as it ran. That is only possible while the verification path
# takes its time and its keys as arguments — the moment one of them reads a
# clock or opens a socket, the replay stops being a replay.
#
# This greps *our* source. The other half — that no dependency drags a clock, a
# socket or a database in behind it — is `cargo xtask check-graph`, under
# `just guards`, because a dependency is not our source and `emob-billing` once
# carried `uuid`/`v7` and therefore `SystemTime::now` (D181).
#
# 🧊 Enforce the "no I/O, no clock" promise of the domain crates
purity:
    #!/usr/bin/env bash
    set -uo pipefail
    pure="emob-core emob-eichrecht emob-session emob-cdr emob-billing emob-tariff emob-thg emob-ocpp emob-poi emob-roam emob-sim emob-smart emob-eebus emob-pnc"
    fail=0
    for crate in $pure; do
        [ -d "crates/$crate/src" ] || continue
        hits="$(grep -rn --include='*.rs' -E \
            'SystemTime::now|Instant::now|OffsetDateTime::now|std::(fs|env|net|process)|\bunsafe\b' \
            "crates/$crate/src" 2>/dev/null | grep -vE ':[[:space:]]*(///|//!|//)' || true)"
        if [ -n "$hits" ]; then
            echo "❌ $crate reached for ambient state:" >&2
            echo "$hits" >&2
            fail=1
        fi
    done
    [ "$fail" -eq 0 ] && echo "🧊 pure: no clock, no I/O, no unsafe in the domain crates"
    exit "$fail"

# 🧪 Every test
test:
    cargo test --workspace --all-features

# 🧪 One crate's tests
test-crate crate:
    cargo test -p {{ crate }} --all-features

# The desk's sources are web/desk; deskd compiles in web/desk/dist, which is
# committed, so a Rust build needs no Node. Rebuild it after every change there.
#
# 🖥️  Build the operator desk
desk-build:
    cd web/desk && npm ci --ignore-scripts --no-fund --no-audit && npm run -s gen && npm run -s build

# Hot reload on http://127.0.0.1:5173. `/api` goes to the deskd at `api`: that of
# `just dev` by default, or the address `just demo` prints.
#
# 🖥️  Work on the operator desk
desk-dev api="http://127.0.0.1:9587":
    cd web/desk && npm ci --ignore-scripts --no-fund --no-audit && EMOB_DESK_API="{{ api }}" npm run -s dev

# 🖥️  Types, lint, tests and advisories of the desk, and that dist/ is its build
desk-check:
    #!/usr/bin/env bash
    set -euo pipefail
    cd web/desk
    npm ci --ignore-scripts --no-fund --no-audit
    built="$(mktemp -d)"
    trap 'rm -rf "$built"' EXIT
    cp -R dist "$built/"
    npm run -s check
    npm test --silent
    npm run -s build
    diff -r "$built/dist" dist || { echo "❌ web/desk/dist was not the build of its sources — it is now: commit it" >&2; exit 1; }
    npm audit --audit-level=low

# EMOB_FUZZ_SEED picks the seed: a fixed one by default, `random` for a fresh
# one. A failure is written to target/hostile/.
# 🧨 Hostile stations against csmsd and partners against roamd, `seconds` each
fuzz seconds="60":
    EMOB_FUZZ_SECONDS={{ seconds }} cargo test -p csmsd --test hostile_stations -- --nocapture
    EMOB_FUZZ_SECONDS={{ seconds }} cargo test -p roamd --test hostile_partners -- --nocapture

# 🛡️ Workspace guards: no floats, citations, publishable manifests, wire
# spellings, unbroken sentences, self-consistent documents, public functions
# something calls, documented APIs the code still has, constructors the wire
# goes through, clean graphs
guards:
    cargo run -q -p xtask -- check-all

# 📜 Licences and advisories
deny:
    cargo deny check

# 📚 Documentation, warnings as errors
doc:
    RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --all-features

# Check every workspace member at the minimum supported Rust version.
msrv:
    cargo +{{ msrv }} check --locked --workspace --all-features

# Package and verify the working tree before committing a release.
release-check:
    cargo publish --workspace --locked --dry-run --allow-dirty
    @echo "🚢 packaging dry run passed"

# The receipt page's verifier: `emob-verify` for `wasm32-unknown-unknown`,
# compiled into `csmsd` with `include_bytes!`. Paths are remapped so the module
# is the same bytes on every machine, and CI rebuilds it and fails on a diff.
#
# 🔏 Build the in-browser verifier and measure it
wasm:
    #!/usr/bin/env bash
    # Built in the Dockerfile's pinned Rust image, at /emob, as linux/amd64, so
    # every machine produces the same bytes: cargo folds a path crate's absolute
    # location into its symbol hashes, and a different checkout path reorders
    # the code. CI rebuilds it the same way and fails on any difference.
    set -euo pipefail
    image="$(sed -n 's/^FROM \(rust:[^ ]*\) AS build$/\1/p' deploy/Dockerfile)"
    docker run --rm --platform linux/amd64 -v "$PWD":/emob -w /emob \
        -e CARGO_TARGET_DIR=/emob/target/wasm-build "$image" sh -ec '
            rustup target add wasm32-unknown-unknown >/dev/null
            commit="$(rustc -vV | sed -n "s/commit-hash: //p")"
            sysroot="$(rustc --print sysroot)"
            RUSTFLAGS="--remap-path-prefix=/usr/local/cargo=/cargo --remap-path-prefix=/emob=/emob --remap-path-prefix=$sysroot/lib/rustlib/src/rust=/rustc/$commit" \
                cargo build -q --locked -p emob-verify --target wasm32-unknown-unknown --profile wasm
            mkdir -p services/csmsd/assets
            cp target/wasm-build/wasm32-unknown-unknown/wasm/emob_verify.wasm services/csmsd/assets/emob_verify.wasm'
    raw=$(wc -c < services/csmsd/assets/emob_verify.wasm | tr -d ' ')
    gz=$(gzip -9c services/csmsd/assets/emob_verify.wasm | wc -c | tr -d ' ')
    echo "🔏 services/csmsd/assets/emob_verify.wasm: ${raw} bytes, ${gz} gzipped (budget 200000)"
    [ "$gz" -le 200000 ] || { echo "❌ over the 200 kB budget" >&2; exit 1; }

# The social card every link to the site renders as. The SVG is the source —
# a card is text and rules, and a binary is not reviewable — and Open Graph
# consumers take no SVG, so the PNG beside it is the deliverable.
#
# 🖼️  Re-render the site's social preview image
og:
    rsvg-convert -w 1200 -h 630 -f png -o site/static/og.png site/og.svg
    @echo "🖼️  site/static/og.png re-rendered from site/og.svg"

# The certificates `emob-pnc`'s tests validate paths against. Minted by OpenSSL
# rather than by anything here, because a path validation checked only against
# DER this repository produced is checked against its own opinions — and with
# absolute validity windows, so nothing rots.
#
# 🔑 Re-mint the Plug & Charge test PKI
pnc-fixtures:
    cd crates/emob-pnc && ./scripts/make-test-pki.sh
    cargo fmt -p emob-pnc

# The ten daemons and the `emob` CLI, from one Dockerfile. `docker-bake.hcl`
# carries the list, so `just images -- --print` is the answer to *what does
# this workspace ship*.
#
# `-f` is not tidiness. `bake` reads `compose.yaml` as a bake definition when it
# is not told otherwise, and that file requires the data keys — correctly, so
# that a missing secret refuses the estate rather than crash-looping one
# container. Building an **image** needs no secret, and a build that demanded
# one would teach an operator to set a throwaway value for the run that matters.
#
# 📦 Build every daemon image
images *ARGS:
    docker buildx bake -f deploy/docker-bake.hcl {{ ARGS }}

# The estate on one machine, with a volume per journal. A daemon whose journal
# is not on a volume is one whose ledger dies with the container, which is the
# whole failure the journal exists to prevent.
#
# The data and signing keys have no default and compose refuses without them:
# a key everybody has seals nothing and vouches for nothing. The listener's certificate is minted on the
# spot when there is none, because csmsd refuses a public bind without TLS.
#
# The released images of this version by default; `just up --build` builds
# them from this checkout instead.
#
# 🚀 Bring the estate up locally
up *ARGS:
    #!/usr/bin/env bash
    set -euo pipefail
    for key in CSMSD_DATA_KEY ROAMD_DATA_KEY EMPD_DATA_KEY BILLD_DATA_KEY CSMSD_SIGNING_KEY ROAMD_SIGNING_KEY EMPD_SIGNING_KEY BILLD_SIGNING_KEY POID_SIGNING_KEY POID_NAP_IDENTIFIER; do
        if [ -z "${!key:-}" ]; then
            echo "❌ $key is unset — for a fresh estate: just dev-keys > .env. For an existing journal restore its original key" >&2
            exit 1
        fi
    done
    [ -f target/dev-tls/server.pem ] || just dev-ca
    if [ "{{ ARGS }}" = "--build" ]; then
        docker compose -f deploy/compose.yaml up --build -d
    else
        VERSION="${VERSION:-{{ version }}}" docker compose -f deploy/compose.yaml up --pull missing -d
    fi
    echo "🚀 up — shells on :8080…:8087, probes and metrics on :8180…:8187, Heute on :8088, customer portal on :8089, OCPP on wss://localhost:9000"

# A throwaway CA, a loopback server certificate (127.0.0.1, ::1, localhost)
# and profile-3 client certificates for CP-1 and CP-2, with openssl, into
# target/dev-tls/ — what the demo estate's `[csms]` names. Never for a station
# anybody else can reach.
#
# 🔐 Mint the demo's TLS certificates
dev-ca:
    services/csmsd/tests/fixtures/tls/mint.sh target/dev-tls

# Every secret the example estate names, for one development machine, as
# `export` lines a `.env` holds (`just dev-keys > .env`; the justfile loads it):
# one 32-byte data key per journalled daemon, one Ed25519 seed per signing
# daemon, and a fresh value for every `*_env` the estate names — read from the
# file, so a new one is never forgotten. Losing a data key loses what it sealed
# (for empd that is crypto-erasure, on purpose). `.env` is gitignored.
#
# 🔑 Print every secret the estate needs, fresh
dev-keys estate="deploy/estate.example.toml":
    #!/usr/bin/env bash
    set -euo pipefail
    echo "# emob secrets for THIS machine only — never commit, never reuse in production."
    for key in CSMSD_DATA_KEY ROAMD_DATA_KEY EMPD_DATA_KEY BILLD_DATA_KEY CSMSD_SIGNING_KEY ROAMD_SIGNING_KEY EMPD_SIGNING_KEY BILLD_SIGNING_KEY POID_SIGNING_KEY; do
        echo "export $key=$(openssl rand -base64 32)"
    done
    grep -E '^[a-z_]*_env *= *"[A-Z0-9_]+"' "{{ estate }}" | sed -E 's/.*"([A-Z0-9_]+)".*/\1/' | sort -u | while read -r var; do
        case "$var" in
            *WEBHOOK_SECRET|*DELIVERY_SECRET|*SIGNING_SECRET) echo "export $var=whsec_$(openssl rand -base64 32)" ;;
            *) echo "export $var=$(openssl rand -hex 32)" ;;
        esac
    done
    echo "export POID_NAP_IDENTIFIER=DE-NAP-DEV"
    echo "export EMOB_ESTATE={{ estate }}"

# The ten daemons from source on loopback, against the example estate (or
# the one named: `just dev my.toml`), with the secrets in `.env` — written by
# `just dev-keys` on the first run. Checks the estate first, waits until every
# daemon is ready, prints where Heute is, and stops them all on Ctrl-C.
# Journals go to `var/` (or EMOB_JOURNAL_DIR).
#
# ▶️  Run the estate from source
dev estate="":
    #!/usr/bin/env bash
    set -euo pipefail
    [ -f .env ] || { (umask 077; just dev-keys > .env); echo "🔑 wrote .env (gitignored) — the secrets for this machine"; }
    set -a; . ./.env; set +a
    [ -z "{{ estate }}" ] || export EMOB_ESTATE="{{ estate }}"
    [ -f target/dev-tls/server.pem ] || just dev-ca
    cargo build -q --bins
    cargo build -q -p xtask --features local-idp
    target/debug/xtask check --secrets "$EMOB_ESTATE"
    export EMOB_JOURNAL_DIR="${EMOB_JOURNAL_DIR:-var}" LOG_FORMAT="${LOG_FORMAT:-text}" SITED_FAILSAFE_KW="${SITED_FAILSAFE_KW:-11}"
    mkdir -p "$EMOB_JOURNAL_DIR"
    pids=()
    trap 'kill "${pids[@]}" 2>/dev/null; wait 2>/dev/null' EXIT INT TERM
    for daemon in empd csmsd billd roamd tariffd poid sited agentd deskd portald; do
        target/debug/$daemon > "$EMOB_JOURNAL_DIR/$daemon.log" 2>&1 & pids+=($!)
    done
    # Each daemon's probes are on its operations port: the public one plus 100.
    for port in 9101 9680 9681 9682 9683 9684 9685 9686 9687 9689; do
        for _ in $(seq 100); do
            curl -fsS "http://127.0.0.1:$port/readyz" >/dev/null 2>&1 && break
            sleep 0.1
        done
        curl -fsS "http://127.0.0.1:$port/readyz" >/dev/null 2>&1 || { echo "❌ :$port is not ready — see $EMOB_JOURNAL_DIR/*.log" >&2; exit 1; }
    done
    echo "🚀 the estate runs — Portal: http://127.0.0.1:9589 · Heute: http://127.0.0.1:9587 (user: demo operator, password: \$EMOB_OPERATOR_TOKEN in .env) · OCPP: wss://127.0.0.1:9000 · logs: $EMOB_JOURNAL_DIR/*.log · Ctrl-C stops"
    wait

# The six demo services on loopback in one process: the daemons through their own
# `daemon::run`, three simulated stations on OCPP 1.6 / 2.0.1 / 2.1 over wss://
# (security profile 2), a roaming partner, a seeded morning at 60×. Prints
# Heute (signed in), a receipt and the partner's inbox, and runs until Ctrl-C.
# Every secret is minted for the run and gone with it. `just demo --check`
# plays it at full speed and asserts what it printed — CI does, on every push.
#
# No Rust toolchain? Then it runs the released `ghcr.io/hupe1980/emob-tools` image
# instead (spec 011): on the host's network, because the demo binds loopback
# only and the links it prints are the host's; as you, so the TLS key `just
# dev-ca` wrote stays yours and is mounted read-only.
#
# 🎬 Try it: the estate, three stations and a partner, in one command
demo *ARGS:
    #!/usr/bin/env bash
    set -euo pipefail
    [ -f target/dev-tls/server.pem ] || just dev-ca
    if command -v cargo >/dev/null; then
        exec cargo run -q -p xtask --features local-idp -- demo {{ ARGS }}
    fi
    command -v docker >/dev/null || { echo "❌ neither cargo nor docker — see just doctor" >&2; exit 69; }
    echo "🐳 no cargo — running ghcr.io/hupe1980/emob-tools (Ctrl-C ends it)" >&2
    tty=(); [ -t 0 ] && tty=(-it)
    mkdir -p -m 700 "$PWD/target/demo-tmp"
    exec docker run --rm ${tty[@]+"${tty[@]}"} --network host --user "$(id -u):$(id -g)" \
        -e TMPDIR="$PWD/target/demo-tmp" -v "$PWD/target/demo-tmp:$PWD/target/demo-tmp" \
        -v "$PWD/target/dev-tls:/tls:ro" ghcr.io/hupe1980/emob-tools demo --tls /tls {{ ARGS }}

# What this workspace needs, checked before something fails halfway: each
# missing tool on one line with the command that installs it. Exits non-zero
# only for a required one; screenshots, containers and the site are optional.
#
# 🩺 Check the tools this workspace needs
doctor:
    #!/usr/bin/env bash
    set -uo pipefail
    missing=0
    ok()   { printf '  ✓ %-8s %s\n' "$1" "$2"; }
    need() { printf '  ✗ %-8s %s\n' "$1" "$2"; missing=1; }
    may()  { printf '  · %-8s %s\n' "$1" "$2"; }
    want="$(sed -n 's/^channel *= *"\(.*\)"/\1/p' rust-toolchain.toml)"
    if command -v rustup >/dev/null; then
        if have="$(rustc --version 2>/dev/null)" && [[ "$have" == "rustc $want"* ]]; then ok rustc "$have"
        else need rustc "toolchain $want is not installed — rustup toolchain install $want --component rustfmt clippy"; fi
    else need rustup "Rust — curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh"; fi
    command -v cargo >/dev/null && ok cargo "$(cargo --version)" || need cargo "comes with rustup (above)"
    command -v just >/dev/null && ok just "$(just --version)" || need just "cargo install just  (or: brew install just)"
    if command -v openssl >/dev/null; then ok openssl "$(openssl version) — just dev-ca"
    else need openssl "for just dev-ca — brew install openssl  /  apt-get install openssl"; fi
    chrome="${CHROME:-}"
    for c in "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" /usr/bin/google-chrome /usr/bin/google-chrome-stable /usr/bin/chromium /usr/bin/chromium-browser; do
        [ -z "$chrome" ] && [ -x "$c" ] && chrome="$c"
    done
    [ -n "$chrome" ] && ok chrome "$chrome — just screenshots" || may chrome "optional, for just screenshots — https://www.google.com/chrome/ (or set CHROME)"
    if command -v node >/dev/null && [ "$(node -p 'process.versions.node.split(".")[0]')" -ge 22 ]; then ok node "$(node --version) — just desk-build, ui-check, screenshots"
    else may node "optional, ≥ 22.18 for just desk-build, ui-check and screenshots — brew install node  /  https://nodejs.org"; fi
    command -v docker >/dev/null && ok docker "$(docker --version) — just up" || may docker "optional, for just up — https://docs.docker.com/get-docker/"
    may db-up "not applicable — emob keeps its state in journals, not a database"
    command -v zola >/dev/null && ok zola "$(zola --version) — just site" || may zola "optional, for just site — brew install zola"
    if [ "$missing" -eq 0 ]; then echo "🩺 ready — next: just demo"; else echo "🩺 install the ✗ above, then: just demo" >&2; fi
    exit "$missing"

# The README's and the site's screenshots, from the demo at a fixed clock and
# seed: Heute light and dark at 1280 and 390 px, a billed receipt light and
# dark, a refused one, and the receipt after "Selbst prüfen" — WebP from
# Chrome's own encoder, each under 200 kB. Chrome is driven over DevTools by
# `xtask/screenshots.mjs` (Node, no npm). Fails if any page scrolls sideways at
# 320 or 390 px, or shows a token.
#
# 📸 Re-take the README's screenshots
screenshots:
    #!/usr/bin/env bash
    set -euo pipefail
    command -v node >/dev/null || { echo "❌ node is missing — see just doctor" >&2; exit 69; }
    [ -f target/dev-tls/server.pem ] || just dev-ca
    cargo build -q -p xtask --features local-idp
    links="$(mktemp -d)/links"
    target/debug/xtask demo --clock 2026-06-01T08:00Z --speed max --links "$links" > /dev/null &
    demo=$!
    trap 'kill -INT "$demo" 2>/dev/null; wait "$demo" 2>/dev/null; rm -rf "$(dirname "$links")"' EXIT
    for _ in $(seq 1 240); do
        [ -s "$links" ] && break
        kill -0 "$demo" 2>/dev/null || { echo "❌ the demo stopped — run just demo to see why" >&2; exit 1; }
        sleep 0.25
    done
    node xtask/screenshots.mjs "$links" site/static/img

# Every page a person reads — Heute, the receipt billed, refused and checked,
# the invoice page when billd serves one — in light and dark at 320 and 1280
# px, through Chrome's own accessibility tree and computed styles (no npm, so
# no axe): one h1, ordered headings, every control named, alt text, landmarks,
# a visible focus on every Tab stop, text contrast, 24×24 targets and no
# sideways scroll. Without Node or Chrome it says so and skips — except in CI,
# where a skipped gate would be a passed one (011-the-last-mile/SR-135).
# `just ui-check` passes it axe and the screenshot directory.
#
# ♿ Check the pages' accessibility
a11y *flags:
    #!/usr/bin/env bash
    set -euo pipefail
    chrome="${CHROME:-}"
    for c in "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" /usr/bin/google-chrome /usr/bin/google-chrome-stable /usr/bin/chromium /usr/bin/chromium-browser; do
        [ -z "$chrome" ] && [ -x "$c" ] && chrome="$c"
    done
    for need in node chrome; do
        if { [ "$need" = node ] && ! command -v node >/dev/null; } || { [ "$need" = chrome ] && [ -z "$chrome" ]; }; then
            if [ -n "${CI:-}" ]; then echo "❌ $need is missing — the accessibility gate cannot run" >&2; exit 69; fi
            echo "♿ skipped: $need is missing — see just doctor"; exit 0
        fi
    done
    [ -f target/dev-tls/server.pem ] || just dev-ca
    cargo build -q -p xtask --features local-idp
    links="$(mktemp -d)/links"
    target/debug/xtask demo --clock 2026-06-01T08:00Z --speed max --links "$links" > /dev/null &
    demo=$!
    trap 'kill -INT "$demo" 2>/dev/null; wait "$demo" 2>/dev/null; rm -rf "$(dirname "$links")"' EXIT
    for _ in $(seq 1 240); do
        [ -s "$links" ] && break
        kill -0 "$demo" 2>/dev/null || { echo "❌ the demo stopped — run just demo to see why" >&2; exit 1; }
        sleep 0.25
    done
    CHROME="$chrome" node xtask/screenshots.mjs "$links" --a11y --part=journeys {{ flags }} & journeys=$!
    CHROME="$chrome" node xtask/screenshots.mjs "$links" --a11y --part=pages {{ flags }} & pages=$!
    failed=0
    wait "$journeys" || failed=1
    wait "$pages" || failed=1
    exit "$failed"

# The stack design in a browser: everything `just a11y` checks, plus axe-core
# (WCAG 2.2 A and AA, zero violations) on every page and on each daemon's
# /ui/gallery in light, dark and more contrast, and Heute at 1440×900 in light
# and dark in target/ui-screenshots/. axe-core is fetched from the npm registry
# at a pinned version and checked against its digest; no npm is needed.
#
# 🎨 Check every page against the stack design, with axe
ui-check:
    #!/usr/bin/env bash
    set -euo pipefail
    axe=target/axe/4.14.1/axe.min.js
    if [ ! -f "$axe" ]; then
        mkdir -p "$(dirname "$axe")"
        tgz="$(dirname "$axe")/axe-core.tgz"
        curl -sfL -o "$tgz" https://registry.npmjs.org/axe-core/-/axe-core-4.14.1.tgz
        echo "e6b0ce02b84d892e2e33e403485e7f3d6c29e2be6df65daf44d89ba564139745  $tgz" | shasum -a 256 -c - >/dev/null \
            || { echo "❌ axe-core 4.14.1 does not match its digest" >&2; rm -f "$tgz"; exit 1; }
        tar -xzf "$tgz" -C "$(dirname "$axe")" --strip-components=1 package/axe.min.js
    fi
    just a11y --axe="$axe" --ui-shots=target/ui-screenshots

# deskd alone, against the example estate: it reads csmsd, billd and roamd at
# the addresses `[desk]` and `[services]` name, so start those (or `just demo`,
# which runs its own deskd) first. The example uses separate credentials for
# signed-in writes and background reads. deskd names any missing variable.
#
# 🖥️  Run the operator page (Heute) on http://127.0.0.1:9587/
desk:
    #!/usr/bin/env bash
    set -uo pipefail
    EMOB_ESTATE=deploy/estate.example.toml cargo run -q -p deskd

# The demo's closed months against konto itself: the released image from
# `deploy/konto/` on an in-memory database, the demo with it as its account
# system, a clerk's review and confirmation of each bill. Stops konto after.
#
# 🧾 Compare konto's bills with what emob closed, to the cent (needs Docker)
accounts:
    #!/usr/bin/env bash
    set -euo pipefail
    [ -f target/dev-tls/server.pem ] || just dev-ca
    cargo build -q -p xtask --features local-idp
    trap 'docker compose -f deploy/konto/compose.yaml down --volumes >/dev/null 2>&1' EXIT
    docker compose -f deploy/konto/compose.yaml up -d --wait --quiet-pull
    python3 -B xtask/accounts.py

# Stops what `just up` started and forgets it: the containers, their journal
# volumes, and the `just dev` journals in var/.
#
# 🛑 Stop the estate and forget its state
demo-down:
    docker compose -f deploy/compose.yaml down --volumes --remove-orphans
    rm -rf var target/demo-tmp
    @echo "🛑 down — journals forgotten"

# 🌐 Serve the documentation site locally
site:
    mkdir -p site/static/schemas && cp -R schemas/. site/static/schemas/
    mkdir -p site/static/verify && cp services/csmsd/assets/emob_verify.wasm site/static/verify/
    cd site && zola serve

# 🌐 Build the documentation site
site-build:
    mkdir -p site/static/schemas && cp -R schemas/. site/static/schemas/
    mkdir -p site/static/verify && cp services/csmsd/assets/emob_verify.wasm site/static/verify/
    cd site && zola build

# One CycloneDX bill of materials for the whole workspace — every crate and
# daemon the release ships, and everything they pull in. `cargo cyclonedx`
# writes one file per member beside its manifest, which is a directory listing,
# not an answer to *which artefact contains this crate*; so the members are
# merged into one document and the per-member files removed again. `xtask` is
# left out: it is not shipped. The release attaches this file and attests it.
#
# 🧾 Write target/sbom/emob-<version>.cdx.json
sbom:
    #!/usr/bin/env bash
    set -euo pipefail
    command -v cargo-cyclonedx >/dev/null || { echo "❌ cargo install --locked cargo-cyclonedx" >&2; exit 1; }
    cargo cyclonedx --format json --all-features --override-filename emob-sbom -q
    trap 'find crates services xtask -maxdepth 2 -name emob-sbom.json -delete' EXIT
    mkdir -p target/sbom
    out="target/sbom/emob-{{ version }}.cdx.json"
    members=($(find crates services -maxdepth 2 -name emob-sbom.json | sort))
    jq -s --arg v "{{ version }}" '{
        bomFormat: "CycloneDX", specVersion: .[0].specVersion, version: 1,
        metadata: { component: { type: "application", "bom-ref": "emob@\($v)", name: "emob", version: $v } },
        components: ([.[].metadata.component] + [.[].components[]] | unique_by(."bom-ref")),
        dependencies: ([{ ref: "emob@\($v)", dependsOn: [.[].metadata.component."bom-ref"] }] + [.[].dependencies[]] | unique_by(.ref))
      }' "${members[@]}" > "$out"
    echo "🧾 $out: ${#members[@]} workspace members, $(jq '.components | length' "$out") components"

# There is no update bot: a pin moves by hand, in a reviewed diff, and
# `cargo xtask check-actions` refuses one that names a tag. This is the list to
# move — every Action and base image, with the release its comment names.
#
# 📌 Every pinned Action and base image
pins:
    @grep -hoE 'uses: [^ ]+@[0-9a-f]{40} # .*' .github/workflows/*.yml | sed 's/uses: //' | sort -u
    @grep -E '^FROM .+@sha256:' deploy/Dockerfile | sed 's/^FROM //; s/ AS .*//'
    @sed -n 's/^ *image: \(.*@sha256:.*\)/\1/p' deploy/konto/compose.yaml

# 🐍 emobtest, the Python toolkit: build the extension into tools/emobtest/.venv,
# run its suite, lint it. Outside the Cargo workspace, so `just ci` needs no
# Python.
emobtest:
    #!/usr/bin/env bash
    set -euo pipefail
    cd tools/emobtest
    [ -d .venv ] || uv venv -q --python 3.11 .venv || uv venv -q .venv
    . .venv/bin/activate
    uv pip install -q maturin pytest ruff
    maturin develop -q --uv
    pytest -q
    ruff check . && ruff format --check .


# Check published contracts, exercise reference implementations, and negotiate MCP.
interfaces:
    #!/usr/bin/env bash
    set -euo pipefail
    if [ -z "${CI:-}" ]; then
        just emobtest
        . tools/emobtest/.venv/bin/activate
        uv pip install -q openapi-spec-validator==0.7.2
    fi
    python3 xtask/interface_contracts.py
    openapi-spec-validator schemas/openapi.json
    CI=1 just e2e
    cargo build -q --locked -p emob
    emobtest conformance mcp target/debug/emob mcp
    # Cargo exits successfully when a renamed filter selects zero tests.
    report=$(mktemp)
    trap 'rm -f "$report"' EXIT
    check_test() {
        cargo test --locked -q "$@" | tee "$report"
        grep -Eq '^test result: ok\. [1-9][0-9]* passed' "$report" || { echo "missing interface test: $*" >&2; return 1; }
    }
    check_test -p emob-service --lib recovery_requires_fresh_proof
    check_test -p csmsd --test the_estate_runs a_subscriber_outside_the_estate
    check_test -p billd --test a_month_is_closed_once a_subscriber_recovers

# 🚗 emob driven from outside: the example estate on a scratch journal; a
# 2.0.1 and a 2.1 station are onboarded through csmsd's registry, and
# emobtest's stations charge cars on all three versions over wss:// — a good
# session, a tampered and a dropped reading, a blocked card, the 2.x displays
# — asserting what csmsd billed, refused and showed. Stops the estate after;
# CI runs it on the wheel it built.
e2e:
    #!/usr/bin/env bash
    set -euo pipefail
    [ -n "${CI:-}" ] || just emobtest
    [ -f target/dev-tls/server.pem ] || just dev-ca
    cargo build -q --locked --bins
    cargo build -q --locked -p xtask --features local-idp
    cargo build -q --locked -p xtask --example retail_fixture_clock
    keys=$(mktemp)
    trap 'rm -f "$keys"' EXIT
    just dev-keys deploy/estate.example.toml > "$keys"
    source "$keys"
    [ -n "${CI:-}" ] || . tools/emobtest/.venv/bin/activate
    python3 tools/emobtest/run_estate.py
