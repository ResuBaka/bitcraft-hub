# Local receive-buffer patch

Upstream: [tokio-websockets 0.13.3](https://crates.io/crates/tokio-websockets/0.13.3), MIT.
Crate SHA-256: `d52efb639344a7c6adb8e62c6f3d2c19c001ff1b79a5041ba1c6ed42e19c6aa5`.

The SDK's private FramedRead otherwise retains the largest compressed regional
snapshot for the lifetime of each socket. After splitting off a frame of at
least 1 MiB, copy only a small unread tail (at most 64 KiB) into independent
storage. Frame validation, fragmentation, and zero-copy payload delivery are
unchanged. See the regression test at the end of `src/proto/codec.rs`.

Only library sources, README, LICENSE and the original manifest through the
dev-dependencies are included. Remove the workspace patch when upstream
releases oversized frames, or reapply the codec change when upgrading.
