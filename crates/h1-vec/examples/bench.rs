use h1_vec::{Bits, Filter, Options, Ref, Row, Store};
use std::borrow::Cow;
use std::io::Write as _;
use std::time::{Duration, Instant};

struct Rng {
    state: u64,
    spare: Option<f64>,
}

impl Rng {
    fn new(seed: u64) -> Self {
        Self {
            state: seed,
            spare: None,
        }
    }
    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn uniform(&mut self) -> f64 {
        1.0 - (self.next_u64() >> 11) as f64 * (1.0 / (1u64 << 53) as f64)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }
    fn normal(&mut self) -> f64 {
        if let Some(v) = self.spare.take() {
            return v;
        }
        let r = (-2.0 * self.uniform().ln()).sqrt();
        let t = std::f64::consts::TAU * self.uniform();
        self.spare = Some(r * t.sin());
        r * t.cos()
    }
    fn unit(&mut self, dim: usize) -> Vec<f32> {
        let mut v: Vec<f64> = (0..dim).map(|_| self.normal()).collect();
        let norm = v.iter().map(|x| x * x).sum::<f64>().sqrt();
        for x in &mut v {
            *x /= norm;
        }
        v.into_iter().map(|x| x as f32).collect()
    }
}

struct Data {
    dim: usize,
    centres: Vec<Vec<f32>>,
    dirs: Vec<Vec<Vec<f32>>>,
}

impl Data {
    fn new(dim: usize) -> Self {
        let mut rng = Rng::new(1);
        let centres = (0..100).map(|_| rng.unit(dim)).collect();
        let mut rng = Rng::new(2);
        let dirs = (0..100)
            .map(|_| (0..32).map(|_| rng.unit(dim)).collect())
            .collect();
        Self { dim, centres, dirs }
    }
    fn vector(&self, i: usize) -> Vec<f32> {
        let c = i % 100;
        let mut rng = Rng::new(1000 + i as u64);
        let z: Vec<f64> = (0..32).map(|_| rng.normal()).collect();
        let g: Vec<f64> = (0..self.dim).map(|_| rng.normal()).collect();
        let mut out: Vec<f64> = self.centres[c].iter().map(|&x| x as f64).collect();
        let scale = 0.8 / 32f64.sqrt();
        for (dir, &zj) in self.dirs[c].iter().zip(&z) {
            let s = scale * zj;
            for (o, &d) in out.iter_mut().zip(dir) {
                *o += s * d as f64;
            }
        }
        let gs = 0.1 / (self.dim as f64).sqrt();
        for (o, &gj) in out.iter_mut().zip(&g) {
            *o += gs * gj;
        }
        let norm = out.iter().map(|x| x * x).sum::<f64>().sqrt();
        out.into_iter().map(|x| (x / norm) as f32).collect()
    }
}

fn recall(exact: &[Vec<(f32, u64)>], got: &[Vec<u64>], k: usize) -> f64 {
    let mut hits = 0usize;
    let mut total = 0usize;
    for (e, g) in exact.iter().zip(got) {
        let want: Vec<u64> = e.iter().take(k).map(|&(_, key)| key).collect();
        total += want.len();
        hits += g.iter().filter(|key| want.contains(key)).count();
    }
    if total == 0 {
        0.0
    } else {
        hits as f64 / total as f64
    }
}

fn percentile(sorted_ms: &[f64], p: f64) -> f64 {
    if sorted_ms.is_empty() {
        return 0.0;
    }
    let idx = ((p * sorted_ms.len() as f64 / 100.0).ceil() as usize).clamp(1, sorted_ms.len()) - 1;
    sorted_ms[idx]
}

fn arg_value<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.windows(2)
        .find(|w| w[0] == name)
        .map(|w| w[1].as_str())
}

fn add_mode(args: &[String]) -> ! {
    let Some(dir) = arg_value(args, "--dir") else {
        eprintln!("usage: bench add --dir D");
        std::process::exit(2);
    };
    let store = match Store::open(dir, Options::new(768)) {
        Ok(store) => store,
        Err(e) => {
            eprintln!("open failed: {e:?}");
            std::process::exit(1);
        }
    };
    let data = Data::new(768);
    let mut next = store.stats().rows;
    loop {
        let batch: Vec<Row<'_>> = (next..next + 100)
            .map(|i| Row {
                key: i,
                hash: i,
                at: Ref::default(),
                time: 0,
                tags: [0; 4],
                vector: Cow::Owned(data.vector(i as usize)),
            })
            .collect();
        if let Err(e) = store.put(&batch).and_then(|_| store.flush()) {
            eprintln!("write failed: {e:?}");
            std::process::exit(1);
        }
        next += 100;
        println!("confirmed {next}");
        if std::io::stdout().flush().is_err() {
            std::process::exit(1);
        }
    }
}

