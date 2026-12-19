FROM lukemathwalker/cargo-chef:latest-rust-1 AS chef
WORKDIR /usr/src/api-server

FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS builder
# Use the measured CPU-optimized profile for dependencies and the application.
ENV CARGO_PROFILE_RELEASE_OPT_LEVEL=3 \
    CARGO_PROFILE_RELEASE_LTO=thin

COPY --from=planner /usr/src/api-server/recipe.json recipe.json
# Patched path dependencies live outside the workspace recipe.
COPY vendor/tokio-websockets vendor/tokio-websockets
COPY vendor/spacetimedb-sdk vendor/spacetimedb-sdk
# Build dependencies - this is the caching Docker layer!
RUN apt update && apt install cmake binutils -y
RUN cargo chef cook --release --recipe-path recipe.json
# Build the application with the dependencies already compiled in target/.
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/git/db \
    --mount=type=cache,target=/usr/local/cargo/registry/ \
    cargo build --release --bin bitcraft-hub-api && \
    objcopy --compress-debug-sections=zlib target/release/bitcraft-hub-api && \
    mv target/release/bitcraft-hub-api .


FROM debian:trixie-slim

# Return freed memory promptly without retaining transparent huge pages.
ENV MIMALLOC_ALLOW_THP=0 \
    MIMALLOC_PURGE_DELAY=0

WORKDIR /usr/src/api-server

RUN --mount=type=cache,target=/var/cache/apt,sharing=locked \
    --mount=type=cache,target=/var/lib/apt,sharing=locked \
    apt update && apt install --no-install-recommends libssl3t64 ca-certificates -y

COPY --from=builder /usr/src/api-server/bitcraft-hub-api /usr/local/bin/bitcraft-hub-api
COPY --chmod=0755 docker/generate-world-map /usr/local/bin/generate-world-map
# Preserve existing Compose commands that refer to the binary by relative path.
RUN ln -s /usr/local/bin/bitcraft-hub-api ./bitcraft-hub-api

CMD ["bitcraft-hub-api", "serve"]
