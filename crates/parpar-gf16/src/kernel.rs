//! Kernel dispatch: each GF method provides packed prepare/finish transforms
//! plus a packed multiply-accumulate core, mirroring the C++ Galois16Mul
//! interface. Regions are stored in the kernel's packed layout; get_output
//! unpacks on read so the external contract stays byte-identical.

use crate::gf;

/// Method ids (subset of the C++ GF16_METHODS enum) the native proc knows.
pub mod method {
    /// Method id: automatic selection.
    pub const AUTO: i32 = 0;
    /// Method id: portable lookup-table kernel.
    pub const LOOKUP: i32 = 1;
    /// Method id: SSSE3 shuffle kernel.
    pub const SHUFFLE_SSE: i32 = 10;
    /// Method id: SSE2 XOR kernel.
    pub const XOR_SSE: i32 = 17;
    /// Method id: JIT-compiled SSE2 XOR kernel.
    pub const XORJIT_SSE: i32 = 18;
    /// Method id: AVX2 shuffle kernel.
    pub const SHUFFLE_AVX2: i32 = 12;
    /// Method id: JIT-compiled AVX2 XOR kernel.
    pub const XORJIT_AVX2: i32 = 19;
    /// Method id: JIT-compiled AVX-512 XOR kernel.
    pub const XORJIT_AVX512: i32 = 20;
    /// Method id: AVX-512 affine kernel.
    pub const AFFINE_AVX512: i32 = 23;
    /// Method id: AVX-512 two-way affine kernel.
    pub const AFFINE2X_AVX512: i32 = 26;
}

/// x86 cores with a microcoded/slow pshufb: Bonnell+Silvermont Atoms,
/// Conroe-era Core, AMD cat cores (Bobcat/Jaguar/Puma). par2cmdline-turbo
/// pretends SSSE3 doesn't exist on these because its XOR-JIT is ~3x the
/// shuffle kernel; our jit measures the same (Atom N2800: 1.73 vs 0.49
/// GB/s single-thread cache-hot).
#[cfg(target_arch = "x86_64")]
pub(crate) fn x86_slow_pshufb() -> bool {
    use std::sync::atomic::{AtomicU8, Ordering};
    static CACHE: AtomicU8 = AtomicU8::new(0);
    match CACHE.load(Ordering::Relaxed) {
        1 => return false,
        2 => return true,
        _ => {}
    }
    let slow = {
        let cpuid = std::arch::x86_64::__cpuid(1);
        let base_family = (cpuid.eax >> 8) & 0xf;
        let family = base_family
            + if base_family == 0xf {
                (cpuid.eax >> 20) & 0xff
            } else {
                0
            };
        let model = ((cpuid.eax >> 4) & 0xf)
            | if family == 6 || family == 0xf {
                (cpuid.eax >> 12) & 0xf0
            } else {
                0
            };
        let intel = family == 6
            && matches!(
                model,
                // Bonnell/Saltwell in-order + Silvermont/Airmont (slow shuffle)
                0x1c | 0x26 | 0x27 | 0x35 | 0x36 | 0x37 | 0x4a | 0x4c | 0x4d | 0x5a | 0x5d
                // Conroe/Merom: relatively slow pshufb
                | 0x0f | 0x16
            );
        // AMD family 0x14 Bobcat, 0x16 Jaguar/Puma - cat cores
        let amd = family == 0x14 || family == 0x16;
        intel || amd
    };
    CACHE.store(if slow { 2 } else { 1 }, Ordering::Relaxed);
    slow
}

