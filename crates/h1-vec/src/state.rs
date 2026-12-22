//! The rows in memory, built by recovery from the files and by the writer as it commits.

use crate::frame::HeadRow;
use crate::search::{CHUNK, Chunk, Live, Segment, Snapshot, extra_offset, stride};
use std::collections::HashMap;
use std::sync::Arc;

fn exact<T>(v: &mut Vec<T>, capacity: usize) {
    if v.capacity() < capacity {
        v.reserve_exact(capacity - v.len());
    }
}

#[derive(Default)]
pub(crate) struct State {
    pub chunks: Vec<(Arc<Chunk>, Arc<Live>)>,
    pub segments: Vec<Arc<Segment>>,
    pub index: HashMap<u64, (usize, usize)>,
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
        if extra_len > 0 && (chunk.runs.is_empty() || extra_offset(chunk, ri, extra_len) != offset)
        {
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
        self.index.insert(row.key, (ci, ri));
        self.live += 1;
        (ci, ri)
    }

    pub(crate) fn set_tags(&mut self, key: u64, tags: [u16; 4]) -> bool {
        let Some(&(ci, ri)) = self.index.get(&key) else {
            return false;
        };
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
        let Some((ci, ri)) = self.index.remove(&key) else {
            return false;
        };
        let live = Arc::make_mut(&mut self.chunks[ci].1);
        live.alive[ri / 64] &= !(1u64 << (ri % 64));
        self.live -= 1;
        self.dead += 1;
        true
    }

    pub(crate) fn hash_of(&self, key: u64) -> Option<u64> {
        let &(ci, ri) = self.index.get(&key)?;
        self.chunks[ci].0.hashes.get(ri).copied()
    }

    pub(crate) fn snapshot(&self) -> Snapshot {
        Snapshot {
            chunks: self.chunks.clone(),
            segments: self.segments.clone(),
        }
    }
}
