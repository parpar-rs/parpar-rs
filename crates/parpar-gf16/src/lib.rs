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

pub use gf::{
    calc_table, gf16_exp, gf16_mul, gf16_mul2, gfmat_coeff, gfmat_coeff_from_log, gfmat_coeff_log,
    gfmat_input_log, mul_region, muladd_region, GF16_POLYNOMIAL,
};
pub use kernel::{method_info, packed_len, pick, pick_explicit, GfKernel};
pub mod range;
pub use proc::{EventQueues, NativeGfProc};
pub use range::CpuRangeBackend;

/// Default for the expanded-input staging path (PARPAR_EXPANDED_INPUT).
/// Hoisting the deinterleave out of the per-output loop wins on
/// Neoverse-N1 but the 1.5x scratch stream measurably loses on Apple
/// cores (M4: ~7% slower create) - default off there, on elsewhere on
/// aarch64, and off outside aarch64.
pub fn default_expanded_input() -> bool {
    if !cfg!(target_arch = "aarch64") {
        return false;
    }
    if cfg!(target_os = "macos") || cfg!(target_os = "ios") {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(cpuinfo) = std::fs::read_to_string("/proc/cpuinfo") {
            for line in cpuinfo.lines() {
                if let Some(v) = line.strip_prefix("CPU implementer") {
                    if let Some(hex) = v.split(':').nth(1).map(|s| s.trim()) {
                        if hex.eq_ignore_ascii_case("0x61") {
                            return false;
                        }
                    }
                }
            }
        }
    }
    true
}
