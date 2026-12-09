# syntax=docker/dockerfile:1
#
# The budget-tracker image: the Dioxus 0.7.9 fullstack bundle (the
# `budget-server` binary + the wasm client in public/), the same pattern as
# rust-portfolio and itinerary-app. Static assets (app.css, icons, manifest)
# are compiled into the binary (crates/budget-ui/src/server.rs), so the image
# needs only the binary and public/.
#
# .dockerignore keeps .env, Terraform state and target/ out of the build.

###############################################################################
# Builder
###############################################################################
FROM rust:trixie AS builder

WORKDIR /build

# rust-toolchain.toml pins the compiler (1.95.0); install it and the wasm
# target before copying the source so this layer caches across code changes.
COPY rust-toolchain.toml ./
RUN rustup show active-toolchain \
 && rustup target add wasm32-unknown-unknown

# Prebuilt dx 0.7.9 matches Cargo.lock's dioxus 0.7.9.
RUN curl -L --proto '=https' --tlsv1.2 -sSf \
      https://raw.githubusercontent.com/cargo-bins/cargo-binstall/main/install-from-binstall-release.sh | bash \
 && cargo binstall -y dioxus-cli@0.7.9

COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
# The in-app assistant compiles these two guides in (include_str!).
COPY docs/USER_GUIDE.md docs/TECHNICAL_GUIDE.md ./docs/

ENV CARGO_BUILD_JOBS=2 \
    CARGO_INCREMENTAL=0
RUN dx bundle --package budget-ui --bin budget-server --platform web --release

###############################################################################
# Runtime
###############################################################################
FROM debian:trixie-slim AS runtime

RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates tini tzdata \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --create-home --uid 10001 app

WORKDIR /app

# The binary and public/ must be siblings (dioxus-server serves exe/../public).
COPY --from=builder /build/target/dx/budget-server/release/web/server /app/server
COPY --from=builder /build/target/dx/budget-server/release/web/public /app/public

# Month membership is computed in the home time zone (America/New_York).
# Secure cookies are on: the container is only reached over HTTPS ingress.
ENV PORT=8080 \
    TZ=America/New_York \
    SECURE_COOKIES=1 \
    BACKUP_INTERVAL_SECS=0

EXPOSE 8080
USER app

ENTRYPOINT ["/usr/bin/tini", "--"]
CMD ["/app/server"]
