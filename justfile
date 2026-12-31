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

# A dispute is answered by replaying the check, so nothing on that path may read a clock or open
# a socket. This greps our source; `cargo xtask check-graph` does the same for dependencies.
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

# The sources are web/desk. deskd compiles in web/desk/dist, which is committed: rebuild it after
# every change there.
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

# 🛡️ Workspace guards: the rules no compiler checks, on code and documents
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

# The receipt page's verifier, compiled into csmsd. CI rebuilds it and fails on a different byte.
#
# 🔏 Build the in-browser verifier and measure it
wasm:
    #!/usr/bin/env bash
    # The Dockerfile's pinned Rust image, always at /emob and as linux/amd64: another path or
    # architecture gives other bytes.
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

# From the SVG beside it: Open Graph takes no SVG.
#
# 🖼️  Re-render the site's social preview image
og:
    rsvg-convert -w 1200 -h 630 -f png -o site/static/og.png site/og.svg
    @echo "🖼️  site/static/og.png re-rendered from site/og.svg"

# OpenSSL mints them, so the path validation is tested against certificates emob did not make.
#
# 🔑 Re-mint the Plug & Charge test PKI
pnc-fixtures:
    cd crates/emob-pnc && ./scripts/make-test-pki.sh
    cargo fmt -p emob-pnc

# docker-bake.hcl has the list: `just images --print` shows it. `-f` keeps bake from reading
# compose.yaml, which requires the data keys.
#
# 📦 Build every daemon image
images *ARGS:
    docker buildx bake -f deploy/docker-bake.hcl {{ ARGS }}

# One volume per journal. The keys have no default: `just dev-keys > .env` makes them. The listener's
# certificate is minted when there is none. Runs the released images of this version;
# `just up --build` builds this checkout.
#
# 🚀 Bring the estate up locally
up *ARGS:
    #!/usr/bin/env bash
    set -euo pipefail
    for key in CSMSD_DATA_KEY ROAMD_DATA_KEY EMPD_DATA_KEY BILLD_DATA_KEY CSMSD_SIGNING_KEY ROAMD_SIGNING_KEY EMPD_SIGNING_KEY BILLD_SIGNING_KEY POID_SIGNING_KEY AGENTD_SIGNING_KEY POID_NAP_IDENTIFIER; do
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
    echo "🚀 up — shells on :8080…:8086, probes and metrics on :8180…:8186, Heute on :8088, customer portal on :8089, OCPP on wss://localhost:9000"

# A CA, a loopback server certificate and client certificates for CP-1 and CP-2, in
# target/dev-tls/. Never for a station somebody else can reach.
#
# 🔐 Mint the demo's TLS certificates
dev-ca:
    services/csmsd/tests/fixtures/tls/mint.sh target/dev-tls

# For one development machine: `just dev-keys > .env`; the justfile loads it and git ignores it.
# A lost data key loses what it sealed.
#
# 🔑 Print every secret the estate needs, fresh
dev-keys estate="deploy/estate.example.toml":
    #!/usr/bin/env bash
    set -euo pipefail
    echo "# emob secrets for THIS machine only — never commit, never reuse in production."
    for key in CSMSD_DATA_KEY ROAMD_DATA_KEY EMPD_DATA_KEY BILLD_DATA_KEY CSMSD_SIGNING_KEY ROAMD_SIGNING_KEY EMPD_SIGNING_KEY BILLD_SIGNING_KEY POID_SIGNING_KEY AGENTD_SIGNING_KEY SITED_SIGNING_KEY; do
        echo "export $key=$(openssl rand -base64 32)"
    done
    grep -E '^[a-z_]*_env *= *"[A-Z0-9_]+"' "{{ estate }}" | sed -E 's/.*"([A-Z0-9_]+)".*/\1/' | sort -u | while read -r var; do
        case "$var" in
            *WEBHOOK_SECRET|*DELIVERY_SECRET|*SIGNING_SECRET) echo "export $var=whsec_$(openssl rand -base64 32)" ;;
            *_SIGNING_KEY) echo "export $var=$(openssl rand -base64 32)" ;;
            *) echo "export $var=$(openssl rand -hex 32)" ;;
        esac
    done
    echo "export POID_NAP_IDENTIFIER=DE-NAP-DEV"
    echo "export EMOB_ESTATE={{ estate }}"

