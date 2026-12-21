# SPDX-License-Identifier: GPL-3.0-or-later
# Use BuildKit's bundled frontend and Docker Official Images on ECR Public.
FROM public.ecr.aws/docker/library/node:26-bookworm-slim@sha256:4a5807762790d6e489c993634938788d597859e636be4c5219f4f3690119ba2f AS web-builder
WORKDIR /web
COPY web/package.json web/package-lock.json ./
RUN --mount=type=cache,id=jewel-npm,target=/root/.npm npm ci --no-audit
COPY web/tsconfig.json web/next-env.d.ts web/next.config.ts web/postcss.config.mjs web/tailwind.config.ts ./
COPY web/src ./src
COPY web/public ./public
COPY web/scripts ./scripts
RUN npm run build && node scripts/test-catalog.mjs && npm run check:bundle

FROM public.ecr.aws/docker/library/rust:1.100-bookworm@sha256:e8e9a26557403bec5a37ba8b0c3f57ec0992f984ade7dee820071ab418a86b85 AS builder
RUN apt-get update && apt-get install -y --no-install-recommends musl-tools \
    && rm -rf /var/lib/apt/lists/* \
    && rustup target add "$(uname -m)-unknown-linux-musl"
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY --from=web-builder /web/dist ./web/dist
COPY agent/jewel_agent ./agent/jewel_agent
ARG TARGETARCH
# Reuse third-party builds only. Git archives may have older mtimes and
# embedded Web and Python inputs can change without touching any Rust file.
RUN --mount=type=cache,id=jewel-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=jewel-release-${TARGETARCH},target=/src/target,sharing=locked \
    set -eu; target="$(uname -m)-unknown-linux-musl"; \
    export "CC_$(echo "$target" | tr - _)=musl-gcc" RUSTFLAGS='-C target-feature=+crt-static'; \
    cargo clean --release --workspace --locked --target "$target"; \
    cargo build --release --locked --target "$target" -p jewel-server -p jewel-node; \
    for exe in jewel-server jewel-node; do \
        file="target/$target/release/$exe"; \
        readelf -Wld "$file" > /tmp/elf; \
        if grep -Eq 'INTERP|\(NEEDED\)' /tmp/elf; then exit 1; fi; \
        install -Dm755 "$file" "/out/$exe"; \
    done

FROM public.ecr.aws/docker/library/alpine:3.25@sha256:deacde40308b959536d03736c06b3d40e090189155a25fe244ec5c606cf9dc2e AS runtime
RUN apk upgrade --no-cache \
    && apk add --no-cache ca-certificates coreutils curl git git-init-template openssh-client-default tini \
    && ln -s /sbin/tini /usr/bin/tini \
    && addgroup -S -g 10001 jewel \
    && adduser -S -D -H -u 10001 -G jewel -h /data jewel \
    && install -d -m 0700 -o jewel -g jewel /data
COPY --from=builder /out/jewel-server /usr/local/bin/jewel
COPY --from=builder /out/jewel-node /usr/local/bin/jewel-node
USER jewel
WORKDIR /data
ENV JEWEL_DATA_DIR=/data JEWEL_HTTP_HOST=0.0.0.0 JEWEL_HTTP_PORT=3000
EXPOSE 3000 2222
VOLUME ["/data"]
HEALTHCHECK --interval=10s --timeout=3s --start-period=5s --retries=5 CMD curl --fail --silent http://127.0.0.1:3000/healthz || exit 1
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/jewel"]
CMD ["serve"]
