use crate::codec::{Bits, padded};
use crate::{Fault, Ref};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;

#[cfg(unix)]
use std::os::unix::fs::FileExt;
#[cfg(windows)]
use std::os::windows::fs::FileExt;

const FILE_MAGIC: &[u8; 8] = b"H1VECSEG";
const FRAME_MAGIC: &[u8; 4] = b"H1FR";
const VERSION: u32 = 1;
pub(crate) const FRAME_HEADER: u64 = 64;

fn byte(b: &[u8], o: usize) -> u64 {
    b.get(o).copied().unwrap_or(0) as u64
}

fn get_u16(b: &[u8], o: usize) -> u16 {
    (byte(b, o) | byte(b, o + 1) << 8) as u16
}

fn get_u32(b: &[u8], o: usize) -> u32 {
    (0..4).fold(0u32, |v, i| v | (byte(b, o + i) as u32) << (8 * i))
}

fn get_u64(b: &[u8], o: usize) -> u64 {
    (0..8).fold(0u64, |v, i| v | byte(b, o + i) << (8 * i))
}

fn get_f32(b: &[u8], o: usize) -> f32 {
    f32::from_bits(get_u32(b, o))
}

fn put_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put_f32(out: &mut Vec<u8>, v: f32) {
    put_u32(out, v.to_bits());
}

fn set_u32(out: &mut [u8], o: usize, v: u32) {
    out[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

fn set_u64(out: &mut [u8], o: usize, v: u64) {
    out[o..o + 8].copy_from_slice(&v.to_le_bytes());
}

const fn make_tables() -> [[u32; 256]; 8] {
    let mut t = [[0u32; 256]; 8];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                (c >> 1) ^ 0x82F6_3B78
            } else {
                c >> 1
            };
            k += 1;
        }
        t[0][i] = c;
        i += 1;
    }
    let mut k = 1;
    while k < 8 {
        let mut i = 0;
        while i < 256 {
            let c = t[k - 1][i];
            t[k][i] = (c >> 8) ^ t[0][(c & 0xff) as usize];
            i += 1;
        }
        k += 1;
    }
    t
}

const TABLES: [[u32; 256]; 8] = make_tables();

pub(crate) struct Crc {
    state: u32,
    buf: [u8; 8],
    len: usize,
}

impl Crc {
    pub(crate) fn new() -> Self {
        Self {
            state: !0,
            buf: [0; 8],
            len: 0,
        }
    }

    fn block(&mut self, b: &[u8]) {
        let x = self.state ^ get_u32(b, 0);
        let y = get_u32(b, 4);
        self.state = TABLES[7][(x & 0xff) as usize]
            ^ TABLES[6][((x >> 8) & 0xff) as usize]
            ^ TABLES[5][((x >> 16) & 0xff) as usize]
            ^ TABLES[4][(x >> 24) as usize]
            ^ TABLES[3][(y & 0xff) as usize]
            ^ TABLES[2][((y >> 8) & 0xff) as usize]
            ^ TABLES[1][((y >> 16) & 0xff) as usize]
            ^ TABLES[0][(y >> 24) as usize];
    }

    pub(crate) fn update(&mut self, mut data: &[u8]) {
        if self.len > 0 {
            let take = (8 - self.len).min(data.len());
            self.buf[self.len..self.len + take].copy_from_slice(&data[..take]);
            self.len += take;
            data = &data[take..];
            if self.len == 8 {
                let b = self.buf;
                self.block(&b);
                self.len = 0;
            }
        }
        let (chunks, rem) = data.as_chunks::<8>();
        for c in chunks {
            self.block(c);
        }
        self.buf[..rem.len()].copy_from_slice(rem);
        self.len = rem.len();
    }

    pub(crate) fn finish(self) -> u32 {
        let mut state = self.state;
        for &b in &self.buf[..self.len] {
            state = TABLES[0][((state ^ b as u32) & 0xff) as usize] ^ (state >> 8);
        }
        !state
    }
}

pub(crate) fn crc32c(data: &[u8]) -> u32 {
    let mut c = Crc::new();
    c.update(data);
    c.finish()
}

