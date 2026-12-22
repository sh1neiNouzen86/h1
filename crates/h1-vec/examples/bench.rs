use h1_vec::{Bits, Filter, Options, Ref, Row, Store};
use std::borrow::Cow;
use std::io::Write as _;
use std::time::Instant;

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

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("add") => add_mode(&args[1..]),
        Some("check") => check_mode(&args[1..]),
        Some("ingest") => ingest_mode(&args[1..]),
        Some("open") => open_mode(&args[1..]),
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
