# syntax=docker/dockerfile:1
#
# voice-tutor api (the Rust vt-api) + the browser build of the UI.
# Build context is the repository root: the Cargo workspace and the UI live there.
#   docker build -f services/api/Dockerfile -t voice-tutor-api .
#
# The api is compiled on the build machine's platform for the image's ($TARGETPLATFORM): a
# linux/arm64 image is cross-compiled with Debian's cross gcc (for ring and SQLite), never under
# QEMU. Only the runtime stage is per-platform.

ARG NODE_VERSION=24

# ---------------------------------------------------------------- ui: React build served in browser mode
FROM --platform=$BUILDPLATFORM node:${NODE_VERSION}-trixie-slim AS ui
ENV COREPACK_ENABLE_DOWNLOAD_PROMPT=0
# corepack installs the exact pnpm pinned in package.json#packageManager.
RUN corepack enable
WORKDIR /src
COPY package.json pnpm-lock.yaml pnpm-workspace.yaml ./
COPY apps/desktop/package.json apps/desktop/
RUN --mount=type=cache,id=pnpm-store,target=/pnpm-store \
    pnpm install --frozen-lockfile --store-dir /pnpm-store --filter @voice-tutor/desktop
COPY apps/desktop apps/desktop
RUN pnpm --filter @voice-tutor/desktop build

# ---------------------------------------------------------------- build: vt-api and its notices
# Written out, so that Dependabot reads it; it leaves `rust` alone (.github/dependabot.yml), which
# moves with rust-toolchain.toml's channel.
FROM --platform=$BUILDPLATFORM rust:1.100.0-slim-trixie AS build
ARG BUILDARCH
ARG TARGETARCH
# The target's triple and, when it is not the build machine's, Debian's cross gcc for it.
RUN case "$TARGETARCH" in \
        amd64) triple=x86_64-unknown-linux-gnu gcc=gcc-x86-64-linux-gnu tools=x86_64-linux-gnu ;; \
        arm64) triple=aarch64-unknown-linux-gnu gcc=gcc-aarch64-linux-gnu tools=aarch64-linux-gnu ;; \
        *) echo "The api image is built for amd64 and arm64, not $TARGETARCH." >&2; exit 1 ;; \
    esac \
    && packages=python3 \
    && if [ "$TARGETARCH" != "$BUILDARCH" ]; then \
        packages="$packages $gcc libc6-dev-$TARGETARCH-cross"; \
        lower="$(echo "$triple" | tr - _)"; \
        upper="$(echo "$lower" | tr a-z A-Z)"; \
        printf 'export CC_%s=%s-gcc AR_%s=%s-ar CARGO_TARGET_%s_LINKER=%s-gcc\n' \
            "$lower" "$tools" "$lower" "$tools" "$upper" "$tools" > /cross.env; \
    else \
        : > /cross.env; \
    fi \
    && apt-get update \
    && apt-get install --yes --no-install-recommends $packages \
    && rm -rf /var/lib/apt/lists/* \
    && rustup target add "$triple" \
    && echo "$triple" > /triple

WORKDIR /src
# What cargo build and the notices read, and nothing else (rust-toolchain.toml stays out: its
# components are for development; this image's toolchain is the same version).
COPY Cargo.toml Cargo.lock ./
COPY packages/contracts/Cargo.toml packages/contracts/
COPY packages/contracts/src packages/contracts/src
COPY packages/libyaml-events/Cargo.toml packages/libyaml-events/
COPY packages/libyaml-events/src packages/libyaml-events/src
COPY packages/os/Cargo.toml packages/os/
COPY packages/os/src packages/os/src
COPY packages/unsafe-libyaml packages/unsafe-libyaml
COPY services/api/Cargo.toml services/api/
COPY services/api/src services/api/src
COPY services/api/migrations services/api/migrations
# The manifest names this [[bin]]: cargo reads every target's path, even one it does not build.
COPY services/api/tests/fake_engine/fake_engine.rs services/api/tests/fake_engine/
COPY apps/desktop/openapi.json apps/desktop/
# The desktop shell and the phone's speech are workspace members: cargo loads their manifests and
# their targets' paths, so they get empty sources here. The image never builds them.
COPY packages/device-speech/Cargo.toml packages/device-speech/
COPY apps/desktop/src-tauri/Cargo.toml apps/desktop/src-tauri/
RUN mkdir -p apps/desktop/src-tauri/src packages/device-speech/src \
    && touch apps/desktop/src-tauri/src/lib.rs apps/desktop/src-tauri/src/main.rs \
        packages/device-speech/src/lib.rs
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,id=vt-api-target-${TARGETARCH},target=/src/target \
    . /cross.env \
    && triple="$(cat /triple)" \
    && cargo build --release --locked -p vt-api --bin vt-api --target "$triple" \
    && mkdir /out \
    && cp "target/$triple/release/vt-api" /out/

# The notices, from the same registry (an edit here does not rebuild vt-api). Debian's python3 is
# 3.13: bundle_backend.py is kept to 3.13's syntax (pyproject.toml's per-file target).
COPY scripts/bundle_backend.py scripts/
COPY scripts/licences scripts/licences
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    python3 scripts/bundle_backend.py --notices-only --no-engines --target "$(cat /triple)" --dest /out

# ---------------------------------------------------------------- runtime: the binary, its notices and the UI
FROM debian:trixie-20261123-slim AS runtime
# tzdata: TZ names the learning folder's time zone. ca-certificates: the system bundle that TLS
# trusts (SSL_CERT_FILE / SSL_CERT_DIR add a private CA).
RUN apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install --yes --no-install-recommends \
        ca-certificates tzdata \
    && rm -rf /var/lib/apt/lists/*
# Matches the usual first desktop user on Linux, so files in the ./data bind mount stay yours.
ARG APP_UID=1000
RUN groupadd --gid ${APP_UID} app \
    && useradd --uid ${APP_UID} --gid app --no-create-home --home-dir /app --shell /usr/sbin/nologin app \
    && mkdir /data && chown app:app /data

COPY --from=build /out/vt-api /usr/local/bin/vt-api
COPY --from=build /out/THIRD-PARTY-NOTICES.txt /usr/share/doc/voice-tutor/THIRD-PARTY-NOTICES.txt
COPY --from=ui /src/apps/desktop/dist /app/ui

ENV VT_HOST=0.0.0.0 \
    VT_PORT=8080 \
    VT_UI_DIR=/app/ui
WORKDIR /app
USER app
EXPOSE 8080

# No curl and no Python in the image: bash's /dev/tcp asks for /healthz, healthy on a 200.
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --start-interval=2s --retries=3 \
    CMD bash -c 'exec 3<>"/dev/tcp/127.0.0.1/${VT_PORT:-8080}" && printf "GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n" >&3 && IFS= read -r status <&3 && [[ $status == "HTTP/1."?" 200"* ]]'

# Configured from VT_HOST / VT_PORT / VT_LOG_LEVEL; stops cleanly on docker stop's SIGTERM.
CMD ["vt-api"]
