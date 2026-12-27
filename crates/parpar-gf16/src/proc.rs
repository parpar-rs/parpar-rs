//! Native GfProc: CPU implementation of the GF(2^16) multiply-accumulate
//! pipeline with a background worker thread, mirroring PAR2ProcCPU's
//! processQueue - hashing/IO on the pipeline thread overlaps with the GF
//! multiply on the worker.
//!
//! Semantics mirror PAR2ProcCPU + the shim's proc wrapper:
//! - `add_input` packs the input on the caller thread (like the C++
//!   prepare_packed in addInput) then hands it to the worker channel;
//!   it returns `AddResult::Full` when `staging_limit*batchsize` inputs
//!   are in flight (the C++ staging-area bound)
//! - the worker accumulates inputs into batches of `input_batchsize`; a
//!   batch flushes when full or on `end_input`; `InputDone` fires per
//!   input when its batch flush completes (staging freed)
//! - each input is zero-padded to `current_slice_size` and, for every
//!   recovery output j, XOR-accumulated with coefficient
//!   `gfmat_coeff(input_index, exponents[j])`
//! - the first flush after `set_recovery_slices` overwrites outputs
//!   (processing_add=false); later flushes accumulate
//! - `get_output` returns `current_slice_size` bytes plus a corruption
//!   self-check flag, processed in channel order after `end_input`

use crate::gf::{gfmat_coeff_from_log, gfmat_input_log};
use crate::kernel::{packed_len, pick_explicit, GfKernel};
use crate::A64;
use parpar_backend::{
    AddResult, BackendError, CpuSpec, GfCpuInfo, GfInfo, GfProc, ProcEvent, Result, SliceBuf,
};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Shared event mailboxes for native processors (one deque per proc_id).
pub type EventQueues = Arc<Mutex<HashMap<usize, VecDeque<ProcEvent>>>>;

struct StagedInput {
    buf: SliceBuf,
    input_index: i64,
    token: u64,
    coeffs: Vec<u16>, // one coefficient per recovery output
    packed: Vec<u8>,  // kernel-packed form, filled by the caller thread
    /// input ordinal within the current end_input epoch, assigned before
    /// packing. Direct staging uses it to derive fixed batch/frame slots.
    seq: u64,
    /// direct-to-interleaved staging target written by a pack thread. When
    /// present, `packed` is empty and the original input storage has already
    /// been released; the bytes live in the shared frame at this lane.
    direct: Option<DirectTarget>,
}

/// GF(2^16) lane checksum (gf16_checksum_generic equivalent): each u16 lane
/// of a u64 word evolves as c = c*2 ^ data.
#[inline(always)]

#[cfg(target_arch = "x86_64")]
fn jit_engaged() -> u64 {
    crate::xorjit_sse::JIT_ENGAGED.load(Ordering::Relaxed)
}
#[cfg(not(target_arch = "x86_64"))]
fn jit_engaged() -> u64 {
    0
}
#[cfg(target_arch = "x86_64")]
fn jit_fallbacks() -> u64 {
    crate::xorjit_sse::JIT_FALLBACK.load(Ordering::Relaxed)
}
#[cfg(not(target_arch = "x86_64"))]
fn jit_fallbacks() -> u64 {
    0
}

fn mul2x4(v: u64) -> u64 {
    const MASK: u64 = 0x0001_0001_0001_0001;
    (v.wrapping_mul(2) & !MASK) ^ ((v >> 15) & MASK).wrapping_mul(0x100B)
}

fn cksum_update(mut c: u64, data: &[u8]) -> u64 {
    let mut chunks = data.chunks_exact(8);
    for w in &mut chunks {
        c = mul2x4(c) ^ u64::from_le_bytes(w.try_into().unwrap());
    }
    let rem = chunks.remainder();
    if !rem.is_empty() {
        let mut buf = [0u8; 8];
        buf[..rem.len()].copy_from_slice(rem);
        c = mul2x4(c) ^ u64::from_le_bytes(buf);
    }
    c
}

fn output_cksums_disabled() -> bool {
    static DISABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *DISABLED.get_or_init(|| {
        std::env::var("PARPAR_NO_CKSUM")
            .map(|v| v != "0")
            .unwrap_or(false)
    })
}

/// Crew size for the auto (no -t) case: hardware concurrency, minus one
/// core on small machines. Feed/hash/output side lanes run alongside the
/// crew, so a full `nproc` crew oversubscribes small hosts - on a 4-core
/// Gracemont N100, `nproc-1` is ~5% faster wall clock on both the
/// single-file and multi-file create shapes.
fn auto_thread_count() -> i32 {
    let n = std::thread::available_parallelism()
        .map(|n| n.get() as i32)
        .unwrap_or(1);
    // 2-core hosts: reserving a core for the side lanes halves the multiply
    // throughput, and the feed lane is not continuously saturated anyway -
    // measured on Core 2 Duo E7500 (2C): crew of 2 creates in 1.93s vs 2.45s
    // with a crew of 1. Oversubscription beats serialization there.
    if n <= 2 { n } else if n <= 8 { (n - 1).max(1) } else { n }
}

/// Caller/worker shared configuration: caller methods validate against
/// atomics while the worker owns the compute state. Config mutations go
/// through the command channel so the worker sees them in FIFO order.
struct Shared {
    exponents_set: AtomicBool,
    outputs_count: AtomicUsize,
    current_slice_size: A64,
    /// inputs handed to the worker but not yet flushed (staging bound)
    pending: AtomicUsize,
    num_threads: AtomicI32,
    progress_on: AtomicBool,
    closed: AtomicBool,
    /// worker exited - sends fail fast instead of queueing forever
    worker_dead: AtomicBool,
    /// recycled per-slice packed staging buffers: the worker returns them
    /// when a batch flushes so add_input avoids a 4MB alloc+memset per
    /// slice (C++ keeps fixed staging slots instead)
    packed_pool: Mutex<Vec<Vec<u8>>>,
    /// Opt-in fixed staging frames for identity-prepare packed kernels
    /// (PARPAR_DIRECT_STAGE=1). Pack threads write input bytes straight
    /// into their final interleaved positions, overlapping the copy with
    /// the previous batch's multiply like the reference transfer thread.
    direct_plan: Mutex<Option<Arc<DirectPlan>>>,
    /// Batch size frozen when direct staging is first planned. Batch size
    /// is scheduling-only, so keeping it stable preserves frame alignment
    /// even if the recovery-output count changes mid-stream.
    direct_batch: AtomicUsize,
    /// PARPAR_PERF instrumentation: nanoseconds accumulated per stage
    perf_prepare_ns: A64,
    perf_direct_inputs: A64,
    perf_full_events: A64,
    perf_flush_ns: A64,
    perf_recv_idle_ns: A64,
    perf_flush_count: A64,
}

/// A slice awaiting packing. Packing (byte rearrangement into kernel
/// layout) is a pure function of the input bytes, so it runs on dedicated
/// pack threads instead of the caller thread - the caller only enqueues.
/// Inputs may consequently reach the worker out of order across pack
/// threads; multiplication order within a batch is irrelevant because the
/// coefficient travels with the input and XOR accumulation is commutative.
/// The only real ordering constraint is that every Input precedes End,
/// which end_input enforces by draining the in-flight count first.
struct PackJob {
    buf: SliceBuf,
    input_index: i64,
    coeffs: Vec<u16>,
    token: u64,
    plen: usize,
    seq: u64,
    direct: Option<DirectTarget>,
}

/// Inputs must reach the worker in submission order (the reference backend
/// packs them in order on its transfer thread, and InputDone completion
/// order is observable at the pipeline layer). Pack jobs finish out of
/// order across the pack threads, so whichever thread finishes inserts its
/// result here and flushes the contiguous run starting at next_seq; sends
/// are serialized by the mutex, restoring order.
struct PackDispatch {
    next_seq: u64,
    ready: std::collections::BTreeMap<u64, StagedInput>,
}

/// In-flight pack jobs for the end_input drain: incremented when the job
/// is enqueued (so end_input can never observe a premature zero), decremented
/// after the packed input has been handed to the worker channel.
struct PackSync {
    inflight: Mutex<usize>,
    cv: std::sync::Condvar,
}

enum DirectClaim {
    Disabled,
    Busy,
    Target(DirectTarget),
}

#[derive(Clone)]
struct DirectTarget {
    plan: Arc<DirectPlan>,
    batch_index: usize,
    frame: usize,
    lane: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct StageGeometry {
    batch: usize,
    tile_len: usize,
    pack_width: usize,
    block_len: usize,
    group_pitch: usize,
    round_stride: usize,
}

fn configured_stage_skew(span: usize) -> usize {
    static SKEW_ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let enabled = *SKEW_ON.get_or_init(|| {
        std::env::var("PARPAR_STAGE_SKEW")
            .map(|v| v != "0")
            .unwrap_or(false)
    });
    if !enabled {
        return 0;
    }
    // Keep consecutive group streams 1KiB out of phase modulo the 4KiB
    // L1D set period, rounded to whole cache lines and capped as in the
    // independent Neoverse implementation. At width16 the unskewed pitch
    // is commonly an exact 4KiB multiple.
    let residue = span % 4096;
    let wanted = (1024 + 4096 - residue) % 4096;
    wanted.min(span / 8) / 64 * 64
}

impl StageGeometry {
    fn new(batch: usize, tile_len: usize, pack_width: usize, block_len: usize) -> Self {
        let pack_width = pack_width.max(1);
        let span = pack_width * tile_len;
        let skew = configured_stage_skew(span);
        let group_pitch = span + skew;
        let groups = batch.div_ceil(pack_width).max(1);
        let last_width = (batch - (groups - 1) * pack_width).min(pack_width);
        let round_stride = (groups - 1) * group_pitch + last_width * tile_len + skew;
        Self {
            batch,
            tile_len,
            pack_width,
            block_len: block_len.max(1),
            group_pitch,
            round_stride,
        }
    }

    fn group_width(&self, group: usize) -> usize {
        (self.batch - group * self.pack_width).min(self.pack_width)
    }

    fn group_base(&self, group: usize) -> usize {
        group * self.group_pitch
    }

    fn unit_offset(&self, mut unit: usize) -> usize {
        for group in 0..self.batch.div_ceil(self.pack_width).max(1) {
            let width = self.group_width(group);
            if unit < width {
                return self.group_base(group) + unit * self.tile_len;
            }
            unit -= width;
        }
        self.round_stride
    }
}

struct DirectFrame {
    stages: Vec<Vec<u8>>,
    /// Owning batch index plus one; zero means free. The caller claims a
    /// frame for the whole batch before accepting its first input, and the
    /// worker releases it only after that batch's multiply completes.
    batch_owner: AtomicUsize,
}

/// Fixed input-staging geometry for the direct-to-interleaved experiment.
/// Unlike the legacy per-flush staging, the lane count is the full batch
/// even for a partial tail: this is the same fixed-frame geometry as the
/// reference allocator and, more importantly, makes a lane's position a
/// pure function of its input ordinal so the pack threads can write it
/// before the batch membership is known.
struct DirectPlan {
    batch: usize,
    len: usize,
    tile_len: usize,
    pack_width: usize,
    block_len: usize,
    geom: StageGeometry,
    frames: Vec<DirectFrame>,
    round_buf: Vec<usize>,
    round_local: Vec<usize>,
}

#[inline(always)]
unsafe fn copy_stage_block(dst: *mut u8, src: *const u8, len: usize, blk: usize) {
    if blk == 32 && len == 32 {
        std::ptr::copy_nonoverlapping(src, dst, 32);
    } else {
        std::ptr::copy_nonoverlapping(src, dst, len);
        if len < blk {
            std::ptr::write_bytes(dst.add(len), 0, blk - len);
        }
    }
}

#[inline(always)]
unsafe fn zero_stage_block(dst: *mut u8, blk: usize) {
    if blk == 32 {
        std::ptr::write_bytes(dst, 0, 32);
    } else {
        std::ptr::write_bytes(dst, 0, blk);
    }
}

impl DirectPlan {
    fn new(
        batch: usize,
        len: usize,
        tile_len: usize,
        pack_width: usize,
        block_len: usize,
        frames: usize,
        nthreads: usize,
    ) -> Self {
        let nrounds = len.div_ceil(tile_len.max(1));
        let nbufs = nthreads.max(1);
        let geom = StageGeometry::new(batch, tile_len, pack_width, block_len);
        let mut round_buf = vec![0usize; nrounds];
        let mut round_local = vec![0usize; nrounds];
        let make_frame = || {
            let mut stages = Vec::with_capacity(nbufs);
            for b in 0..nbufs {
                let r_lo = b * nrounds / nbufs;
                let r_hi = (b + 1) * nrounds / nbufs;
                stages.push(vec![0u8; (r_hi - r_lo) * geom.round_stride]);
            }
            DirectFrame {
                stages,
                batch_owner: AtomicUsize::new(0),
            }
        };
        let frames = (0..frames.max(1)).map(|_| make_frame()).collect();
        for b in 0..nbufs {
            let r_lo = b * nrounds / nbufs;
            let r_hi = (b + 1) * nrounds / nbufs;
            for r in r_lo..r_hi {
                round_buf[r] = b;
                round_local[r] = r - r_lo;
            }
        }
        Self {
            batch,
            len,
            tile_len,
            pack_width,
            block_len,
            geom,
            frames,
            round_buf,
            round_local,
        }
    }

    fn matches(&self, batch: usize, len: usize, tile_len: usize, pack_width: usize, block_len: usize) -> bool {
        self.batch == batch
            && self.len == len
            && self.tile_len == tile_len
            && self.pack_width == pack_width
            && self.block_len == block_len
            && self.geom == StageGeometry::new(batch, tile_len, pack_width, block_len)
    }

