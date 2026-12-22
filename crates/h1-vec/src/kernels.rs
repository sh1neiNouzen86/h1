use std::sync::OnceLock;

pub type KernelFn = fn(&[u64], usize, &[u64], usize, &mut [u32], &mut [u32]);

fn check(bits: &[u64], stride: usize, planes: &[u64], w: usize, ip: &[u32], ones: &[u32]) {
    assert_eq!(ones.len(), ip.len());
    assert_eq!(
        bits.len(),
        ip.len().checked_mul(stride).expect("bits length overflow")
    );
    assert!(planes.len() >= w.checked_mul(4).expect("planes length overflow"));
    assert!(stride >= w);
}

pub(crate) fn scan(
    bits: &[u64],
    stride: usize,
    planes: &[u64],
    w: usize,
    ip: &mut [u32],
    ones: &mut [u32],
) {
    static KERNEL: OnceLock<KernelFn> = OnceLock::new();
    (*KERNEL.get_or_init(pick))(bits, stride, planes, w, ip, ones)
}

fn pick() -> KernelFn {
    #[cfg(target_arch = "aarch64")]
    if std::arch::is_aarch64_feature_detected!("neon") {
        return scan_neon;
    }
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("ssse3")
        {
            return scan_avx2;
        }
        if std::arch::is_x86_feature_detected!("popcnt") {
            return scan_popcnt;
        }
    }
    scan_scalar
}

pub(crate) fn under_test() -> Vec<(&'static str, KernelFn)> {
    let kernels: Vec<(&'static str, KernelFn)> = vec![("scalar", scan_scalar)];
    #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
    let mut kernels = kernels;
    #[cfg(target_arch = "aarch64")]
    if std::arch::is_aarch64_feature_detected!("neon") {
        kernels.push(("neon", scan_neon));
    }
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("ssse3")
        {
            kernels.push(("avx2", scan_avx2));
        }
        if std::arch::is_x86_feature_detected!("popcnt") {
            kernels.push(("popcnt", scan_popcnt));
        }
    }
    kernels
}

pub(crate) fn scan_scalar(
    bits: &[u64],
    stride: usize,
    planes: &[u64],
    w: usize,
    ip: &mut [u32],
    ones: &mut [u32],
) {
    check(bits, stride, planes, w, ip, ones);
    if w == 0 {
        ip.fill(0);
        ones.fill(0);
        return;
    }
    let (p0, rest) = planes.split_at(w);
    let (p1, rest) = rest.split_at(w);
    let (p2, p3) = rest.split_at(w);
    for ((row, ip_out), ones_out) in bits.chunks_exact(stride).zip(ip).zip(ones) {
        let mut a = [0u32; 4];
        let mut o = 0u32;
        for j in 0..w {
            let word = row[j];
            o += word.count_ones();
            a[0] += (word & p0[j]).count_ones();
            a[1] += (word & p1[j]).count_ones();
            a[2] += (word & p2[j]).count_ones();
            a[3] += (word & p3[j]).count_ones();
        }
        *ip_out = a[0] + 2 * a[1] + 4 * a[2] + 8 * a[3];
        *ones_out = o;
    }
}

