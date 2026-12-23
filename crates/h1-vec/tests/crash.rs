use h1_vec::log::{Entry, Log};
use h1_vec::{Fault, Filter, Options, Ref, Row, Store};
use std::borrow::Cow;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

const DIM: usize = 64;
const GROUP: u64 = 20;
const HEADER: usize = 40 + 4 * DIM + 4;
const FRAME: usize = 64 + GROUP as usize * (56 + DIM / 8 + DIM / 2);

fn temp_dir(name: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "h1vec-crash-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn hash_of(key: u64) -> u64 {
    key.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1
}

fn vector(key: u64) -> Vec<f32> {
    let mut state = 0x1234_5678_9ABC_DEF0u64 ^ key.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    (0..DIM)
        .map(|_| {
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^= z >> 31;
            ((z >> 40) as f32 / (1u64 << 23) as f32) - 1.0
        })
        .collect()
}

fn rows(start: u64) -> Vec<Row<'static>> {
    (start..start + GROUP)
        .map(|key| Row {
            key,
            hash: hash_of(key),
            at: Ref::default(),
            time: key as u32,
            tags: [0; 4],
            vector: Cow::Owned(vector(key)),
        })
        .collect()
}

fn segment(dir: &Path) -> (PathBuf, Vec<u8>) {
    let mut found: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "h1v"))
        .collect();
    found.sort();
    assert_eq!(found.len(), 1, "expected one segment in {dir:?}");
    let bytes = fs::read(&found[0]).unwrap();
    (found.remove(0), bytes)
}

fn write_groups(dir: &Path, groups: u64) -> (PathBuf, Vec<u8>) {
    let store = Store::open(dir, Options::new(DIM)).unwrap();
    for group in 0..groups {
        store.put(&rows(group * GROUP)).unwrap();
        store.flush().unwrap();
    }
    drop(store);
    segment(dir)
}

fn assert_key(store: &Store, key: u64, present: bool) {
    let got = store.get(key).unwrap();
    assert_eq!(got.is_some(), present, "key {key} presence");
    if let Some(row) = got {
        assert_eq!(row.hash, hash_of(key), "key {key} hash");
    }
}