    fn try_claim(&self, batch_index: usize, frame: usize) -> bool {
        let owner = batch_index + 1;
        self.frames[frame]
            .batch_owner
            .compare_exchange(0, owner, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
            || self.frames[frame].batch_owner.load(Ordering::Acquire) == owner
    }

    fn is_claimed_for(&self, batch_index: usize, frame: usize) -> bool {
        self.frames[frame].batch_owner.load(Ordering::Acquire) == batch_index + 1
    }

    fn release(&self, batch_index: usize, frame: usize) {
        let owner = batch_index + 1;
        let _ = self.frames[frame].batch_owner.compare_exchange(
            owner,
            0,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }

    fn lane_offset(&self, lane: usize, block_index: usize) -> (usize, usize) {
        let blocks_per_tile = (self.tile_len / self.block_len).max(1);
        let round = block_index / blocks_per_tile;
        let buf = self.round_buf[round];
        let group = lane / self.pack_width;
        let group_width = (self.batch - group * self.pack_width).min(self.pack_width);
        let kbase = self.geom.group_base(group) + self.block_len * (lane % self.pack_width);
        let off = self.round_local[round] * self.geom.round_stride
            + kbase
            + group_width * self.block_len * (block_index % blocks_per_tile);
        (buf, off)
    }

    #[inline]
    fn frame_ptr(&self, frame: usize, buf: usize) -> *mut u8 {
        // Frames are immutable Vec allocations behind Arc, but disjoint
        // frame/buffer memory is written through raw pointers while other
        // frames may be multiplying. Frame ownership provides the
        // synchronization boundary for same-memory access.
        self.frames[frame].stages[buf].as_ptr() as *mut u8
    }

    fn write_input(&self, frame: usize, lane: usize, src: &[u8]) {
        let blk = self.block_len;
        let plen = src.len().min(self.len);
        let total_blocks = self.len / blk;
        let blocks_per_tile = (self.tile_len / blk).max(1);
        let group = lane / self.pack_width;
        let group_width = (self.batch - group * self.pack_width).min(self.pack_width);
        let kbase = self.geom.group_base(group) + blk * (lane % self.pack_width);
        let mut round = 0usize;
        let mut pos_in_tile = 0usize;
        let mut buf = self.round_buf[0];
        let mut off = self.round_local[0] * self.geom.round_stride + kbase;
        let mut block_index = 0usize;
        let advance = |round: &mut usize,
                           pos_in_tile: &mut usize,
                           buf: &mut usize,
                           off: &mut usize| {
            *pos_in_tile += 1;
            if *pos_in_tile == blocks_per_tile {
                *pos_in_tile = 0;
                *round += 1;
                *buf = self.round_buf[*round];
                *off = self.round_local[*round] * self.geom.round_stride + kbase;
            } else {
                *off += group_width * blk;
            }
        };
        for chunk in src[..plen].chunks(blk) {
            unsafe {
                let dst = self.frame_ptr(frame, buf).add(off);
                copy_stage_block(dst, chunk.as_ptr(), chunk.len(), blk);
            }
            block_index += 1;
            if block_index < total_blocks {
                advance(&mut round, &mut pos_in_tile, &mut buf, &mut off);
            }
        }
        while block_index < total_blocks {
            unsafe {
                zero_stage_block(self.frame_ptr(frame, buf).add(off), blk);
            }
            block_index += 1;
            if block_index < total_blocks {
                advance(&mut round, &mut pos_in_tile, &mut buf, &mut off);
            }
        }
    }

    /// Recover a contiguous identity-packed input from its interleaved lane.
    /// This is the correctness escape hatch for an otherwise unusable frame
    /// (for example an unusual slice-size change); it is deliberately slow
    /// and never used on the normal direct path.
    fn extract_input(&self, frame: usize, lane: usize, out_len: usize) -> Vec<u8> {
        let blk = self.block_len;
        let mut out = vec![0u8; out_len];
        for j in 0..self.len / blk {
            let dst_off = j * blk;
            if dst_off >= out.len() {
                break;
            }
            let n = blk.min(out.len() - dst_off);
            let (buf, off) = self.lane_offset(lane, j);
            unsafe {
                std::ptr::copy_nonoverlapping(
                    self.frame_ptr(frame, buf).add(off),
                    out[dst_off..dst_off + n].as_mut_ptr(),
                    n,
                );
            }
        }
        out
    }

    fn zero_lane(&self, frame: usize, lane: usize) {
        let blk = self.block_len;
        for j in 0..self.len / blk {
            let (buf, off) = self.lane_offset(lane, j);
            unsafe {
                zero_stage_block(self.frame_ptr(frame, buf).add(off), blk);
            }
        }
    }
}

enum Cmd {
    Input(StagedInput),
    End {
        token: u64,
    },
    Output {
        index: usize,
        out: SliceBuf,
        token: u64,
    },
    SyncRecovery {
        exponents: Vec<u16>,
        count: usize,
    },
    SliceSize {
        alloc: u64,
        current: u64,
    },
    FreeMem,
    Close,
}

/// Worker-owned compute state (single-threaded access inside the worker).
struct Worker {
    exponents: Vec<u16>,
    /// accumulated outputs in the C++ tile-interleaved layout
    /// `[round][output][tile]` - every round's output tiles sit
    /// contiguous so a tile-major multiply sweeps sequential addresses
    /// instead of jumping between per-output regions
    outputs_flat: Vec<u8>,
    /// tile granularity + packed length the flat layout was built for
    out_tile: usize,
    layout_len: usize,
    output_cksum: Vec<u64>,
    processing_add: bool,
    batch: Vec<StagedInput>,
    /// block-interleaved staging rebuilt per flush for packed kernels
    /// (C++ prepare_packed INTERLEAVE_INPUTS layout), split into one
    /// allocation per worker thread's round range - separate address
    /// regions spread L3 home nodes so multiply reads don't funnel
    /// through a single buffer's homes (measured ~40% aggregate win on
    /// shared-line-heavy cores); reused across batches
    packed_stages: Vec<Vec<u8>>,
    /// round -> packed_stages index, and the round's local index inside
    /// that buffer (rounds are contiguous per buffer)
    packed_round_buf: Vec<usize>,
    packed_round_local: Vec<usize>,
    needs_discard: bool,
    stat_batches: u32,
    slice_size: u64,
    current_slice_size: u64,
    input_batchsize: u32,
    chunk_size: u32,
    flush_threads: u32,
}

/// Multiply-loop tile resolution (also `GfInfo.chunk_size`): user
/// loopTileSize wins, else the kernel's idealChunkSize floored at 64KiB -
/// per-task dispatch amortises over tile bytes and a 64KiB tile keeps the
/// dst tile plus the batch's input window L2-resident.
fn resolve_tile_len(
    kernel: &dyn GfKernel,
    chunk_size: u32,
    len: usize,
    configured_threads: usize,
) -> usize {
    let block = kernel.block_len().max(1);
    // env override for cache-blocking experiments: small tiles x output
    // grouping is the only shape that can keep a round's input window
    // cache-resident on L3-less cores (Bonnell) - see BENCHMARKS.md
    let env_tile = std::env::var_os("PARPAR_TILE_KB")
        .and_then(|v| v.to_str().unwrap_or("").parse::<usize>().ok())
        .map(|kb| kb * 1024);
    let t = if let Some(tb) = env_tile {
        tb
    } else if chunk_size > 0 {
        chunk_size as usize
    } else if cfg!(target_arch = "aarch64") {
        // Match the reference controller's chunk calculation for
        // position-private iteration. It targets about idealChunkSize-sized
        // rounds after distributing the slice evenly across the configured
        // workers (roughly 8KiB tiles / 11 rounds per worker at the 1MiB,
        // 12-core creation shape). The prior five-rounds-per-worker heuristic
        // produced ~17KiB tiles there; cross-host measurements consistently
        // favoured the reference-sized tile even though both fit in N1 L2.
        let ideal = (crate::kernel::method_info(kernel.id()).target_chunk as usize)
            .max(block);
        let threads = configured_threads.max(1);
        let target_thread_chunk = len.div_ceil(threads);
        let num_chunks = if target_thread_chunk <= ideal / 2 {
            (len + ideal / 2) / ideal
        } else {
            ((target_thread_chunk + ideal / 2) / ideal).max(1) * threads
        }
        .max(1);
        len.div_ceil(num_chunks)
    } else {
        // tile-major shared iteration (x86_64): input windows are served
        // from the big shared L3 regardless of granularity, so tiles only
        // amortise dispatch - keep them large
        (crate::kernel::method_info(kernel.id()).target_chunk as usize)
            .max(64 * 1024)
    };
    let align = block.max(kernel.stride() as usize);
    t.max(align).min(len.max(1)).div_ceil(align) * align
}


fn direct_stage_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("PARPAR_DIRECT_STAGE")
            .map(|v| v != "0")
            // The reference transfer thread writes inputs directly into
            // their interleaved staging lanes: identity-prepare kernels
            // (aarch64 CLMUL) copy raw bytes, non-identity kernels (x86
            // affine) prepare into a pooled buffer first - both end up with
            // prepared bytes in the stage, byte-identical to the copy_input
            // path (measured on EPYC Genoa, 2GiB @10%).
            .unwrap_or(true)
    })
}

fn batch_size_for(shared: &Shared, worker: &Worker, kernel: &dyn GfKernel) -> usize {
    let direct = shared.direct_batch.load(Ordering::Acquire);
    if direct != 0 {
        direct
    } else {
        worker.effective_batch(kernel)
    }
}

/// Persistent compute crew: flush_batch parallelises across scoped worker
/// threads. Spawning those threads per flush costs ~15us each on the
/// critical path (pthread create + join), which adds up to a measurable
/// share of total wall time over hundreds of small flushes. The crew
/// instead spawns once per proc worker and executes every flush through a
/// generation-tagged job handoff.
///
/// Safety invariants for the type-erased job payload:
/// - jobs are strictly serial: flush_batch publishes a job and blocks on
///   completion before returning, so at most one generation is in flight
/// - the payload closure and everything it captures lives on the
///   publisher's stack frame, which cannot be torn down while any crew
///   thread is still executing (the completion barrier counts every crew
///   thread, including ones with no work this round)
/// - crew threads copy the payload addresses out of the mutex before
///   executing and never retain them across generations

/// Total cpu nanoseconds burned inside crew multiply jobs (PARPAR_PERF
/// attribution): separates kernel-side work from everything else in the
/// pipeline when diagnosing in-context throughput.
pub(crate) static CREW_CPU_NS: A64 = A64::new(0);
static OUT_GATHER_NS: A64 = A64::new(0);
static OUT_CKSUM_NS: A64 = A64::new(0);
static OUT_FINISH_NS: A64 = A64::new(0);
static OUT_COUNT: A64 = A64::new(0);

#[cfg(unix)]
fn thread_cpu_ns() -> u64 {
    unsafe {
        let mut ts = std::mem::zeroed::<libc::timespec>();
        libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts);
        ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
    }
}
#[cfg(not(unix))]
fn thread_cpu_ns() -> u64 {
    0
}

struct CrewShared {
    job: std::sync::Mutex<CrewJob>,
    job_cv: std::sync::Condvar,
    done: std::sync::Mutex<bool>,
    done_cv: std::sync::Condvar,
    remaining: AtomicUsize,
    ncrew: usize,
    /// panic payload captured from a crew thread: without it the dead
    /// thread never decrements `remaining` and the dispatcher would wait
    /// forever - a panic in multiply must surface as a worker failure,
    /// not a hang (the old per-flush scope propagated it at join)
    panic: std::sync::Mutex<Option<Box<dyn std::any::Any + Send>>>,
}

struct CrewJob {
    gen: u64,
    shutdown: bool,
    fnptr: usize,
    ctx: usize,
}

struct Crew {
    shared: std::sync::Arc<CrewShared>,
}

impl Crew {
    /// Spawn `ncrew` scoped crew threads. Each waits for job generations
    /// and executes them with its own thread index.
    fn spawn<'scope, 'env>(
        scope: &'scope std::thread::Scope<'scope, 'env>,
        ncrew: usize,
    ) -> Self {
        let shared = std::sync::Arc::new(CrewShared {
            job: std::sync::Mutex::new(CrewJob {
                gen: 0,
                shutdown: false,
                fnptr: 0,
                ctx: 0,
            }),
            job_cv: std::sync::Condvar::new(),
            done: std::sync::Mutex::new(false),
            done_cv: std::sync::Condvar::new(),
            remaining: AtomicUsize::new(0),
            ncrew,
            panic: std::sync::Mutex::new(None),
        });
        for tid in 0..ncrew {
            let sh = shared.clone();
            scope.spawn(move || {
                // the multiply is elastic background work: workers get a
                // small nice penalty so they yield proportionally to the
                // pipeline's serial feed (reader/hasher/consumer) under
                // contention. Matches the reference, which does nice(1);
                // a large penalty starves the compute outright once the
                // parallel input feed can occupy every core, and
                // SCHED_IDLE is worse still: it also defers to unrelated
                // host load.
                #[cfg(unix)]
                unsafe {
                    libc::setpriority(libc::PRIO_PROCESS, 0, 1);
                }
                let mut seen = 0u64;
                loop {
                    let (fp, ctx) = {
                        let mut job = sh.job.lock().unwrap();
                        loop {
                            if job.shutdown {
                                return;
                            }
                            if job.gen > seen && job.ctx != 0 {
                                break;
                            }
                            job = sh.job_cv.wait(job).unwrap();
                        }
                        seen = job.gen;
                        (job.fnptr, job.ctx)
                    };
                    let f: fn(usize, usize) = unsafe { std::mem::transmute(fp) };
                    let cpu0 = thread_cpu_ns();
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        f(ctx, tid);
                    }));
                    CREW_CPU_NS.fetch_add(thread_cpu_ns() - cpu0, Ordering::Relaxed);
                    let panicked = result.is_err();
                    if let Err(payload) = result {
                        *sh.panic.lock().unwrap() = Some(payload);
                    }
                    if sh.remaining.fetch_sub(1, Ordering::AcqRel) == 1 {
                        let mut d = sh.done.lock().unwrap();
                        *d = true;
                        sh.done_cv.notify_all();
                    }
                    if panicked {
                        return;
                    }
                }
            });
        }
        Crew { shared }
    }

    /// Run `f(tid)` on every crew thread and block until all finish.
    /// Threads whose tid is out of range for the current flush simply run
    /// an empty partition - the closure decides.
    fn dispatch<F: Fn(usize) + Sync>(&self, f: &F) {
        unsafe fn shim<F: Fn(usize) + Sync>(ctx: usize, tid: usize) {
            (*(ctx as *const F))(tid)
        }

        // reset the completion flag before publishing; no crew thread can
        // still be executing the previous generation because the previous
        // dispatch only returned after remaining hit zero
        *self.shared.done.lock().unwrap() = false;
        self.shared
            .remaining
            .store(self.shared.ncrew, Ordering::Release);
        {
            let mut job = self.shared.job.lock().unwrap();
            job.gen += 1;
            job.fnptr = shim::<F> as *const () as usize;
            job.ctx = f as *const F as usize;
        }
        self.shared.job_cv.notify_all();
        let mut d = self.shared.done.lock().unwrap();
        while !*d {
            d = self.shared.done_cv.wait(d).unwrap();
        }
        drop(d);
        if let Some(payload) = self.shared.panic.lock().unwrap().take() {
            std::panic::resume_unwind(payload);
        }
    }

    fn shutdown(&self) {
        let mut job = self.shared.job.lock().unwrap();
        job.shutdown = true;
        drop(job);
        self.shared.job_cv.notify_all();
    }
}

struct ShareCell<T>(std::cell::UnsafeCell<T>);
unsafe impl<T> Sync for ShareCell<T> {}
impl<T> ShareCell<T> {
    fn new(v: T) -> Self {
        ShareCell(std::cell::UnsafeCell::new(v))
    }
}

/// Experimental reference-layout padding. ParPar reserves one extra stride
/// per input/output lane for its embedded memory checksum, so its staging
/// lanes and output rows are not exact slice-length power-of-two streams.
/// The checksum itself is not modelled here; appending a zero lane padding
/// block is mathematically inert (c*0 = 0) but reproduces the reference
/// memory geometry so its cache effects can be measured.
fn cksum_layout_pad_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("PARPAR_CKSUM_PAD")
            .map(|v| v != "0")
            .unwrap_or(false)
    })
}

fn proc_packed_len(kernel: &dyn GfKernel, slice_size: usize) -> usize {
    packed_len(kernel, slice_size)
        + if cksum_layout_pad_enabled() {
            kernel.stride() as usize
        } else {
            0
        }
}

/// Gather, checksum and finish one live output. Identity-finish kernels
/// (the normal aarch64 CLMUL path) can stream the tile-interleaved
/// output directly to the caller instead of paying an intermediate
/// contiguous gather buffer plus another finish copy.
fn finish_live_output(
    kernel: &dyn GfKernel,
    len: usize,
    tile: usize,
    nouts: usize,
    flat: &[u8],
    cksums: &[u64],
    plen: usize,
    sslice: usize,
    index: usize,
    out: &mut SliceBuf,
) -> bool {
    let tile = tile.max(1);
    let plen = plen.min(len);
    let avail = sslice.min(out.data.len());
    let clen = plen;
    let do_ck = index < cksums.len();
    let mut c = 0;
    let mut pos = 0usize;
    if kernel.finish_is_identity() {
        for r in 0..len.div_ceil(tile) {
            let tb = (len - r * tile).min(tile);
            let off = (r * nouts + index) * tile;
            let src = &flat[off..off + tb];
            if pos < avail {
                let take = tb.min(avail - pos);
                out.data[pos..pos + take].copy_from_slice(&src[..take]);
            }
            if do_ck && pos < clen {
                let take = tb.min(clen - pos);
                c = cksum_update(c, &src[..take]);
            }
            pos += tb;
        }
        out.len = avail;
        return !do_ck || c == cksums[index];
    }
    let mut g = Vec::with_capacity(len);
    unsafe { g.set_len(len) };
    for r in 0..len.div_ceil(tile) {
        let tb = (len - r * tile).min(tile);
        let off = (r * nouts + index) * tile;
        let src = &flat[off..off + tb];
        g[r * tile..r * tile + tb].copy_from_slice(src);
        if do_ck && pos < clen {
            let take = tb.min(clen - pos);
            c = cksum_update(c, &src[..take]);
        }
        pos += tb;
    }
    kernel.finish(&mut out.data[..avail], &g);
    out.len = avail;
    !do_ck || c == cksums[index]
}


impl Worker {
    fn aligned_size(&self, kernel: &dyn GfKernel) -> usize {
        proc_packed_len(kernel, self.current_slice_size as usize)
    }

