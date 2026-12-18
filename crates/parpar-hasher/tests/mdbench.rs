use parpar_backend::HasherInput;
#[test]
fn mdbench() {
    let data = vec![0xabu8; 1 << 30];
    let t = std::time::Instant::now();
    let mut h = parpar_hasher::NativeHasherInput::new(1 << 30, Box::new([]));
    h.update(&data).unwrap();
    let mut out = [0u8; 64];
    let _ = h.end(&mut out);
    let s = t.elapsed().as_secs_f64();
    eprintln!("MD5x2 1GiB: {s:.2}s -> {:.2} GB/s", 1.0 / s);
}

#[test]
#[ignore]
fn x1_serial_bench() {
    // pure single-chain serial MD5 (file lane alone) - the floor for
    // single-file input hashing
    let data = vec![0xabu8; 1 << 30];
    let t = std::time::Instant::now();
    let mut ctx = parpar_hasher::FileMd5Ctx::new();
    ctx.update(&data);
    let d = ctx.finish();
    let s = t.elapsed().as_secs_f64();
    eprintln!("MD5x1 1GiB: {s:.2}s -> {:.2} GB/s (digest {:02x?})", 1.0 / s, &d[..4]);
}

#[test]
#[ignore]
fn asm_block_bench() {
    // dead-code asm port: worth re-measuring on wide OoO cores (M4)
    #[cfg(target_arch = "aarch64")]
    {
        let data = vec![0xabu8; 1 << 30];
        let mut st = [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476];
        let t = std::time::Instant::now();
        for blk in data.chunks(64) {
            parpar_hasher::md5_block_asm_bench(&mut st, blk);
        }
        let s = t.elapsed().as_secs_f64();
        eprintln!("MD5asm 1GiB: {s:.2}s -> {:.2} GB/s", 1.0 / s);
    }
}

#[test]
#[ignore]
fn x2_neon_bench() {
    // the intrinsic x2 NEON port (currently undispatched on aarch64)
    #[cfg(target_arch = "aarch64")]
    {
        let d0 = vec![0xabu8; 1 << 30];
        let d1 = vec![0xabu8; 1 << 30];
        let mut st = [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476,
                      0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476];
        let t = std::time::Instant::now();
        unsafe {
            for (b0, b1) in d0.chunks(64).zip(d1.chunks(64)) {
                parpar_hasher::md5_block_x2_neon(
                    st.as_mut_ptr(),
                    b0.as_ptr(),
                    b1.as_ptr(),
                );
            }
        }
        let s = t.elapsed().as_secs_f64();
        eprintln!("MD5x2neon 2x1GiB: {s:.2}s -> {:.2} GB/s state={:08x?}", 2.0 / s, &st[..4]);
    }
}

#[test]
#[ignore]
fn x2_asm_pair_bench() {
    // two independent asm-x1 calls per block: measures whether OoO overlap
    // of two asm chains can match the scalar lockstep x2
    #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
    {
        let d0 = vec![0xabu8; 1 << 30];
        let d1 = vec![0xabu8; 1 << 30];
        let mut s0 = [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476];
        let mut s1 = s0;
        let t = std::time::Instant::now();
        for (b0, b1) in d0.chunks(64).zip(d1.chunks(64)) {
            parpar_hasher::md5_block_asm_bench(&mut s0, b0);
            parpar_hasher::md5_block_asm_bench(&mut s1, b1);
        }
        let s = t.elapsed().as_secs_f64();
        eprintln!("MD5x2asm 2x1GiB: {s:.2}s -> {:.2} GB/s st={:08x?}", 2.0 / s, s0);
    }
}

#[test]
#[ignore]
fn mb_bench() {
    // multibuffer throughput: N independent 4MiB lanes per Md5Mb<N>
    fn bench<const N: usize>(name: &str) {
        let chunk = vec![0xabu8; 1 << 20];
        let mut m = parpar_hasher::md5mb::Md5Mb::<N>::new();
        let t = std::time::Instant::now();
        let mut total = 0usize;
        for _ in 0..64 {
            m.update(std::array::from_fn(|_| &chunk[..]));
            total += N * chunk.len();
        }
        let s = t.elapsed().as_secs_f64();
        eprintln!(
            "{name} {N}x4MiB: {s:.2}s -> {:.2} GB/s",
            total as f64 / s / 1e9
        );
    }
    bench::<4>("MD5mb4 ");
    bench::<8>("MD5mb8 ");
    bench::<16>("MD5mb16");
    bench::<32>("MD5mb32");
}

#[test]
#[ignore]
fn lane_prod_bench() {
    let gib = 1usize << 31;
    let chunk = vec![0xabu8; 4 << 20];
    let mut p = parpar_hasher::LaneProducer::new(4 << 20);
    let mut states = Vec::new();
    let t = std::time::Instant::now();
    let mut left = gib;
    while left > 0 {
        p.update(&chunk, &mut states);
        left -= chunk.len();
        states.clear();
    }
    let el = t.elapsed().as_secs_f64();
    eprintln!(
        "LaneProd 2GiB: {:.2}s -> {:.2} GB/s",
        el,
        gib as f64 / el / 1e9
    );
}
