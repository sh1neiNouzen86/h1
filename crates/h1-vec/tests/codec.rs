use h1_vec::{Bits, Codec, pack, padded, unpack};

struct Rng(u64, Option<f64>);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed, None)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 * (1.0 / 9_007_199_254_740_992.0)
    }

    fn gauss(&mut self) -> f64 {
        if let Some(v) = self.1.take() {
            return v;
        }
        let r = (-2.0 * (1.0 - self.unit()).ln()).sqrt();
        let theta = 2.0 * std::f64::consts::PI * self.unit();
        self.1 = Some(r * theta.sin());
        r * theta.cos()
    }

    fn vec(&mut self, dim: usize) -> Vec<f32> {
        (0..dim).map(|_| self.gauss() as f32).collect()
    }
}

fn dot(a: &[f32], b: &[f32]) -> f64 {
    a.iter().zip(b).map(|(x, y)| *x as f64 * *y as f64).sum()
}

#[test]
fn pack_unpack_roundtrip() {
    for dim in [64, 100, 384, 768, 1024, 1536] {
        for bits in [Bits::One, Bits::Five, Bits::Nine] {
            let codec = Codec::new(dim, bits, 0xC0DEC + dim as u64);
            let d = padded(dim);
            assert_eq!(codec.d, d);
            let mut rng = Rng::new(0xB17 + dim as u64);
            let m: Vec<u8> = (0..d)
                .map(|_| match bits {
                    Bits::One => 0,
                    Bits::Five => (rng.next_u64() % 16) as u8,
                    Bits::Nine => (rng.next_u64() % 256) as u8,
                })
                .collect();
            let packed = pack(&m, bits);
            assert_eq!(packed.len(), bits.extra_len(d));
            assert_eq!(unpack(&packed, bits, d), m);

            let x = codec.normalize(&rng.vec(dim)).unwrap();
            let code = codec.encode(&x, &codec.zero_centroid());
            assert_eq!(code.bits.len(), d / 64);
            assert_eq!(code.extra.len(), bits.extra_len(d));
            assert_eq!(pack(&unpack(&code.extra, bits, d), bits), code.extra);
        }
    }
}

#[test]
fn rotation_keeps_dot_products() {
    for dim in [64, 100, 384, 768, 1024, 1536] {
        let codec = Codec::new(dim, Bits::Five, 0x807A7E + dim as u64);
        let mut rng = Rng::new(0xD07 + dim as u64);
        for _ in 0..8 {
            let x = codec.normalize(&rng.vec(dim)).unwrap();
            let y = codec.normalize(&rng.vec(dim)).unwrap();
            let before = dot(&x, &y);
            let (mut rx, mut ry) = (x.clone(), y.clone());
            codec.rotate(&mut rx);
            codec.rotate(&mut ry);
            assert!((dot(&rx, &ry) - before).abs() < 1e-4, "dim {dim}");
            assert!((dot(&rx, &rx) - 1.0).abs() < 1e-4, "dim {dim}");
        }
    }
}

#[test]
fn five_bit_final_score_bound() {
    for dim in [64, 384, 768] {
        let codec = Codec::new(dim, Bits::Five, 0x5C0DE + dim as u64);
        let centroid = codec.zero_centroid();
        let mut rng = Rng::new(0x9A125 + dim as u64);
        let xs: Vec<Vec<f32>> = (0..192)
            .map(|_| codec.normalize(&rng.vec(dim)).unwrap())
            .collect();
        let qs: Vec<Vec<f32>> = (0..192)
            .map(|_| codec.normalize(&rng.vec(dim)).unwrap())
            .collect();
        let codes: Vec<_> = xs.iter().map(|x| codec.encode(x, &centroid)).collect();
        let queries: Vec<_> = qs.iter().map(|q| codec.query(q, &centroid)).collect();
        let bound = 5.75 / (32.0 * (codec.d as f64).sqrt());
        let mut failures = 0usize;
        let mut total = 0usize;
        for (x, code) in xs.iter().zip(&codes) {
            for (q, query) in qs.iter().zip(&queries) {
                let score = query.finish(&code.bits, &code.extra, code.f5, code.cx) as f64;
                if (score - dot(x, q)).abs() > bound {
                    failures += 1;
                }
                total += 1;
            }
        }
        // 99.7%: the best 4-bit magnitude code leaves about 0.18% outside at 384 and 768.
        assert!(
            failures * 1000 <= total * 3,
            "dim {dim}: {failures}/{total} outside {bound}"
        );
    }
}

