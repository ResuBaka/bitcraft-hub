//! SDK-local experiment: owned BSATN decoding without a whole-message staging buffer.
//! No changes to the shared SATS borrowing decoder or wire format.

use crate::websocket::WsError;
use spacetimedb_client_api_messages::websocket::{
    common::*,
    v2::{self, ServerMessage},
};
use spacetimedb_sats::{
    buffer::DecodeError,
    de::{self, Deserialize, Deserializer as _},
    i256, u256,
};
use std::io::{self, BufRead, BufReader, Read};
use std::sync::Arc;

// Only the internal handoff to generated bindings may change table boundaries.
// Keep the raw-message APIs (including the comparison hooks) wire faithful.
pub(crate) const BLOCK_INITIAL_ROWS: bool = cfg!(not(any(
    feature = "client-cache",
    feature = "retain-row-bytes",
    feature = "browser",
    target_arch = "wasm32",
)));

// The native gzip path must agree with these cutoffs: slice and streaming
// decoding report different errors for some malformed messages.
pub(crate) const SMALL_WIRE_BYTES: usize = 4096;
pub(crate) const SMALL_PLAIN_BYTES: usize = 8192;

pub(crate) fn decode(raw: &[u8]) -> Result<ServerMessage, WsError> {
    decode_frame(raw, false)
}

pub(crate) fn decode_for_connection(raw: &[u8]) -> Result<ServerMessage, WsError> {
    decode_frame(raw, BLOCK_INITIAL_ROWS)
}

fn decode_frame(raw: &[u8], block_initial: bool) -> Result<ServerMessage, WsError> {
    match raw {
        [] => Err(WsError::EmptyMessage),
        [SERVER_MSG_COMPRESSION_TAG_NONE, bytes @ ..] => {
            spacetimedb_sats::bsatn::from_slice(bytes).map_err(|source| WsError::DeserializeMessage { source })
        }
        [SERVER_MSG_COMPRESSION_TAG_BROTLI, bytes @ ..] => {
            decode_stream(brotli::Decompressor::new(bytes, 4096), "brotli", block_initial)
        }
        [SERVER_MSG_COMPRESSION_TAG_GZIP, bytes @ ..] => {
            decode_gzip(flate2::bufread::GzDecoder::new(bytes), raw.len(), block_initial)
        }
        [SERVER_MSG_COMPRESSION_TAG_ZSTD, bytes @ ..] => {
            let decompress_error = |source| WsError::Decompress {
                scheme: "zstd",
                source: Arc::new(source),
            };
            #[cfg(not(target_arch = "wasm32"))]
            {
                let reader = zstd::stream::read::Decoder::with_buffer(bytes).map_err(decompress_error)?;
                if raw.len() <= SMALL_WIRE_BYTES {
                    decode_small(reader, "zstd", block_initial)
                } else {
                    decode_stream(reader, "zstd", block_initial)
                }
            }
            #[cfg(target_arch = "wasm32")]
            {
                let mut reader = ruzstd::decoding::StreamingDecoder::new(bytes)
                    .map_err(io::Error::other)
                    .map_err(decompress_error)?;
                let result = decode_stream(&mut reader, "zstd", block_initial);
                crate::compression::verify_zstd_checksum(&reader.decoder).map_err(decompress_error)?;
                result
            }
        }
        [scheme, ..] => Err(WsError::UnknownCompressionScheme { scheme: *scheme }),
    }
}

pub(crate) fn decode_gzip(reader: impl Read, wire_len: usize, block_initial: bool) -> Result<ServerMessage, WsError> {
    if wire_len <= SMALL_WIRE_BYTES {
        decode_small(reader, "gzip", block_initial)
    } else {
        decode_stream(reader, "gzip", block_initial)
    }
}

