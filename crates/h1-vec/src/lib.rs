mod codec;
mod frame;
mod kernels;
mod search;
mod state;
mod store;
mod writer;

pub use codec::*;

use frame::HeadRow;
use std::borrow::Cow;
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{SyncSender, sync_channel};
use std::thread::JoinHandle;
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Damage {
    pub file: String,
    pub offset: u64,
    pub what: String,
}

#[doc(hidden)]
#[derive(Debug)]
pub struct Fault {
    pub after: std::sync::atomic::AtomicU64,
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
    #[doc(hidden)]
    pub fault: Option<Arc<Fault>>,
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
            fault: None,
        }
    }
}

#[derive(Debug)]
pub enum Error {
    BadVector(&'static str),
    Io(std::io::Error),
    Locked,
    Mismatch(String),
    Closed,
    Damaged(Damage),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadVector(s) => f.write_str(s),
            Self::Io(e) => std::fmt::Display::fmt(e, f),
            Self::Locked => f.write_str("store is locked"),
            Self::Mismatch(s) => write!(f, "mismatch: {s}"),
            Self::Closed => f.write_str("store is closed"),
            Self::Damaged(d) => write!(f, "damaged {} at {}: {}", d.file, d.offset, d.what),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

pub struct Store {
    codec: Codec,
    shared: Arc<writer::Shared>,
    tx: Option<SyncSender<writer::Msg>>,
    thread: Option<JoinHandle<()>>,
}

impl Store {
    pub fn open(dir: impl AsRef<Path>, options: Options) -> Result<Store, Error> {
        if options.dim == 0 {
            return Err(Error::BadVector("zero dimension"));
        }
        let dir = dir.as_ref();
        let opened = store::open(dir, &options)?;
        let codec = opened.codec.clone();
        let (shared, tx, thread) = writer::spawn(opened, dir.to_path_buf(), &options);
        Ok(Self {
            codec,
            shared,
            tx: Some(tx),
            thread: Some(thread),
        })
    }

    fn tx(&self) -> Result<&SyncSender<writer::Msg>, Error> {
        self.tx.as_ref().ok_or(Error::Closed)
    }

    pub fn put(&self, rows: &[Row<'_>]) -> Result<Written, Error> {
        let centroid = self.codec.zero_centroid();
        let mut pending = Vec::with_capacity(rows.len());
        for row in rows {
            let x = self
                .codec
                .normalize(&row.vector)
                .map_err(Error::BadVector)?;
            let code = self.codec.encode(&x, &centroid);
            pending.push(writer::Pending {
                row: HeadRow {
                    key: row.key,
                    hash: row.hash,
                    at: row.at,
                    time: row.time,
                    tags: row.tags,
                    f1: code.f1,
                    e1: code.e1,
                    f5: code.f5,
                    cx: code.cx,
                    bits: code.bits,
                },
                extra: code.extra,
            });
        }
        let (reply_tx, reply_rx) = sync_channel(1);
        self.tx()?
            .send(writer::Msg::Put(pending, reply_tx))
            .map_err(|_| Error::Closed)?;
        let count = reply_rx.recv().map_err(|_| Error::Closed)??;
        let row_bytes = (56 + self.codec.d / 8 + self.codec.bits.extra_len(self.codec.d)) as u64;
        Ok(Written {
            rows: count,
            bytes: count * row_bytes,
        })
    }

    pub fn flush(&self) -> Result<Written, Error> {
        let (reply_tx, reply_rx) = sync_channel(1);
        self.tx()?
            .send(writer::Msg::Flush(reply_tx))
            .map_err(|_| Error::Closed)?;
        reply_rx.recv().map_err(|_| Error::Closed)?
    }

    pub fn verify(&self) -> Result<(), Damage> {
        let closed = || Damage {
            file: String::new(),
            offset: 0,
            what: "store is closed".to_string(),
        };
        let (reply_tx, reply_rx) = sync_channel(1);
        let tx = self.tx.as_ref().ok_or_else(closed)?;
        tx.send(writer::Msg::Verify(reply_tx))
            .map_err(|_| closed())?;
        reply_rx.recv().map_err(|_| closed())?
    }

    pub fn search(&self, vector: &[f32], filter: &Filter, k: usize) -> Result<Vec<Hit>, Error> {
        let snap = self.shared.snapshot.lock().unwrap().clone();
        search::search(&self.codec, &snap, vector, filter, k)
    }

    pub fn get(&self, key: u64) -> Result<Option<Row<'static>>, Error> {
        let index = self.shared.index.read().unwrap();
        let Some((ci, ri)) = index.get(&key).copied() else {
            return Ok(None);
        };
        let snap = self.shared.snapshot.lock().unwrap().clone();
        drop(index);
        let Some((chunk, live)) = snap.chunks.get(ci) else {
            return Ok(None);
        };
        if ri >= chunk.keys.len()
            || chunk.keys[ri] != key
            || live.alive[ri / 64] >> (ri % 64) & 1 == 0
        {
            return Ok(None);
        }
        let Some(segment) = snap.segments.get(chunk.seg) else {
            return Ok(None);
        };
        let extra_len = self.codec.bits.extra_len(self.codec.d);
        let mut extra = vec![0u8; extra_len];
        if extra_len > 0 {
            segment
                .tails
                .read(search::extra_offset(chunk, ri, extra_len), &mut extra)?;
        }
        let stride = search::stride(self.codec.d);
        let bits = &chunk.bits[ri * stride..ri * stride + self.codec.d / 64];
        let vector = self
            .codec
            .decode(bits, &extra, chunk.f5[ri], &segment.centroid);
        Ok(Some(Row {
            key,
            hash: chunk.hashes[ri],
            at: chunk.at[ri],
            time: chunk.time[ri],
            tags: live.tags.get(ri).copied().unwrap_or([0; 4]),
            vector: Cow::Owned(vector),
        }))
    }

    pub fn stats(&self) -> Stats {
        *self.shared.stats.lock().unwrap()
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        drop(self.tx.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
