//! Bounded, connection-local fast path. `None` means replay the original frame
//! through the ordinary decoder, including its error and trailer handling.
use crate::streaming_decompression::{SMALL_PLAIN_BYTES, SMALL_WIRE_BYTES};
use crate::websocket::WsError;
use libdeflater::Decompressor;
use spacetimedb_client_api_messages::websocket::{common::SERVER_MSG_COMPRESSION_TAG_GZIP, v2::ServerMessage};

// Reuse the output alongside libdeflate's tables. Keep both out of the
// connection future, and allocate neither until the first eligible frame.
const OUTPUT_LIMIT: usize = 16 * 1024;
#[derive(Default)]
pub(crate) struct SmallGzip(Option<(Decompressor, Box<[u8]>)>);

impl SmallGzip {
    pub(crate) fn try_decode(&mut self, wire: &[u8]) -> Option<Result<ServerMessage, WsError>> {
        // Only the simple gzip header (in particular, no unverified FHCRC) and
        // a single final dynamic block. Fixed codes include reserved symbols
        // that libdeflate and zlib don't handle identically.
        let [SERVER_MSG_COMPRESSION_TAG_GZIP, data @ ..] = wire else {
            return None;
        };
        if wire.len() > OUTPUT_LIMIT || data.len() < 20 || data[..4] != [0x1f, 0x8b, 8, 0] || data[10] & 7 != 5 {
            return None;
        }
        // A hint only: if there is trailing data this needn't be the first
        // member's ISIZE. Never use it to allocate, accept or reject a frame.
        let hint = u32::from_le_bytes(data.last_chunk().copied()?) as usize;
        if hint > OUTPUT_LIMIT || (wire.len() > SMALL_WIRE_BYTES && hint < SMALL_PLAIN_BYTES) {
            return None;
        }
        let (decoder, scratch) = self
            .0
            .get_or_insert_with(|| (Decompressor::new(), vec![0; OUTPUT_LIMIT].into_boxed_slice()));
        let n = decoder.gzip_decompress(data, scratch).ok()?;
        if !ordinary_trees(&data[10..])? {
            return None;
        }
        let bytes = &scratch[..n];
        if wire.len() <= SMALL_WIRE_BYTES && n < SMALL_PLAIN_BYTES {
            return Some(
                spacetimedb_sats::bsatn::from_slice(bytes).map_err(|source| WsError::DeserializeMessage { source }),
            );
        }
        // The streaming decoder owns snapshot validation and reports different
        // errors on short fields. Only bypass it on a successful v2 transaction.
        if bytes.first() != Some(&4) {
            return None;
        }
        spacetimedb_sats::bsatn::from_slice(bytes).ok().map(Ok)
    }
}