fn check_mode(args: &[String]) -> ! {
    let (Some(dir), Some(confirmed)) = (
        arg_value(args, "--dir"),
        arg_value(args, "--confirmed").and_then(|v| v.parse::<u64>().ok()),
    ) else {
        eprintln!("usage: bench check --dir D --confirmed N");
        std::process::exit(2);
    };
    let store = match Store::open(dir, Options::new(768)) {
        Ok(store) => store,
        Err(e) => {
            eprintln!("open failed: {e:?}");
            std::process::exit(1);
        }
    };
    let data = Data::new(768);
    let mut missing = 0u64;
    let mut wrong = 0u64;
    for key in 0..confirmed {
        match store.get(key) {
            Ok(Some(row)) => {
                let dot: f32 = row
                    .vector
                    .iter()
                    .zip(data.vector(key as usize))
                    .map(|(a, b)| a * b)
                    .sum();
                if row.hash != key || dot < 0.9 {
                    wrong += 1;
                }
            }
            Ok(None) => missing += 1,
            Err(_) => wrong += 1,
        }
    }
    let verify = match store.verify() {
        Ok(()) => "Ok".to_string(),
        Err(d) => format!("{d:?}"),
    };
    println!(
        "rows {} confirmed {} missing {} wrong {} verify {}",
        store.stats().rows,
        confirmed,
        missing,
        wrong,
        verify
    );
    std::process::exit(if missing == 0 && wrong == 0 { 0 } else { 1 });
}

fn ingest_mode(args: &[String]) -> ! {
    let rows = match arg_value(args, "--rows") {
        None => 100_000usize,
        Some(v) => v.parse().unwrap_or_else(|_| {
            eprintln!("usage: bench ingest [--rows N]");
            std::process::exit(2);
        }),
    };
    let dim = 768usize;
    let data = Data::new(dim);
    let mut vectors: Vec<f32> = Vec::with_capacity(rows * dim);
    for i in 0..rows {
        vectors.extend(data.vector(i));
    }
    let queries: Vec<Vec<f32>> = (0..256).map(|q| data.vector(rows + q)).collect();
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/bench-ingest-store");
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::open(&dir, Options::new(dim)).unwrap();
    let done = std::sync::atomic::AtomicBool::new(false);
    let filter = Filter::default();
    let (elapsed, mut times_ms) = std::thread::scope(|s| {
        let searcher = s.spawn(|| {
            let mut times_ms: Vec<f64> = Vec::new();
            let mut qi = 0usize;
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                let t = Instant::now();
                store
                    .search(&queries[qi % queries.len()], &filter, 10)
                    .unwrap();
                times_ms.push(t.elapsed().as_secs_f64() * 1000.0);
                qi += 1;
            }
            times_ms
        });
        let start = Instant::now();
        let mut at = 0usize;
        while at < rows {
            let end = (at + 256).min(rows);
            let batch: Vec<Row<'_>> = (at..end)
                .map(|row| Row {
                    key: row as u64,
                    hash: row as u64,
                    at: Ref::default(),
                    time: 0,
                    tags: [0; 4],
                    vector: Cow::Borrowed(&vectors[row * dim..(row + 1) * dim]),
                })
                .collect();
            store.put(&batch).unwrap();
            at = end;
        }
        store.flush().unwrap();
        let elapsed = start.elapsed();
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        (elapsed, searcher.join().unwrap())
    });
    times_ms.sort_by(|a, b| a.total_cmp(b));
    let stats = store.stats();
    println!(
        "ingest rows={} rows_per_s={:.0} searches={} p50_ms={:.3} p99_ms={:.3} worst_ms={:.3} final_rows={}",
        rows,
        rows as f64 / elapsed.as_secs_f64(),
        times_ms.len(),
        percentile(&times_ms, 50.0),
        percentile(&times_ms, 99.0),
        times_ms.last().copied().unwrap_or(0.0),
        stats.rows
    );
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
    std::process::exit(0);
}

