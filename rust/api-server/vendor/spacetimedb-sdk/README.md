# SpacetimeDB Rust client

This is the Rust SDK from [ResuBaka/SpacetimeDB at b89d7282c](https://github.com/ResuBaka/SpacetimeDB/tree/b89d7282c3ab06c4c9bc9e45c06b65dd4e2095ff/sdks/rust).
It is subject to the [SpacetimeDB Business Source License](LICENSE), including
its production-use conditions. The standalone manifest pins the SpacetimeDB
dependencies to the same revision used to generate the regional and global
`module_bindings/mod.rs` files. Keep the existing per-type query helpers when
regenerating dispatch: for row types shared with private staging tables,
check that the CLI preserves all public indexed columns.

Local changes in `src/websocket.rs` parallelize decoding short native frames
already buffered during a burst. Completed batches are delivered in wire
order. Debug logging and payload capture use the serial path. Serial frames
and batch fallbacks share the connection's reusable decoder. The rest of the
SDK, including generated-binding interfaces and the cache, is unchanged.
The standalone tests omit upstream's `actual_server_frames_decode_in_the_sdk`
integration test, which requires the full SpacetimeDB server workspace.
