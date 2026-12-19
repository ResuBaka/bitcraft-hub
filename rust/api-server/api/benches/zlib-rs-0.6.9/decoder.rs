// Benchmark-only access to the native receive path in the archived SDK.
pub struct ReplayDecoder(Option<crate::native_small_gzip::SmallGzip>);

impl Default for ReplayDecoder {
    fn default() -> Self {
        Self(
            std::env::var_os("RUST_GZIP_ONLY")
                .is_none()
                .then(Default::default),
        )
    }
}

impl ReplayDecoder {
    pub fn decode(
        &mut self,
        wire: &[u8],
    ) -> std::result::Result<spacetimedb_client_api_messages::websocket::v2::ServerMessage, String>
    {
        self.0
            .as_mut()
            .and_then(|native| native.try_decode(wire))
            .unwrap_or_else(|| crate::streaming_decompression::decode(wire))
            .map_err(|err| err.to_string())
    }
}
