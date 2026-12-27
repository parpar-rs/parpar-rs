//! Native GF(2^16) framework for ParPar - field arithmetic, coefficient
//! generation, scalar lookup kernels, and a synchronous GfProc.

#[cfg(target_arch = "x86_64")]
pub mod affine;
#[cfg(target_arch = "aarch64")]
pub mod clmul_neon;
pub mod gf;
pub mod inv;
pub mod kernel;
pub mod proc;
#[cfg(target_arch = "x86_64")]
pub mod shuffle2x;
#[cfg(target_arch = "x86_64")]
pub mod shuffle_avx2;
#[cfg(target_arch = "x86_64")]
pub mod shuffle_avx512;
#[cfg(target_arch = "aarch64")]
pub mod shuffle_neon;
#[cfg(target_arch = "x86_64")]
pub mod shuffle_sse;
#[cfg(target_arch = "x86_64")]
pub mod shuffle_vbmi;
#[cfg(target_arch = "x86_64")]
pub mod xor_avx2;
#[cfg(target_arch = "x86_64")]
pub mod xor_avx512;
#[cfg(target_arch = "x86_64")]
pub mod xor_sse;
#[cfg(target_arch = "x86_64")]
pub mod xorjit_sse;

pub use gf::{
    calc_table, gf16_exp, gf16_mul, gf16_mul2, gfmat_coeff, gfmat_coeff_from_log, gfmat_coeff_log,
    gfmat_input_log, mul_region, muladd_region, GF16_POLYNOMIAL,
};
pub use kernel::{method_info, packed_len, pick, pick_explicit, GfKernel};
pub mod range;
pub use proc::{EventQueues, NativeGfProc};
pub use range::CpuRangeBackend;

/// u64 atomic with a Mutex fallback on targets without 64-bit atomics
/// (ARMv5 lacks LDREXD - that arrives with ARMv6k). Same call surface as
/// AtomicU64 for the ops used here so call sites stay identical.
#[cfg(target_has_atomic = "64")]
pub type A64 = std::sync::atomic::AtomicU64;

#[cfg(not(target_has_atomic = "64"))]
pub struct A64(std::sync::Mutex<u64>);

#[cfg(not(target_has_atomic = "64"))]
impl A64 {
    pub const fn new(v: u64) -> Self {
        Self(std::sync::Mutex::new(v))
    }
    pub fn load(&self, _: std::sync::atomic::Ordering) -> u64 {
        *self.0.lock().unwrap()
    }
    pub fn store(&self, v: u64, _: std::sync::atomic::Ordering) {
        *self.0.lock().unwrap() = v;
    }
    pub fn fetch_add(&self, v: u64, _: std::sync::atomic::Ordering) -> u64 {
        let mut g = self.0.lock().unwrap();
        let p = *g;
        *g += v;
        p
    }
    pub fn fetch_sub(&self, v: u64, _: std::sync::atomic::Ordering) -> u64 {
        let mut g = self.0.lock().unwrap();
        let p = *g;
        *g -= v;
        p
    }
}

/// Whether this process is running on Apple aarch64 silicon. Linux arm64
/// virtual machines expose Apple as implementer 0x61; native macOS/iOS
/// aarch64 is Apple by construction. Always false off aarch64.
pub fn is_apple_arm() -> bool {
    if !cfg!(target_arch = "aarch64") {
        return false;
    }
    if cfg!(target_os = "macos") || cfg!(target_os = "ios") {
        return true;
    }
    #[cfg(all(target_arch = "aarch64", target_os = "linux"))]
    {
        if let Ok(cpuinfo) = std::fs::read_to_string("/proc/cpuinfo") {
            for line in cpuinfo.lines() {
                if let Some(v) = line.strip_prefix("CPU implementer") {
                    if let Some(hex) = v.split(':').nth(1).map(|s| s.trim()) {
                        if hex.eq_ignore_ascii_case("0x61") {
                            return true;
                        }
                    }
                }
            }
        }
    }
    false
}

/// Default for the expanded-input staging path (PARPAR_EXPANDED_INPUT).
/// Hoisting the deinterleave out of the per-output loop wins on
/// Neoverse-N1 but the 1.5x scratch stream measurably loses on Apple
/// cores (M4: ~7% slower create) and far worse on crypto-less ARMv8
/// cores (Cortex-A72: ~40% slower CLMul). Default on for aarch64 cores
/// with the crypto extension (the newer out-of-order parts it was tuned
/// on), off for everything else.
pub fn default_expanded_input() -> bool {
    if !cfg!(target_arch = "aarch64") {
        return false;
    }
    if is_apple_arm() {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        return has_arm_crypto();
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}

/// Whether the aarch64 CPU advertises the crypto extension (aes/pmull)
/// in /proc/cpuinfo. Used as a proxy for the newer out-of-order cores
/// (Neoverse, Cortex-A76+) the expanded staging and software prefetch
/// were tuned on; crypto-less cores (Cortex-A53/A55/A57/A72) prefer the
/// canonical layout and no self-prefetch. Always false off aarch64.
pub fn has_arm_crypto() -> bool {
    #[cfg(not(target_arch = "aarch64"))]
    return false;
    #[cfg(all(target_arch = "aarch64", target_os = "linux"))]
    {
        if let Ok(cpuinfo) = std::fs::read_to_string("/proc/cpuinfo") {
            for line in cpuinfo.lines() {
                if let Some(v) = line.strip_prefix("Features") {
                    if let Some(feats) = v.split(':').nth(1) {
                        return feats
                            .split_whitespace()
                            .any(|f| f == "aes" || f == "pmull");
                    }
                }
            }
        }
        return false;
    }
    #[cfg(all(target_arch = "aarch64", not(target_os = "linux")))]
    return std::arch::is_aarch64_feature_detected!("aes");
}