/// One GF(2^16) multiply kernel implementation.
pub trait GfKernel: Send + Sync {
    /// Method identifier (GfMethod discriminant).
    fn id(&self) -> i32;
    /// Human-readable kernel name.
    fn name(&self) -> &'static str;
    /// Packed block size in bytes (covers block_len/2 u16 words).
    fn block_len(&self) -> usize;
    /// MethodInfo alignment (reporting only - unaligned loads are used).
    fn alignment(&self) -> usize;
    /// MethodInfo stride.
    fn stride(&self) -> usize;
    /// dst = packed form of src (dst.len() >= round_up(src.len(), block_len())).
    fn prepare(&self, dst: &mut [u8], src: &[u8]);
    /// Whether prepare is the identity byte copy plus zero padding. Kernels
    /// with a real byte rearrangement must keep the default false.
    fn prepare_is_identity(&self) -> bool {
        false
    }
    /// Output-side byte-copy finish; callers may skip materialising a
    /// contiguous packed intermediate when this is true.
    fn finish_is_identity(&self) -> bool {
        self.prepare_is_identity()
    }
    /// dst = linear form of packed src (dst.len() = src words*2 = region len).
    fn finish(&self, dst: &mut [u8], src: &[u8]);
    /// dst ^= src * coeff over a packed region.
    fn muladd(&self, dst: &mut [u8], src: &[u8], coeff: u16);
    /// dst ^= src_a * coeff_a ^ src_b * coeff_b in one dst sweep -
    /// mirrors the C++ procRegions=2 interleave: the dst tile is loaded
    /// and stored once for two inputs, halving dst traffic. Default is
    /// two sequential muladds; kernels override with a fused pass.
    fn muladd2(&self, dst: &mut [u8], src_a: &[u8], coeff_a: u16, src_b: &[u8], coeff_b: u16) {
        self.muladd(dst, src_a, coeff_a);
        self.muladd(dst, src_b, coeff_b);
    }
    /// dst ^= sum_i(srcs_i * coeffs_i) over a packed region - C++
    /// add_multi/procRegions: all inputs share one dst sweep (and kernels
    /// may fuse further, e.g. clmul accumulates up to 8 srcs before a
    /// single reduction). All srcs must have the same length; coeffs are
    /// all >1 (callers route 0/1 separately). Default = muladd2 pairing.
    fn muladd_multi(&self, dst: &mut [u8], inputs: &[(&[u8], u16)]) {
        let mut it = inputs.iter();
        loop {
            match (it.next(), it.next()) {
                (Some(&(sa, ca)), Some(&(sb, cb))) => self.muladd2(dst, sa, ca, sb, cb),
                (Some(&(sa, ca)), None) => self.muladd(dst, sa, ca),
                _ => break,
            }
        }
    }
    /// muladd_multi with an output-prefetch hint: `pf_dst` may point at
    /// the dst region the caller will process next - kernels can issue
    /// prefetches while accumulating so the next tile's write-allocate
    /// misses overlap this sweep (C++ muladd_multi_packpf, pfFactor=0:
    /// the first region group prefetches one tile). May be null.
    fn muladd_multi_pf(&self, dst: &mut [u8], inputs: &[(&[u8], u16)], pf_dst: *const u8) {
        let _ = pf_dst;
        self.muladd_multi(dst, inputs);
    }
    /// Whether this kernel can consume block-interleaved input staging
    /// (C++ prepare_packed INTERLEAVE_INPUTS): a group of up to
    /// `interleave` inputs shares one contiguous region where input k's
    /// block j sits at `32*(k + interleave*j)` bytes. Interleaving turns
    /// the N src streams of a fused muladd into one sequential walk,
    /// which is how C++ keeps the prefetcher ahead on multiply-bound
    /// workloads.
    fn supports_packed(&self) -> bool {
        false
    }
    /// Maximum inputs per block-interleaved staging group. This is a
    /// layout property of the packed kernel path, independent of how many
    /// regions the non-packed multi-source entry point fuses per sweep.
    fn packed_interleave(&self) -> usize {
        8
    }
    /// dst ^= sum_k(src_k * coeffs_k) where region is the interleaved
    /// group: `interleave` inputs, src k's data over `len` output bytes
    /// at `region[32*(k + interleave*j) ..]` per 32B block j.
    /// `coeffs.len() == interleave`. Default decomposes per-src into a
    /// scratch buffer - correct for any kernel; supported kernels
    /// override with a fused stride read.
    fn muladd_multi_packed(&self, dst: &mut [u8], region: &[u8], interleave: usize, coeffs: &[u16]) {
        let block = 32;
        let len = dst.len();
        let mut scratch = vec![0u8; len];
        for (k, &c) in coeffs.iter().enumerate().take(interleave) {
            if c == 0 {
                continue;
            }
            for (i, s) in scratch.iter_mut().enumerate() {
                let b = i / block;
                let off = i % block;
                *s = region[32 * (k + interleave * b) + off];
            }
            self.muladd(dst, &scratch[..len], c);
        }
    }
    /// muladd_multi_packed with packpf prefetch hints. `pf_dst` is the
    /// next output tile (write intent); `pf_in` is a read-intent stream,
    /// normally the next round's input region. Either may be null.
    fn muladd_multi_packed_pf(
        &self,
        dst: &mut [u8],
        region: &[u8],
        interleave: usize,
        coeffs: &[u16],
        pf_dst: *const u8,
        pf_in: *const u8,
    ) {
        let _ = (pf_dst, pf_in);
        self.muladd_multi_packed(dst, region, interleave, coeffs);
    }
    /// Whether this kernel can multiply one packed input group into two
    /// output tiles in a single pass, sharing input loads/deinterleaving.
    fn supports_packed2(&self) -> bool {
        false
    }
    /// Two-output variant of [`GfKernel::muladd_multi_packed_pf`]. The
    /// default is just two independent passes.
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
        self.muladd_multi_packed_pf(dst0, region, interleave, coeffs0, pf_dst0, pf_in);
        self.muladd_multi_packed_pf(dst1, region, interleave, coeffs1, pf_dst1, pf_in);
    }
    /// Whether this kernel has an expanded plane representation for a
    /// block-interleaved group tile. The representation is internal to the
    /// multiply path; the canonical staging layout remains unchanged.
    fn supports_packed_expanded(&self) -> bool {
        false
    }
    /// Bytes needed by [`GfKernel::expand_packed_region`] for one group tile.
    fn packed_expanded_len(&self, len: usize, interleave: usize) -> usize {
        let _ = (len, interleave);
        0
    }
    /// Transform one canonical interleaved group tile into this kernel's
    /// expanded representation. `region` uses the layout documented for
    /// [`GfKernel::muladd_multi_packed`].
    fn expand_packed_region(
        &self,
        scratch: &mut [u8],
        region: &[u8],
        interleave: usize,
        len: usize,
    ) {
        let _ = (scratch, region, interleave, len);
    }
    /// Multiply from the expanded representation. `region` is also supplied
    /// so coefficient-1 lanes can keep the cheap canonical XOR path.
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
        let _ = expanded;
        self.muladd_multi_packed_pf(dst, region, interleave, coeffs, pf_dst, pf_in);
    }
    /// dst = src * coeff (overwrite) over a packed region.
    fn mul(&self, dst: &mut [u8], src: &[u8], coeff: u16);
}