    /// Parallel processing of a batch of output requests across the
    /// crew: each output is gathered out of the interleaved layout,
    /// checksum-verified and finished into its caller buffer. During the
    /// write phase the compute crew is otherwise idle, and the outputs
    /// complete in an end-clustered burst, so serial per-output processing
    /// on the worker thread dominates the write tail.
    #[allow(clippy::too_many_arguments)]
    fn process_output_batch(
        &self,
        crew: &Crew,
        kernel: &Arc<dyn GfKernel>,
        nthreads: usize,
        items: &mut Vec<(usize, SliceBuf, u64, bool)>,
        emit: &dyn Fn(ProcEvent),
    ) {
        let len = self.layout_len;
        let tile = self.out_tile.max(1);
        let nouts = self.exponents.len().max(1);
        let flat: &[u8] = &self.outputs_flat;
        let cksums: &[u64] = &self.output_cksum;
        let plen = self.aligned_size(&**kernel);
        let sslice = self.current_slice_size as usize;
        let live = self.processing_add;
        // small batches don't amortise the crew-wide dispatch barrier -
        // particularly on many-core machines where the barrier synchronises
        // dozens of idle threads. process them inline on the worker thread;
        // the worker is never the write-phase bottleneck at this size.
        let parout_enabled = std::env::var_os("PARPAR_NO_PAROUT").is_none();
        if !parout_enabled || items.len() * 4 < nthreads * 3 {
            for (index, mut out, token, configured) in items.drain(..) {
                let live = live && configured;
                let mut valid = configured;
                let avail = sslice.min(out.data.len());
                if live {
                    valid = finish_live_output(
                        &**kernel, len, tile, nouts, flat, cksums, plen, sslice, index,
                        &mut out,
                    );
                } else {
                    out.data[..avail].fill(0);
                    out.len = avail;
                }
                emit(ProcEvent::OutputDone {
                    token,
                    cksum_valid: valid,
                    buf: out,
                });
            }
            return;
        }
        let cell = ShareCell::new(
            std::mem::take(items).into_iter().map(Some).collect::<Vec<_>>(),
        );
        let cellref = &cell;
        let knl = &**kernel;
        // partition whole outputs across crew threads: thread t handles
        // items[t], items[t+nt], ... - disjoint indices make the shared
        // mutable access safe. cksum chains are serial per output, so
        // whole-output granularity is the natural unit.
        crew.dispatch(&|tid: usize| {
            let items_ptr = cellref.0.get();
            // stride must match the crew's actual thread count: with
            // nthreads < ncrew, threads tid >= nthreads double-cover
            // indices and race on the same slots (a losing take leaves
            // the slot None and the drain unwrap panics); with
            // nthreads > ncrew, whole residues would go unprocessed.
            let stride = nthreads.max(1).min(crew.shared.ncrew.max(1));
            if tid >= stride {
                return;
            }
            let mut i = tid;
            loop {
                // scan this thread's share: indices tid, tid+nt, ...
                let count = unsafe { (&*items_ptr).len() };
                if i >= count {
                    break;
                }
                let vec_ref = unsafe { &mut *items_ptr };
                let slot = &mut vec_ref[i];
                let taken = slot.take();
                if let Some((index, mut out, token, configured)) = taken {
                    let live = live && configured;
                    let mut valid = configured;
                    let n = sslice;
                    let avail = n.min(out.data.len());
                    if live {
                        valid = finish_live_output(
                            knl, len, tile, nouts, flat, cksums, plen, sslice, index,
                            &mut out,
                        );
                    } else {
                        out.data[..avail].fill(0);
                        out.len = avail;
                    }
                    slot.replace((index, out, token, valid));
                }
                i += stride;
            }
        });
        let mut done = cell.0.into_inner();
        for (_, out, token, valid) in done.drain(..).map(|o| o.unwrap()) {
            emit(ProcEvent::OutputDone {
                token,
                cksum_valid: valid,
                buf: out,
            });
        }
        *items = Vec::new();
    }

    /// Rebuild `outputs_flat` for `nouts` outputs over `len` packed bytes,
    /// preserving existing contributions when only the packed length grew
    /// (same tile granularity => same in-row offsets, so a prefix copy
    /// keeps every stored round).
    fn rebuild_outputs(
        &mut self,
        kernel: &dyn GfKernel,
        len: usize,
        nouts: usize,
        configured_threads: usize,
    ) {
        let tile = resolve_tile_len(kernel, self.chunk_size, len, configured_threads);
        let nrounds = len.div_ceil(tile);
        let need = nrounds * nouts * tile;
        if tile == self.out_tile && len >= self.layout_len {
            let mut new_flat = vec![0u8; need];
            let keep = self.outputs_flat.len().min(new_flat.len());
            new_flat[..keep].copy_from_slice(&self.outputs_flat[..keep]);
            self.outputs_flat = new_flat;
        } else {
            let old = std::mem::take(&mut self.outputs_flat);
            let mut new_flat = vec![0u8; need];
            if !old.is_empty() && self.out_tile > 0 && self.layout_len > 0 {
                // migrate output by output: byte b of output o sits at
                // (b/tile*nouts + o)*tile + b%tile in each layout, so the
                // byte prefix copies through any tile/len/nouts change
                let old_tile = self.out_tile;
                let old_len = self.layout_len;
                let old_nouts = self.exponents.len().max(1);
                let keep = len.min(old_len);
                for o in 0..old_nouts.min(nouts) {
                    let mut b = 0usize;
                    while b < keep {
                        let n = (tile - b % tile)
                            .min(old_tile - b % old_tile)
                            .min(keep - b);
                        let so = (b / old_tile * old_nouts + o) * old_tile + b % old_tile;
                        let d = (b / tile * nouts + o) * tile + b % tile;
                        new_flat[d..d + n].copy_from_slice(&old[so..so + n]);
                        b += n;
                    }
                }
            }
            self.outputs_flat = new_flat;
        }
        self.out_tile = tile;
        self.layout_len = len;
    }

    /// discardOutput(): after an Ended event, the next add/end resets
    /// output accumulation (matches the shim's pendingDiscardOutput logic -
    /// chunk passes produce independent output chunks, not accumulation).
    fn maybe_discard(&mut self) {
        if self.needs_discard {
            self.processing_add = false;
            self.needs_discard = false;
        }
    }

    /// Inputs per flush for a given output count - shared by the worker's
    /// flush trigger and the caller-side staging cap. `aligned` bounds the
    /// staged memory footprint: the group never grows past ~256MiB of
    /// staging per configured staging area.
    fn effective_batch_for(nouts: usize, base: usize, aligned: usize) -> usize {
        let base = base.max(1);
        if nouts <= base {
            return base;
        }
        let optimal = ((2 * nouts) as f64).sqrt();
        let mut group = (optimal / base as f64).round().clamp(1.0, 4.0) as usize;
        // bound staged bytes: staging_limit areas are added by the caller
        let mem_cap = (128 * 1024 * 1024 / aligned.max(1) / base.max(1)).max(1);
        group = group.min(mem_cap);
        base * group
    }

    /// Inputs per flush. The staged batch size is a pure scheduling choice
    /// (output is identical either way): each flush sweeps every output
    /// region once, so the multiply's dst traffic scales as
    /// nouts*aligned/batch while src work stays fixed - the minimum of
    /// batch + 2*nouts/batch sits near batch = sqrt(2*nouts). Capped at 4x
    /// the configured size so staging memory stays bounded and tail
    /// flushes don't wait on oversized batches.
    fn effective_batch(&self, kernel: &dyn GfKernel) -> usize {
        Self::effective_batch_for(
            self.exponents.len(),
            self.input_batchsize as usize,
            self.aligned_size(kernel),
        )
    }

