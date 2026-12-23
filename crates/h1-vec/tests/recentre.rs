use std::borrow::Cow;
use std::path::PathBuf;

use h1_vec::{Filter, Options, Ref, Row, Store};

const DIM: usize = 64;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn signed(&mut self) -> f32 {
        (self.next() % 20_001) as f32 / 10_000.0 - 1.0
    }
}

fn options() -> Options {
    let mut options = Options::new(64);
    options.file_bytes = 16 * 1024;
    options.group_rows = 32;
    options
}

fn put_one(store: &mut Store, key: u64, vector: &[f32]) {
    let row = Row {
        key,
        hash: key.wrapping_mul(0x9e37_79b9_7f4a_7c15),
        at: Ref::default(),
        time: 0,
        tags: [0; 4],
        vector: Cow::Borrowed(vector),
    };
    store.put(&[row]).unwrap();
}

fn check(store: &mut Store, vectors: &[Vec<f32>]) {
    assert!(
        store.stats().dead < 1000,
        "dead rows were not compacted away: {}",
        store.stats().dead
    );
    let live: Vec<u64> = (1..=2000)
        .filter(|key| key % 2 == 1)
        .chain(2001..=2200)
        .collect();
    for &key in &live {
        assert!(store.get(key).unwrap().is_some(), "live key {key} missing");
    }
    for key in (2..=2000).step_by(2) {
        assert!(
            store.get(key).unwrap().is_none(),
            "deleted key {key} present"
        );
    }
    let sampled: Vec<u64> = live.iter().step_by(6).copied().collect();
    assert_eq!(sampled.len(), 200);
    let mut found = 0usize;
    for key in sampled {
        let hits = store
            .search(&vectors[(key - 1) as usize], &Filter::default(), 10)
            .unwrap();
        if hits.iter().any(|hit| hit.key == key) {
            found += 1;
        }
    }
    assert!(found >= 190, "self-search found only {found}/200 in top 10");
    store.verify().unwrap();
}

#[test]
fn compaction_recentres_clustered_rows() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("recentre");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let mut rng = Rng(0x853c_49e6_748f_ea9b);
    let vectors: Vec<Vec<f32>> = (0..2200)
        .map(|_| (0..DIM).map(|_| 1.0 + 0.45 * rng.signed()).collect())
        .collect();

    let mut store = Store::open(&dir, options()).unwrap();
    for (index, vector) in vectors.iter().take(2000).enumerate() {
        put_one(&mut store, index as u64 + 1, vector);
    }
    store.flush().unwrap();
    let deleted: Vec<u64> = (2..=2000).step_by(2).collect();
    store.delete(&deleted).unwrap();
    for (index, vector) in vectors.iter().skip(2000).enumerate() {
        put_one(&mut store, 2001 + index as u64, vector);
    }
    store.flush().unwrap();
    check(&mut store, &vectors);
    drop(store);

    let mut store = Store::open(&dir, options()).unwrap();
    check(&mut store, &vectors);
    drop(store);
    std::fs::remove_dir_all(&dir).unwrap();
}