/// The generic lookup kernel: identity packing over 8-byte blocks and the
/// scalar 512-entry table multiply.
pub struct Lookup;

impl GfKernel for Lookup {
    fn id(&self) -> i32 {
        method::LOOKUP
    }
    fn name(&self) -> &'static str {
        "Lookup"
    }
    fn block_len(&self) -> usize {
        8
    }
    fn alignment(&self) -> usize {
        8
    }
    fn stride(&self) -> usize {
        8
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
        gf::muladd_region(dst, src, dst.len().min(src.len()), coeff);
    }
    fn mul(&self, dst: &mut [u8], src: &[u8], coeff: u16) {
        gf::mul_region(dst, src, dst.len().min(src.len()), coeff);
    }
}

/// Re-labels a kernel's method id/name for cases where one Rust
/// implementation serves multiple C++ method ids (identical transform, the
/// name is C++ method metadata).
struct Renamed {
    inner: Box<dyn GfKernel>,
    id: i32,
    name: &'static str,
}

fn renamed(inner: impl GfKernel + 'static, id: i32, name: &'static str) -> Box<dyn GfKernel> {
    Box::new(Renamed {
        inner: Box::new(inner),
        id,
        name,
    })
}

impl GfKernel for Renamed {
    fn id(&self) -> i32 {
        self.id
    }
    fn name(&self) -> &'static str {
        self.name
    }
    fn block_len(&self) -> usize {
        self.inner.block_len()
    }
    fn alignment(&self) -> usize {
        self.inner.alignment()
    }
    fn stride(&self) -> usize {
        self.inner.stride()
    }
    fn prepare(&self, dst: &mut [u8], src: &[u8]) {
        self.inner.prepare(dst, src)
    }
    fn prepare_is_identity(&self) -> bool {
        self.inner.prepare_is_identity()
    }
    fn finish(&self, dst: &mut [u8], src: &[u8]) {
        self.inner.finish(dst, src)
    }
    fn muladd(&self, dst: &mut [u8], src: &[u8], coeff: u16) {
        self.inner.muladd(dst, src, coeff)
    }
    fn muladd2(&self, dst: &mut [u8], src_a: &[u8], coeff_a: u16, src_b: &[u8], coeff_b: u16) {
        self.inner.muladd2(dst, src_a, coeff_a, src_b, coeff_b)
    }
    fn mul(&self, dst: &mut [u8], src: &[u8], coeff: u16) {
        self.inner.mul(dst, src, coeff)
    }
}