# On loopback, against the example estate or `just dev my.toml`, with the secrets in .env, made on
# the first run. An estate that names the example provider signs in at a local one. Journals go to
# var/ or EMOB_JOURNAL_DIR.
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
    pids=()
    trap 'kill "${pids[@]}" 2>/dev/null; wait 2>/dev/null' EXIT INT TERM
    if grep -q '"https://id.example/' "$EMOB_ESTATE"; then
        # Beside target/dev-tls/, which the example names relative to itself.
        sed -E 's#https://id\.example/realms/[a-z]+#http://127.0.0.1:9592#' "$EMOB_ESTATE" > target/dev-estate.toml
        export EMOB_ESTATE=target/dev-estate.toml EMOB_DESK_CLIENT_SECRET=local-idp-secret EMOB_PORTAL_CLIENT_SECRET=local-idp-secret
        agents=()
        for agent in station_recovery evidence_triage tariff_review compliance_sweep invoice_correction; do
            agents+=(--agent "$agent")
            export "$(echo "$agent" | tr a-z A-Z)_CLIENT_SECRET=local-idp-secret"
        done
        # The public half of each agent's own key, in place of the example's.
        target/debug/agentd keys | while read -r agent key; do
            sed -i.bak -E "/^name = \"$agent\"/,/^public_key/s#^public_key = .*#public_key = \"$key\"#" "$EMOB_ESTATE" && rm "$EMOB_ESTATE.bak"
        done
        target/debug/xtask idp --listen 127.0.0.1:9592 --portal http://127.0.0.1:9589 --desk http://127.0.0.1:9587 "${agents[@]}" >/dev/null & pids+=($!)
    fi
    daemons=(empd csmsd billd roamd tariffd poid agentd deskd portald) ports=(9101 9680 9681 9682 9683 9684 9685 9687 9689)
    if grep -q '^\[\[sites\]\]' "$EMOB_ESTATE"; then
        daemons+=(sited) ports+=(9686)
    fi
    simulated=
    if [ "$EMOB_ESTATE" = target/dev-estate.toml ] && grep -q 'control_box_ski = "0000 ' "$EMOB_ESTATE"; then
        # The example names no control box: this one is simulated.
        cargo build -q -p sited --example control_box
        simulated="$(target/debug/examples/control_box identity target/dev-tls/control-box)"
        sed -i.bak "s/control_box_ski = \"0000 .*\"/control_box_ski = \"$simulated\"/" "$EMOB_ESTATE" && rm "$EMOB_ESTATE.bak"
    fi
    target/debug/xtask check --secrets "$EMOB_ESTATE"
    export EMOB_JOURNAL_DIR="${EMOB_JOURNAL_DIR:-var}" LOG_FORMAT="${LOG_FORMAT:-text}"
    mkdir -p "$EMOB_JOURNAL_DIR"
    ski=
    [[ " ${daemons[*]} " != *" sited "* ]] || ski="$(target/debug/sited identity | sed -n 's/^SKI  *//p')"
    for daemon in "${daemons[@]}"; do
        target/debug/$daemon > "$EMOB_JOURNAL_DIR/$daemon.log" 2>&1 & pids+=($!)
    done
    # Each daemon's probes are on its operations port: the public one plus 100.
    for port in "${ports[@]}"; do
        for _ in $(seq 100); do
            curl -fsS "http://127.0.0.1:$port/readyz" >/dev/null 2>&1 && break
            sleep 0.1
        done
        curl -fsS "http://127.0.0.1:$port/readyz" >/dev/null 2>&1 || { echo "❌ :$port is not ready — see $EMOB_JOURNAL_DIR/*.log" >&2; exit 1; }
    done
    if [ -n "$simulated" ]; then
        rm -f target/control-box && mkfifo target/control-box
        target/debug/examples/control_box target/dev-tls/control-box "$ski" 127.0.0.1:4712 <>target/control-box > "$EMOB_JOURNAL_DIR/control-box.log" 2>&1 & pids+=($!)
        echo "⚡ the grid operator is simulated — echo 4.2 > target/control-box limits the Betriebshof, free releases it, silent cuts the line"
    fi
    echo "🚀 the estate runs — Portal: http://127.0.0.1:9589 · Heute: http://127.0.0.1:9587 (sign in as Ada, or as Ben who only reads) · OCPP: wss://127.0.0.1:9000 · logs: $EMOB_JOURNAL_DIR/*.log · Ctrl-C stops"
    wait

# One process on loopback, at 60×, until Ctrl-C; `just demo --check` plays it at full speed and
# checks what it printed. Without a Rust toolchain it runs the released emob-tools image, on the
# host's network because the demo binds loopback only.
#
# 🎬 Try it: the estate, three stations and two partners, in one command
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

# Each missing tool with the command that installs it. Fails only for a required one.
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

# From the demo at a fixed clock and seed, light and dark, through Chrome (Node, no npm). Fails when
# a page scrolls sideways or shows a token.
#
# 📸 Re-take the README's and the site's screenshots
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

# Light and dark, 320 and 1280 px, through Chrome's own accessibility tree. Without Node or Chrome
# it skips, except in CI, where that is a failure.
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

# Everything `just a11y` checks, plus axe-core (WCAG 2.2 A and AA) on every page and each daemon's
# /ui/gallery. axe-core is fetched at a pinned version and digest.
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

# deskd alone: start csmsd, billd and roamd first. Staff sign in at the provider `[staff]` names;
# `just dev` brings a local one.
#
# 🖥️  Run the operator desk on http://127.0.0.1:9587/
desk:
    #!/usr/bin/env bash
    set -uo pipefail
    EMOB_ESTATE=deploy/estate.example.toml cargo run -q -p deskd

# The released konto from deploy/konto/ on an in-memory database, stopped afterwards.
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

# Deletes the containers, their journal volumes and the `just dev` journals in var/.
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

# `cargo cyclonedx` writes one file per member; they are merged into one. xtask is left out: it is
# not shipped.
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

# Pins move by hand; `cargo xtask check-actions` refuses one that names a tag.
#
# 📌 Every pinned Action and base image
pins:
    @grep -hoE 'uses: [^ ]+@[0-9a-f]{40} # .*' .github/workflows/*.yml | sed 's/uses: //' | sort -u
    @grep -E '^FROM .+@sha256:' deploy/Dockerfile | sed 's/^FROM //; s/ AS .*//'
    @sed -n 's/^ *image: \(.*@sha256:.*\)/\1/p' deploy/konto/compose.yaml

# Builds the extension into tools/emobtest/.venv. Outside the Cargo workspace, so `just ci` needs
# no Python.
#
# 🐍 Build, test and lint emobtest, the Python toolkit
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


# 🔌 Check the published contracts against the reference implementations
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

# The example estate on a scratch journal, driven by emobtest over OCPP 1.6, 2.0.1 and 2.1, stopped
# afterwards.
#
# 🚗 Test emob from outside, end to end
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
