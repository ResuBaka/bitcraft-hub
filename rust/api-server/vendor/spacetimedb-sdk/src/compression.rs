use crate::websocket::{WsConnection, WsError};
use bytes::Bytes;
use spacetimedb_client_api_messages::websocket as ws;
use spacetimedb_client_api_messages::websocket::v2::ServerMessage;
use std::borrow::Cow;
use std::io::{self, Cursor, Read as _};
use std::sync::Arc;
use ws::common::{
    SERVER_MSG_COMPRESSION_TAG_BROTLI as BROTLI, SERVER_MSG_COMPRESSION_TAG_GZIP as GZIP,
    SERVER_MSG_COMPRESSION_TAG_ZSTD as ZSTD,
};

#[cfg(not(target_arch = "wasm32"))]
mod brotli_scratch;

#[cfg(not(target_arch = "wasm32"))]
const TRANSACTION_LIMIT: usize = 16 * 1024;

/// One per WebSocket. Reuse allocations, but start each independent message
/// with empty history and a fresh checksum.
#[derive(Default)]
pub(crate) struct ConnectionDecoder {
    #[cfg(all(feature = "native-small-gzip", not(feature = "browser"), not(target_arch = "wasm32")))]
    small_gzip: crate::native_small_gzip::SmallGzip,
    gzip: Option<Box<flate2::bufread::GzDecoder<Cursor<Bytes>>>>,
    #[cfg(not(target_arch = "wasm32"))]
    zstd: Option<zstd::zstd_safe::DCtx<'static>>,
    #[cfg(not(target_arch = "wasm32"))]
    brotli: Option<Box<brotli_scratch::Scratch>>,
    #[cfg(not(target_arch = "wasm32"))]
    output: Vec<u8>,
}

impl ConnectionDecoder {
    pub(crate) fn decode(&mut self, wire: &Bytes) -> Result<ServerMessage, WsError> {
        match wire.first().copied() {
            Some(GZIP) => {
                #[cfg(all(feature = "native-small-gzip", not(feature = "browser"), not(target_arch = "wasm32")))]
                if let Some(result) = self.small_gzip.try_decode(wire) {
                    return result;
                }
                self.decode_gzip(wire)
            }
            #[cfg(not(target_arch = "wasm32"))]
            Some(tag @ (ZSTD | BROTLI)) if wire.len() <= TRANSACTION_LIMIT => {
                if let Some(message) = self.try_transaction(tag, &wire[1..]) {
                    return Ok(message);
                }
                WsConnection::parse_response(wire)
            }
            _ => WsConnection::parse_response(wire),
        }
    }