pub(crate) fn bits_value(bits: Bits) -> u32 {
    match bits {
        Bits::One => 1,
        Bits::Five => 5,
        Bits::Nine => 9,
    }
}

pub(crate) fn bits_from_value(v: u32) -> Option<Bits> {
    match v {
        1 => Some(Bits::One),
        5 => Some(Bits::Five),
        9 => Some(Bits::Nine),
        _ => None,
    }
}

pub(crate) fn segment_name(number: u32, generation: u32) -> String {
    format!("seg-{number:08}.g{generation}.h1v")
}

pub(crate) fn parse_segment_name(name: &str) -> Option<(u32, u32)> {
    let rest = name.strip_prefix("seg-")?.strip_suffix(".h1v")?;
    let (num, gen_str) = rest.split_once(".g")?;
    if num.len() != 8 || !num.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if gen_str.is_empty() || !gen_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let generation: u32 = gen_str.parse().ok()?;
    if gen_str != generation.to_string() {
        return None;
    }
    Some((num.parse().ok()?, generation))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Rows,
    Tags,
    Delete,
    Log,
}

impl Kind {
    fn code(self) -> u8 {
        match self {
            Self::Rows => 1,
            Self::Tags => 2,
            Self::Delete => 3,
            Self::Log => 4,
        }
    }