// libdeflate deliberately accepts more DEFLATE bitstreams than zlib does:
// reserved alphabet sizes and empty/singleton Huffman codes (both bit values
// can map to the same symbol). A valid gzip checksum alone cannot distinguish
// these. Only use a successful inflate if all three alphabets were complete,
// with no reserved symbols. We only read the bounded first block's tree
// description, not any payload symbols. The first block must also be the last.
fn ordinary_trees(block: &[u8]) -> Option<bool> {
    fn peek(block: &[u8], pos: usize) -> Option<u16> {
        let word = u16::from_le_bytes(*block.get(pos / 8..)?.first_chunk()?);
        Some(word >> (pos % 8))
    }
    let header = u32::from_le_bytes(*block.first_chunk()?);
    let literals = 257 + ((header >> 3) & 31) as usize;
    let distances = 1 + ((header >> 8) & 31) as usize;
    if literals > 286 || distances > 30 {
        return Some(false);
    }
    let count = 4 + ((header >> 13) & 15) as usize;
    let mut pos = 17;
    let mut lengths = [0u8; 19];
    let mut counts = [0u8; 8];
    const ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];
    for &sym in &ORDER[..count] {
        let bits = (peek(block, pos)? & 7) as u8;
        pos += 3;
        lengths[sym] = bits;
        counts[usize::from(bits)] += 1;
    }
    // Canonical code -> 7-bit, least-significant-bit-first lookup.
    let mut next = [0u16; 8];
    for len in 2..=7 {
        next[len] = (next[len - 1] + u16::from(counts[len - 1])) * 2;
    }
    if next[7] + u16::from(counts[7]) != 128 {
        return Some(false);
    }
    // Fold run decoding and the contribution of one codeword to the
    // 15-bit code space into the precode table.
    const REPEAT: u32 = u32::MAX;
    #[derive(Clone, Copy, Default)]
    struct Entry {
        bits: u8,
        total_bits: u8,
        base: u8,
        mask: u8,
        space: u32,
    }
    let mut lookup = [Entry::default(); 128];
    for (sym, &bits) in lengths.iter().enumerate().filter(|(_, bits)| **bits != 0) {
        let (space, base, extra) = match sym {
            16 => (REPEAT, 3, 2),
            17 => (0, 3, 3),
            18 => (0, 11, 7),
            0 => (0, 1, 0),
            _ => (1 << (15 - sym), 1, 0),
        };
        let entry = Entry {
            bits,
            total_bits: bits + extra,
            base,
            mask: (1 << extra) - 1,
            space,
        };
        let code = &mut next[usize::from(bits)];
        let mut i = usize::from(code.reverse_bits() >> (16 - bits));
        while i < lookup.len() {
            lookup[i] = entry;
            i += 1 << bits;
        }
        *code += 1;
    }
    if lookup[usize::from(peek(block, pos)? & 127)].space == REPEAT {
        return None; // No previous code length to repeat.
    }
    let mut end = 0;
    let mut prev = 0;
    let mut space = 0;
    for stop in [literals, literals + distances] {
        while end < stop {
            // Even unaligned, 64 bits cover four runs (each at most 7 code
            // bits + 7 extra bits). The verified member includes an 8-byte
            // trailer, so even the last load has enough lookahead.
            let mut word = u64::from_le_bytes(*block.get(pos / 8..)?.first_chunk()?) >> (pos % 8);
            for _ in 0..4 {
                let entry = lookup[word as usize & 127];
                let run = usize::from(entry.base + ((word >> entry.bits) as u8 & entry.mask));
                word >>= entry.total_bits;
                pos += usize::from(entry.total_bits);
                if entry.space != REPEAT {
                    prev = entry.space as usize;
                }
                space += run * prev;
                end += run;
                if end >= stop {
                    break;
                }
            }
        }
        // A run can span both alphabets. Carry the excess into the next
        // sum, checking Kraft equality separately for each alphabet.
        let excess = (end - stop) * prev;
        if space - excess != 1 << 15 {
            return Some(false);
        }
        space = excess;
    }
    // A successful final block also necessarily decoded end-of-block.
    Some(end == literals + distances)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::streaming_decompression::decode;
    use spacetimedb_sats::bsatn;
    use std::io::Write as _;

    // A final dynamic block encoding the BSATN TransactionUpdate with zero query
    // sets: literal 4, literal 0, length 3 at distance 1, end-of-block.
    // Control the distance alphabet independently of the member CRC and size.
    fn empty_tx(distances: usize, singleton: bool, distance_bit: u8) -> Vec<u8> {
        member(4, distances, singleton, distance_bit)
    }

    fn with_block(tag: u8, encode: impl FnOnce(&mut dyn FnMut(u8, u8))) -> Vec<u8> {
        let mut wire = vec![2, 31, 139, 8, 0, 0, 0, 0, 0, 0, 255];
        let mut pos = 0;
        encode(&mut |v, n| {
            for i in 0..n {
                if pos % 8 == 0 {
                    wire.push(0);
                }
                *wire.last_mut().unwrap() |= ((v >> i) & 1) << (pos % 8);
                pos += 1;
            }
        });
        let mut crc = flate2::Crc::new();
        crc.update(&[tag, 0, 0, 0, 0]);
        wire.extend(crc.sum().to_le_bytes());
        wire.extend(5u32.to_le_bytes());
        wire
    }

    fn member(tag: u8, distances: usize, singleton: bool, distance_bit: u8) -> Vec<u8> {
        with_block(tag, |bits| {
            bits(5, 3);
            bits(1, 5); // 258 literal/length symbols
            bits((distances - 1) as u8, 5);
            bits(14, 4); // 18 precode lengths; 0,1,2,18 each use two bits
            for sym in [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1] {
                bits(if matches!(sym, 0 | 1 | 2 | 18) { 2 } else { 0 }, 3);
            }
            for sym in 0..258 {
                bits(u8::from(matches!(sym, 0 | 256 | 257) || sym == usize::from(tag)), 2);
            }
            for sym in 0..distances {
                bits(if sym == 0 || (!singleton && sym == 1) { 2 } else { 0 }, 2);
            }
            bits(2, 2); // literal tag
            bits(0, 2); // literal 0
            bits(3, 2); // length 3
            bits(distance_bit, 1);
            bits(1, 2); // end
        })
    }

    fn parity(dec: &mut SmallGzip, wire: &[u8]) {
        let comparable = |r: Result<ServerMessage, WsError>| {
            r.map(|m| bsatn::to_vec(&m).unwrap()).map_err(|e| format!("{e:?}: {e}"))
        };
        let actual = dec.try_decode(wire).unwrap_or_else(|| decode(wire));
        assert_eq!(comparable(actual), comparable(decode(wire)));
    }

    #[test]
    fn repeat_spanning_literal_and_distance_trees() {
        let dec = &mut SmallGzip::default();
        for repeat in 4..=6 {
            let wire = with_block(4, |bits| {
                bits(5, 3);
                bits(1, 5); // 258 literals
                bits(3, 5); // 4 distances
                bits(12, 4); // 16 precode lengths: 2,16,17,18 each use two bits
                for i in 0..16 {
                    bits(if i < 3 || i == 15 { 2 } else { 0 }, 3);
                }
                bits(0, 2); // literal 0 has length 2
                bits(1, 2); // 17: skip three
                bits(0, 3);
                bits(0, 2); // literal 4 has length 2
                for skip in [138, 113] {
                    bits(3, 2); // 18: skip through literal 255
                    bits(skip - 11, 7);
                }
                bits(0, 2); // end-of-block has length 2
                bits(2, 2); // 16: repeat for literal 257 and all four distances
                bits(repeat - 3, 2);
                for code in [2, 0, 3, 0, 1] {
                    bits(code, 2); // same message, now with two-bit distance codes
                }
            });
            assert_eq!(ordinary_trees(&wire[11..]), Some(repeat == 5));
            assert_eq!(matches!(dec.try_decode(&wire), Some(Ok(_))), repeat == 5);
            parity(dec, &wire);
        }
    }

    #[test]
    fn permissive_native_success_is_not_sdk_success() {
        let dec = &mut SmallGzip::default();
        let valid = empty_tx(2, false, 0);
        assert!(dec.try_decode(&valid).unwrap().is_ok());
        let bad_bsatn = member(255, 2, false, 0);
        assert!(matches!(
            dec.try_decode(&bad_bsatn),
            Some(Err(WsError::DeserializeMessage { .. }))
        ));
        parity(dec, &bad_bsatn);
        for wire in [empty_tx(31, false, 0), empty_tx(2, true, 1), {
            let mut w = valid.clone();
            w[4] = 2; // FHCRC present but wrong
            w.splice(11..11, [0, 0]);
            w
        }] {
            assert_eq!(Decompressor::new().gzip_decompress(&wire[1..], &mut [0; 16]), Ok(5));
            assert!(matches!(decode(&wire), Err(WsError::Decompress { .. })));
            assert!(dec.try_decode(&wire).is_none());
            parity(dec, &wire);
            parity(dec, &valid);
        }
        // Valid singleton code; conservative fallback must still accept it.
        let wire = empty_tx(2, true, 0);
        assert!(decode(&wire).is_ok());
        parity(dec, &wire);
    }

    #[test]
    fn large_updates_reuse_output_and_keep_streaming_fallback() {
        use spacetimedb_client_api_messages::websocket::{common::*, v2::*};

        fn gzip(bytes: &[u8]) -> Vec<u8> {
            let mut writer = flate2::write::GzEncoder::new(vec![2], flate2::Compression::default());
            writer.write_all(bytes).unwrap();
            writer.finish().unwrap()
        }

        // Vary match distances so the encoder uses a complete dynamic tree.
        let payload = |size| {
            let mut state = 42u32;
            (0..size)
                .map(|_| {
                    state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                    (state >> 29) as u8
                })
                .collect::<Vec<_>>()
        };
        let tx = ServerMessage::TransactionUpdate(TransactionUpdate {
            query_sets: Box::new([QuerySetUpdate {
                query_set_id: QuerySetId::new(1),
                tables: Box::new([TableUpdate {
                    table_name: "test".into(),
                    rows: Box::new([TableUpdateRows::EventTable(EventTableRows {
                        events: BsatnRowList::new(RowSizeHint::FixedSize(1), payload(12_000).into()),
                    })]),
                }]),
            }]),
        });
        let mut bytes = bsatn::to_vec(&tx).unwrap();
        let wire = gzip(&bytes);
        assert_eq!(wire[11] & 7, 5);
        assert_eq!(ordinary_trees(&wire[11..]), Some(true));
        let dec = &mut SmallGzip::default();
        let decoded = dec.try_decode(&wire).unwrap().unwrap();
        let allocation = dec.0.as_ref().unwrap().1.as_ptr();
        // A subsequent frame may overwrite the scratch space immediately.
        dec.try_decode(&empty_tx(2, false, 0)).unwrap().unwrap();
        assert_eq!(dec.0.as_ref().unwrap().1.as_ptr(), allocation);
        assert_eq!(bsatn::to_vec(&decoded).unwrap(), bytes);
        parity(dec, &wire);

        bytes.pop(); // Valid gzip trailer but incomplete BSATN.
        let truncated = gzip(&bytes);
        assert!(dec.try_decode(&truncated).is_none());
        parity(dec, &truncated);
        bytes[0] = 1; // Snapshot validation belongs to the connection decoder.
        assert!(dec.try_decode(&gzip(&bytes)).is_none());
        for size in [8192, OUTPUT_LIMIT, OUTPUT_LIMIT + 1] {
            let mut plain = payload(size);
            plain[..5].copy_from_slice(&[4, 0, 0, 0, 0]);
            let wire = gzip(&plain);
            assert_eq!(dec.try_decode(&wire).is_some(), size <= OUTPUT_LIMIT);
            parity(dec, &wire);
        }
    }

    #[test]
    fn malformed_trailing_truncated_and_reused() {
        let dec = &mut SmallGzip::default();
        let good = empty_tx(2, false, 0);
        for end in 0..good.len() {
            parity(dec, &good[..end]);
        }
        for i in 1..good.len() {
            for bit in 0..8 {
                let mut bad = good.clone();
                bad[i] ^= 1 << bit;
                parity(dec, &bad);
            }
        }
        for tail in [&b"trailing data"[..], &good[1..], &[0; 4]] {
            let mut w = good.clone();
            w.extend(tail);
            assert!(decode(&w).is_ok());
            parity(dec, &w);
        }
        for len in [4095, 4096, 4097] {
            let mut padded = good.clone();
            padded.resize(len, 0);
            assert_eq!(dec.try_decode(&padded).is_some(), len <= 4096);
            parity(dec, &padded);
        }
        for n in [8191, 8192, 8193, 1024 * 1024] {
            for prefix in [4, 255] {
                let mut plain = vec![0; n];
                plain[0] = prefix;
                let mut encoder = flate2::write::GzEncoder::new(vec![2], flate2::Compression::fast());
                encoder.write_all(&plain).unwrap();
                let mut w = encoder.finish().unwrap();
                parity(dec, &w);
                // Force a small ISIZE hint even on a decompressed-size spill.
                // The fixed output limit and first-member semantics still hold.
                parity(dec, &[w.as_slice(), &[0; 4]].concat());
                let crc = w.len() - 8;
                w[crc] ^= 1;
                parity(dec, &w); // even with invalid BSATN, codec error wins
            }
        }
        parity(dec, &good);
    }
}
