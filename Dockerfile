# syntax=docker/dockerfile:1
# SPDX-License-Identifier: GPL-3.0-or-later
FROM node:22-bookworm-slim AS web-builder
WORKDIR /web
COPY web/package.json web/package-lock.json ./
RUN npm ci
COPY web/tsconfig.json web/next-env.d.ts web/next.config.ts web/postcss.config.mjs web/tailwind.config.ts ./
COPY web/src ./src
COPY web/public ./public
RUN npm run build

FROM rust:1.100-bookworm AS builder
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY --from=web-builder /web/dist ./web/dist
COPY agent ./agent
RUN cargo build --release --locked -p jewel-server -p jewel-node

FROM debian:bookworm-slim AS runtime
RUN apt-get update \
    && apt-get install --no-install-recommends -y ca-certificates curl git openssh-client tini \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 10001 jewel \
    && useradd --system --uid 10001 --gid jewel --home-dir /data --create-home jewel \
    && mkdir -p /data \
    && chown -R jewel:jewel /data
COPY --from=builder /src/target/release/jewel-server /usr/local/bin/jewel
COPY --from=builder /src/target/release/jewel-node /usr/local/bin/jewel-node
USER jewel
WORKDIR /data
ENV JEWEL_DATA_DIR=/data JEWEL_HTTP_HOST=0.0.0.0 JEWEL_HTTP_PORT=3000
EXPOSE 3000 2222
VOLUME ["/data"]
HEALTHCHECK --interval=10s --timeout=3s --start-period=5s --retries=5 CMD curl --fail --silent http://127.0.0.1:3000/healthz || exit 1
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/jewel"]
CMD ["serve"]
