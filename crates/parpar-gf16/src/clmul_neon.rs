//! NEON CLMul kernel (aarch64, +pmull) - port of gf16_clmul_neon.c /
//! gf16_clmul_neon_base.h / gf16_clmul_neon.h.
//!
//! Packed block: 32 bytes covering 16 u16 words in natural byte order
//! (same layout as ShuffleNeon - vld2q deinterleaves at load time).
//!
//! Multiply: coefficient c and word w decompose as c_lo + c_hi*x^8 and
//! w_lo + w_hi*x^8; the 16-bit polynomial products come from PMULL on
//! lo/hi/mid (Karatsuba) byte pairs, then Barrett-reduce mod 0x1100b.

#![cfg(target_arch = "aarch64")]

use crate::gf::gf16_mul;
use crate::kernel::GfKernel;
use std::arch::aarch64::*;

pub struct ClmulNeon;

const BLK: usize = 32; // packed block: 16 u16 words
/// Inputs per block-interleaved packed pass. On Neoverse-N1, width-32
/// expanded passes measured fastest overall while staying well inside the
/// coefficient/register working set; wider widths remain experiment controls.
pub(crate) const PACKED_INTERLEAVE: usize = 32;
pub(crate) const MAX_PACKED_INTERLEAVE: usize = 64;

fn configured_packed_interleave() -> usize {
    static WIDTH: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *WIDTH.get_or_init(|| {
        std::env::var("PARPAR_PACKED_WIDTH")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|&w| (1..=MAX_PACKED_INTERLEAVE).contains(&w))
            .unwrap_or_else(|| {
                // Explicitly opting out of expanded input preserves the old
                // width-16 canonical shape for A/B diagnostics.
                if std::env::var("PARPAR_EXPANDED_INPUT")
                    .map(|v| v == "0")
                    .unwrap_or(false)
                {
                    16
                } else if crate::is_apple_arm() {
                    // Apple's large per-core L2 keeps a 64-input round window
                    // resident, and the wider fused pass halves output sweeps
                    // versus the reference-sized width.
                    MAX_PACKED_INTERLEAVE
                } else {
                    PACKED_INTERLEAVE
                }
            })
    })
}

#[inline]
unsafe fn veor_p8(a: poly8x8_t, b: poly8x8_t) -> poly8x8_t {
    vreinterpret_p8_u8(veor_u8(vreinterpret_u8_p8(a), vreinterpret_u8_p8(b)))
}
#[inline]
unsafe fn veorq_p8(a: poly8x16_t, b: poly8x16_t) -> poly8x16_t {
    vreinterpretq_p8_u8(veorq_u8(vreinterpretq_u8_p8(a), vreinterpretq_u8_p8(b)))
}
#[inline]
unsafe fn veorq_p16(a: poly16x8_t, b: poly16x8_t) -> poly16x8_t {
    vreinterpretq_p16_u16(veorq_u16(
        vreinterpretq_u16_p16(a),
        vreinterpretq_u16_p16(b),
    ))
}
#[inline]
unsafe fn eor3q_u8(a: uint8x16_t, b: uint8x16_t, c: uint8x16_t) -> uint8x16_t {
    veorq_u8(a, veorq_u8(b, c))
}

/// Three-way XOR. The SHA3 form is runtime-dispatched through ClmulSha3;
/// `.arch_extension` is needed because the enclosing compilation target does
/// not enable the ISA extension globally.
#[inline(always)]
unsafe fn xor3q_u8<const SHA3: bool>(
    a: uint8x16_t,
    b: uint8x16_t,
    c: uint8x16_t,
) -> uint8x16_t {
    if SHA3 {
        let out: uint8x16_t;
        std::arch::asm!(
            ".arch_extension sha3\n\
             eor3 {out:v}.16b, {a:v}.16b, {b:v}.16b, {c:v}.16b\n\
             .arch_extension nosha3",
            out = out(vreg) out,
            a = in(vreg) a,
            b = in(vreg) b,
            c = in(vreg) c,
            options(nomem, nostack)
        );
        out
    } else {
        eor3q_u8(a, b, c)
    }
}

/// Accumulate one polynomial product. Apple cores macro-fuse an adjacent
/// PMULL+EOR pair when the EOR overwrites the product register, so keep that
/// exact operand shape inside one asm block instead of letting the scheduler
/// separate or rewrite it across the six independent accumulator chains.
#[inline(always)]
unsafe fn pmacl_p8<const SHA3: bool>(
    sum: poly16x8_t,
    a: poly8x8_t,
    b: poly8x8_t,
) -> poly16x8_t {
    if SHA3 {
        let out: poly16x8_t;
        std::arch::asm!(
            "pmull {out:v}.8h, {a:v}.8b, {b:v}.8b\n\
             eor {out:v}.16b, {out:v}.16b, {sum:v}.16b",
            out = out(vreg) out,
            a = in(vreg) a,
            b = in(vreg) b,
            sum = in(vreg) sum,
            options(nomem, nostack)
        );
        out
    } else {
        veorq_p16(sum, vmull_p8(a, b))
    }
}

/// Q-register low-half PMULL accumulation with the same fusion-preserving
/// shape as pmacl_p8.
#[inline(always)]
unsafe fn pmaclq_lo<const SHA3: bool>(
    sum: poly16x8_t,
    a: poly8x16_t,
    b: poly8x16_t,
) -> poly16x8_t {
    if SHA3 {
        let out: poly16x8_t;
        std::arch::asm!(
            "pmull {out:v}.8h, {a:v}.8b, {b:v}.8b\n\
             eor {out:v}.16b, {out:v}.16b, {sum:v}.16b",
            out = out(vreg) out,
            a = in(vreg) a,
            b = in(vreg) b,
            sum = in(vreg) sum,
            options(nomem, nostack)
        );
        out
    } else {
        veorq_p16(sum, vmull_p8(vget_low_p8(a), vget_low_p8(b)))
    }
}

/// Q-register high-half PMULL accumulation. The Apple SHA3 path keeps the
/// PMULL2+EOR pair adjacent for macro-fusion.
#[inline(always)]
unsafe fn pmaclq_hi<const SHA3: bool>(
    sum: poly16x8_t,
    a: poly8x16_t,
    b: poly8x16_t,
) -> poly16x8_t {
    if SHA3 {
        let out: poly16x8_t;
        std::arch::asm!(
            "pmull2 {out:v}.8h, {a:v}.16b, {b:v}.16b\n\
             eor {out:v}.16b, {out:v}.16b, {sum:v}.16b",
            out = out(vreg) out,
            a = in(vreg) a,
            b = in(vreg) b,
            sum = in(vreg) sum,
            options(nomem, nostack)
        );
        out
    } else {
        veorq_p16(sum, vmull_high_p8(a, b))
    }
}

/// Per-coefficient broadcast vectors: [c_lo, c_hi, c_lo^c_hi].
#[derive(Clone, Copy)]
pub(crate) struct Coeffs([poly8x8_t; 3]);

#[inline]
#[target_feature(enable = "neon")]
pub(crate) unsafe fn make_coeffs(val: u16) -> Coeffs {
    let lo = vdup_n_p8((val & 0xff) as u8);
    let hi = vdup_n_p8((val >> 8) as u8);
    Coeffs([lo, hi, veor_p8(lo, hi)])
}

/// Q-register coefficient broadcast used by the Apple/SHA3 round. Unlike
/// Neoverse-N1, Apple cores do not pay an extra uop penalty for PMULL2, so
/// one 32-byte LD2 plus high-half multiplies is strictly less instruction
/// traffic than two 16-byte LD2s.
#[derive(Clone, Copy)]
struct CoeffsQ([poly8x16_t; 3]);

#[inline]
#[target_feature(enable = "neon")]
unsafe fn make_coeffs_q(val: u16) -> CoeffsQ {
    let lo = vdupq_n_p8((val & 0xff) as u8);
    let hi = vdupq_n_p8((val >> 8) as u8);
    CoeffsQ([lo, hi, veorq_p8(lo, hi)])
}

#[inline]
#[target_feature(enable = "neon")]
unsafe fn reduction<const SHA3: bool>(
    low1: &mut poly16x8_t,
    low2: &mut poly16x8_t,
    mid1: poly16x8_t,
    mid2: poly16x8_t,
    high1: &mut poly16x8_t,
    high2: &mut poly16x8_t,
) {
    // put data in proper form
    let hb = vreinterpretq_u8_p16(*high1);
    let hb2 = vreinterpretq_u8_p16(*high2);
    let mut hib0 = vuzp1q_u8(hb, hb2);
    let hib1 = vuzp2q_u8(hb, hb2);
    let lb = vreinterpretq_u8_p16(*low1);
    let lb2 = vreinterpretq_u8_p16(*low2);
    let lob0 = vuzp1q_u8(lb, lb2);
    let mut lob1 = vuzp2q_u8(lb, lb2);
    let mb = vreinterpretq_u8_p16(mid1);
    let mb2 = vreinterpretq_u8_p16(mid2);
    let mib0 = vuzp1q_u8(mb, mb2);
    let mib1 = vuzp2q_u8(mb, mb2);

    // merge mid into high/low
    let libytes = veorq_u8(hib0, lob1);
    lob1 = xor3q_u8::<SHA3>(libytes, lob0, mib0);
    hib0 = xor3q_u8::<SHA3>(libytes, hib1, mib1);

    // Barrett reduction; first reduction coefficient is 0x1111a,
    // multiply hibytes by 0x11110
    let mut th0 = vsriq_n_u8::<4>(vshlq_n_u8::<4>(hib1), hib0);
    let mut th1 = veorq_u8(hib1, vshrq_n_u8::<4>(hib1));
    th0 = xor3q_u8::<SHA3>(th0, th1, hib0);

    // subsequent polynomial multiplication doesn't need the low bits of
    // th0 to be correct, so trim these now for a shorter dep chain. Without
    // SHA3, compute th0_hi3 ^= th0_hi3 >> 2 in one table op; with SHA3 the
    // final three-way merge uses the unmodified th0_hi3 >> 2 term.
    let mut th0_hi3 = vshrq_n_u8::<5>(th0);
    let th0_hi1 = if SHA3 { vshrq_n_u8::<2>(th0_hi3) } else { th0_hi3 };
    if !SHA3 {
        th0_hi3 = vqtbl1q_u8(
            vld1q_u8([0, 1, 2, 3, 5, 4, 7, 6, 0, 0, 0, 0, 0, 0, 0, 0].as_ptr()),
            th0_hi3,
        );
    }

    // mul by 0x1a => we only care about upper byte
    th0 = veorq_u8(th0, vshrq_n_u8::<5>(hib1));

    // multiply by polynomial: 0x100b
    let red_l = vdupq_n_p8(0x0b);
    let h1_new = vsliq_n_u8::<4>(th0_hi3, th0);
    th1 = vreinterpretq_u8_p8(vmulq_p8(vreinterpretq_p8_u8(th1), red_l));
    let h0_new = vreinterpretq_u8_p8(vmulq_p8(vreinterpretq_p8_u8(th0), red_l));

    *low1 = vreinterpretq_p16_u8(lob0);
    *low2 = vreinterpretq_p16_u8(h0_new);
    *high1 = vreinterpretq_p16_u8(if SHA3 {
        xor3q_u8::<true>(h1_new, th0_hi1, th1)
    } else {
        veorq_u8(h1_new, th1)
    });
    *high2 = vreinterpretq_p16_u8(lob1);
}