fn open_mode(args: &[String]) -> ! {
    let rows = match arg_value(args, "--rows") {
        None => 200_000usize,
        Some(v) => v.parse().unwrap_or_else(|_| {
            eprintln!("usage: bench open [--rows N]");
            std::process::exit(2);
        }),
    };
    let dim = 768usize;
    let data = Data::new(dim);
    let dir =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/bench-open-store");
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::open(&dir, Options::new(dim)).unwrap();
    let mut start = 0;
    while start < rows {
        let end = (start + 1000).min(rows);
        let batch: Vec<Row<'_>> = (start..end)
            .map(|row| Row {
                key: row as u64,
                hash: row as u64,
                at: Ref::default(),
                time: 0,
                tags: [0; 4],
                vector: Cow::Owned(data.vector(row)),
            })
            .collect();
        store.put(&batch).unwrap();
        start = end;
    }
    store.flush().unwrap();
    drop(store);
    let t = Instant::now();
    let store = Store::open(&dir, Options::new(dim)).unwrap();
    let open_ms = t.elapsed().as_secs_f64() * 1000.0;
    let stats = store.stats();
    assert_eq!(stats.rows, rows as u64);
    println!(
        "open rows={} open_ms={:.3} ram_bytes_per_row={:.2}",
        rows,
        open_ms,
        stats.ram_bytes as f64 / rows.max(1) as f64
    );
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
    std::process::exit(0);
}

struct Sample {
    written_x: f64,
    io_x: f64,
    disk_x: f64,
    files: u64,
    rows: u64,
    dead: u64,
}

fn io_write_bytes() -> u64 {
    std::fs::read_to_string("/proc/self/io")
        .ok()
        .and_then(|s| {
            s.lines().find_map(|line| {
                line.strip_prefix("write_bytes:")
                    .and_then(|v| v.trim().parse::<u64>().ok())
            })
        })
        .unwrap_or(0)
}

fn dir_files(dir: &std::path::Path) -> (u64, u64) {
    let mut bytes = 0u64;
    let mut files = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(path) = stack.pop() {
        if let Ok(entries) = std::fs::read_dir(&path) {
            for entry in entries.flatten() {
                if let Ok(meta) = entry.metadata() {
                    if meta.is_dir() {
                        stack.push(entry.path());
                    } else {
                        bytes += meta.len();
                        files += 1;
                    }
                }
            }
        }
    }
    (bytes, files)
}

fn churn_sample(
    store: &Store,
    dir: &std::path::Path,
    base_written: u64,
    base_io: u64,
    put_rows: u64,
    live_rows: u64,
) -> Sample {
    let stats = store.stats();
    let (disk, files) = dir_files(dir);
    let new_bytes = 536 * put_rows;
    let live = 536 * live_rows;
    Sample {
        written_x: if new_bytes == 0 {
            0.0
        } else {
            stats.bytes_written.saturating_sub(base_written) as f64 / new_bytes as f64
        },
        io_x: if new_bytes == 0 {
            0.0
        } else {
            io_write_bytes().saturating_sub(base_io) as f64 / new_bytes as f64
        },
        disk_x: if live == 0 {
            0.0
        } else {
            disk as f64 / live as f64
        },
        files,
        rows: stats.rows,
        dead: stats.dead,
    }
}

