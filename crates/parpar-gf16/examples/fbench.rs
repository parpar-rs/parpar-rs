// isolated finish (untranspose) throughput for the xor kernel
#[cfg(target_arch = "x86_64")]
fn main() {
    use std::time::Instant;
    let len = 1024 * 1024usize;
    let mut plane = vec![0x33u8; len];
    let mut out = vec![0u8; len];
    let k = parpar_gf16::xor_sse::XorSse;
    use parpar_gf16::kernel::GfKernel;
    // warm then measure
    k.finish(&mut out, &plane);
    for _ in 0..3 {
        std::hint::black_box(&mut plane);
        let t = Instant::now();
        k.finish(&mut out, &plane);
        std::hint::black_box(&out);
        let dt = t.elapsed().as_secs_f64();
        eprintln!("finish: {:.1} ms ({:.0} MB/s)", dt * 1e3, len as f64 / dt / 1e9);
    }
}

#[cfg(not(target_arch = "x86_64"))]
fn main() {
    eprintln!("fbench measures the x86 xor kernel - nothing to bench on this target");
}
