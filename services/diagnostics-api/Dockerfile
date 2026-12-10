# syntax=docker/dockerfile:1
#
# ClipLite diagnostics API. The build context MUST be the repository root: the
# server has a path dependency on crates/cliplite-diag (which inherits from the
# root Cargo.toml) and embeds docs/privacy.md. From the repo root:
#
#   docker build -f services/diagnostics-api/Dockerfile -t cliplite-diagnostics .
#
# Production runs on Cloud Run: .github/workflows/diagnostics-api.yml builds,
# pushes and deploys this image. Cloud Run sets PORT (8080), which the server reads.

# ---- Dashboard (React + Vite) ----------------------------------------------
FROM node:22-bookworm-slim AS dashboard
WORKDIR /dashboard
COPY services/diagnostics-api/dashboard/package.json services/diagnostics-api/dashboard/package-lock.json ./
RUN npm ci
COPY services/diagnostics-api/dashboard/ ./
RUN npm run build

# ---- Server (Rust) ---------------------------------------------------------
FROM rust:1-bookworm AS server
WORKDIR /src
COPY Cargo.toml ./Cargo.toml
COPY crates/cliplite-diag ./crates/cliplite-diag
COPY docs/privacy.md ./docs/privacy.md
COPY services/diagnostics-api ./services/diagnostics-api
WORKDIR /src/services/diagnostics-api
RUN cargo build --release --locked

# ---- Runtime ---------------------------------------------------------------
FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --no-create-home --shell /usr/sbin/nologin cliplite

COPY --from=server /src/services/diagnostics-api/target/release/cliplite-diagnostics-api /usr/local/bin/cliplite-diagnostics-api
COPY --from=dashboard /dashboard/dist /srv/dashboard

# Secrets and connection settings (DATABASE_URL, S3_*, SESSION_KEY, ...) come from the
# environment at run time (the platform's secret store); none are baked into the image.
ENV DASHBOARD_DIR=/srv/dashboard \
    PORT=8080 \
    RUST_LOG=info

USER cliplite
EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=3s --start-period=20s --retries=3 \
    CMD curl -fsS "http://127.0.0.1:${PORT}/healthz" || exit 1

CMD ["cliplite-diagnostics-api"]
