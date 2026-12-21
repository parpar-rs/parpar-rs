use parpar_backend::HasherOutput;
use std::time::Instant;
fn main() {
    // replicate the output-hash burst: N recovery slices x 1MiB through
    // NativeHasherOutput exactly as the write path drives it
    for regions in [4usize, 8, 20] {
        let bufs: Vec<Vec<u8>> = (0..regions).map(|_| vec![0x5au8; 1024 * 1024]).collect();
        let refs: Vec<&[u8]> = bufs.iter().map(|b| b.as_slice()).collect();
        let mut h = parpar_hasher::NativeHasherOutput::new(regions as u32);
        // warm
        let _ = h.update(&refs);
        let mut out = vec![0u8; 16 * regions];
        let _ = h.get(&mut out);
        let mut h = parpar_hasher::NativeHasherOutput::new(regions as u32);
        let t = Instant::now();
        let _ = h.update(&refs);
        let dt_upd = t.elapsed().as_secs_f64();
        let t2 = Instant::now();
        let _ = h.get(&mut out);
        let dt_get = t2.elapsed().as_secs_f64();
        let mb = regions as f64;
        eprintln!(
            "regions={}: update {:.1}ms ({:.0} MB/s) get {:.1}ms",
            regions,
            dt_upd * 1e3,
            mb / dt_upd / 1e6 * 1e6 / 1024.0 / 1024.0 * 1024.0 * 1024.0 / 1e9,
            dt_get * 1e3
        );
    }
}
