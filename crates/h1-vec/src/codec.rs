#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Bits {
    One,
    Five,
    Nine,
}

impl Bits {
    pub fn extra_len(self, d: usize) -> usize {
        match self {
            Self::One => 0,
            Self::Five => d / 2,
            Self::Nine => d,
        }
    }

    fn cap(self) -> u32 {
        match self {
            Self::One => 0,
            Self::Five => 15,
            Self::Nine => 255,
        }
    }
}

pub fn padded(dim: usize) -> usize {
    dim.div_ceil(64) * 64
}

pub fn pack(m: &[u8], bits: Bits) -> Vec<u8> {
    match bits {
        Bits::One => Vec::new(),
        Bits::Five => m
            .chunks(2)
            .map(|p| (p[0] & 15) | ((p.get(1).copied().unwrap_or(0) & 15) << 4))
            .collect(),
        Bits::Nine => m.to_vec(),
    }
}

fn m_at(extra: &[u8], bits: Bits, i: usize) -> u8 {
    match bits {
        Bits::One => 0,
        Bits::Five => {
            let b = extra.get(i / 2).copied().unwrap_or(0);
            if i.is_multiple_of(2) { b & 15 } else { b >> 4 }
        }
        Bits::Nine => extra.get(i).copied().unwrap_or(0),
    }
}

pub fn unpack(extra: &[u8], bits: Bits, d: usize) -> Vec<u8> {
    (0..d).map(|i| m_at(extra, bits, i)).collect()
}

