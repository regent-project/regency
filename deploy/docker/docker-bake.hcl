# Every regency image in one build (shared stages built once). From the
# repository root (regency/):
#
#   docker buildx bake -f deploy/docker/docker-bake.hcl                 # all, from source
#   docker buildx bake -f deploy/docker/docker-bake.hcl aio runner      # some of them
#   VERSION=0.15.0 LATEST=true docker buildx bake -f deploy/docker/docker-bake.hcl --push
#
# PREBUILT=<dir> takes the binaries from <dir>/build/out and the web client
# from <dir>/web/web instead of compiling them (release workflow).

variable "REGISTRY" {
  default = "ghcr.io/regent-project"
}

variable "VERSION" {
  default = "dev"
}

# also tag <major>.<minor> and latest (not for pre-releases)
variable "LATEST" {
  default = false
}

# compile / link jobs of a source build (empty: one per CPU)
variable "CARGO_BUILD_JOBS" {
  default = ""
}

variable "PREBUILT" {
  default = ""
}

function "tags" {
  params = [image]
  result = concat(
    ["${REGISTRY}/regency-${image}:${VERSION}"],
    LATEST ? [
      "${REGISTRY}/regency-${image}:${regex("^[0-9]+\\.[0-9]+", VERSION)}",
      "${REGISTRY}/regency-${image}:latest",
    ] : [],
  )
}

group "default" {
  targets = ["images"]
}

target "images" {
  name       = image
  matrix = {
    image = [
      "aio", "scheduler", "runner", "runner-ansible", "recorder", "api",
      "agent-gateway", "sourcesync", "notifier", "regencyctl", "frontend",
    ]
  }
  context    = "."
  dockerfile = "deploy/docker/Dockerfile"
  target     = image
  args = {
    VERSION          = VERSION
    CARGO_BUILD_JOBS = CARGO_BUILD_JOBS
  }
  contexts = PREBUILT != "" ? {
    build = "${PREBUILT}/build"
    web   = "${PREBUILT}/web"
  } : {}
  tags      = tags(image)
  platforms = ["linux/amd64"]
}