// Small transactions usually fit in one slice. Never size this buffer from
// the wire, and never return a decoded message before checking the trailer.
fn decode_small(mut reader: impl Read, scheme: &'static str, block_initial: bool) -> Result<ServerMessage, WsError> {
    let mut scratch = [0; SMALL_PLAIN_BYTES];
    let mut n = 0;
    while n < scratch.len() {
        match reader.read(&mut scratch[n..]) {
            Ok(0) => {
                let bytes = &scratch[..n];
                if scheme == "gzip" {
                    return spacetimedb_sats::bsatn::from_slice(bytes)
                        .map_err(|source| WsError::DeserializeMessage { source });
                }
                // For Zstd, use the slice fast path only on valid v2 transactions.
                // Keep snapshot validation and errors on the streaming path.
                if bytes.first() == Some(&4)
                    && let Ok(msg) = spacetimedb_sats::bsatn::from_slice(bytes)
                {
                    return Ok(msg);
                }
                return decode_stream(bytes, scheme, block_initial);
            }
            Ok(count) => n += count,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                return Err(WsError::Decompress {
                    scheme,
                    source: Arc::new(e),
                });
            }
        }
    }
    // A small compressed input may expand into a large snapshot. Feed the
    // prefix to the ordinary streaming decoder and continue the same member.
    decode_stream(scratch.as_slice().chain(reader), scheme, block_initial)
}

pub(crate) fn decode_reader(reader: impl Read, scheme: &'static str) -> Result<ServerMessage, WsError> {
    decode_stream(reader, scheme, false)
}

fn decode_stream(reader: impl Read, scheme: &'static str, block_initial: bool) -> Result<ServerMessage, WsError> {
    let mut reader = BufReader::with_capacity(16 * 1024, reader);
    let mut decoder = Decoder {
        reader: &mut reader,
        io_error: None,
    };
    let result = if block_initial {
        decoder.connection_message()
    } else {
        ServerMessage::deserialize(&mut decoder)
    };
    let read_error = decoder.io_error.take();
    // Like the baseline, ignore trailing BSATN bytes, but validate the entire first
    // compressed stream/member, even when deserialization failed. Codec errors
    // take precedence over BSATN errors, just as when decompressing first.
    let drained = io::copy(&mut reader, &mut io::sink());
    if let Some(source) = read_error.or_else(|| drained.err()) {
        return Err(WsError::Decompress {
            scheme,
            source: Arc::new(source),
        });
    }
    result.map_err(|source| WsError::DeserializeMessage { source })
}

struct Decoder<'a, R> {
    reader: &'a mut BufReader<R>,
    io_error: Option<io::Error>,
}

// Keep each allocation independently releasable by the generated parser.
// A single Bytes sliced into many lists would still pin the entire field.
const INITIAL_BLOCK_BYTES: usize = 8 * 1024 * 1024;
// Avoid heap growth and allocator retention for multi-MiB lists even when
// they stay contiguous. Bound speculative mappings from untrusted lengths;
// larger variable-width fields still grow incrementally as data arrives.
#[cfg(not(target_arch = "wasm32"))]
const INITIAL_MAP_BYTES: std::ops::RangeInclusive<usize> = 1024 * 1024..=16 * 1024 * 1024;

