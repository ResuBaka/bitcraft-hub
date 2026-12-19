// Generated bindings are checked in so normal builds do not need protoc.
fn main() -> std::io::Result<()> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/websocket/protobuf");
    prost_build::Config::new()
        .out_dir(&dir)
        .compile_protos(&[dir.join("websocket.proto")], std::slice::from_ref(&dir))
}
