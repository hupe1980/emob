# Every image of the workspace, from one Dockerfile. `docker buildx bake --print` lists them.
# A local build is for the host; the release builds amd64 and arm64 natively and merges them.

variable "REGISTRY" {
  default = "ghcr.io/hupe1980"
}

variable "VERSION" {
  default = "dev"
}

# The release pushes by digest, which takes untagged names; the merge adds the tags.
variable "BY_DIGEST" {
  default = false
}

function "names" {
  params = [repository]
  result = BY_DIGEST ? [repository] : ["${repository}:${VERSION}", "${repository}:latest"]
}

variable "DAEMONS" {
  default = ["csmsd", "roamd", "billd", "empd", "poid", "tariffd", "sited", "agentd", "deskd", "portald"]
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

# The command line: `emob verify` and `emob mcp`.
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

# The estate tools (`cargo xtask`), so `just demo` runs without a Rust toolchain.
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
