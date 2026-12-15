# syntax=docker/dockerfile:1

FROM rust:1-bookworm AS builder

RUN apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    pkg-config \
    libssl-dev \
    libdbus-1-dev \
    protobuf-compiler \
 && rm -rf /var/lib/apt/lists/*

WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY vendor ./vendor
COPY packaging ./packaging

RUN cargo build --release --locked -p npn-cli \
 && strip /src/target/release/npn

FROM debian:bookworm-slim

RUN apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    ca-certificates \
    libdbus-1-3 \
    tini \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --uid 10001 --create-home --shell /usr/sbin/nologin npn \
 && mkdir -p /data/config /data/state \
 && chown -R 10001:10001 /data \
 && chmod 0700 /data/config /data/state

COPY --from=builder --chmod=0555 /src/target/release/npn /usr/local/libexec/npn

RUN printf '%s\n' \
  '#!/bin/sh' \
  'set -e' \
  'if [ "$(id -u)" = "0" ]; then' \
  '  mkdir -p /data/config /data/state' \
  '  chown -R 10001:10001 /data' \
  '  chmod 0700 /data/config /data/state' \
  '  exec setpriv --reuid=10001 --regid=10001 --init-groups /usr/local/libexec/npn "$@"' \
  'fi' \
  'exec /usr/local/libexec/npn "$@"' \
  > /usr/local/bin/npn \
 && chmod 0555 /usr/local/bin/npn

ENV HOME=/home/npn \
    NPN_CONTAINER=1 \
    NPN_OPERATOR_CONFIG_DIR=/data/config \
    NPN_OPERATOR_DATA_DIR=/data/state \
    PORT=8080

LABEL org.opencontainers.image.title="NPN Operator" \
      org.opencontainers.image.description="NEIRO Payment Network Kora operator (in-process caching; optional external KORA_REDIS_URL)" \
      org.opencontainers.image.source="https://github.com/bropump/neiro-payment-network" \
      org.opencontainers.image.licenses="MIT"

WORKDIR /home/npn
VOLUME ["/data"]
EXPOSE 8080

ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/npn"]
CMD ["start", "--daemon"]