/// Pick a kernel for a method id. When the requested method has no native
/// implementation yet, the best available native kernel is used instead -
/// all kernels compute identical results, the choice only affects speed.
/// The proc reports the kernel actually used via info().
/// The method id the native auto pick resolves to on this CPU - used by
/// the solver to route `auto` (method 0) through the native kernel table.
pub fn auto_id() -> i32 {
    pick(0).id()
}

/// Instantiate a kernel by method id; 0 auto-selects for the current CPU.
pub fn pick(method_id: i32) -> Box<dyn GfKernel> {
    // tests override auto-selection for machine-independent layout tuning:
    // pass planning reads grouping/chunk sizing off the auto kernel, so
    // machines with different SIMD support otherwise compute different
    // pass counts for identical inputs
    let method_id = if method_id == 0 {
        std::env::var("PARPAR_FORCE_METHOD")
            .ok()
            .and_then(|v| v.parse::<i32>().ok())
            .unwrap_or(0)
    } else {
        method_id
    };
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::is_x86_feature_detected as f;
        let avx512 = f!("avx512f") && f!("avx512bw") && f!("avx512vl");
        let vbmi = avx512 && f!("avx512vbmi");
        let gfni = f!("gfni");
        // C++ default_method: GFNI affine beats VBMI beats AVX512 beats AVX2
        if gfni && avx512 {
            return match method_id {
                21 => Box::new(crate::affine::AffineGfni),
                22 => Box::new(crate::affine::AffineAvx2),
                23 => Box::new(crate::affine::AffineAvx512),
                24 => Box::new(crate::affine::Affine2xGfni),
                25 => Box::new(crate::affine::Affine2xAvx2),
                26 => Box::new(crate::affine::Affine2xAvx512),
                14 if vbmi => Box::new(crate::shuffle_vbmi::ShuffleVbmi),
                13 => Box::new(crate::shuffle_avx512::ShuffleAvx512),
                16 => Box::new(crate::shuffle2x::Shuffle2xAvx512),
                20 => Box::new(crate::xor_avx512::XorAvx512),
                m if m == method::LOOKUP => Box::new(Lookup),
                2 => renamed(Lookup, 2, "Lookup (SSE2)"),
                3 => renamed(Lookup, 3, "3-part Lookup"),
                _ => Box::new(crate::affine::AffineAvx512),
            };
        }
        if gfni && f!("avx2") {
            return match method_id {
                21 => Box::new(crate::affine::AffineGfni),
                22 => Box::new(crate::affine::AffineAvx2),
                24 => Box::new(crate::affine::Affine2xGfni),
                25 => Box::new(crate::affine::Affine2xAvx2),
                m if m == method::LOOKUP => Box::new(Lookup),
                2 => renamed(Lookup, 2, "Lookup (SSE2)"),
                3 => renamed(Lookup, 3, "3-part Lookup"),
                _ => Box::new(crate::affine::AffineAvx2),
            };
        }
        if vbmi {
            return match method_id {
                14 => Box::new(crate::shuffle_vbmi::ShuffleVbmi),
                13 => Box::new(crate::shuffle_avx512::ShuffleAvx512),
                16 => Box::new(crate::shuffle2x::Shuffle2xAvx512),
                20 => Box::new(crate::xor_avx512::XorAvx512),
                m if m == method::LOOKUP => Box::new(Lookup),
                m if m == 2 || m == 3 => Box::new(Lookup),
                _ => Box::new(crate::shuffle_vbmi::ShuffleVbmi),
            };
        }
        // Shuffle AVX512 > Shuffle AVX2 > Lookup on capable hardware.
        if avx512 {
            return match method_id {
                13 => Box::new(crate::shuffle_avx512::ShuffleAvx512),
                16 => Box::new(crate::shuffle2x::Shuffle2xAvx512),
                20 => Box::new(crate::xor_avx512::XorAvx512),
                m if m == method::LOOKUP => Box::new(Lookup),
                m if m == 2 || m == 3 => Box::new(Lookup),
                _ => Box::new(crate::shuffle_avx512::ShuffleAvx512),
            };
        }
        if f!("avx2") {
            return match method_id {
                // lookup-sse / 3p_lookup: same byte-table math as Lookup
                // (C++ only differs in checksum/packing width)
                m if m == 2 || m == 3 => Box::new(Lookup),
                m if m == method::SHUFFLE_SSE => Box::new(crate::shuffle_sse::ShuffleSse),
                11 => renamed(crate::shuffle_sse::ShuffleSse, 11, "Shuffle (AVX)"),
                // shuffle2x-avx2 (15): dual-coefficient scheduling variant of
                // the same nibble-shuffle math - single-coeff kernel is equivalent
                m if m == 15 => Box::new(crate::shuffle2x::Shuffle2xAvx2),
                m if m == method::XOR_SSE => Box::new(crate::xor_sse::XorSse),
                m if m == method::XORJIT_SSE => {
                    Box::new(crate::xor_sse::XorJitSse(crate::xor_sse::XorSse))
                }
                m if m == method::XORJIT_AVX2 => Box::new(crate::xor_avx2::XorAvx2),
                m if m == method::LOOKUP => Box::new(Lookup),
                // Shuffle AVX2 is the fastest native kernel - auto and
                // unimplemented methods land here.
                _ => Box::new(crate::shuffle_avx2::ShuffleAvx2),
            };
        }
        // Pre-AVX2 x86 with fast pshufb and AVX (Sandy/Ivy Bridge): the
        // runtime-compiled XOR kernel outruns the nibble shuffle - its
        // straight-line pxor schedule exploits the deep OoO window while
        // the shuffle's serial nibble-pipeline stalls. Measured on an
        // i5-2415M Mac mini (create-multi 2 GiB: jit 30.7 s vs shuffle
        // 43.2 s wall; create-single 37.1 s vs 45.2 s). Requires the
        // accumulate-only blob scheme: the earlier (coeff, add) cache
        // exhausted its pool on this shape and looked artificially slow.
        if f!("ssse3") && !x86_slow_pshufb() && f!("avx") {
            return match method_id {
                m if m == method::LOOKUP => Box::new(Lookup),
                2 => renamed(Lookup, 2, "Lookup (SSE2)"),
                3 => renamed(Lookup, 3, "3-part Lookup"),
                m if m == method::XOR_SSE => Box::new(crate::xor_sse::XorSse),
                m if m == method::SHUFFLE_SSE => {
                    Box::new(crate::shuffle_sse::ShuffleSse)
                }
                11 => renamed(crate::shuffle_sse::ShuffleSse, 11, "Shuffle (AVX)"),
                _ => Box::new(crate::xor_sse::XorJitSse(crate::xor_sse::XorSse)),
            };
        }
        // SSSE3-without-AVX (Penryn/Nehalem-class): the register-resident
        // xorjit with pair-shared subexpressions outruns shuffle in
        // production despite the fast pshufb - measured on a Core 2 Duo
        // E7500 (create-single 256MiB r10: 1.45s vs 1.94s). The jit exploits
        // the deep OoO window with dual accumulator chains, which the
        // shuffle kernel's serial nibble-pipeline cannot
        if f!("ssse3") && !x86_slow_pshufb() {
            return match method_id {
                m if m == method::LOOKUP => Box::new(Lookup),
                2 => renamed(Lookup, 2, "Lookup (SSE2)"),
                3 => renamed(Lookup, 3, "3-part Lookup"),
                m if m == method::XOR_SSE => Box::new(crate::xor_sse::XorSse),
                m if m == method::SHUFFLE_SSE => Box::new(crate::shuffle_sse::ShuffleSse),
                _ => Box::new(crate::xor_sse::XorJitSse(crate::xor_sse::XorSse)),
            };
        }
        // slow-shuffle or pre-SSSE3 x86: SSE2 is baseline on x86_64, so the
        // jit multiply is always available and beats Lookup by ~5x even on
        // cores where shuffle would have won (1.7 vs 0.33 GB/s on the Atom)
        if f!("sse2") {
            return match method_id {
                m if m == method::LOOKUP => Box::new(Lookup),
                2 => renamed(Lookup, 2, "Lookup (SSE2)"),
                3 => renamed(Lookup, 3, "3-part Lookup"),
                m if m == method::XOR_SSE => Box::new(crate::xor_sse::XorSse),
                m if m == method::SHUFFLE_SSE && f!("ssse3") => {
                    Box::new(crate::shuffle_sse::ShuffleSse)
                }
                _ => Box::new(crate::xor_sse::XorJitSse(crate::xor_sse::XorSse)),
            };
        }
        let _ = method_id;
        return Box::new(Lookup);
    }
    #[cfg(target_arch = "aarch64")]
    {
        // NEON is baseline on aarch64. CLMul NEON only needs the base-ISA
        // 8-bit polynomial multiply (pmull.8h) - the +pmull crypto extension
        // is for the 64-bit form, which this kernel does not use - so it is
        // available everywhere NEON is. It wins everywhere it was measured:
        // on Cortex-A72 (no crypto ext) CLMul with the canonical input
        // layout hits parity with par2cmdline-turbo (the expanded layout
        // that benefits Neoverse badly loses there - default_expanded_input
        // keys off the same crypto flag), and on crypto-capable cores CLMul
        // is what par2cmdline-turbo picks too.
        let sha3 = std::arch::is_aarch64_feature_detected!("sha3");
        return match method_id {
            m if m == 4 => Box::new(crate::shuffle_neon::ShuffleNeon),
            m if m == 28 => Box::new(crate::clmul_neon::ClmulNeon),
            m if m == 29 && sha3 => Box::new(crate::clmul_neon::ClmulSha3),
            m if m == method::LOOKUP => Box::new(Lookup),
            m if m == 2 || m == 3 => Box::new(Lookup),
            // C++ prefers CLMul SHA3 > NEON > Shuffle for >3 inputs
            _ if sha3 => Box::new(crate::clmul_neon::ClmulSha3),
            _ => Box::new(crate::clmul_neon::ClmulNeon),
        };
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        let _ = method_id;
        Box::new(Lookup)
    }
}

