# Every daemon, one build.
#
# `docker buildx bake` builds the daemon images from the one Dockerfile, each
# with its own `DAEMON` build argument. The list is here rather than in a shell
# loop so that `bake --print` is the answer to *what does this workspace ship*.
#
# No platform is set here, so a local build is for the host. The release
# workflow builds each architecture on its own native runner (`linux/amd64`,
# `linux/arm64`), pushes by digest and merges one manifest list per image.

variable "REGISTRY" {
  default = "ghcr.io/hupe1980"
}

variable "VERSION" {
  default = "dev"
}

# The release pushes each architecture by digest, which takes untagged names;
# the merge tags the manifest list.
variable "BY_DIGEST" {
  default = false
}

function "names" {
  params = [repository]
  result = BY_DIGEST ? [repository] : ["${repository}:${VERSION}", "${repository}:latest"]
}

variable "DAEMONS" {
  default = ["csmsd", "roamd", "billd", "empd", "poid", "tariffd", "sited", "agentd", "deskd", "portald", "accountingd"]
}

group "default" {
  targets = ["daemons", "emob", "tools"]
}

target "daemons" {
  name       = item
  matrix     = { item = DAEMONS }
  dockerfile = "deploy/Dockerfile"
  context    = "."
  args       = { DAEMON = item }
  tags       = names("${REGISTRY}/emob-${item}")
  labels = {
    "org.opencontainers.image.source"      = "https://github.com/hupe1980/emob"
    "org.opencontainers.image.licenses"    = "MIT OR Apache-2.0"
    "org.opencontainers.image.title"       = "emob-${item}"
    "org.opencontainers.image.description" = "emob — the e-mobility operating stack: ${item}"
  }
}

# `emob` — the published CLI: `emob verify`, `emob mcp` (the release probes
# its MCP server with no network). Same Dockerfile, same pinned bases, same
# release job and provenance as the daemons (011-the-last-mile/SR-133).
target "emob" {
  dockerfile = "deploy/Dockerfile"
  context    = "."
  args       = { DAEMON = "emob" }
  tags       = names("${REGISTRY}/emob")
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
  dockerfile = "deploy/Dockerfile"
  context    = "."
  args       = { DAEMON = "xtask" }
  tags       = names("${REGISTRY}/emob-tools")
  labels = {
    "org.opencontainers.image.source"      = "https://github.com/hupe1980/emob"
    "org.opencontainers.image.licenses"    = "MIT OR Apache-2.0"
    "org.opencontainers.image.title"       = "emob-tools"
    "org.opencontainers.image.description" = "emob — the estate tools: demo, check, witness, recovery drill"
  }
}
