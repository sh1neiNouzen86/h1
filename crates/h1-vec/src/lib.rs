mod codec;
mod kernels;
mod search;
pub use codec::*;

use search::{CHUNK, Chunk, Live, Segment, Snapshot, Tails};
use std::borrow::Cow;
use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ref {
    pub blob: u32,
    pub offset: u32,
    pub len: u32,
}

#[derive(Clone, Debug)]
pub struct Row<'a> {
    pub key: u64,
    pub hash: u64,
    pub at: Ref,
    pub time: u32,
    pub tags: [u16; 4],
    pub vector: Cow<'a, [f32]>,
}

#[derive(Clone, Debug, Default)]
pub struct Filter {
    pub tags: [Option<u16>; 4],
    pub time: Option<(u32, u32)>,
    pub keys: Option<HashSet<u64>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub key: u64,
    pub score: f32,
    pub at: Ref,
    pub time: u32,
    pub tags: [u16; 4],
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Written {
    pub rows: u64,
    pub bytes: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub rows: u64,
    pub dead: u64,
    pub ram_bytes: u64,
    pub disk_bytes: u64,
    pub bytes_written: u64,
    pub rows_written: u64,
}

#[derive(Clone, Debug)]
pub struct Options {
    pub dim: usize,
    pub bits: Bits,
    pub dead_limit: f32,
    pub group_rows: usize,
    pub group_wait: Duration,
    pub file_bytes: u64,
    pub seed: u64,
}

impl Options {
    pub fn new(dim: usize) -> Self {
        Self {
            dim,
            bits: Bits::Five,
            dead_limit: 0.40,
            group_rows: 256,
            group_wait: Duration::from_secs(1),
            file_bytes: 64 * 1024 * 1024,
            seed: 1,
        }
    }
}

#[derive(Debug)]
pub enum Error {
    BadVector(&'static str),
    Io(std::io::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadVector(s) => f.write_str(s),
            Self::Io(e) => std::fmt::Display::fmt(e, f),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

struct MemTails(RwLock<Vec<u8>>);

impl Tails for MemTails {
    fn read(&self, offset: u64, out: &mut [u8]) -> std::io::Result<()> {
        let data = self.0.read().unwrap();
        let start = offset as usize;
        let end = start + out.len();
        if end > data.len() {
            return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof));
        }
        out.copy_from_slice(&data[start..end]);
        Ok(())
    }
}

struct Inner {
    chunks: Vec<(Arc<Chunk>, Arc<Live>)>,
    segments: Vec<Arc<Segment>>,
    index: HashMap<u64, (usize, usize)>,
    live: u64,
    dead: u64,
    bytes_written: u64,
    rows_written: u64,
}

pub struct Store {
    codec: Codec,
    centroid: Centroid,
    tails: Arc<MemTails>,
    inner: Mutex<Inner>,
}

impl Store {
    pub fn in_memory(options: Options) -> Result<Store, Error> {
        if options.dim == 0 {
            return Err(Error::BadVector("zero dimension"));
        }
        let codec = Codec::new(options.dim, options.bits, options.seed);
        let centroid = codec.zero_centroid();
        let tails = Arc::new(MemTails(RwLock::new(Vec::new())));
        let segment = Segment {
            centroid: centroid.clone(),
            tails: tails.clone() as Arc<dyn Tails>,
        };
        Ok(Self {
            codec,
            centroid,
            tails,
            inner: Mutex::new(Inner {
                chunks: Vec::new(),
                segments: vec![Arc::new(segment)],
                index: HashMap::new(),
                live: 0,
                dead: 0,
                bytes_written: 0,
                rows_written: 0,
            }),
        })
    }

    fn row_bytes(&self) -> u64 {
        (56 + self.codec.d / 8 + self.codec.bits.extra_len(self.codec.d)) as u64
    }