#[inline]
#[target_feature(enable = "neon")]
pub(crate) unsafe fn muladd_block(dst: *mut u8, src: *const u8, c: &Coeffs, add: bool) {
    // Two 16-byte half-block LD2s expose the upper eight words as ordinary
    // low-half PMULL operands. On Neoverse-N1 this avoids PMULL2's second
    // V0-only uop without paying for high-half extraction instructions.
    let data_lo = vld2_p8(src);
    let data_hi = vld2_p8(src.add(16));
    let mid_lo = veor_p8(data_lo.0, data_lo.1);
    let mid_hi = veor_p8(data_hi.0, data_hi.1);

    let mut low1 = vmull_p8(data_lo.0, c.0[0]);
    let mut low2 = vmull_p8(data_hi.0, c.0[0]);
    let mid1 = vmull_p8(mid_lo, c.0[2]);
    let mid2 = vmull_p8(mid_hi, c.0[2]);
    let mut high1 = vmull_p8(data_lo.1, c.0[1]);
    let mut high2 = vmull_p8(data_hi.1, c.0[1]);

    reduction::<false>(&mut low1, &mut low2, mid1, mid2, &mut high1, &mut high2);

    let r0 = vreinterpretq_u8_p16(veorq_p16(low1, low2));
    let r1 = vreinterpretq_u8_p16(veorq_p16(high1, high2));
    if add {
        let d = vld2q_u8(dst);
        vst2q_u8(dst, uint8x16x2_t(veorq_u8(r0, d.0), veorq_u8(r1, d.1)));
    } else {
        vst2q_u8(dst, uint8x16x2_t(r0, r1));
    }
}

/// First-src round: fresh pmull accumulators for one 32B block.
/// In the expanded representation each source block is three contiguous
/// 16-byte planes (low bytes, high bytes, low^high), so the hot loop only
/// loads and multiplies; the canonical representation deinterleaves and
/// forms the Karatsuba middle plane here instead.
#[inline]
#[target_feature(enable = "neon")]
#[allow(clippy::type_complexity)]
unsafe fn round1<const EXPANDED: bool>(
    src: *const u8,
    c: &Coeffs,
) -> (
    poly16x8_t,
    poly16x8_t,
    poly16x8_t,
    poly16x8_t,
    poly16x8_t,
    poly16x8_t,
) {
    let (lo0, lo1, hi0, hi1, midlo, midhi) = if EXPANDED {
        (
            vld1_p8(src),
            vld1_p8(src.add(8)),
            vld1_p8(src.add(16)),
            vld1_p8(src.add(24)),
            vld1_p8(src.add(32)),
            vld1_p8(src.add(40)),
        )
    } else {
        let data_lo = vld2_p8(src);
        let data_hi = vld2_p8(src.add(16));
        (
            data_lo.0,
            data_hi.0,
            data_lo.1,
            data_hi.1,
            veor_p8(data_lo.0, data_lo.1),
            veor_p8(data_hi.0, data_hi.1),
        )
    };
    (
        vmull_p8(lo0, c.0[0]),
        vmull_p8(lo1, c.0[0]),
        vmull_p8(midlo, c.0[2]),
        vmull_p8(midhi, c.0[2]),
        vmull_p8(hi0, c.0[1]),
        vmull_p8(hi1, c.0[1]),
    )
}

/// Accumulate-src round (pmacl): XOR the products into live accumulators.
#[inline]
#[target_feature(enable = "neon")]
#[allow(clippy::too_many_arguments)]
unsafe fn round<const EXPANDED: bool, const SHA3: bool>(
    low1: &mut poly16x8_t,
    low2: &mut poly16x8_t,
    mid1: &mut poly16x8_t,
    mid2: &mut poly16x8_t,
    high1: &mut poly16x8_t,
    high2: &mut poly16x8_t,
    src: *const u8,
    c: &Coeffs,
) {
    let (lo0, lo1, hi0, hi1, midlo, midhi) = if EXPANDED {
        (
            vld1_p8(src),
            vld1_p8(src.add(8)),
            vld1_p8(src.add(16)),
            vld1_p8(src.add(24)),
            vld1_p8(src.add(32)),
            vld1_p8(src.add(40)),
        )
    } else {
        let data_lo = vld2_p8(src);
        let data_hi = vld2_p8(src.add(16));
        (
            data_lo.0,
            data_hi.0,
            data_lo.1,
            data_hi.1,
            veor_p8(data_lo.0, data_lo.1),
            veor_p8(data_hi.0, data_hi.1),
        )
    };
    *low1 = pmacl_p8::<SHA3>(*low1, lo0, c.0[0]);
    *low2 = pmacl_p8::<SHA3>(*low2, lo1, c.0[0]);
    *mid1 = pmacl_p8::<SHA3>(*mid1, midlo, c.0[2]);
    *mid2 = pmacl_p8::<SHA3>(*mid2, midhi, c.0[2]);
    *high1 = pmacl_p8::<SHA3>(*high1, hi0, c.0[1]);
    *high2 = pmacl_p8::<SHA3>(*high2, hi1, c.0[1]);
}

/// Q-register first-src round for Apple/SHA3: one LD2 covers the whole
/// 32-byte block and one XOR forms the Karatsuba middle plane.
#[inline]
#[target_feature(enable = "neon")]
#[allow(clippy::type_complexity)]
unsafe fn round1q(
    src: *const u8,
    c: &CoeffsQ,
) -> (
    poly16x8_t,
    poly16x8_t,
    poly16x8_t,
    poly16x8_t,
    poly16x8_t,
    poly16x8_t,
) {
    let data = vld2q_p8(src);
    let mid = veorq_p8(data.0, data.1);
    (
        vmull_p8(vget_low_p8(data.0), vget_low_p8(c.0[0])),
        vmull_high_p8(data.0, c.0[0]),
        vmull_p8(vget_low_p8(mid), vget_low_p8(c.0[2])),
        vmull_high_p8(mid, c.0[2]),
        vmull_p8(vget_low_p8(data.1), vget_low_p8(c.0[1])),
        vmull_high_p8(data.1, c.0[1]),
    )
}

/// Q-register accumulate-src round for Apple/SHA3.
#[inline]
#[target_feature(enable = "neon")]
#[allow(clippy::too_many_arguments)]
unsafe fn roundq<const SHA3: bool>(
    low1: &mut poly16x8_t,
    low2: &mut poly16x8_t,
    mid1: &mut poly16x8_t,
    mid2: &mut poly16x8_t,
    high1: &mut poly16x8_t,
    high2: &mut poly16x8_t,
    src: *const u8,
    c: &CoeffsQ,
) {
    let data = vld2q_p8(src);
    let mid = veorq_p8(data.0, data.1);
    *low1 = pmaclq_lo::<SHA3>(*low1, data.0, c.0[0]);
    *low2 = pmaclq_hi::<SHA3>(*low2, data.0, c.0[0]);
    *mid1 = pmaclq_lo::<SHA3>(*mid1, mid, c.0[2]);
    *mid2 = pmaclq_hi::<SHA3>(*mid2, mid, c.0[2]);
    *high1 = pmaclq_lo::<SHA3>(*high1, data.1, c.0[1]);
    *high2 = pmaclq_hi::<SHA3>(*high2, data.1, c.0[1]);
}

/// Six Karatsuba accumulators for one output. Keeping them together lets
/// the two-output pass share one input load/deinterleave per lane.
#[derive(Clone, Copy)]
struct AccumsQ {
    low1: poly16x8_t,
    low2: poly16x8_t,
    mid1: poly16x8_t,
    mid2: poly16x8_t,
    high1: poly16x8_t,
    high2: poly16x8_t,
}

