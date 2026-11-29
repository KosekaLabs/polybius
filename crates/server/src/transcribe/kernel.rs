//! The ternary product itself: a frame's inputs rounded to eight bits per run of 128 (each run its own scale), times a
//! ternary matrix kept packed as it comes (five base-3 digits a byte, a scale per row and 128 inputs). Each row is
//! unpacked once into eight-bit digits (-1, 0 or 1), then multiplied with every frame in whole numbers: on a processor
//! with AVX2, 32 digits at a time (`sign` makes each product, as the digit is only a sign or zero), four frames at once;
//! elsewhere, plainly. A run's sums are whole and exact; only the order its scaled sums are added in differs between
//! the two ways (within a float's rounding).

/// Inputs per scale, of the activations and of the weights alike.
pub const GROUP: usize = 128;

/// Each byte's five digits, less one (-1, 0 or 1), least significant first.
static DIGITS: std::sync::LazyLock<[[i8; 5]; 243]> = std::sync::LazyLock::new(|| {
    let mut table = [[0; 5]; 243];
    for (byte, digits) in table.iter_mut().enumerate() {
        let mut b = byte;
        for digit in digits.iter_mut() {
            *digit = (b % 3) as i8 - 1;
            b /= 3;
        }
    }
    table
});

/// Frames rounded to eight bits: `values` `[frames, inputs]`, a scale per frame and run of 128 (`absmax / 127`).
pub struct Quantized {
    pub values: Vec<i8>,
    pub scales: Vec<f32>,
    pub frames: usize,
    pub inputs: usize,
}

/// `x` `[frames, inputs]` (row-major) rounded, each run of 128 of a frame with its own scale, half to even.
pub fn quantize(x: &[f32], inputs: usize) -> Quantized {
    let frames = x.len() / inputs;
    let mut values = vec![0_i8; x.len()];
    let mut scales = Vec::with_capacity(x.len() / GROUP);
    for (run, out) in x.as_chunks::<GROUP>().0.iter().zip(values.as_chunks_mut::<GROUP>().0) {
        let s = run.iter().fold(0.0_f32, |m, a| m.max(a.abs())).max(1e-5) / 127.0;
        for (a, q) in run.iter().zip(out) {
            *q = (*a / s).round_ties_even().clamp(-128.0, 127.0) as i8;
        }
        scales.push(s);
    }
    Quantized { values, scales, frames, inputs }
}

/// The row `r` of a packed matrix as digits, into `into` (`inputs` long).
fn unpack_row(packed: &[u8], inputs: usize, r: usize, into: &mut [i8]) {
    let row_bytes = inputs.div_ceil(5);
    let digits = &*DIGITS;
    for (i, &byte) in packed[r * row_bytes..(r + 1) * row_bytes].iter().enumerate() {
        let d = &digits[usize::from(byte).min(242)];
        let at = i * 5;
        let take = (inputs - at).min(5);
        into[at..at + take].copy_from_slice(&d[..take]);
    }
}

/// The whole sum of a run of 128: each input times its digit.
fn run_sum_plain(q: &[i8], w: &[i8]) -> i32 {
    q.iter().zip(w).map(|(&a, &b)| i32::from(a) * i32::from(b)).sum()
}

/// One row of digits `w` (its scales `ws`, one per run) times every frame of `x`, into `out` (a value per frame).
fn row_plain(w: &[i8], ws: &[f32], x: &Quantized, out: &mut [f32]) {
    let (inputs, groups) = (x.inputs, x.inputs / GROUP);
    for (f, o) in out.iter_mut().enumerate() {
        let q = &x.values[f * inputs..(f + 1) * inputs];
        let qs = &x.scales[f * groups..(f + 1) * groups];
        let mut sum = 0.0_f32;
        for g in 0..groups {
            let whole = run_sum_plain(&q[g * GROUP..(g + 1) * GROUP], &w[g * GROUP..(g + 1) * GROUP]);
            sum += whole as f32 * (qs[g] * ws[g]);
        }
        *o = sum;
    }
}

