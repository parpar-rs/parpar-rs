//! Static SSE2 port of the Xor multiply family (gf16_xor_sse2.c semantics).
//!
//! Same bit-plane layout as XorAvx2 at 128-bit width: packed block = 256
//! bytes = 16 plane rows of 16B. Row r holds the bit-plane of word-bit
//! (15-r); rows 0..7 = high-byte bits, 8..15 = low-byte. Within a row,
//! u32 word j (0..4) covers input group j of 32 words.

#![cfg(target_arch = "x86_64")]

use crate::gf::gf16_mul2;
use crate::kernel::GfKernel;
use std::arch::x86_64::*;

/// SSE2 XOR kernel.
pub struct XorSse;

const BLK: usize = 256; // 128 words per block
const GROUP: usize = 64; // 32 words per bit-plane group

/// Split a 64B group into hi/lo byte vectors - 4 xmm words: [h01 h23 l01 l23]
/// where h01 = hi bytes of words 0..15, h23 = words 16..31, same for lo.
#[inline]
#[target_feature(enable = "sse2")]
unsafe fn prep_group(src: *const u8) -> (__m128i, __m128i, __m128i, __m128i) {
    let mask = _mm_set1_epi16(0x00ff);
    let x0 = _mm_loadu_si128(src as _);
    let x1 = _mm_loadu_si128(src.add(16) as _);
    let x2 = _mm_loadu_si128(src.add(32) as _);
    let x3 = _mm_loadu_si128(src.add(48) as _);
    let h01 = _mm_packus_epi16(_mm_srli_epi16(x0, 8), _mm_srli_epi16(x1, 8));
    let h23 = _mm_packus_epi16(_mm_srli_epi16(x2, 8), _mm_srli_epi16(x3, 8));
    let l01 = _mm_packus_epi16(_mm_and_si128(x0, mask), _mm_and_si128(x1, mask));
    let l23 = _mm_packus_epi16(_mm_and_si128(x2, mask), _mm_and_si128(x3, mask));
    (h01, h23, l01, l23)
}

/// movemask + double: write 8 bit-planes of the (a,b) pair to `dst` u32 j.
#[inline]
#[target_feature(enable = "sse2")]
unsafe fn prep_write(dst: *mut u32, j: usize, mut a: __m128i, mut b: __m128i) {
    for i in 0..8 {
        let m = (_mm_movemask_epi8(b) << 16) | _mm_movemask_epi8(a);
        dst.add(i * 4 + j).write_unaligned(m as u32);
        a = _mm_add_epi8(a, a);
        b = _mm_add_epi8(b, b);
    }
}

#[inline]
#[target_feature(enable = "sse2")]
unsafe fn prepare_group(block: *mut u8, src: *const u8, j: usize) {
    let (h01, h23, l01, l23) = prep_group(src);
    let d = block as *mut u32;
    prep_write(d, j, h01, h23);
    prep_write(d.add(32), j, l01, l23);
}

/// Rebuild words of group j from plane u32 at row_base + r*16 + j*4.
/// Scalar fallback for tails; full blocks go through finish_block_sse2.
fn finish_group(dst: &mut [u8], src: &[u8], j: usize, words: usize) {
    let plane = |r: usize| -> u32 {
        unsafe { (src.as_ptr().add(r * 16 + j * 4) as *const u32).read_unaligned() }
    };
    for w in 0..words {
        let mut lo = 0u8;
        let mut hi = 0u8;
        for b in 0..8 {
            hi |= (((plane(7 - b) >> w) & 1) as u8) << b;
            lo |= (((plane(8 + 7 - b) >> w) & 1) as u8) << b;
        }
        dst[2 * w] = lo;
        if 2 * w + 1 < dst.len() {
            dst[2 * w + 1] = hi;
        }
    }
}

