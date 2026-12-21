// isolated kernel throughput bench: single-threaded, cache-resident tiles
use parpar_gf16::kernel::GfKernel;
use std::time::Instant;

fn bench(k: &dyn GfKernel, name: &str) {
    let len = 16384usize;
    let nsrc = 4usize;
    let mut seed = 0xabcdefu64;
    let mut rnd = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed as u8
    };
    let srcs: Vec<Vec<u8>> = (0..nsrc).map(|_| (0..len).map(|_| rnd()).collect()).collect();
    let coeffs: Vec<u16> = if std::env::var("KBENCH_DENSE").is_ok() {
        // realistic gf16-density coefficients (production matrices average 8 deps/row)
        (0..nsrc).map(|i| (0x1234u16).wrapping_add(i as u16 * 0x31CD)).collect()
    } else {
        (0..nsrc).map(|i| 2u16 + i as u16 * 31).collect()
    };
    let mut dst = vec![0u8; len];
    for _ in 0..3 {
        for (s, c) in srcs.iter().zip(&coeffs) {
            k.muladd(&mut dst, s, *c);
        }
    }
    let reps = 1500;
    let t = Instant::now();
    for _ in 0..reps {
        for (s, c) in srcs.iter().zip(&coeffs) {
            k.muladd(&mut dst, s, *c);
        }
    }
    let el = t.elapsed().as_secs_f64();
    let bytes = (len * nsrc * reps) as f64;
    println!("{}: {:.2} GB/s muladd ({})", name, bytes / el / 1e9, k.name());
    println!("  dst0={}", dst[0]);
}

fn main() {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("ssse3") {
            bench(&parpar_gf16::shuffle_sse::ShuffleSse, "shuffle_sse");
        }
        bench(&parpar_gf16::xor_sse::XorSse, "xor_sse");
        bench(
            &parpar_gf16::xor_sse::XorJitSse(parpar_gf16::xor_sse::XorSse),
            "xorjit_sse",
        );
    }
    bench(&parpar_gf16::kernel::Lookup, "lookup");
}
