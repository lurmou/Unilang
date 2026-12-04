# syntax=docker/dockerfile:1.7

# ── Stage 1: Build Svelte 5 + Vite frontend ──
FROM node:22-slim AS web
WORKDIR /app/crates/server/web
COPY crates/server/web/package.json crates/server/web/package-lock.json ./
RUN npm ci
COPY crates/server/web/ ./
RUN npm run build

# ── Stage 2: Build headless Linux server binary (no GUI/GTK deps) ──
FROM rust:1.89-slim-bookworm AS builder
WORKDIR /app
RUN apt-get update && apt-get install -y --no-install-recommends pkg-config libssl-dev \
    && rm -rf /var/lib/apt/lists/*

COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY --from=web /app/crates/server/web/dist ./crates/server/web/dist

RUN cargo build --release -p unilang --no-default-features \
    && strip target/release/unilang

# ── Stage 3: Minimal non-root runtime image ──
FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && useradd -m -u 1000 -s /usr/sbin/nologin unilang \
    && mkdir -p /data && chown -R unilang:unilang /data

COPY --from=builder /app/target/release/unilang /usr/local/bin/unilang

USER unilang
WORKDIR /data
VOLUME ["/data"]

ENV UNILANG_HOST=0.0.0.0 \
    UNILANG_PORT=47821 \
    UNILANG_DB=/data/unilang.db \
    UNILANG_ENGINES=/data/engines.toml \
    XDG_DATA_HOME=/data

EXPOSE 47821

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD curl -fsS http://127.0.0.1:${UNILANG_PORT}/api/health >/dev/null || exit 1

ENTRYPOINT ["/usr/local/bin/unilang"]
CMD ["serve"]
