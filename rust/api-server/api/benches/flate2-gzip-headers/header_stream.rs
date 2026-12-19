use flate2::{
    bufread::{GzDecoder, MultiGzDecoder},
    write::GzEncoder,
    Compression, Crc,
};
use std::io::{self, BufReader, ErrorKind, Read, Write};

// Build the RFC 1952 header independently of flate2's encoder.
fn member(flags: u8, name: &[u8], comment: &[u8]) -> (Vec<u8>, usize) {
    let mut h = vec![31, 139, 8, flags, 1, 2, 3, 4, 0, 3];
    if flags & 4 != 0 {
        h.extend_from_slice(&[2, 0, 0x70, 0x71]);
    }
    if flags & 8 != 0 {
        h.extend_from_slice(name);
        h.push(0);
    }
    if flags & 16 != 0 {
        h.extend_from_slice(comment);
        h.push(0);
    }
    if flags & 2 != 0 {
        let mut crc = Crc::new();
        crc.update(&h);
        h.extend_from_slice(&(crc.sum() as u16).to_le_bytes());
    }
    let end = h.len();
    let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(b"body").unwrap();
    h.extend_from_slice(&enc.finish().unwrap()[10..]);
    (h, end)
}

// Inject one error while the filename/comment is only partially buffered.
struct Split<'a> {
    src: &'a [u8],
    before_error: usize,
    kind: Option<ErrorKind>,
}
impl Read for Split<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.before_error == 0 {
            if let Some(kind) = self.kind.take() {
                return Err(kind.into());
            }
        }
        let n = if self.kind.is_some() {
            out.len().min(self.before_error)
        } else {
            out.len()
        };
        let n = self.src.read(&mut out[..n])?;
        self.before_error = self.before_error.saturating_sub(n);
        Ok(n)
    }
}

#[test]
fn complete_and_fragmented_headers() {
    let name = b"file\xff";
    let comment = b"a comment";
    for flags in 0..32 {
        let (wire, header_len) = member(flags, name, comment);
        for cut in 1..header_len {
            for kind in [ErrorKind::WouldBlock, ErrorKind::Interrupted] {
                let src = Split {
                    src: &wire,
                    before_error: cut,
                    kind: Some(kind),
                };
                let mut decoder = GzDecoder::new(BufReader::with_capacity(5, src));
                let mut out = Vec::new();
                decoder.read_to_end(&mut out).unwrap();
                assert_eq!(out, b"body");
                let h = decoder.header().unwrap();
                assert_eq!((h.mtime(), h.operating_system()), (0x04030201, 3));
                assert_eq!(h.extra(), (flags & 4 != 0).then_some(&b"pq"[..]));
                assert_eq!(h.filename(), (flags & 8 != 0).then_some(&name[..]));
                assert_eq!(h.comment(), (flags & 16 != 0).then_some(&comment[..]));
            }
        }
        let mut sink = flate2::write::GzDecoder::new(Vec::new());
        for byte in &wire {
            sink.write_all(std::slice::from_ref(byte)).unwrap();
        }
        assert_eq!(sink.finish().unwrap(), b"body");
    }
}

#[test]
fn limits_errors_checksums_and_member_boundaries() {
    let (one, end) = member(26, b"", b"comment");
    for n in 0..one.len() {
        assert!(GzDecoder::new(&one[..n])
            .read_to_end(&mut Vec::new())
            .is_err());
    }
    for at in [end - 1, one.len() - 8, one.len() - 1] {
        let mut bad = one.clone();
        bad[at] ^= 1;
        assert!(GzDecoder::new(&bad[..])
            .read_to_end(&mut Vec::new())
            .is_err());
    }
    for flag in [32, 64, 128] {
        let (bad, _) = member(flag, b"", b"");
        assert!(GzDecoder::new(&bad[..])
            .read_to_end(&mut Vec::new())
            .is_err());
    }
    for flag in [8, 16] {
        for n in [65534, 65535, 65536] {
            let field = vec![b'x'; n];
            let (wire, _) = member(flag, &field, &field);
            let mut decoder = GzDecoder::new(&wire[..]);
            let r = decoder.read_to_end(&mut Vec::new());
            if n <= 65535 {
                r.unwrap();
            } else {
                assert_eq!(r.unwrap_err().kind(), ErrorKind::InvalidInput);
                assert_eq!(decoder.into_inner(), &wire[10 + 65536..]);
            }
        }
    }
    let both = [one.as_slice(), one.as_slice()].concat();
    let mut single = GzDecoder::new(&both[..]);
    let mut out = Vec::new();
    single.read_to_end(&mut out).unwrap();
    assert_eq!(out, b"body");
    assert_eq!(single.into_inner(), &one[..]);
    out.clear();
    MultiGzDecoder::new(&both[..])
        .read_to_end(&mut out)
        .unwrap();
    assert_eq!(out, b"bodybody");
}