// Generated parsers consume QueryRows synchronously but only pass one list at
// a time to TableUpdate. Provide optional capacity hints for that call alone.
// Matching an owned Bytes handle by slice identity never relies on table order,
// pointer arithmetic, or wire sentinels. Missing a hint affects only allocation.
#[cfg(not(target_arch = "wasm32"))]
tokio::task_local! {
    static INITIAL_CAPACITY: std::cell::RefCell<Vec<(bytes::Bytes, usize)>>;
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn parse_initial<T>(rows: v2::QueryRows, parse: impl FnOnce(v2::QueryRows) -> T) -> T {
    if !BLOCK_INITIAL_ROWS || rows.tables.len() < 2 {
        return parse(rows);
    }
    let mut hints = Vec::new();
    for group in rows.tables.chunk_by(|a, b| a.table == b.table) {
        // A small result for the same table can precede the split list.
        // Empty slices don't have a unique identity for matching the hint.
        if group.len() < 2
            || group[0].rows.num_bytes() == 0
            || group
                .iter()
                .all(|entry| entry.rows.num_bytes() < INITIAL_BLOCK_BYTES / 3)
        {
            continue;
        }
        let (RowSizeHint::FixedSize(width), first) = group[0].rows.clone().into_inner() else {
            continue;
        };
        let width = usize::from(width);
        let count = group.iter().try_fold(0usize, |total, entry| {
            let (RowSizeHint::FixedSize(size), data) = entry.rows.clone().into_inner() else {
                return None;
            };
            if width == 0 || usize::from(size) != width || !data.len().is_multiple_of(width) {
                return None;
            }
            total.checked_add(data.len() / width)
        });
        if let Some(count) = count {
            hints.push((first, count));
        }
    }
    INITIAL_CAPACITY.sync_scope(hints.into(), || parse(rows))
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn initial_capacity(rows: &BsatnRowList) -> Option<usize> {
    INITIAL_CAPACITY
        .try_with(|hints| {
            let mut hints = hints.borrow_mut();
            if hints.is_empty() {
                return None;
            }
            let (_, data) = rows.clone().into_inner();
            let pos = hints
                .iter()
                .position(|(first, _)| std::ptr::eq(&first[..], &data[..]))?;
            Some(hints.swap_remove(pos).1)
        })
        .ok()
        .flatten()
}

fn valid_initial_offsets(offsets: &[RowOffset], len: usize) -> bool {
    if offsets.last().is_some_and(|&end| end > len as u64) {
        return false;
    }

    // A non-short-circuiting comparison lets LLVM vectorize adjacent pairs.
    // On AVX2 the standard library's is_sorted was faster on Region 14.
    #[cfg(all(feature = "simd-row-offsets", target_arch = "x86_64"))]
    if offsets.len() >= 64
        && let Some(simd) = fearless_simd::Level::new().as_avx512()
    {
        use fearless_simd::Simd;
        return simd.vectorize(|| {
            offsets
                .windows(2)
                .fold(true, |valid, pair| valid & (pair[0] <= pair[1]))
        });
    }
    offsets.is_sorted()
}

impl<R: Read> Decoder<'_, R> {
    fn connection_message(&mut self) -> Result<ServerMessage, DecodeError> {
        // Peek at the v2 BSATN sum tag without consuming it on the usual
        // path. Only SubscribeApplied contains initial inserts.
        const SUBSCRIBE_APPLIED: u8 = 1;
        loop {
            match self.reader.fill_buf() {
                Ok([SUBSCRIBE_APPLIED, ..]) => break,
                Ok(_) => return ServerMessage::deserialize(self),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    self.io_error = Some(e);
                    return Err(DecodeError::BufferLength {
                        for_type: "stream",
                        expected: 1,
                        given: 0,
                    });
                }
            }
        }
        self.reader.consume(1);
        let request_id = self.deserialize_u32()?;
        let query_set_id = QuerySetId::deserialize(&mut *self)?;
        let count = self.deserialize_u32()?;
        let mut tables = Vec::new();
        for _ in 0..count {
            self.initial_table(&mut tables)?;
        }
        Ok(ServerMessage::SubscribeApplied(v2::SubscribeApplied {
            request_id,
            query_set_id,
            rows: v2::QueryRows { tables: tables.into() },
        }))
    }

    // v2 SingleTableRows = table name, size hint, length-prefixed row bytes.
    fn initial_table(&mut self, tables: &mut Vec<v2::SingleTableRows>) -> Result<(), DecodeError> {
        let table = spacetimedb_sats::raw_identifier::RawIdentifier::deserialize(&mut *self)?;
        let hint = RowSizeHint::deserialize(&mut *self)?;
        let mut len = self.deserialize_u32()? as usize;
        match &hint {
            RowSizeHint::FixedSize(width) => {
                let width = usize::from(*width);
                if width == 0 || !len.is_multiple_of(width) {
                    return Err(DecodeError::Other("invalid fixed-size initial row list".into()));
                }
                if len > INITIAL_BLOCK_BYTES {
                    // Generated parse_initial_rows appends repeated names in
                    // order, then publishes one update. Balance whole rows
                    // across blocks so a tiny tail won't force excess capacity.
                    let blocks = len.div_ceil(INITIAL_BLOCK_BYTES / width * width);
                    let block = (len / width).div_ceil(blocks) * width;
                    while len > 0 {
                        let n = len.min(block);
                        tables.push(v2::SingleTableRows {
                            table: table.clone(),
                            rows: BsatnRowList::new(hint.clone(), self.initial_block(n)?),
                        });
                        len -= n;
                    }
                    return Ok(());
                }
            }
            RowSizeHint::RowOffsets(offsets) => {
                // Variable rows stay contiguous. Reject impossible ranges
                // before the row iterator can slice out of bounds.
                if !valid_initial_offsets(offsets, len) {
                    return Err(DecodeError::Other("invalid initial row offsets".into()));
                }
            }
        }
        // Keep even empty tables: their presence triggers initial callbacks.
        tables.push(v2::SingleTableRows {
            table,
            rows: BsatnRowList::new(hint, self.initial_block(len)?),
        });
        Ok(())
    }

    // Releasing each anonymous mapping returns its pages immediately even
    // with an allocator that caches multi-MiB buffers across reconnects.
    fn initial_block(&mut self, len: usize) -> Result<bytes::Bytes, DecodeError> {
        #[cfg(not(target_arch = "wasm32"))]
        if INITIAL_MAP_BYTES.contains(&len)
            && let Ok(mut map) = memmap2::MmapMut::map_anon(len)
        {
            self.exact(&mut map)?;
            return Ok(bytes::Bytes::from_owner(map));
        }
        Ok(self.bytes_of_len(len)?.into())
    }

    fn exact(&mut self, out: &mut [u8]) -> Result<(), DecodeError> {
        let mut given = 0;
        while given < out.len() {
            match self.reader.read(&mut out[given..]) {
                Ok(0) => break,
                Ok(n) => given += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    self.io_error = Some(e);
                    break;
                }
            }
        }
        if given == out.len() {
            Ok(())
        } else {
            Err(DecodeError::BufferLength {
                for_type: "stream",
                expected: out.len(),
                given,
            })
        }
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        let mut bytes = [0; N];
        self.exact(&mut bytes)?;
        Ok(bytes)
    }

    fn bytes(&mut self) -> Result<Vec<u8>, DecodeError> {
        let len = u32::from_le_bytes(self.array()?) as usize;
        self.bytes_of_len(len)
    }

    fn bytes_of_len(&mut self, len: usize) -> Result<Vec<u8>, DecodeError> {
        let mut bytes = Vec::new();
        // A complete field already in the decompressed buffer needs one copy,
        // not a zero-fill followed by a read into the same memory.
        if let Some(field) = self.reader.buffer().get(..len) {
            bytes
                .try_reserve_exact(len)
                .map_err(|_| DecodeError::AllocationFailed(len))?;
            bytes.extend_from_slice(field);
            self.reader.consume(len);
            return Ok(bytes);
        }
        // Do not trust a length prefix enough to reserve gigabytes before seeing
        // data. Grow the final owned field incrementally, with fallible reserves.
        // This is not a new message-size limit.
        while bytes.len() < len {
            let start = bytes.len();
            let count = (len - start).min(64 * 1024);
            // Bound the final growth: when doubling the existing capacity would
            // overshoot the declared remaining length, reserve exactly up to
            // `len` instead of geometric growth past it.
            if bytes.capacity() > len / 2 {
                bytes
                    .try_reserve_exact(len - start)
                    .map_err(|_| DecodeError::AllocationFailed(len))?;
            } else {
                bytes
                    .try_reserve(count)
                    .map_err(|_| DecodeError::AllocationFailed(len))?;
            }
            bytes.resize(start + count, 0);
            self.exact(&mut bytes[start..])?;
        }
        Ok(bytes)
    }
}