    fn flush_batch(
        &mut self,
        crew: &Crew,
        kernel: &Arc<dyn GfKernel>,
        shared: &Shared,
        emit: &dyn Fn(ProcEvent),
        tail: bool,
    ) {
        if self.batch.is_empty() {
            return;
        }
        self.stat_batches += 1;
        let _ft = std::time::Instant::now();
        let len = self.aligned_size(&**kernel);
        let mut staged = std::mem::take(&mut self.batch);
        // zero-length slice region: nothing to multiply - release staging
        if len == 0 {
            let n = staged.len();
            let mut released: Vec<(Arc<DirectPlan>, usize, usize)> = Vec::new();
            for inp in &staged {
                if let Some(t) = inp.direct.as_ref() {
                    if !released.iter().any(|(plan, frame, batch)| {
                        Arc::ptr_eq(plan, &t.plan) && *frame == t.frame && *batch == t.batch_index
                    }) {
                        t.plan.release(t.batch_index, t.frame);
                        released.push((t.plan.clone(), t.frame, t.batch_index));
                    }
                }
            }
            for inp in staged {
                emit(ProcEvent::InputDone {
                    token: inp.token,
                    input_index: inp.input_index,
                    buf: inp.buf,
                });
            }
            shared.pending.fetch_sub(n, Ordering::Release);
            return;
        }
        // the flat layout must cover (rounds x outputs x tile) for the
        // current packed length; SyncRecovery/SliceSize keep it in step,
        // but FreeMem or an exponents bump can leave it short
        let need = if self.out_tile > 0 {
            len.div_ceil(self.out_tile) * self.exponents.len() * self.out_tile
        } else {
            usize::MAX
        };
        if self.layout_len != len || need > self.outputs_flat.len() {
            self.rebuild_outputs(
                &**kernel,
                len,
                self.exponents.len(),
                shared.num_threads.load(Ordering::Relaxed) as usize,
            );
        }
        let mut coeffs: Vec<Vec<u16>> = Vec::with_capacity(staged.len());
        for inp in staged.iter_mut() {
            coeffs.push(std::mem::take(&mut inp.coeffs));
            let packed = std::mem::take(&mut inp.packed);
            // keep the packed region alive inside the staging slot until the
            // multiply completes - store it back for the work loop
            inp.packed = packed;
            let buf = std::mem::replace(
                &mut inp.buf,
                SliceBuf::new(Vec::new().into_boxed_slice(), 0),
            );
            // InputDone is deferred until after the multiply: the staging
            // slot (and the input buffer with it) frees when the batch's
            // compute finishes, not when it is queued
            inp.buf = buf;
        }

        let nthreads = (shared.num_threads.load(Ordering::Relaxed) as usize).clamp(1, 256);
        let nouts = self.exponents.len();
        // scale the fan-out to the demand: low-redundancy feed-bound
        // passes must not oversubscribe cores against the feed threads,
        // while high-redundancy passes keep every core busy multiplying -
        // nouts/8+1 capped nouts=100 at 13 threads and left measurable
        // wall time on the table, nouts/6+1 interpolates the measured ends.
        // The tail flush runs once the feed is done and gets everything.
        let nthreads = if tail {
            nthreads
        } else if self.flush_threads > 0 {
            // caller-declared compute-heavy shape (reconstruction): the
            // feed is cheap reads and the multiply is the bottleneck, so
            // the creation-tuned output-count cap must not strangle it
            nthreads.min(self.flush_threads as usize)
        } else {
            nthreads.min((nouts / 6 + 1).max(1))
        };
        // tile_len comes from the layout built by rebuild_outputs so the
        // flat index (round*nouts + out)*tile stays consistent
        let tile_len = self.out_tile;
        let first_mul = !self.processing_add;
        let kernel_ref: &dyn GfKernel = &**kernel;

        // tasks: (tile offset, tile len, output start, output end) -
        // position chunks with an output subrange. Iteration structure is
        // memory-hierarchy dependent, tunable for A/B:
        // - aarch64 default: whole output range per task. A round's input
        //   window is only read by the one thread stealing the round, so it
        //   sits in per-core L2 across all output passes instead of being
        //   served shared from L3 (small L2, high L3 latency). Apple is the
        //   exception: its feed/write side lanes preempt crew threads enough
        //   that smaller output groups recover more finish-time balance than
        //   they cost in repeated input-window passes.
        // - x86_64 default: one output per task (tile-major stealing). Big
        //   shared L3 plus deeper memory-level parallelism make input
        //   sharing cheap, while single-output tasks keep 32+ threads
        //   balanced.
        let ogroup: usize = if let Some(v) = std::env::var_os("PARPAR_TASK_OGROUP")
            .and_then(|v| v.to_str().unwrap_or("").parse::<usize>().ok())
        {
            v.max(1)
        } else if cfg!(target_arch = "aarch64") {
            if crate::is_apple_arm() { 32 } else { usize::MAX }
        } else {
            1
        };
        let nrounds = len.div_ceil(tile_len.max(1));
        let mut tasks: Vec<Option<(usize, usize, usize, usize)>> =
            Vec::with_capacity(nrounds * nouts);
        // packpf bound: prefetch targets must stay inside the flat buffer
        let flat_end =
            self.outputs_flat.as_ptr().wrapping_add(self.outputs_flat.len()) as usize;
        let outbase = self.outputs_flat.as_mut_ptr() as usize;
        for t in 0..nrounds {
            let toff = t * tile_len;
            let tl = (len - toff).min(tile_len);
            let mut o = 0;
            while o < nouts {
                let oend = (o + ogroup).min(nouts);
                tasks.push(Some((toff, tl, o, oend)));
                o = oend;
            }
        }
        let ntasks = tasks.len();
        let coeffs = &coeffs;
        let ninputs = staged.len();
        // PARPAR_NO_PACKED: escape hatch to A/B the interleaved-staging
        // path against plain per-input runs on production workloads
        static NO_PACKED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let no_packed = *NO_PACKED.get_or_init(|| std::env::var_os("PARPAR_NO_PACKED").is_some());
        let initially_direct = staged.iter().any(|inp| inp.direct.is_some());
        let mut use_packed =
            kernel_ref.supports_packed() && (ninputs > 1 || initially_direct) && !no_packed;
        let pack_width = kernel_ref.packed_interleave().max(1);

        // Validate direct-frame geometry before treating it as staging.
        // Normal operation is exact by construction: input ordinals reset
        // at end_input, the batch size is frozen, and every lane is at
        // seq%batch. If an unusual API sequence breaks that invariant (or
        // the slice shape changes), recover each direct lane into a plain
        // contiguous packed buffer and use the legacy copy path instead.
        let mut direct_ctx: Option<(Arc<DirectPlan>, usize, usize)> = None;
        let mut direct_release: Vec<(Arc<DirectPlan>, usize, usize)> = Vec::new();
        if initially_direct {
            for inp in staged.iter() {
                if let Some(t) = inp.direct.as_ref() {
                    if !direct_release.iter().any(|(plan, frame, batch)| {
                        Arc::ptr_eq(plan, &t.plan) && *frame == t.frame && *batch == t.batch_index
                    }) {
                        direct_release.push((t.plan.clone(), t.frame, t.batch_index));
                    }
                }
            }
            if let Some(first) = staged.iter().find_map(|inp| inp.direct.as_ref()) {
                let plan = first.plan.clone();
                let frame = first.frame;
                let batch_index = first.batch_index;
                let consistent = staged.len() <= plan.batch
                    && plan.len == len
                    && plan.pack_width == pack_width
                    && plan.block_len == kernel_ref.block_len()
                    && staged.iter().enumerate().all(|(i, inp)| {
                        let pos = (inp.seq as usize) % plan.batch;
                        let batch = (inp.seq as usize) / plan.batch;
                        pos == i
                            && batch == batch_index
                            && inp.direct.as_ref().is_none_or(|t| {
                                Arc::ptr_eq(&t.plan, &plan)
                                    && t.frame == frame
                                    && t.batch_index == batch_index
                                    && t.lane == i
                            })
                    });
                if consistent {
                    direct_ctx = Some((plan, frame, batch_index));
                } else {
                    for inp in staged.iter_mut() {
                        if let Some(t) = inp.direct.take() {
                            inp.packed = t.plan.extract_input(t.frame, t.lane, len);
                        }
                    }
                    use_packed = kernel_ref.supports_packed() && ninputs > 1 && !no_packed;
                }
            }
        }
        let layout_inputs = direct_ctx
            .as_ref()
            .map(|(plan, _, _)| plan.batch)
            .unwrap_or(ninputs);
        // Identity-prepare inputs normally skip their intermediate packed
        // copy on the pack threads. The scalar fallback paths still need a
        // real packed buffer (single-input flushes and the PARPAR_NO_PACKED
        // A/B escape hatch), so materialise it here only for those cases.
        if kernel_ref.prepare_is_identity() && !use_packed {
            for inp in staged.iter_mut() {
                if inp.packed.is_empty() {
                    let mut packed = vec![0u8; packed_len(kernel_ref, self.slice_size as usize)];
                    kernel_ref.prepare(&mut packed, inp.buf.as_bytes());
                    inp.packed = packed;
                    inp.buf.release_storage();
                }
            }
        }
        // output-major coeff rows for the packed path (C++
        // `vals = coeffs + out*inputGrouping`): one contiguous u16 row
        // per output - no per-task pointer chasing
        let mut coeffs_flat: Vec<u16> = Vec::new();
        if use_packed {
            coeffs_flat.reserve(nouts * layout_inputs);
            for o in 0..nouts {
                for i in 0..layout_inputs {
                    coeffs_flat.push(
                        coeffs
                            .get(i)
                            .and_then(|c| c.get(o))
                            .copied()
                            .unwrap_or(0),
                    );
                }
            }
        }
        let coeffs_flat = &coeffs_flat;
        // Controller-driven next-output / next-input prefetch is measured
        // slower than letting the hardware prefetcher stream the regions:
        // on Zen 4 Genoa (8 vCPU, packed affine-avx512) it cost ~20% crew
        // cpu on a 2GiB create (15.3s -> 12.2s), and on Neoverse-N1 the
        // ARM front-end loses issue slots to the extra prefetch ops.
        // PARPAR_CTRL_PREFETCH=1 re-enables for experiments.
        static NO_CTRL_PREFETCH: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let no_ctrl_prefetch = *NO_CTRL_PREFETCH
            .get_or_init(|| std::env::var_os("PARPAR_CTRL_PREFETCH").is_none());
        // Expanded-plane multiply input. Hoisting the LD2 deinterleave and
        // Karatsuba middle-plane XOR out of the per-output loop costs a 1.5x
        // scratch stream once per round, but measured faster than canonical
        // input on Neoverse-N1 once source self-prefetch is disabled.
        static EXPANDED_INPUT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let expanded_input = *EXPANDED_INPUT.get_or_init(|| {
            std::env::var("PARPAR_EXPANDED_INPUT")
                .map(|v| v != "0")
                .unwrap_or_else(|_| crate::default_expanded_input())
        });
        // packed path (C++ INTERLEAVE_INPUTS): for kernels that can read
        // block-interleaved staging, input k of each pack_width-input group
        // gets its block j at stage[group_base + ng*32*j + 32k] - the fused
        // muladd then walks one sequential src stream per group instead of
        // separate per-input streams. Short inputs leave zeroed slots
        // (c*0 = 0).
        let ngroups = layout_inputs.div_ceil(pack_width);
        let stage_geom = direct_ctx
            .as_ref()
            .map(|(plan, _, _)| plan.geom)
            .unwrap_or_else(|| {
                StageGeometry::new(layout_inputs, tile_len, pack_width, kernel_ref.block_len())
            });
        if use_packed {
            if std::env::var_os("PARPAR_PERF").is_some() {
                eprintln!("[perfdbg] packed flush engaged: pack_width={pack_width} ngroups={ngroups}");
            }
            let blk = kernel_ref.block_len();
            // chunk-major layout (C++ srcPtr = input + round*chunkSize*
            // inputGrouping): [round][group][interleaved blocks] so a
            // task's whole src window per round is one contiguous span.
            // Rounds partition contiguously across thread-count buffers -
            // separate allocations spread L3 home-node traffic.
            let blocks_per_tile = tile_len / blk;
            let nrounds_p = len.div_ceil(tile_len);
            let (stage_ptrs, round_buf_c, round_local_c) = if let Some((plan, frame, _)) =
                direct_ctx.as_ref()
            {
                let frame = &plan.frames[*frame];
                (
                    frame
                        .stages
                        .iter()
                        .map(|b| b.as_ptr() as usize)
                        .collect::<Vec<_>>(),
                    plan.round_buf.clone(),
                    plan.round_local.clone(),
                )
            } else {
                self.packed_round_buf.clear();
                self.packed_round_buf.resize(nrounds_p, 0);
                self.packed_round_local.clear();
                self.packed_round_local.resize(nrounds_p, 0);
                self.packed_stages.truncate(nthreads.max(1));
                while self.packed_stages.len() < nthreads.max(1) {
                    self.packed_stages.push(Vec::new());
                }
                for b in 0..self.packed_stages.len() {
                    let r_lo = b * nrounds_p / self.packed_stages.len();
                    let r_hi = (b + 1) * nrounds_p / self.packed_stages.len();
                    let need = (r_hi - r_lo) * stage_geom.round_stride;
                    if self.packed_stages[b].len() < need {
                        self.packed_stages[b].resize(need, 0);
                    }
                    for r in r_lo..r_hi {
                        self.packed_round_buf[r] = b;
                        self.packed_round_local[r] = r - r_lo;
                    }
                }
                (
                    self.packed_stages
                        .iter_mut()
                        .map(|b| b.as_mut_ptr() as usize)
                        .collect::<Vec<_>>(),
                    self.packed_round_buf.clone(),
                    self.packed_round_local.clone(),
                )
            };
            // Parallel fallback interleave for inputs not already written by
            // the direct pack path. Input-major tasks: input k owns interleave
            // slot k of its group, so byte ranges never overlap across inputs
            // (adjacent slots may share a cache line - benign false sharing).
            let copy_input = |i: usize,
                              stage_ptrs: &[usize],
                              round_buf: &[usize],
                              round_local: &[usize],
                              inp: &StagedInput| {
                if inp.direct.is_some() {
                    return;
                }
                let g = i / pack_width;
                let ng = (layout_inputs - g * pack_width).min(pack_width);
                // identity-prepare kernels may carry no intermediate packed
                // copy; interleave directly from the original input bytes
                let src: &[u8] = if inp.packed.is_empty() {
                    inp.buf.as_bytes()
                } else {
                    &inp.packed[..]
                };
                let plen = src.len().min(len);
                let kbase = stage_geom.group_base(g) + blk * (i % pack_width);
                let total_blocks = len / blk;
                let mut r = 0usize;
                let mut pos_in_tile = 0usize;
                let mut b = round_buf[0];
                let mut off = round_local[0] * stage_geom.round_stride + kbase;
                let advance = |r: &mut usize,
                               pos_in_tile: &mut usize,
                               b: &mut usize,
                               off: &mut usize| {
                    *pos_in_tile += 1;
                    if *pos_in_tile == blocks_per_tile {
                        *pos_in_tile = 0;
                        *r += 1;
                        *b = round_buf[*r];
                        *off = round_local[*r] * stage_geom.round_stride + kbase;
                    } else {
                        *off += ng * blk;
                    }
                };
                let mut block_index = 0usize;
                for chunk in src[..plen].chunks(blk) {
                    unsafe {
                        let dst = (stage_ptrs[b] + off) as *mut u8;
                        copy_stage_block(dst, chunk.as_ptr(), chunk.len(), blk);
                    }
                    block_index += 1;
                    if block_index < total_blocks {
                        advance(&mut r, &mut pos_in_tile, &mut b, &mut off);
                    }
                }
                // a staged input may be shorter than the slice (grew after
                // staging or a partial tail slice) - zero its interleaved
                // tail so it contributes c*0 = 0 instead of stale data
                while block_index < total_blocks {
                    unsafe {
                        zero_stage_block((stage_ptrs[b] + off) as *mut u8, blk);
                    }
                    block_index += 1;
                    if block_index < total_blocks {
                        advance(&mut r, &mut pos_in_tile, &mut b, &mut off);
                    }
                }
            };
            if nthreads > 1 && staged.len() > 3 {
                let sp = &stage_ptrs;
                let rb = &round_buf_c;
                let rl = &round_local_c;
                let ci = &copy_input;
                let nin = staged.len();
                let staged_rc = ShareCell::new(&staged);
                let stg = &staged_rc;
                let cursor = AtomicUsize::new(0);
                let cur = &cursor;
                crew.dispatch(&move |tid: usize| {
                    if tid >= nthreads {
                        return;
                    }
                    loop {
                        let i = cur.fetch_add(1, Ordering::Relaxed);
                        if i >= nin {
                            break;
                        }
                        let inp = unsafe { &(**stg.0.get())[i] };
                        ci(i, sp, rb, rl, inp);
                    }
                });
            } else {
                for (i, inp) in staged.iter().enumerate() {
                    copy_input(i, &stage_ptrs, &round_buf_c, &round_local_c, inp);
                }
            }
            // A partial tail still uses fixed-width frame geometry. Lanes
            // with no input must contribute coefficient*0; because frames
            // are reused, clear those lanes explicitly rather than relying
            // on the initial allocation being zero.
            if let Some((plan, frame, _)) = direct_ctx.as_ref() {
                for lane in ninputs..layout_inputs {
                    plan.zero_lane(*frame, lane);
                }
            }
            // Direct-input bytes have been consumed into the interleaved
            // stage. Return their backing store before the multiply rather
            // than at InputDone: keeping a whole batch of reader buffers
            // pinned for the multiply can starve the reader pool and
            // re-create the chunked-backpressure deadlock the packed copy
            // originally avoided.
            for inp in staged.iter_mut() {
                if inp.packed.is_empty() {
                    inp.buf.release_storage();
                }
            }
        }
        let (stages, round_buf, round_local): (&[Vec<u8>], &[usize], &[usize]) =
            match direct_ctx.as_ref() {
                Some((plan, frame, _)) => (
                    &plan.frames[*frame].stages[..],
                    &plan.round_buf[..],
                    &plan.round_local[..],
                ),
                None => (
                    &self.packed_stages[..],
                    &self.packed_round_buf[..],
                    &self.packed_round_local[..],
                ),
            };
        let packed_inputs: Vec<&[u8]> = if use_packed {
            Vec::new()
        } else {
            staged.iter().map(|i| &i.packed[..]).collect()
        };
        let work = |group: Vec<(usize, usize, usize, usize)>| {
            let mut expanded_scratch: Vec<u8> = Vec::new();
            for (toff, tl, ostart, oend) in group {
                let round = toff / tile_len;
                let expanded_groups = if use_packed
                    && expanded_input
                    && kernel_ref.supports_packed_expanded()
                    && oend - ostart >= 4
                {
                    let r = toff / tile_len;
                    let buf = &stages[round_buf[r]];
                    let round_base = round_local[r] * stage_geom.round_stride;
                    let mut offsets = Vec::with_capacity(ngroups);
                    let mut total = 0usize;
                    for g in 0..ngroups {
                        let ng = (layout_inputs - g * pack_width).min(pack_width);
                        let elen = kernel_ref.packed_expanded_len(tl, ng);
                        offsets.push((total, elen));
                        total += elen;
                    }
                    if expanded_scratch.len() < total {
                        expanded_scratch.resize(total, 0);
                    }
                    for g in 0..ngroups {
                        let ng = (layout_inputs - g * pack_width).min(pack_width);
                        let base = round_base + stage_geom.group_base(g);
                        let (off, elen) = offsets[g];
                        kernel_ref.expand_packed_region(
                            &mut expanded_scratch[off..off + elen],
                            &buf[base..base + ng * tl],
                            ng,
                            tl,
                        );
                    }
                    Some(offsets)
                } else {
                    None
                };
                // Apple SHA3 can share one packed input pass between two
                // adjacent outputs. Keep this as a separate output loop: the
                // paired body owns two disjoint destination tiles at once,
                // while the generic packed loop below retains the expanded-
                // plane and single-output kernel shapes.
                if use_packed && kernel_ref.supports_packed2() && expanded_groups.is_none() {
                    let mut o = ostart;
                    while o < oend {
                        let pair = o + 1 < oend;
                        let dst0 = unsafe {
                            std::slice::from_raw_parts_mut(
                                (outbase as *mut u8)
                                    .wrapping_add(round * nouts * tile_len + o * tile_len),
                                tl,
                            )
                        };
                        let mut dst1 = if pair {
                            Some(unsafe {
                                std::slice::from_raw_parts_mut(
                                    (outbase as *mut u8).wrapping_add(
                                        round * nouts * tile_len + (o + 1) * tile_len,
                                    ),
                                    tl,
                                )
                            })
                        } else {
                            None
                        };
                        if first_mul {
                            dst0.fill(0);
                            if let Some(d1) = dst1.as_deref_mut() {
                                d1.fill(0);
                            }
                        }
                        let r = toff / tile_len;
                        let buf = &stages[round_buf[r]];
                        let round_base = round_local[r] * stage_geom.round_stride;
                        let vals0 =
                            &coeffs_flat[o * layout_inputs..o * layout_inputs + layout_inputs];
                        let vals1 = if pair {
                            &coeffs_flat
                                [(o + 1) * layout_inputs..(o + 1) * layout_inputs + layout_inputs]
                        } else {
                            &[]
                        };
                        let pf_in_base = if !no_ctrl_prefetch && r + 1 < nrounds {
                            let nb = &stages[round_buf[r + 1]];
                            let nbase = round_local[r + 1] * stage_geom.round_stride;
                            let slots = ngroups.max(1);
                            let passes = layout_inputs.div_ceil(slots);
                            let nrange = oend - ostart;
                            let ipoo = nrange.saturating_sub(passes);
                            let orel = o - ostart;
                            if orel >= ipoo {
                                let unit0 = (orel - ipoo) * slots;
                                Some((nb.as_ptr() as usize + nbase, unit0))
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        let active_inputs = ninputs.min(layout_inputs);
                        let active_groups = active_inputs.div_ceil(pack_width);
                        let pfskip = if pair { 2 } else { 1 };
                        for g in 0..active_groups {
                            let ng = (layout_inputs - g * pack_width).min(pack_width);
                            let active_ng = (active_inputs - g * pack_width).min(pack_width);
                            let base = round_base + stage_geom.group_base(g);
                            let pf_in = match pf_in_base {
                                Some((b, unit0)) if unit0 + g < layout_inputs => {
                                    (b + stage_geom.unit_offset(unit0 + g)) as *const u8
                                }
                                _ => std::ptr::null(),
                            };
                            let region = &buf[base..base + ng * tl];
                            let coeffs0 = &vals0[g * pack_width..g * pack_width + active_ng];
                            let mut pf0 = if no_ctrl_prefetch || g != 0 {
                                std::ptr::null()
                            } else {
                                dst0.as_ptr().wrapping_add(pfskip * tile_len)
                            };
                            if (pf0 as usize) >= flat_end {
                                pf0 = std::ptr::null();
                            }
                            if pair {
                                let coeffs1 = &vals1[g * pack_width..g * pack_width + active_ng];
                                let mut pf1 = if no_ctrl_prefetch || g != 0 {
                                    std::ptr::null()
                                } else {
                                    dst1.as_deref()
                                        .unwrap()
                                        .as_ptr()
                                        .wrapping_add(pfskip * tile_len)
                                };
                                if (pf1 as usize) >= flat_end {
                                    pf1 = std::ptr::null();
                                }
                                kernel_ref.muladd_multi_packed2_pf(
                                    dst0,
                                    dst1.as_deref_mut().unwrap(),
                                    region,
                                    ng,
                                    coeffs0,
                                    coeffs1,
                                    pf0,
                                    pf1,
                                    pf_in,
                                );
                            } else {
                                kernel_ref
                                    .muladd_multi_packed_pf(dst0, region, ng, coeffs0, pf0, pf_in);
                            }
                        }
                        o += if pair { 2 } else { 1 };
                    }
                    continue;
                }
                for o in ostart..oend {
                // dst tile for this (round, output) in the flat layout
                // [round][output][tile] - raw pointer because tiles alias
                // across the output loop only through disjoint offsets
                let dst = unsafe {
                    std::slice::from_raw_parts_mut(
                        (outbase as *mut u8).wrapping_add(
                            round * nouts * tile_len + o * tile_len,
                        ),
                        tl,
                    )
                };
                    // general-coefficient inputs are accumulated in runs of up
                    // to 8 same-length sources (C++ procRegions /
                    // CLMUL_NUM_REGIONS): a fused muladd_multi does one dst
                    // sweep - and for clmul one reduction - per run. XOR
                    // accumulation commutes, so runs only break on a length
                    // change or the first-mul overwrite; coeff 0/1 keep their
                    // cheap dedicated paths without flushing
                    let mut run: Vec<(&[u8], u16)> = Vec::with_capacity(8);
                    // packpf: the first run of each task prefetches the next
                    // output tile - tiles are tile_len-strided in the flat
                    // layout (dst[..tl] may be a short tail), so the next
                    // output's tile is always at dst+tile_len; kernels
                    // without prefetch ignore it
                    let mut pf = if no_ctrl_prefetch {
                        std::ptr::null()
                    } else {
                        dst.as_ptr().wrapping_add(tile_len)
                    };
                    if (pf as usize) >= flat_end {
                        pf = std::ptr::null();
                    }
                    let mut flush = |run: &mut Vec<(&[u8], u16)>, dst: &mut [u8]| {
                        kernel_ref.muladd_multi_pf(dst, run, pf);
                        pf = std::ptr::null();
                        run.clear();
                    };
                    if use_packed {
                        // interleaved staging already encodes the groups;
                        // coeff gaps read as 0, and the packed kernel folds
                        // an all-coefficient-1 group to a plain XOR pass
                        if first_mul {
                            dst.fill(0);
                        }
                        let r = toff / tile_len;
                        let buf = &stages[round_buf[r]];
                        let round_base = round_local[r] * stage_geom.round_stride;
                        let vals = &coeffs_flat[o * layout_inputs..o * layout_inputs + layout_inputs];
                        // packpf input prefetch (C++ controller compute_worker):
                        // stream the NEXT round's input region into cache,
                        // spread across the trailing output passes so the
                        // region arrives once. Unlike the reference's two-
                        // group-at-a-time drive, this kernel can prefetch input
                        // and output in the same pass, so every group is an
                        // input-prefetch slot and each slot covers one tl-sized
                        // unit of the next region.
                        let pf_in_base = if !no_ctrl_prefetch && r + 1 < nrounds {
                            let nb = &stages[round_buf[r + 1]];
                            let nbase = round_local[r + 1] * stage_geom.round_stride;
                            let slots = ngroups.max(1);
                            let passes = layout_inputs.div_ceil(slots);
                            let nrange = oend - ostart;
                            let ipoo = nrange.saturating_sub(passes);
                            let orel = o - ostart;
                            if orel >= ipoo {
                                let unit0 = (orel - ipoo) * slots;
                                Some((nb.as_ptr() as usize + nbase, unit0))
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        // Fixed direct frames keep full batch geometry even
                        // for a partial tail, with missing lanes coefficient-0.
                        // Truncate only the trailing missing lanes here: the
                        // interleave stride still uses the frame's geometry,
                        // but the fused kernel no longer multiplies lanes that
                        // are structurally zero. Interior staged inputs remain
                        // full lanes even when their coefficient is zero.
                        let active_inputs = ninputs.min(layout_inputs);
                        let active_groups = active_inputs.div_ceil(pack_width);
                        for g in 0..active_groups {
                            let ng = (layout_inputs - g * pack_width).min(pack_width);
                            let active_ng = (active_inputs - g * pack_width).min(pack_width);
                            let base = round_base + stage_geom.group_base(g);
                            let pf_out = if g == 0 { pf } else { std::ptr::null() };
                            let pf_in = match pf_in_base {
                                Some((b, unit0)) if unit0 + g < layout_inputs => {
                                    (b + stage_geom.unit_offset(unit0 + g)) as *const u8
                                }
                                _ => std::ptr::null(),
                            };
                            let region = &buf[base..base + ng * tl];
                            let coeffs = &vals[g * pack_width..g * pack_width + active_ng];
                            if let Some(offsets) = expanded_groups.as_ref() {
                                let (eo, elen) = offsets[g];
                                kernel_ref.muladd_multi_packed_expanded_pf(
                                    dst,
                                    region,
                                    &expanded_scratch[eo..eo + elen],
                                    ng,
                                    coeffs,
                                    pf_out,
                                    pf_in,
                                );
                            } else {
                                kernel_ref.muladd_multi_packed_pf(
                                    dst,
                                    region,
                                    ng,
                                    coeffs,
                                    pf_out,
                                    pf_in,
                                );
                            }
                            pf = std::ptr::null();
                        }
                        continue;
                    }
                    for (i, packed) in packed_inputs.iter().enumerate() {
                        // a staged input may be shorter than tl if the slice
                        // size grew after staging - treat the missing region as
                        // zeros (it contributes c*0 = 0 to every output)
                        let send = (toff + tl).min(packed.len());
                        let src = &packed[toff.min(send)..send];
                        // coeffs were captured at add_input time against the
                        // then-current output count; a later SyncRecovery can
                        // grow outputs - C++ zero-fills resized procCoeffs, so
                        // missing entries act as coefficient 0 (skip)
                        let coeff = coeffs[i].get(o).copied().unwrap_or(0);
                        // C++ routes coefficient-0 outputs through add_multi and
                        // skips them entirely; coefficient-1 is a plain XOR add
                        // (exponent 0 -> GF element 1), no GF multiply needed
                        match coeff {
                            0 if i == 0 && first_mul => dst.fill(0),
                            0 => {}
                            1 if i == 0 && first_mul => {
                                dst[..src.len()].copy_from_slice(src);
                                dst[src.len()..].fill(0);
                            }
                            1 => {
                                for (d, s) in dst.iter_mut().zip(src) {
                                    *d ^= s;
                                }
                            }
                            c if i == 0 && first_mul => {
                                kernel_ref.mul(dst, src, c);
                                dst[src.len()..].fill(0);
                            }
                            c => {
                                if run.len() == 8
                                    || run.first().is_some_and(|(s, _)| s.len() != src.len())
                                {
                                    flush(&mut run, &mut *dst);
                                }
                                run.push((src, c));
                            }
                        }
                    }
                    if !run.is_empty() {
                        flush(&mut run, dst);
                    }
                }
    }
        };
        let _workt = std::time::Instant::now();
        if nthreads > 1 && ntasks > 1 {
            // The reference controller assigns each worker a contiguous run
            // of rounds. Besides preserving input/output address locality,
            // this is what makes controller-driven next-round input prefetch
            // useful at all: under round-by-round stealing, round r+1 almost
            // always lands on a different worker from round r. Use the
            // reference shape on non-Apple aarch64; Apple and x86 keep atomic
            // stealing because preemption costs more there than the lost
            // next-round prefetch locality. PARPAR_STATIC_ROUNDS=0 remains
            // the scheduling A/B escape hatch.
            static STATIC_ROUNDS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            let static_rounds = *STATIC_ROUNDS.get_or_init(|| {
                std::env::var("PARPAR_STATIC_ROUNDS")
                    .map(|v| v != "0")
                    // Apple core heterogeneity and feed-thread preemption make
                    // the flush finish time the slowest static partition. The
                    // atomic round cursor recovered a consistent double-digit
                    // create win on M3/M4; other aarch64 cores keep the
                    // reference-style contiguous rounds.
                    .unwrap_or(
                        cfg!(target_arch = "aarch64") && !crate::is_apple_arm(),
                    )
            });
            let shared_tasks = ShareCell::new(tasks);
            let st = &shared_tasks;
            let work_ref = &work;
            if static_rounds {
                crew.dispatch(&move |tid: usize| {
                    if tid >= nthreads {
                        return;
                    }
                    let active = nthreads.min(ntasks);
                    if tid >= active {
                        return;
                    }
                    // Near-even contiguous partition. Rounds are uniform in
                    // the creation shape; the remainder goes to the earliest
                    // workers, matching the reference's preference for
                    // locality over perfect tail balance.
                    let base = ntasks / active;
                    let rem = ntasks % active;
                    let start = tid * base + tid.min(rem);
                    let count = base + usize::from(tid < rem);
                    let mut group = Vec::with_capacity(count);
                    for i in start..start + count {
                        group.push(unsafe { &mut *st.0.get() }[i].take().unwrap());
                    }
                    work_ref(group);
                });
            } else {
                // atomic work-stealing over the persistent crew: multiply
                // tiles are uniform-size, so a shared cursor rebalances when
                // feed/write threads preempt some workers - the static
                // partition could not recover finish-time variance and every
                // flush paid its slowest thread. fetch_add hands each index
                // to exactly one thread, so the per-task &mut dst slices
                // never alias
                let cursor = AtomicUsize::new(0);
                let cur = &cursor;
                // Hybrid experiment: steal contiguous chunks rather than
                // single rounds. Most next-round prefetches inside a chunk
                // remain useful, while the atomic cursor still rebalances
                // worker preemption at chunk granularity.
                static STEAL_CHUNK: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
                let steal_chunk = (*STEAL_CHUNK.get_or_init(|| {
                    std::env::var("PARPAR_STEAL_CHUNK")
                        .ok()
                        .and_then(|v| v.parse::<usize>().ok())
                        .unwrap_or(1)
                }))
                .clamp(1, 16);
                crew.dispatch(&move |tid: usize| {
                    if tid >= nthreads {
                        return;
                    }
                    loop {
                        let start = cur.fetch_add(steal_chunk, Ordering::Relaxed);
                        if start >= ntasks {
                            break;
                        }
                        let end = (start + steal_chunk).min(ntasks);
                        let mut group = Vec::with_capacity(end - start);
                        for i in start..end {
                            group.push(unsafe { &mut *st.0.get() }[i].take().unwrap());
                        }
                        work_ref(group);
                    }
                });
            }
        } else {
            work(tasks.into_iter().map(|t| t.unwrap()).collect());
        }
        // The frame is only needed until the multiply completes. Releasing
        // it before InputDone lets the feed claim this staging area for a
        // later batch immediately, mirroring the reference staging-area
        // lifecycle.
        for (plan, frame, batch_index) in direct_release.iter() {
            plan.release(*batch_index, *frame);
        }
        if std::env::var_os("PARPAR_PERF").is_some() {
            eprintln!(
                "[perf] flush nouts={} ninputs={} ntasks={} thr={} tail={}: work={:.3}s prep={:.3}s",
                nouts,
                ninputs,
                ntasks,
                nthreads,
                tail,
                _workt.elapsed().as_secs_f64(),
                _ft.elapsed().as_secs_f64() - _workt.elapsed().as_secs_f64()
            );
        }
        if !self.processing_add {
            self.processing_add = true;
        }
        // staging freed: buffers return to the pool and the pending count
        // drops - this is what lets a Full add_input succeed on retry
        let n = staged.len();
        {
            let mut pool = shared.packed_pool.lock().unwrap();
            for inp in staged.iter_mut() {
                let packed = std::mem::take(&mut inp.packed);
                if pool.len() < 64 && packed.capacity() > 0 {
                    pool.push(packed);
                }
            }
        }
        for inp in staged {
            emit(ProcEvent::InputDone {
                token: inp.token,
                input_index: inp.input_index,
                buf: inp.buf,
            });
        }
        shared.pending.fetch_sub(n, Ordering::Release);
        if shared.progress_on.load(Ordering::Relaxed) {
            emit(ProcEvent::Progress {
                num_inputs: n as i64,
            });
        }
    }

    fn finalize_cksums(&mut self, kernel: &dyn GfKernel, crew: &Crew, nthreads: usize) {
        if output_cksums_disabled() {
            self.output_cksum.clear();
            return;
        }
        let len = self.aligned_size(kernel).min(self.layout_len);
        let tile = self.out_tile.max(1);
        let nouts = self.exponents.len();
        let stride = nthreads.max(1).min(crew.shared.ncrew.max(1));
        if nouts * 4 < stride * 3 {
            self.output_cksum = (0..nouts)
                .map(|o| {
                    let mut c = 0;
                    for r in 0..len.div_ceil(tile) {
                        let tb = (len - r * tile).min(tile);
                        let off = (r * nouts + o) * tile;
                        c = cksum_update(c, &self.outputs_flat[off..off + tb]);
                    }
                    c
                })
                .collect();
            return;
        }
        let cell = ShareCell::new(vec![None; nouts]);
        let cellref = &cell;
        let flat = &self.outputs_flat;
        crew.dispatch(&|tid| {
            if tid >= stride {
                return;
            }
            let slots = unsafe { &mut *cellref.0.get() };
            let mut o = tid;
            while o < nouts {
                let mut c = 0;
                for r in 0..len.div_ceil(tile) {
                    let tb = (len - r * tile).min(tile);
                    let off = (r * nouts + o) * tile;
                    c = cksum_update(c, &flat[off..off + tb]);
                }
                slots[o] = Some(c);
                o += stride;
            }
        });
        self.output_cksum = cell
            .0
            .into_inner()
            .into_iter()
            .map(|c| c.unwrap())
            .collect();
    }
}

/// Native GF processor: worker thread plus pack threads behind the GfProc contract.
pub struct NativeGfProc {
    proc_id: usize,
    queues: EventQueues,
    shared: Arc<Shared>,
    tx: Option<Sender<Cmd>>,
    worker: Option<JoinHandle<()>>,
    kernel: Arc<dyn GfKernel>,
    input_batchsize: u32,
    #[allow(dead_code)]
    input_minbatchsize: u32,
    #[allow(dead_code)]
    chunk_size: u32,
    staging_limit: usize,
    #[allow(dead_code)]
    slice_offset: u64,
    slice_size: u64,
    /// caller-side copy of the configured exponents (for coeff packing);
    /// the worker receives its own via Cmd::SyncRecovery
    exponents: Vec<u16>,
    /// tracks end_input issuance (C++ endSignalled); informational only -
    /// deferred adds may legitimately arrive afterwards while the
    /// post-end event pump drains staging
    #[allow(dead_code)]
    input_ended: bool,
    /// one unbounded channel per pack thread, round-robin dispatch; each
    /// receiver is exclusively owned so there is no queue-lock convoy
    pack_txs: Vec<Sender<PackJob>>,
    pack_threads: Vec<JoinHandle<()>>,
    pack_sync: Arc<PackSync>,
    pack_dispatch: Arc<Mutex<PackDispatch>>,
    pack_seq: u64,
}

impl NativeGfProc {
    /// Create a processor covering slices of `slice_size` with the given CPU allocation and staging areas.
    pub fn new(
        proc_id: usize,
        queues: EventQueues,
        slice_size: u64,
        cpu: Option<&CpuSpec>,
        staging_areas: i32,
    ) -> Result<Self> {
        let (batchsize, minbatch, chunk, off, sz, flushcap) = match cpu {
            Some(c) => (
                c.input_batchsize.max(1),
                c.input_minbatchsize,
                c.chunk_size,
                c.slice_offset,
                if c.slice_size != 0 {
                    c.slice_size
                } else {
                    slice_size
                },
                c.flush_threads,
            ),
            None => (1, 1, 0, 0, slice_size, 0),
        };
        // pick_explicit: unsupported/unimplemented methods error like the
        // C++ proc init rather than silently falling back
        let kernel: Arc<dyn GfKernel> = pick_explicit(cpu.map(|c| c.method).unwrap_or(0))
            .map(Arc::from)
            .ok_or_else(|| BackendError::new("GF16 method not supported on this CPU"))?;
        let staging_limit = staging_areas.max(1) as usize;
        let shared = Arc::new(Shared {
            exponents_set: AtomicBool::new(false),
            outputs_count: AtomicUsize::new(0),
            current_slice_size: A64::new(sz),
            pending: AtomicUsize::new(0),
            // C++ GfProc defaults to hardware concurrency; JS only calls
            // setNumThreads when the user passes a count explicitly
            num_threads: AtomicI32::new(auto_thread_count()),
            progress_on: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            worker_dead: AtomicBool::new(false),
            packed_pool: Mutex::new(Vec::new()),
            direct_plan: Mutex::new(None),
            direct_batch: AtomicUsize::new(0),
            perf_prepare_ns: A64::new(0),
            perf_direct_inputs: A64::new(0),
            perf_full_events: A64::new(0),
            perf_flush_ns: A64::new(0),
            perf_recv_idle_ns: A64::new(0),
            perf_flush_count: A64::new(0),
        });

        let (tx, rx) = channel::<Cmd>();
        let w_shared = shared.clone();
        let w_queues = queues.clone();
        let w_kernel = kernel.clone();
        let mut w = Worker {
            exponents: Vec::new(),
            outputs_flat: Vec::new(),
            out_tile: 0,
            layout_len: 0,
            output_cksum: Vec::new(),
            processing_add: false,
            batch: Vec::new(),
            packed_stages: Vec::new(),
            packed_round_buf: Vec::new(),
            packed_round_local: Vec::new(),
            needs_discard: false,
            stat_batches: 0,
            slice_size: sz,
            current_slice_size: sz,
            input_batchsize: batchsize,
            chunk_size: chunk,
            flush_threads: flushcap,
        };
        let worker = std::thread::spawn(move || {
            // a panic inside the loop must still flag the worker dead -
            // otherwise senders keep succeeding into the dead channel and
            // `pending` never drains (has_staging_room stuck false). Also
            // emit an Error event so waiters stop polling a dead queue.
            struct DeadGuard(Arc<Shared>, EventQueues, usize);
            impl Drop for DeadGuard {
                fn drop(&mut self) {
                    self.0.worker_dead.store(true, Ordering::Release);
                    if std::thread::panicking() {
                        // recover a poisoned lock - the panic may have
                        // happened while holding it (emit/drain), and
                        // losing this event leaves waiters spinning
                        let mut q = self.1.lock().unwrap_or_else(|e| e.into_inner());
                        q.entry(self.2).or_default().push_back(ProcEvent::Error {
                            token: 0,
                            message: "proc worker died".into(),
                        });
                    }
                }
            }
            let _guard = DeadGuard(w_shared.clone(), w_queues.clone(), proc_id);
            let emit = |ev: ProcEvent| {
                w_queues
                    .lock()
                    .unwrap()
                    .entry(proc_id)
                    .or_default()
                    .push_back(ev);
            };
            std::thread::scope(|sc| {
            // persistent compute crew: threads spawn once per proc worker
            // and execute every flush through the generation handoff,
            // instead of paying pthread create+join per flush
            let ncrew = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1);
            let crew = Crew::spawn(sc, ncrew);
            // shut the crew down on every exit path, including unwinds:
            // thread::scope joins its spawned threads before propagating
            // a panic, and the crew threads park on the job condvar - if
            // shutdown were skipped (e.g. flush_batch rethrows a multiply
            // panic) the join would deadlock and a compute failure would
            // hang the pipeline instead of surfacing as a worker failure
            struct CrewShutdown<'a>(&'a Crew);
            impl Drop for CrewShutdown<'_> {
                fn drop(&mut self) {
                    self.0.shutdown();
                }
            }
            let _crew_guard = CrewShutdown(&crew);
            let mut stash: Option<Cmd> = None;
            loop {
                let recv_t = std::time::Instant::now();
                let cmd = match stash.take() {
                    Some(c) => c,
                    None => {
                        let Ok(c) = rx.recv() else { break };
                        c
                    }
                };
                w_shared
                    .perf_recv_idle_ns
                    .fetch_add(recv_t.elapsed().as_nanos() as u64, Ordering::Relaxed);
                match cmd {
                    Cmd::Input(si) => {
                        w.maybe_discard();
                        w.batch.push(si);
                        if w.batch.len() >= batch_size_for(&w_shared, &w, &*w_kernel) {
                            let ft = std::time::Instant::now();
                            w.flush_batch(&crew, &w_kernel, &w_shared, &emit, false);
                            w_shared.perf_flush_ns.fetch_add(ft.elapsed().as_nanos() as u64, Ordering::Relaxed);
                            w_shared.perf_flush_count.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    Cmd::End { token } => {
                        w.maybe_discard();
                        let ft = std::time::Instant::now();
                        w.flush_batch(&crew, &w_kernel, &w_shared, &emit, true);
                        w_shared.perf_flush_ns.fetch_add(ft.elapsed().as_nanos() as u64, Ordering::Relaxed);
                        w_shared.perf_flush_count.fetch_add(1, Ordering::Relaxed);
                        w.finalize_cksums(
                            &*w_kernel,
                            &crew,
                            w_shared.num_threads.load(Ordering::Relaxed) as usize,
                        );
                        emit(ProcEvent::Ended { token });
                        w.needs_discard = true;
                    }
                    Cmd::Output {
                        index,
                        out,
                        token,
                    } => {
                        // batch-drain immediately-available Output commands:
                        // the write phase prefetches a pool of fetches, so
                        // several requests typically queue up - processing
                        // them as one parallel crew job compresses the write
                        // tail. a non-Output command in between is stashed
                        // and handled on the next loop iteration.
                        let mut batch: Vec<(usize, SliceBuf, u64, bool)> = Vec::new();
                        let configured =
                            index < w.exponents.len() && !w.outputs_flat.is_empty();
                        batch.push((index, out, token, configured));
                        loop {
                            match rx.try_recv() {
                                Ok(Cmd::Output {
                                    index,
                                    out,
                                    token,
                                }) => {
                                    let configured = index < w.exponents.len()
                                        && !w.outputs_flat.is_empty();
                                    batch.push((index, out, token, configured));
                                }
                                Ok(other) => {
                                    stash = Some(other);
                                    break;
                                }
                                Err(_) => break,
                            }
                        }
                        let nthreads =
                            (w_shared.num_threads.load(Ordering::Relaxed) as usize).clamp(1, 256);
                        w.process_output_batch(&crew, &w_kernel, nthreads, &mut batch, &emit);
                    }
                    Cmd::SyncRecovery { exponents, count } => {
                        w.exponents = exponents;
                        if w.exponents.len() != count {
                            w.exponents.resize(count, 1);
                        }
                        let len = w.aligned_size(&*w_kernel);
                        let tile = resolve_tile_len(
                            &*w_kernel,
                            w.chunk_size,
                            len,
                            w_shared.num_threads.load(Ordering::Relaxed) as usize,
                        );
                        w.out_tile = tile;
                        w.layout_len = len;
                        w.outputs_flat = vec![0u8; len.div_ceil(tile.max(1)) * count * tile];
                        w.output_cksum.clear();
                        w.processing_add = false;
                    }
                    Cmd::SliceSize { alloc, current } => {
                        w.slice_size = w.slice_size.max(alloc);
                        w.current_slice_size = current;
                        // C++ setCurrentSliceSize reallocs memProcessing when
                        // the aligned size grows; outputs must stay >=
                        // aligned(current) or the next flush indexes past the
                        // packed inputs
                        let need = w.aligned_size(&*w_kernel);
                        if need != w.layout_len && !w.outputs_flat.is_empty() {
                            let nouts = w.exponents.len();
                            w.rebuild_outputs(
                                &*w_kernel,
                                need,
                                nouts,
                                w_shared.num_threads.load(Ordering::Relaxed) as usize,
                            );
                        }
                    }
                    Cmd::FreeMem => {
                        // C++ freeProcessingMem frees processing buffers but
                        // keeps the staging queue: staged inputs must still
                        // flush (dropping them would lose contributions AND
                        // wedge pending, since no InputDone would ever fire)
                        w.outputs_flat.clear();
                        w.layout_len = 0;
                        w.out_tile = 0;
                        w.output_cksum.clear();
                        w.packed_stages = Vec::new();
                        w.packed_round_buf = Vec::new();
                        w.packed_round_local = Vec::new();
                    }
                    Cmd::Close => break,
                }
            }
            if std::env::var_os("PARPAR_PERF").is_some() {
                let prep = w_shared.perf_prepare_ns.load(Ordering::Relaxed) as f64 / 1e9;
                let direct = w_shared.perf_direct_inputs.load(Ordering::Relaxed);
                let full = w_shared.perf_full_events.load(Ordering::Relaxed);
                let flush = w_shared.perf_flush_ns.load(Ordering::Relaxed) as f64 / 1e9;
                let idle = w_shared.perf_recv_idle_ns.load(Ordering::Relaxed) as f64 / 1e9;
                let nflush = w_shared.perf_flush_count.load(Ordering::Relaxed);
                let crew = CREW_CPU_NS.load(Ordering::Relaxed) as f64 / 1e9;
                eprintln!(
                    "[perf] proc{proc_id}: prepare={prep:.2}s direct_inputs={direct} full_events={full} flush={flush:.2}s/{nflush} recv_idle={idle:.2}s crew_cpu={crew:.2}s jiteng={} jitfb={}",
                    jit_engaged(), jit_fallbacks(),
                );
                if std::env::var_os("PARPAR_PERF").is_some() {
                    let g = OUT_GATHER_NS.load(Ordering::Relaxed) as f64 / 1e9;
                    let c = OUT_CKSUM_NS.load(Ordering::Relaxed) as f64 / 1e9;
                    let f = OUT_FINISH_NS.load(Ordering::Relaxed) as f64 / 1e9;
                    let n = OUT_COUNT.load(Ordering::Relaxed);
                    eprintln!("[perf] outphase: gather={g:.2}s cksum={c:.2}s finish={f:.2}s n={n}");
                }
            }
            });
        });

        // pack threads: packing is memory-streaming rearrangement work
        // (~4GB/s per core) that previously ran inline on the caller thread
        // inside stage_input, serially extending the input feed. Two threads
        // cover steady-state feed rates with burst headroom; more would only
        // compete with the multiply crew for memory bandwidth.
        let pack_sync = Arc::new(PackSync {
            inflight: Mutex::new(0),
            cv: std::sync::Condvar::new(),
        });
        let pack_dispatch = Arc::new(Mutex::new(PackDispatch {
            next_seq: 0,
            ready: std::collections::BTreeMap::new(),
        }));
        let mut pack_txs = Vec::new();
        let mut pack_threads = Vec::new();
        // pack threads must cover both creation (feed-rate-limited) and
        // repair reconstruction (bandwidth-limited, no feed chain): two
        // threads saturate neither. scale with cores, capped - packing is
        // memcpy-bound and additional threads stop paying off well before
        // the machine is exhausted
        let npack = match std::env::var("PARPAR_PACK_THREADS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
        {
            // explicit experimental override, useful to isolate copy
            // parallelism from scheduler/memory interference
            Some(n) => n.clamp(1, 8),
            None => {
                let default_parallel = std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(2)
                    .clamp(2, 8);
                // Direct interleaved staging is memcpy-only feed work. One
                // producer has far more throughput than the multiply can
                // consume on aarch64, and matches the reference controller's
                // transfer thread; using a crew-sized set of copy threads
                // would oversubscribe the already-saturated compute cores.
                // Non-identity x86 prepares keep the parallel default because
                // they perform real per-byte kernel work even when direct
                // staging is disabled.
                #[cfg(target_arch = "aarch64")]
                if direct_stage_enabled() && kernel.prepare_is_identity() {
                    1
                } else {
                    default_parallel
                }
                #[cfg(not(target_arch = "aarch64"))]
                {
                    default_parallel
                }
            }
        };
        for _ in 0..npack {
            let (ptx, prx) = channel::<PackJob>();
            let pk_kernel = kernel.clone();
            let pk_shared = shared.clone();
            let pk_tx = tx.clone();
            let pk_sync = pack_sync.clone();
            let pk_dispatch = pack_dispatch.clone();
            pack_txs.push(ptx);
            pack_threads.push(std::thread::spawn(move || {
                while let Ok(job) = prx.recv() {
                    // identity-prepare packed kernels can interleave directly
                    // from the original input at flush time: the intermediate
                    // packed byte copy is pure duplication for them. Keep the
                    // input storage alive in that copy-elimination experiment;
                    // non-identity kernels still pack here and release the
                    // source storage early. A direct-staging target supersedes
                    // both paths: the pack thread writes the input into its
                    // final interleaved lane and releases the source storage.
                    static COPYELIM: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
                    let copyelim = *COPYELIM.get_or_init(|| {
                        std::env::var("PARPAR_COPYELIM")
                            .map(|v| v != "0")
                            .unwrap_or(false)
                    });
                    let mut job = job;
                    let direct_target = job.direct.clone();
                    let copyelim_input = direct_target.is_none()
                        && pk_kernel.supports_packed()
                        && pk_kernel.prepare_is_identity()
                        && copyelim;
                    let mut packed = if (direct_target.is_some()
                        && pk_kernel.prepare_is_identity())
                        || copyelim_input
                    {
                        Vec::new()
                    } else {
                        let mut packed = pk_shared.packed_pool.lock().unwrap().pop().unwrap_or_default();
                        // pooled vectors keep their length, so this is normally
                        // only a length adjustment (mirrors stage_input's pool use)
                        if packed.len() < job.plen {
                            packed.resize(job.plen, 0);
                        } else {
                            packed.truncate(job.plen);
                        }
                        packed
                    };
                    let prep_t = std::time::Instant::now();
                    // a panic here must not deadlock end_input: flag the
                    // worker dead (callers error out) and still decrement
                    // the in-flight count so the drain terminates
                    let r = if let Some(target) = direct_target.as_ref() {
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            if pk_kernel.prepare_is_identity() {
                                target.plan.write_input(
                                    target.frame,
                                    target.lane,
                                    job.buf.as_bytes(),
                                );
                            } else {
                                // non-identity kernels prepare into the pooled
                                // buffer, then write the *prepared* blocks into
                                // the interleaved lane (block-local transform,
                                // same BLK granularity as the slots). The stage
                                // convention is prepared bytes, identical to
                                // what copy_input would interleave later.
                                pk_kernel.prepare(&mut packed, job.buf.as_bytes());
                                target.plan.write_input(target.frame, target.lane, &packed);
                                packed.clear();
                            }
                        }))
                    } else if copyelim_input {
                        Ok(())
                    } else {
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            pk_kernel.prepare(&mut packed, job.buf.as_bytes());
                        }))
                    };
                    pk_shared
                        .perf_prepare_ns
                        .fetch_add(prep_t.elapsed().as_nanos() as u64, Ordering::Relaxed);
                    if r.is_ok() {
                        if direct_target.is_some() {
                            pk_shared.perf_direct_inputs.fetch_add(1, Ordering::Relaxed);
                        }
                        if direct_target.is_some() || !copyelim_input {
                            // the raw input has been consumed - return the
                            // storage to the origin pool here instead of at
                            // InputDone so the pool can't starve on the way
                            job.buf.release_storage();
                        }
                        let staged = StagedInput {
                            buf: job.buf,
                            input_index: job.input_index,
                            token: job.token,
                            coeffs: job.coeffs,
                            packed,
                            seq: job.seq,
                            direct: if direct_target.is_some() {
                                job.direct.take()
                            } else {
                                None
                            },
                        };
                        // ordered dispatch: park by seq, then send the
                        // contiguous run. The in-flight count decrements
                        // only when the input is actually sent so end_input's
                        // drain implies every Input precedes End.
                        let mut disp = pk_dispatch.lock().unwrap();
                        disp.ready.insert(job.seq, staged);
                        loop {
                            let seq = disp.next_seq;
                            let Some(st) = disp.ready.remove(&seq) else {
                                break;
                            };
                            disp.next_seq += 1;
                            if pk_tx.send(Cmd::Input(st)).is_err() {
                                // the input never reaches the worker, so its
                                // pending count never flushes - undo it here
                                pk_shared.pending.fetch_sub(1, Ordering::AcqRel);
                                pk_shared.worker_dead.store(true, Ordering::Release);
                            }
                            let mut n = pk_sync.inflight.lock().unwrap();
                            *n -= 1;
                            if *n == 0 {
                                pk_sync.cv.notify_all();
                            }
                        }
                    } else {
                        // packing failed: the input never reaches the worker.
                        // The dispatch sequence can no longer advance past
                        // this seq, but the proc is dead anyway - callers
                        // error out via worker_dead rather than completing.
                        pk_shared.pending.fetch_sub(1, Ordering::AcqRel);
                        pk_shared.worker_dead.store(true, Ordering::Release);
                        let mut n = pk_sync.inflight.lock().unwrap();
                        *n -= 1;
                        if *n == 0 {
                            pk_sync.cv.notify_all();
                        }
                    }
                }
            }));
        }

        Ok(NativeGfProc {
            proc_id,
            queues,
            shared,
            tx: Some(tx),
            worker: Some(worker),
            kernel,
            input_batchsize: batchsize,
            input_minbatchsize: minbatch.max(1),
            chunk_size: chunk,
            staging_limit,
            slice_offset: off,
            slice_size: sz,
            exponents: Vec::new(),
            input_ended: false,
            pack_txs,
            pack_threads,
            pack_sync,
            pack_dispatch,
            pack_seq: 0,
        })
    }

    fn ensure_direct_plan(&self, batch: usize, len: usize) -> Option<Arc<DirectPlan>> {
        let tile_len = resolve_tile_len(
            &*self.kernel,
            self.chunk_size,
            len,
            self.shared.num_threads.load(Ordering::Relaxed) as usize,
        );
        let pack_width = self.kernel.packed_interleave().max(1);
        let block_len = self.kernel.block_len().max(1);
        let mut guard = self.shared.direct_plan.lock().unwrap();
        if let Some(plan) = guard.as_ref() {
            if plan.matches(batch, len, tile_len, pack_width, block_len) {
                return Some(plan.clone());
            }
            // A shape change after frames have been written cannot be
            // reinterpreted safely. Once every frame is idle the fixed
            // staging can be replaced; normal chunk-proc usage has a stable
            // shape, so this path is only an API-safety fallback.
            if !plan
                .frames
                .iter()
                .all(|f| f.batch_owner.load(Ordering::Acquire) == 0)
            {
                return None;
            }
        }
        let nthreads = (self.shared.num_threads.load(Ordering::Relaxed) as usize).clamp(1, 256);
        let plan = Arc::new(DirectPlan::new(
            batch,
            len,
            tile_len,
            pack_width,
            block_len,
            self.staging_limit,
            nthreads,
        ));
        self.shared.direct_batch.store(batch, Ordering::Release);
        *guard = Some(plan.clone());
        Some(plan)
    }

    /// Derive and claim the fixed staging slot for input ordinal `seq`.
    /// `Busy` is caller-visible backpressure: the frame for this batch is
    /// still multiplying, exactly like a full reference staging area.
    fn direct_target_for_seq(&self, seq: u64) -> DirectClaim {
        if !direct_stage_enabled()
            || !self.kernel.supports_packed()
            || std::env::var_os("PARPAR_NO_PACKED").is_some()
        {
            return DirectClaim::Disabled;
        }
        let len = self.aligned_size();
        if len == 0 {
            return DirectClaim::Disabled;
        }
        let dynamic_batch = Worker::effective_batch_for(
            self.shared.outputs_count.load(Ordering::Acquire),
            self.input_batchsize as usize,
            len,
        );
        let batch = match self.shared.direct_batch.load(Ordering::Acquire) {
            0 => dynamic_batch,
            b => b,
        };
        if batch == 0 {
            return DirectClaim::Disabled;
        }
        let batch_index = (seq as usize) / batch;
        let lane = (seq as usize) % batch;
        let frame = batch_index % self.staging_limit.max(1);
        let Some(plan) = self.ensure_direct_plan(batch, len) else {
            return DirectClaim::Disabled;
        };
        // Recheck geometry after plan construction: a stale frozen batch
        // must agree with the slot arithmetic used for this ordinal.
        if plan.batch != batch {
            return DirectClaim::Disabled;
        }
        if lane == 0 {
            if !plan.try_claim(batch_index, frame) {
                return DirectClaim::Busy;
            }
        } else if !plan.is_claimed_for(batch_index, frame) {
            // Lane zero was accepted before direct staging became possible
            // (or fell back after a shape change). This input can still use
            // the legacy packed path; the flush copies it into the frame.
            return DirectClaim::Disabled;
        }
        DirectClaim::Target(DirectTarget {
            plan,
            batch_index,
            frame,
            lane,
        })
    }

    /// Capacity for new inputs (used by the composite's can_add probing).
    pub fn has_staging_room(&self) -> bool {
        let batch = {
            let direct = self.shared.direct_batch.load(Ordering::Acquire);
            if direct != 0 {
                direct
            } else {
                Worker::effective_batch_for(
                    self.shared.outputs_count.load(Ordering::Acquire),
                    self.input_batchsize as usize,
                    packed_len(
                        &*self.kernel,
                        self.shared.current_slice_size.load(Ordering::Acquire) as usize,
                    ),
                )
            }
        };
        let cap = self.staging_limit * batch;
        self.shared.pending.load(Ordering::Acquire) < cap
    }

    /// Blocking pop of this proc's own event queue (used by range adapters
    /// that need synchronous semantics). `timeout` of zero waits forever.
    /// A dead worker with an empty queue surfaces as an Error event rather
    /// than spinning forever (covers the case where DeadGuard couldn't
    /// emit, e.g. a poisoned queue lock).
    pub fn wait_own_event(&self, timeout: Duration) -> Option<ProcEvent> {
        let deadline = (!timeout.is_zero()).then(|| Instant::now() + timeout);
        loop {
            if let Some(ev) = self
                .queues
                .lock()
                .unwrap()
                .get_mut(&self.proc_id)
                .and_then(|q| q.pop_front())
            {
                return Some(ev);
            }
            if self.shared.worker_dead.load(Ordering::Acquire) {
                return Some(ProcEvent::Error {
                    token: 0,
                    message: "proc worker stopped".into(),
                });
            }
            match deadline {
                Some(d) if Instant::now() >= d => return None,
                _ => std::thread::sleep(Duration::from_micros(200)),
            }
        }
    }

    fn send(&self, cmd: Cmd) -> Result<()> {
        if self.shared.worker_dead.load(Ordering::Acquire) {
            return Err(BackendError::new("proc worker stopped"));
        }
        self.tx
            .as_ref()
            .ok_or_else(|| BackendError::new("proc closed"))?
            .send(cmd)
            .map_err(|_| BackendError::new("proc worker stopped"))
    }

    fn aligned_size(&self) -> usize {
        proc_packed_len(
            &*self.kernel,
            self.shared.current_slice_size.load(Ordering::Relaxed) as usize,
        )
    }
}

