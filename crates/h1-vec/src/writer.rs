//! The writer thread: groups puts into frames, appends and syncs them, then publishes.

use crate::frame::{self, Damage, HeadRow, Load, RowHead};
use crate::search::Snapshot;
use crate::state::State;
use crate::store::{self, Opened};
use crate::{Error, Options, Ref, Stats, Written};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::Instant;

pub(crate) struct Pending {
    pub row: HeadRow,
    pub extra: Vec<u8>,
}

pub(crate) enum Msg {
    Put(Vec<Pending>, SyncSender<Result<u64, Error>>),
    Flush(SyncSender<Result<Written, Error>>),
    Verify(SyncSender<Result<(), Damage>>),
}

pub(crate) struct Shared {
    pub snapshot: Mutex<Arc<Snapshot>>,
    pub index: RwLock<HashMap<u64, (usize, usize)>>,
    pub stats: Mutex<Stats>,
}

fn seg_files(dir: &Path) -> Vec<(u32, u32, PathBuf)> {
    let mut files = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            if let Some(p) = e.file_name().to_str().and_then(frame::parse_segment_name) {
                files.push((p.0, p.1, e.path()));
            }
        }
    }
    files.sort();
    files
}

fn ram(state: &State, d: usize) -> u64 {
    let mut ram = (16 * d + state.chunks.capacity() * 16 + state.segments.capacity() * 8) as u64;
    for seg in &state.segments {
        ram += (seg.centroid.c.capacity() + seg.centroid.rot.capacity()) as u64 * 4;
    }
    for (chunk, live) in &state.chunks {
        ram += (chunk.bits.capacity() + chunk.keys.capacity() + chunk.hashes.capacity()) as u64 * 8;
        ram += chunk.at.capacity() as u64 * std::mem::size_of::<Ref>() as u64;
        ram += (chunk.time.capacity() + chunk.f1.capacity() + chunk.e1.capacity()) as u64 * 4;
        ram += (chunk.f5.capacity() + chunk.cx.capacity()) as u64 * 4;
        ram += chunk.runs.capacity() as u64 * 16 + live.tags.capacity() as u64 * 8 + 128;
    }
    ram + state.index.capacity() as u64 * (std::mem::size_of::<(u64, (usize, usize))>() as u64 + 1)
}

fn stats(state: &State, d: usize, disk_bytes: u64, bytes_written: u64, rows_written: u64) -> Stats {
    Stats {
        rows: state.live,
        dead: state.dead,
        ram_bytes: ram(state, d),
        disk_bytes,
        bytes_written,
        rows_written,
    }
}

pub(crate) fn spawn(
    opened: Opened,
    dir: PathBuf,
    o: &Options,
) -> (Arc<Shared>, SyncSender<Msg>, JoinHandle<()>) {
    let disk_bytes = seg_files(&dir)
        .iter()
        .map(|f| std::fs::metadata(&f.2).map_or(0, |m| m.len()))
        .sum();
    let stats = stats(
        &opened.state,
        opened.codec.d,
        disk_bytes,
        opened.disk.bytes_written(),
        0,
    );
    let shared = Arc::new(Shared {
        snapshot: Mutex::new(Arc::new(opened.state.snapshot())),
        index: RwLock::new(opened.state.index.clone()),
        stats: Mutex::new(stats),
    });
    let (tx, rx) = sync_channel(64);
    let flush_base = opened.disk.bytes_written();
    let o = o.clone();
    let thread_shared = Arc::clone(&shared);
    let handle = std::thread::spawn(move || {
        let mut w = Writer {
            opened,
            dir,
            shared: thread_shared,
            o,
            pending: Vec::new(),
            hashes: HashMap::new(),
            deadline: None,
            dead: false,
            disk_bytes,
            rows_written: 0,
            flush_rows: 0,
            flush_base,
        };
        w.run(rx);
    });
    (shared, tx, handle)
}

struct Writer {
    opened: Opened,
    dir: PathBuf,
    shared: Arc<Shared>,
    o: Options,
    pending: Vec<Pending>,
    hashes: HashMap<u64, u64>,
    deadline: Option<Instant>,
    dead: bool,
    disk_bytes: u64,
    rows_written: u64,
    flush_rows: u64,
    flush_base: u64,
}

impl Writer {
    fn run(&mut self, rx: Receiver<Msg>) {
        loop {
            let msg = match self.deadline {
                Some(dl) => match rx.recv_timeout(dl.saturating_duration_since(Instant::now())) {
                    Err(RecvTimeoutError::Timeout) => {
                        let _ = self.commit();
                        continue;
                    }
                    other => other.ok(),
                },
                None => rx.recv().ok(),
            };
            let Some(msg) = msg else {
                let _ = self.commit();
                return;
            };
            match msg {
                Msg::Put(rows, reply) => drop(reply.send(self.put(rows))),
                Msg::Flush(reply) => drop(reply.send(self.flush())),
                Msg::Verify(reply) => drop(reply.send(self.verify())),
            }
        }
    }

