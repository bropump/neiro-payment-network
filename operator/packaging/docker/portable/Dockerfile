# Redis 8 Alpine as in Kora 3.1.0, pinned to the tested manifest.
FROM redis:8-alpine@sha256:7c001f908c1ff6b7cb87fabf75dce17abea4de0f4a4a1e26d94a43a7c2a4ddb2 AS cache
FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e
RUN apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    libdbus-1-3 ca-certificates tini nano \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --uid 10001 --create-home npn
# NPN uses glibc. Keep Redis's musl dependencies out of the system library path.
COPY --from=cache /lib/ld-musl-*.so.1 /lib/
COPY --from=cache /usr/lib/libzstd.so.1* /usr/lib/libssl.so.3 /usr/lib/libcrypto.so.3 /opt/redis/
COPY --from=cache /usr/local/bin/redis-server /usr/local/bin/redis-cli /usr/local/bin/
RUN set -e; for loader in /lib/ld-musl-*.so.1; do echo /opt/redis > "/etc/$(basename "$loader" .so.1).path"; done; \
    redis-server --version | grep 'v=8.12.2 ' && redis-cli --version
COPY --chmod=0444 kora-redis.conf /etc/npn-redis.conf
COPY --chmod=0555 entrypoint.sh /usr/local/bin/npn-with-redis
COPY --chmod=0555 npn /usr/local/bin/npn
ENV HOME=/home/npn
WORKDIR /home/npn
USER 10001:10001
ENTRYPOINT ["/usr/bin/tini","--","/usr/local/bin/npn-with-redis"]
CMD ["start","--daemon"]