impl Drop for NativeGfProc {
    fn drop(&mut self) {
        // drop the pack senders first so the pack threads observe closed
        // channels and exit after draining; they must finish before the
        // worker close because their sends target the worker channel
        self.pack_txs.clear();
        for h in self.pack_threads.drain(..) {
            let _ = h.join();
        }
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(Cmd::Close);
            drop(tx);
        }
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

impl NativeGfProc {
    /// Shared validation + caller-thread packing + staging for both input
    /// modes. `input_index` is bookkeeping only (echoed in InputDone);
    /// repair-mode inputs pass -1.
    fn stage_input(
        &mut self,
        buf: SliceBuf,
        input_index: i64,
        coeffs: Vec<u16>,
        token: u64,
    ) -> Result<AddResult> {
        if self.shared.closed.load(Ordering::Acquire) {
            return Err(BackendError::new("Cannot add input after proc closed"));
        }
        if !self.shared.exponents_set.load(Ordering::Acquire) {
            return Err(BackendError::new("Recovery slices not set"));
        }
        if buf.len > buf.storage_len() {
            return Err(BackendError::new("Input buffer length exceeds data"));
        }
        if buf.len as u64 > self.shared.current_slice_size.load(Ordering::Relaxed) {
            return Err(BackendError::new("Input buffer too large"));
        }
        // a zero-size input is accepted but never completes - the C++
        // backend refcount never reaches zero so no InputDone event fires
        if buf.len == 0 {
            return Ok(AddResult::Accepted);
        }
        // report a dead worker as an error rather than Full forever -
        // pending never drains after a panic so staging never frees
        if self.shared.worker_dead.load(Ordering::Acquire) {
            return Err(BackendError::new("proc worker stopped"));
        }
        if !self.has_staging_room() {
            self.shared.perf_full_events.fetch_add(1, Ordering::Relaxed);
            return Ok(AddResult::Full(buf));
        }
        // enqueue for packing on the pack threads (see PackJob). The C++
        // backend packs inside addInput on its transfer thread, which is
        // likewise off the caller's critical path. Stage at the max
        // allocated slice size like C++ staging; the work loop additionally
        // clamps reads to packed.len() for grows after staging.
        let plen = packed_len(&*self.kernel, self.slice_size as usize);
        if self.pack_txs.is_empty() {
            return Err(BackendError::new("proc worker stopped"));
        }
        let seq = self.pack_seq;
        let direct = match self.direct_target_for_seq(seq) {
            DirectClaim::Disabled => None,
            DirectClaim::Busy => {
                self.shared.perf_full_events.fetch_add(1, Ordering::Relaxed);
                return Ok(AddResult::Full(buf));
            }
            DirectClaim::Target(t) => Some(t),
        };
        // count the job in-flight before enqueueing so end_input's drain
        // can never observe a premature zero. `pending` likewise increments
        // here rather than after packing: inputs waiting in the pack queue
        // still occupy memory, so they must count against the staging cap
        // immediately or the queue itself becomes an unbounded buffer.
        {
            let mut n = self.pack_sync.inflight.lock().unwrap();
            *n += 1;
        }
        self.shared.pending.fetch_add(1, Ordering::AcqRel);
        self.pack_seq = self.pack_seq.wrapping_add(1);
        // Interleave slots advance in 32-byte lane units, so adjacent lanes
        // share a 64-byte store line. Keep each adjacent pair on one pack
        // thread for direct staging; the copy still parallelises across
        // pairs without turning every line into a cross-core ping-pong.
        let slot = match direct.as_ref() {
            Some(t) => (t.lane / 2) % self.pack_txs.len(),
            None => (seq as usize) % self.pack_txs.len(),
        };
        if self.pack_txs[slot]
            .send(PackJob {
                buf,
                input_index,
                coeffs,
                token,
                plen,
                seq,
                direct,
            })
            .is_err()
        {
            self.shared.pending.fetch_sub(1, Ordering::AcqRel);
            let mut n = self.pack_sync.inflight.lock().unwrap();
            *n -= 1;
            if *n == 0 {
                self.pack_sync.cv.notify_all();
            }
            return Err(BackendError::new("proc worker stopped"));
        }
        Ok(AddResult::Accepted)
    }
}

impl GfProc for NativeGfProc {
    fn proc_id(&self) -> usize {
        self.proc_id
    }

