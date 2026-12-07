# Stage 1: Build Web Frontend
FROM node:24-bookworm-slim AS web-builder
RUN corepack enable && corepack prepare pnpm@11.7.0 --activate
WORKDIR /src
COPY package.json pnpm-workspace.yaml ./
COPY packages ./packages
COPY apps/web ./apps/web
RUN pnpm install --no-frozen-lockfile && pnpm --filter @lumi/web build

# Stage 2: Build Single-Binary lumid
FROM rust:1-bookworm AS rust-builder
WORKDIR /src
COPY Cargo.toml ./
COPY crates ./crates
COPY apps/desktop ./apps/desktop
COPY --from=web-builder /src/apps/web/dist ./apps/web/dist
RUN cargo build --release -p lumid

# Stage 3: Minimal Self-Contained Runtime
FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=rust-builder /src/target/release/lumid /usr/local/bin/lumid
VOLUME ["/data"]
ENV LUMID_BIND=0.0.0.0:8080
ENV LUMID_DATA_DIR=/data
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/lumid", "serve"]