/// Explicit-method pick: returns None when the requested method is not
/// implemented natively or its ISA is unavailable (mirrors the C++ proc's
/// METHOD_REQUIRES init failure). `pick` keeps the permissive fallback for
/// coexistence paths; new_proc uses this for parity with C++ diagnostics.
pub fn pick_explicit(method_id: i32) -> Option<Box<dyn GfKernel>> {
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::is_x86_feature_detected as f;
        let avx2 = f!("avx2");
        let sse2 = f!("sse2");
        let ssse3 = f!("ssse3");
        let avx = f!("avx");
        return match method_id {
            0 => Some(pick(0)),
            m if m == method::LOOKUP => Some(Box::new(Lookup)),
            2 => Some(renamed(Lookup, 2, "Lookup (SSE2)")),
            3 => Some(renamed(Lookup, 3, "3-part Lookup")),
            // lookup-sse / 3p_lookup: equivalent byte-table math in the C++
            // impls, no extra ISA requirements
            m if m == 2 || m == 3 => Some(Box::new(Lookup)),
            m if m == method::SHUFFLE_SSE && ssse3 => {
                Some(Box::new(crate::shuffle_sse::ShuffleSse))
            }
            m if m == 11 && avx => {
                Some(renamed(crate::shuffle_sse::ShuffleSse, 11, "Shuffle (AVX)"))
            }
            m if m == method::SHUFFLE_AVX2 && avx2 => {
                Some(Box::new(crate::shuffle_avx2::ShuffleAvx2))
            }
            m if m == 15 && avx2 => Some(Box::new(crate::shuffle2x::Shuffle2xAvx2)),
            16 if f!("avx512f") && f!("avx512bw") => {
                Some(Box::new(crate::shuffle2x::Shuffle2xAvx512))
            }
            m if m == method::XOR_SSE && sse2 => Some(Box::new(crate::xor_sse::XorSse)),
            m if m == method::XORJIT_SSE && sse2 => {
                Some(Box::new(crate::xor_sse::XorJitSse(crate::xor_sse::XorSse)))
            }
            m if m == method::XORJIT_AVX2 && avx2 => Some(Box::new(crate::xor_avx2::XorAvx2)),
            // Shuffle (AVX512): C++ requires AVX512F+VL+BW
            13 if f!("avx512f") && f!("avx512bw") && f!("avx512vl") => {
                Some(Box::new(crate::shuffle_avx512::ShuffleAvx512))
            }
            // Shuffle (VBMI): C++ requires AVX512VBMI+VL
            14 if f!("avx512vbmi") && f!("avx512vl") => {
                Some(Box::new(crate::shuffle_vbmi::ShuffleVbmi))
            }
            // Xor-Jit (AVX512): C++ requires AVX512BW+VL
            20 if f!("avx512bw") && f!("avx512vl") => Some(Box::new(crate::xor_avx512::XorAvx512)),
            // Affine family: GFNI base + respective vector width
            21 | 24 if f!("gfni") && ssse3 => Some(if method_id == 21 {
                Box::new(crate::affine::AffineGfni) as Box<dyn GfKernel>
            } else {
                Box::new(crate::affine::Affine2xGfni)
            }),
            22 | 25 if f!("gfni") && avx2 => Some(if method_id == 22 {
                Box::new(crate::affine::AffineAvx2) as Box<dyn GfKernel>
            } else {
                Box::new(crate::affine::Affine2xAvx2)
            }),
            23 | 26 if f!("gfni") && f!("avx512f") && f!("avx512bw") && f!("avx512vl") => {
                Some(if method_id == 23 {
                    Box::new(crate::affine::AffineAvx512) as Box<dyn GfKernel>
                } else {
                    Box::new(crate::affine::Affine2xAvx512)
                })
            }
            _ => None,
        };
    }
    #[cfg(target_arch = "aarch64")]
    {
        match method_id {
            0 => Some(pick(0)),
            m if m == method::LOOKUP => Some(Box::new(Lookup)),
            2 => Some(renamed(Lookup, 2, "Lookup (SSE2)")),
            3 => Some(renamed(Lookup, 3, "3-part Lookup")),
            m if m == 2 || m == 3 => Some(Box::new(Lookup)),
            // NEON is baseline on aarch64
            4 => Some(Box::new(crate::shuffle_neon::ShuffleNeon)),
            // CLMul NEON uses only base-ISA pmull.8h - no crypto ext needed
            28 => Some(Box::new(crate::clmul_neon::ClmulNeon)),
            29 if std::arch::is_aarch64_feature_detected!("sha3") => {
                Some(Box::new(crate::clmul_neon::ClmulSha3))
            }
            _ => None,
        }
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        match method_id {
            0 => Some(pick(0)),
            m if m == method::LOOKUP => Some(Box::new(Lookup)),
            // report the method-table names like the other arch fallbacks
            // so kernel_meta parity holds on scalar-only targets
            2 => Some(renamed(Lookup, 2, "Lookup (SSE2)")),
            3 => Some(renamed(Lookup, 3, "3-part Lookup")),
            _ => None,
        }
    }
}