/// As `row_plain`, with AVX2: four frames at a time, so that each run of the row is loaded once for the four, and
/// a run's whole sums are scaled into eight lanes of floats, added up across the lanes only once a frame is done.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn row_avx2(w: &[i8], ws: &[f32], x: &Quantized, out: &mut [f32]) {
    use std::arch::x86_64::*;
    let (inputs, groups, frames) = (x.inputs, x.inputs / GROUP, x.frames);
    assert!(w.len() >= inputs && ws.len() >= groups && out.len() >= frames && x.values.len() >= frames * inputs);
    #[target_feature(enable = "avx2")]
    fn hsum(v: __m256) -> f32 {
        let half = _mm_add_ps(_mm256_castps256_ps128(v), _mm256_extractf128_ps(v, 1));
        let half = _mm_add_ps(half, _mm_movehl_ps(half, half));
        _mm_cvtss_f32(_mm_add_ss(half, _mm_shuffle_ps(half, half, 1)))
    }
    unsafe {
        let ones8 = _mm256_set1_epi8(1);
        let ones16 = _mm256_set1_epi16(1);
        let (wp, qp) = (w.as_ptr(), x.values.as_ptr());
        // (a times b's sign: a times b, as b is -1, 0 or 1; then pairs added into 16 bits, at most 4 x 2 x 128.)
        let part = |a: __m256i, b: __m256i| _mm256_maddubs_epi16(ones8, _mm256_sign_epi8(a, b));
        let mut f = 0;
        while f + 4 <= frames {
            let mut acc = [_mm256_setzero_ps(); 4];
            for g in 0..groups {
                let mut sums = [_mm256_setzero_si256(); 4];
                for k in 0..GROUP / 32 {
                    let b = _mm256_loadu_si256(wp.add(g * GROUP + 32 * k) as *const __m256i);
                    for (j, sum) in sums.iter_mut().enumerate() {
                        let a = _mm256_loadu_si256(qp.add((f + j) * inputs + g * GROUP + 32 * k) as *const __m256i);
                        *sum = _mm256_add_epi16(*sum, part(a, b));
                    }
                }
                for (j, (sum, acc)) in sums.iter().zip(acc.iter_mut()).enumerate() {
                    let scale = _mm256_set1_ps(*x.scales.get_unchecked((f + j) * groups + g) * *ws.get_unchecked(g));
                    *acc = _mm256_fmadd_ps(_mm256_cvtepi32_ps(_mm256_madd_epi16(*sum, ones16)), scale, *acc);
                }
            }
            for (j, acc) in acc.iter().enumerate() {
                *out.get_unchecked_mut(f + j) = hsum(*acc);
            }
            f += 4;
        }
        while f < frames {
            let mut acc = _mm256_setzero_ps();
            for g in 0..groups {
                let mut sum = _mm256_setzero_si256();
                for k in 0..GROUP / 32 {
                    let b = _mm256_loadu_si256(wp.add(g * GROUP + 32 * k) as *const __m256i);
                    let a = _mm256_loadu_si256(qp.add(f * inputs + g * GROUP + 32 * k) as *const __m256i);
                    sum = _mm256_add_epi16(sum, part(a, b));
                }
                let scale = _mm256_set1_ps(*x.scales.get_unchecked(f * groups + g) * *ws.get_unchecked(g));
                acc = _mm256_fmadd_ps(_mm256_cvtepi32_ps(_mm256_madd_epi16(sum, ones16)), scale, acc);
            }
            *out.get_unchecked_mut(f) = hsum(acc);
            f += 1;
        }
    }
}

/// Whether this processor has AVX2 and FMA.
fn avx2() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        static HAS: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
            std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma")
        });
        *HAS
    }
    #[cfg(not(target_arch = "x86_64"))]
    false
}

/// `x` times the packed matrix (`out` rows of `inputs`, `scales` a row's per 128), transposed: `[frames, out]`,
/// rows shared out between `threads`.
pub fn product(x: &Quantized, packed: &[u8], scales: &[f32], out: usize, threads: usize) -> Vec<f32> {
    let (frames, inputs) = (x.frames, x.inputs);
    assert!(inputs % GROUP == 0, "inputs in whole runs of {GROUP}");
    let groups = inputs / GROUP;
    let fast = avx2();
    let mut result = vec![0.0_f32; frames * out];
    let per = out.div_ceil(threads.max(1));
    // Each thread its rows, each row a column of the result: written to a block of its own, then put in place.
    let blocks: Vec<Vec<f32>> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..out.div_ceil(per))
            .map(|t| {
                s.spawn(move || {
                    let rows = t * per..((t + 1) * per).min(out);
                    let mut block = vec![0.0_f32; rows.len() * frames];
                    let mut w = vec![0_i8; inputs];
                    for (n, r) in rows.enumerate() {
                        unpack_row(packed, inputs, r, &mut w);
                        let ws = &scales[r * groups..(r + 1) * groups];
                        let column = &mut block[n * frames..(n + 1) * frames];
                        #[cfg(target_arch = "x86_64")]
                        if fast {
                            unsafe { row_avx2(&w, ws, x, column) };
                            continue;
                        }
                        row_plain(&w, ws, x, column);
                    }
                    block
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().expect("a thread of the product")).collect()
    });
    for (t, block) in blocks.iter().enumerate() {
        let first = t * per;
        for (n, column) in block.chunks_exact(frames).enumerate() {
            for (f, v) in column.iter().enumerate() {
                result[f * out + first + n] = *v;
            }
        }
    }
    let _ = fast;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_ways_agree() {
        let inputs = 256;
        for frames in [1, 3, 4, 7, 9] {
            let x: Vec<f32> = (0..frames * inputs).map(|i| ((i * 37 % 101) as f32 - 50.0) / 7.0).collect();
            let q = quantize(&x, inputs);
            let packed: Vec<u8> = (0..5 * inputs.div_ceil(5)).map(|i| (i * 89 % 243) as u8).collect();
            let scales: Vec<f32> = (0..5 * inputs / GROUP).map(|i| 0.25 + i as f32 / 16.0).collect();
            let mut w = vec![0_i8; inputs];
            for r in 0..5 {
                unpack_row(&packed, inputs, r, &mut w);
                let ws = &scales[r * inputs / GROUP..(r + 1) * inputs / GROUP];
                let mut plain = vec![0.0; frames];
                row_plain(&w, ws, &q, &mut plain);
                #[cfg(target_arch = "x86_64")]
                if avx2() {
                    let mut fast = vec![0.0; frames];
                    unsafe { row_avx2(&w, ws, &q, &mut fast) };
                    for (a, b) in plain.iter().zip(&fast) {
                        assert!((a - b).abs() <= 1e-4 * a.abs().max(1.0), "{a} vs {b}");
                    }
                }
            }
            let got = product(&q, &packed, &scales, 5, 2);
            assert_eq!(got.len(), 5 * frames);
        }
    }
}
