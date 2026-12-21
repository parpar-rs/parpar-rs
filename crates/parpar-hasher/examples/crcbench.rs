use std::time::Instant;
fn main() {
    let n = 64 * 1024 * 1024usize;
    let buf = vec![0xabu8; n];
    // warm
    let mut c = parpar_hasher::crc32::Crc32::new();
    c.update(&buf);
    for _ in 0..3 {
        let t = Instant::now();
        let mut c = parpar_hasher::crc32::Crc32::new();
        c.update(&buf);
        let dt = t.elapsed().as_secs_f64();
        eprintln!("crc32: {:.3} GB/s (val {:08x})", n as f64 / dt / 1e9, c.finish(&[]));
    }
}
