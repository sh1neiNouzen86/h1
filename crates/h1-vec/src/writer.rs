//! The writer thread: groups puts into frames, appends and syncs them, then publishes.

use crate::frame::{self, Damage, HeadRow, Load, RowHead, TagHead};
use crate::search::{self, NoTails, Segment, Snapshot, Tails};
use crate::state::State;
use crate::store::{self, Opened};
use crate::{Error, Options, Ref, Stats, Written};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

pub(crate) struct Pending {
    pub row: HeadRow,
    pub extra: Vec<u8>,
}

pub(crate) enum Op {
    Put(Pending),
    Tags(TagHead),
    Delete(u64),
}

pub(crate) enum Msg {
    Put(Vec<Pending>, SyncSender<Result<u64, Error>>),
    Tags(u64, [u16; 4], SyncSender<Result<u64, Error>>),
    Delete(Vec<u64>, SyncSender<Result<u64, Error>>),
    Flush(SyncSender<Result<Written, Error>>),
    Verify(SyncSender<Result<(), Damage>>),
}

pub(crate) struct Shared {
    pub snapshot: Mutex<Arc<Snapshot>>,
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
    ram + state.index.capacity() as u64 * 4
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
    pending: Vec<Op>,
    hashes: HashMap<u64, Option<u64>>,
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
                Msg::Tags(key, tags, reply) => drop(reply.send(self.set_tags(key, tags))),
                Msg::Delete(keys, reply) => drop(reply.send(self.delete(keys))),
                Msg::Flush(reply) => drop(reply.send(self.flush())),
                Msg::Verify(reply) => drop(reply.send(self.verify())),
            }
        }
    }

    fn push_op(&mut self, op: Op) -> Result<(), Error> {
        if self.pending.is_empty() {
            self.deadline = Some(Instant::now() + self.o.group_wait);
        }
        self.pending.push(op);
        if self.pending.len() >= self.o.group_rows {
            self.commit()?;
        }
        Ok(())
    }

    fn put(&mut self, rows: Vec<Pending>) -> Result<u64, Error> {
        if self.dead {
            return Err(Error::Closed);
        }
        let mut count = 0;
        for p in rows {
            let seen = match self.hashes.get(&p.row.key) {
                Some(seen) => *seen,
                None => self.opened.state.hash_of(p.row.key),
            };
            if seen == Some(p.row.hash) {
                continue;
            }
            self.hashes.insert(p.row.key, Some(p.row.hash));
            count += 1;
            self.push_op(Op::Put(p))?;
        }
        Ok(count)
    }

    fn set_tags(&mut self, key: u64, tags: [u16; 4]) -> Result<u64, Error> {
        if self.dead {
            return Err(Error::Closed);
        }
        let live = match self.hashes.get(&key) {
            Some(seen) => *seen,
            None => self.opened.state.hash_of(key),
        };
        let Some(hash) = live else {
            return Ok(0);
        };
        self.hashes.entry(key).or_insert(Some(hash));
        self.push_op(Op::Tags(TagHead { key, tags }))?;
        Ok(1)
    }

    fn delete(&mut self, keys: Vec<u64>) -> Result<u64, Error> {
        if self.dead {
            return Err(Error::Closed);
        }
        let mut count = 0;
        for key in keys {
            let live = match self.hashes.get(&key) {
                Some(seen) => *seen,
                None => self.opened.state.hash_of(key),
            };
            if live.is_none() {
                continue;
            }
            self.hashes.insert(key, None);
            count += 1;
            self.push_op(Op::Delete(key))?;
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
        let result = match self.try_commit() {
            Ok(()) => self.compact(),
            Err(e) => Err(e),
        };
        if let Err(e) = result {
            self.dead = true;
            self.pending.clear();
            self.hashes.clear();
            self.deadline = None;
            return Err(Error::Io(e));
        }
        Ok(())
    }

    fn publish(&mut self) {
        let snapshot = Arc::new(self.opened.state.snapshot());
        *self.shared.snapshot.lock().unwrap() = snapshot;
        let bw = self.opened.disk.bytes_written();
        *self.shared.stats.lock().unwrap() = stats(
            &self.opened.state,
            self.opened.codec.d,
            self.disk_bytes,
            bw,
            self.rows_written,
        );
    }

    fn roll_active(&mut self) -> std::io::Result<()> {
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
        self.publish();
        Ok(())
    }

    fn compact(&mut self) -> std::io::Result<()> {
        for _ in 0..8 {
            let slot = match self
                .opened
                .state
                .due(self.opened.active.seg, self.o.dead_limit)
            {
                Some(slot) => slot,
                None => {
                    if self.opened.state.due(usize::MAX, self.o.dead_limit)
                        == Some(self.opened.active.seg)
                        && self.opened.active.len >= self.o.file_bytes / 64
                    {
                        self.roll_active()?;
                        continue;
                    }
                    break;
                }
            };
            self.compact_slot(slot)?;
        }
        Ok(())
    }

    fn compact_slot(&mut self, slot: usize) -> std::io::Result<()> {
        let (d, dim, bits) = (
            self.opened.codec.d,
            self.opened.codec.dim,
            self.opened.codec.bits,
        );
        let x = bits.extra_len(d);
        let seg = Arc::clone(&self.opened.state.segments[slot]);
        let (number, generation) = (seg.number, seg.generation);
        let path = self.dir.join(frame::segment_name(number, generation));
        let loaded = match frame::load(&path, false, dim, bits)? {
            Load::Loaded(l) => l,
            Load::Mismatch(what) => {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, what));
            }
        };
        let old_len = std::fs::metadata(&path).map_or(0, |m| m.len());
        let older_keys: HashSet<u64> = self
            .opened
            .state
            .chunks
            .iter()
            .filter(|(chunk, _)| self.opened.state.segments[chunk.seg].number < number)
            .flat_map(|(chunk, _)| chunk.keys.iter().copied())
            .collect();
        let (tags, deletes) = crate::compact::survivors(&loaded.frames, &older_keys);
        let mut rows: Vec<(HeadRow, Vec<u8>)> = Vec::new();
        for (chunk, live) in &self.opened.state.chunks {
            if chunk.seg != slot {
                continue;
            }
            for ri in 0..chunk.keys.len() {
                if ((live.alive[ri / 64] >> (ri % 64)) & 1) == 0 {
                    continue;
                }
                let mut extra = vec![0u8; x];
                if x > 0 {
                    seg.tails
                        .read(search::extra_offset(chunk, ri, x), &mut extra)?;
                }
                let start = ri * search::stride(d);
                rows.push((
                    HeadRow {
                        key: chunk.keys[ri],
                        hash: chunk.hashes[ri],
                        at: chunk.at[ri],
                        time: chunk.time[ri],
                        tags: live.tags[ri],
                        f1: chunk.f1[ri],
                        e1: chunk.e1[ri],
                        f5: chunk.f5[ri],
                        cx: chunk.cx[ri],
                        bits: chunk.bits[start..start + d / 64].to_vec(),
                    },
                    extra,
                ));
            }
        }
        if rows.is_empty() && tags.is_empty() && deletes.is_empty() {
            let empty: Vec<(HeadRow, u64)> = Vec::new();
            self.opened.state.replace_segment(
                slot,
                Segment {
                    centroid: seg.centroid.clone(),
                    tails: Arc::new(NoTails) as Arc<dyn Tails>,
                    number,
                    generation,
                },
                &empty,
                d,
                x,
            );
            self.publish();
            self.opened.disk.remove(&path)?;
            self.opened.disk.sync_dir(&self.dir)?;
            self.disk_bytes = self.disk_bytes.saturating_sub(old_len);
            self.publish();
            return Ok(());
        }
        let Some(old_header) = loaded.header else {
            return Err(std::io::ErrorKind::InvalidData.into());
        };
        let mut header_centroid = old_header.centroid.clone();
        let mut segment_centroid = seg.centroid.clone();
        if !rows.is_empty() && header_centroid.iter().all(|v| *v == 0.0) {
            let decoded: Vec<Vec<f32>> = rows
                .iter()
                .map(|(head, extra)| {
                    self.opened
                        .codec
                        .decode(&head.bits, extra, head.f5, &seg.centroid)
                })
                .collect();
            let mut sums = vec![0.0f64; dim];
            for vector in &decoded {
                for (sum, value) in sums.iter_mut().zip(vector) {
                    *sum += f64::from(*value);
                }
            }
            let count = decoded.len() as f64;
            let mean: Vec<f32> = sums.into_iter().map(|sum| (sum / count) as f32).collect();
            let new_centroid = self.opened.codec.centroid(mean);
            for ((head, extra), vector) in rows.iter_mut().zip(&decoded) {
                let code = self.opened.codec.encode(vector, &new_centroid);
                head.bits = code.bits;
                *extra = code.extra;
                head.f1 = code.f1;
                head.e1 = code.e1;
                head.f5 = code.f5;
                head.cx = code.cx;
            }
            header_centroid = new_centroid.c.clone();
            segment_centroid = new_centroid;
        }
        let header = frame::Header {
            dim: old_header.dim,
            bits: old_header.bits,
            seed: old_header.seed,
            number,
            generation: generation + 1,
            replaces: vec![(number, generation)],
            centroid: header_centroid,
            len: frame::header_len(dim, 1),
        };
        let (bytes, offsets) =
            crate::compact::build_file(&header, &tags, &deletes, &rows, self.opened.commit, d);
        let tmp = self.dir.join("compact.tmp");
        let _ = self.opened.disk.remove(&tmp);
        let file = self.opened.disk.create_new(&tmp)?;
        self.opened.disk.append(&file, &bytes)?;
        self.opened.disk.sync_data(&file)?;
        drop(file);
        let new_path = self.dir.join(frame::segment_name(number, generation + 1));
        self.opened.disk.rename(&tmp, &new_path)?;
        self.opened.disk.sync_dir(&self.dir)?;
        let tails = Arc::new(store::FileTails(std::fs::File::open(&new_path)?)) as Arc<dyn Tails>;
        let heads: Vec<(HeadRow, u64)> = rows
            .into_iter()
            .zip(offsets)
            .map(|((head, _extra), offset)| (head, offset))
            .collect();
        self.opened.state.replace_segment(
            slot,
            Segment {
                centroid: segment_centroid,
                tails,
                number,
                generation: generation + 1,
            },
            &heads,
            d,
            x,
        );
        self.disk_bytes += bytes.len() as u64;
        self.publish();
        self.opened.disk.remove(&path)?;
        self.opened.disk.sync_dir(&self.dir)?;
        self.disk_bytes = self.disk_bytes.saturating_sub(old_len);
        self.publish();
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
        let x = bits.extra_len(d);
        let commit = self.opened.commit + 1;
        let mut buf = Vec::new();
        let mut offsets: Vec<Option<u64>> = vec![None; self.pending.len()];
        let mut i = 0;
        while i < self.pending.len() {
            let mut j = i + 1;
            while j < self.pending.len()
                && std::mem::discriminant(&self.pending[j])
                    == std::mem::discriminant(&self.pending[i])
            {
                j += 1;
            }
            let last = j == self.pending.len();
            match &self.pending[i] {
                Op::Put(_) => {
                    let heads: Vec<RowHead<'_>> = self.pending[i..j]
                        .iter()
                        .map(|op| match op {
                            Op::Put(p) => RowHead {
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
                            },
                            _ => unreachable!(),
                        })
                        .collect();
                    let base = self.opened.active.len
                        + buf.len() as u64
                        + 64
                        + ((j - i) * (56 + d / 8)) as u64;
                    for (k, slot) in offsets[i..j].iter_mut().enumerate() {
                        *slot = Some(base + (k * x) as u64);
                    }
                    frame::encode_rows(&mut buf, &heads, d, bits, commit, last);
                }
                Op::Tags(_) => {
                    let entries: Vec<TagHead> = self.pending[i..j]
                        .iter()
                        .map(|op| match op {
                            Op::Tags(e) => *e,
                            _ => unreachable!(),
                        })
                        .collect();
                    frame::encode_tags(&mut buf, &entries, commit, last);
                }
                Op::Delete(_) => {
                    let keys: Vec<u64> = self.pending[i..j]
                        .iter()
                        .map(|op| match op {
                            Op::Delete(key) => *key,
                            _ => unreachable!(),
                        })
                        .collect();
                    frame::encode_delete(&mut buf, &keys, commit, last);
                }
            }
            i = j;
        }
        self.opened.disk.append(&self.opened.active.file, &buf)?;
        self.opened.disk.sync_data(&self.opened.active.file)?;
        let seg = self.opened.active.seg;
        let mut puts = 0u64;
        for (op, offset) in self.pending.drain(..).zip(offsets) {
            match op {
                Op::Put(p) => {
                    puts += 1;
                    self.opened
                        .state
                        .add_row(seg, &p.row, offset.unwrap_or(0), d, x);
                }
                Op::Tags(e) => {
                    self.opened.state.set_tags(e.key, e.tags);
                }
                Op::Delete(key) => {
                    self.opened.state.delete(key);
                }
            }
        }
        self.opened.commit += 1;
        self.opened.active.len += buf.len() as u64;
        self.disk_bytes += buf.len() as u64;
        self.rows_written += puts;
        self.flush_rows += puts;
        self.hashes.clear();
        self.deadline = None;
        let snapshot = Arc::new(self.opened.state.snapshot());
        *self.shared.snapshot.lock().unwrap() = snapshot;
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