fn churn_mode(args: &[String]) -> ! {
    let parse = |name: &str| -> Option<u64> {
        arg_value(args, name).map(|v| {
            v.parse().unwrap_or_else(|_| {
                eprintln!("usage: bench churn [--minutes N] [--seconds N] [--rows N]");
                std::process::exit(2);
            })
        })
    };
    let rows = parse("--rows").unwrap_or(50_000) as usize;
    let total = Duration::from_secs(
        parse("--seconds").unwrap_or_else(|| parse("--minutes").unwrap_or(60) * 60),
    );
    let dim = 768usize;
    let data = Data::new(dim);
    let dir =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/bench-churn-store");
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::open(&dir, Options::new(dim)).unwrap();
    let mut state: Vec<Option<(u64, [u16; 4], u64)>> = (0..rows)
        .map(|row| Some((row as u64, [0; 4], row as u64)))
        .collect();
    let mut live: Vec<u64> = (0..rows as u64).collect();
    let mut dead_keys: Vec<u64> = Vec::new();
    let mut pos: Vec<i64> = (0..rows as i64).collect();
    let mut start_row = 0;
    while start_row < rows {
        let end = (start_row + 1000).min(rows);
        let batch: Vec<Row<'_>> = (start_row..end)
            .map(|row| Row {
                key: row as u64,
                hash: row as u64,
                at: Ref::default(),
                time: 0,
                tags: [0; 4],
                vector: Cow::Owned(data.vector(row)),
            })
            .collect();
        store.put(&batch).unwrap();
        start_row = end;
    }
    store.flush().unwrap();
    let base_written = store.stats().bytes_written;
    let base_io = io_write_bytes();
    let mut rng = Rng::new(0xC0FF_EE11);
    let mut seq = 1_000_000u64;
    let mut changed = 0u64;
    let mut put_rows = 0u64;
    let mut worst_written = 0.0f64;
    let mut worst_io = 0.0f64;
    let mut worst_disk = 0.0f64;
    let start = Instant::now();
    let mut next_tick = start + Duration::from_millis(100);
    let mut next_sample = Duration::from_secs(5);
    let mut next_minute = Duration::from_secs(60);
    while start.elapsed() < total {
        let now = Instant::now();
        if next_tick > now {
            std::thread::sleep(next_tick - now);
        }
        next_tick += Duration::from_millis(100);
        let mut puts: Vec<Row<'_>> = Vec::new();
        let mut deletes: Vec<u64> = Vec::new();
        let mut tag_ops: Vec<(u64, [u16; 4])> = Vec::new();
        let mut chosen: Vec<u64> = Vec::with_capacity(50);
        for _ in 0..50 {
            let roll = rng.below(100);
            let mut kind = if roll < 90 {
                0
            } else if roll < 94 {
                1
            } else if roll < 98 {
                2
            } else {
                3
            };
            if kind == 2 && dead_keys.is_empty() {
                kind = 0;
            }
            if kind != 2 && live.is_empty() {
                kind = 2;
            }
            let mut picked = None;
            for _ in 0..32 {
                let cand = if kind == 2 {
                    dead_keys[rng.below(dead_keys.len())]
                } else {
                    live[rng.below(live.len())]
                };
                if !chosen.contains(&cand) {
                    picked = Some(cand);
                    break;
                }
            }
            let key = match picked {
                Some(key) => key,
                None => match live.iter().copied().find(|k| !chosen.contains(k)) {
                    Some(key) => {
                        kind = 0;
                        key
                    }
                    None => break,
                },
            };
            chosen.push(key);
            match kind {
                1 => {
                    let idx = pos[key as usize] as usize;
                    let last = live.pop().unwrap();
                    if last != key {
                        live[idx] = last;
                        pos[last as usize] = idx as i64;
                    }
                    pos[key as usize] = -1 - dead_keys.len() as i64;
                    dead_keys.push(key);
                    state[key as usize] = None;
                    deletes.push(key);
                }
                2 => {
                    let idx = (-1 - pos[key as usize]) as usize;
                    let last = dead_keys.pop().unwrap();
                    if last != key {
                        dead_keys[idx] = last;
                        pos[last as usize] = -1 - idx as i64;
                    }
                    pos[key as usize] = live.len() as i64;
                    live.push(key);
                    let tags = [1, 2, 3, 4];
                    state[key as usize] = Some((seq, tags, seq));
                    puts.push(Row {
                        key,
                        hash: seq,
                        at: Ref::default(),
                        time: 0,
                        tags,
                        vector: Cow::Owned(data.vector(seq as usize)),
                    });
                    seq += 1;
                    put_rows += 1;
                }
                3 => {
                    let tags = [(seq & 0xffff) as u16, ((seq >> 16) & 0xffff) as u16, 7, 9];
                    seq += 1;
                    if let Some(entry) = &mut state[key as usize] {
                        entry.1 = tags;
                    }
                    tag_ops.push((key, tags));
                }
                _ => {
                    let tags = state[key as usize].unwrap().1;
                    state[key as usize] = Some((seq, tags, seq));
                    puts.push(Row {
                        key,
                        hash: seq,
                        at: Ref::default(),
                        time: 0,
                        tags,
                        vector: Cow::Owned(data.vector(seq as usize)),
                    });
                    seq += 1;
                    put_rows += 1;
                }
            }
        }
        if !puts.is_empty() {
            store.put(&puts).unwrap();
        }
        if !deletes.is_empty() {
            store.delete(&deletes).unwrap();
        }
        for (key, tags) in tag_ops {
            store.set_tags(key, tags).unwrap();
        }
        changed += chosen.len() as u64;
        let elapsed = start.elapsed();
        if elapsed >= next_sample || elapsed >= next_minute {
            let sample = churn_sample(
                &store,
                &dir,
                base_written,
                base_io,
                put_rows,
                live.len() as u64,
            );
            worst_written = worst_written.max(sample.written_x);
            worst_io = worst_io.max(sample.io_x);
            worst_disk = worst_disk.max(sample.disk_x);
            if elapsed >= next_minute {
                println!(
                    "min={} changed={} written_x={:.3} io_x={:.3} disk_x={:.3} files={} rows={} dead={}",
                    next_minute.as_secs() / 60,
                    changed,
                    sample.written_x,
                    sample.io_x,
                    sample.disk_x,
                    sample.files,
                    sample.rows,
                    sample.dead
                );
                std::io::stdout().flush().unwrap();
                while next_minute <= elapsed {
                    next_minute += Duration::from_secs(60);
                }
            }
            while next_sample <= elapsed {
                next_sample += Duration::from_secs(5);
            }
        }
    }
    if next_minute <= total {
        let sample = churn_sample(
            &store,
            &dir,
            base_written,
            base_io,
            put_rows,
            live.len() as u64,
        );
        worst_written = worst_written.max(sample.written_x);
        worst_io = worst_io.max(sample.io_x);
        worst_disk = worst_disk.max(sample.disk_x);
        println!(
            "min={} changed={} written_x={:.3} io_x={:.3} disk_x={:.3} files={} rows={} dead={}",
            next_minute.as_secs() / 60,
            changed,
            sample.written_x,
            sample.io_x,
            sample.disk_x,
            sample.files,
            sample.rows,
            sample.dead
        );
        std::io::stdout().flush().unwrap();
    }
    store.flush().unwrap();
    store.verify().expect("verify failed");
    assert_eq!(store.stats().rows, live.len() as u64);
    for key in dead_keys.iter().take(200) {
        assert!(
            store.get(*key).unwrap().is_none(),
            "deleted key {key} present"
        );
    }
    for key in live.iter().take(200) {
        let row = store.get(*key).unwrap().expect("live row missing");
        let (_, tags, hash) = state[*key as usize].unwrap();
        assert_eq!(row.tags, tags);
        assert_eq!(row.hash, hash);
    }
    let queries: Vec<Vec<f32>> = (0..100).map(|q| data.vector(9_000_000 + q)).collect();
    let mut exact: Vec<Vec<(f32, u64)>> = vec![Vec::new(); 100];
    for key in &live {
        let vector = data.vector(state[*key as usize].unwrap().0 as usize);
        for (query, best) in queries.iter().zip(&mut exact) {
            let score: f32 = vector.iter().zip(query).map(|(a, b)| a * b).sum();
            if best.len() < 10 || score > best[best.len() - 1].0 {
                let at = best.partition_point(|&(s, k)| s > score || (s == score && k < *key));
                best.insert(at, (score, *key));
                best.truncate(10);
            }
        }
    }
    let filter = Filter::default();
    let got: Vec<Vec<u64>> = queries
        .iter()
        .map(|query| {
            store
                .search(query, &filter, 10)
                .unwrap()
                .into_iter()
                .map(|hit| hit.key)
                .collect()
        })
        .collect();
    let sample = churn_sample(
        &store,
        &dir,
        base_written,
        base_io,
        put_rows,
        live.len() as u64,
    );
    worst_written = worst_written.max(sample.written_x);
    worst_io = worst_io.max(sample.io_x);
    worst_disk = worst_disk.max(sample.disk_x);
    println!(
        "worst written_x={:.3} io_x={:.3} disk_x={:.3} recall@10={:.4} verify=ok",
        worst_written,
        worst_io,
        worst_disk,
        recall(&exact, &got, 10)
    );
    std::io::stdout().flush().unwrap();
    drop(store);
    let store = Store::open(&dir, Options::new(dim)).unwrap();
    assert_eq!(store.stats().rows, live.len() as u64);
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
    std::process::exit(0);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("add") => add_mode(&args[1..]),
        Some("check") => check_mode(&args[1..]),
        Some("ingest") => ingest_mode(&args[1..]),
        Some("open") => open_mode(&args[1..]),
        Some("churn") => churn_mode(&args[1..]),
        _ => {}
    }
    let mut rows = 50000usize;
    let mut dim = 768usize;
    let mut bits_n = 5usize;
    let mut queries_n = 100usize;
    let mut i = 0;
    while i < args.len() {
        let value: usize = args
            .get(i + 1)
            .and_then(|v| v.parse().ok())
            .unwrap_or_else(|| {
                eprintln!("usage: bench [--rows N] [--dim D] [--bits 1|5|9] [--queries Q]");
                std::process::exit(2);
            });
        match args[i].as_str() {
            "--rows" => rows = value,
            "--dim" => dim = value,
            "--bits" => bits_n = value,
            "--queries" => queries_n = value,
            _ => {
                eprintln!("usage: bench [--rows N] [--dim D] [--bits 1|5|9] [--queries Q]");
                std::process::exit(2);
            }
        }
        i += 2;
    }
    let bits = match bits_n {
        1 => Bits::One,
        5 => Bits::Five,
        9 => Bits::Nine,
        _ => {
            eprintln!("--bits must be 1, 5 or 9");
            std::process::exit(2);
        }
    };
    let data = Data::new(dim);
    let queries: Vec<Vec<f32>> = (0..queries_n).map(|q| data.vector(rows + q)).collect();
    let mut exact: Vec<Vec<(f32, u64)>> = vec![Vec::new(); queries_n];
    for row in 0..rows {
        let v = data.vector(row);
        for (q, best) in queries.iter().zip(&mut exact) {
            let score: f32 = v.iter().zip(q).map(|(a, b)| a * b).sum();
            if best.len() < 100 || score > best[best.len() - 1].0 {
                let pos =
                    best.partition_point(|&(s, key)| s > score || (s == score && key < row as u64));
                best.insert(pos, (score, row as u64));
                best.truncate(100);
            }
        }
    }
    let mut options = Options::new(dim);
    options.bits = bits;
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/bench-store");
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::open(&dir, options).unwrap();
    let mut put_time = std::time::Duration::ZERO;
    let mut start = 0;
    while start < rows {
        let end = (start + 1000).min(rows);
        let batch: Vec<Row<'_>> = (start..end)
            .map(|row| Row {
                key: row as u64,
                hash: row as u64,
                at: Ref::default(),
                time: 0,
                tags: [0; 4],
                vector: Cow::Owned(data.vector(row)),
            })
            .collect();
        let t = Instant::now();
        store.put(&batch).unwrap();
        put_time += t.elapsed();
        start = end;
    }
    store.flush().unwrap();
    let filter = Filter::default();
    for q in &queries {
        store.search(q, &filter, 10).unwrap();
    }
    let mut times_ms = Vec::with_capacity(queries_n);
    let mut got10 = Vec::with_capacity(queries_n);
    for q in &queries {
        let t = Instant::now();
        let hits = store.search(q, &filter, 10).unwrap();
        times_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        got10.push(hits.into_iter().map(|h| h.key).collect());
    }
    let got100: Vec<Vec<u64>> = queries
        .iter()
        .map(|q| {
            store
                .search(q, &filter, 100)
                .unwrap()
                .into_iter()
                .map(|h| h.key)
                .collect()
        })
        .collect();
    times_ms.sort_by(|a, b| a.total_cmp(b));
    let stats = store.stats();
    let d = h1_vec::padded(dim);
    let formula = 56 + d / 8 + bits.extra_len(d);
    println!(
        "rows={} dim={} bits={} recall@10={:.4} recall@100={:.4} p50_ms={:.3} p99_ms={:.3} encode_rows_per_s={:.0} ram_bytes_per_row={:.2} disk_bytes_per_row={} formula_bytes_per_row={}",
        rows,
        dim,
        bits_n,
        recall(&exact, &got10, 10),
        recall(&exact, &got100, 100),
        percentile(&times_ms, 50.0),
        percentile(&times_ms, 99.0),
        rows as f64 / put_time.as_secs_f64(),
        stats.ram_bytes as f64 / rows.max(1) as f64,
        stats.disk_bytes / rows.max(1) as u64,
        formula
    );
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}