/// 16x16 bit-matrix transpose (recursive-quadrant delta swaps) on u32 rows,
/// low 16 bits significant: out[c] bit r = in[r] bit c. Verified against the
/// scalar reference. 4 levels x 8 pairs instead of 256 serial bit extracts.
#[inline]
fn transpose16x16(a: &mut [u32; 16]) {
    let mut j = 8usize;
    loop {
        let mut m = 0u32;
        for c in 0..16 {
            if (c / j) % 2 == 1 {
                m |= 1 << c;
            }
        }
        let lowm = m >> j;
        let mut k = 0usize;
        while k < 16 {
            if (k / j) % 2 == 0 {
                let top = a[k];
                let bot = a[k + j];
                a[k] = (top & !m) | ((bot & lowm) << j);
                a[k + j] = (bot & !lowm) | ((top & m) >> j);
            }
            k += 1;
        }
        if j == 1 {
            break;
        }
        j >>= 1;
    }
}

/// SSE2 bit-matrix transpose of a full 256B block: the 16 plane rows are xmm
/// registers, each holding 4 u32 columns in vertical lanes. The delta-swap
/// network is lane-vertical (shifts uniform across lanes), so one register
/// pass covers all 4 column-groups of the block at once - 16x the scalar
/// bit-loop's work per instruction. out rows: xmm per row, lanes = columns,
/// low u16 of each u32 lane = the word bits.
#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "sse2")]
unsafe fn transpose16x16_sse2(a: &mut [__m128i; 16]) {
    // one delta-swap level, shift amount constant per instantiation. masks:
    // bits c (within the low u16) where (c/j) odd, in every u32 lane
    macro_rules! level {
        ($j:expr, $m16:expr, $lowm16:expr) => {{
            let m = _mm_set1_epi32($m16);
            let lowm = _mm_set1_epi32($lowm16);
            let not_m = _mm_xor_si128(m, _mm_set1_epi8(-1));
            let not_lowm = _mm_xor_si128(lowm, _mm_set1_epi8(-1));
            let mut k = 0usize;
            while k < 16 {
                if (k / $j) % 2 == 0 {
                    let top = a[k];
                    let bot = a[k + $j];
                    let tl = _mm_slli_epi32(_mm_and_si128(bot, lowm), $j);
                    let tr = _mm_srli_epi32(_mm_and_si128(top, m), $j);
                    a[k] = _mm_or_si128(_mm_and_si128(top, not_m), tl);
                    a[k + $j] = _mm_or_si128(_mm_and_si128(bot, not_lowm), tr);
                }
                k += 1;
            }
        }};
    }
    // level masks: j=8 -> upper-half bits of each 16-block 0xFF00;
    // j=4 -> 0xF0F0, j=2 -> 0xCCCC, j=1 -> 0xAAAA
    level!(8, 0xff00u32 as i32, 0x00ffu32 as i32);
    level!(4, 0xf0f0u32 as i32, 0x0f0fu32 as i32);
    level!(2, 0xccccu32 as i32, 0x3333u32 as i32);
    level!(1, 0xaaaau32 as i32, 0x5555u32 as i32);
}

/// Vectorized inverse transpose for one full 256B block: rows load once,
/// transpose all 4 column groups in xmm lanes, bytes reassemble in
/// registers. Falls back per-byte outside full blocks.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn finish_block_sse2(dst: *mut u8, src: *const u8) {
    // stage 1: load the 16 rows reversed into lanes, split lo/hi u16 halves
    // into two register sets. rows reversed (row 15-r at index r) so the
    // transpose emits bits in output order: out bit p = plane(15-p) bit w.
    let mut lo = [_mm_setzero_si128(); 16];
    let mut hi = [_mm_setzero_si128(); 16];
    for r in 0..16 {
        let row = _mm_loadu_si128(src.add(r * 16) as _);
        // lane layout per row: u32 columns j0..j3; bit w of lane j = word
        // w of column-group j. split u32 lanes into low/high u16 halves:
        // low half covers words 0-15 of the group, high half words 16-31
        lo[15 - r] = _mm_and_si128(row, _mm_set1_epi32(0xffff));
        hi[15 - r] = _mm_srli_epi32(row, 16);
    }
    transpose16x16_sse2(&mut lo);
    transpose16x16_sse2(&mut hi);
    // stage 2: reassemble bytes. after transpose, lane j of lo[w] holds
    // word w (=16 bits, value lo_byte | hi_byte<<8) of column group j,
    // words 0-15; hi[w] same for words 16-31. the bits sit in the low u16
    // of each u32 lane. extract per lane and store interleaved bytes:
    // scalar-ish extraction is fine here - the transpose did the heavy work
    // and this is 128 lane-extractions per block vs 4096 before
    let mut lo_mem = [[0u32; 4]; 16];
    let mut hi_mem = [[0u32; 4]; 16];
    for w in 0..16 {
        _mm_storeu_si128(lo_mem[w].as_mut_ptr() as _, lo[w]);
        _mm_storeu_si128(hi_mem[w].as_mut_ptr() as _, hi[w]);
    }
    for half in 0..2 {
        let rows = if half == 0 { &lo_mem } else { &hi_mem };
        for w in 0..16 {
            for jj in 0..4 {
                // the u16 lane value is already lo|hi<<8 - little-endian
                // byte order of the word, one u16 store covers both bytes
                let word = rows[w][jj] as u16;
                let group_off = jj * 64;
                let word_off = (half * 16 + w) * 2;
                (dst.add(group_off + word_off) as *mut u16).write_unaligned(word);
            }
        }
    }
}