    fn from_code(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Rows),
            2 => Some(Self::Tags),
            3 => Some(Self::Delete),
            4 => Some(Self::Log),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Header {
    pub dim: usize,
    pub bits: Bits,
    pub seed: u64,
    pub number: u32,
    pub generation: u32,
    pub replaces: Vec<(u32, u32)>,
    pub centroid: Vec<f32>,
    pub len: u64,
}

pub(crate) fn header_len(dim: usize, n_replaces: usize) -> u64 {
    40 + 8 * n_replaces as u64 + 4 * padded(dim) as u64 + 4
}

pub(crate) fn encode_header(out: &mut Vec<u8>, h: &Header) {
    assert_eq!(h.centroid.len(), padded(h.dim), "centroid length");
    let start = out.len();
    out.extend_from_slice(FILE_MAGIC);
    put_u32(out, VERSION);
    put_u32(out, u32::try_from(h.dim).expect("dim fits u32"));
    put_u32(out, bits_value(h.bits));
    put_u64(out, h.seed);
    put_u32(out, h.number);
    put_u32(out, h.generation);
    put_u32(
        out,
        u32::try_from(h.replaces.len()).expect("replaces fits u32"),
    );
    for &(number, generation) in &h.replaces {
        put_u32(out, number);
        put_u32(out, generation);
    }
    for &v in &h.centroid {
        put_f32(out, v);
    }
    let crc = crc32c(&out[start..]);
    put_u32(out, crc);
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RowHead<'a> {
    pub key: u64,
    pub hash: u64,
    pub at: Ref,
    pub time: u32,
    pub tags: [u16; 4],
    pub f1: f32,
    pub e1: f32,
    pub f5: f32,
    pub cx: f32,
    pub bits: &'a [u64],
    pub extra: &'a [u8],
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct HeadRow {
    pub key: u64,
    pub hash: u64,
    pub at: Ref,
    pub time: u32,
    pub tags: [u16; 4],
    pub f1: f32,
    pub e1: f32,
    pub f5: f32,
    pub cx: f32,
    pub bits: Vec<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TagHead {
    pub key: u64,
    pub tags: [u16; 4],
}

fn begin_frame(out: &mut Vec<u8>) -> usize {
    let start = out.len();
    out.resize(start + FRAME_HEADER as usize, 0);
    start
}

fn end_frame(
    out: &mut [u8],
    start: usize,
    kind: Kind,
    rows: u32,
    commit: u64,
    last: bool,
    tail_start: usize,
) {
    let head_len = tail_start - (start + FRAME_HEADER as usize);
    let tail_len = out.len() - tail_start;
    let head_crc = crc32c(&out[start + FRAME_HEADER as usize..tail_start]);
    let tail_crc = crc32c(&out[tail_start..]);
    out[start..start + 4].copy_from_slice(FRAME_MAGIC);
    out[start + 4] = kind.code();
    out[start + 5] = u8::from(last);
    set_u32(out, start + 8, rows);
    set_u32(
        out,
        start + 12,
        u32::try_from(head_len).expect("head fits u32"),
    );
    set_u32(
        out,
        start + 16,
        u32::try_from(tail_len).expect("tail fits u32"),
    );
    set_u64(out, start + 20, commit);
    set_u32(out, start + 28, head_crc);
    set_u32(out, start + 32, tail_crc);
    let crc = crc32c(&out[start..start + 60]);
    set_u32(out, start + 60, crc);
}

pub(crate) fn encode_rows(
    out: &mut Vec<u8>,
    rows: &[RowHead<'_>],
    d: usize,
    bits: Bits,
    commit: u64,
    last: bool,
) {
    assert!(d.is_multiple_of(64), "padded dim");
    for r in rows {
        assert_eq!(r.bits.len(), d / 64, "sign words");
        assert_eq!(r.extra.len(), bits.extra_len(d), "extra length");
    }
    let start = begin_frame(out);
    for r in rows {
        put_u64(out, r.key);
    }
    for r in rows {
        put_u64(out, r.hash);
    }
    for r in rows {
        put_u32(out, r.at.blob);
        put_u32(out, r.at.offset);
        put_u32(out, r.at.len);
    }
    for r in rows {
        put_u32(out, r.time);
    }
    for r in rows {
        for t in r.tags {
            put_u16(out, t);
        }
    }
    for r in rows {
        put_f32(out, r.f1);
        put_f32(out, r.e1);
        put_f32(out, r.f5);
        put_f32(out, r.cx);
    }
    for r in rows {
        for &w in r.bits {
            put_u64(out, w);
        }
    }
    let tail_start = out.len();
    for r in rows {
        out.extend_from_slice(r.extra);
    }
    let n = u32::try_from(rows.len()).expect("rows fits u32");
    end_frame(out, start, Kind::Rows, n, commit, last, tail_start);
}

pub(crate) fn encode_tags(out: &mut Vec<u8>, entries: &[TagHead], commit: u64, last: bool) {
    let start = begin_frame(out);
    for e in entries {
        put_u64(out, e.key);
    }
    for e in entries {
        for t in e.tags {
            put_u16(out, t);
        }
    }
    let tail_start = out.len();
    let n = u32::try_from(entries.len()).expect("rows fits u32");
    end_frame(out, start, Kind::Tags, n, commit, last, tail_start);
}

pub(crate) fn encode_delete(out: &mut Vec<u8>, keys: &[u64], commit: u64, last: bool) {
    let start = begin_frame(out);
    for &k in keys {
        put_u64(out, k);
    }
    let tail_start = out.len();
    let n = u32::try_from(keys.len()).expect("rows fits u32");
    end_frame(out, start, Kind::Delete, n, commit, last, tail_start);
}

pub(crate) fn encode_log(out: &mut Vec<u8>, number: u64, count: u32, body: &[u8]) {
    let start = begin_frame(out);
    out.extend_from_slice(body);
    let tail_start = out.len();
    end_frame(out, start, Kind::Log, count, number, true, tail_start);
}

/// (number, count, body_len, body_crc) for a valid log frame header.
pub(crate) fn parse_log_header(hdr: &[u8]) -> Option<(u64, u32, u32, u32)> {
    if hdr.len() != FRAME_HEADER as usize
        || &hdr[0..4] != FRAME_MAGIC
        || crc32c(&hdr[..60]) != get_u32(hdr, 60)
        || Kind::from_code(hdr[4]) != Some(Kind::Log)
        || hdr[5] != 1
        || hdr[6] != 0
        || hdr[7] != 0
        || hdr[36..60].iter().any(|&b| b != 0)
        || get_u32(hdr, 16) != 0
        || get_u32(hdr, 32) != 0
    {
        return None;
    }
    Some((
        get_u64(hdr, 20),
        get_u32(hdr, 8),
        get_u32(hdr, 12),
        get_u32(hdr, 28),
    ))
}

pub(crate) fn decode_rows_head(head: &[u8], n: usize, d: usize) -> Option<Vec<HeadRow>> {
    if n.checked_mul(56 + d / 8) != Some(head.len()) {
        return None;
    }
    let mut rows = Vec::with_capacity(n);
    for i in 0..n {
        rows.push(HeadRow {
            key: get_u64(head, 8 * i),
            hash: get_u64(head, 8 * n + 8 * i),
            at: Ref {
                blob: get_u32(head, 16 * n + 12 * i),
                offset: get_u32(head, 16 * n + 12 * i + 4),
                len: get_u32(head, 16 * n + 12 * i + 8),
            },
            time: get_u32(head, 28 * n + 4 * i),
            tags: [0, 1, 2, 3].map(|j| get_u16(head, 32 * n + 8 * i + 2 * j)),
            f1: get_f32(head, 40 * n + 16 * i),
            e1: get_f32(head, 40 * n + 16 * i + 4),
            f5: get_f32(head, 40 * n + 16 * i + 8),
            cx: get_f32(head, 40 * n + 16 * i + 12),
            bits: (0..d / 64)
                .map(|w| get_u64(head, 56 * n + i * (d / 8) + 8 * w))
                .collect(),
        });
    }
    Some(rows)
}

pub(crate) fn decode_tags_head(head: &[u8], n: usize) -> Option<Vec<TagHead>> {
    if n.checked_mul(16) != Some(head.len()) {
        return None;
    }
    Some(
        (0..n)
            .map(|i| TagHead {
                key: get_u64(head, 8 * i),
                tags: [0, 1, 2, 3].map(|j| get_u16(head, 8 * n + 8 * i + 2 * j)),
            })
            .collect(),
    )
}

pub(crate) fn decode_delete_head(head: &[u8], n: usize) -> Option<Vec<u64>> {
    if n.checked_mul(8) != Some(head.len()) {
        return None;
    }
    Some((0..n).map(|i| get_u64(head, 8 * i)).collect())
}

fn fault_err() -> io::Error {
    io::Error::other("injected fault")
}

pub(crate) struct Disk {
    fault: Option<Arc<Fault>>,
    bytes: u64,
}

impl Disk {
    pub(crate) fn new(fault: Option<Arc<Fault>>) -> Self {
        Self { fault, bytes: 0 }
    }

    pub(crate) fn bytes_written(&self) -> u64 {
        self.bytes
    }

    fn gate(&self) -> io::Result<()> {
        let Some(fault) = &self.fault else {
            return Ok(());
        };
        loop {
            let v = fault.after.load(Ordering::SeqCst);
            if v == 0 {
                return Err(fault_err());
            }
            if fault
                .after
                .compare_exchange_weak(v, v - 1, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                return Ok(());
            }
        }
    }

    pub(crate) fn create_dir_all(&self, path: &Path) -> io::Result<()> {
        self.gate()?;
        fs::create_dir_all(path)
    }

    pub(crate) fn create_new(&self, path: &Path) -> io::Result<File> {
        self.gate()?;
        OpenOptions::new().write(true).create_new(true).open(path)
    }

    pub(crate) fn open_append(&self, path: &Path) -> io::Result<File> {
        OpenOptions::new().append(true).open(path)
    }

    fn write_counted(&mut self, mut file: &File, mut buf: &[u8]) -> io::Result<()> {
        while !buf.is_empty() {
            match file.write(buf) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => {
                    self.bytes += n as u64;
                    buf = &buf[n..];
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    pub(crate) fn append(&mut self, file: &File, buf: &[u8]) -> io::Result<()> {
        if let Err(e) = self.gate() {
            self.write_counted(file, &buf[..buf.len() / 2])?;
            return Err(e);
        }
        self.write_counted(file, buf)
    }

    pub(crate) fn sync_data(&self, file: &File) -> io::Result<()> {
        self.gate()?;
        file.sync_data()
    }

    pub(crate) fn sync_dir(&self, path: &Path) -> io::Result<()> {
        self.gate()?;
        File::open(path)?.sync_all()
    }

    pub(crate) fn remove(&self, path: &Path) -> io::Result<()> {
        self.gate()?;
        fs::remove_file(path)
    }

    pub(crate) fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.gate()?;
        fs::rename(from, to)
    }

    pub(crate) fn truncate(&self, file: &File, len: u64) -> io::Result<()> {
        self.gate()?;
        file.set_len(len)
    }
}

pub(crate) use crate::Damage;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Frame {
    pub kind: Kind,
    pub rows: u32,
    pub commit: u64,
    pub last: bool,
    pub offset: u64,
    pub head: Vec<u8>,
    pub tail_offset: u64,
    pub tail_len: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Loaded {
    pub header: Option<Header>,
    pub frames: Vec<Frame>,
    pub damage: Vec<Damage>,
    pub good_len: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Load {
    Loaded(Loaded),
    Mismatch(String),
}

fn read_exact_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> io::Result<()> {
    while !buf.is_empty() {
        #[cfg(unix)]
        let n = file.read_at(buf, offset)?;
        #[cfg(windows)]
        let n = file.seek_read(buf, offset)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        offset += n as u64;
        buf = &mut buf[n..];
    }
    Ok(())
}

fn crc_range(file: &File, mut offset: u64, mut len: u64) -> io::Result<u32> {
    let mut crc = Crc::new();
    let mut buf = vec![0u8; 65536];
    while len > 0 {
        let take = len.min(buf.len() as u64) as usize;
        read_exact_at(file, &mut buf[..take], offset)?;
        crc.update(&buf[..take]);
        offset += take as u64;
        len -= take as u64;
    }
    Ok(crc.finish())
}

enum Bad {
    Io(io::Error),
    What(String),
}

impl From<io::Error> for Bad {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

fn expected_lens(kind: Kind, rows: u32, d: usize, bits: Bits) -> (u64, u64) {
    let n = rows as u64;
    match kind {
        Kind::Rows => (n * (56 + d as u64 / 8), n * bits.extra_len(d) as u64),
        Kind::Tags => (16 * n, 0),
        Kind::Delete => (8 * n, 0),
        Kind::Log => (u64::MAX, 0),
    }
}

fn read_frame(
    file: &File,
    file_len: u64,
    offset: u64,
    check_tail: bool,
    d: usize,
    bits: Bits,
) -> Result<Frame, Bad> {
    if file_len - offset < FRAME_HEADER {
        return Err(Bad::What("short frame header".into()));
    }
    let mut hdr = [0u8; 64];
    read_exact_at(file, &mut hdr, offset)?;
    if &hdr[0..4] != FRAME_MAGIC {
        return Err(Bad::What("bad frame magic".into()));
    }
    if crc32c(&hdr[..60]) != get_u32(&hdr, 60) {
        return Err(Bad::What("bad frame header checksum".into()));
    }
    let Some(kind) = Kind::from_code(hdr[4]) else {
        return Err(Bad::What("bad frame kind".into()));
    };
    if kind == Kind::Log {
        return Err(Bad::What("log frame in segment".into()));
    }
    if hdr[5] & !1 != 0 || hdr[6] != 0 || hdr[7] != 0 || hdr[36..60].iter().any(|&b| b != 0) {
        return Err(Bad::What("bad frame flags".into()));
    }
    let rows = get_u32(&hdr, 8);
    let head_len = get_u32(&hdr, 12);
    let tail_len = get_u32(&hdr, 16);
    let (want_head, want_tail) = expected_lens(kind, rows, d, bits);
    if head_len as u64 != want_head || tail_len as u64 != want_tail {
        return Err(Bad::What("bad frame lengths".into()));
    }
    let head_offset = offset + FRAME_HEADER;
    let tail_offset = head_offset + head_len as u64;
    if tail_offset + tail_len as u64 > file_len {
        return Err(Bad::What("short frame".into()));
    }
    let mut head = vec![0u8; head_len as usize];
    read_exact_at(file, &mut head, head_offset)?;
    if crc32c(&head) != get_u32(&hdr, 28) {
        return Err(Bad::What("bad head checksum".into()));
    }
    if tail_len == 0 {
        if get_u32(&hdr, 32) != 0 {
            return Err(Bad::What("bad tail checksum".into()));
        }
    } else if check_tail && crc_range(file, tail_offset, tail_len as u64)? != get_u32(&hdr, 32) {
        return Err(Bad::What("bad tail checksum".into()));
    }
    Ok(Frame {
        kind,
        rows,
        commit: get_u64(&hdr, 20),
        last: hdr[5] & 1 != 0,
        offset,
        head,
        tail_offset,
        tail_len,
    })
}

fn find_next(
    file: &File,
    file_len: u64,
    start: u64,
    d: usize,
    bits: Bits,
) -> io::Result<Option<u64>> {
    let mut pos = start;
    while pos + FRAME_HEADER <= file_len {
        let want = (file_len - pos).min(65536) as usize;
        let mut buf = vec![0u8; want];
        read_exact_at(file, &mut buf, pos)?;
        let mut i = 0;
        while i + 4 <= buf.len() {
            if &buf[i..i + 4] == FRAME_MAGIC {
                let cand = pos + i as u64;
                match read_frame(file, file_len, cand, false, d, bits) {
                    Ok(_) => return Ok(Some(cand)),
                    Err(Bad::Io(e)) => return Err(e),
                    Err(Bad::What(_)) => {}
                }
            }
            i += 1;
        }
        if pos + want as u64 >= file_len {
            break;
        }
        pos += (want - 3) as u64;
    }
    Ok(None)
}

fn bad_header(file: String, what: &str) -> Load {
    Load::Loaded(Loaded {
        header: None,
        frames: Vec::new(),
        damage: vec![Damage {
            file,
            offset: 0,
            what: what.into(),
        }],
        good_len: 0,
    })
}

pub(crate) fn load(path: &Path, is_last: bool, dim: usize, bits: Bits) -> io::Result<Load> {
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    let file = File::open(path)?;
    let file_len = file.metadata()?.len();
    if file_len < 40 {
        return Ok(bad_header(name, "short file header"));
    }
    let mut fixed = [0u8; 40];
    read_exact_at(&file, &mut fixed, 0)?;
    if &fixed[0..8] != FILE_MAGIC {
        return Ok(bad_header(name, "bad file header magic"));
    }
    let version = get_u32(&fixed, 8);
    let file_dim = get_u32(&fixed, 12);
    let file_bits = get_u32(&fixed, 16);
    let n_replaces = get_u32(&fixed, 36) as u64;
    let d_file = padded(file_dim as usize) as u64;
    let Some(hlen) = 40u64
        .checked_add(8 * n_replaces)
        .and_then(|v| v.checked_add(4 * d_file))
        .and_then(|v| v.checked_add(4))
    else {
        return Ok(bad_header(name, "bad file header lengths"));
    };
    if hlen > file_len {
        return Ok(bad_header(name, "short file header"));
    }
    let mut raw = vec![0u8; hlen as usize];
    read_exact_at(&file, &mut raw, 0)?;
    if crc32c(&raw[..raw.len() - 4]) != get_u32(&raw, raw.len() - 4) {
        return Ok(bad_header(name, "bad file header checksum"));
    }
    if version != VERSION {
        return Ok(Load::Mismatch(format!("version {version} != {VERSION}")));
    }
    if file_dim as usize != dim {
        return Ok(Load::Mismatch(format!("dim {file_dim} != {dim}")));
    }
    if bits_from_value(file_bits) != Some(bits) {
        return Ok(Load::Mismatch(format!(
            "bits {file_bits} != {}",
            bits_value(bits)
        )));
    }
    let n_rep = n_replaces as usize;
    let replaces = (0..n_rep)
        .map(|i| (get_u32(&raw, 40 + 8 * i), get_u32(&raw, 44 + 8 * i)))
        .collect();
    let c_off = 40 + 8 * n_rep;
    let centroid = (0..padded(dim))
        .map(|i| get_f32(&raw, c_off + 4 * i))
        .collect();
    let header = Header {
        dim,
        bits,
        seed: get_u64(&raw, 20),
        number: get_u32(&raw, 28),
        generation: get_u32(&raw, 32),
        replaces,
        centroid,
        len: hlen,
    };
    let d = padded(dim);
    let mut frames = Vec::new();
    let mut damage = Vec::new();
    let mut pending: Vec<Frame> = Vec::new();
    let mut group_commit: Option<u64> = None;
    let mut group_start = hlen;
    let mut good_len = hlen;
    let mut offset = hlen;
    loop {
        if offset == file_len {
            if group_commit.is_some() {
                damage.push(Damage {
                    file: name.clone(),
                    offset: group_start,
                    what: "incomplete group".into(),
                });
                if !is_last {
                    good_len = file_len;
                }
            }
            break;
        }
        match read_frame(&file, file_len, offset, is_last, d, bits) {
            Ok(frame) => {
                if group_commit.is_some_and(|c| c != frame.commit) {
                    {
                        if is_last {
                            damage.push(Damage {
                                file: name.clone(),
                                offset: frame.offset,
                                what: "group without last frame".into(),
                            });
                            break;
                        }
                        damage.push(Damage {
                            file: name.clone(),
                            offset: group_start,
                            what: "group without last frame".into(),
                        });
                        group_commit = None;
                    }
                }
                if group_commit.is_none() {
                    group_start = frame.offset;
                    group_commit = Some(frame.commit);
                }
                let end = frame.tail_offset + frame.tail_len as u64;
                let last = frame.last;
                if is_last {
                    pending.push(frame);
                } else {
                    frames.push(frame);
                    good_len = end;
                }
                if last {
                    if is_last {
                        frames.append(&mut pending);
                        good_len = end;
                    }
                    group_commit = None;
                }
                offset = end;
            }
            Err(Bad::Io(e)) => return Err(e),
            Err(Bad::What(what)) => {
                damage.push(Damage {
                    file: name.clone(),
                    offset,
                    what,
                });
                if is_last {
                    break;
                }
                match find_next(&file, file_len, offset + 1, d, bits)? {
                    Some(next) => {
                        offset = next;
                        group_commit = None;
                        pending.clear();
                    }
                    None => break,
                }
            }
        }
    }
    Ok(Load::Loaded(Loaded {
        header: Some(header),
        frames,
        damage,
        good_len,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicU64;

    fn temp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("h1vec-frame-{}-{name}.h1v", std::process::id()));
        let _ = fs::remove_file(&p);
        p
    }

    fn sample() -> Vec<u8> {
        let mut out = Vec::new();
        encode_header(
            &mut out,
            &Header {
                dim: 64,
                bits: Bits::Five,
                seed: 9,
                number: 3,
                generation: 2,
                replaces: vec![(1, 2)],
                centroid: vec![0.25; 64],
                len: 0,
            },
        );
        let b1 = [u64::MAX];
        let b2 = [0];
        let e1 = [7u8; 32];
        let e2 = [9u8; 32];
        let rows = [
            RowHead {
                key: 10,
                hash: 100,
                at: Ref {
                    blob: 1,
                    offset: 2,
                    len: 3,
                },
                time: 5,
                tags: [1, 2, 3, 4],
                f1: 1.0,
                e1: 2.0,
                f5: 3.0,
                cx: 4.0,
                bits: &b1,
                extra: &e1,
            },
            RowHead {
                key: 11,
                hash: 101,
                at: Ref::default(),
                time: 6,
                tags: [5, 6, 7, 8],
                f1: 5.0,
                e1: 6.0,
                f5: 7.0,
                cx: 8.0,
                bits: &b2,
                extra: &e2,
            },
        ];
        encode_rows(&mut out, &rows, 64, Bits::Five, 7, false);
        encode_tags(
            &mut out,
            &[TagHead {
                key: 10,
                tags: [9, 0, 0, 0],
            }],
            7,
            true,
        );
        encode_delete(&mut out, &[11], 8, true);
        out
    }

    fn loaded(l: Load) -> Loaded {
        match l {
            Load::Loaded(v) => v,
            Load::Mismatch(m) => panic!("mismatch {m}"),
        }
    }

    #[test]
    fn crc_and_roundtrip() {
        assert_eq!(crc32c(b"123456789"), 0xE306_9283);
        assert_eq!(segment_name(3, 2), "seg-00000003.g2.h1v");
        assert_eq!(parse_segment_name("seg-00000003.g2.h1v"), Some((3, 2)));
        assert_eq!(parse_segment_name("seg-3.g2.h1v"), None);
        let path = temp("roundtrip");
        let bytes = sample();
        fs::write(&path, &bytes).unwrap();
        let v = loaded(load(&path, true, 64, Bits::Five).unwrap());
        let h = v.header.unwrap();
        assert_eq!((h.seed, h.number, h.generation), (9, 3, 2));
        assert_eq!(h.replaces, vec![(1, 2)]);
        assert_eq!(h.centroid, vec![0.25; 64]);
        assert_eq!(v.frames.len(), 3);
        assert!(v.damage.is_empty());
        assert_eq!(v.good_len, bytes.len() as u64);
        let rows = decode_rows_head(&v.frames[0].head, 2, 64).unwrap();
        assert_eq!(rows[0].key, 10);
        assert_eq!(rows[0].bits, vec![u64::MAX]);
        assert_eq!(rows[1].tags, [5, 6, 7, 8]);
        assert_eq!(
            decode_tags_head(&v.frames[1].head, 1).unwrap()[0].tags,
            [9, 0, 0, 0]
        );
        assert_eq!(decode_delete_head(&v.frames[2].head, 1).unwrap(), vec![11]);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn last_drops_bad_tail_and_incomplete() {
        let path = temp("last");
        let mut bytes = sample();
        bytes[500] ^= 1;
        fs::write(&path, &bytes).unwrap();
        let v = loaded(load(&path, true, 64, Bits::Five).unwrap());
        assert!(v.frames.is_empty());
        assert_eq!(v.good_len, 308);
        assert_eq!(v.damage.len(), 1);
        let mut bytes = sample();
        let good = bytes.len() as u64;
        encode_delete(&mut bytes, &[12], 9, false);
        fs::write(&path, &bytes).unwrap();
        let v = loaded(load(&path, true, 64, Bits::Five).unwrap());
        assert_eq!(v.frames.len(), 3);
        assert_eq!(v.good_len, good);
        assert_eq!(v.damage.len(), 1);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn non_last_resyncs_and_mismatch() {
        let path = temp("resync");
        let mut bytes = sample();
        bytes[564] ^= 1;
        fs::write(&path, &bytes).unwrap();
        let v = loaded(load(&path, false, 64, Bits::Five).unwrap());
        assert_eq!(v.frames.len(), 2);
        assert_eq!(v.frames[1].kind, Kind::Delete);
        assert!(!v.damage.is_empty());
        assert!(matches!(
            load(&path, false, 128, Bits::Five).unwrap(),
            Load::Mismatch(_)
        ));
        bytes[20] ^= 1;
        fs::write(&path, &bytes).unwrap();
        let v = loaded(load(&path, false, 64, Bits::Five).unwrap());
        assert!(v.header.is_none());
        assert!(v.frames.is_empty());
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn fault_write_writes_half() {
        let path = temp("fault");
        let mut disk = Disk::new(Some(Arc::new(Fault {
            after: AtomicU64::new(1),
        })));
        let file = disk.create_new(&path).unwrap();
        assert!(disk.append(&file, &[1u8; 10]).is_err());
        assert_eq!(disk.bytes_written(), 5);
        assert_eq!(fs::metadata(&path).unwrap().len(), 5);
        assert!(disk.sync_data(&file).is_err());
        drop(file);
        let _ = fs::remove_file(&path);
    }
}