    pub fn put(&self, rows: &[Row<'_>]) -> Result<Written, Error> {
        let mut codes = Vec::with_capacity(rows.len());
        for row in rows {
            let x = self
                .codec
                .normalize(&row.vector)
                .map_err(Error::BadVector)?;
            codes.push(self.codec.encode(&x, &self.centroid));
        }
        let extra_len = self.codec.bits.extra_len(self.codec.d);
        let stride = search::stride(self.codec.d);
        let mut inner = self.inner.lock().unwrap();
        let mut accepted = 0u64;
        for (row, code) in rows.iter().zip(codes) {
            if let Some(&(ci, ri)) = inner.index.get(&row.key) {
                if inner.chunks[ci].0.hashes[ri] == row.hash {
                    continue;
                }
                let live = Arc::make_mut(&mut inner.chunks[ci].1);
                live.alive[ri / 64] &= !(1u64 << (ri % 64));
                inner.live -= 1;
                inner.dead += 1;
            }
            if inner
                .chunks
                .last()
                .is_none_or(|(c, _)| c.keys.len() >= CHUNK)
            {
                let offset = self.tails.0.read().unwrap().len() as u64;
                let chunk = Chunk {
                    seg: 0,
                    bits: Vec::new(),
                    keys: Vec::new(),
                    hashes: Vec::new(),
                    at: Vec::new(),
                    time: Vec::new(),
                    f1: Vec::new(),
                    e1: Vec::new(),
                    f5: Vec::new(),
                    cx: Vec::new(),
                    runs: if extra_len > 0 {
                        vec![(0, offset)]
                    } else {
                        Vec::new()
                    },
                };
                let live = Live {
                    alive: [0; 16],
                    tags: Vec::new(),
                };
                inner.chunks.push((Arc::new(chunk), Arc::new(live)));
            }
            let ci = inner.chunks.len() - 1;
            let ri = inner.chunks[ci].0.keys.len();
            {
                let chunk = Arc::make_mut(&mut inner.chunks[ci].0);
                chunk.bits.extend_from_slice(&code.bits);
                chunk.bits.resize((ri + 1) * stride, 0);
                chunk.keys.push(row.key);
                chunk.hashes.push(row.hash);
                chunk.at.push(row.at);
                chunk.time.push(row.time);
                chunk.f1.push(code.f1);
                chunk.e1.push(code.e1);
                chunk.f5.push(code.f5);
                chunk.cx.push(code.cx);
            }
            {
                let live = Arc::make_mut(&mut inner.chunks[ci].1);
                live.alive[ri / 64] |= 1u64 << (ri % 64);
                live.tags.push(row.tags);
            }
            if extra_len > 0 {
                self.tails.0.write().unwrap().extend_from_slice(&code.extra);
            }
            inner.index.insert(row.key, (ci, ri));
            inner.live += 1;
            accepted += 1;
        }
        let written = Written {
            rows: accepted,
            bytes: accepted * self.row_bytes(),
        };
        inner.rows_written += written.rows;
        inner.bytes_written += written.bytes;
        Ok(written)
    }

    pub fn search(&self, vector: &[f32], filter: &Filter, k: usize) -> Result<Vec<Hit>, Error> {
        let snap = {
            let inner = self.inner.lock().unwrap();
            Snapshot {
                chunks: inner.chunks.clone(),
                segments: inner.segments.clone(),
            }
        };
        search::search(&self.codec, &snap, vector, filter, k)
    }

    pub fn stats(&self) -> Stats {
        let inner = self.inner.lock().unwrap();
        let mut ram = (16 * self.codec.d) as u64;
        ram += inner.chunks.capacity() as u64 * 16;
        ram += inner.segments.capacity() as u64 * 8;
        for seg in &inner.segments {
            ram += (seg.centroid.c.capacity() + seg.centroid.rot.capacity()) as u64 * 4;
        }
        for (chunk, live) in &inner.chunks {
            ram += chunk.bits.capacity() as u64 * 8;
            ram += chunk.keys.capacity() as u64 * 8;
            ram += chunk.hashes.capacity() as u64 * 8;
            ram += chunk.at.capacity() as u64 * std::mem::size_of::<Ref>() as u64;
            ram += chunk.time.capacity() as u64 * 4;
            ram += (chunk.f1.capacity()
                + chunk.e1.capacity()
                + chunk.f5.capacity()
                + chunk.cx.capacity()) as u64
                * 4;
            ram += chunk.runs.capacity() as u64 * 16;
            ram += live.tags.capacity() as u64 * 8 + 128;
        }
        ram += self.tails.0.read().unwrap().capacity() as u64;
        ram += inner.index.capacity() as u64
            * (std::mem::size_of::<(u64, (usize, usize))>() as u64 + 1);
        Stats {
            rows: inner.live,
            dead: inner.dead,
            ram_bytes: ram,
            disk_bytes: (inner.live + inner.dead) * self.row_bytes(),
            bytes_written: inner.bytes_written,
            rows_written: inner.rows_written,
        }
    }
}