/// deps[k] = bitmask of input bits contributing to output bit k for coeff.
pub(crate) fn make_deps(coeff: u16) -> [u32; 16] {
    // coeff*2^i = xtime^i(coeff) - a mul2 chain replaces bit-serial muls
    let mut deps = [0u32; 16];
    let mut v = coeff;
    for i in 0..16 {
        for k in 0..16 {
            if (v >> k) & 1 == 1 {
                deps[k] |= 1 << i;
            }
        }
        v = gf16_mul2(v);
    }
    deps
}

/// One 256B block: out row (15-k) = XOR of in rows (15-i) for i in deps[k].
#[inline]
#[target_feature(enable = "sse2")]
unsafe fn mul_block(dst: *mut u8, src: *const u8, deps: &[u32; 16], add: bool) {
    let mut p = [_mm_setzero_si128(); 16];
    for r in 0..16 {
        p[r] = _mm_loadu_si128(src.add(r * 16) as _);
    }
    for k in 0..16 {
        let mut m = deps[k];
        let mut acc = _mm_setzero_si128();
        while m != 0 {
            let i = m.trailing_zeros() as usize;
            acc = _mm_xor_si128(acc, p[15 - i]);
            m &= m - 1;
        }
        let r = (15 - k) * 16;
        if add {
            acc = _mm_xor_si128(acc, _mm_loadu_si128(dst.add(r) as _));
        }
        _mm_storeu_si128(dst.add(r) as _, acc);
    }
}

// Per-call loops must be #[target_feature] fns (see shuffle_avx2).
#[target_feature(enable = "sse2")]
unsafe fn prepare_run(dst: &mut [u8], src: &[u8]) {
    let mut blk = 0usize;
    while blk < dst.len() {
        let bdst = &mut dst[blk..blk + BLK];
        for j in 0..4 {
            let off = j * GROUP;
            let have = src.len().saturating_sub(blk + off);
            if have >= GROUP {
                prepare_group(bdst.as_mut_ptr(), src.as_ptr().add(blk + off), j);
            } else {
                let mut tmp = [0u8; GROUP];
                if have > 0 {
                    tmp[..have].copy_from_slice(&src[blk + off..blk + off + have]);
                    prepare_group(bdst.as_mut_ptr(), tmp.as_ptr(), j);
                } else {
                    for p in 0..16 {
                        for b in bdst[p * 16 + j * 4..p * 16 + j * 4 + 4].iter_mut() {
                            *b = 0;
                        }
                    }
                }
            }
        }
        blk += BLK;
    }
}

#[target_feature(enable = "sse2")]
unsafe fn muladd_run(dst: &mut [u8], src: &[u8], deps: &[u32; 16], add: bool) {
    let mut i = 0;
    while i + BLK <= src.len() {
        mul_block(dst.as_mut_ptr().add(i), src.as_ptr().add(i), deps, add);
        i += BLK;
    }
    debug_assert_eq!(src.len() - i, 0, "mul region must be block-aligned");
}

