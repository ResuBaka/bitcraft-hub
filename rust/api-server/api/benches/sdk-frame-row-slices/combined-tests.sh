#!/usr/bin/env bash
# Run in the rebased SDK worktree; use a separate CARGO_TARGET_DIR.
set -eu
export RUSTFLAGS="${RUSTFLAGS:---cfg tokio_unstable -C link-arg=-fuse-ld=/usr/bin/mold}"
export CARGO_PROFILE_TEST_DEBUG=0 CARGO_PROFILE_DEV_DEBUG=0
export OPENSSL_LIB_DIR="${OPENSSL_LIB_DIR:-/usr/lib/openssl-3}"
export OPENSSL_INCLUDE_DIR="${OPENSSL_INCLUDE_DIR:-/usr/include/openssl-3}"
cargo +1.93.0 test --locked --offline -p spacetimedb-sats --lib
for mode in default cacheless retained; do
    flags=()
    features=native-small-gzip
    if [[ $mode != default ]]; then flags+=(--no-default-features); fi
    if [[ $mode == retained ]]; then features+=,retain-row-bytes; fi
    cargo +1.93.0 test --locked --offline -p spacetimedb-sdk --lib --test streaming_decompression \
        "${flags[@]}" --features "$features"
done
cargo +1.93.0 test --locked --offline -p spacetimedb-sdk --lib --no-default-features
cargo +1.93.0 check --locked --offline -p spacetimedb-sdk --target wasm32-unknown-unknown \
    --no-default-features --features browser,native-small-gzip
