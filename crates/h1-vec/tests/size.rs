use h1_vec::{Bits, Options, Ref, Row, Store};
use std::borrow::Cow;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const DIM: usize = 64;
const ROWS: u64 = 37;

fn temp_dir(name: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "h1vec-size-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn vector(key: u64) -> Vec<f32> {
    let mut state = 0x0F1E_2D3C_4B5A_6978u64 ^ key.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    (0..DIM)
        .map(|_| {
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^= z >> 31;
            let sign = if z >> 63 == 1 { 0x8000_0000 } else { 0 };
            f32::from_bits(sign | 0x3E00_0000 | (z as u32 & 0x007F_FFFF))
        })
        .collect()
}

#[test]
fn file_size_is_exact_and_holds_no_raw_floats() {
    for bits in [Bits::One, Bits::Five, Bits::Nine] {
        let dir = temp_dir(&format!("{bits:?}"));
        let rows: Vec<Row<'static>> = (0..ROWS)
            .map(|key| Row {
                key,
                hash: key.wrapping_mul(0xBF58_476D_1CE4_E5B9) | 1,
                at: Ref::default(),
                time: key as u32,
                tags: [0; 4],
                vector: Cow::Owned(vector(key)),
            })
            .collect();
        let mut options = Options::new(DIM);
        options.bits = bits;
        let store = Store::open(&dir, options).unwrap();
        store.put(&rows).unwrap();
        store.flush().unwrap();
        let disk_bytes = store.stats().disk_bytes;
        assert_eq!(store.stats().rows, ROWS, "{bits:?} rows");
        drop(store);

        let mut segments: Vec<PathBuf> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "h1v"))
            .collect();
        segments.sort();
        assert_eq!(segments.len(), 1, "{bits:?}: expected one segment");
        let bytes = fs::read(&segments[0]).unwrap();
        let expected =
            (40 + 4 * DIM + 4) as u64 + 64 + ROWS * (56 + DIM / 8 + bits.extra_len(DIM)) as u64;
        assert_eq!(bytes.len() as u64, expected, "{bits:?} file length");
        assert_eq!(disk_bytes, expected, "{bits:?} stats disk_bytes");
        for row in &rows {
            for value in row.vector.iter() {
                let needle = value.to_le_bytes();
                assert!(
                    !bytes.windows(4).any(|window| window == needle),
                    "{bits:?}: raw float bytes {needle:02x?} of key {} in file",
                    row.key
                );
            }
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
