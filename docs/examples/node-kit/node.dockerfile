# syntax=docker/dockerfile:1
# Node and npm from the official image, as an overlay that lands on any
# agent kit's image. Built in sbx's builder sandbox.
ARG NODE_VERSION
FROM node:${NODE_VERSION}-bookworm-slim AS node
RUN mkdir -p /out/usr/local/bin /out/usr/local/lib \
 && cp /usr/local/bin/node /out/usr/local/bin/ \
 && cp -a /usr/local/lib/node_modules /out/usr/local/lib/ \
 && ln -s ../lib/node_modules/npm/bin/npm-cli.js /out/usr/local/bin/npm \
 && ln -s ../lib/node_modules/npm/bin/npx-cli.js /out/usr/local/bin/npx

FROM scratch
COPY --from=node /out /