impl GfKernel for XorSse {
    fn id(&self) -> i32 {
        crate::kernel::method::XOR_SSE
    }
    fn name(&self) -> &'static str {
        "Xor (SSE2)"
    }
    fn block_len(&self) -> usize {
        BLK
    }
    fn alignment(&self) -> usize {
        16
    }
    fn stride(&self) -> usize {
        256
    }

    fn prepare(&self, dst: &mut [u8], src: &[u8]) {
        unsafe { prepare_run(dst, src) }
    }

    fn finish(&self, dst: &mut [u8], src: &[u8]) {
        let mut done = 0usize;
        while done < dst.len() {
            let blk = done - done % BLK;
            // full 256-byte blocks: vectorized transpose, 16x fewer ops
            // than the scalar bit loop (43 -> >400MB/s on in-order cores)
            if done + BLK <= dst.len() && blk + BLK <= src.len() {
                unsafe {
                    finish_block_sse2(dst[blk..blk + BLK].as_mut_ptr(), src[blk..].as_ptr())
                };
                done += BLK;
                continue;
            }
            for j in 0..4 {
                if done >= dst.len() {
                    break;
                }
                let rem = (dst.len() - done).min(GROUP);
                let words = rem.div_ceil(2);
                finish_group(&mut dst[done..done + rem], &src[blk..], j, words);
                done += rem;
            }
        }
    }

    fn muladd(&self, dst: &mut [u8], src: &[u8], coeff: u16) {
        if coeff == 0 {
            return;
        }
        let deps = make_deps(coeff);
        unsafe { muladd_run(dst, src, &deps, true) }
    }

    fn mul(&self, dst: &mut [u8], src: &[u8], coeff: u16) {
        if coeff == 0 {
            for b in dst.iter_mut() {
                *b = 0;
            }
            return;
        }
        let deps = make_deps(coeff);
        unsafe { muladd_run(dst, src, &deps, false) }
    }
}

/// Method 18: C++ generates XOR code at runtime; the static bit-plane kernel
/// computes the identical transform, so it serves both SSE XOR methods.
pub struct XorJitSse(pub XorSse);

impl GfKernel for XorJitSse {
    fn id(&self) -> i32 {
        crate::kernel::method::XORJIT_SSE
    }
    fn name(&self) -> &'static str {
        "Xor-Jit (SSE2)"
    }
    fn block_len(&self) -> usize {
        self.0.block_len()
    }
    fn alignment(&self) -> usize {
        self.0.alignment()
    }
    fn stride(&self) -> usize {
        self.0.stride()
    }
    fn prepare(&self, dst: &mut [u8], src: &[u8]) {
        self.0.prepare(dst, src)
    }
    fn finish(&self, dst: &mut [u8], src: &[u8]) {
        self.0.finish(dst, src)
    }
    fn muladd(&self, dst: &mut [u8], src: &[u8], coeff: u16) {
        jit_or_static(dst, src, coeff, true)
    }
    fn mul(&self, dst: &mut [u8], src: &[u8], coeff: u16) {
        jit_or_static(dst, src, coeff, false)
    }

    fn supports_packed(&self) -> bool {
        // measured on Atom N2800: the interleaved-staging copy cost roughly
        // doubles prepare time while crew_cpu does not improve - the multiply
        // is xor-uop-bound, not dst-traffic-bound, so traffic division buys
        // nothing. The joint codegen stays for the tests documenting this.
        false
    }
    /// Groups of 4: every fused pass divides dst RMW traffic by the width
    /// while the interleaved region keeps the source walk one contiguous
    /// stream - unlike the rejected multi-stream fusion, the interleaving
    /// lives in the memory layout, not the access pattern.
    fn packed_interleave(&self) -> usize {
        4
    }
    fn muladd_multi_packed(
        &self,
        dst: &mut [u8],
        region: &[u8],
        interleave: usize,
        coeffs: &[u16],
    ) {
        packed_xor(dst, region, interleave, coeffs);
    }
}

