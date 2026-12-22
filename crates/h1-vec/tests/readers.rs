use h1_vec::{Filter, Options, Ref, Row, Store};
use std::borrow::Cow;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const DIM: usize = 64;
const KEYS: u64 = 100;
const ROUNDS: u64 = 200;

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn temp_dir(name: &str) -> TempDir {
    let dir =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("h1vec-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    TempDir(dir)
}

fn vector(key: u64) -> Vec<f32> {
    (0..DIM as u64)
        .map(|j| ((key * 31 + j * 17) % 101) as f32 / 50.0 - 1.0)
        .collect()
}

fn rows<'a>(round: u64, vectors: &'a [Vec<f32>]) -> Vec<Row<'a>> {
    (0..KEYS)
        .map(|key| Row {
            key,
            hash: round,
            at: Ref::default(),
            time: round as u32,
            tags: [round as u16, 0, 0, 0],
            vector: Cow::Borrowed(&vectors[key as usize]),
        })
        .collect()
}

fn check(pairs: &[(u64, u64)], last: &mut u64, what: &str) -> u64 {
    assert_eq!(pairs.len(), KEYS as usize, "{what}: row count");
    let round = pairs[0].1;
    assert!(
        pairs.iter().all(|&(_, r)| r == round),
        "{what}: mixed rounds {pairs:?}"
    );
    let mut seen = [false; KEYS as usize];
    for &(key, _) in pairs {
        assert!(key < KEYS && !seen[key as usize], "{what}: bad key {key}");
        seen[key as usize] = true;
    }
    assert!(round >= *last, "{what}: round {round} after {last}");
    *last = round;
    round
}

#[test]
fn readers_see_one_round_at_a_time() {
    let dir = temp_dir("readers");
    let vectors: Vec<Vec<f32>> = (0..KEYS).map(vector).collect();
    let mut options = Options::new(DIM);
    options.group_rows = 100;
    options.group_wait = Duration::from_secs(60);
    let store = Arc::new(Store::open(&dir.0, options).unwrap());
    store.put(&rows(0, &vectors)).unwrap();
    store.flush().unwrap();
    let done = Arc::new(AtomicBool::new(false));
    let (searches, iters) = std::thread::scope(|scope| {
        let writer_store = Arc::clone(&store);
        let writer_done = Arc::clone(&done);
        let writer_vectors = &vectors;
        let writer = scope.spawn(move || {
            for round in 1..=ROUNDS {
                writer_store.put(&rows(round, writer_vectors)).unwrap();
                std::thread::sleep(Duration::from_millis(1));
            }
            writer_done.store(true, Ordering::Release);
        });
        let reader_store = Arc::clone(&store);
        let reader_done = Arc::clone(&done);
        let reader = scope.spawn(move || {
            let query = vec![1.0; DIM];
            let filter = Filter::default();
            let mut last = 0;
            let mut searches = 0u64;
            let mut iters = 0u64;
            while !reader_done.load(Ordering::Acquire) {
                let hits = reader_store.search(&query, &filter, 100).unwrap();
                let pairs: Vec<(u64, u64)> = hits
                    .iter()
                    .map(|hit| (hit.key, hit.tags[0] as u64))
                    .collect();
                check(&pairs, &mut last, "search");
                searches += 1;
                let pairs: Vec<(u64, u64)> = reader_store
                    .iter()
                    .map(|row| {
                        let row = row.unwrap();
                        assert_eq!(row.tags[0] as u64, row.hash, "iter: tag/hash");
                        (row.key, row.hash)
                    })
                    .collect();
                check(&pairs, &mut last, "iter");
                iters += 1;
                std::thread::yield_now();
            }
            (searches, iters)
        });
        writer.join().unwrap();
        reader.join().unwrap()
    });
    assert!(searches > 0 && iters > 0, "reader never ran");
    store.flush().unwrap();
    let mut last = 0;
    let hits = store
        .search(&vec![1.0; DIM], &Filter::default(), 100)
        .unwrap();
    let pairs: Vec<(u64, u64)> = hits
        .iter()
        .map(|hit| (hit.key, hit.tags[0] as u64))
        .collect();
    assert_eq!(check(&pairs, &mut last, "final search"), ROUNDS);
    let pairs: Vec<(u64, u64)> = store
        .iter()
        .map(|row| {
            let row = row.unwrap();
            (row.key, row.hash)
        })
        .collect();
    assert_eq!(check(&pairs, &mut last, "final iter"), ROUNDS);
    assert_eq!(store.stats().rows, KEYS);
    eprintln!("readers: {searches} searches, {iters} iters over {ROUNDS} rounds");
    drop(store);
}
