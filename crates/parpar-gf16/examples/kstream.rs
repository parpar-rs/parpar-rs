// streaming kernel throughput: large buffers, everything comes from RAM -
// the production memory regime, unlike cache-hot kbench
#[cfg(target_arch = "x86_64")]
use parpar_gf16::kernel::GfKernel;
#[cfg(target_arch = "x86_64")]
use std::time::Instant;

#[cfg(target_arch = "x86_64")]
fn bench_stream(k: &dyn GfKernel, name: &str, len: usize) {
    let nsrc = 4usize;
    let mut seed = 0xabcdefu64;
    let mut rnd = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed as u8
    };
    let srcs: Vec<Vec<u8>> = (0..nsrc)
        .map(|_| (0..len).map(|_| rnd()).collect())
        .collect();
    let coeffs: Vec<u16> = (0..nsrc).map(|i| 2u16 + i as u16 * 31).collect();
    let mut dst = vec![0u8; len];
    // single pass over the full length - every byte streamed from RAM once
    let reps = 3;
    let t = Instant::now();
    for _ in 0..reps {
        for (s, c) in srcs.iter().zip(&coeffs) {
            k.muladd(&mut dst, s, *c);
        }
    }
    let el = t.elapsed().as_secs_f64();
    let bytes = (len * nsrc * reps) as f64;
    println!(
        "{}: {:.2} GB/s muladd streaming len={}MB ({})",
        name,
        bytes / el / 1e9,
        len >> 20,
        k.name()
    );
    println!("  dst0={}", dst[0]);
}

#[cfg(target_arch = "x86_64")]
fn main() {
    let len = 16usize << 20; // 16MB per src - far beyond L2
    if std::arch::is_x86_feature_detected!("ssse3") {
        bench_stream(&parpar_gf16::shuffle_sse::ShuffleSse, "shuffle_sse", len);
    }
    bench_stream(
        &parpar_gf16::xor_sse::XorJitSse(parpar_gf16::xor_sse::XorSse),
        "xorjit_sse",
        len,
    );
}

#[cfg(not(target_arch = "x86_64"))]
fn main() {
    eprintln!("kstream measures x86 kernel variants - nothing to bench on this target");
}