#[derive(Clone, Debug)]
pub struct Codec {
    pub dim: usize,
    pub d: usize,
    pub bits: Bits,
    signs: Vec<f32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Centroid {
    pub c: Vec<f32>,
    pub rot: Vec<f32>,
    pub cc: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Code {
    pub bits: Vec<u64>,
    pub extra: Vec<u8>,
    pub f1: f32,
    pub e1: f32,
    pub f5: f32,
    pub cx: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Query {
    pub u: Vec<f32>,
    pub norm: f32,
    pub sum: f32,
    pub lo: f32,
    pub step: f32,
    pub planes: Vec<u64>,
    pub qc: f32,
    pub cc: f32,
    bits: Bits,
}

fn dot(a: &[f32], b: &[f32]) -> f64 {
    a.iter().zip(b).map(|(x, y)| *x as f64 * *y as f64).sum()
}

fn splitmix(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn fwht(v: &mut [f32]) {
    let n = v.len();
    let mut len = 1;
    while len < n {
        for chunk in v.chunks_exact_mut(len * 2) {
            let (a, b) = chunk.split_at_mut(len);
            for (x, y) in a.iter_mut().zip(b.iter_mut()) {
                let (u, w) = (*x, *y);
                *x = u + w;
                *y = u - w;
            }
        }
        len *= 2;
    }
    if n > 0 {
        let s = 1.0 / (n as f32).sqrt();
        for x in v {
            *x *= s;
        }
    }
}

impl Codec {
    pub fn new(dim: usize, bits: Bits, seed: u64) -> Self {
        let d = padded(dim);
        let mut state = seed;
        let signs = (0..4 * d)
            .map(|_| {
                if splitmix(&mut state) >> 63 == 1 {
                    -1.0
                } else {
                    1.0
                }
            })
            .collect();
        Self {
            dim,
            d,
            bits,
            signs,
        }
    }

    pub fn normalize(&self, v: &[f32]) -> Result<Vec<f32>, &'static str> {
        if v.len() != self.dim {
            return Err("wrong dimension");
        }
        if v.iter().any(|x| !x.is_finite()) {
            return Err("non-finite value");
        }
        let norm = dot(v, v).sqrt();
        let mut out = vec![0.0; self.d];
        if norm > 0.0 {
            for (o, x) in out.iter_mut().zip(v) {
                *o = (*x as f64 / norm) as f32;
            }
        }
        Ok(out)
    }

    fn block(&self) -> usize {
        1usize << (usize::BITS - 1 - self.d.leading_zeros())
    }

    pub fn rotate(&self, v: &mut [f32]) {
        assert_eq!(v.len(), self.d, "rotate needs a padded vector");
        if self.d == 0 {
            return;
        }
        let n = self.block();
        for round in 0..4 {
            for (x, s) in v
                .iter_mut()
                .zip(&self.signs[round * self.d..(round + 1) * self.d])
            {
                *x *= s;
            }
            let off = if round % 2 == 1 { self.d - n } else { 0 };
            fwht(&mut v[off..off + n]);
        }
    }

    fn rotate_inv(&self, v: &mut [f32]) {
        if self.d == 0 {
            return;
        }
        let n = self.block();
        for round in (0..4).rev() {
            let off = if round % 2 == 1 { self.d - n } else { 0 };
            fwht(&mut v[off..off + n]);
            for (x, s) in v
                .iter_mut()
                .zip(&self.signs[round * self.d..(round + 1) * self.d])
            {
                *x *= s;
            }
        }
    }

    fn padded_vec(&self, v: &[f32]) -> Vec<f32> {
        assert!(
            v.len() == self.dim || v.len() == self.d,
            "vector length must be dim or padded dim"
        );
        let mut out = vec![0.0; self.d];
        out[..v.len().min(self.d)].copy_from_slice(&v[..v.len().min(self.d)]);
        out
    }

    pub fn centroid(&self, c: Vec<f32>) -> Centroid {
        let c = self.padded_vec(&c);
        let cc = dot(&c, &c) as f32;
        let mut rot = c.clone();
        self.rotate(&mut rot);
        Centroid { c, rot, cc }
    }

    pub fn zero_centroid(&self) -> Centroid {
        Centroid {
            c: vec![0.0; self.d],
            rot: vec![0.0; self.d],
            cc: 0.0,
        }
    }

    pub fn encode(&self, x: &[f32], c: &Centroid) -> Code {
        let x = self.padded_vec(x);
        let cx = dot(&c.c, &x) as f32;
        let mut r = x.clone();
        self.rotate(&mut r);
        for (ri, ci) in r.iter_mut().zip(&c.rot) {
            *ri -= ci;
        }
        let rho = dot(&r, &r).sqrt();
        if rho == 0.0 || self.d == 0 {
            return Code {
                bits: vec![0; self.d / 64],
                extra: vec![0; self.bits.extra_len(self.d)],
                f1: 0.0,
                e1: 0.0,
                f5: 0.0,
                cx,
            };
        }
        let o: Vec<f32> = r.iter().map(|v| (*v as f64 / rho) as f32).collect();
        let mut bits = vec![0u64; self.d / 64];
        for (i, &v) in o.iter().enumerate() {
            if v >= 0.0 {
                bits[i / 64] |= 1u64 << (i % 64);
            }
        }
        let sum_abs: f64 = o.iter().map(|v| (*v as f64).abs()).sum();
        let f1 = (rho / (0.5 * sum_abs)) as f32;
        let a = sum_abs / (self.d as f64).sqrt();
        let e1 = if a >= 1.0 || self.d <= 1 {
            0.0
        } else {
            (rho * ((1.0 - a * a) / (a * a)).sqrt() * 1.9 / ((self.d - 1) as f64).sqrt()) as f32
        };
        let (extra, f5) = match self.bits {
            Bits::One => (Vec::new(), f1),
            _ => {
                let abs: Vec<f32> = o.iter().map(|v| v.abs()).collect();
                let cap = self.bits.cap();
                let t = best_t(&abs, cap, self.d);
                let m: Vec<u8> = abs
                    .iter()
                    .map(|v| ((t * v) as u32).min(cap) as u8)
                    .collect();
                let yo: f64 = m
                    .iter()
                    .zip(&abs)
                    .map(|(mi, ai)| (*mi as f64 + 0.5) * *ai as f64)
                    .sum();
                (pack(&m, self.bits), (rho / yo) as f32)
            }
        };
        Code {
            bits,
            extra,
            f1,
            e1,
            f5,
            cx,
        }
    }

    pub fn decode(&self, bits: &[u64], extra: &[u8], f5: f32, c: &Centroid) -> Vec<f32> {
        let mut r = vec![0.0; self.d];
        for (i, ri) in r.iter_mut().enumerate() {
            let mag = match self.bits {
                Bits::One => 0.5,
                _ => m_at(extra, self.bits, i) as f32 + 0.5,
            };
            *ri = f5 * if bit(bits, i) { mag } else { -mag };
        }
        self.rotate_inv(&mut r);
        let mut out: Vec<f32> = (0..self.dim)
            .map(|i| c.c.get(i).copied().unwrap_or(0.0) + r[i])
            .collect();
        let norm = dot(&out, &out).sqrt();
        if norm > 0.0 {
            for x in &mut out {
                *x = (*x as f64 / norm) as f32;
            }
        }
        out
    }

    pub fn query(&self, q: &[f32], c: &Centroid) -> Query {
        let q = self.padded_vec(q);
        let qc = dot(&q, &c.c) as f32;
        let mut u = q;
        self.rotate(&mut u);
        for (ui, ri) in u.iter_mut().zip(&c.rot) {
            *ui -= ri;
        }
        let norm = dot(&u, &u).sqrt() as f32;
        let sum = u.iter().sum();
        let lo = u.iter().copied().fold(f32::INFINITY, f32::min);
        let hi = u.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        let (lo, step) = if hi > lo {
            (lo, (hi - lo) / 15.0)
        } else if u.is_empty() {
            (0.0, 0.0)
        } else {
            (lo, 0.0)
        };
        let w = self.d / 64;
        let mut planes = vec![0u64; 4 * w];
        if step > 0.0 {
            for (i, &v) in u.iter().enumerate() {
                let qv = ((v - lo) / step).round().clamp(0.0, 15.0) as u32;
                for p in 0..4 {
                    if (qv >> p) & 1 == 1 {
                        planes[p * w + i / 64] |= 1u64 << (i % 64);
                    }
                }
            }
        }
        Query {
            u,
            norm,
            sum,
            lo,
            step,
            planes,
            qc,
            cc: c.cc,
            bits: self.bits,
        }
    }
}

fn bit(bits: &[u64], i: usize) -> bool {
    (bits.get(i / 64).copied().unwrap_or(0) >> (i % 64)) & 1 == 1
}

impl Query {
    pub fn first(&self, ip: u32, ones: u32, f1: f32, cx: f32) -> f32 {
        let bu = self.lo * ones as f32 + self.step * ip as f32;
        f1 * (bu - self.sum * 0.5) + self.qc + cx - self.cc
    }

    pub fn error(&self, e1: f32) -> f32 {
        e1 * self.norm
    }

    pub fn finish(&self, bits: &[u64], extra: &[u8], f5: f32, cx: f32) -> f32 {
        let mut yu = 0.0f64;
        for (i, &ui) in self.u.iter().enumerate() {
            let mag = match self.bits {
                Bits::One => 0.5,
                _ => m_at(extra, self.bits, i) as f64 + 0.5,
            };
            yu += if bit(bits, i) { mag } else { -mag } * ui as f64;
        }
        (f5 as f64 * yu) as f32 + self.qc + cx - self.cc
    }
}

fn objective(abs: &[f32], t: f32, cap: u32) -> f32 {
    let mut s1 = [0.0f32; 4];
    let mut s2 = [0.0f32; 4];
    let (chunks, remainder) = abs.as_chunks::<4>();
    for ch in chunks {
        for ((&a, x), y) in ch.iter().zip(&mut s1).zip(&mut s2) {
            let m = ((t * a) as u32).min(cap) as f32 + 0.5;
            *x += m * a;
            *y += m * m;
        }
    }
    for &a in remainder {
        let m = ((t * a) as u32).min(cap) as f32 + 0.5;
        s1[0] += m * a;
        s2[0] += m * m;
    }
    let s1: f32 = s1.iter().sum();
    let s2: f32 = s2.iter().sum();
    if s2 == 0.0 { 0.0 } else { s1 * s1 / s2 }
}

fn best_t(abs: &[f32], cap: u32, d: usize) -> f32 {
    let amax = abs.iter().copied().fold(0.0, f32::max);
    if amax == 0.0 {
        return 0.0;
    }
    let sqrt_d = (d as f32).sqrt();
    let lo = (0.5 / (amax * sqrt_d)).ln();
    let hi = ((cap + 1) as f32).ln();
    let steps = ((hi - lo) / 0.012).ceil() as usize;
    let mut log_a = lo;
    let mut best = objective(abs, log_a.exp() * sqrt_d, cap);
    for i in 1..=steps {
        let cand = lo + (hi - lo) * i as f32 / steps as f32;
        let v = objective(abs, cand.exp() * sqrt_d, cap);
        if v > best {
            best = v;
            log_a = cand;
        }
    }
    let mut step = (hi - lo) / steps as f32;
    for _ in 0..64 {
        let mut improved = false;
        for cand in [log_a - step, log_a + step] {
            if cand < lo || cand > hi {
                continue;
            }
            let v = objective(abs, cand.exp() * sqrt_d, cap);
            if v > best {
                best = v;
                log_a = cand;
                improved = true;
            }
        }
        if !improved {
            step *= 0.5;
            if step < 1e-6 {
                break;
            }
        }
    }
    log_a.exp() * sqrt_d
}
