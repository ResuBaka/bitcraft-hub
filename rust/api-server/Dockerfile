FROM lukemathwalker/cargo-chef:latest-rust-1.100.1 AS chef
WORKDIR /usr/src/api-server

FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS builder
# Use the measured CPU-optimized profile for dependencies and the application.
ENV CARGO_PROFILE_RELEASE_OPT_LEVEL=3 \
    CARGO_PROFILE_RELEASE_LTO=thin

RUN apt update && apt install cmake binutils -y

COPY --from=planner /usr/src/api-server/recipe.json recipe.json
# The patched WebSocket transport lives outside the workspace recipe.
COPY vendor/tokio-websockets vendor/tokio-websockets
# Share the pinned SDK checkout and registry downloads across both builds.
RUN --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/usr/local/cargo/registry \
    cargo chef cook --locked --release --recipe-path recipe.json
# Build the application with the dependencies already compiled in target/.
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/usr/local/cargo/registry \
    cargo build --locked --release --bin bitcraft-hub-api && \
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