/// First lane of a two-output SHA3 round. The input deinterleave and middle
/// plane are shared; only the coefficient multiplies are per-output.
#[inline]
#[target_feature(enable = "neon")]
unsafe fn round1q2(src: *const u8, c0: &CoeffsQ, c1: &CoeffsQ) -> (AccumsQ, AccumsQ) {
    let data = vld2q_p8(src);
    let mid = veorq_p8(data.0, data.1);
    (
        AccumsQ {
            low1: vmull_p8(vget_low_p8(data.0), vget_low_p8(c0.0[0])),
            low2: vmull_high_p8(data.0, c0.0[0]),
            mid1: vmull_p8(vget_low_p8(mid), vget_low_p8(c0.0[2])),
            mid2: vmull_high_p8(mid, c0.0[2]),
            high1: vmull_p8(vget_low_p8(data.1), vget_low_p8(c0.0[1])),
            high2: vmull_high_p8(data.1, c0.0[1]),
        },
        AccumsQ {
            low1: vmull_p8(vget_low_p8(data.0), vget_low_p8(c1.0[0])),
            low2: vmull_high_p8(data.0, c1.0[0]),
            mid1: vmull_p8(vget_low_p8(mid), vget_low_p8(c1.0[2])),
            mid2: vmull_high_p8(mid, c1.0[2]),
            high1: vmull_p8(vget_low_p8(data.1), vget_low_p8(c1.0[1])),
            high2: vmull_high_p8(data.1, c1.0[1]),
        },
    )
}

/// Accumulate one shared input lane into two independent output accumulator
/// sets. This is the paired kernel's hot operation.
#[inline]
#[target_feature(enable = "neon")]
#[allow(clippy::too_many_arguments)]
unsafe fn roundq2(a0: &mut AccumsQ, a1: &mut AccumsQ, src: *const u8, c0: &CoeffsQ, c1: &CoeffsQ) {
    let data = vld2q_p8(src);
    let mid = veorq_p8(data.0, data.1);
    a0.low1 = pmaclq_lo::<true>(a0.low1, data.0, c0.0[0]);
    a0.low2 = pmaclq_hi::<true>(a0.low2, data.0, c0.0[0]);
    a0.mid1 = pmaclq_lo::<true>(a0.mid1, mid, c0.0[2]);
    a0.mid2 = pmaclq_hi::<true>(a0.mid2, mid, c0.0[2]);
    a0.high1 = pmaclq_lo::<true>(a0.high1, data.1, c0.0[1]);
    a0.high2 = pmaclq_hi::<true>(a0.high2, data.1, c0.0[1]);
    a1.low1 = pmaclq_lo::<true>(a1.low1, data.0, c1.0[0]);
    a1.low2 = pmaclq_hi::<true>(a1.low2, data.0, c1.0[0]);
    a1.mid1 = pmaclq_lo::<true>(a1.mid1, mid, c1.0[2]);
    a1.mid2 = pmaclq_hi::<true>(a1.mid2, mid, c1.0[2]);
    a1.high1 = pmaclq_lo::<true>(a1.high1, data.1, c1.0[1]);
    a1.high2 = pmaclq_hi::<true>(a1.high2, data.1, c1.0[1]);
}

/// Controller-driven prefetches target data consumed one or more output
/// passes later, far beyond L1 residency on Neoverse-class cores. The
/// reference therefore uses L2 (`__builtin_prefetch(..., locality=2)`,
/// visible as PLDL2/PSTL2); L1 remains available as a measurement escape
/// hatch for the self-prefetch comparison matrix.
#[inline]
fn ctrl_prefetch_l1() -> bool {
    static PF_L1: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *PF_L1.get_or_init(|| {
        std::env::var("PARPAR_CTRL_PF_L1")
            .map(|v| v != "0")
            .unwrap_or(false)
    })
}

/// Fused multi-source muladd - port of C++ gf16_clmul_muladd_x with
/// CLMUL_NUM_REGIONS=8: up to 8 srcs accumulate into one register set per
/// 32B block, paying one Barrett reduction + one dst update for all of
/// them (the reduction is GF(2)-linear so ordering is safe).
/// `pf_dst` mirrors packpf's doPrefetch=1 path: while accumulating, one
/// PRFM per 64B line pulls the *next* dst tile into cache so its
/// write-allocate misses overlap this sweep. May be null.
#[target_feature(enable = "neon")]
pub(crate) unsafe fn muladd_multi_run(
    dst: &mut [u8],
    inputs: &[(&[u8], u16)],
    pf_dst: *const u8,
) {
    let n = inputs.len().min(8);
    debug_assert!(n > 0);
    // vector region: every src must cover it; callers group equal lens so
    // this is the full input length in practice
    let len = inputs[..n]
        .iter()
        .map(|(s, _)| s.len())
        .min()
        .unwrap_or(0)
        .min(dst.len());
    let mut co = [Coeffs([vdup_n_p8(0); 3]); 8];
    for (k, &(_, c)) in inputs[..n].iter().enumerate() {
        co[k] = make_coeffs(c);
    }
    let ctrl_l1 = ctrl_prefetch_l1();
    let mut i = 0;
    while i + BLK <= len {
        // packpf: pull the next dst tile one 64B line per iteration
        let pfa = pf_dst.wrapping_add(i);
        if !pf_dst.is_null() && (pfa as usize) & 63 == 0 {
            // PRFM PSTL2KEEP: prefetch-for-store, L2 - dst write target
            // (std::arch::_prefetch is unstable on aarch64)
            if ctrl_l1 {
                std::arch::asm!("prfm pstl1keep, [{p}]", p = in(reg) pfa, options(nostack));
            } else {
                std::arch::asm!("prfm pstl2keep, [{p}]", p = in(reg) pfa, options(nostack));
            }
        }
        let (mut low1, mut low2, mut mid1, mut mid2, mut high1, mut high2) =
            round1::<false>(inputs[0].0.as_ptr().add(i), &co[0]);
        // C++ `if(srcCount > k) gf16_clmul_neon_round(...)` guards: fixed
        // indices keep each round inlined with constant coeff addressing;
        // a runtime loop leaves the rounds rolled and the coeff table
        // indexed
        macro_rules! add_src {
            ($s:literal) => {
                if n > $s {
                    round::<false, false>(
                        &mut low1,
                        &mut low2,
                        &mut mid1,
                        &mut mid2,
                        &mut high1,
                        &mut high2,
                        inputs[$s].0.as_ptr().add(i),
                        &co[$s],
                    );
                }
            };
        }
        add_src!(1);
        add_src!(2);
        add_src!(3);
        add_src!(4);
        add_src!(5);
        add_src!(6);
        add_src!(7);
        reduction::<false>(&mut low1, &mut low2, mid1, mid2, &mut high1, &mut high2);
        let d = vld2q_u8(dst.as_mut_ptr().add(i));
        vst2q_u8(
            dst.as_mut_ptr().add(i),
            uint8x16x2_t(
                veorq_u8(d.0, vreinterpretq_u8_p16(veorq_p16(low1, low2))),
                veorq_u8(d.1, vreinterpretq_u8_p16(veorq_p16(high1, high2))),
            ),
        );
        i += BLK;
    }
    // scalar tail: each src covers only its own length beyond the vector
    // region (defensive - grouped srcs share len)
    for &(s, c) in &inputs[..n] {
        let l = s.len().min(dst.len());
        if i < l {
            muladd_scalar(&mut dst[i..l], &s[i..l], c, true);
        }
    }
}