    fn decode_gzip(&mut self, wire: &Bytes) -> Result<ServerMessage, WsError> {
        let input = Cursor::new(wire.slice(1..));
        let reader = if let Some(decoder) = &mut self.gzip {
            // reset() left an empty cursor and has not read the next header.
            *decoder.get_mut() = input;
            decoder
        } else {
            self.gzip.insert(Box::new(flate2::bufread::GzDecoder::new(input)))
        };
        #[cfg(feature = "streaming-decompression")]
        let result = crate::streaming_decompression::decode_gzip(
            &mut **reader,
            wire.len(),
            crate::streaming_decompression::BLOCK_INITIAL_ROWS,
        );
        #[cfg(not(feature = "streaming-decompression"))]
        let result = {
            let mut plain = Vec::new();
            reader
                .read_to_end(&mut plain)
                .map_err(|source| WsError::Decompress {
                    scheme: "gzip",
                    source: Arc::new(source),
                })
                .and_then(|_| {
                    spacetimedb_sats::bsatn::from_slice(&plain).map_err(|source| WsError::DeserializeMessage { source })
                })
        };
        if matches!(result, Err(WsError::Decompress { .. })) {
            // The member may not have reached EOF. Discard its parser state.
            self.gzip = None;
        } else {
            // Release the payload and optional header fields before the next await.
            reader.reset(Cursor::default());
        }
        result
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn try_transaction(&mut self, tag: u8, data: &[u8]) -> Option<ServerMessage> {
        use zstd::zstd_safe;
        self.output.resize(TRANSACTION_LIMIT, 0);
        let n = match tag {
            ZSTD => {
                // Only a single ordinary frame like the server emits: checksum,
                // no dictionary or pledged size. One-shot decoding doesn't enforce
                // the streaming window limit, so restrict the window to <= 128 MiB
                // (RFC 8878, Window_Descriptor = (27 - 10) << 3).
                if data.get(..4)? != zstd_safe::MAGICNUMBER.to_le_bytes()
                    || *data.get(4)? != 4
                    || *data.get(5)? > (27 - 10) << 3
                    || zstd_safe::find_frame_compressed_size(data).ok()? != data.len()
                {
                    return None;
                }
                let decoder = self.zstd.get_or_insert_with(zstd_safe::DCtx::create);
                decoder.decompress(self.output.as_mut_slice(), data).ok()?
            }
            BROTLI => self.brotli.get_or_insert_default().decompress(data, &mut self.output)?,
            _ => return None,
        };
        let plain = &self.output[..n];
        // Keep initial-list blocking and all error reporting on the regular path.
        if plain.first() != Some(&4) {
            return None;
        }
        spacetimedb_sats::bsatn::from_slice(plain).ok()
    }
}

fn brotli_decompress(bytes: &[u8]) -> Result<Vec<u8>, io::Error> {
    let mut decompressed = Vec::new();
    brotli::BrotliDecompress(&mut &bytes[..], &mut decompressed)?;
    Ok(decompressed)
}

fn gzip_decompress(bytes: &[u8]) -> Result<Vec<u8>, io::Error> {
    let mut decompressed = Vec::new();
    let _ = flate2::read::GzDecoder::new(bytes).read_to_end(&mut decompressed)?;
    Ok(decompressed)
}

#[cfg(not(target_arch = "wasm32"))]
fn zstd_decompress(bytes: &[u8]) -> Result<Vec<u8>, io::Error> {
    zstd::stream::decode_all(bytes)
}

// Browser targets must not depend on native libzstd. Also exercised on native
// test runs against frames produced by the same encoder as the server.
#[cfg(any(target_arch = "wasm32", test))]
fn zstd_decompress_portable(bytes: &[u8]) -> Result<Vec<u8>, io::Error> {
    let mut decoder = ruzstd::decoding::StreamingDecoder::new(bytes).map_err(io::Error::other)?;
    let mut output = Vec::new();
    decoder.read_to_end(&mut output)?;
    verify_zstd_checksum(&decoder.decoder)?;
    Ok(output)
}

#[cfg(any(target_arch = "wasm32", test))]
pub(crate) fn verify_zstd_checksum(decoder: &ruzstd::decoding::FrameDecoder) -> io::Result<()> {
    // ruzstd exposes the stored/calculated checksums but does not compare them.
    if let Some(expected) = decoder.get_checksum_from_data()
        && decoder.get_calculated_checksum() != Some(expected)
    {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Zstd checksum mismatch"));
    }
    Ok(())
}

#[cfg(target_arch = "wasm32")]
fn zstd_decompress(bytes: &[u8]) -> Result<Vec<u8>, io::Error> {
    zstd_decompress_portable(bytes)
}

/// Decompresses a `ServerMessage` encoded in BSATN into the raw BSATN
/// for further deserialization.
pub(crate) fn decompress_server_message(raw: &[u8]) -> Result<Cow<'_, [u8]>, WsError> {
    let err_decompress = |scheme| {
        move |source| WsError::Decompress {
            scheme,
            source: Arc::new(source),
        }
    };
    match raw {
        [] => Err(WsError::EmptyMessage),
        [ws::common::SERVER_MSG_COMPRESSION_TAG_NONE, bytes @ ..] => Ok(Cow::Borrowed(bytes)),
        [BROTLI, bytes @ ..] => brotli_decompress(bytes)
            .map(Cow::Owned)
            .map_err(err_decompress("brotli")),
        [GZIP, bytes @ ..] => gzip_decompress(bytes).map(Cow::Owned).map_err(err_decompress("gzip")),
        [ZSTD, bytes @ ..] => zstd_decompress(bytes).map(Cow::Owned).map_err(err_decompress("zstd")),
        [c, ..] => Err(WsError::UnknownCompressionScheme { scheme: *c }),
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use spacetimedb_sats::bsatn;
    use std::io::Write;

    fn encode(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), -2).unwrap();
        encoder.include_checksum(true).unwrap();
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }

    fn check_parity(decoder: &mut ConnectionDecoder, wire: &Bytes) {
        let canonical = |result: Result<ServerMessage, WsError>| {
            result.map(|m| bsatn::to_vec(&m).unwrap()).map_err(|e| e.to_string())
        };
        assert_eq!(
            canonical(decoder.decode(wire)),
            canonical(WsConnection::parse_response(wire))
        );
    }

    #[test]
    fn gzip_reuses_inflater_and_releases_input_between_messages() {
        let gzip = |plain: &[u8]| {
            // Optional header fields always exercise the flate2 path.
            let mut writer = flate2::GzBuilder::new().filename("test").write(
                vec![ws::common::SERVER_MSG_COMPRESSION_TAG_GZIP],
                flate2::Compression::fast(),
            );
            writer.write_all(plain).unwrap();
            Bytes::from(writer.finish().unwrap())
        };
        let mut decoder = ConnectionDecoder::default();
        let tx = gzip(&[4, 0, 0, 0, 0]);
        let message = ServerMessage::SubscriptionError(ws::v2::SubscriptionError {
            request_id: None,
            query_set_id: ws::common::QuerySetId::new(1),
            error: "large".repeat(10_000).into(),
        });
        let large = gzip(&bsatn::to_vec(&message).unwrap());
        check_parity(&mut decoder, &large);
        let first = std::ptr::from_ref(decoder.gzip.as_deref().unwrap());
        for wire in [&tx, &gzip(&[4, 1]), &large, &tx] {
            check_parity(&mut decoder, wire);
            let reader = decoder.gzip.as_deref().unwrap();
            assert!(std::ptr::eq(first, reader));
            assert!(reader.get_ref().get_ref().is_empty());
            assert!(reader.header().is_none());
        }
        let mut bad_crc = tx.to_vec();
        let crc = bad_crc.len() - 8;
        bad_crc[crc] ^= 1;
        for invalid in [tx.slice(..6), tx.slice(..tx.len() - 1), Bytes::from(bad_crc)] {
            check_parity(&mut decoder, &invalid);
            assert!(decoder.gzip.is_none());
            check_parity(&mut decoder, &tx);
        }
    }

    #[test]
    fn zstd_context_is_reusable_after_bad_or_oversized_frames() {
        let mut decoder = ConnectionDecoder::default();
        let wire = |frame: &[u8]| Bytes::from([&[ws::common::SERVER_MSG_COMPRESSION_TAG_ZSTD][..], frame].concat());
        let tx = encode(&[4, 0, 0, 0, 0]);
        let tag = ws::common::SERVER_MSG_COMPRESSION_TAG_ZSTD;
        assert!(decoder.try_transaction(tag, &tx).is_some());
        let scratch = decoder.output.as_ptr();
        let mut bad_crc = tx.clone();
        *bad_crc.last_mut().unwrap() ^= 1;
        let mut large = vec![0; 17 * 1024];
        large[0] = 4;
        let mut huge_window = tx.clone();
        huge_window[5] = 144;
        for frame in [
            bad_crc,
            encode(&large),
            encode(&[4, 1]),
            [tx.as_slice(), &encode(&[])].concat(),
            huge_window,
        ] {
            assert!(decoder.try_transaction(tag, &frame).is_none());
            check_parity(&mut decoder, &wire(&frame));
            check_parity(&mut decoder, &wire(&tx));
        }
        for end in 0..tx.len() {
            check_parity(&mut decoder, &wire(&tx[..end]));
            check_parity(&mut decoder, &wire(&tx));
        }
        assert_eq!(decoder.output.as_ptr(), scratch);
    }

    #[test]
    fn brotli_scratch_handles_independent_streams_and_mixed_codecs() {
        let mut decoder = ConnectionDecoder::default();
        let compress = |plain: &[u8]| {
            let mut wire = vec![BROTLI];
            let params = brotli::enc::BrotliEncoderParams {
                quality: 1,
                ..Default::default()
            };
            brotli::BrotliCompress(&mut &plain[..], &mut wire, &params).unwrap();
            Bytes::from(wire)
        };
        let tx = [4, 0, 0, 0, 0];
        let mut plain = vec![0; TRANSACTION_LIMIT];
        plain[..tx.len()].copy_from_slice(&tx);
        let full = compress(&plain);
        assert!(decoder.try_transaction(BROTLI, &full[1..]).is_some());
        let scratch = decoder.output.as_ptr();
        let short = compress(&tx);
        let zstd = Bytes::from([&[ZSTD][..], &encode(&tx)].concat());
        let mut extra = full.to_vec();
        extra.push(0);
        plain.push(0);
        for wire in [compress(&plain), compress(&tx[..3]), extra.into(), zstd] {
            check_parity(&mut decoder, &wire);
            check_parity(&mut decoder, &short);
        }
        for end in 1..full.len() {
            check_parity(&mut decoder, &full.slice(..end));
            check_parity(&mut decoder, &full);
        }
        assert_eq!(decoder.output.as_ptr(), scratch);
    }

    #[test]
    fn zstd_frames_decode_on_native_and_portable_paths() {
        let message = ws::v2::ServerMessage::SubscriptionError(ws::v2::SubscriptionError {
            request_id: Some(7),
            query_set_id: ws::common::QuerySetId::new(3),
            error: "example error ".repeat(400000).into(),
        });
        let bytes = spacetimedb_sats::bsatn::to_vec(&message).unwrap();
        let frame = encode(&bytes);
        assert_eq!(zstd_decompress_portable(&frame).unwrap(), bytes);
        let mut wire = vec![ws::common::SERVER_MSG_COMPRESSION_TAG_ZSTD];
        wire.extend_from_slice(&frame);
        assert_eq!(decompress_server_message(&wire).unwrap().as_ref(), bytes);
        let decoded = crate::websocket::WsConnection::parse_response(&wire).unwrap();
        assert_eq!(spacetimedb_sats::bsatn::to_vec(&decoded).unwrap(), bytes);
    }

    #[test]
    fn zstd_truncation_and_corruption_are_errors() {
        let frame = encode(&vec![42; 1024 * 1024]);
        for end in [0, 1, frame.len() / 2, frame.len() - 1] {
            assert!(zstd_decompress(&frame[..end]).is_err());
            assert!(zstd_decompress_portable(&frame[..end]).is_err());
        }
        let mut corrupted = frame;
        *corrupted.last_mut().unwrap() ^= 1;
        assert!(zstd_decompress(&corrupted).is_err());
        assert!(zstd_decompress_portable(&corrupted).is_err());
        let mut wire = vec![ws::common::SERVER_MSG_COMPRESSION_TAG_ZSTD];
        wire.extend_from_slice(&corrupted);
        assert!(matches!(
            decompress_server_message(&wire),
            Err(WsError::Decompress { scheme: "zstd", .. })
        ));
        assert!(matches!(
            crate::websocket::WsConnection::parse_response(&wire),
            Err(WsError::Decompress { scheme: "zstd", .. })
        ));
    }

    #[test]
    fn legacy_tags_and_uncompressed_frames_still_work() {
        assert!(matches!(decompress_server_message(&[]), Err(WsError::EmptyMessage)));
        assert!(matches!(
            decompress_server_message(&[255]),
            Err(WsError::UnknownCompressionScheme { .. })
        ));
        assert_eq!(decompress_server_message(&[0, 10, 20]).unwrap().as_ref(), &[10, 20]);
        let mut brotli = vec![ws::common::SERVER_MSG_COMPRESSION_TAG_BROTLI];
        brotli::BrotliCompress(&mut &b"payload"[..], &mut brotli, &Default::default()).unwrap();
        assert_eq!(decompress_server_message(&brotli).unwrap().as_ref(), b"payload");
        let mut gzip = vec![ws::common::SERVER_MSG_COMPRESSION_TAG_GZIP];
        let mut encoder = flate2::write::GzEncoder::new(&mut gzip, flate2::Compression::fast());
        encoder.write_all(b"payload").unwrap();
        encoder.finish().unwrap();
        assert_eq!(decompress_server_message(&gzip).unwrap().as_ref(), b"payload");
    }
}
