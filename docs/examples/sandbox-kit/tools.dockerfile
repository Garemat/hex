# syntax=docker/dockerfile:1
# Builds an overlay of static binaries onto scratch, so it lands on any
# agent kit's image. Built in sbx's builder sandbox, which can reach the
# internet but has none of your files or keys.
FROM debian:bookworm-slim AS build
ARG TARGETARCH
ARG JUST_VERSION
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl \
 && rm -rf /var/lib/apt/lists/*
RUN set -eux; \
    case "$TARGETARCH" in amd64) arch=x86_64 ;; arm64) arch=aarch64 ;; *) exit 1 ;; esac; \
    mkdir -p /out/usr/local/bin; \
    curl -fsSL "https://github.com/casey/just/releases/download/${JUST_VERSION}/just-${JUST_VERSION}-${arch}-unknown-linux-musl.tar.gz" \
      | tar -xz -C /out/usr/local/bin just; \
    /out/usr/local/bin/just --version | grep -q "${JUST_VERSION}"; \
    chown -R 0:0 /out

FROM scratch
COPY --from=build /out /