/// Interleaved-region variant of muladd_multi_run - the C++
/// INTERLEAVE_INPUTS + srcScale layout: `interleave` inputs share one
/// contiguous `interleave*len` region, src k's block j at
/// `region[32*(k + interleave*j)]`. The fused call then walks a single
/// sequential stream instead of `interleave` separate ones, which is
/// what keeps the hardware prefetcher ahead on this core (the per-src
/// version leaves measurable send-wait time on the table).
/// `region.len() == interleave * dst.len()`; scalar tail slots are
/// contiguous per src.
#[target_feature(enable = "neon")]
unsafe fn muladd_multi_packed_pass<const N: usize, const EXPANDED: bool, const SHA3: bool>(
    dst: &mut [u8],
    region: &[u8],
    interleave: usize,
    coeffs: &[u16],
    first_lane: usize,
    pf_dst: *const u8,
    pf_in: *const u8,
) {
    debug_assert!(coeffs.len() >= N);
    let len = dst.len();
    let base = region.as_ptr();
    let co = std::array::from_fn::<_, N, _>(|k| make_coeffs(coeffs[k]));
    let coq = std::array::from_fn::<_, N, _>(|k| make_coeffs_q(coeffs[k]));
    // The expanded stream is already a single sequential 48-byte-per-lane
    // walk and the explicit PRFM was a measured front-end loss on N1. Keep
    // self-prefetch for the canonical stream on crypto-capable cores, but
    // on crypto-less parts (Cortex-A72: ~20% faster without it) the PRFM
    // issue slots cost more than the hardware prefetcher misses.
    // PARPAR_SRC_PREFETCH=1 restores it for expanded-input experiments,
    // while PARPAR_NO_SRC_PREFETCH still disables it unconditionally.
    static SRC_PREFETCH: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let src_prefetch = *SRC_PREFETCH.get_or_init(|| {
        if std::env::var_os("PARPAR_NO_SRC_PREFETCH").is_some() {
            false
        } else if std::env::var("PARPAR_SRC_PREFETCH")
            .map(|v| v != "0")
            .unwrap_or(false)
        {
            true
        } else {
            EXPANDED || crate::has_arm_crypto()
        }
    });
    let ctrl_l1 = ctrl_prefetch_l1();
    let mut i = 0;
    while i + BLK <= len {
        let pfa = pf_dst.wrapping_add(i);
        if !pf_dst.is_null() && i & 63 == 0 {
            if ctrl_l1 {
                std::arch::asm!("prfm pstl1keep, [{p}]", p = in(reg) pfa, options(nostack));
            } else {
                std::arch::asm!("prfm pstl2keep, [{p}]", p = in(reg) pfa, options(nostack));
            }
        }
        let pfi = pf_in.wrapping_add(i);
        if !pf_in.is_null() && i & 63 == 0 {
            if ctrl_l1 {
                std::arch::asm!("prfm pldl1keep, [{p}]", p = in(reg) pfi, options(nostack));
            } else {
                std::arch::asm!("prfm pldl2keep, [{p}]", p = in(reg) pfi, options(nostack));
            }
        }
        // self-prefetch: keep ~1KB of the src stream in flight - the
        // interleaved walk is sequential so one stream prefetch covers
        // all inputs (matches what C++ gets from its layout on cores
        // whose hw prefetcher lags); prfm never faults, no bound check
        let src_blk = if EXPANDED { 48 } else { BLK };
        let lane0 = src_blk * first_lane + src_blk * interleave * (i / BLK);
        if src_prefetch {
            let pfs = base.add(lane0 + 1024);
            std::arch::asm!("prfm pldl1keep, [{p}]", p = in(reg) pfs, options(nostack));
        }
        let (mut low1, mut low2, mut mid1, mut mid2, mut high1, mut high2) =
            if SHA3 && !EXPANDED {
                round1q(base.add(lane0), &coq[0])
            } else {
                round1::<EXPANDED>(base.add(lane0), &co[0])
            };
        // N is a type parameter, so every guard folds away and the selected
        // width is straight-line code with one loop backedge. This is the
        // same structural trick as the reference encoder's generated
        // fixed-width region sequences.
        macro_rules! add_src {
            ($s:literal) => {
                if N > $s {
                    let p = base.add(src_blk * (first_lane + $s) + src_blk * interleave * (i / BLK));
                    if SHA3 && !EXPANDED {
                        roundq::<SHA3>(
                            &mut low1,
                            &mut low2,
                            &mut mid1,
                            &mut mid2,
                            &mut high1,
                            &mut high2,
                            p,
                            &coq[$s],
                        );
                    } else {
                        round::<EXPANDED, SHA3>(
                            &mut low1,
                            &mut low2,
                            &mut mid1,
                            &mut mid2,
                            &mut high1,
                            &mut high2,
                            p,
                            &co[$s],
                        );
                    }
                }
            };
        }
        add_src!(1);
        add_src!(2);
        add_src!(3);
        add_src!(4);
        add_src!(5);
        add_src!(6);
        add_src!(7);
        add_src!(8);
        add_src!(9);
        add_src!(10);
        add_src!(11);
        add_src!(12);
        add_src!(13);
        add_src!(14);
        add_src!(15);
        add_src!(16);
        add_src!(17);
        add_src!(18);
        add_src!(19);
        add_src!(20);
        add_src!(21);
        add_src!(22);
        add_src!(23);
        add_src!(24);
        add_src!(25);
        add_src!(26);
        add_src!(27);
        add_src!(28);
        add_src!(29);
        add_src!(30);
        add_src!(31);
        add_src!(32);
        add_src!(33);
        add_src!(34);
        add_src!(35);
        add_src!(36);
        add_src!(37);
        add_src!(38);
        add_src!(39);
        add_src!(40);
        add_src!(41);
        add_src!(42);
        add_src!(43);
        add_src!(44);
        add_src!(45);
        add_src!(46);
        add_src!(47);
        add_src!(48);
        add_src!(49);
        add_src!(50);
        add_src!(51);
        add_src!(52);
        add_src!(53);
        add_src!(54);
        add_src!(55);
        add_src!(56);
        add_src!(57);
        add_src!(58);
        add_src!(59);
        add_src!(60);
        add_src!(61);
        add_src!(62);
        add_src!(63);
        reduction::<SHA3>(&mut low1, &mut low2, mid1, mid2, &mut high1, &mut high2);
        let d = vld2q_u8(dst.as_mut_ptr().add(i));
        vst2q_u8(
            dst.as_mut_ptr().add(i),
            uint8x16x2_t(
                xor3q_u8::<SHA3>(vreinterpretq_u8_p16(low1), vreinterpretq_u8_p16(low2), d.0),
                xor3q_u8::<SHA3>(vreinterpretq_u8_p16(high1), vreinterpretq_u8_p16(high2), d.1),
            ),
        );
        i += BLK;
    }
    if i < len {
        for k in 0..N {
            if coeffs[k] == 0 {
                continue;
            }
            if EXPANDED {
                // Packed proc tiles are always full 32-byte blocks; this
                // defensive tail reconstructs the canonical byte order for
                // direct kernel tests. Plane layout per source block:
                // [lo0..15][hi0..15][mid0..15], eight words per half-plane.
                let mut tmp = [0u8; BLK];
                let block = i / BLK;
                let lane_base = 48 * (first_lane + k) + 48 * interleave * block;
                for (j, t) in tmp.iter_mut().enumerate().take(len - i) {
                    let word = j / 2;
                    let plane = if j & 1 == 0 { 0 } else { 16 };
                    *t = region[lane_base + plane + (word / 8) * 8 + (word % 8)];
                }
                muladd_scalar(&mut dst[i..len], &tmp[..len - i], coeffs[k], true);
            } else {
                let slot = BLK * (first_lane + k) + interleave * i;
                muladd_scalar(
                    &mut dst[i..len],
                    &region[slot..slot + (len - i)],
                    coeffs[k],
                    true,
                );
            }
        }
    }
}

/// Width-64 two-output packed pass. Besides sharing the input stream in
/// memory, the pair shares each lane's LD2 deinterleave and Karatsuba middle
/// plane. Apple cores have enough vector registers for two six-plane
/// accumulator sets, and the extra register pressure is worth the halved
/// repeated input work.
#[target_feature(enable = "neon")]
#[allow(clippy::too_many_arguments)]
unsafe fn muladd_multi_packed2_sha3_64(
    dst0: &mut [u8],
    dst1: &mut [u8],
    region: &[u8],
    interleave: usize,
    coeffs0: &[u16],
    coeffs1: &[u16],
    pf_dst0: *const u8,
    pf_dst1: *const u8,
    pf_in: *const u8,
) {
    debug_assert_eq!(dst0.len(), dst1.len());
    debug_assert!(coeffs0.len() >= 64);
    debug_assert!(coeffs1.len() >= 64);
    let len = dst0.len();
    let base = region.as_ptr();
    let coq0 = std::array::from_fn::<_, 64, _>(|k| make_coeffs_q(coeffs0[k]));
    let coq1 = std::array::from_fn::<_, 64, _>(|k| make_coeffs_q(coeffs1[k]));
    let ctrl_l1 = ctrl_prefetch_l1();
    let mut i = 0;
    while i + BLK <= len {
        if !pf_in.is_null() && i & 63 == 0 {
            let p = pf_in.wrapping_add(i);
            if ctrl_l1 {
                std::arch::asm!("prfm pldl1keep, [{p}]", p = in(reg) p, options(nostack));
            } else {
                std::arch::asm!("prfm pldl2keep, [{p}]", p = in(reg) p, options(nostack));
            }
        }
        if i & 63 == 0 {
            if !pf_dst0.is_null() {
                let p = pf_dst0.wrapping_add(i);
                if ctrl_l1 {
                    std::arch::asm!("prfm pstl1keep, [{p}]", p = in(reg) p, options(nostack));
                } else {
                    std::arch::asm!("prfm pstl2keep, [{p}]", p = in(reg) p, options(nostack));
                }
            }
            if !pf_dst1.is_null() {
                let p = pf_dst1.wrapping_add(i);
                if ctrl_l1 {
                    std::arch::asm!("prfm pstl1keep, [{p}]", p = in(reg) p, options(nostack));
                } else {
                    std::arch::asm!("prfm pstl2keep, [{p}]", p = in(reg) p, options(nostack));
                }
            }
        }
        let lane0 = BLK * interleave * (i / BLK);
        let pfs = base.add(lane0 + 1024);
        std::arch::asm!("prfm pldl1keep, [{p}]", p = in(reg) pfs, options(nostack));
        let (mut a0, mut a1) = round1q2(base.add(lane0), &coq0[0], &coq1[0]);
        macro_rules! add_src2 {
            ($s:literal) => {
                let p = base.add(BLK * $s + BLK * interleave * (i / BLK));
                roundq2(&mut a0, &mut a1, p, &coq0[$s], &coq1[$s]);
            };
        }
        add_src2!(1);
        add_src2!(2);
        add_src2!(3);
        add_src2!(4);
        add_src2!(5);
        add_src2!(6);
        add_src2!(7);
        add_src2!(8);
        add_src2!(9);
        add_src2!(10);
        add_src2!(11);
        add_src2!(12);
        add_src2!(13);
        add_src2!(14);
        add_src2!(15);
        add_src2!(16);
        add_src2!(17);
        add_src2!(18);
        add_src2!(19);
        add_src2!(20);
        add_src2!(21);
        add_src2!(22);
        add_src2!(23);
        add_src2!(24);
        add_src2!(25);
        add_src2!(26);
        add_src2!(27);
        add_src2!(28);
        add_src2!(29);
        add_src2!(30);
        add_src2!(31);
        add_src2!(32);
        add_src2!(33);
        add_src2!(34);
        add_src2!(35);
        add_src2!(36);
        add_src2!(37);
        add_src2!(38);
        add_src2!(39);
        add_src2!(40);
        add_src2!(41);
        add_src2!(42);
        add_src2!(43);
        add_src2!(44);
        add_src2!(45);
        add_src2!(46);
        add_src2!(47);
        add_src2!(48);
        add_src2!(49);
        add_src2!(50);
        add_src2!(51);
        add_src2!(52);
        add_src2!(53);
        add_src2!(54);
        add_src2!(55);
        add_src2!(56);
        add_src2!(57);
        add_src2!(58);
        add_src2!(59);
        add_src2!(60);
        add_src2!(61);
        add_src2!(62);
        add_src2!(63);
        reduction::<true>(
            &mut a0.low1,
            &mut a0.low2,
            a0.mid1,
            a0.mid2,
            &mut a0.high1,
            &mut a0.high2,
        );
        reduction::<true>(
            &mut a1.low1,
            &mut a1.low2,
            a1.mid1,
            a1.mid2,
            &mut a1.high1,
            &mut a1.high2,
        );
        let d0 = vld2q_u8(dst0.as_mut_ptr().add(i));
        vst2q_u8(
            dst0.as_mut_ptr().add(i),
            uint8x16x2_t(
                xor3q_u8::<true>(
                    vreinterpretq_u8_p16(a0.low1),
                    vreinterpretq_u8_p16(a0.low2),
                    d0.0,
                ),
                xor3q_u8::<true>(
                    vreinterpretq_u8_p16(a0.high1),
                    vreinterpretq_u8_p16(a0.high2),
                    d0.1,
                ),
            ),
        );
        let d1 = vld2q_u8(dst1.as_mut_ptr().add(i));
        vst2q_u8(
            dst1.as_mut_ptr().add(i),
            uint8x16x2_t(
                xor3q_u8::<true>(
                    vreinterpretq_u8_p16(a1.low1),
                    vreinterpretq_u8_p16(a1.low2),
                    d1.0,
                ),
                xor3q_u8::<true>(
                    vreinterpretq_u8_p16(a1.high1),
                    vreinterpretq_u8_p16(a1.high2),
                    d1.1,
                ),
            ),
        );
        i += BLK;
    }
    if i < len {
        for k in 0..64 {
            if coeffs0[k] != 0 {
                let slot = BLK * k + interleave * i;
                muladd_scalar(
                    &mut dst0[i..len],
                    &region[slot..slot + (len - i)],
                    coeffs0[k],
                    true,
                );
            }
            if coeffs1[k] != 0 {
                let slot = BLK * k + interleave * i;
                muladd_scalar(
                    &mut dst1[i..len],
                    &region[slot..slot + (len - i)],
                    coeffs1[k],
                    true,
                );
            }
        }
    }
}

