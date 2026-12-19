# SpacetimeDB Rust client

This is the Rust SDK from [ResuBaka/SpacetimeDB at 62b6ec8](https://github.com/ResuBaka/SpacetimeDB/tree/62b6ec8d0a438b81b8e9165de2c924605c046514/sdks/rust).
It is subject to the [SpacetimeDB Business Source License](LICENSE), including
its production-use conditions. The source and license are copied from the same
revision used by the API before vendoring. The standalone Cargo manifest
resolves the original workspace dependencies using the API lockfile.

Local changes in `src/websocket.rs` parallelize decoding short native frames
already buffered during a burst. Completed batches are delivered in wire
order. Debug logging and payload capture use the serial path. The rest of the
SDK, including generated-binding interfaces and the cache, is unchanged.
The standalone tests omit upstream's `actual_server_frames_decode_in_the_sdk`
integration test, which requires the full SpacetimeDB server workspace.
