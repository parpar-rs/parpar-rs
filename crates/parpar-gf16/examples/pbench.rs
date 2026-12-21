// production-geometry multiply bench: replicates the exact cache access
// pattern of a creation flush - 12 inputs x 1MB slices, 26 outputs,
// tile-major iteration with output-inner tasks - standalone, no pipeline.
// Variants probe what destroys input-window reuse on small-cache cores.
#[cfg(target_arch = "x86_64")]
use parpar_gf16::kernel::GfKernel;
#[cfg(target_arch = "x86_64")]
use std::time::Instant;

#[cfg(target_arch = "x86_64")]
fn run(
    k: &dyn GfKernel,
    inputs: &[&[u8]],
    outputs: &mut [Vec<u8>],
    tile: usize,
    label: &str,
) {
    let ninputs = inputs.len();
    let nouts = outputs.len();
    let len = inputs[0].len();
    let nrounds = len.div_ceil(tile);
    let nflush: usize = std::env::var("PBENCH_FLUSHES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);
    let t = Instant::now();
    for _f in 0..nflush {
    for r in 0..nrounds {
        let toff = r * tile;
        let tl = (len - toff).min(tile);
        if std::env::var("PBENCH_ORDER").map(|s| s == "pair").unwrap_or(false) {
            // pairwise: inputs re-read once per output-PAIR, input hot for 2nd output
            for opair in (0..nouts).step_by(2) {
                for (i, inp) in inputs.iter().enumerate() {
                    for o in opair..(opair + 2).min(nouts) {
                        let dst = &mut outputs[o][toff..toff + tl];
                        let c = 0x1234u16.wrapping_add((i as u16).wrapping_mul(0x31CD)).wrapping_add((o as u16).wrapping_mul(0x5EED));
                        if o == 0 && i == 0 {
                            k.mul(dst, &inp[toff..toff + tl], c);
                        } else {
                            k.muladd(dst, &inp[toff..toff + tl], c);
                        }
                    }
                }
            }
        } else if std::env::var("PBENCH_ORDER").map(|s| s == "in").unwrap_or(false) {
            // input-inner: input tiles read once, output tiles pinned+retouched
            for (i, inp) in inputs.iter().enumerate() {
                for o in 0..nouts {
                    let dst = &mut outputs[o][toff..toff + tl];
                    let c = 0x1234u16.wrapping_add((i as u16).wrapping_mul(0x31CD)).wrapping_add((o as u16).wrapping_mul(0x5EED));
                    if o == 0 && i == 0 {
                        k.mul(dst, &inp[toff..toff + tl], c);
                    } else {
                        k.muladd(dst, &inp[toff..toff + tl], c);
                    }
                }
            }
        } else {
            for o in 0..nouts {
                let dst = &mut outputs[o][toff..toff + tl];
                for (i, inp) in inputs.iter().enumerate() {
                    let c = 0x1234u16.wrapping_add((i as u16).wrapping_mul(0x31CD)).wrapping_add((o as u16).wrapping_mul(0x5EED));
                    if o == 0 && i == 0 {
                        k.mul(dst, &inp[toff..toff + tl], c);
                    } else {
                        k.muladd(dst, &inp[toff..toff + tl], c);
                    }
                }
            }
        }
    }
    }
    let el = t.elapsed().as_secs_f64();
    // effective input-stream throughput: every input byte multiplied nouts times
    let volume = (len * ninputs * nouts * nflush) as f64;
    println!(
        "{}: {:.2} GB/s effective ({:.2}s, tile={}KB)",
        label,
        volume / el / 1e9,
        el,
        tile / 1024
    );
    println!("  chk={}", outputs[3][111]);
}

#[cfg(target_arch = "x86_64")]
fn main() {
    let ninputs = 12usize;
    let len = 1usize << 20; // 1MB slices
    let nouts = 26usize;
    let mut seed = 0x1234567u64;
    let mut rnd = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed as u8
    };
    let contiguous = std::env::var("PBENCH_CONTIG").is_ok();
    // contiguous: one arena, inputs adjacent slices - the scan across inputs
    // within a round becomes one forward walk instead of jumps between
    // scattered heap allocations. inputs1/inputs2 are independent copies so
    // rep0/rep1 match the separate-allocation case either way
    let mut arena = vec![0u8; if contiguous { ninputs * len } else { 0 }];
    if contiguous {
        for b in arena.iter_mut() {
            *b = rnd();
        }
    }
    let inputs_sep: Vec<Vec<u8>> = (0..ninputs)
        .map(|_| (0..len).map(|_| rnd()).collect())
        .collect();
    let input_refs: Vec<&[u8]> = if contiguous {
        arena.chunks(len).collect()
    } else {
        inputs_sep.iter().map(|v| &v[..]).collect()
    };
    let _ = &inputs_sep;
    let k: &dyn GfKernel = &parpar_gf16::xor_sse::XorJitSse(parpar_gf16::xor_sse::XorSse);

    // threaded variant: 2 crew threads splitting outputs per round,
    // mirroring the production stealing shape on the 2-core box
    let feed = std::env::var("PBENCH_FEED").is_ok();
    let nthreads: usize = std::env::var("PBENCH_THREADS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);
    let tile: usize = std::env::var("PBENCH_TILE_KB")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(64)
        * 1024;

    if feed {
        // feed simulator: stream reads+writes at ~memory rate in the background
        std::thread::spawn(|| {
            let mut buf = vec![0u8; 8 << 20];
            let mut acc = 0u64;
            loop {
                for chunk in buf.chunks_mut(4096) {
                    for b in chunk.iter_mut() {
                        *b = b.wrapping_add(1);
                    }
                    acc = acc.wrapping_add(chunk[0] as u64);
                }
                if acc == u64::MAX {
                    println!("{}", acc);
                }
            }
        });
    }

    for rep in 0..2 {
        let mut outputs: Vec<Vec<u8>> = (0..nouts).map(|_| vec![0u8; len]).collect();
        if nthreads == 1 {
            run(k, &input_refs, &mut outputs, tile, &format!("rep{} st", rep));
        } else {
            // flat output arena; each thread owns disjoint output slices
            let mut arena = vec![0u8; nouts * len];
            let nrounds = len.div_ceil(tile);
            let per = nouts.div_ceil(nthreads);
            let t = Instant::now();
            std::thread::scope(|s| {
                let base = arena.as_mut_ptr() as usize;
                let mut handles = Vec::new();
                for tid in 0..nthreads {
                    let ostart = tid * per;
                    if ostart >= nouts {
                        break;
                    }
                    let oend = (ostart + per).min(nouts);
                    let inputs = &input_refs;
                    handles.push(s.spawn(move || {
                        for r in 0..nrounds {
                            let toff = r * tile;
                            let tl = (len - toff).min(tile);
                            for o in ostart..oend {
                                let dst = unsafe {
                                    std::slice::from_raw_parts_mut(
                                        (base + o * len + toff) as *mut u8,
                                        tl,
                                    )
                                };
                                for (i, inp) in inputs.iter().enumerate() {
                                    let c = 0x1234u16.wrapping_add((i as u16).wrapping_mul(0x31CD)).wrapping_add((o as u16).wrapping_mul(0x5EED));
                                    if o == 0 && i == 0 {
                                        k.mul(dst, &inp[toff..toff + tl], c);
                                    } else {
                                        k.muladd(dst, &inp[toff..toff + tl], c);
                                    }
                                }
                            }
                        }
                    }));
                }
                for h in handles {
                    h.join().unwrap();
                }
            });
            let el = t.elapsed().as_secs_f64();
            let volume = (len * ninputs * nouts) as f64;
            println!(
                "rep{} mt{}: {:.2} GB/s effective ({:.2}s, tile={}KB)",
                rep,
                nthreads,
                volume / el / 1e9,
                el,
                tile / 1024
            );
            println!("  chk={}", arena[3 * len + 111]);
        }
    }
}

#[cfg(not(target_arch = "x86_64"))]
fn main() {}
