//! The rows in memory, built by recovery from the files and by the writer as it commits.

use crate::frame::HeadRow;
use crate::keys::KeyIndex;
use crate::search::{CHUNK, Chunk, Live, Segment, Snapshot, extra_offset, key_at, place, stride};
use std::sync::Arc;

fn exact<T>(v: &mut Vec<T>, capacity: usize) {
    if v.capacity() < capacity {
        v.reserve_exact(capacity - v.len());
    }
}

fn push_row(
    chunk: &mut Chunk,
    live: &mut Live,
    row: &HeadRow,
    offset: u64,
    d: usize,
    extra_len: usize,
) -> usize {
    exact(&mut chunk.bits, CHUNK * stride(d));
    exact(&mut chunk.keys, CHUNK);
    exact(&mut chunk.hashes, CHUNK);
    exact(&mut chunk.at, CHUNK);
    exact(&mut chunk.time, CHUNK);
    exact(&mut chunk.f1, CHUNK);
    exact(&mut chunk.e1, CHUNK);
    exact(&mut chunk.f5, CHUNK);
    exact(&mut chunk.cx, CHUNK);
    exact(&mut live.tags, CHUNK);
    let ri = chunk.keys.len();
    if extra_len > 0 && (chunk.runs.is_empty() || extra_offset(chunk, ri, extra_len) != offset) {
        chunk.runs.push((ri as u32, offset));
    }
    chunk.keys.push(row.key);
    chunk.hashes.push(row.hash);
    chunk.at.push(row.at);
    chunk.time.push(row.time);
    chunk.f1.push(row.f1);
    chunk.e1.push(row.e1);
    chunk.f5.push(row.f5);
    chunk.cx.push(row.cx);
    chunk.bits.extend_from_slice(&row.bits);
    chunk.bits.resize((ri + 1) * stride(d), 0);
    live.alive[ri / 64] |= 1u64 << (ri % 64);
    live.tags.push(row.tags);
    ri
}

#[derive(Default)]
pub(crate) struct State {
    pub chunks: Vec<(Arc<Chunk>, Arc<Live>)>,
    pub segments: Vec<Arc<Segment>>,
    pub index: Arc<KeyIndex>,
    pub live: u64,
    pub dead: u64,
}

impl State {
    pub(crate) fn add_segment(&mut self, segment: Segment) -> usize {
        self.segments.push(Arc::new(segment));
        self.segments.len() - 1
    }

    pub(crate) fn add_row(
        &mut self,
        seg: usize,
        row: &HeadRow,
        offset: u64,
        d: usize,
        extra_len: usize,
    ) -> (usize, usize) {
        self.delete(row.key);
        let fresh = match self.chunks.last() {
            None => true,
            Some((chunk, _)) => chunk.keys.len() >= CHUNK || chunk.seg != seg,
        };
        if fresh {
            let chunk = Chunk {
                seg,
                bits: Vec::new(),
                keys: Vec::new(),
                hashes: Vec::new(),
                at: Vec::new(),
                time: Vec::new(),
                f1: Vec::new(),
                e1: Vec::new(),
                f5: Vec::new(),
                cx: Vec::new(),
                runs: Vec::new(),
            };
            let live = Live {
                alive: [0; 16],
                tags: Vec::new(),
            };
            self.chunks.push((Arc::new(chunk), Arc::new(live)));
        }
        let ci = self.chunks.len() - 1;
        let (chunk_arc, live_arc) = &mut self.chunks[ci];
        let chunk = Arc::make_mut(chunk_arc);
        let live = Arc::make_mut(live_arc);
        let ri = push_row(chunk, live, row, offset, d, extra_len);
        let chunks = &self.chunks;
        Arc::make_mut(&mut self.index).insert(row.key, (ci * CHUNK + ri) as u32, key_at(chunks));
        self.live += 1;
        (ci, ri)
    }

    pub(crate) fn set_tags(&mut self, key: u64, tags: [u16; 4]) -> bool {
        let Some(id) = self.index.get(key, key_at(&self.chunks)) else {
            return false;
        };
        let (ci, ri) = place(id);
        let live = Arc::make_mut(&mut self.chunks[ci].1);
        match live.tags.get_mut(ri) {
            Some(slot) => {
                *slot = tags;
                true
            }
            None => false,
        }
    }