/// Two-output packed driver. Only full width-64 groups use the paired pass;
/// narrower tails keep the proven single-output decomposition.
#[target_feature(enable = "neon")]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn muladd_multi_packed2_sha3_run(
    dst0: &mut [u8],
    dst1: &mut [u8],
    region: &[u8],
    interleave: usize,
    coeffs0: &[u16],
    coeffs1: &[u16],
    pf_dst0: *const u8,
    pf_dst1: *const u8,
    pf_in: *const u8,
) {
    let n = coeffs0
        .len()
        .min(coeffs1.len())
        .min(interleave)
        .min(MAX_PACKED_INTERLEAVE);
    if n == 64 {
        muladd_multi_packed2_sha3_64(
            dst0, dst1, region, interleave, coeffs0, coeffs1, pf_dst0, pf_dst1, pf_in,
        );
    } else {
        muladd_multi_packed_run::<true>(dst0, region, interleave, coeffs0, pf_dst0, pf_in);
        muladd_multi_packed_run::<true>(dst1, region, interleave, coeffs1, pf_dst1, pf_in);
    }
}

#[target_feature(enable = "neon")]
unsafe fn muladd_multi_packed_narrow<const EXPANDED: bool, const SHA3: bool>(
    dst: &mut [u8],
    region: &[u8],
    interleave: usize,
    coeffs: &[u16],
    n: usize,
    first_lane: usize,
    pf_dst: *const u8,
    pf_in: *const u8,
) {
    if n > 8 {
        muladd_multi_packed_pass::<8, EXPANDED, SHA3>(
            dst, region, interleave, coeffs, first_lane, pf_dst, pf_in,
        );
        muladd_multi_packed_narrow::<EXPANDED, SHA3>(
            dst,
            region,
            interleave,
            &coeffs[8..n],
            n - 8,
            first_lane + 8,
            std::ptr::null(),
            std::ptr::null(),
        );
        return;
    }
    match n {
        1 => muladd_multi_packed_pass::<1, EXPANDED, SHA3>(dst, region, interleave, coeffs, first_lane, pf_dst, pf_in),
        2 => muladd_multi_packed_pass::<2, EXPANDED, SHA3>(dst, region, interleave, coeffs, first_lane, pf_dst, pf_in),
        3 => muladd_multi_packed_pass::<3, EXPANDED, SHA3>(dst, region, interleave, coeffs, first_lane, pf_dst, pf_in),
        4 => muladd_multi_packed_pass::<4, EXPANDED, SHA3>(dst, region, interleave, coeffs, first_lane, pf_dst, pf_in),
        5 => muladd_multi_packed_pass::<5, EXPANDED, SHA3>(dst, region, interleave, coeffs, first_lane, pf_dst, pf_in),
        6 => muladd_multi_packed_pass::<6, EXPANDED, SHA3>(dst, region, interleave, coeffs, first_lane, pf_dst, pf_in),
        7 => muladd_multi_packed_pass::<7, EXPANDED, SHA3>(dst, region, interleave, coeffs, first_lane, pf_dst, pf_in),
        _ => muladd_multi_packed_pass::<8, EXPANDED, SHA3>(dst, region, interleave, coeffs, first_lane, pf_dst, pf_in),
    }
}

/// Bytes in one expanded source block: three 16-byte planes.
const EXPANDED_BLK: usize = 48;

#[inline]
#[target_feature(enable = "neon")]
unsafe fn expand_block48(dst: *mut u8, src: *const u8) {
    let data = vld2q_p8(src);
    let mid = veorq_p8(data.0, data.1);
    vst1q_p8(dst, data.0);
    vst1q_p8(dst.add(16), data.1);
    vst1q_p8(dst.add(32), mid);
}

/// Transform the canonical lane/block-interleaved input stream into the
/// plane-expanded stream consumed by the expanded multiply passes. Both
/// layouts use the same lane-inner block order, so this is one sequential
/// read stream and one sequential 1.5x write stream.
#[target_feature(enable = "neon")]
pub(crate) unsafe fn expand_packed_region_run(
    scratch: &mut [u8],
    region: &[u8],
    interleave: usize,
    len: usize,
) {
    let blocks = len.div_ceil(BLK) * interleave;
    debug_assert!(region.len() >= blocks * BLK);
    debug_assert!(scratch.len() >= blocks * EXPANDED_BLK);
    for b in 0..blocks {
        expand_block48(
            scratch.as_mut_ptr().add(b * EXPANDED_BLK),
            region.as_ptr().add(b * BLK),
        );
    }
}

/// Expanded-plane variant of the packed multi-source driver. The canonical
/// region is retained for the all-coefficient-1 XOR fast path; nontrivial
/// coefficients read only the expanded stream.
#[target_feature(enable = "neon")]
pub(crate) unsafe fn muladd_multi_packed_expanded_run<const SHA3: bool>(
    dst: &mut [u8],
    canonical: &[u8],
    expanded: &[u8],
    interleave: usize,
    coeffs: &[u16],
    pf_dst: *const u8,
    pf_in: *const u8,
) {
    let n = coeffs.len().min(interleave).min(MAX_PACKED_INTERLEAVE);
    debug_assert!(n > 0);
    if coeffs[..n].iter().all(|&c| c == 1) {
        xor_multi_packed_run(dst, canonical, interleave, n);
        return;
    }
    if n == 64 {
        muladd_multi_packed_pass::<64, true, SHA3>(dst, expanded, interleave, coeffs, 0, pf_dst, pf_in);
    } else if n > 32 {
        muladd_multi_packed_pass::<32, true, SHA3>(dst, expanded, interleave, coeffs, 0, pf_dst, pf_in);
        let rem = n - 32;
        if rem >= 16 {
            muladd_multi_packed_pass::<16, true, SHA3>(
                dst,
                expanded,
                interleave,
                &coeffs[32..48],
                32,
                std::ptr::null(),
                std::ptr::null(),
            );
            if rem > 16 {
                muladd_multi_packed_narrow::<true, SHA3>(
                    dst,
                    expanded,
                    interleave,
                    &coeffs[48..n],
                    rem - 16,
                    48,
                    std::ptr::null(),
                    std::ptr::null(),
                );
            }
        } else {
            muladd_multi_packed_narrow::<true, SHA3>(
                dst,
                expanded,
                interleave,
                &coeffs[32..n],
                rem,
                32,
                std::ptr::null(),
                std::ptr::null(),
            );
        }
    } else if n == 32 {
        muladd_multi_packed_pass::<32, true, SHA3>(dst, expanded, interleave, coeffs, 0, pf_dst, pf_in);
    } else if n == 16 {
        muladd_multi_packed_pass::<16, true, SHA3>(dst, expanded, interleave, coeffs, 0, pf_dst, pf_in);
    } else if n > 16 {
        muladd_multi_packed_pass::<16, true, SHA3>(dst, expanded, interleave, coeffs, 0, pf_dst, pf_in);
        let rem = n - 16;
        if rem > 8 {
            muladd_multi_packed_pass::<8, true, SHA3>(
                dst,
                expanded,
                interleave,
                &coeffs[16..24],
                16,
                std::ptr::null(),
                std::ptr::null(),
            );
            muladd_multi_packed_narrow::<true, SHA3>(
                dst,
                expanded,
                interleave,
                &coeffs[24..n],
                rem - 8,
                24,
                std::ptr::null(),
                std::ptr::null(),
            );
        } else {
            muladd_multi_packed_narrow::<true, SHA3>(
                dst,
                expanded,
                interleave,
                &coeffs[16..n],
                rem,
                16,
                std::ptr::null(),
                std::ptr::null(),
            );
        }
    } else if n > 8 {
        muladd_multi_packed_pass::<8, true, SHA3>(dst, expanded, interleave, coeffs, 0, pf_dst, pf_in);
        muladd_multi_packed_narrow::<true, SHA3>(
            dst,
            expanded,
            interleave,
            &coeffs[8..n],
            n - 8,
            8,
            std::ptr::null(),
            std::ptr::null(),
        );
    } else {
        muladd_multi_packed_narrow::<true, SHA3>(dst, expanded, interleave, coeffs, n, 0, pf_dst, pf_in);
    }
}