macro_rules! integers {
    ($($method:ident => $ty:ident),* $(,)?) => {$ (
        fn $method(self) -> Result<$ty, DecodeError> {
            Ok($ty::from_le_bytes(self.array()?))
        }
    )*};
}

impl<'de, R: Read> de::Deserializer<'de> for &mut Decoder<'_, R> {
    type Error = DecodeError;

    fn deserialize_product<V: de::ProductVisitor<'de>>(self, visitor: V) -> Result<V::Output, DecodeError> {
        visitor.visit_seq_product(self)
    }
    fn deserialize_sum<V: de::SumVisitor<'de>>(self, visitor: V) -> Result<V::Output, DecodeError> {
        visitor.visit_sum(self)
    }
    fn deserialize_bool(self) -> Result<bool, DecodeError> {
        match self.deserialize_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            b => Err(DecodeError::InvalidBool(b)),
        }
    }
    integers! {
        deserialize_u8 => u8, deserialize_u16 => u16, deserialize_u32 => u32,
        deserialize_u64 => u64, deserialize_u128 => u128, deserialize_u256 => u256,
        deserialize_i8 => i8, deserialize_i16 => i16, deserialize_i32 => i32,
        deserialize_i64 => i64, deserialize_i128 => i128, deserialize_i256 => i256,
    }
    fn deserialize_u64_vec(self) -> Result<Vec<u64>, DecodeError> {
        let len = self.deserialize_u32()? as usize;
        let mut values = Vec::new();
        while values.len() < len {
            let words = self.reader.buffer().as_chunks::<8>().0;
            let n = (len - values.len()).min(words.len());
            if n == 0 {
                // Refill or finish a word straddling buffers, using the same
                // short-read, Interrupted and codec error handling as a scalar.
                let value = self.deserialize_u64()?;
                values.try_reserve(1).map_err(|_| DecodeError::AllocationFailed(len))?;
                values.push(value);
            } else {
                // Reserve only for words present, never for an untrusted count.
                values.try_reserve(n).map_err(|_| DecodeError::AllocationFailed(len))?;
                values.extend(words[..n].iter().copied().map(u64::from_le_bytes));
                self.reader.consume(n * size_of::<u64>());
            }
        }
        Ok(values)
    }
    fn deserialize_f32(self) -> Result<f32, DecodeError> {
        self.deserialize_u32().map(f32::from_bits)
    }
    fn deserialize_f64(self) -> Result<f64, DecodeError> {
        self.deserialize_u64().map(f64::from_bits)
    }
    fn deserialize_str<V: de::SliceVisitor<'de, str>>(self, visitor: V) -> Result<V::Output, DecodeError> {
        let string = String::from_utf8(self.bytes()?).map_err(|_| DecodeError::InvalidUtf8)?;
        visitor.visit_owned(string)
    }
    fn deserialize_bytes<V: de::SliceVisitor<'de, [u8]>>(self, visitor: V) -> Result<V::Output, DecodeError> {
        visitor.visit_owned(self.bytes()?)
    }
    fn deserialize_array_seed<V: de::ArrayVisitor<'de, T::Output>, T: de::DeserializeSeed<'de> + Clone>(
        self,
        visitor: V,
        seed: T,
    ) -> Result<V::Output, DecodeError> {
        let remaining = self.deserialize_u32()? as usize;
        visitor.visit(Array {
            decoder: self,
            seed,
            remaining,
        })
    }
}

