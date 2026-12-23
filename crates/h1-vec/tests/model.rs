use h1_vec::{Filter, Options, Ref, Row, Store};
use std::borrow::Cow;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

const DIM: usize = 64;
const KEYS: u64 = 600;
const OPS: usize = 10_000;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

#[derive(Clone, Copy)]
struct Entry {
    hash: u64,
    at: Ref,
    time: u32,
    tags: [u16; 4],
    seed: u64,
}

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn options() -> Options {
    let mut options = Options::new(DIM);
    options.file_bytes = 32 * 1024;
    options.group_rows = 32;
    options
}

fn vector(seed: u64) -> Vec<f32> {
    let mut rng = Rng(seed | 1);
    (0..DIM)
        .map(|_| (rng.next() >> 40) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0)
        .collect()
}

fn tags(rng: &mut Rng) -> [u16; 4] {
    std::array::from_fn(|_| rng.next() as u16)
}

fn entry(rng: &mut Rng, hash: u64) -> Entry {
    Entry {
        hash,
        at: Ref {
            blob: rng.below(1000) as u32,
            offset: rng.next() as u32,
            len: rng.below(1_000_000) as u32,
        },
        time: rng.next() as u32,
        tags: tags(rng),
        seed: rng.next(),
    }
}

fn put(store: &Store, key: u64, e: &Entry) -> u64 {
    let v = vector(e.seed);
    store
        .put(&[Row {
            key,
            hash: e.hash,
            at: e.at,
            time: e.time,
            tags: e.tags,
            vector: Cow::Borrowed(&v),
        }])
        .unwrap()
        .rows
}

fn check(store: &Store, map: &HashMap<u64, Entry>, op: usize) {
    for key in 0..KEYS {
        match (store.get(key).unwrap(), map.get(&key)) {
            (Some(row), Some(e)) => {
                assert_eq!(row.key, key, "op {op} key {key}");
                assert_eq!(row.hash, e.hash, "op {op} key {key} hash");
                assert_eq!(row.at, e.at, "op {op} key {key} at");
                assert_eq!(row.time, e.time, "op {op} key {key} time");
                assert_eq!(row.tags, e.tags, "op {op} key {key} tags");
                assert_eq!(row.vector.len(), DIM, "op {op} key {key} vector len");
            }
            (None, None) => {}
            (got, want) => panic!(
                "op {op} key {key}: get is_some={} model is_some={}",
                got.is_some(),
                want.is_some()
            ),
        }
    }
    assert_eq!(store.stats().rows, map.len() as u64, "op {op} stats rows");
    for s in 0..20u64 {
        let q = vector(0x5EED_0000 + s);
        let hits = store.search(&q, &Filter::default(), 25).unwrap();
        assert!(hits.len() <= 25, "op {op} search returned too many hits");
        for hit in hits {
            let e = map
                .get(&hit.key)
                .unwrap_or_else(|| panic!("op {op} search returned dead key {}", hit.key));
            assert_eq!(hit.at, e.at, "op {op} hit {} at", hit.key);
            assert_eq!(hit.time, e.time, "op {op} hit {} time", hit.key);
            assert_eq!(hit.tags, e.tags, "op {op} hit {} tags", hit.key);
        }
    }
    store
        .verify()
        .unwrap_or_else(|d| panic!("op {op} verify: {d:?}"));
}

#[test]
fn model_matches_hashmap_over_random_ops() {
    let dir = TempDir(
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("h1vec-model-{}", std::process::id())),
    );
    let _ = fs::remove_dir_all(&dir.0);
    fs::create_dir_all(&dir.0).unwrap();
    let path = dir.0.clone();

    let mut rng = Rng(0x1234_5678_9ABC_DEF1);
    let mut map: HashMap<u64, Entry> = HashMap::new();
    let mut store = Store::open(&dir.0, options()).unwrap();

    for op in 0..OPS {
        let roll = rng.below(100);
        let key = rng.below(KEYS);
        match roll {
            // Put a new key or replace a live one with a new hash/vector.
            0..=49 | 95..=99 => {
                let mut hash = rng.next() | 1;
                if map.get(&key).is_some_and(|e| e.hash == hash) {
                    hash ^= 0x9E37_79B9_7F4A_7C15;
                }
                let e = entry(&mut rng, hash);
                assert_eq!(put(&store, key, &e), 1, "op {op} put key {key}");
                map.insert(key, e);
            }
            // Put with the live hash: nothing is written, model unchanged.
            50..=59 => {
                if let Some(old) = map.get(&key).copied() {
                    let e = entry(&mut rng, old.hash);
                    assert_eq!(put(&store, key, &e), 0, "op {op} same-hash put key {key}");
                } else {
                    let hash = rng.next() | 1;
                    let e = entry(&mut rng, hash);
                    assert_eq!(put(&store, key, &e), 1, "op {op} put key {key}");
                    map.insert(key, e);
                }
            }
            60..=74 => {
                let expected = u64::from(map.remove(&key).is_some());
                assert_eq!(
                    store.delete(&[key]).unwrap().rows,
                    expected,
                    "op {op} delete key {key}"
                );
            }
            75..=89 => {
                let new_tags = tags(&mut rng);
                let expected = u64::from(map.contains_key(&key));
                assert_eq!(
                    store.set_tags(key, new_tags).unwrap().rows,
                    expected,
                    "op {op} set_tags key {key}"
                );
                if let Some(e) = map.get_mut(&key) {
                    e.tags = new_tags;
                }
            }
            _ => {
                store.flush().unwrap();
            }
        }

        if (op + 1) % 500 == 0 {
            store.flush().unwrap();
            check(&store, &map, op);
            drop(store);
            store = Store::open(&dir.0, options()).unwrap();
            check(&store, &map, op);
        }
    }

    store.flush().unwrap();
    check(&store, &map, OPS);
    drop(store);
    let store = Store::open(&dir.0, options()).unwrap();
    check(&store, &map, OPS);
    drop(store);
    // The run must have compacted, or deleted keys were never put to the test.
    let rewritten = fs::read_dir(&dir.0).unwrap().any(|f| {
        let name = f.unwrap().file_name().to_string_lossy().into_owned();
        name.ends_with(".h1v") && !name.contains(".g0.")
    });
    assert!(rewritten, "no file was compacted");
    drop(dir);
    assert!(!path.exists(), "test folder was not removed");
}