#[target_feature(enable = "neon")]
unsafe fn xor_multi_packed_run(
    dst: &mut [u8],
    region: &[u8],
    interleave: usize,
    n: usize,
) {
    let len = dst.len();
    let base = region.as_ptr();
    let mut i = 0;
    while i + BLK <= len {
        let dp = dst.as_mut_ptr().add(i);
        let mut acc = vld2q_u8(dp);
        for k in 0..n {
            let data = vld2q_u8(base.add(BLK * k + interleave * i));
            acc.0 = veorq_u8(acc.0, data.0);
            acc.1 = veorq_u8(acc.1, data.1);
        }
        vst2q_u8(dp, acc);
        i += BLK;
    }
    if i < len {
        for k in 0..n {
            let slot = BLK * k + interleave * i;
            for (d, &s) in dst[i..len]
                .iter_mut()
                .zip(region[slot..slot + (len - i)].iter())
            {
                *d ^= s;
            }
        }
    }
}

#[target_feature(enable = "neon")]
pub(crate) unsafe fn muladd_multi_packed_run<const SHA3: bool>(
    dst: &mut [u8],
    region: &[u8],
    interleave: usize,
    coeffs: &[u16],
    pf_dst: *const u8,
    pf_in: *const u8,
) {
    let n = coeffs.len().min(interleave).min(MAX_PACKED_INTERLEAVE);
    debug_assert!(n > 0);
    debug_assert!(region.len() >= interleave * dst.len());
    if coeffs[..n].iter().all(|&c| c == 1) {
        xor_multi_packed_run(dst, region, interleave, n);
        return;
    }
    if n == 64 {
        muladd_multi_packed_pass::<64, false, SHA3>(dst, region, interleave, coeffs, 0, pf_dst, pf_in);
    } else if n > 32 {
        muladd_multi_packed_pass::<32, false, SHA3>(dst, region, interleave, coeffs, 0, pf_dst, pf_in);
        let rem = n - 32;
        if rem >= 16 {
            muladd_multi_packed_pass::<16, false, SHA3>(
                dst,
                region,
                interleave,
                &coeffs[32..48],
                32,
                std::ptr::null(),
                std::ptr::null(),
            );
            if rem > 16 {
                muladd_multi_packed_narrow::<false, SHA3>(
                    dst,
                    region,
                    interleave,
                    &coeffs[48..n],
                    rem - 16,
                    48,
                    std::ptr::null(),
                    std::ptr::null(),
                );
            }
        } else {
            muladd_multi_packed_narrow::<false, SHA3>(
                dst,
                region,
                interleave,
                &coeffs[32..n],
                rem,
                32,
                std::ptr::null(),
                std::ptr::null(),
            );
        }
    } else if n == 32 {
        muladd_multi_packed_pass::<32, false, SHA3>(dst, region, interleave, coeffs, 0, pf_dst, pf_in);
    } else if n == 16 {
        muladd_multi_packed_pass::<16, false, SHA3>(dst, region, interleave, coeffs, 0, pf_dst, pf_in);
    } else if n > 16 {
        muladd_multi_packed_pass::<16, false, SHA3>(dst, region, interleave, coeffs, 0, pf_dst, pf_in);
        let rem = n - 16;
        if rem > 8 {
            muladd_multi_packed_pass::<8, false, SHA3>(
                dst,
                region,
                interleave,
                &coeffs[16..24],
                16,
                std::ptr::null(),
                std::ptr::null(),
            );
            muladd_multi_packed_narrow::<false, SHA3>(
                dst,
                region,
                interleave,
                &coeffs[24..n],
                rem - 8,
                24,
                std::ptr::null(),
                std::ptr::null(),
            );
        } else {
            muladd_multi_packed_narrow::<false, SHA3>(
                dst,
                region,
                interleave,
                &coeffs[16..n],
                rem,
                16,
                std::ptr::null(),
                std::ptr::null(),
            );
        }
    } else if n > 8 {
        // Partial wide groups keep the reference width-8 shape: one full
        // narrow pass plus a narrow remainder. Only a full sixteen pays for
        // the wide coefficient working set.
        muladd_multi_packed_pass::<8, false, SHA3>(dst, region, interleave, coeffs, 0, pf_dst, pf_in);
        muladd_multi_packed_narrow::<false, SHA3>(
            dst,
            region,
            interleave,
            &coeffs[8..n],
            n - 8,
            8,
            std::ptr::null(),
            std::ptr::null(),
        );
    } else {
        muladd_multi_packed_narrow::<false, SHA3>(dst, region, interleave, coeffs, n, 0, pf_dst, pf_in);
    }
}

/// Scalar tail - natural u16 word order.
pub(crate) fn muladd_scalar(dst: &mut [u8], src: &[u8], coeff: u16, add: bool) {
    let words = (src.len() / 2).min(dst.len() / 2);
    for i in 0..words {
        let w = u16::from_le_bytes([src[2 * i], src[2 * i + 1]]);
        let p = gf16_mul(w, coeff);
        let r = if add {
            u16::from_le_bytes([dst[2 * i], dst[2 * i + 1]]) ^ p
        } else {
            p
        };
        dst[2 * i..2 * i + 2].copy_from_slice(&r.to_le_bytes());
    }
    if src.len() % 2 == 1 && 2 * words < dst.len() {
        let i = words;
        let p = gf16_mul(src[2 * i] as u16, coeff);
        let r = if add { (dst[2 * i] as u16) ^ p } else { p };
        dst[2 * i] = r as u8;
    }
}

// Per-call loops must be #[target_feature] fns (see shuffle_avx2).
#[target_feature(enable = "neon")]
unsafe fn muladd_run(dst: &mut [u8], src: &[u8], coeff: u16, add: bool) {
    let c = make_coeffs(coeff);
    let mut i = 0;
    while i + BLK <= src.len() {
        muladd_block(dst.as_mut_ptr().add(i), src.as_ptr().add(i), &c, add);
        i += BLK;
    }
    if i < src.len() {
        muladd_scalar(&mut dst[i..], &src[i..], coeff, add);
    }
}

impl GfKernel for ClmulNeon {
    fn id(&self) -> i32 {
        28 // GF16_CLMUL_NEON
    }
    fn name(&self) -> &'static str {
        "CLMul (NEON)"
    }
    fn block_len(&self) -> usize {
        BLK
    }
    fn alignment(&self) -> usize {
        32
    }
    fn stride(&self) -> usize {
        32
    }

    fn prepare(&self, dst: &mut [u8], src: &[u8]) {
        let n = src.len().min(dst.len());
        dst[..n].copy_from_slice(&src[..n]);
        for b in dst[n..].iter_mut() {
            *b = 0;
        }
    }
    fn prepare_is_identity(&self) -> bool {
        true
    }
    fn finish(&self, dst: &mut [u8], src: &[u8]) {
        let n = dst.len().min(src.len());
        dst[..n].copy_from_slice(&src[..n]);
    }

    fn muladd(&self, dst: &mut [u8], src: &[u8], coeff: u16) {
        unsafe { muladd_run(dst, src, coeff, true) }
    }

    fn muladd_multi(&self, dst: &mut [u8], inputs: &[(&[u8], u16)]) {
        self.muladd_multi_pf(dst, inputs, std::ptr::null());
    }

    fn muladd_multi_pf(&self, dst: &mut [u8], inputs: &[(&[u8], u16)], pf_dst: *const u8) {
        for (k, chunk) in inputs.chunks(8).enumerate() {
            // packpf: only the first region group prefetches the next tile
            let pf = if k == 0 { pf_dst } else { std::ptr::null() };
            unsafe { muladd_multi_run(dst, chunk, pf) }
        }
    }

    fn supports_packed(&self) -> bool {
        true
    }
    fn packed_interleave(&self) -> usize {
        configured_packed_interleave()
    }

    fn muladd_multi_packed(&self, dst: &mut [u8], region: &[u8], interleave: usize, coeffs: &[u16]) {
        self.muladd_multi_packed_pf(dst, region, interleave, coeffs, std::ptr::null(), std::ptr::null());
    }

    fn muladd_multi_packed_pf(
        &self,
        dst: &mut [u8],
        region: &[u8],
        interleave: usize,
        coeffs: &[u16],
        pf_dst: *const u8,
        pf_in: *const u8,
    ) {
        unsafe { muladd_multi_packed_run::<false>(dst, region, interleave, coeffs, pf_dst, pf_in) }
    }

    fn supports_packed_expanded(&self) -> bool {
        true
    }
    fn packed_expanded_len(&self, len: usize, interleave: usize) -> usize {
        len.div_ceil(BLK) * interleave * EXPANDED_BLK
    }
    fn expand_packed_region(
        &self,
        scratch: &mut [u8],
        region: &[u8],
        interleave: usize,
        len: usize,
    ) {
        unsafe { expand_packed_region_run(scratch, region, interleave, len) }
    }
    fn muladd_multi_packed_expanded_pf(
        &self,
        dst: &mut [u8],
        region: &[u8],
        expanded: &[u8],
        interleave: usize,
        coeffs: &[u16],
        pf_dst: *const u8,
        pf_in: *const u8,
    ) {
        unsafe {
            muladd_multi_packed_expanded_run::<false>(
                dst, region, expanded, interleave, coeffs, pf_dst, pf_in,
            )
        }
    }

    fn mul(&self, dst: &mut [u8], src: &[u8], coeff: u16) {
        unsafe { muladd_run(dst, src, coeff, false) }
    }
}

