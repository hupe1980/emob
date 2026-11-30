# Every daemon, one build.
#
# `docker buildx bake` builds the daemon images from the one Dockerfile, each
# with its own `DAEMON` build argument. The list is here rather than in a shell
# loop so that `bake --print` is the answer to *what does this workspace ship*.
#
# The release workflow's `images` job runs this file on a `v*` tag with
# `VERSION` set from the tag, pushes to ghcr.io and lets BuildKit attach its
# provenance. One platform, `linux/amd64`: an arm64 build of the Rust daemons
# under emulation costs hours per release, and nobody has asked for one yet.

variable "REGISTRY" {
  default = "ghcr.io/hupe1980"
}

variable "VERSION" {
  default = "dev"
}

variable "DAEMONS" {
  default = ["csmsd", "roamd", "billd", "empd", "poid", "tarifd", "sited", "agentd", "deskd", "portald", "accountingd"]
}

group "default" {
  targets = ["daemons", "emob", "tools"]
}

target "daemons" {
  name       = item
  matrix     = { item = DAEMONS }
  dockerfile = "Dockerfile"
  context    = "."
  args       = { DAEMON = item }
  tags       = [
    "${REGISTRY}/emob-${item}:${VERSION}",
    "${REGISTRY}/emob-${item}:latest",
  ]
  platforms  = ["linux/amd64"]
  labels = {
    "org.opencontainers.image.source"      = "https://github.com/hupe1980/emob"
    "org.opencontainers.image.licenses"    = "MIT OR Apache-2.0"
    "org.opencontainers.image.title"       = "emob-${item}"
    "org.opencontainers.image.description" = "emob — the e-mobility operating stack: ${item}"
  }
}

# `emob` — the published CLI: `emob verify`, `emob mcp` (the release probes
# its MCP server with no network). Same Dockerfile, same pinned bases, same
# release job and provenance as the daemons (SR-133).
target "emob" {
  dockerfile = "Dockerfile"
  context    = "."
  args       = { DAEMON = "emob" }
  tags       = [
    "${REGISTRY}/emob:${VERSION}",
    "${REGISTRY}/emob:latest",
  ]
  platforms  = ["linux/amd64"]
  labels = {
    "org.opencontainers.image.source"      = "https://github.com/hupe1980/emob"
    "org.opencontainers.image.licenses"    = "MIT OR Apache-2.0"
    "org.opencontainers.image.title"       = "emob"
    "org.opencontainers.image.description" = "emob — check a charging session's signed meter values offline"
  }
}

# `emob-tools` — the estate tools (`cargo xtask`), so `just demo` runs without
# a Rust toolchain (spec 011): `docker run ghcr.io/hupe1980/emob-tools demo`.
target "tools" {
  dockerfile = "Dockerfile"
  context    = "."
  args       = { DAEMON = "xtask" }
  tags       = [
    "${REGISTRY}/emob-tools:${VERSION}",
    "${REGISTRY}/emob-tools:latest",
  ]
  platforms  = ["linux/amd64"]
  labels = {
    "org.opencontainers.image.source"      = "https://github.com/hupe1980/emob"
    "org.opencontainers.image.licenses"    = "MIT OR Apache-2.0"
    "org.opencontainers.image.title"       = "emob-tools"
    "org.opencontainers.image.description" = "emob — the estate tools: demo, check, witness, recovery drill"
  }
}