    fn put(&mut self, rows: Vec<Pending>) -> Result<u64, Error> {
        if self.dead {
            return Err(Error::Closed);
        }
        let mut count = 0;
        for p in rows {
            let seen = self.hashes.get(&p.row.key).copied();
            if seen.or_else(|| self.opened.state.hash_of(p.row.key)) == Some(p.row.hash) {
                continue;
            }
            self.hashes.insert(p.row.key, p.row.hash);
            if self.pending.is_empty() {
                self.deadline = Some(Instant::now() + self.o.group_wait);
            }
            self.pending.push(p);
            count += 1;
            if self.pending.len() >= self.o.group_rows {
                self.commit()?;
            }
        }
        Ok(count)
    }

    fn flush(&mut self) -> Result<Written, Error> {
        if self.dead {
            return Err(Error::Closed);
        }
        self.commit()?;
        let bytes = self.opened.disk.bytes_written() - self.flush_base;
        self.flush_base = self.opened.disk.bytes_written();
        let written = Written {
            rows: self.flush_rows,
            bytes,
        };
        self.flush_rows = 0;
        Ok(written)
    }

    fn verify(&self) -> Result<(), Damage> {
        let files = seg_files(&self.dir);
        let found = files.iter().find_map(|(_, _, path)| {
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            match frame::load(path, true, self.o.dim, self.o.bits) {
                Ok(Load::Loaded(l)) => l.damage.into_iter().next(),
                Ok(Load::Mismatch(what)) => Some(Damage {
                    file: name,
                    offset: 0,
                    what,
                }),
                Err(e) => Some(Damage {
                    file: name,
                    offset: 0,
                    what: e.to_string(),
                }),
            }
        });
        match found.or_else(|| self.opened.damage.first().cloned()) {
            Some(d) => Err(d),
            None => Ok(()),
        }
    }

    fn commit(&mut self) -> Result<(), Error> {
        if self.pending.is_empty() {
            return Ok(());
        }
        if let Err(e) = self.try_commit() {
            self.dead = true;
            self.pending.clear();
            self.hashes.clear();
            self.deadline = None;
            return Err(Error::Io(e));
        }
        Ok(())
    }

    fn try_commit(&mut self) -> std::io::Result<()> {
        if self.opened.active.len >= self.o.file_bytes {
            let number = self.opened.active.number + 1;
            let Opened {
                codec,
                state,
                disk,
                seed,
                ..
            } = &mut self.opened;
            let active = store::create_segment(&self.dir, number, codec, *seed, disk, state)?;
            self.disk_bytes += active.len;
            self.opened.active = active;
        }
        let (d, bits) = (self.opened.codec.d, self.opened.codec.bits);
        let heads: Vec<RowHead<'_>> = self
            .pending
            .iter()
            .map(|p| RowHead {
                key: p.row.key,
                hash: p.row.hash,
                at: p.row.at,
                time: p.row.time,
                tags: p.row.tags,
                f1: p.row.f1,
                e1: p.row.e1,
                f5: p.row.f5,
                cx: p.row.cx,
                bits: &p.row.bits,
                extra: &p.extra,
            })
            .collect();
        let mut buf = Vec::new();
        frame::encode_rows(&mut buf, &heads, d, bits, self.opened.commit + 1, true);
        self.opened.disk.append(&self.opened.active.file, &buf)?;
        self.opened.disk.sync_data(&self.opened.active.file)?;
        let (n, x, seg) = (
            self.pending.len(),
            bits.extra_len(d),
            self.opened.active.seg,
        );
        let base = self.opened.active.len + 64 + (n * (56 + d / 8)) as u64;
        let mut entries = Vec::with_capacity(n);
        for (i, p) in self.pending.drain(..).enumerate() {
            let at = self
                .opened
                .state
                .add_row(seg, &p.row, base + (i * x) as u64, d, x);
            entries.push((p.row.key, at));
        }
        self.opened.commit += 1;
        self.opened.active.len += buf.len() as u64;
        self.disk_bytes += buf.len() as u64;
        self.rows_written += n as u64;
        self.flush_rows += n as u64;
        self.hashes.clear();
        self.deadline = None;
        let snapshot = Arc::new(self.opened.state.snapshot());
        {
            let mut index = self.shared.index.write().unwrap();
            *self.shared.snapshot.lock().unwrap() = snapshot;
            index.extend(entries);
        }
        let bw = self.opened.disk.bytes_written();
        *self.shared.stats.lock().unwrap() = stats(
            &self.opened.state,
            d,
            self.disk_bytes,
            bw,
            self.rows_written,
        );
        Ok(())
    }
}
