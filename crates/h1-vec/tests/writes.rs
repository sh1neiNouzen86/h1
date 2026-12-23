use h1_vec::{Filter, Options, Ref, Row, Store};
use std::borrow::Cow;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

const DIM: usize = 64;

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

fn options() -> Options {
    let mut options = Options::new(DIM);
    options.group_wait = Duration::from_secs(60);
    options
}

fn vector(key: u64) -> Vec<f32> {
    let mut v = vec![0.0; DIM];
    v[(key as usize) % DIM] = 1.0;
    v
}

fn row<'a>(key: u64, hash: u64, tags: [u16; 4], vector: &'a [f32]) -> Row<'a> {
    Row {
        key,
        hash,
        at: Ref::default(),
        time: 1,
        tags,
        vector: Cow::Borrowed(vector),
    }
}

fn tagged(store: &Store, tag: u16) -> Vec<u64> {
    let filter = Filter {
        tags: [Some(tag), None, None, None],
        ..Filter::default()
    };
    let mut keys: Vec<u64> = store
        .search(&vector(0), &filter, 100)
        .unwrap()
        .into_iter()
        .map(|hit| hit.key)
        .collect();
    keys.sort_unstable();
    keys
}

#[test]
fn set_tags_and_delete_persist_across_reopen() {
    let dir = temp_dir("ops-persist");
    let vectors: Vec<Vec<f32>> = (0..4).map(vector).collect();
    {
        let store = Store::open(&dir.0, options()).unwrap();
        let rows: Vec<Row> = (0..4)
            .map(|key| row(key, 10 + key, [1, 0, 0, 0], &vectors[key as usize]))
            .collect();
        assert_eq!(store.put(&rows).unwrap().rows, 4);
        store.flush().unwrap();
        assert_eq!(store.set_tags(1, [7, 8, 0, 0]).unwrap().rows, 1);
        assert_eq!(store.set_tags(99, [7, 0, 0, 0]).unwrap().rows, 0);
        assert_eq!(store.delete(&[2, 99]).unwrap().rows, 1);
        store.flush().unwrap();
        assert_eq!(store.get(1).unwrap().unwrap().tags, [7, 8, 0, 0]);
        assert!(store.get(2).unwrap().is_none());
        assert_eq!(tagged(&store, 7), vec![1]);
        assert_eq!(store.stats().rows, 3);
        store.verify().unwrap();
    }
    let store = Store::open(&dir.0, options()).unwrap();
    assert_eq!(store.get(1).unwrap().unwrap().tags, [7, 8, 0, 0]);
    assert!(store.get(2).unwrap().is_none());
    assert_eq!(tagged(&store, 7), vec![1]);
    assert_eq!(store.stats().rows, 3);
    store.verify().unwrap();
}

#[test]
fn ops_apply_in_order_within_one_commit() {
    let dir = temp_dir("ops-order");
    let vectors: Vec<Vec<f32>> = (0..3).map(vector).collect();
    let store = Store::open(&dir.0, options()).unwrap();
    // put -> set_tags in the same pending batch: tags win.
    store.put(&[row(0, 10, [1, 0, 0, 0], &vectors[0])]).unwrap();
    assert_eq!(store.set_tags(0, [5, 0, 0, 0]).unwrap().rows, 1);
    // put -> delete in the same pending batch: row is gone.
    store.put(&[row(1, 11, [1, 0, 0, 0], &vectors[1])]).unwrap();
    assert_eq!(store.delete(&[1]).unwrap().rows, 1);
    // delete of a never-seen key queues nothing; re-put after delete of a
    // committed row with the same hash is not deduped away.
    store.put(&[row(2, 12, [1, 0, 0, 0], &vectors[2])]).unwrap();
    store.flush().unwrap();
    assert_eq!(store.get(0).unwrap().unwrap().tags, [5, 0, 0, 0]);
    assert!(store.get(1).unwrap().is_none());
    assert_eq!(store.delete(&[2]).unwrap().rows, 1);
    assert_eq!(
        store
            .put(&[row(2, 12, [9, 0, 0, 0], &vectors[2])])
            .unwrap()
            .rows,
        1
    );
    store.flush().unwrap();
    assert_eq!(store.get(2).unwrap().unwrap().tags, [9, 0, 0, 0]);
    drop(store);
    let store = Store::open(&dir.0, options()).unwrap();
    assert_eq!(store.get(0).unwrap().unwrap().tags, [5, 0, 0, 0]);
    assert!(store.get(1).unwrap().is_none());
    assert_eq!(store.get(2).unwrap().unwrap().tags, [9, 0, 0, 0]);
    store.verify().unwrap();
}