#[cfg(target_arch = "aarch64")]
pub(crate) fn scan_neon(
    bits: &[u64],
    stride: usize,
    planes: &[u64],
    w: usize,
    ip: &mut [u32],
    ones: &mut [u32],
) {
    check(bits, stride, planes, w, ip, ones);
    if w == 0 {
        ip.fill(0);
        ones.fill(0);
        return;
    }
    if !std::arch::is_aarch64_feature_detected!("neon") {
        scan_scalar(bits, stride, planes, w, ip, ones);
        return;
    }
    // SAFETY: NEON was just detected and check asserted every slice length.
    unsafe { scan_neon_inner(bits, stride, planes, w, ip, ones) }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn scan_neon_inner(
    bits: &[u64],
    stride: usize,
    planes: &[u64],
    w: usize,
    ip: &mut [u32],
    ones: &mut [u32],
) {
    use std::arch::aarch64::*;
    let pairs = w / 2;
    for row in 0..ip.len() {
        // SAFETY: loads cover words 2*pair..2*pair+2 <= w of the row and of each plane segment, all inside the lengths check asserted.
        let (mut a, mut o) = unsafe {
            let zero16 = vdupq_n_u16(0);
            let mut acc16 = [zero16; 5];
            let mut acc32 = [vdupq_n_u32(0); 5];
            let row_ptr = bits.as_ptr().add(row * stride).cast::<u8>();
            let plane_ptr = planes.as_ptr().cast::<u8>();
            let mut since_flush = 0usize;
            for pair in 0..pairs {
                let x = vld1q_u8(row_ptr.add(pair * 16));
                acc16[4] = vpadalq_u8(acc16[4], vcntq_u8(x));
                for (k, acc) in acc16.iter_mut().enumerate().take(4) {
                    let p = vld1q_u8(plane_ptr.add((k * w + pair * 2) * 8));
                    *acc = vpadalq_u8(*acc, vcntq_u8(vandq_u8(x, p)));
                }
                since_flush += 1;
                if since_flush == 128 {
                    for (a32, a16) in acc32.iter_mut().zip(acc16.iter_mut()) {
                        *a32 = vpadalq_u16(*a32, *a16);
                        *a16 = zero16;
                    }
                    since_flush = 0;
                }
            }
            let mut totals = [0u32; 5];
            for ((a32, a16), total) in acc32.iter().zip(acc16.iter()).zip(totals.iter_mut()) {
                let v = vpadalq_u16(*a32, *a16);
                *total = vgetq_lane_u32::<0>(v)
                    + vgetq_lane_u32::<1>(v)
                    + vgetq_lane_u32::<2>(v)
                    + vgetq_lane_u32::<3>(v);
            }
            ([totals[0], totals[1], totals[2], totals[3]], totals[4])
        };
        if !w.is_multiple_of(2) {
            let j = w - 1;
            let word = bits[row * stride + j];
            o += word.count_ones();
            for (k, acc) in a.iter_mut().enumerate() {
                *acc += (word & planes[k * w + j]).count_ones();
            }
        }
        ip[row] = a[0] + 2 * a[1] + 4 * a[2] + 8 * a[3];
        ones[row] = o;
    }
}

#[cfg(target_arch = "x86_64")]
pub(crate) fn scan_avx2(
    bits: &[u64],
    stride: usize,
    planes: &[u64],
    w: usize,
    ip: &mut [u32],
    ones: &mut [u32],
) {
    check(bits, stride, planes, w, ip, ones);
    if w == 0 {
        ip.fill(0);
        ones.fill(0);
        return;
    }
    if !(std::arch::is_x86_feature_detected!("avx2")
        && std::arch::is_x86_feature_detected!("ssse3"))
    {
        scan_scalar(bits, stride, planes, w, ip, ones);
        return;
    }
    // SAFETY: AVX2 and SSSE3 were just detected and check asserted every slice length.
    unsafe { scan_avx2_inner(bits, stride, planes, w, ip, ones) }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,ssse3")]
unsafe fn popcnt256(
    x: std::arch::x86_64::__m256i,
    lut: std::arch::x86_64::__m256i,
    mask: std::arch::x86_64::__m256i,
) -> std::arch::x86_64::__m256i {
    use std::arch::x86_64::*;
    let lo = _mm256_and_si256(x, mask);
    let hi = _mm256_and_si256(_mm256_srli_epi16::<4>(x), mask);
    _mm256_add_epi8(_mm256_shuffle_epi8(lut, lo), _mm256_shuffle_epi8(lut, hi))
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,ssse3")]
unsafe fn scan_avx2_inner(
    bits: &[u64],
    stride: usize,
    planes: &[u64],
    w: usize,
    ip: &mut [u32],
    ones: &mut [u32],
) {
    use std::arch::x86_64::*;
    let quads = w / 4;
    for row in 0..ip.len() {
        // SAFETY: loads cover words 4*quad..4*quad+4 <= w of the row and of each plane segment, all inside the lengths check asserted.
        let (mut a, mut o) = unsafe {
            let lut = _mm256_setr_epi8(
                0, 1, 1, 2, 1, 2, 2, 3, 1, 2, 2, 3, 2, 3, 3, 4, 0, 1, 1, 2, 1, 2, 2, 3, 1, 2, 2, 3,
                2, 3, 3, 4,
            );
            let mask = _mm256_set1_epi8(0x0f);
            let zero = _mm256_setzero_si256();
            let mut acc = [zero; 5];
            let row_ptr = bits.as_ptr().add(row * stride).cast::<__m256i>();
            for quad in 0..quads {
                let x = _mm256_loadu_si256(row_ptr.add(quad));
                acc[4] = _mm256_add_epi64(acc[4], _mm256_sad_epu8(popcnt256(x, lut, mask), zero));
                for (k, acc) in acc.iter_mut().enumerate().take(4) {
                    let p =
                        _mm256_loadu_si256(planes.as_ptr().add(k * w).cast::<__m256i>().add(quad));
                    let both = _mm256_and_si256(x, p);
                    *acc =
                        _mm256_add_epi64(*acc, _mm256_sad_epu8(popcnt256(both, lut, mask), zero));
                }
            }
            let mut totals = [0u32; 5];
            for (acc, total) in acc.iter().zip(totals.iter_mut()) {
                let mut lanes = [0u64; 4];
                _mm256_storeu_si256(lanes.as_mut_ptr().cast::<__m256i>(), *acc);
                *total = lanes.iter().sum::<u64>() as u32;
            }
            ([totals[0], totals[1], totals[2], totals[3]], totals[4])
        };
        for j in quads * 4..w {
            let word = bits[row * stride + j];
            o += word.count_ones();
            for (k, acc) in a.iter_mut().enumerate() {
                *acc += (word & planes[k * w + j]).count_ones();
            }
        }
        ip[row] = a[0] + 2 * a[1] + 4 * a[2] + 8 * a[3];
        ones[row] = o;
    }
    _mm256_zeroupper()
}

#[cfg(target_arch = "x86_64")]
pub(crate) fn scan_popcnt(
    bits: &[u64],
    stride: usize,
    planes: &[u64],
    w: usize,
    ip: &mut [u32],
    ones: &mut [u32],
) {
    check(bits, stride, planes, w, ip, ones);
    if w == 0 {
        ip.fill(0);
        ones.fill(0);
        return;
    }
    if !std::arch::is_x86_feature_detected!("popcnt") {
        scan_scalar(bits, stride, planes, w, ip, ones);
        return;
    }
    // SAFETY: POPCNT was just detected and check asserted every slice length.
    unsafe { scan_popcnt_inner(bits, stride, planes, w, ip, ones) }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "popcnt")]
unsafe fn scan_popcnt_inner(
    bits: &[u64],
    stride: usize,
    planes: &[u64],
    w: usize,
    ip: &mut [u32],
    ones: &mut [u32],
) {
    let (p0, rest) = planes.split_at(w);
    let (p1, rest) = rest.split_at(w);
    let (p2, p3) = rest.split_at(w);
    for ((row, ip_out), ones_out) in bits.chunks_exact(stride).zip(ip).zip(ones) {
        let mut a = [0u32; 4];
        let mut o = 0u32;
        for j in 0..w {
            let word = row[j];
            o += word.count_ones();
            a[0] += (word & p0[j]).count_ones();
            a[1] += (word & p1[j]).count_ones();
            a[2] += (word & p2[j]).count_ones();
            a[3] += (word & p3[j]).count_ones();
        }
        *ip_out = a[0] + 2 * a[1] + 4 * a[2] + 8 * a[3];
        *ones_out = o;
    }
}