    fn set_num_threads(&mut self, threads: i32) -> Result<i32> {
        // C++ setNumThreads(-1) means auto = hardware_concurrency
        let threads = if threads < 0 {
            auto_thread_count()
        } else {
            threads
        };
        self.shared.num_threads.store(threads, Ordering::Relaxed);
        Ok(threads)
    }

    fn set_current_slice_size(&mut self, slice_size: u64) -> Result<()> {
        if slice_size > self.slice_size {
            self.slice_size = slice_size;
        }
        self.shared
            .current_slice_size
            .store(slice_size, Ordering::Release);
        self.send(Cmd::SliceSize {
            alloc: slice_size,
            current: slice_size,
        })
    }

    fn set_recovery_slices(&mut self, exponents: Option<&[u16]>, count: usize) -> Result<()> {
        // validation order mirrors GfProc::SetRecoverySlices in src/gf.cc
        if self.shared.closed.load(Ordering::Acquire) {
            return Err(BackendError::new("Already closed"));
        }
        if count > 65534 {
            return Err(BackendError::new("Too many recovery indicies specified"));
        }
        if count < 1 {
            return Err(BackendError::new(
                "At least one recovery index must be supplied",
            ));
        }
        let mut exps = match exponents {
            Some(e) => e.to_vec(),
            // C++ default: all exponents = 1
            None => vec![1u16; count],
        };
        if exps.len() != count {
            exps.resize(count, 1);
        }
        if exps.iter().any(|&e| e > 65534) {
            return Err(BackendError::new("Invalid recovery index supplied"));
        }
        self.shared.exponents_set.store(true, Ordering::Release);
        self.shared.outputs_count.store(count, Ordering::Release);
        self.exponents = exps.clone();
        // a new recovery set marks a new processing round (multi-pass
        // reuse) - clear the end-input latch
        self.input_ended = false;
        self.send(Cmd::SyncRecovery {
            exponents: exps,
            count,
        })
    }

