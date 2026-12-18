# syntax=docker/dockerfile:1
# Builds an overlay (only the files hex's development needs that a sandbox
# lacks) onto scratch, so it lands on the agent kit's image. Built once in
# sbx's builder sandbox and reused by every sandbox.
#
# Every version is pinned in a FROM line, so Dependabot (docker ecosystem,
# /.hex/sandbox) proposes the bumps and everyone gets the same toolchain. The
# apt packages are whatever the pinned Debian image's repositories hold when
# the image is built, so bumping the Debian digest also refreshes them.

# Rust, with the components CI uses. Matches the version in hex-dev.yaml.
FROM rust:1.100.0-slim-trixie AS rust
RUN rustup component add clippy rustfmt

FROM node:26.15.0-trixie-slim AS node

FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0 AS build
ENV DEBIAN_FRONTEND=noninteractive LC_ALL=C
# What the Debian image has before and after installing, so only the new
# files go into the overlay (the sandbox's own base files stay as they are).
RUN find / -xdev \( -type f -o -type l \) -not -path '/proc/*' -not -path '/sys/*' | sort > /before
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      build-essential pkg-config curl ca-certificates xz-utils \
      libwebkit2gtk-4.1-dev libgtk-3-dev libsoup-3.0-dev \
      libjavascriptcoregtk-4.1-dev libssl-dev librsvg2-dev \
      libayatana-appindicator3-dev libxdo-dev \
 && rm -rf /var/lib/apt/lists/*
RUN find / -xdev \( -type f -o -type l \) -not -path '/proc/*' -not -path '/sys/*' | sort > /after \
 && comm -13 /before /after \
  | grep -Ev '^/(before|after|list|out|tmp|var/(lib/(dpkg|apt)|cache|log))(/|$)|^/usr/share/(doc|man|info|locale)/' > /list \
 && mkdir -p /out \
 && tar -cf - -T /list | tar -xf - -C /out

# Rust and Node, in the places the agent user (uid 1000) looks.
COPY --from=rust /usr/local/cargo /out/home/agent/.cargo
COPY --from=rust /usr/local/rustup /out/home/agent/.rustup
COPY --from=node /usr/local/bin/node /out/usr/local/bin/node
COPY --from=node /usr/local/lib/node_modules /out/usr/local/lib/node_modules
RUN set -eux; \
    ln -s ../lib/node_modules/npm/bin/npm-cli.js /out/usr/local/bin/npm; \
    ln -s ../lib/node_modules/npm/bin/npx-cli.js /out/usr/local/bin/npx; \
    for t in cargo rustc rustdoc rustfmt cargo-fmt cargo-clippy clippy-driver rustup; do \
      ln -s "/home/agent/.cargo/bin/$t" "/out/usr/local/bin/$t"; \
    done; \
    mkdir -p /out/etc/profile.d; \
    echo 'export PATH="$HOME/.cargo/bin:$PATH"' > /out/etc/profile.d/hex-dev.sh; \
    chown -R 1000:1000 /out/home/agent

FROM scratch
COPY --from=build /out /
