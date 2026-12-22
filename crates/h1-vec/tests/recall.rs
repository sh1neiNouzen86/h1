use h1_vec::{Bits, Filter, Options, Ref, Row, Store};
use std::borrow::Cow;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const DIM: usize = 384;
const ROWS: usize = 20_000;
const QUERIES: usize = 100;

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

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Owned {
    store: Store,
    _dir: TempDir,
}

fn temp_dir(name: &str) -> TempDir {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "h1vec-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    TempDir(dir)
}

fn tags_of(i: usize) -> [u16; 4] {
    [
        (i % 10) as u16,
        ((i / 10) % 10) as u16,
        ((i / 100) % 10) as u16,
        ((i / 1000) % 10) as u16,
    ]
}

fn time_of(i: usize) -> u32 {
    (i % 2000) as u32
}

fn build(name: &str, bits: Bits, vectors: &[f32], indices: &[usize]) -> Owned {
    let dir = temp_dir(name);
    let mut options = Options::new(DIM);
    options.bits = bits;
    let store = Store::open(&dir.0, options).unwrap();
    let rows: Vec<Row<'_>> = indices
        .iter()
        .map(|&i| Row {
            key: i as u64,
            hash: i as u64,
            at: Ref::default(),
            time: time_of(i),
            tags: tags_of(i),
            vector: Cow::Borrowed(&vectors[i * DIM..(i + 1) * DIM]),
        })
        .collect();
    store.put(&rows).unwrap();
    store.flush().unwrap();
    assert_eq!(store.stats().rows, indices.len() as u64, "{name} rows");
    Owned { store, _dir: dir }
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    let mut acc = [0.0f32; 8];
    let (ca, ra) = a.as_chunks::<8>();
    let (cb, rb) = b.as_chunks::<8>();
    for (x, y) in ca.iter().zip(cb) {
        for j in 0..8 {
            acc[j] += x[j] * y[j];
        }
    }
    let mut sum: f32 = acc.iter().sum();
    for (x, y) in ra.iter().zip(rb) {
        sum += x * y;
    }
    sum
}

fn recall_at_10(store: &Store, queries: &[Vec<f32>], truth: &[Vec<u64>]) -> f64 {
    let filter = Filter::default();
    let mut hits = 0usize;
    for (q, want) in queries.iter().zip(truth) {
        let got = store.search(q, &filter, 10).unwrap();
        assert_eq!(got.len(), 10, "search returned {} hits", got.len());
        hits += got.iter().filter(|hit| want.contains(&hit.key)).count();
    }
    hits as f64 / (queries.len() * 10) as f64
}

fn check_filter(
    name: &str,
    store: &Store,
    vectors: &[f32],
    queries: &[Vec<f32>],
    filter: &Filter,
    matches: impl Fn(usize) -> bool,
) {
    let indices: Vec<usize> = (0..ROWS).filter(|&i| matches(i)).collect();
    assert!(
        indices.len() > 10,
        "{name}: only {} matching rows",
        indices.len()
    );
    let subset = build(&format!("recall-{name}"), Bits::Five, vectors, &indices);
    for q in &queries[..5] {
        let got = store.search(q, filter, 10).unwrap();
        let want = subset.store.search(q, &Filter::default(), 10).unwrap();
        let got: Vec<(u64, u32)> = got.iter().map(|h| (h.key, h.score.to_bits())).collect();
        let want: Vec<(u64, u32)> = want.iter().map(|h| (h.key, h.score.to_bits())).collect();
        assert_eq!(
            got, want,
            "{name}: filtered search differs from subset store"
        );
        assert!(
            got.iter().all(|&(key, _)| matches(key as usize)),
            "{name}: non-matching key in {got:?}"
        );
    }
    eprintln!(
        "filter {name}: {} matching rows, exact match",
        indices.len()
    );
}

#[test]
fn recall_and_filtered_search_match_oracles() {
    let data = Data::new(DIM);
    let mut vectors: Vec<f32> = Vec::with_capacity(ROWS * DIM);
    for i in 0..ROWS {
        vectors.extend(data.vector(i));
    }
    let queries: Vec<Vec<f32>> = (0..QUERIES).map(|q| data.vector(ROWS + q)).collect();
    let truth: Vec<Vec<u64>> = queries
        .iter()
        .map(|q| {
            let mut scored: Vec<(f32, u64)> = (0..ROWS)
                .map(|i| (dot(&vectors[i * DIM..(i + 1) * DIM], q), i as u64))
                .collect();
            scored.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            scored[..10].iter().map(|&(_, key)| key).collect()
        })
        .collect();
    let all: Vec<usize> = (0..ROWS).collect();
    let five = build("recall-five", Bits::Five, &vectors, &all);
    let recall_five = recall_at_10(&five.store, &queries, &truth);
    eprintln!("recall@10 Bits::Five {recall_five:.4} (need >= 0.95)");
    assert!(
        recall_five >= 0.95,
        "Bits::Five recall@10 {recall_five:.4} below 0.95"
    );
    let mut held = 0usize;
    for (q, want) in queries.iter().zip(&truth) {
        let pool: HashSet<u64> = five.store.first_pass(q, 100).unwrap().into_iter().collect();
        held += want.iter().filter(|key| pool.contains(key)).count();
    }
    let coverage = held as f64 / (QUERIES * 10) as f64;
    eprintln!(
        "first_pass(100) holds {held}/{} of true top 10 = {coverage:.4} (need >= 0.995)",
        QUERIES * 10
    );
    assert!(
        coverage >= 0.995,
        "first_pass coverage {coverage:.4} below 0.995"
    );
    let nine = build("recall-nine", Bits::Nine, &vectors, &all);
    let recall_nine = recall_at_10(&nine.store, &queries, &truth);
    eprintln!("recall@10 Bits::Nine {recall_nine:.4} (need >= 0.99)");
    assert!(
        recall_nine >= 0.99,
        "Bits::Nine recall@10 {recall_nine:.4} below 0.99"
    );
    drop(nine);
    let tag_filter = Filter {
        tags: [Some(3), None, None, None],
        time: None,
        keys: None,
    };
    check_filter("tags", &five.store, &vectors, &queries, &tag_filter, |i| {
        tags_of(i)[0] == 3
    });
    let time_filter = Filter {
        tags: [None; 4],
        time: Some((500, 1499)),
        keys: None,
    };
    check_filter("time", &five.store, &vectors, &queries, &time_filter, |i| {
        (500..=1499).contains(&time_of(i))
    });
    let key_set: HashSet<u64> = (0..ROWS as u64)
        .filter(|key| key % 3 == 0)
        .chain([ROWS as u64 + 999])
        .collect();
    let key_filter = Filter {
        tags: [None; 4],
        time: None,
        keys: Some(key_set.clone()),
    };
    let keys_for_pred = key_set.clone();
    check_filter(
        "keys",
        &five.store,
        &vectors,
        &queries,
        &key_filter,
        move |i| keys_for_pred.contains(&(i as u64)),
    );
    let all_filter = Filter {
        tags: [Some(3), None, None, None],
        time: Some((500, 1499)),
        keys: Some(key_set.clone()),
    };
    check_filter(
        "all",
        &five.store,
        &vectors,
        &queries,
        &all_filter,
        move |i| {
            tags_of(i)[0] == 3
                && (500..=1499).contains(&time_of(i))
                && key_set.contains(&(i as u64))
        },
    );
}