    fn free_mem(&mut self) -> Result<()> {
        self.send(Cmd::FreeMem)
    }

    fn add_input(&mut self, buf: SliceBuf, input_index: i32, token: u64) -> Result<AddResult> {
        // input_diff table covers blocks 0..32768 (C++ accepts u16 but the
        // table lookup requires < 32768)
        if !(0..32768).contains(&input_index) {
            return Err(BackendError::new("Input index out of range"));
        }
        let input_log = gfmat_input_log(input_index as u16);
        let coeffs = self
            .exponents
            .iter()
            .map(|&e| gfmat_coeff_from_log(input_log, e))
            .collect();
        self.stage_input(buf, input_index as i64, coeffs, token)
    }

    fn add_input_coeffs(
        &mut self,
        buf: SliceBuf,
        coeffs: Vec<u16>,
        token: u64,
    ) -> Result<AddResult> {
        // repair mode: coefficients are supplied directly by the inverted
        // recovery matrix, one per configured recovery output
        if coeffs.len() != self.exponents.len() {
            return Err(BackendError::new(
                "Coefficient count must match recovery output count",
            ));
        }
        self.stage_input(buf, -1, coeffs, token)
    }

    fn end_input(&mut self, token: u64) -> Result<()> {
        if self.shared.closed.load(Ordering::Acquire) {
            return Err(BackendError::new("Cannot end input after proc closed"));
        }
        // drain in-flight packing: every Input must reach the worker channel
        // before End. Pack jobs are counted in-flight at enqueue time, so a
        // zero here means their sends have completed; channel ordering then
        // guarantees the worker sees all inputs before this End.
        let mut n = self.pack_sync.inflight.lock().unwrap();
        while *n > 0 {
            n = self.pack_sync.cv.wait(n).unwrap();
        }
        drop(n);
        // A completed end epoch is a batch-boundary reset for fixed direct
        // staging. All earlier pack jobs have already been sent, so the
        // dispatch sequence can restart at zero without reordering anything;
        // channel order still places this End before any later input.
        {
            let mut disp = self.pack_dispatch.lock().unwrap();
            debug_assert!(disp.ready.is_empty());
            debug_assert_eq!(disp.next_seq, self.pack_seq);
            disp.next_seq = 0;
            self.pack_seq = 0;
        }
        self.send(Cmd::End { token })?;
        self.input_ended = true;
        Ok(())
    }

    fn get_output(&mut self, output_index: i32, out: SliceBuf, token: u64) -> Result<()> {
        if self.shared.closed.load(Ordering::Acquire) {
            return Err(BackendError::new("Cannot get output after proc closed"));
        }
        let idx = output_index as usize;
        if idx >= self.shared.outputs_count.load(Ordering::Acquire) {
            return Err(BackendError::new("Invalid output index"));
        }
        self.send(Cmd::Output {
            index: idx,
            out,
            token,
        })
    }

    fn set_progress(&mut self, on: bool) -> Result<()> {
        self.shared.progress_on.store(on, Ordering::Relaxed);
        Ok(())
    }

    fn info(&mut self) -> Result<GfInfo> {
        // report the loop tiling like C++ getChunkLen(): the configured
        // loopTileSize, or the kernel's idealChunkSize when auto (0) -
        // not the whole aligned region
        let ideal = crate::kernel::method_info(self.kernel.id()).target_chunk;
        let tile = if self.chunk_size > 0 {
            self.chunk_size as u64
        } else {
            ideal
        };
        Ok(GfInfo {
            cpu: Some(GfCpuInfo {
                threads: self.shared.num_threads.load(Ordering::Relaxed),
                method_desc: self.kernel.name().to_string(),
                chunk_size: tile,
                staging_count: self.staging_limit as u32,
                staging_size: self.input_batchsize as u64,
                alignment: self.kernel.alignment() as u32,
                stride: self.kernel.stride() as u64,
                slice_mem: self.aligned_size() as u64,
                num_output_slices: self.shared.outputs_count.load(Ordering::Relaxed) as i32,
            }),
            ocl: Vec::new(),
        })
    }

    fn close(&mut self) -> Result<()> {
        self.shared.closed.store(true, Ordering::Release);
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(Cmd::Close);
            drop(tx);
        }
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
        // sentinel for any stale waiter - a wait on a closed proc must
        // terminate rather than spin on an empty queue forever
        if let Ok(mut q) = self.queues.lock() {
            q.entry(self.proc_id)
                .or_default()
                .push_back(ProcEvent::Error {
                    token: 0,
                    message: "proc closed".into(),
                });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_arch = "aarch64")]
    #[test]
    fn aarch64_tile_matches_reference_distribution() {
        let k = crate::clmul_neon::ClmulNeon;
        assert_eq!(resolve_tile_len(&k, 0, 1024 * 1024, 12), 7968);
        assert_eq!(resolve_tile_len(&k, 0, 1024 * 1024, 32), 8192);
        assert_eq!(resolve_tile_len(&k, 4096, 1024 * 1024, 12), 4096);
    }

    #[test]
    fn smoke() {
        let q: EventQueues = Default::default();
        let cpu = CpuSpec {
            method: 0,
            input_batchsize: 1,
            input_minbatchsize: 1,
            chunk_size: 0,
            slice_offset: 0,
            slice_size: 0,
            flush_threads: 0,
        };
        let mut p = NativeGfProc::new(0, q.clone(), 64, Some(&cpu), 2).unwrap();
        p.set_recovery_slices(None, 3).unwrap();
        p.add_input(SliceBuf::new(vec![7u8; 64].into_boxed_slice(), 64), 0, 1)
            .unwrap();
        p.end_input(2).unwrap();
        // default exponents are all 1 -> coeff = g^(1*1) = 2 -> 2*input;
        // outputs are stored packed - read back through get_output, which
        // delivers the filled buffer via an OutputDone event
        let out = SliceBuf::new(vec![0u8; 64].into_boxed_slice(), 64);
        p.get_output(0, out, 9).unwrap();
        let mut events = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while events.len() < 3 && Instant::now() < deadline {
            if let Some(e) = p.wait_own_event(Duration::from_millis(50)) {
                events.push(e);
            }
        }
        assert_eq!(events.len(), 3);
        let mut saw = false;
        for e in events {
            if let ProcEvent::OutputDone { buf, .. } = e {
                assert_eq!(&buf.data[..8], &[14u8; 8]);
                saw = true;
            }
        }
        assert!(saw);
    }

    /// repair mode: coefficients supplied directly produce the GF linear
    /// combination of inputs, validated word-wise against gf16_mul
    #[test]
    fn add_input_coeffs_repair_roundtrip() {
        use crate::gf::gf16_mul;
        let q: EventQueues = Default::default();
        let cpu = CpuSpec {
            method: 0,
            input_batchsize: 1,
            input_minbatchsize: 1,
            chunk_size: 0,
            slice_offset: 0,
            slice_size: 0,
            flush_threads: 0,
        };
        let words = 32usize; // 64 bytes, some values triggering reduction
        let mut p = NativeGfProc::new(0, q.clone(), 64, Some(&cpu), 2).unwrap();
        p.set_recovery_slices(None, 2).unwrap();

        let input_a: Vec<u16> = (0..words)
            .map(|i| (i as u16).wrapping_mul(1117).wrapping_add(0x8001))
            .collect();
        let input_b: Vec<u16> = (0..words)
            .map(|i| (i as u16).wrapping_mul(3377).wrapping_add(3))
            .collect();
        let coeff_a = [0x1234u16, 0x9abc];
        let coeff_b = [0x5678u16, 0x0001];

        let bytes_of = |v: &[u16]| -> Vec<u8> {
            v.iter().flat_map(|w| w.to_le_bytes()).collect()
        };
        p.add_input_coeffs(
            SliceBuf::new(bytes_of(&input_a).into_boxed_slice(), words * 2),
            coeff_a.to_vec(),
            1,
        )
        .unwrap();
        p.add_input_coeffs(
            SliceBuf::new(bytes_of(&input_b).into_boxed_slice(), words * 2),
            coeff_b.to_vec(),
            2,
        )
        .unwrap();
        p.end_input(3).unwrap();

        // wrong coefficient count must error
        assert!(p
            .add_input_coeffs(
                SliceBuf::new(vec![0u8; 64].into_boxed_slice(), 64),
                vec![1u16],
                4,
            )
            .is_err());

        for out_idx in 0..2 {
            let out = SliceBuf::new(vec![0u8; words * 2].into_boxed_slice(), words * 2);
            p.get_output(out_idx, out, 10 + out_idx as u64).unwrap();
        }
        let mut outputs: Vec<Vec<u8>> = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while outputs.len() < 2 && Instant::now() < deadline {
            if let Some(ProcEvent::OutputDone { buf, .. }) =
                p.wait_own_event(Duration::from_millis(50))
            {
                outputs.push(buf.data[..buf.len].to_vec());
            }
        }
        assert_eq!(outputs.len(), 2);
        // outputs arrive in request order
        for out_idx in 0..2usize {
            let ca = coeff_a[out_idx];
            let cb = coeff_b[out_idx];
            for w in 0..words {
                let expect = gf16_mul(ca, input_a[w]) ^ gf16_mul(cb, input_b[w]);
                let got = u16::from_le_bytes([outputs[out_idx][w * 2], outputs[out_idx][w * 2 + 1]]);
                assert_eq!(got, expect, "output {} word {}", out_idx, w);
            }
        }
    }

