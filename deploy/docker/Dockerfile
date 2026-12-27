# regency OCI images (D15), all from one multi-stage build. Build from the
# repository root (regency/):
#
#   docker build -f deploy/docker/Dockerfile --target <image> -t regency-<image> .
#   docker buildx bake -f deploy/docker/docker-bake.hcl        # every image
#
# targets: scheduler runner runner-ansible recorder api agent-gateway
#          sourcesync notifier regencyctl frontend aio
#
# The stages `build` (binaries in /out) and `web` (web client in /web) can be
# replaced by binaries built elsewhere with named build contexts
# (`--build-context build=<dir holding out/>`, `web=<dir holding web/>`):
# the release workflow does so, so it compiles once for packages and images.
# Such binaries need glibc >= the runtime's (Debian 13: 2.41).
#
# Every image runs as the unprivileged user `regency` (uid 10001), reads
# /etc/regency/<service>.toml when present, and takes every key from
# REGENCY_<SECTION>_<KEY> environment variables (D15), so most deployments
# need no file at all.

ARG RUST_VERSION=1.99
ARG DEBIAN=trixie
ARG VERSION=dev

# ---------------------------------------------------------------- toolchain
FROM rust:${RUST_VERSION}-${DEBIAN} AS toolchain
# protoc: exact version required by the protobuf crate (D6)
ARG PROTOC_VERSION=36.1
RUN apt-get update \
 && apt-get install -y --no-install-recommends unzip cmake clang \
 && rm -rf /var/lib/apt/lists/* \
 && case "$(uname -m)" in \
      x86_64) arch=x86_64 ;; \
      aarch64) arch=aarch_64 ;; \
      *) echo "unsupported architecture" >&2; exit 1 ;; \
    esac \
 && curl -fsSL -o /tmp/protoc.zip \
      "https://github.com/protocolbuffers/protobuf/releases/download/v${PROTOC_VERSION}/protoc-${PROTOC_VERSION}-linux-${arch}.zip" \
 && unzip -q /tmp/protoc.zip -d /usr/local \
 && rm /tmp/protoc.zip \
 && protoc --version
WORKDIR /src

# ---------------------------------------------------------------- services
FROM toolchain AS build
# parallel compile and link jobs (default: one per CPU); LTO links take
# several GB each, lower it on machines with little memory
ARG CARGO_BUILD_JOBS
COPY . .
RUN cargo build --release --locked ${CARGO_BUILD_JOBS:+-j $CARGO_BUILD_JOBS} --workspace --exclude frontend \
 && mkdir -p /out \
 && cp target/release/regency-scheduler target/release/regency-runner \
       target/release/regency-recorder target/release/regency-api \
       target/release/regency-agent-gateway target/release/regency-sourcesync \
       target/release/regency-notifier \
       target/release/regencyctl target/release/regency-aio /out/

# ---------------------------------------------------------------- web client
FROM toolchain AS web
ARG TRUNK_VERSION=0.22.1
ARG CARGO_BUILD_JOBS
RUN rustup target add wasm32-unknown-unknown \
 && cargo install --locked trunk --version "${TRUNK_VERSION}" ${CARGO_BUILD_JOBS:+-j $CARGO_BUILD_JOBS}
COPY . .
RUN cd frontend && ${CARGO_BUILD_JOBS:+env CARGO_BUILD_JOBS=$CARGO_BUILD_JOBS} trunk build --release --dist /web

# ---------------------------------------------------------------- runtime base
FROM debian:${DEBIAN}-slim AS runtime
ARG VERSION
LABEL org.opencontainers.image.source="https://github.com/regent-project/regency" \
      org.opencontainers.image.licenses="Apache-2.0" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.description="regency: desired state for servers, with a live fleet map"
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 --home-dir /var/lib/regency --shell /usr/sbin/nologin regency \
 && mkdir -p /etc/regency /var/lib/regency \
 && chown regency:regency /var/lib/regency
ENV REGENCY_LOG_FORMAT=json
WORKDIR /var/lib/regency
USER regency

FROM runtime AS scheduler
COPY --from=build /out/regency-scheduler /usr/bin/
EXPOSE 9090
ENTRYPOINT ["/usr/bin/regency-scheduler", "--config", "/etc/regency/scheduler.toml"]

FROM runtime AS runner
COPY --from=build /out/regency-runner /usr/bin/
EXPOSE 9090
ENTRYPOINT ["/usr/bin/regency-runner", "--config", "/etc/regency/runner.toml"]

# ---------------------------------------------------------------- Ansible runner
# D33: a runner able to run Ansible tasks (hosts bound to the Ansible engine
# use a pool of these, `ansible` by default): ansible-core, run as a separate
# process by regent-sdk, plus the ansible.posix and community.general
# collections. Collections a repository needs beyond these come from its
# requirements.yml (installed per revision); their Python dependencies, from
# an image built FROM this one (no pip at run time).
#
# The collections come from their Git tags, installed offline: an Ansible
# Galaxy outage must not fail a release.
#
# ansible-core and the collections are GPLv3: their sources are those of
# the versions installed (PyPI, github.com/ansible-collections).
FROM runtime AS runner-ansible
ARG ANSIBLE_CORE_VERSION=2.19.*
ARG ANSIBLE_POSIX_VERSION=2.2.2
ARG COMMUNITY_GENERAL_VERSION=14.1.0
# a dependency of community.general
ARG INVENTORY_FILTERING_VERSION=1.1.5
USER root
RUN apt-get update \
 && apt-get install -y --no-install-recommends python3 python3-venv openssh-client sshpass git \
 && rm -rf /var/lib/apt/lists/* \
 && python3 -m venv /opt/ansible \
 && /opt/ansible/bin/pip install --no-cache-dir "ansible-core==${ANSIBLE_CORE_VERSION}" \
 && git clone -q --depth 1 -b "${ANSIBLE_POSIX_VERSION}" https://github.com/ansible-collections/ansible.posix /tmp/collections/ansible.posix \
 && git clone -q --depth 1 -b "${COMMUNITY_GENERAL_VERSION}" https://github.com/ansible-collections/community.general /tmp/collections/community.general \
 && git clone -q --depth 1 -b "${INVENTORY_FILTERING_VERSION}" https://github.com/ansible-collections/community.library_inventory_filtering /tmp/collections/inventory_filtering \
 && /opt/ansible/bin/ansible-galaxy collection install --offline --collections-path /usr/share/ansible/collections \
      /tmp/collections/ansible.posix /tmp/collections/community.general /tmp/collections/inventory_filtering \
 && rm -rf /tmp/collections \
 && mkdir -p /var/lib/regency/runner/ansible-cache \
 && chown regency:regency /var/lib/regency/runner/ansible-cache
COPY --from=build /out/regency-runner /usr/bin/
ENV PATH=/opt/ansible/bin:$PATH \
    REGENCY_RUNNER_POOL=ansible
USER regency
EXPOSE 9090
ENTRYPOINT ["/usr/bin/regency-runner", "--config", "/etc/regency/runner.toml"]

FROM runtime AS recorder
COPY --from=build /out/regency-recorder /usr/bin/
EXPOSE 9090
ENTRYPOINT ["/usr/bin/regency-recorder", "--config", "/etc/regency/recorder.toml"]

FROM runtime AS api
COPY --from=build /out/regency-api /usr/bin/
# the web client, served on the API port when frontend_dir is set
COPY --from=web /web /usr/share/regency/web
ENV REGENCY_API_LISTEN=0.0.0.0:8080 \
    REGENCY_API_FRONTEND_DIR=/usr/share/regency/web
EXPOSE 8080 9090
ENTRYPOINT ["/usr/bin/regency-api", "--config", "/etc/regency/api.toml"]

FROM runtime AS agent-gateway
COPY --from=build /out/regency-agent-gateway /usr/bin/
ENV REGENCY_AGENT_GATEWAY_LISTEN=0.0.0.0:8443
EXPOSE 8443 9090
ENTRYPOINT ["/usr/bin/regency-agent-gateway", "--config", "/etc/regency/agent-gateway.toml"]

FROM runtime AS sourcesync
COPY --from=build /out/regency-sourcesync /usr/bin/
EXPOSE 9090
ENTRYPOINT ["/usr/bin/regency-sourcesync", "--config", "/etc/regency/sourcesync.toml"]

FROM runtime AS notifier
COPY --from=build /out/regency-notifier /usr/bin/
EXPOSE 9090
ENTRYPOINT ["/usr/bin/regency-notifier", "--config", "/etc/regency/notifier.toml"]

FROM runtime AS regencyctl
COPY --from=build /out/regencyctl /usr/bin/
ENTRYPOINT ["/usr/bin/regencyctl", "--config", "/etc/regency/regencyctl.toml"]
CMD ["init"]

# ---------------------------------------------------------------- frontend
# The web client alone (static files), for a CDN or a separate web server.
# REGENCY_API_URL: api's gRPC-Web URL (empty = same origin).
FROM nginxinc/nginx-unprivileged:stable-alpine AS frontend
ARG VERSION
LABEL org.opencontainers.image.source="https://github.com/regent-project/regency" \
      org.opencontainers.image.licenses="Apache-2.0" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.description="regency web client (static files)"
COPY --from=web /web /usr/share/nginx/html
COPY deploy/docker/frontend/default.conf /etc/nginx/conf.d/default.conf
COPY deploy/docker/frontend/40-regency-api.sh /docker-entrypoint.d/40-regency-api.sh
USER root
RUN chmod 0755 /docker-entrypoint.d/40-regency-api.sh \
 && chown -R nginx /usr/share/nginx/html
USER nginx
EXPOSE 8080

# ---------------------------------------------------------------- all-in-one
# Every regency service and the web client in one container, supervised by
# regency-aio (D15). RabbitMQ and CouchDB are NOT included: see
# deploy/compose/quickstart.yaml. Not HA, not for production.
FROM runtime AS aio
USER root
RUN apt-get update \
 && apt-get install -y --no-install-recommends curl \
 && rm -rf /var/lib/apt/lists/*
COPY --from=build /out/ /usr/bin/
COPY --from=web /web /usr/share/regency/web
COPY deploy/docker/aio/aio.toml /etc/regency/aio.toml
COPY deploy/docker/aio/regency/ /etc/regency/
USER regency
VOLUME ["/var/lib/regency"]
EXPOSE 8080 8443
HEALTHCHECK --interval=15s --timeout=3s --start-period=60s \
  CMD curl -fsS http://127.0.0.1:9094/readyz >/dev/null || exit 1
ENTRYPOINT ["/usr/bin/regency-aio", "--config", "/etc/regency/aio.toml"]