impl<'de, R: Read> de::SeqProductAccess<'de> for &mut Decoder<'_, R> {
    type Error = DecodeError;
    fn next_element_seed<T: de::DeserializeSeed<'de>>(&mut self, seed: T) -> Result<Option<T::Output>, DecodeError> {
        seed.deserialize(&mut **self).map(Some)
    }
}
impl<'a, 'b, 'de, R: Read> de::SumAccess<'de> for &'a mut Decoder<'b, R> {
    type Error = DecodeError;
    type Variant = Self;
    fn variant<V: de::VariantVisitor<'de>>(self, visitor: V) -> Result<(V::Output, Self), DecodeError> {
        let tag = self.deserialize_u8()?;
        visitor.visit_tag(tag).map(|variant| (variant, self))
    }
}
impl<'de, R: Read> de::VariantAccess<'de> for &mut Decoder<'_, R> {
    type Error = DecodeError;
    fn deserialize_seed<T: de::DeserializeSeed<'de>>(self, seed: T) -> Result<T::Output, DecodeError> {
        seed.deserialize(self)
    }
}
struct Array<'a, 'b, R, T> {
    decoder: &'a mut Decoder<'b, R>,
    seed: T,
    remaining: usize,
}
impl<'de, R: Read, T: de::DeserializeSeed<'de> + Clone> de::ArrayAccess<'de> for Array<'_, '_, R, T> {
    type Element = T::Output;
    type Error = DecodeError;
    fn next_element(&mut self) -> Result<Option<T::Output>, DecodeError> {
        if self.remaining == 0 {
            return Ok(None);
        }
        self.remaining -= 1;
        self.seed.clone().deserialize(&mut *self.decoder).map(Some)
    }
    fn size_hint(&self) -> Option<usize> {
        // SATS array visitors cap speculative reservations at 4096 elements,
        // just as for the slice decoder. Later collection growth retains the
        // existing SATS allocation behavior (not universally fallible).
        Some(self.remaining.min(4096))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{spacetime_module::TableUpdate, websocket::WsConnection};
    use spacetimedb_sats::bsatn;
    use std::io::Write;

    fn table(name: &'static str, hint: RowSizeHint, bytes: Vec<u8>) -> v2::SingleTableRows {
        v2::SingleTableRows {
            table: name.into(),
            rows: BsatnRowList::new(hint, bytes.into()),
        }
    }

    fn snapshot(tables: Vec<v2::SingleTableRows>) -> Vec<u8> {
        bsatn::to_vec(&ServerMessage::SubscribeApplied(v2::SubscribeApplied {
            request_id: 7,
            query_set_id: QuerySetId::new(9),
            rows: v2::QueryRows { tables: tables.into() },
        }))
        .unwrap()
    }

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut writer =
            flate2::write::GzEncoder::new(vec![SERVER_MSG_COMPRESSION_TAG_GZIP], flate2::Compression::fast());
        writer.write_all(bytes).unwrap();
        writer.finish().unwrap()
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn small_zstd_validates_the_complete_stream_before_dispatch() {
        fn frame(data: &[u8]) -> Vec<u8> {
            let mut out = zstd::stream::write::Encoder::new(Vec::new(), -2).unwrap();
            out.include_checksum(true).unwrap();
            out.write_all(data).unwrap();
            out.finish().unwrap()
        }
        let tx = bsatn::to_vec(&ServerMessage::TransactionUpdate(v2::TransactionUpdate {
            query_sets: Box::default(),
        }))
        .unwrap();
        let mut wire = vec![SERVER_MSG_COMPRESSION_TAG_ZSTD];
        wire.extend(frame(&tx));
        assert_eq!(bsatn::to_vec(&decode_for_connection(&wire).unwrap()).unwrap(), tx);
        // The BSATN transaction is already complete. An error in the next
        // concatenated member must still prevent delivery.
        wire.extend(frame(&[0; 128]));
        *wire.last_mut().unwrap() ^= 1;
        assert!(matches!(
            decode_for_connection(&wire),
            Err(WsError::Decompress { scheme: "zstd", .. })
        ));

        let large = snapshot(vec![table("t", RowSizeHint::FixedSize(8), vec![0; 16384])]);
        let mut wire = vec![SERVER_MSG_COMPRESSION_TAG_ZSTD];
        wire.extend(frame(&large));
        assert!(wire.len() < 4096);
        assert_eq!(bsatn::to_vec(&decode_for_connection(&wire).unwrap()).unwrap(), large);
        wire.pop();
        assert!(matches!(
            decode_for_connection(&wire),
            Err(WsError::Decompress { scheme: "zstd", .. })
        ));
    }

    #[test]
    fn initial_blocks_preserve_order_duplicates_empty_and_variable_rows() {
        // 12 does not divide the block size. Distinct rows straddle the cut.
        let n = INITIAL_BLOCK_BYTES / 12 / 2 + 1;
        let mut bytes = vec![0; (n - 1) * 12];
        bytes.extend(bsatn::to_vec(&(1u64, 2u32)).unwrap());
        let last = bsatn::to_vec(&(3u64, 4u32)).unwrap();
        bytes.extend(&last);
        bytes.resize(2 * n * 12, 0);
        let raw = snapshot(vec![
            table("t", RowSizeHint::FixedSize(12), bytes),
            table("empty", RowSizeHint::FixedSize(12), vec![]),
            table("t", RowSizeHint::RowOffsets([0].into()), last),
        ]);
        let wire = gzip(&raw);
        assert_eq!(bsatn::to_vec(&decode(&wire).unwrap()).unwrap(), raw);
        let ServerMessage::SubscribeApplied(msg) = WsConnection::parse_response(&wire).unwrap() else {
            panic!()
        };
        assert_eq!(msg.request_id, 7);
        assert_eq!(msg.query_set_id, QuerySetId::new(9));
        let tables = msg.rows.tables;
        if !BLOCK_INITIAL_ROWS {
            assert_eq!(tables.len(), 3);
            return;
        }
        assert_eq!(tables.len(), 4);
        assert_eq!(tables[0].rows.len(), n);
        assert_eq!(tables[1].rows.len(), n);
        assert!(tables[2].rows.is_empty());
        assert_eq!(&*tables[2].table, "empty");
        let mut update = TableUpdate::<(u64, u32)>::default();
        for entry in tables {
            if &*entry.table == "t" {
                update.append_initial_rows(entry.rows).unwrap();
            }
        }
        assert_eq!(update.inserts().len(), 2 * n + 1);
        assert_eq!(update.inserts()[n - 1].row, (1, 2));
        assert_eq!(update.inserts()[n].row, (3, 4));
        assert_eq!(update.inserts()[2 * n].row, (3, 4));
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn generated_append_reserves_once_and_releases_the_first_block() {
        if !BLOCK_INITIAL_ROWS {
            return;
        }
        let count = INITIAL_BLOCK_BYTES / 8 + 1;
        let raw = snapshot(vec![
            table("t", RowSizeHint::FixedSize(8), 42u64.to_le_bytes().to_vec()),
            table("t", RowSizeHint::FixedSize(8), vec![0; count * 8]),
        ]);
        let ServerMessage::SubscribeApplied(msg) = decode_for_connection(&gzip(&raw)).unwrap() else {
            panic!()
        };
        parse_initial(msg.rows, |rows| {
            let mut chunks = rows.tables.into_vec().into_iter();
            let first = chunks.next().unwrap();
            let mut update = TableUpdate::<u64>::default();
            // An unrelated append inside the same call must not take the hint.
            assert!(initial_capacity(&BsatnRowList::default()).is_none());
            update.append_initial_rows(first.rows).unwrap();
            let allocation = update.inserts().as_ptr();
            assert_eq!(update.lists_mut().inserts.capacity(), count + 1);
            assert!(INITIAL_CAPACITY.with(|hints| hints.borrow().is_empty()));
            for chunk in chunks {
                update.append_initial_rows(chunk.rows).unwrap();
            }
            assert_eq!(update.inserts().len(), count + 1);
            assert_eq!(update.inserts()[0].row, 42);
            assert_eq!(update.inserts().as_ptr(), allocation);
        });
        assert!(INITIAL_CAPACITY.try_with(|_| ()).is_err());
    }

    #[test]
    fn initial_offsets_allow_duplicates_and_check_every_boundary() {
        for n in [0, 1, 2, 63, 64, 65, 95, 96, 97, 257] {
            let mut offsets: Vec<_> = (0..n).map(|i| (i / 2) as RowOffset).collect();
            let len = offsets.last().copied().unwrap_or_default() as usize;
            assert!(valid_initial_offsets(&offsets, len));
            for i in 0..n {
                let old = offsets[i];
                offsets[i] = u64::MAX;
                assert!(!valid_initial_offsets(&offsets, len));
                if i + 1 < n {
                    // Out of order, but every offset is in range.
                    offsets[i] = offsets[i + 1] + 1;
                    assert!(!valid_initial_offsets(&offsets, len + 1));
                }
                offsets[i] = old;
            }
            if len > 0 {
                assert!(!valid_initial_offsets(&offsets, len - 1));
            }
        }
    }

    #[test]
    fn contiguous_variable_list_preserves_offsets_and_rejects_late_failure() {
        let len = INITIAL_BLOCK_BYTES + 1;
        let mut raw = snapshot(vec![table(
            "t",
            RowSizeHint::RowOffsets([0, 3, 3, len as u64].into()),
            vec![7; len],
        )]);
        let mut wire = gzip(&raw);
        assert_eq!(bsatn::to_vec(&decode_for_connection(&wire).unwrap()).unwrap(), raw);
        let crc = wire.len() - 8;
        wire[crc] ^= 1;
        assert!(matches!(decode_for_connection(&wire), Err(WsError::Decompress { .. })));
        raw.pop();
        assert!(matches!(
            decode_for_connection(&gzip(&raw)),
            Err(WsError::DeserializeMessage { .. })
        ));
    }

    #[test]
    fn initial_failure_and_trailer_precedence() {
        let mut raw = snapshot(vec![table(
            "t",
            RowSizeHint::FixedSize(4),
            vec![0; INITIAL_BLOCK_BYTES + 4],
        )]);
        let mut wire = gzip(&raw);
        let crc = wire.len() - 8;
        wire[crc] ^= 1;
        assert!(matches!(decode_for_connection(&wire), Err(WsError::Decompress { .. })));
        raw.pop();
        assert!(matches!(
            decode_for_connection(&gzip(&raw)),
            Err(WsError::DeserializeMessage { .. })
        ));
        if !BLOCK_INITIAL_ROWS {
            return;
        }
        let mut offsets: Vec<RowOffset> = (0..129).collect();
        offsets.swap(63, 64);
        for hint in [
            RowSizeHint::FixedSize(0),
            RowSizeHint::FixedSize(3),
            RowSizeHint::RowOffsets([0, 7, 4].into()),
            RowSizeHint::RowOffsets([0, 9000].into()),
            RowSizeHint::RowOffsets(offsets.into()),
        ] {
            let mut wire = gzip(&snapshot(vec![table("bad", hint, vec![0; 8192])]));
            assert!(matches!(
                decode_for_connection(&wire),
                Err(WsError::DeserializeMessage { .. })
            ));
            wire.pop();
            assert!(matches!(decode_for_connection(&wire), Err(WsError::Decompress { .. })));
        }
    }
}