#[test]
fn scan_centroid_and_decode() {
    let dim = 384;
    let mut rng = Rng::new(0x5CA9);
    for bits in [Bits::One, Bits::Five, Bits::Nine] {
        let codec = Codec::new(dim, bits, 0xCE77);
        let c_raw: Vec<f32> = rng.vec(dim).iter().map(|v| v * 0.02).collect();
        let centroid = codec.centroid(c_raw);
        let x = codec.normalize(&rng.vec(dim)).unwrap();
        let q = codec.normalize(&rng.vec(dim)).unwrap();
        let code = codec.encode(&x, &centroid);
        let query = codec.query(&q, &centroid);
        let truth = dot(&x, &q);
        let finish = query.finish(&code.bits, &code.extra, code.f5, code.cx) as f64;
        let tol = if bits == Bits::One { 0.15 } else { 0.03 };
        assert!((finish - truth).abs() < tol, "{bits:?} {finish} {truth}");

        let w = codec.d / 64;
        let ones: u32 = code.bits.iter().map(|v| v.count_ones()).sum();
        let ip: u32 = (0..4)
            .map(|p| {
                let n: u32 = code
                    .bits
                    .iter()
                    .zip(&query.planes[p * w..(p + 1) * w])
                    .map(|(a, b)| (a & b).count_ones())
                    .sum();
                n << p
            })
            .sum();
        let first = query.first(ip, ones, code.f1, code.cx) as f64;
        assert!(
            (first - truth).abs() <= query.error(code.e1) as f64 * 1.5 + 0.01,
            "{bits:?} first {first} truth {truth}"
        );

        let decoded = codec.decode(&code.bits, &code.extra, code.f5, &centroid);
        assert_eq!(decoded.len(), dim);
        let cos = dot(&decoded, &x[..dim]);
        let min_cos = if bits == Bits::One { 0.70 } else { 0.99 };
        assert!(cos > min_cos, "{bits:?} decode cos {cos}");
    }
}

#[test]
fn edge_cases() {
    let dim = 100;
    let mut rng = Rng::new(0xED6E);
    for bits in [Bits::One, Bits::Five, Bits::Nine] {
        let codec = Codec::new(dim, bits, 0xED6E);
        let centroid = codec.zero_centroid();

        let zero = codec.normalize(&vec![0.0; dim]).unwrap();
        assert_eq!(zero.len(), codec.d);
        assert!(zero.iter().all(|v| *v == 0.0));
        let code = codec.encode(&zero, &centroid);
        assert_eq!((code.f1, code.e1, code.f5, code.cx), (0.0, 0.0, 0.0, 0.0));
        assert!(code.bits.iter().all(|v| *v == 0));
        assert!(code.extra.iter().all(|v| *v == 0));
        let q = codec.normalize(&rng.vec(dim)).unwrap();
        let query = codec.query(&q, &centroid);
        assert_eq!(query.finish(&code.bits, &code.extra, code.f5, code.cx), 0.0);
        assert!(
            codec
                .decode(&code.bits, &code.extra, code.f5, &centroid)
                .iter()
                .all(|v| *v == 0.0)
        );

        let mut spike = vec![0.0; dim];
        spike[7] = -3.0;
        for raw in [vec![2.5; dim], spike] {
            let x = codec.normalize(&raw).unwrap();
            let code = codec.encode(&x, &centroid);
            let query = codec.query(&x, &centroid);
            let self_score = query.finish(&code.bits, &code.extra, code.f5, code.cx);
            assert!((self_score - 1.0).abs() < 1e-4, "{bits:?} {self_score}");
            let decoded = codec.decode(&code.bits, &code.extra, code.f5, &centroid);
            let cos = dot(&decoded, &x[..dim]);
            let min_cos = if bits == Bits::One { 0.70 } else { 0.99 };
            assert!(cos > min_cos, "{bits:?} cos {cos}");
        }

        let x = codec.normalize(&rng.vec(dim)).unwrap();
        let at_centroid = codec.centroid(x.clone());
        let code = codec.encode(&x, &at_centroid);
        assert_eq!((code.f1, code.e1, code.f5), (0.0, 0.0, 0.0));
        let query = codec.query(&q, &at_centroid);
        let score = query.finish(&code.bits, &code.extra, code.f5, code.cx) as f64;
        assert!((score - dot(&x, &q)).abs() < 1e-5, "{bits:?} {score}");
    }

    let codec = Codec::new(dim, Bits::Five, 1);
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut v = vec![1.0; dim];
        v[3] = bad;
        assert!(codec.normalize(&v).is_err());
    }
    assert!(codec.normalize(&[1.0, 2.0]).is_err());
}