    pub(crate) fn delete(&mut self, key: u64) -> bool {
        let chunks = &self.chunks;
        let Some(id) = Arc::make_mut(&mut self.index).remove(key, key_at(chunks)) else {
            return false;
        };
        let (ci, ri) = place(id);
        let live = Arc::make_mut(&mut self.chunks[ci].1);
        live.alive[ri / 64] &= !(1u64 << (ri % 64));
        self.live -= 1;
        self.dead += 1;
        true
    }

    pub(crate) fn hash_of(&self, key: u64) -> Option<u64> {
        let id = self.index.get(key, key_at(&self.chunks))?;
        let (ci, ri) = place(id);
        self.chunks[ci].0.hashes.get(ri).copied()
    }

    pub(crate) fn due(&self, active_seg: usize, dead_limit: f32) -> Option<usize> {
        let slots = self.segments.len().max(
            self.chunks
                .iter()
                .map(|(chunk, _)| chunk.seg + 1)
                .max()
                .unwrap_or(0),
        );
        let mut rows = vec![0usize; slots];
        let mut alive = vec![0usize; slots];
        for (chunk, live) in &self.chunks {
            rows[chunk.seg] += chunk.keys.len();
            alive[chunk.seg] += live
                .alive
                .iter()
                .map(|word| word.count_ones() as usize)
                .sum::<usize>();
        }
        let mut best: Option<(usize, usize)> = None;
        for (slot, (&row_count, &alive_count)) in rows.iter().zip(&alive).enumerate() {
            if slot == active_seg || row_count == 0 {
                continue;
            }
            let dead = row_count.saturating_sub(alive_count);
            if dead as f32 / (row_count as f32) < dead_limit {
                continue;
            }
            if best.is_none_or(|(_, best_dead)| dead > best_dead) {
                best = Some((slot, dead));
            }
        }
        best.map(|(slot, _)| slot)
    }

    pub(crate) fn replace_segment(
        &mut self,
        slot: usize,
        segment: Segment,
        rows: &[(HeadRow, u64)],
        d: usize,
        extra_len: usize,
    ) {
        self.segments[slot] = Arc::new(segment);
        let mut fresh = Vec::new();
        for group in rows.chunks(CHUNK) {
            let mut chunk = Chunk {
                seg: slot,
                bits: Vec::new(),
                keys: Vec::new(),
                hashes: Vec::new(),
                at: Vec::new(),
                time: Vec::new(),
                f1: Vec::new(),
                e1: Vec::new(),
                f5: Vec::new(),
                cx: Vec::new(),
                runs: Vec::new(),
            };
            let mut live = Live {
                alive: [0; 16],
                tags: Vec::new(),
            };
            for (row, offset) in group {
                push_row(&mut chunk, &mut live, row, *offset, d, extra_len);
            }
            fresh.push((Arc::new(chunk), Arc::new(live)));
        }
        let at = self
            .chunks
            .iter()
            .position(|(chunk, _)| chunk.seg == slot)
            .unwrap_or(self.chunks.len());
        self.chunks.retain(|(chunk, _)| chunk.seg != slot);
        self.chunks.splice(at..at, fresh);
        Arc::make_mut(&mut self.index).clear();
        self.live = 0;
        self.dead = 0;
        let chunks = &self.chunks;
        for (ci, (chunk, live)) in chunks.iter().enumerate() {
            for (ri, &key) in chunk.keys.iter().enumerate() {
                if live.alive[ri / 64] >> (ri % 64) & 1 == 1 {
                    Arc::make_mut(&mut self.index).insert(
                        key,
                        (ci * CHUNK + ri) as u32,
                        key_at(chunks),
                    );
                    self.live += 1;
                } else {
                    self.dead += 1;
                }
            }
        }
    }

    pub(crate) fn snapshot(&self) -> Snapshot {
        Snapshot {
            chunks: self.chunks.clone(),
            segments: self.segments.clone(),
            index: Arc::clone(&self.index),
        }
    }
}
