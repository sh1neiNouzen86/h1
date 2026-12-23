use crate::codec::{Centroid, Codec, Query};
use crate::kernels;
use crate::keys::KeyIndex;
use crate::{Error, Filter, Hit, Ref};
use std::cmp::{Ordering, Reverse};
use std::collections::BinaryHeap;
use std::sync::Arc;

pub(crate) const CHUNK: usize = 1024;

pub(crate) trait Tails: Send + Sync {
    fn read(&self, offset: u64, out: &mut [u8]) -> std::io::Result<()>;
}

#[derive(Clone)]
pub(crate) struct Chunk {
    pub seg: usize,
    pub bits: Vec<u64>,
    pub keys: Vec<u64>,
    pub hashes: Vec<u64>,
    pub at: Vec<Ref>,
    pub time: Vec<u32>,
    pub f1: Vec<f32>,
    pub e1: Vec<f32>,
    pub f5: Vec<f32>,
    pub cx: Vec<f32>,
    pub runs: Vec<(u32, u64)>,
}

#[derive(Clone)]
pub(crate) struct Live {
    pub alive: [u64; 16],
    pub tags: Vec<[u16; 4]>,
}

pub(crate) struct Segment {
    pub(crate) number: u32,
    pub(crate) generation: u32,
    pub centroid: Centroid,
    pub tails: Arc<dyn Tails>,
}

pub(crate) type Chunks = [(Arc<Chunk>, Arc<Live>)];

/// A key index id is chunk * CHUNK + row.
pub(crate) fn place(id: u32) -> (usize, usize) {
    (id as usize / CHUNK, id as usize % CHUNK)
}

pub(crate) fn key_at(chunks: &Chunks) -> impl Fn(u32) -> u64 + '_ {
    |id| {
        let (ci, ri) = place(id);
        chunks[ci].0.keys[ri]
    }
}

#[derive(Clone)]
pub(crate) struct Snapshot {
    pub chunks: Vec<(Arc<Chunk>, Arc<Live>)>,
    pub segments: Vec<Arc<Segment>>,
    pub index: Arc<KeyIndex>,
}

pub(crate) fn stride(d: usize) -> usize {
    (d / 64).div_ceil(4) * 4
}

pub(crate) fn extra_offset(chunk: &Chunk, row: usize, extra_len: usize) -> u64 {
    let idx = chunk
        .runs
        .partition_point(|&(first, _)| (first as usize) <= row);
    if idx == 0 {
        return 0;
    }
    let (first, offset) = chunk.runs[idx - 1];
    offset + (row - first as usize) as u64 * extra_len as u64
}

#[derive(Clone, Copy)]
struct Cand {
    first: f32,
    err: f32,
    key: u64,
    chunk: usize,
    row: usize,
    seg: usize,
    offset: u64,
}

impl PartialEq for Cand {
    fn eq(&self, other: &Self) -> bool {
        self.first.total_cmp(&other.first) == Ordering::Equal && self.key == other.key
    }
}

impl Eq for Cand {}

impl Ord for Cand {
    fn cmp(&self, other: &Self) -> Ordering {
        self.first
            .total_cmp(&other.first)
            .then_with(|| other.key.cmp(&self.key))
    }
}