#[test]
fn interleaved_runs_commit_as_one() {
    let dir = temp_dir("ops-interleaved");
    let vectors: Vec<Vec<f32>> = (0..6).map(vector).collect();
    let store = Store::open(&dir.0, options()).unwrap();
    let seed: Vec<Row> = (0..3)
        .map(|key| row(key, 10 + key, [1, 0, 0, 0], &vectors[key as usize]))
        .collect();
    store.put(&seed).unwrap();
    store.flush().unwrap();
    // put, delete, put, tags, delete, put: six frames, one commit.
    store.put(&[row(3, 13, [2, 0, 0, 0], &vectors[3])]).unwrap();
    store.delete(&[0]).unwrap();
    store.put(&[row(4, 14, [2, 0, 0, 0], &vectors[4])]).unwrap();
    store.set_tags(1, [3, 0, 0, 0]).unwrap();
    store.delete(&[2]).unwrap();
    store.put(&[row(5, 15, [2, 0, 0, 0], &vectors[5])]).unwrap();
    store.flush().unwrap();
    assert!(store.get(0).unwrap().is_none());
    assert_eq!(store.get(1).unwrap().unwrap().tags, [3, 0, 0, 0]);
    assert!(store.get(2).unwrap().is_none());
    for key in 3..6 {
        assert_eq!(store.get(key).unwrap().unwrap().hash, 10 + key);
    }
    assert_eq!(tagged(&store, 2), vec![3, 4, 5]);
    drop(store);
    let store = Store::open(&dir.0, options()).unwrap();
    assert!(store.get(0).unwrap().is_none());
    assert_eq!(store.get(1).unwrap().unwrap().tags, [3, 0, 0, 0]);
    assert!(store.get(2).unwrap().is_none());
    assert_eq!(tagged(&store, 2), vec![3, 4, 5]);
    assert_eq!(store.stats().rows, 4);
    store.verify().unwrap();
}

#[test]
fn written_bytes_are_exact_group_sizes() {
    let dir = temp_dir("bytes-exact");
    let vectors: Vec<Vec<f32>> = (0..10).map(vector).collect();
    let store = Store::open(&dir.0, options()).unwrap();
    let mut before = store.stats().bytes_written;
    let rows: Vec<Row> = (0..10)
        .map(|key| row(key, 100 + key, [1, 0, 0, 0], &vectors[key as usize]))
        .collect();
    let written = store.put(&rows).unwrap();
    // A call reports its own bytes; the 64-byte header belongs to the group.
    assert_eq!(written.bytes, 10 * 96);
    store.flush().unwrap();
    assert_eq!(store.stats().bytes_written - before, 64 + 10 * 96);
    before = store.stats().bytes_written;
    let written = store.set_tags(1, [7, 0, 0, 0]).unwrap();
    assert_eq!(written.bytes, 16);
    store.flush().unwrap();
    assert_eq!(store.stats().bytes_written - before, 64 + 16);
    before = store.stats().bytes_written;
    let written = store.delete(&[2, 3, 4]).unwrap();
    assert_eq!(written.bytes, 3 * 8);
    store.flush().unwrap();
    assert_eq!(store.stats().bytes_written - before, 64 + 3 * 8);
    before = store.stats().bytes_written;
    let written = store
        .put(&[row(1, 101, [7, 0, 0, 0], &vectors[1])])
        .unwrap();
    assert_eq!(written.bytes, 0);
    store.flush().unwrap();
    assert_eq!(store.stats().bytes_written - before, 0);
    store.verify().unwrap();
}

#[test]
fn replacement_rounds_bound_write_amplification_and_disk() {
    let dir = temp_dir("replace-rounds");
    let vectors: Vec<Vec<f32>> = (0..2000).map(vector).collect();
    let mut opts = options();
    opts.file_bytes = 32 * 1024;
    let store = Store::open(&dir.0, opts).unwrap();
    let rows: Vec<Row> = (0..2000u64)
        .map(|key| row(key, 1_000_000 + key, [1, 0, 0, 0], &vectors[key as usize]))
        .collect();
    store.put(&rows).unwrap();
    store.flush().unwrap();
    assert_eq!(store.stats().rows, 2000);
    let before = store.stats().bytes_written;
    let mut replaced = 0u64;
    for round in 0..10u64 {
        let rows: Vec<Row> = (0..2000u64)
            .filter(|key| key % 5 == round % 5)
            .map(|key| {
                row(
                    key,
                    2_000_000 + round * 2000 + key,
                    [1, 0, 0, 0],
                    &vectors[key as usize],
                )
            })
            .collect();
        replaced += rows.len() as u64;
        store.put(&rows).unwrap();
        store.flush().unwrap();
    }
    let written = store.stats().bytes_written - before;
    assert!(
        written * 10 <= 26 * replaced * 96,
        "written {written} bytes for {replaced} replaced rows"
    );
    assert!(
        store.stats().disk_bytes * 10 <= 17 * 2000 * 96,
        "disk_bytes {} for 2000 live rows",
        store.stats().disk_bytes
    );
    assert_eq!(store.stats().rows, 2000);
    store.verify().unwrap();
}