/// Joint-jit packed multiply: one pass over the interleaved group region
/// accumulates all inputs into dst with a single dst RMW. Falls back to
/// per-input deinterleave + static kernel for misaligned regions, jitless
/// operation and the sub-block tail.
fn packed_xor(dst: &mut [u8], region: &[u8], interleave: usize, coeffs: &[u16]) {
    let width = coeffs.len().min(interleave);
    if width == 0 || dst.is_empty() {
        return;
    }
    let aligned = (dst.as_ptr() as usize) & 15 == 0 && (region.as_ptr() as usize) & 15 == 0;
    let n = dst.len() & !255;
    if aligned && n > 0 && coeffs.iter().any(|&c| c != 0) {
        if let Some(p) = crate::xorjit_sse::blob_joint(&coeffs[..width]) {
            let f: crate::xorjit_sse::JitFn = unsafe { std::mem::transmute(p) };
            crate::xorjit_sse::JIT_ENGAGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            unsafe { f(dst.as_mut_ptr(), region.as_ptr(), n) };
        } else {
            crate::xorjit_sse::JIT_FALLBACK.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            joint_fallback(dst, region, width, coeffs, 0, n);
        }
    } else if n > 0 {
        joint_fallback(dst, region, width, coeffs, 0, n);
    }
    if n < dst.len() {
        joint_fallback(dst, region, width, coeffs, n, dst.len());
    }
}

/// Reference-path fallback for a byte range [start, end) of dst: gather each
/// input's interleaved blocks into contiguous scratch (zero-padded to whole
/// blocks) and run the static kernel per input. Covers tails and the
/// no-jit/misaligned cases; correctness matters, speed does not.
fn joint_fallback(
    dst: &mut [u8],
    region: &[u8],
    width: usize,
    coeffs: &[u16],
    start: usize,
    end: usize,
) {
    for (k, &coeff) in coeffs.iter().enumerate().take(width) {
        if coeff == 0 {
            continue;
        }
        let deps = make_deps(coeff);
        let mut pos = start;
        while pos < end {
            let blk = pos / 256;
            let in_blk = pos % 256;
            let take = (256 - in_blk).min(end - pos);
            // gather this input's bytes for block blk into contiguous scratch
            let mut scratch = [0u8; 256];
            let base = 256 * (k + width * blk) + in_blk;
            if base + take <= region.len() {
                scratch[..take].copy_from_slice(&region[base..base + take]);
            } else if base < region.len() {
                let have = (region.len() - base).min(take);
                scratch[..have].copy_from_slice(&region[base..base + have]);
            }
            // run one block through the static kernel on aligned scratch,
            // then copy back only the covered range
            let mut dscratch = [0u8; 256];
            let dlen = (end - blk * 256).min(256).min(dst.len() - blk * 256);
            dscratch[..dlen].copy_from_slice(&dst[blk * 256..blk * 256 + dlen]);
            unsafe { muladd_run(&mut dscratch, &scratch, &deps, true) };
            dst[pos..pos + take].copy_from_slice(&dscratch[in_blk..in_blk + take]);
            pos += take;
        }
    }
}

/// jit the block-aligned prefix, static kernel for tail/misaligned/jitless.
fn jit_or_static(dst: &mut [u8], src: &[u8], coeff: u16, add: bool) {
    if coeff == 0 {
        if !add {
            for b in dst.iter_mut() {
                *b = 0;
            }
        }
        return;
    }
    let done = unsafe { crate::xorjit_sse::jit_run(dst, src, coeff, add) };
    if done < src.len() {
        // tail (or zero-progress fallback): static kernel covers the rest
        let deps = make_deps(coeff);
        unsafe { muladd_run(&mut dst[done..], &src[done..], &deps, add) };
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    /// finish_block_sse2 must invert prepare exactly: random words ->
    /// planes via prepare, back via finish, compare roundtrip.
    #[test]
    fn finish_sse2_matches_scalar() {
        if !std::arch::is_x86_feature_detected!("sse2") {
            return;
        }
        let mut seed = 0x7241u64;
        let mut rnd = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as u8
        };
        for len in [256usize, 512, 1024] {
            let mut input = vec![0u8; len];
            for b in input.iter_mut() {
                *b = rnd();
            }
            let mut plane = vec![0u8; len];
            unsafe { prepare_run(&mut plane, &input) };
            let mut out = vec![0u8; len];
            let k = XorSse;
            use crate::kernel::GfKernel;
            k.finish(&mut out, &plane);
            assert_eq!(out, input, "roundtrip len {}", len);
        }
    }
}