/// Static per-method info, mirroring `Galois16Mul::info()` on x86-64
/// (id, name, alignment, stride, idealChunkSize, idealInputMultiple).
/// SVE/RVV entries report stride 0, matching `gf16_sve_get_size`/
/// `gf16_rvv_get_size` returning 0 on amd64.
const METHOD_INFO: &[(i32, &str, u64, u64, u64, u32)] = &[
    (1, "Lookup", 8, 8, 32 * 1024, 1),
    (2, "Lookup (SSE2)", 16, 16, 32 * 1024, 1),
    (3, "3-part Lookup", 8, 8, 32 * 1024, 1),
    (4, "Shuffle (NEON)", 32, 32, 16 * 1024, 1),
    (5, "Shuffle-128 (SVE)", 16, 0, 16 * 1024, 3),
    (6, "Shuffle-128 (SVE2)", 16, 0, 16 * 1024, 3),
    (7, "Shuffle2x-128 (SVE2)", 32, 0, 8 * 1024, 6),
    (8, "Shuffle-512 (SVE2)", 64, 0, 8 * 1024, 4),
    (9, "Shuffle-128 (RVV)", 16, 0, 16 * 1024, 3),
    (10, "Shuffle (SSSE3)", 16, 32, 16 * 1024, 1),
    (11, "Shuffle (AVX)", 16, 32, 16 * 1024, 1),
    (12, "Shuffle (AVX2)", 32, 64, 8 * 1024, 1),
    (13, "Shuffle (AVX512)", 64, 128, 8 * 1024, 3),
    (14, "Shuffle (VBMI)", 64, 128, 8 * 1024, 4),
    (15, "Shuffle2x (AVX2)", 32, 32, 8 * 1024, 2),
    (16, "Shuffle2x (AVX512)", 64, 64, 8 * 1024, 6),
    (17, "Xor (SSE2)", 16, 256, 32 * 1024, 1),
    (18, "Xor-Jit (SSE2)", 16, 256, 64 * 1024, 1),
    (19, "Xor-Jit (AVX2)", 32, 512, 128 * 1024, 1),
    (20, "Xor-Jit (AVX512)", 64, 1024, 48 * 1024, 6),
    (21, "Affine (GFNI)", 16, 32, 8 * 1024, 3),
    (22, "Affine (GFNI+AVX2)", 32, 64, 4 * 1024, 3),
    (23, "Affine (GFNI+AVX512)", 64, 128, 4 * 1024, 6),
    (24, "Affine2x (GFNI)", 16, 16, 8 * 1024, 6),
    (25, "Affine2x (GFNI+AVX2)", 32, 32, 4 * 1024, 6),
    (26, "Affine2x (GFNI+AVX512)", 64, 64, 4 * 1024, 12),
    (27, "Affine (BMM)", 64, 64, 4 * 1024, 12),
    (28, "CLMul (NEON)", 32, 32, 8 * 1024, 3),
    (29, "CLMul (SHA3)", 32, 32, 8 * 1024, 3),
    (30, "CLMul (SVE2)", 16, 0, 8 * 1024, 8),
    (31, "CLMul (RVV+Zvbc)", 16, 0, 8 * 1024, 12),
];

