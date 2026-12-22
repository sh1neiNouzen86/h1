pub(crate) fn scan(
    bits: &[u64],
    stride: usize,
    planes: &[u64],
    w: usize,
    ip: &mut [u32],
    ones: &mut [u32],
) {
    scan_scalar(bits, stride, planes, w, ip, ones)
}

pub(crate) fn scan_scalar(
    bits: &[u64],
    stride: usize,
    planes: &[u64],
    w: usize,
    ip: &mut [u32],
    ones: &mut [u32],
) {
    debug_assert_eq!(bits.len(), ip.len() * stride);
    debug_assert_eq!(ones.len(), ip.len());
    debug_assert!(planes.len() >= 4 * w);
    debug_assert!(stride >= w);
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
