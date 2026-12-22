use h1_vec::kernels_under_test;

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
}

#[test]
fn kernels_match_scalar() {
    let kernels = kernels_under_test();
    assert_eq!(kernels[0].0, "scalar");
    #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
    assert!(
        kernels.len() >= 2,
        "expected a SIMD kernel, got {kernels:?}"
    );
    for d in (64..=1536).step_by(64) {
        let w: usize = d / 64;
        let stride = w.div_ceil(4) * 4;
        for rows in [0usize, 1, 7, 1024] {
            for kind in 0..3u64 {
                let mut rng =
                    Rng(0x9e37_79b9_7f4a_7c15 ^ (d as u64) << 16 ^ (rows as u64) << 4 ^ kind);
                let value = |rng: &mut Rng| match kind {
                    0 => rng.next(),
                    1 => 0,
                    _ => u64::MAX,
                };
                let mut bits = vec![0u64; rows * stride];
                for row in 0..rows {
                    for j in 0..w {
                        bits[row * stride + j] = value(&mut rng);
                    }
                }
                let planes: Vec<u64> = (0..4 * w).map(|_| value(&mut rng)).collect();
                let mut want_ip = vec![u32::MAX; rows];
                let mut want_ones = vec![u32::MAX; rows];
                kernels[0].1(&bits, stride, &planes, w, &mut want_ip, &mut want_ones);
                for (name, kernel) in &kernels[1..] {
                    let mut ip = vec![u32::MAX; rows];
                    let mut ones = vec![u32::MAX; rows];
                    kernel(&bits, stride, &planes, w, &mut ip, &mut ones);
                    assert_eq!(ip, want_ip, "{name} ip d={d} rows={rows} kind={kind}");
                    assert_eq!(ones, want_ones, "{name} ones d={d} rows={rows} kind={kind}");
                }
            }
        }
    }
}