/// Method 29: SHA3 permits three-way XORs in the reduction and final dst
/// merge; on Apple cores the multi-source rounds also keep PMULL+EOR pairs
/// adjacent for macro-fusion. Single-source multiply is identical to CLMul
/// NEON.
pub struct ClmulSha3;

impl GfKernel for ClmulSha3 {
    fn id(&self) -> i32 {
        29 // GF16_CLMUL_SHA3
    }
    fn name(&self) -> &'static str {
        "CLMul (SHA3)"
    }
    fn block_len(&self) -> usize {
        BLK
    }
    fn alignment(&self) -> usize {
        32
    }
    fn stride(&self) -> usize {
        32
    }

    fn prepare(&self, dst: &mut [u8], src: &[u8]) {
        let n = src.len().min(dst.len());
        dst[..n].copy_from_slice(&src[..n]);
        for b in dst[n..].iter_mut() {
            *b = 0;
        }
    }
    fn prepare_is_identity(&self) -> bool {
        true
    }
    fn finish(&self, dst: &mut [u8], src: &[u8]) {
        let n = dst.len().min(src.len());
        dst[..n].copy_from_slice(&src[..n]);
    }

    fn muladd(&self, dst: &mut [u8], src: &[u8], coeff: u16) {
        unsafe { muladd_run(dst, src, coeff, true) }
    }

    fn muladd_multi(&self, dst: &mut [u8], inputs: &[(&[u8], u16)]) {
        self.muladd_multi_pf(dst, inputs, std::ptr::null());
    }

    fn muladd_multi_pf(&self, dst: &mut [u8], inputs: &[(&[u8], u16)], pf_dst: *const u8) {
        for (k, chunk) in inputs.chunks(8).enumerate() {
            let pf = if k == 0 { pf_dst } else { std::ptr::null() };
            unsafe { muladd_multi_run(dst, chunk, pf) }
        }
    }

    fn supports_packed(&self) -> bool {
        true
    }
    fn packed_interleave(&self) -> usize {
        configured_packed_interleave()
    }

    fn muladd_multi_packed(&self, dst: &mut [u8], region: &[u8], interleave: usize, coeffs: &[u16]) {
        self.muladd_multi_packed_pf(dst, region, interleave, coeffs, std::ptr::null(), std::ptr::null());
    }

    fn muladd_multi_packed_pf(
        &self,
        dst: &mut [u8],
        region: &[u8],
        interleave: usize,
        coeffs: &[u16],
        pf_dst: *const u8,
        pf_in: *const u8,
    ) {
        unsafe { muladd_multi_packed_run::<true>(dst, region, interleave, coeffs, pf_dst, pf_in) }
    }

    fn supports_packed2(&self) -> bool {
        true
    }
    #[allow(clippy::too_many_arguments)]
    fn muladd_multi_packed2_pf(
        &self,
        dst0: &mut [u8],
        dst1: &mut [u8],
        region: &[u8],
        interleave: usize,
        coeffs0: &[u16],
        coeffs1: &[u16],
        pf_dst0: *const u8,
        pf_dst1: *const u8,
        pf_in: *const u8,
    ) {
        unsafe {
            muladd_multi_packed2_sha3_run(
                dst0, dst1, region, interleave, coeffs0, coeffs1, pf_dst0, pf_dst1, pf_in,
            )
        }
    }

    fn supports_packed_expanded(&self) -> bool {
        true
    }
    fn packed_expanded_len(&self, len: usize, interleave: usize) -> usize {
        len.div_ceil(BLK) * interleave * EXPANDED_BLK
    }
    fn expand_packed_region(
        &self,
        scratch: &mut [u8],
        region: &[u8],
        interleave: usize,
        len: usize,
    ) {
        unsafe { expand_packed_region_run(scratch, region, interleave, len) }
    }
    fn muladd_multi_packed_expanded_pf(
        &self,
        dst: &mut [u8],
        region: &[u8],
        expanded: &[u8],
        interleave: usize,
        coeffs: &[u16],
        pf_dst: *const u8,
        pf_in: *const u8,
    ) {
        unsafe {
            muladd_multi_packed_expanded_run::<true>(
                dst, region, expanded, interleave, coeffs, pf_dst, pf_in,
            )
        }
    }

    fn mul(&self, dst: &mut [u8], src: &[u8], coeff: u16) {
        unsafe { muladd_run(dst, src, coeff, false) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gf::gf16_mul;

    fn fill(buf: &mut [u8], seed: u64) {
        let mut rng = seed;
        for (i, b) in buf.iter_mut().enumerate() {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(i as u64);
            *b = (rng >> 33) as u8;
        }
    }

    #[test]
    fn prepare_finish_roundtrip() {
        let k = ClmulNeon;
        for len in [BLK, BLK * 3, 7usize, 33, 0] {
            let mut src = vec![0u8; len];
            fill(&mut src, 0x1234 + len as u64);
            let mut packed = vec![0u8; len.div_ceil(BLK) * BLK];
            k.prepare(&mut packed, &src);
            let mut out = vec![0u8; len];
            k.finish(&mut out, &packed);
            assert_eq!(out, src, "len {}", len);
        }
    }

    #[test]
    fn mul_vs_scalar() {
        if !std::arch::is_aarch64_feature_detected!("neon") {
            return;
        }
        let mut src = [0u8; BLK * 2];
        fill(&mut src, 0x987);
        let k = ClmulNeon;
        for coeff in [1u16, 2, 0x1234, 0xffff, 0x8001, 0x4000, 0x0100, 0x00ff] {
            let mut dst = [0u8; BLK * 2];
            k.mul(&mut dst, &src, coeff);
            for w in 0..(src.len() / 2) {
                let sw = (src[2 * w + 1] as u16) << 8 | src[2 * w] as u16;
                let ow = (dst[2 * w + 1] as u16) << 8 | dst[2 * w] as u16;
                assert_eq!(ow, gf16_mul(sw, coeff), "w{} coeff {:x}", w, coeff);
            }
        }
    }

    #[test]
    fn sha3_mul_vs_scalar() {
        if !std::arch::is_aarch64_feature_detected!("sha3") {
            return;
        }
        let mut src = [0u8; BLK * 2];
        fill(&mut src, 0x31337);
        let k = ClmulSha3;
        let mut dst = [0u8; BLK * 2];
        let mut out = [0u8; BLK * 2];
        k.mul(&mut dst, &src, 0x1234);
        k.finish(&mut out, &dst);
        for w in 0..(src.len() / 2) {
            let sw = (src[2 * w + 1] as u16) << 8 | src[2 * w] as u16;
            let ow = (out[2 * w + 1] as u16) << 8 | out[2 * w] as u16;
            assert_eq!(ow, gf16_mul(sw, 0x1234), "w{}", w);
        }
        // auto-pick prefers sha3 when available
        assert_eq!(crate::kernel::pick(0).id(), 29);
    }

    #[test]
    fn muladd_accumulates() {
        if !std::arch::is_aarch64_feature_detected!("neon") {
            return;
        }
        let mut src = [0u8; BLK * 2];
        fill(&mut src, 0x55);
        let mut d0 = [0u8; BLK * 2];
        fill(&mut d0, 0xaa);
        let k = ClmulNeon;
        let mut dst = d0;
        k.muladd(&mut dst, &src, 0xbeef);
        k.muladd(&mut dst, &src, 0x1234);
        for w in 0..(src.len() / 2) {
            let sw = (src[2 * w + 1] as u16) << 8 | src[2 * w] as u16;
            let d0w = (d0[2 * w + 1] as u16) << 8 | d0[2 * w] as u16;
            let want = d0w ^ gf16_mul(sw, 0xbeef) ^ gf16_mul(sw, 0x1234);
            let ow = (dst[2 * w + 1] as u16) << 8 | dst[2 * w] as u16;
            assert_eq!(ow, want, "w{}", w);
        }
    }

    #[test]
    fn muladd_multi_vs_sequential() {
        if !std::arch::is_aarch64_feature_detected!("neon") {
            return;
        }
        let k = ClmulNeon;
        for nsrcs in [1usize, 2, 3, 5, 8] {
            for len in [BLK, BLK * 8, 33usize, 100] {
                let srcs: Vec<Vec<u8>> = (0..nsrcs)
                    .map(|i| {
                        let mut s = vec![0u8; len];
                        fill(&mut s, 0xabc + i as u64 * 7 + len as u64);
                        s
                    })
                    .collect();
                let coeffs: Vec<u16> = (0..nsrcs)
                    .map(|i| 0x100 + (i as u16) * 0x2d3)
                    .collect();
                let mut d0 = vec![0u8; len];
                fill(&mut d0, 0x777);

                let mut want = d0.clone();
                for (i, s) in srcs.iter().enumerate() {
                    k.muladd(&mut want, s, coeffs[i]);
                }
                let mut got = d0;
                let inputs: Vec<(&[u8], u16)> = srcs
                    .iter()
                    .zip(&coeffs)
                    .map(|(s, &c)| (s.as_slice(), c))
                    .collect();
                k.muladd_multi(&mut got, &inputs);
                assert_eq!(got, want, "nsrcs {} len {}", nsrcs, len);
            }
        }
    }

    #[test]
    fn muladd_multi_packed_all_coeff_one() {
        if !std::arch::is_aarch64_feature_detected!("neon") {
            return;
        }
        let k = ClmulNeon;
        for nsrcs in [1usize, 2, 7, 8, 9, 16, 32] {
            for len in [BLK, BLK * 8, 33usize, 100] {
                let srcs: Vec<Vec<u8>> = (0..nsrcs)
                    .map(|i| {
                        let mut s = vec![0u8; len];
                        fill(&mut s, 0x2468 + i as u64 * 13 + len as u64);
                        s
                    })
                    .collect();
                let padded = len.div_ceil(BLK) * BLK;
                let mut region = vec![0u8; nsrcs * padded];
                for (k, s) in srcs.iter().enumerate() {
                    for j in 0..padded / BLK {
                        let lo = j * BLK;
                        let hi = (lo + BLK).min(len);
                        if hi > lo {
                            region[32 * (k + nsrcs * j)..32 * (k + nsrcs * j) + (hi - lo)]
                                .copy_from_slice(&s[lo..hi]);
                        }
                    }
                }
                let mut want = vec![0u8; len];
                fill(&mut want, 0x1357);
                let mut got = want.clone();
                for s in &srcs {
                    for (d, &x) in want.iter_mut().zip(s.iter()) {
                        *d ^= x;
                    }
                }
                k.muladd_multi_packed(&mut got, &region, nsrcs, &vec![1u16; nsrcs]);
                assert_eq!(got, want, "nsrcs {} len {}", nsrcs, len);
            }
        }
    }

    #[test]
    fn muladd_multi_packed_vs_sequential() {
        if !std::arch::is_aarch64_feature_detected!("neon") {
            return;
        }
        let k = ClmulNeon;
        for nsrcs in [1usize, 2, 3, 5, 8, 9, 12, 16, 24, 32, 48, 64] {
            for len in [BLK, BLK * 8, 33usize, 100] {
                let srcs: Vec<Vec<u8>> = (0..nsrcs)
                    .map(|i| {
                        let mut s = vec![0u8; len];
                        fill(&mut s, 0xdef + i as u64 * 11 + len as u64);
                        s
                    })
                    .collect();
                let coeffs: Vec<u16> = (0..nsrcs)
                    .map(|i| 0x100 + (i as u16) * 0x1b7)
                    .collect();
                // block-interleaved staging: src k's 32B block j at
                // region[32*(k + nsrcs*j)] - tail bytes sit at the head
                // of the (partial) last slot, contiguous per src
                let padded = len.div_ceil(BLK) * BLK;
                let mut region = vec![0u8; nsrcs * padded];
                for (k, s) in srcs.iter().enumerate() {
                    for j in 0..padded / BLK {
                        let lo = j * BLK;
                        let hi = (lo + BLK).min(len);
                        if hi > lo {
                            region[32 * (k + nsrcs * j)..32 * (k + nsrcs * j) + (hi - lo)]
                                .copy_from_slice(&s[lo..hi]);
                        }
                    }
                }
                let mut d0 = vec![0u8; len];
                fill(&mut d0, 0x555);

                let mut want = d0.clone();
                for (i, s) in srcs.iter().enumerate() {
                    k.muladd(&mut want, s, coeffs[i]);
                }
                let mut got = d0;
                k.muladd_multi_packed(&mut got, &region, nsrcs, &coeffs);
                assert_eq!(got, want, "nsrcs {} len {}", nsrcs, len);
            }
        }
    }

    #[test]
    fn muladd_multi_packed_decomposition_vs_sequential() {
        if !std::arch::is_aarch64_feature_detected!("neon") {
            return;
        }
        let neon = ClmulNeon;
        let sha3 = ClmulSha3;
        for nsrcs in [15usize, 16, 17, 24, 25, 31, 32, 33, 47, 48, 49, 63, 64] {
            for len in [BLK, BLK * 4, 33usize, 100] {
                let srcs: Vec<Vec<u8>> = (0..nsrcs)
                    .map(|i| {
                        let mut s = vec![0u8; len];
                        fill(&mut s, 0x4d3 + i as u64 * 19 + len as u64);
                        s
                    })
                    .collect();
                let coeffs: Vec<u16> = (0..nsrcs)
                    .map(|i| 0x201 + (i as u16) * 0x1b7)
                    .collect();
                let padded = len.div_ceil(BLK) * BLK;
                let mut region = vec![0u8; nsrcs * padded];
                for (lane, src) in srcs.iter().enumerate() {
                    for j in 0..padded / BLK {
                        let lo = j * BLK;
                        let hi = (lo + BLK).min(len);
                        if hi > lo {
                            let rlo = BLK * (lane + nsrcs * j);
                            region[rlo..rlo + (hi - lo)].copy_from_slice(&src[lo..hi]);
                        }
                    }
                }
                let mut d0 = vec![0u8; len];
                fill(&mut d0, 0x777);
                let mut want = d0.clone();
                for (i, src) in srcs.iter().enumerate() {
                    neon.muladd(&mut want, src, coeffs[i]);
                }
                let mut got = d0.clone();
                neon.muladd_multi_packed(&mut got, &region, nsrcs, &coeffs);
                assert_eq!(got, want, "neon nsrcs {} len {}", nsrcs, len);
                if std::arch::is_aarch64_feature_detected!("sha3") {
                    let mut got = d0.clone();
                    sha3.muladd_multi_packed(&mut got, &region, nsrcs, &coeffs);
                    assert_eq!(got, want, "sha3 nsrcs {} len {}", nsrcs, len);
                }
            }
        }
    }

    #[test]
    fn muladd_multi_packed2_matches_single_passes() {
        if !std::arch::is_aarch64_feature_detected!("neon")
            || !std::arch::is_aarch64_feature_detected!("sha3")
        {
            return;
        }
        let k = ClmulSha3;
        let nsrcs = 64usize;
        for len in [BLK, BLK * 4, 33usize, 100] {
            let srcs: Vec<Vec<u8>> = (0..nsrcs)
                .map(|i| {
                    let mut s = vec![0u8; len];
                    fill(&mut s, 0x91e7 + i as u64 * 23 + len as u64);
                    s
                })
                .collect();
            let coeffs0: Vec<u16> = (0..nsrcs).map(|i| 0x301 + (i as u16) * 0x131).collect();
            let coeffs1: Vec<u16> = (0..nsrcs).map(|i| 0x47d + (i as u16) * 0x1c9).collect();
            let padded = len.div_ceil(BLK) * BLK;
            let mut region = vec![0u8; nsrcs * padded];
            for (lane, src) in srcs.iter().enumerate() {
                for j in 0..padded / BLK {
                    let lo = j * BLK;
                    let hi = (lo + BLK).min(len);
                    if hi > lo {
                        let rlo = BLK * (lane + nsrcs * j);
                        region[rlo..rlo + (hi - lo)].copy_from_slice(&src[lo..hi]);
                    }
                }
            }
            let neon = ClmulNeon;
            let mut base0 = vec![0u8; len];
            let mut base1 = vec![0u8; len];
            fill(&mut base0, 0x777);
            fill(&mut base1, 0x999);
            let mut want0 = base0.clone();
            let mut want1 = base1.clone();
            for (i, src) in srcs.iter().enumerate() {
                neon.muladd(&mut want0, src, coeffs0[i]);
                neon.muladd(&mut want1, src, coeffs1[i]);
            }
            let mut got0 = base0;
            let mut got1 = base1;
            k.muladd_multi_packed2_pf(
                &mut got0,
                &mut got1,
                &region,
                nsrcs,
                &coeffs0,
                &coeffs1,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
            );
            assert_eq!(got0, want0, "dst0 len {}", len);
            assert_eq!(got1, want1, "dst1 len {}", len);
        }
    }

    #[test]
    fn muladd_multi_packed_expanded_matches_canonical() {
        if !std::arch::is_aarch64_feature_detected!("neon") {
            return;
        }
        let k = ClmulNeon;
        for nsrcs in [1usize, 2, 5, 8, 9, 16, 24, 32, 48, 64] {
            for len in [BLK, BLK * 8, 33usize, 100] {
                let srcs: Vec<Vec<u8>> = (0..nsrcs)
                    .map(|i| {
                        let mut s = vec![0u8; len];
                        fill(&mut s, 0x1e70 + i as u64 * 17 + len as u64);
                        s
                    })
                    .collect();
                let padded = len.div_ceil(BLK) * BLK;
                let mut region = vec![0u8; nsrcs * padded];
                for (lane, src) in srcs.iter().enumerate() {
                    for j in 0..padded / BLK {
                        let lo = j * BLK;
                        let hi = (lo + BLK).min(len);
                        if hi > lo {
                            region[32 * (lane + nsrcs * j)..32 * (lane + nsrcs * j) + (hi - lo)]
                                .copy_from_slice(&src[lo..hi]);
                        }
                    }
                }
                for coeff1 in [false, true] {
                    let coeffs: Vec<u16> = if coeff1 {
                        vec![1u16; nsrcs]
                    } else {
                        (0..nsrcs)
                            .map(|i| {
                                if i % 7 == 6 {
                                    0
                                } else {
                                    0x120 + (i as u16) * 0x1b7
                                }
                            })
                            .collect()
                    };
                    let mut d0 = vec![0u8; len];
                    fill(&mut d0, 0x456);
                    let mut canonical = d0.clone();
                    k.muladd_multi_packed(&mut canonical, &region, nsrcs, &coeffs);

                    let mut expanded = vec![0u8; k.packed_expanded_len(len, nsrcs)];
                    k.expand_packed_region(&mut expanded, &region, nsrcs, len);
                    let mut got = d0;
                    k.muladd_multi_packed_expanded_pf(
                        &mut got,
                        &region,
                        &expanded,
                        nsrcs,
                        &coeffs,
                        std::ptr::null(),
                        std::ptr::null(),
                    );
                    assert_eq!(
                        got, canonical,
                        "nsrcs {} len {} coeff1 {}",
                        nsrcs, len, coeff1
                    );
                }
            }
        }
    }

}