#[test]
fn truncated_last_group_recovers_first_two_groups() {
    let dir = temp_dir("truncate");
    let (path, bytes) = write_groups(&dir, 3);
    assert_eq!(bytes.len(), HEADER + 3 * FRAME);
    let last_group_start = HEADER + 2 * FRAME;
    for len in last_group_start..bytes.len() {
        fs::write(&path, &bytes[..len]).unwrap();
        for attempt in 0..2 {
            let store = Store::open(&dir, Options::new(DIM))
                .unwrap_or_else(|err| panic!("len {len} attempt {attempt}: open failed: {err}"));
            assert_eq!(store.stats().rows, 2 * GROUP, "len {len} attempt {attempt}");
            assert_key(&store, 0, true);
            assert_key(&store, 2 * GROUP - 1, true);
            assert_key(&store, 2 * GROUP, false);
            drop(store);
        }
    }
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn flipped_byte_never_panics_and_verify_fails() {
    let dir = temp_dir("flip");
    let (path, bytes) = write_groups(&dir, 2);
    assert_eq!(bytes.len(), HEADER + 2 * FRAME);
    for index in 0..bytes.len() {
        let mut mutated = bytes.clone();
        mutated[index] ^= 0xFF;
        fs::write(&path, &mutated).unwrap();
        if let Ok(store) = Store::open(&dir, Options::new(DIM)) {
            assert!(
                store.verify().is_err(),
                "flipping byte {index} opened and verified clean"
            );
            drop(store);
        }
    }
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn fault_at_every_point_recovers_whole_groups() {
    let dir = temp_dir("fault");
    let mut succeeded = false;
    for n in 0..1000u64 {
        let _ = fs::remove_dir_all(&dir);
        let mut options = Options::new(DIM);
        options.fault = Some(Arc::new(Fault {
            after: AtomicU64::new(n),
        }));
        let mut confirmed = 0u64;
        let mut success = true;
        match Store::open(&dir, options) {
            Ok(store) => {
                for group in 0..2u64 {
                    if store.put(&rows(group * GROUP)).is_err() {
                        success = false;
                        continue;
                    }
                    match store.flush() {
                        Ok(_) => confirmed = (group + 1) * GROUP,
                        Err(_) => success = false,
                    }
                }
                drop(store);
            }
            Err(_) => success = false,
        }
        let store = Store::open(&dir, Options::new(DIM))
            .unwrap_or_else(|err| panic!("fault after {n}: reopen failed: {err}"));
        let recovered = store.stats().rows;
        assert_eq!(recovered % GROUP, 0, "fault after {n}: partial group");
        assert!(
            recovered >= confirmed,
            "fault after {n}: confirmed {confirmed} rows, recovered {recovered}"
        );
        assert!(recovered <= 2 * GROUP, "fault after {n}: extra rows");
        for key in 0..2 * GROUP {
            assert_key(&store, key, key < recovered);
        }
        drop(store);
        if success {
            assert_eq!(recovered, 2 * GROUP, "fault after {n}: clean run");
            succeeded = true;
            break;
        }
    }
    assert!(succeeded, "no fault budget let a whole run succeed");
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn fault_during_delete_compaction_recovers_all_or_nothing() {
    let mut succeeded = false;
    for n in 0..1000u64 {
        let dir = temp_dir("fault-compact");
        let mut base = Options::new(DIM);
        base.file_bytes = 16 * 1024;
        {
            let store = Store::open(&dir, base.clone()).unwrap();
            for start in (0..400).step_by(GROUP as usize) {
                store.put(&rows(start)).unwrap();
                store.flush().unwrap();
            }
            assert_eq!(store.stats().rows, 400);
        }
        let mut opts = base.clone();
        // The 300 deletes must be one group: all-or-nothing is promised per group.
        opts.group_rows = 512;
        opts.fault = Some(Arc::new(Fault {
            after: AtomicU64::new(n),
        }));
        let success = match Store::open(&dir, opts) {
            Ok(store) => {
                let deleted: Vec<u64> = (0..300).collect();
                let delete_ok = store.delete(&deleted).is_ok();
                let flush_ok = store.flush().is_ok();
                drop(store);
                delete_ok && flush_ok
            }
            Err(_) => false,
        };
        // The first open after a fault may report the tail it cuts; the next is clean.
        drop(
            Store::open(&dir, base.clone())
                .unwrap_or_else(|err| panic!("fault after {n}: reopen failed: {err}")),
        );
        let store = Store::open(&dir, base.clone())
            .unwrap_or_else(|err| panic!("fault after {n}: second open failed: {err}"));
        if let Err(damage) = store.verify() {
            panic!("fault after {n}: {damage:?}");
        }
        for key in 300..400 {
            assert_key(&store, key, true);
        }
        let present: Vec<bool> = (0..300)
            .map(|key| store.get(key).unwrap().is_some())
            .collect();
        assert!(
            present.iter().all(|&p| p == present[0]),
            "fault after {n}: deleted keys partially present"
        );
        if success {
            assert!(
                !present[0],
                "fault after {n}: successful delete left keys present"
            );
        }
        for key in 0..300 {
            assert_key(&store, key, present[0]);
        }
        assert_eq!(
            store.stats().rows,
            if present[0] { 400 } else { 100 },
            "fault after {n}: row count"
        );
        drop(store);
        if success {
            // The clean run must have compacted, or no compaction step was faulted.
            let rewritten = fs::read_dir(&dir).unwrap().any(|f| {
                let name = f.unwrap().file_name().to_string_lossy().into_owned();
                name.ends_with(".h1v") && !name.contains(".g0.")
            });
            assert!(rewritten, "no file was compacted");
        }
        fs::remove_dir_all(&dir).unwrap();
        if success {
            succeeded = true;
            break;
        }
    }
    assert!(
        succeeded,
        "no fault budget let delete and compaction succeed"
    );
}

#[test]
fn rotation_keeps_every_row() {
    let dir = temp_dir("rotation");
    let mut options = Options::new(DIM);
    options.file_bytes = 4096;
    let store = Store::open(&dir, options.clone()).unwrap();
    for group in 0..12u64 {
        store.put(&rows(group * GROUP)).unwrap();
        store.flush().unwrap();
    }
    let segments = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("seg-"))
                && path.extension().is_some_and(|ext| ext == "h1v")
        })
        .count();
    assert!(
        segments > 1,
        "expected rotation, found {segments} segment files"
    );
    drop(store);

    let store = Store::open(&dir, options.clone()).unwrap();
    assert_eq!(store.stats().rows, 240);
    for key in 0..240u64 {
        assert_key(&store, key, true);
    }
    store.verify().unwrap();
    let hits = store.search(&vector(5), &Filter::default(), 1).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].key, 5);

    store.put(&rows(240)).unwrap();
    store.flush().unwrap();
    drop(store);

    let store = Store::open(&dir, options).unwrap();
    assert_eq!(store.stats().rows, 260);
    for key in 0..260u64 {
        assert_key(&store, key, true);
    }
    store.verify().unwrap();
    drop(store);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn log_recovers_whole_entries_at_every_cut() {
    let dir = temp_dir("log");
    let path = dir.join("events.log");
    let entries: Vec<Entry> = [0usize, 1, 17, 64, 3]
        .iter()
        .enumerate()
        .map(|(i, &len)| Entry {
            number: 100 + i as u64,
            count: i as u32 + 1,
            body: vec![b'a' + i as u8; len],
        })
        .collect();
    let (mut log, got) = Log::open(&path).unwrap();
    assert!(got.is_empty() && log.is_empty());
    assert_eq!(log.len(), 0);
    for entry in &entries {
        log.append(entry.number, entry.count, &entry.body).unwrap();
    }
    log.sync().unwrap();
    let bytes = fs::read(&path).unwrap();
    assert_eq!(log.len(), bytes.len() as u64);
    drop(log);
    let (log, got) = Log::open(&path).unwrap();
    assert_eq!(got, entries);
    drop(log);
    assert_eq!(Log::read(&path).unwrap(), entries);

    let mut ends = Vec::new();
    let mut end = 0usize;
    for entry in &entries {
        end += 64 + entry.body.len();
        ends.push(end);
    }
    assert_eq!(end, bytes.len());
    let extra = Entry {
        number: 999,
        count: 2,
        body: b"after".to_vec(),
    };
    for cut in 0..=bytes.len() {
        fs::write(&path, &bytes[..cut]).unwrap();
        let whole = ends.iter().filter(|&&end| end <= cut).count();
        let good = if whole == 0 { 0 } else { ends[whole - 1] };
        assert_eq!(Log::read(&path).unwrap(), entries[..whole].to_vec());
        assert_eq!(fs::metadata(&path).unwrap().len(), cut as u64);
        let (mut log, got) = Log::open(&path).unwrap();
        assert_eq!(got, entries[..whole].to_vec(), "cut {cut}");
        assert_eq!(log.len(), good as u64, "cut {cut}");
        assert_eq!(fs::metadata(&path).unwrap().len(), good as u64, "cut {cut}");
        log.append(extra.number, extra.count, &extra.body).unwrap();
        log.sync().unwrap();
        drop(log);
        let mut want = entries[..whole].to_vec();
        want.push(extra.clone());
        assert_eq!(Log::read(&path).unwrap(), want, "cut {cut}");
    }
    for pos in ends[0]..ends[1] {
        let mut mutated = bytes.clone();
        mutated[pos] ^= 0xFF;
        fs::write(&path, &mutated).unwrap();
        let (log, got) = Log::open(&path).unwrap();
        assert_eq!(got, entries[..1].to_vec(), "flip at {pos}");
        assert_eq!(fs::metadata(&path).unwrap().len(), ends[0] as u64);
        drop(log);
    }
    fs::remove_dir_all(&dir).unwrap();
}