    #[test]
    fn batched_multi_input_coeffs_roundtrip() {
        use crate::gf::gf16_mul;
        let q: EventQueues = Default::default();
        let cpu = CpuSpec {
            method: 0,
            input_batchsize: 4,
            input_minbatchsize: 1,
            chunk_size: 0,
            slice_offset: 0,
            slice_size: 0,
            flush_threads: 4,
        };
        let mut p = NativeGfProc::new(0, q.clone(), 96, Some(&cpu), 2).unwrap();
        p.set_recovery_slices(None, 2).unwrap();
        let specs: [(usize, u64, [u16; 2]); 4] = [
            (48, 0x1234, [0x1234, 0x9abc]),
            (35, 0x5678, [0x5678, 0x0001]),
            (16, 0x9abc, [0x0002, 0xffff]),
            (7, 0xdef0, [0x0000, 0x4000]),
        ];
        let inputs: Vec<Vec<u16>> = specs
            .iter()
            .map(|&(words, seed, _)| {
                let mut x = seed | 1;
                (0..words)
                    .map(|_| {
                        x ^= x << 13;
                        x ^= x >> 7;
                        x ^= x << 17;
                        (x >> 3) as u16
                    })
                    .collect()
            })
            .collect();
        for (i, input) in inputs.iter().enumerate() {
            let bytes: Vec<u8> = input.iter().flat_map(|w| w.to_le_bytes()).collect();
            p.add_input_coeffs(
                SliceBuf::new(bytes.into_boxed_slice(), input.len() * 2),
                specs[i].2.to_vec(),
                i as u64 + 1,
            )
            .unwrap();
        }
        p.end_input(5).unwrap();
        for out_idx in 0..2 {
            let out = SliceBuf::new(vec![0u8; 96].into_boxed_slice(), 96);
            p.get_output(out_idx, out, 10 + out_idx as u64).unwrap();
        }
        let mut outputs: Vec<Vec<u8>> = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while outputs.len() < 2 && Instant::now() < deadline {
            if let Some(ProcEvent::OutputDone { buf, .. }) =
                p.wait_own_event(Duration::from_millis(50))
            {
                outputs.push(buf.data[..buf.len].to_vec());
            }
        }
        assert_eq!(outputs.len(), 2);
        for out_idx in 0..2usize {
            for w in 0..48usize {
                let mut expect = 0u16;
                for (i, input) in inputs.iter().enumerate() {
                    if w < input.len() {
                        expect ^= gf16_mul(specs[i].2[out_idx], input[w]);
                    }
                }
                let got = u16::from_le_bytes([outputs[out_idx][w * 2], outputs[out_idx][w * 2 + 1]]);
                assert_eq!(got, expect, "output {} word {}", out_idx, w);
            }
        }
    }

    #[test]
    fn batched_multi_group_packed_roundtrip() {
        use crate::gf::gf16_mul;
        let q: EventQueues = Default::default();
        let cpu = CpuSpec {
            method: 0,
            input_batchsize: 20,
            input_minbatchsize: 1,
            chunk_size: 0,
            slice_offset: 0,
            slice_size: 0,
            flush_threads: 4,
        };
        let mut p = NativeGfProc::new(0, q.clone(), 96, Some(&cpu), 2).unwrap();
        p.set_recovery_slices(None, 3).unwrap();
        let inputs: Vec<Vec<u16>> = (0..20usize)
            .map(|i| {
                let words = 96usize / 2 - i * 2;
                let mut x = (0x2468 + i as u64 * 0x101) | 1;
                (0..words)
                    .map(|_| {
                        x ^= x << 13;
                        x ^= x >> 7;
                        x ^= x << 17;
                        (x >> 3) as u16
                    })
                    .collect()
            })
            .collect();
        let coeffs: Vec<[u16; 3]> = (0..20usize)
            .map(|i| {
                [
                    (0x100 + i as u32 * 0x2d3) as u16,
                    if i % 7 == 0 { 1 } else { (0x321 + i as u32 * 0x111) as u16 },
                    if i % 11 == 0 { 0 } else { (0x7001 + i as u32 * 0x77) as u16 },
                ]
            })
            .collect();
        for (i, input) in inputs.iter().enumerate() {
            let bytes: Vec<u8> = input.iter().flat_map(|w| w.to_le_bytes()).collect();
            p.add_input_coeffs(
                SliceBuf::new(bytes.into_boxed_slice(), input.len() * 2),
                coeffs[i].to_vec(),
                i as u64 + 1,
            )
            .unwrap();
        }
        p.end_input(21).unwrap();
        for out_idx in 0..3 {
            let out = SliceBuf::new(vec![0u8; 96].into_boxed_slice(), 96);
            p.get_output(out_idx, out, 30 + out_idx as u64).unwrap();
        }
        let mut outputs: Vec<Vec<u8>> = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while outputs.len() < 3 && Instant::now() < deadline {
            if let Some(ProcEvent::OutputDone { buf, .. }) =
                p.wait_own_event(Duration::from_millis(50))
            {
                outputs.push(buf.data[..buf.len].to_vec());
            }
        }
        assert_eq!(outputs.len(), 3);
        for out_idx in 0..3usize {
            for w in 0..48usize {
                let mut expect = 0u16;
                for (i, input) in inputs.iter().enumerate() {
                    if w < input.len() {
                        expect ^= gf16_mul(coeffs[i][out_idx], input[w]);
                    }
                }
                let got = u16::from_le_bytes([outputs[out_idx][w * 2], outputs[out_idx][w * 2 + 1]]);
                assert_eq!(got, expect, "output {} word {}", out_idx, w);
            }
        }
    }

    /// Many fixed-size batches plus a partial tail, sized to wrap the
    /// staging-frame ring (20 inputs per batch, two areas, 45 inputs).
    /// This is the shape direct staging must keep lane-stable across reuse;
    /// it is also a useful legacy packed-staging regression when the
    /// experiment is disabled.
    #[test]
    fn multi_batch_frame_reuse_roundtrip() {
        use crate::gf::gf16_mul;
        let q: EventQueues = Default::default();
        let cpu = CpuSpec {
            method: 0,
            input_batchsize: 20,
            input_minbatchsize: 1,
            chunk_size: 0,
            slice_offset: 0,
            slice_size: 0,
            flush_threads: 4,
        };
        let mut p = NativeGfProc::new(0, q.clone(), 96, Some(&cpu), 2).unwrap();
        p.set_recovery_slices(None, 3).unwrap();
        let ninputs = 45usize;
        let inputs: Vec<Vec<u16>> = (0..ninputs)
            .map(|i| {
                let words = match i % 5 {
                    0 => 48,
                    1 => 35,
                    2 => 17,
                    3 => 8,
                    _ => 3,
                };
                let mut x = (0x2468 + i as u64 * 0x101) | 1;
                (0..words)
                    .map(|_| {
                        x ^= x << 13;
                        x ^= x >> 7;
                        x ^= x << 17;
                        (x >> 3) as u16
                    })
                    .collect()
            })
            .collect();
        let coeffs: Vec<[u16; 3]> = (0..ninputs)
            .map(|i| {
                [
                    (0x100 + i as u32 * 0x2d3) as u16,
                    if i % 7 == 0 { 1 } else { (0x321 + i as u32 * 0x111) as u16 },
                    if i % 11 == 0 { 0 } else { (0x7001 + i as u32 * 0x77) as u16 },
                ]
            })
            .collect();
        for (i, input) in inputs.iter().enumerate() {
            let bytes: Vec<u8> = input.iter().flat_map(|w| w.to_le_bytes()).collect();
            let mut buf = SliceBuf::new(bytes.into_boxed_slice(), input.len() * 2);
            loop {
                match p.add_input_coeffs(buf, coeffs[i].to_vec(), i as u64 + 1).unwrap() {
                    AddResult::Accepted => break,
                    AddResult::Full(returned) => {
                        buf = returned;
                        let deadline = Instant::now() + Duration::from_secs(5);
                        while Instant::now() < deadline {
                            if p.wait_own_event(Duration::from_millis(10)).is_some() {
                                break;
                            }
                        }
                    }
                }
            }
        }
        p.end_input(99).unwrap();
        for out_idx in 0..3 {
            let out = SliceBuf::new(vec![0u8; 96].into_boxed_slice(), 96);
            p.get_output(out_idx, out, 100 + out_idx as u64).unwrap();
        }
        let mut outputs: Vec<Vec<u8>> = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while outputs.len() < 3 && Instant::now() < deadline {
            if let Some(ProcEvent::OutputDone { buf, .. }) =
                p.wait_own_event(Duration::from_millis(50))
            {
                outputs.push(buf.data[..buf.len].to_vec());
            }
        }
        assert_eq!(outputs.len(), 3);
        for out_idx in 0..3usize {
            for w in 0..48usize {
                let mut expect = 0u16;
                for (i, input) in inputs.iter().enumerate() {
                    if w < input.len() {
                        expect ^= gf16_mul(coeffs[i][out_idx], input[w]);
                    }
                }
                let got = u16::from_le_bytes([outputs[out_idx][w * 2], outputs[out_idx][w * 2 + 1]]);
                assert_eq!(got, expect, "output {} word {}", out_idx, w);
            }
        }
    }

    /// input_index indexes a 32768-entry gf matrix - values >= 32768 must
    /// error, not panic the worker mid-coefficient-lookup
    #[test]
    fn input_index_out_of_range_errors() {
        let q: EventQueues = Default::default();
        let cpu = CpuSpec {
            method: 0,
            input_batchsize: 1,
            input_minbatchsize: 1,
            chunk_size: 0,
            slice_offset: 0,
            slice_size: 0,
            flush_threads: 0,
        };
        let mut p = NativeGfProc::new(0, q.clone(), 64, Some(&cpu), 2).unwrap();
        p.set_recovery_slices(None, 3).unwrap();
        let mk = || SliceBuf::new(vec![1u8; 64].into_boxed_slice(), 64);
        assert!(p.add_input(mk(), 32768, 1).is_err());
        assert!(p.add_input(mk(), 40000, 2).is_err());
        // the boundary value is still valid
        assert!(matches!(
            p.add_input(mk(), 32767, 3).unwrap(),
            AddResult::Accepted
        ));
    }

    /// set_recovery_slices mirrors the C++ addon validation: more than
    /// 65534 outputs, zero outputs or an exponent above 65534 are rejected
    /// before any state mutates. `parpar -r 65535` reaches the first of
    /// these through the CLI (the solver only bounds count+offset at 65535).
    #[test]
    fn recovery_slice_count_validation() {
        let q: EventQueues = Default::default();
        let cpu = CpuSpec {
            method: 0,
            input_batchsize: 1,
            input_minbatchsize: 1,
            chunk_size: 0,
            slice_offset: 0,
            slice_size: 0,
            flush_threads: 0,
        };
        let mk = || NativeGfProc::new(0, q.clone(), 64, Some(&cpu), 2).unwrap();

        let mut p = mk();
        let err = p.set_recovery_slices(None, 65535).unwrap_err();
        assert_eq!(err.message, "Too many recovery indicies specified");
        // rejected before mutating: a valid set still succeeds afterwards
        p.set_recovery_slices(None, 3).unwrap();

        let mut p = mk();
        let err = p.set_recovery_slices(None, 0).unwrap_err();
        assert_eq!(err.message, "At least one recovery index must be supplied");

        let mut p = mk();
        let err = p.set_recovery_slices(Some(&[1, 65535]), 2).unwrap_err();
        assert_eq!(err.message, "Invalid recovery index supplied");

        // boundaries either side are accepted: count 65534, exponent 65534
        let mut p = mk();
        p.set_recovery_slices(None, 65534).unwrap();
        let mut p = mk();
        p.set_recovery_slices(Some(&[65534]), 1).unwrap();
    }

    /// add_input with a buf.len larger than the slice size must error
    /// before prepare() can slice out of bounds
    #[test]
    fn oversized_input_errors() {
        let q: EventQueues = Default::default();
        let cpu = CpuSpec {
            method: 0,
            input_batchsize: 1,
            input_minbatchsize: 1,
            chunk_size: 0,
            slice_offset: 0,
            slice_size: 0,
            flush_threads: 0,
        };
        let mut p = NativeGfProc::new(0, q.clone(), 64, Some(&cpu), 2).unwrap();
        p.set_recovery_slices(None, 3).unwrap();
        assert!(p
            .add_input(SliceBuf::new(vec![1u8; 128].into_boxed_slice(), 128), 0, 1)
            .is_err());
        // buf.len exceeding buf.data.len() is invalid too (constructed
        // manually - SliceBuf::new debug_asserts against it)
        assert!(p
            .add_input(
                SliceBuf::new_unchecked(vec![1u8; 32].into_boxed_slice(), 64),
                0,
                2
            )
            .is_err());
    }

    /// Chunked generation only feeds inputs with real bytes; a chunk pass
    /// where every file ends before chunk_offset sees no adds at all. Its
    /// outputs must read as zeros - outputs_flat still holds the previous
    /// pass's accumulation, and returning it rewrites pass-0 data at the
    /// new chunk offset (JS oracle caught this as stale recovery data).
    #[test]
    fn empty_round_output_is_zero() {
        let q: EventQueues = Default::default();
        let cpu = CpuSpec {
            method: 0,
            input_batchsize: 1,
            input_minbatchsize: 1,
            chunk_size: 0,
            slice_offset: 0,
            slice_size: 0,
            flush_threads: 0,
        };
        let mut p = NativeGfProc::new(0, q.clone(), 64, Some(&cpu), 2).unwrap();
        p.set_recovery_slices(None, 2).unwrap();
        // emulated targets (SDE) run the worker far slower than the 50ms
        // poll granularity - wait against a total deadline, not per-poll
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut next_out = |p: &NativeGfProc| loop {
            match p.wait_own_event(Duration::from_millis(50)) {
                Some(e @ ProcEvent::OutputDone { .. }) => return e,
                _ => assert!(Instant::now() < deadline, "timed out"),
            }
        };
        let mut drain = |p: &NativeGfProc| loop {
            match p.wait_own_event(Duration::from_millis(50)) {
                Some(ProcEvent::Ended { .. }) => return,
                _ => assert!(Instant::now() < deadline, "timed out"),
            }
        };
        // round 1: real input, output must be nonzero
        p.add_input(SliceBuf::new(vec![7u8; 64].into_boxed_slice(), 64), 0, 1)
            .unwrap();
        p.end_input(2).unwrap();
        drain(&p);
        let out = SliceBuf::new(vec![0u8; 64].into_boxed_slice(), 64);
        p.get_output(0, out, 3).unwrap();
        match next_out(&p) {
            ProcEvent::OutputDone { buf, cksum_valid, .. } => {
                assert!(buf.data.iter().any(|&b| b != 0));
                assert!(cksum_valid);
            }
            _ => unreachable!(),
        }
        // round 2: end with no adds -> outputs must read as zeros, still
        // checksum-valid (empty pass is not corruption)
        p.end_input(4).unwrap();
        drain(&p);
        let out = SliceBuf::new(vec![0u8; 64].into_boxed_slice(), 64);
        p.get_output(0, out, 5).unwrap();
        match next_out(&p) {
            ProcEvent::OutputDone { buf, cksum_valid, .. } => {
                assert!(buf.data.iter().all(|&b| b == 0));
                assert!(cksum_valid);
            }
            _ => unreachable!(),
        }
    }

    /// get_output after free_mem must not panic - C++ returns a zeroed
    /// buffer with cksum_valid=false semantics
    #[test]
    fn output_after_free_mem_no_panic() {
        let q: EventQueues = Default::default();
        let cpu = CpuSpec {
            method: 0,
            input_batchsize: 1,
            input_minbatchsize: 1,
            chunk_size: 0,
            slice_offset: 0,
            slice_size: 0,
            flush_threads: 0,
        };
        let mut p = NativeGfProc::new(0, q.clone(), 64, Some(&cpu), 2).unwrap();
        p.set_recovery_slices(None, 3).unwrap();
        p.free_mem().unwrap();
        let out = SliceBuf::new(vec![0u8; 64].into_boxed_slice(), 64);
        p.get_output(0, out, 7).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match p.wait_own_event(Duration::from_millis(50)) {
                Some(ProcEvent::OutputDone { cksum_valid, .. }) => {
                    assert!(!cksum_valid);
                    break;
                }
                Some(ProcEvent::Error { message, .. }) => {
                    panic!("unexpected error: {}", message)
                }
                _ => assert!(Instant::now() < deadline, "timed out"),
            }
        }
    }
}