impl PartialOrd for Cand {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn bitmap(chunk: &Chunk, live: &Live, filter: &Filter) -> [u64; 16] {
    let mut bm = live.alive;
    let rows = chunk.keys.len().min(CHUNK);
    if rows < CHUNK {
        let word = rows / 64;
        if !rows.is_multiple_of(64) {
            bm[word] &= (1u64 << (rows % 64)) - 1;
            for w in &mut bm[word + 1..] {
                *w = 0;
            }
        } else {
            for w in &mut bm[word..] {
                *w = 0;
            }
        }
    }
    if filter.tags.iter().all(Option::is_none) && filter.time.is_none() && filter.keys.is_none() {
        return bm;
    }
    for row in 0..rows {
        if bm[row / 64] >> (row % 64) & 1 == 0 {
            continue;
        }
        let tag_ok = filter
            .tags
            .iter()
            .zip(&live.tags[row])
            .all(|(want, got)| want.is_none_or(|want| want == *got));
        let time_ok = filter
            .time
            .is_none_or(|(lo, hi)| lo <= chunk.time[row] && chunk.time[row] <= hi);
        let key_ok = filter
            .keys
            .as_ref()
            .is_none_or(|keys| keys.contains(&chunk.keys[row]));
        if !(tag_ok && time_ok && key_ok) {
            bm[row / 64] &= !(1u64 << (row % 64));
        }
    }
    bm
}
fn scan_pool(
    codec: &Codec,
    snap: &Snapshot,
    q: &[f32],
    filter: &Filter,
    cap_pool: usize,
) -> Result<(Vec<Cand>, Vec<Query>), Error> {
    let qn = codec.normalize(q).map_err(Error::BadVector)?;
    let queries: Vec<Query> = snap
        .segments
        .iter()
        .map(|seg| codec.query(&qn, &seg.centroid))
        .collect();
    if cap_pool == 0 {
        return Ok((Vec::new(), queries));
    }
    let w = codec.d / 64;
    let stride = stride(codec.d);
    let total: usize = snap.chunks.iter().map(|(c, _)| c.keys.len()).sum();
    let mut heap: BinaryHeap<Reverse<Cand>> = BinaryHeap::with_capacity(cap_pool.min(total));
    let mut ip = vec![0u32; CHUNK];
    let mut ones = vec![0u32; CHUNK];
    for (ci, (chunk, live)) in snap.chunks.iter().enumerate() {
        let bm = bitmap(chunk, live, filter);
        if bm.iter().all(|&word| word == 0) {
            continue;
        }
        let rows = chunk.keys.len();
        let query = &queries[chunk.seg];
        kernels::scan(
            &chunk.bits,
            stride,
            &query.planes,
            w,
            &mut ip[..rows],
            &mut ones[..rows],
        );
        for (wi, &word0) in bm.iter().enumerate() {
            let mut word = word0;
            while word != 0 {
                let row = wi * 64 + word.trailing_zeros() as usize;
                word &= word - 1;
                let cand = Cand {
                    first: query.first(ip[row], ones[row], chunk.f1[row], chunk.cx[row]),
                    err: query.error(chunk.e1[row]),
                    key: chunk.keys[row],
                    chunk: ci,
                    row,
                    seg: chunk.seg,
                    offset: 0,
                };
                if heap.len() < cap_pool {
                    heap.push(Reverse(cand));
                } else if let Some(&Reverse(worst)) = heap.peek()
                    && cand > worst
                {
                    heap.pop();
                    heap.push(Reverse(cand));
                }
            }
        }
    }
    let mut pool: Vec<Cand> = heap.into_iter().map(|Reverse(c)| c).collect();
    pool.sort_unstable_by(|a, b| b.cmp(a));
    Ok((pool, queries))
}

pub(crate) fn first_pass(
    codec: &Codec,
    snap: &Snapshot,
    q: &[f32],
    n: usize,
) -> Result<Vec<u64>, Error> {
    let (pool, _) = scan_pool(codec, snap, q, &Filter::default(), n)?;
    Ok(pool.into_iter().take(n).map(|c| c.key).collect())
}

pub(crate) fn search(
    codec: &Codec,
    snap: &Snapshot,
    q: &[f32],
    filter: &Filter,
    k: usize,
) -> Result<Vec<Hit>, Error> {
    let n = 100.max(k.saturating_mul(10));
    let cap_pool = if k == 0 { 0 } else { n.saturating_mul(4) };
    let (pool, queries) = scan_pool(codec, snap, q, filter, cap_pool)?;
    if k == 0 {
        return Ok(Vec::new());
    }
    let w = codec.d / 64;
    let stride = stride(codec.d);
    let extra_len = codec.bits.extra_len(codec.d);
    let kth_first = pool.get(k - 1).map_or(f32::NEG_INFINITY, |c| c.first);
    let mut candidates: Vec<Cand> = Vec::with_capacity(pool.len().min(n));
    for (rank, mut cand) in pool.into_iter().enumerate() {
        if rank < n || cand.first + cand.err >= kth_first {
            cand.offset = extra_offset(&snap.chunks[cand.chunk].0, cand.row, extra_len);
            candidates.push(cand);
        }
    }
    candidates.sort_unstable_by(|a, b| {
        a.seg
            .cmp(&b.seg)
            .then_with(|| a.offset.cmp(&b.offset))
            .then_with(|| a.key.cmp(&b.key))
    });
    let mut hits: Vec<Hit> = Vec::with_capacity(candidates.len());
    let finish = |cand: &Cand, extra: &[u8], hits: &mut Vec<Hit>| {
        let (chunk, live) = &snap.chunks[cand.chunk];
        let words = &chunk.bits[cand.row * stride..cand.row * stride + w];
        let score = queries[cand.seg].finish(words, extra, chunk.f5[cand.row], chunk.cx[cand.row]);
        hits.push(Hit {
            key: cand.key,
            score,
            at: chunk.at[cand.row],
            time: chunk.time[cand.row],
            tags: live.tags[cand.row],
        });
    };
    if extra_len == 0 {
        for cand in &candidates {
            finish(cand, &[], &mut hits);
        }
    } else {
        let mut buf: Vec<u8> = Vec::new();
        let mut i = 0;
        while i < candidates.len() {
            let mut j = i + 1;
            while j < candidates.len()
                && candidates[j].seg == candidates[i].seg
                && candidates[j].offset == candidates[j - 1].offset + extra_len as u64
            {
                j += 1;
            }
            buf.resize((j - i) * extra_len, 0);
            snap.segments[candidates[i].seg]
                .tails
                .read(candidates[i].offset, &mut buf)?;
            for (t, cand) in candidates[i..j].iter().enumerate() {
                finish(cand, &buf[t * extra_len..(t + 1) * extra_len], &mut hits);
            }
            i = j;
        }
    }
    hits.sort_unstable_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.key.cmp(&b.key)));
    hits.truncate(k);
    Ok(hits)
}

pub(crate) struct NoTails;

impl Tails for NoTails {
    fn read(&self, _offset: u64, _buf: &mut [u8]) -> std::io::Result<()> {
        Err(std::io::ErrorKind::NotFound.into())
    }
}