/// `Galois16Mul::info(method)` - static method info. AUTO resolves through
/// the native kernel table so the reported method names what new_proc runs.
/// Out-of-range methods report Lookup, mirroring the C++ switch default.
pub fn method_info(method: i32) -> parpar_backend::MethodInfo {
    let resolved = if method == 0 { auto_id() } else { method };
    for &(id, name, alignment, stride, chunk, grouping) in METHOD_INFO {
        if id == resolved {
            // METHOD_INFO mirrors the x86-64 table. The NEON entries are
            // architecture-dependent in the C++ oracle: aarch64 fuses two
            // shuffle regions or eight clmul regions per pass, while 32-bit
            // ARM uses the smaller groupings shown in the static table.
            #[cfg(target_arch = "aarch64")]
            let grouping = match id {
                4 => 2,
                28 | 29 => 8,
                _ => grouping,
            };
            return parpar_backend::MethodInfo {
                id,
                name: name.to_string(),
                alignment,
                stride,
                target_chunk: chunk,
                target_grouping: grouping,
            };
        }
    }
    let l = &METHOD_INFO[0];
    parpar_backend::MethodInfo {
        id: 1,
        name: l.1.to_string(),
        alignment: l.2,
        stride: l.3,
        target_chunk: l.4,
        target_grouping: l.5,
    }
}

/// Round a byte count up to the kernel's packed block multiple.
pub fn packed_len(k: &dyn GfKernel, n: usize) -> usize {
    let b = k.block_len();
    n.div_ceil(b) * b
}
