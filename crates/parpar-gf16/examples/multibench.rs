//! microbenchmark: isolated multiply throughput for the exact workload
//! shape of a creation flush - interleaved staging, tiled outputs,
//! 8-input groups - across variable thread counts.
use parpar_gf16::kernel::{pick_explicit, packed_len};
use std::time::Instant;

fn main() {
    let threads: usize = std::env::var("MB_THREADS").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
    let tile: usize = std::env::var("MB_TILE").ok().and_then(|v| v.parse().ok()).unwrap_or(32768);
    let ninputs: usize = std::env::var("MB_INPUTS").ok().and_then(|v| v.parse().ok()).unwrap_or(16);
    let width: usize = std::env::var("MB_WIDTH").ok().and_then(|v| v.parse().ok()).unwrap_or(16);
    let nouts: usize = 200;
    let slice: usize = 1024 * 1024;

    let kernel = pick_explicit(0).expect("kernel");
    let plen = packed_len(&*kernel, slice);
    println!("kernel={} plen={} tile={} threads={} inputs={} width={}", kernel.name(), plen, tile, threads, ninputs, width);

    let nrounds = plen.div_ceil(tile);
    let stage = vec![0x5au8; nrounds * ninputs * tile];
    let mut outs = vec![0u8; nrounds * nouts * tile]; // [round][out][tile]
    let coeffs: Vec<Vec<u16>> = (0..ninputs)
        .map(|i| (0..nouts).map(|o| ((i * 7 + o * 13) % 65535 + 1) as u16).collect())
        .collect();
    let mut coeffs_flat: Vec<u16> = Vec::new();
    for o in 0..nouts {
        for c in coeffs.iter() {
            coeffs_flat.push(c[o]);
        }
    }

    let stagep = stage.as_ptr() as usize;
    let outp = outs.as_mut_ptr() as usize;
    let coeffp = coeffs_flat.as_ptr() as usize;
    let volume = (ninputs * nouts * plen) as f64 / 1e9;
    let reps: usize = std::env::var("MB_REPS").ok().and_then(|v| v.parse().ok()).unwrap_or(3);

    for rep in 0..reps {
        let t = Instant::now();
        if threads == 1 {
            unsafe { run_range(stagep, outp, coeffp, ninputs, width, nouts, nrounds, tile, 0, nrounds) };
        } else {
            let per = nrounds.div_ceil(threads);
            std::thread::scope(|s| {
                let mut hs = Vec::new();
                for th in 0..threads {
                    let lo = th * per;
                    let hi = ((th + 1) * per).min(nrounds);
                    if lo >= hi { break; }
                    hs.push(s.spawn(move || unsafe {
                        run_range(stagep, outp, coeffp, ninputs, width, nouts, nrounds, tile, lo, hi)
                    }));
                }
                for h in hs { h.join().unwrap(); }
            });
        }
        let el = t.elapsed();
        println!(
            "rep{}: {:.3}s -> {:.2} GB/s agg, {:.2} GB/s/core (vol {:.2}GB)",
            rep, el.as_secs_f64(), volume / el.as_secs_f64(), volume / el.as_secs_f64() / threads as f64, volume
        );
    }
    // consume outputs so nothing optimizes away
    println!("cksum {:x}", outs.iter().take(4096).fold(0u64, |a, &b| a.wrapping_add(b as u64)));
}

#[allow(clippy::too_many_arguments)]
unsafe fn run_range(
    stagep: usize,
    outp: usize,
    coeffp: usize,
    ninputs: usize,
    width: usize,
    nouts: usize,
    _nrounds: usize,
    tile: usize,
    lo: usize,
    hi: usize,
) {
    let kernel = pick_explicit(0).expect("kernel");
    let ngroups = ninputs.div_ceil(width);
    for r in lo..hi {
        let roundbase = r * ninputs * tile;
        for o in 0..nouts {
            let vals = std::slice::from_raw_parts(coeffp as *const u16, nouts * ninputs);
            let vals = &vals[o * ninputs..o * ninputs + ninputs];
            let dstbase = (r * nouts + o) * tile;
            let dst = std::slice::from_raw_parts_mut((outp + dstbase) as *mut u8, tile);
            let mut pf = std::ptr::null();
            for g in 0..ngroups {
                let ng = (ninputs - g * width).min(width);
                let base = roundbase + g * width * tile;
                let region = std::slice::from_raw_parts((stagep + base) as *const u8, ng * tile);
                kernel.muladd_multi_packed_pf(dst, region, ng, &vals[g * width..g * width + ng], pf, std::ptr::null());
                pf = std::ptr::null();
            }
        }
    }
}
