//! Runtime-compiled XOR kernel (method 18 semantics): coefficient-specific
//! straight-line x86-64 code emitted into an executable pool.
//!
//! Why this exists: on cores with a slow pshufb (Bonnell/Silvermont Atoms,
//! AMD cat cores) the nibble-shuffle kernel is a dead end - par2cmdline-turbo
//! detects those and pretends SSSE3 doesn't exist, because its XOR-JIT is
//! ~3x faster (measured Atom N2800, cache-hot single-thread: jit 2.08 GB/s
//! vs shuffle 0.69). The win comes from straight-line register/memory-operand
//! pxor with zero interpretation overhead; any data-driven loop (bit-scan,
//! switch ladder) pays several scalar ops per xor and lands back at shuffle
//! speed. The bit-plane layout, deps math and prepare/finish are shared with
//! the static XorSse kernel - this module only replaces the multiply core.
//!
//! v1 emits the naive schedule (one accumulator, memory-operand xors, no
//! common-subexpression elimination) - even that measures within noise of
//! the C++ jit end to end, because pxor-with-memory-operand is cheap and the
//! killed costs were the loop/branch/indexing overheads.

#![cfg(target_arch = "x86_64")]

use crate::xor_sse::make_deps;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// Emit helper over a byte buffer with x86 modrm/sib encoding for the small
/// instruction set the schedule needs. Only rsi/rdi are ever base registers,
/// so no SIB or rbp-mod00 special cases exist.
struct Emit {
    buf: Vec<u8>,
}

impl Emit {
    fn new() -> Self {
        Emit { buf: Vec::with_capacity(2048) }
    }
    fn bytes(&mut self, bs: &[u8]) {
        self.buf.extend_from_slice(bs);
    }
    /// modrm + displacement for [base + disp]; reg is the opcode/reg field.
    /// base must be rsi(6), rdi(7) or rdx(2) - never rsp/r12/rbp/r13.
    fn modrm_mem(&mut self, reg: u8, base: u8, disp: i32) {
        if disp == 0 {
            self.buf.push((reg << 3) | base); // mod=00
        } else if (-128..=127).contains(&disp) {
            self.buf.push(0x40 | (reg << 3) | base); // mod=01
            self.buf.push(disp as u8);
        } else {
            self.buf.push(0x80 | (reg << 3) | base); // mod=10
            self.buf.extend_from_slice(&disp.to_le_bytes());
        }
    }
    /// movdqu xmm0, [rdi + disp]
    fn load_dst(&mut self, disp: i32) {
        self.bytes(&[0xf3, 0x0f, 0x6f]);
        self.modrm_mem(0, 7, disp);
    }
    /// movdqu [rdi + disp], xmm0
    fn store_dst(&mut self, disp: i32) {
        self.bytes(&[0xf3, 0x0f, 0x7f]);
        self.modrm_mem(0, 7, disp);
    }
    /// modrm for [base + disp] with explicit xmm reg field - same encoding
    /// as modrm_mem, named for clarity at call sites mixing xmm0/1.
    fn modrm_mem_reg(&mut self, reg: u8, base: u8, disp: i32) {
        self.modrm_mem(reg, base, disp);
    }
    /// xorps xmmR, [rsi + disp]
    fn xor_src_reg(&mut self, reg: u8, disp: i32) {
        self.bytes(&[0x0f, 0x57]);
        self.modrm_mem(reg, 6, disp);
    }
    /// xorps xmm0, [rsi + disp]
    fn xor_src(&mut self, disp: i32) {
        self.bytes(&[0x0f, 0x57]);
        self.modrm_mem(0, 6, disp);
    }
    /// prefetcht0 [base + disp] - 0F 18 /1
    fn prefetch_t0(&mut self, base: u8, disp: i32) {
        self.bytes(&[0x0f, 0x18]);
        self.modrm_mem(1, base, disp);
    }
    /// REX prefix byte for an instruction with xmm reg/rm operands:
    /// bit2 (R) extends the reg field, bit0 (B) extends the rm field.
    /// Only needed for xmm8-15.
    fn rex(reg: u8, rm: u8) -> Option<u8> {
        let r = (reg >> 3) & 1;
        let b = (rm >> 3) & 1;
        if r == 0 && b == 0 {
            None
        } else {
            Some(0x40 | (r << 2) | b)
        }
    }
    /// movdqa xmmR, [rsi + disp] - input rows are 16-aligned by contract
    fn load_src_reg(&mut self, reg: u8, disp: i32) {
        self.bytes(&[0x66]);
        if let Some(rx) = Self::rex(reg, 6) {
            self.buf.push(rx);
        }
        self.bytes(&[0x0f, 0x6f]);
        self.modrm_mem(reg & 7, 6, disp);
    }
    /// movdqa xmmR, [rdi + disp] - dst rows are 16-aligned by construction
    /// (stride 256), matching the reference jit: on Core 2 the aligned forms
    /// avoid the unaligned-move penalty even when the address is in fact
    /// aligned
    fn load_dst_reg(&mut self, reg: u8, disp: i32) {
        self.bytes(&[0x66]);
        if let Some(rx) = Self::rex(reg, 7) {
            self.buf.push(rx);
        }
        self.bytes(&[0x0f, 0x6f]);
        self.modrm_mem(reg & 7, 7, disp);
    }
    /// movdqa [rdi + disp], xmmR
    fn store_dst_reg(&mut self, reg: u8, disp: i32) {
        self.bytes(&[0x66]);
        if let Some(rx) = Self::rex(reg, 7) {
            self.buf.push(rx);
        }
        self.bytes(&[0x0f, 0x7f]);
        self.modrm_mem(reg & 7, 7, disp);
    }
    /// xorps xmmA, xmmB (register-register)
    fn xor_reg_reg(&mut self, a: u8, b: u8) {
        if let Some(rx) = Self::rex(a, b) {
            self.buf.push(rx);
        }
        self.bytes(&[0x0f, 0x57, 0xc0 | ((a & 7) << 3) | (b & 7)]);
    }
    /// xorps xmmA, xmmB where the move part of an initialisation wants the
    /// accumulator loaded from a register rather than memory
    fn mov_reg_reg(&mut self, a: u8, b: u8) {
        // movdqa xmmA, xmmB: 66 0F 6F /r
        self.bytes(&[0x66]);
        if let Some(rx) = Self::rex(a, b) {
            self.buf.push(rx);
        }
        self.bytes(&[0x0f, 0x6f, 0xc0 | ((a & 7) << 3) | (b & 7)]);
    }
    /// xorps xmmR, [rsi + disp]
    fn xor_src_xreg(&mut self, reg: u8, disp: i32) {
        if let Some(rx) = Self::rex(reg, 6) {
            self.buf.push(rx);
        }
        self.bytes(&[0x0f, 0x57]);
        self.modrm_mem(reg & 7, 6, disp);
    }
    /// pxor xmmA, xmmB (register-register, integer domain)
    fn pxor_reg_reg(&mut self, a: u8, b: u8) {
        self.bytes(&[0x66]);
        if let Some(rx) = Self::rex(a, b) {
            self.buf.push(rx);
        }
        self.bytes(&[0x0f, 0xef, 0xc0 | ((a & 7) << 3) | (b & 7)]);
    }
    /// movaps xmmR, [rdi + disp] - fp-domain aligned dst load
    fn load_dst_reg_aps(&mut self, reg: u8, disp: i32) {
        if let Some(rx) = Self::rex(reg, 7) {
            self.buf.push(rx);
        }
        self.bytes(&[0x0f, 0x28]);
        self.modrm_mem(reg & 7, 7, disp);
    }
    /// movaps [rdi + disp], xmmR
    fn store_dst_reg_aps(&mut self, reg: u8, disp: i32) {
        if let Some(rx) = Self::rex(reg, 7) {
            self.buf.push(rx);
        }
        self.bytes(&[0x0f, 0x29]);
        self.modrm_mem(reg & 7, 7, disp);
    }
    /// movaps xmmR, [rsi + disp] - fp-domain aligned src load
    fn load_src_reg_aps(&mut self, reg: u8, disp: i32) {
        if let Some(rx) = Self::rex(reg, 6) {
            self.buf.push(rx);
        }
        self.bytes(&[0x0f, 0x28]);
        self.modrm_mem(reg & 7, 6, disp);
    }
    /// movaps xmmA, xmmB
    fn mov_reg_reg_aps(&mut self, a: u8, b: u8) {
        if let Some(rx) = Self::rex(a, b) {
            self.buf.push(rx);
        }
        self.bytes(&[0x0f, 0x28, 0xc0 | ((a & 7) << 3) | (b & 7)]);
    }
    /// pxor xmmR, [rsi + disp] (integer domain)
    fn pxor_src_xreg(&mut self, reg: u8, disp: i32) {
        self.bytes(&[0x66]);
        if let Some(rx) = Self::rex(reg, 6) {
            self.buf.push(rx);
        }
        self.bytes(&[0x0f, 0xef]);
        self.modrm_mem(reg & 7, 6, disp);
    }
    fn pos(&self) -> usize {
        self.buf.len()
    }
    fn patch_rel32(&mut self, at: usize, target: usize) {
        let rel = (target as i64 - (at as i64 + 4)) as i32;
        self.buf[at..at + 4].copy_from_slice(&rel.to_le_bytes());
    }
}

// Windows x64 passes integer args in rcx/rdx/r8 and treats rdi/rsi as
// callee-saved, where SysV passes them in rdi/rsi/rdx with no preservation
// duty. The kernel body is written against the SysV register assignment,
// so on Windows a prologue shim moves the args over and preserves rdi/rsi,
// with matching pops before ret. xmm0/1 are scratch on both ABIs.
#[cfg(windows)]
fn emit_prologue(e: &mut Emit) {
    e.bytes(&[
        0x57, // push rdi
        0x56, // push rsi
        0x48, 0x89, 0xcf, // mov rdi, rcx
        0x48, 0x89, 0xd6, // mov rsi, rdx
        0x4c, 0x89, 0xc2, // mov rdx, r8
        // xmm6-15 are callee-saved on Windows x64 and the register-resident
        // schedule uses all of them: spill to a scratch frame (movdqu - no
        // alignment assumptions about rsp)
        0x48, 0x81, 0xec, 0xa8, 0x00, 0x00, 0x00, // sub rsp, 168
    ]);
    for n in 0..10u8 {
        let xmm = 6 + n;
        // movdqu [rsp + n*16], xmm(6+n): F3 REX.R? 0F 7F modrm sib
        e.bytes(&[0xf3]);
        if let Some(rx) = Emit::rex(xmm, 4) {
            e.bytes(&[rx]);
        }
        e.bytes(&[0x0f, 0x7f]);
        // modrm: mod=01 disp8, reg=xmm low3, rm=100 (rsp) + sib 0x24
        e.bytes(&[0x44 | ((xmm & 7) << 3), 0x24, (n * 16) as u8]);
    }
}
#[cfg(not(windows))]
fn emit_prologue(_e: &mut Emit) {}

#[cfg(windows)]
fn emit_epilogue(e: &mut Emit) {
    for n in 0..10u8 {
        let xmm = 6 + n;
        // movdqu xmm(6+n), [rsp + n*16]
        e.bytes(&[0xf3]);
        if let Some(rx) = Emit::rex(xmm, 4) {
            e.bytes(&[rx]);
        }
        e.bytes(&[0x0f, 0x6f]);
        e.bytes(&[0x44 | ((xmm & 7) << 3), 0x24, (n * 16) as u8]);
    }
    e.bytes(&[
        0x48, 0x81, 0xc4, 0xa8, 0x00, 0x00, 0x00, // add rsp, 168
        0x5e, // pop rsi
        0x5f, // pop rdi
    ]);
}
#[cfg(not(windows))]
fn emit_epilogue(_e: &mut Emit) {}

/// Generate the per-coefficient block loop. Signature matches
/// `extern "C" fn(dst: *mut u8, src: *const u8, len: usize)`:
/// processes floor(len/256) packed blocks, src must be 16-aligned.
fn generate(coeff: u16, add: bool) -> Vec<u8> {
    let deps = make_deps(coeff);

    // v3 schedule, after disassembling the reference implementation's jit
    // on the target hardware:
    // - input memory rows 0-13 live in xmm2-15 for the whole block; rows
    //   14/15 (dep bits 1/0) stay memory-resident. The naive memory-operand
    //   schedule re-loads every input row once per use (~8x per block) -
    //   144+ loads per 256B block made the kernel load-port-bound (Core 2
    //   E7500 production measurement: 5.96G loads vs turbo's 2.83G for the
    //   same work)
    // - two output rows interleave in xmm0/xmm1: the per-row xor chains are
    //   serially dependent, and dual chains give the OoO core independent
    //   work without the register cost of full row parallelism
    // - rsi/rdi are biased by +128 at entry so the 256-byte block window
    //   [-128,+127] encodes in disp8 - halving the memory-operand
    //   instruction bytes, exactly the trick the reference documents in its
    //   jit epilogue comments
    // Input memory row N corresponds to dep bit (15-N): xmm2 holds row 0
    // (dep bit 15) ... xmm15 holds row 13 (dep bit 2). Dep bits 1/0 xor
    // straight from memory rows 14/15.
    let mut e = Emit::new();
    emit_prologue(&mut e);
    // shr rdx, 8  (blocks = len / 256)
    e.bytes(&[0x48, 0xc1, 0xea, 0x08]);
    // jz end (near) - placeholder rel32
    e.bytes(&[0x0f, 0x84]);
    let jz_at = e.pos();
    e.bytes(&[0, 0, 0, 0]);
    // bias src/dst by +128: memory rows sit at displacements -128..+112.
    // imm32 form required: +128 does not fit a sign-extended imm8 (0x83
    // with byte 0x80 decodes as -128 - the exact bug this comment now
    // documents)
    e.bytes(&[0x48, 0x81, 0xc6, 0x80, 0x00, 0x00, 0x00]); // add rsi, 128
    e.bytes(&[0x48, 0x81, 0xc7, 0x80, 0x00, 0x00, 0x00]); // add rdi, 128
    // align loop entry to 16: in-order cores fetch in aligned chunks and a
    // straddling entry costs decode slots every iteration
    while e.pos() & 15 != 0 {
        e.bytes(&[0x90]);
    }
    let loop_start = e.pos();
    // software prefetch: on in-order cores a streaming miss stalls the whole
    // pipeline; one block of src + dst ~1KiB ahead (measured optimum on both
    // Bonnell and Penryn - 4KiB+ measurably hurts, zero is worse)
    if std::env::var("XORJIT_NO_PF").is_err() {
        for line in 0..4 {
            e.prefetch_t0(6, 1024 - 128 + line * 64); // rsi (src)
        }
        for line in 0..4 {
            e.prefetch_t0(7, 1024 - 128 + line * 64); // rdi (dst)
        }
    }
    // input memory rows 0-12 -> xmm3-15 (row n at displacement n*16 - 128,
    // row N feeds dep bit 15-N). bits 0/1/2 stay memory-resident on rows
    // 15/14/13. xmm2 is reserved for the shared-term temp of the row-pair
    // CSE - the reference implementation's register layout exactly
    for row in 0..13u8 {
        e.load_src_reg(row + 3, (row as i32) * 16 - 128);
    }
    // dep bit i in 3..16 lives in xmm(3 + 15 - i) = xmm(18-i); bits 0/1/2 xor
    // straight from memory rows 15/14/13
    let reg_of = |i: usize| (18 - i) as u8;
    // output rows in pairs interleaved across xmm0/xmm1. Output memory row
    // for output bit k is (15-k) at displacement (15-k)*16 - 128.
    // greedy row clustering: rows are independent bitplanes, so emission
    // order is free - sequence them so adjacent rows share as many input
    // deps as possible, maximising the pair-CSE intersection (worth ~8%
    // xors over natural order in simulation)
    let mut order: Vec<usize> = Vec::with_capacity(16);
    {
        let mut remaining: Vec<usize> = (0..16).collect();
        let mut cur = remaining.remove(0);
        order.push(cur);
        while !remaining.is_empty() {
            let mut best_pos = 0;
            let mut best_shared = 0u32;
            for (pos, &r) in remaining.iter().enumerate() {
                let shared = deps[cur] & deps[r];
                if shared > best_shared || best_shared == 0 && pos == 0 {
                    if (shared.count_ones(), pos) >= (best_shared.count_ones(), usize::MAX) || best_shared == 0 && pos == 0 {
                        // select by popcount of the intersection
                    }
                    // simple popcount comparison handled below
                }
                if shared.count_ones() > best_shared.count_ones() || best_shared == 0 && pos == 0 {
                    best_pos = pos;
                    best_shared = shared;
                }
            }
            cur = remaining.remove(best_pos);
            order.push(cur);
        }
    }
    let mut kpos = 0usize;
    while kpos < 16 {
        let k = order[kpos];
        if deps[k] == 0 {
            // constant-zero output row: mul clears it, muladd leaves dst
            if !add {
                e.xor_reg_reg(0, 0);
                let out_disp = ((15 - k) * 16) as i32 - 128;
                e.store_dst_reg(0, out_disp);
            }
            kpos += 1;
            continue;
        }
        let pair = kpos + 1 < 16 && deps[order[kpos + 1]] != 0;
        let rows: Vec<usize> = if pair {
            vec![k, order[kpos + 1]]
        } else {
            vec![k]
        };
        // pair-shared subexpressions (the reference implementation's xmm2
        // trick): input rows both chains need are xored into xmm2 once and
        // consumed as a single term per chain. Saves |shared|-2 xors per
        // pair and, more importantly on a latency-sensitive core, shortens
        // both serial chains by |shared|-1 steps each
        let shared = if pair { deps[rows[0]] & deps[rows[1]] } else { 0 };
        let use_shared = pair && shared.count_ones() >= 2;
        let mut masks: Vec<u32> = rows
            .iter()
            .map(|&r| if use_shared { deps[r] & !shared } else { deps[r] })
            .collect();
        // initialise accumulators
        for ridx in 0..rows.len() {
            let acc = ridx as u8;
            if add {
                let out_disp = ((15 - rows[ridx]) * 16) as i32 - 128;
                e.load_dst_reg(acc, out_disp);
            } else if masks[ridx] != 0 {
                let i = masks[ridx].trailing_zeros() as usize;
                if i < 3 {
                    e.load_src_reg(acc, ((15 - i) * 16) as i32 - 128);
                } else {
                    e.mov_reg_reg(acc, reg_of(i));
                }
                masks[ridx] &= masks[ridx] - 1;
            } else {
                // mul with all deps shared: zero-init, the shared term accumulates
                e.xor_reg_reg(acc, acc);
            }
        }
        // build the shared term in xmm2 (integer domain, matching the
        // reference): first shared row moves in, the rest xor
        if use_shared {
            let mut sm = shared;
            let i = sm.trailing_zeros() as usize;
            if i < 3 {
                e.load_src_reg(2, ((15 - i) * 16) as i32 - 128);
            } else {
                e.mov_reg_reg(2, reg_of(i));
            }
            sm &= sm - 1;
            while sm != 0 {
                let i = sm.trailing_zeros() as usize;
                if i < 3 {
                    e.pxor_src_xreg(2, ((15 - i) * 16) as i32 - 128);
                } else {
                    e.pxor_reg_reg(2, reg_of(i));
                }
                sm &= sm - 1;
            }
        }
        // interleave the chains round-robin until all drain. Chain 0 xors
        // in the fp domain (xorps), chain 1 in the integer domain (pxor) -
        // the reference implementation's disassembly alternates domains per
        // chain, and on Penryn-class cores the two logic flavors issue on
        // different ports, so the mix issues wider than either alone
        loop {
            let mut progress = false;
            for ridx in 0..rows.len() {
                if masks[ridx] != 0 {
                    let i = masks[ridx].trailing_zeros() as usize;
                    let acc = ridx as u8;
                    let int_domain = ridx == 1;
                    if i < 3 {
                        let disp = ((15 - i) * 16) as i32 - 128;
                        if int_domain {
                            e.pxor_src_xreg(acc, disp);
                        } else {
                            e.xor_src_xreg(acc, disp);
                        }
                    } else if int_domain {
                        e.pxor_reg_reg(acc, reg_of(i));
                    } else {
                        e.xor_reg_reg(acc, reg_of(i));
                    }
                    masks[ridx] &= masks[ridx] - 1;
                    progress = true;
                }
            }
            if !progress {
                break;
            }
        }
        if use_shared {
            e.xor_reg_reg(0, 2);
            if rows.len() > 1 {
                e.pxor_reg_reg(1, 2);
            }
        }
        for ridx in 0..rows.len() {
            let out_disp = ((15 - rows[ridx]) * 16) as i32 - 128;
            e.store_dst_reg(ridx as u8, out_disp);
        }
        kpos += rows.len();
    }
    // -- loop tail: advance to next block (bias included in the 256 step)
    e.bytes(&[0x48, 0x81, 0xc6]);
    e.bytes(&256i32.to_le_bytes());
    e.bytes(&[0x48, 0x81, 0xc7]);
    e.bytes(&256i32.to_le_bytes());
    // dec rdx; jnz loop_start
    e.bytes(&[0x48, 0xff, 0xca]);
    e.bytes(&[0x0f, 0x85]);
    let jnz_at = e.pos();
    e.bytes(&[0, 0, 0, 0]);
    e.patch_rel32(jnz_at, loop_start);
    let end = e.pos();
    emit_epilogue(&mut e);
    e.buf.push(0xc3); // ret
    e.patch_rel32(jz_at, end);
    e.buf
}


/// Generate the joint packed multiply-accumulate for one interleave group:
/// `extern "C" fn(dst, region, len)` processes floor(len/256) output blocks,
/// each block accumulating `width` interleaved inputs in a single dst pass.
/// Input k's block-j bytes sit at region[256*(k + width*j)..+256] - within
/// one loop iteration input k row r is the fixed displacement 256*k + 16*r
/// off rsi, so all addressing is immediate and the source walk is a single
/// contiguous stream (the prefetcher-friendly layout the whole packed
/// design exists for). dst is always accumulated (packed mode pre-zeroes
/// the first pass) and must be 16-aligned, as must region.
fn generate_joint(coeffs: &[u16]) -> Vec<u8> {
    let width = coeffs.len();
    let deps: Vec<[u32; 16]> = coeffs.iter().map(|&c| make_deps(c)).collect();
    let stride = 256 * width;

    let mut e = Emit::new();
    emit_prologue(&mut e);
    // shr rdx, 8  (blocks = len / 256)
    e.bytes(&[0x48, 0xc1, 0xea, 0x08]);
    e.bytes(&[0x0f, 0x84]);
    let jz_at = e.pos();
    e.bytes(&[0, 0, 0, 0]);
    while e.pos() & 15 != 0 {
        e.bytes(&[0x90]);
    }
    let loop_start = e.pos();
    // contiguous source stream: prefetch two iterations ahead line-by-line;
    // dst is a sequential RMW stream like the single-input jit
    let pf_lines = (stride / 64).min(16);
    for line in 0..pf_lines {
        e.prefetch_t0(6, (2 * stride + line * 64) as i32);
    }
    for line in 0..4 {
        e.prefetch_t0(7, 1024 + line * 64);
    }
    let mut k = 0usize;
    while k < 16 {
        // per output bit k: xor list of (input, displacement) contributions
        let build = |bit: usize| -> Vec<i32> {
            let mut v = Vec::new();
            for inp in 0..width {
                let mut m = deps[inp][bit];
                while m != 0 {
                    let i = m.trailing_zeros() as usize;
                    v.push((256 * inp + (15 - i) * 16) as i32);
                    m &= m - 1;
                }
            }
            v
        };
        let pair = k + 1 < 16;
        let mut lists = [build(k), if pair { build(k + 1) } else { Vec::new() }];
        let rows = [(15 - k) as i32 * 16, (15 - k - 1) as i32 * 16];
        let chains = if pair { 2 } else { 1 };
        // init accumulators from dst (packed mode is always accumulate)
        for c in 0..chains {
            e.bytes(&[0xf3, 0x0f, 0x6f]);
            e.modrm_mem_reg(c as u8, 7, rows[c]);
        }
        // round-robin the two chains: independent dependency streams fill
        // Bonnell's second pipe
        loop {
            let mut progress = false;
            for c in 0..chains {
                if !lists[c].is_empty() {
                    let d = lists[c].remove(0);
                    e.xor_src_reg(c as u8, d);
                    progress = true;
                }
            }
            if !progress {
                break;
            }
        }
        for c in 0..chains {
            e.bytes(&[0xf3, 0x0f, 0x7f]);
            e.modrm_mem_reg(c as u8, 7, rows[c]);
        }
        k += chains;
    }
    // add rsi, stride / add rdi, 256
    e.bytes(&[0x48, 0x81, 0xc6]);
    e.bytes(&(stride as i32).to_le_bytes());
    e.bytes(&[0x48, 0x81, 0xc7]);
    e.bytes(&256i32.to_le_bytes());
    e.bytes(&[0x48, 0xff, 0xca]);
    e.bytes(&[0x0f, 0x85]);
    let jnz_at = e.pos();
    e.bytes(&[0, 0, 0, 0]);
    e.patch_rel32(jnz_at, loop_start);
    let end = e.pos();
    emit_epilogue(&mut e);
    e.buf.push(0xc3);
    e.patch_rel32(jz_at, end);
    e.buf
}

struct Pool {
    base: *mut u8,
    len: usize,
    used: usize,
}

unsafe impl Send for Pool {}

struct JitCache {
    pools: Vec<Pool>,
    map: HashMap<u64, *const u8>,
    joint_map: HashMap<Box<[u16]>, *const u8>,
    broken: bool,
}

unsafe impl Send for JitCache {}

fn jit_cache() -> &'static Mutex<JitCache> {
    static CACHE: OnceLock<Mutex<JitCache>> = OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(JitCache {
            pools: Vec::new(),
            map: HashMap::new(),
            joint_map: HashMap::new(),
            broken: false,
        })
    })
}

const POOL_SIZE: usize = 1 << 20;
// cap total jit memory: pool memory is never reclaimed, so bound the
// pathology. The accumulate-only scheme keeps the whole u16 coefficient
// domain under ~48 MiB of emitted code, so this cap fits every possible
// coefficient blob plus joint-blob test usage without ever turning the
// kernel permanently scalar.
const POOL_MAX_TOTAL: usize = 64 << 20;

#[cfg(unix)]
fn alloc_pool() -> Option<Pool> {
    let p = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            POOL_SIZE,
            libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    if p == libc::MAP_FAILED {
        return None;
    }
    Some(Pool {
        base: p as *mut u8,
        len: POOL_SIZE,
        used: 0,
    })
}

#[cfg(windows)]
fn alloc_pool() -> Option<Pool> {
    use windows_sys::Win32::System::Memory::{
        VirtualAlloc, MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE,
    };
    let p = unsafe {
        VirtualAlloc(
            std::ptr::null_mut(),
            POOL_SIZE,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_EXECUTE_READWRITE,
        )
    };
    if p.is_null() {
        return None;
    }
    Some(Pool {
        base: p as *mut u8,
        len: POOL_SIZE,
        used: 0,
    })
}

/// Look up (or compile-and-cache) the accumulate blob for coeff. Returns
/// None when jit memory is unavailable or the cap is exceeded - callers
/// fall back to the static kernel. Only the accumulate variant is
/// emitted: a plain multiply is a zeroed destination plus accumulate,
/// which halves the cached blob space so the full 16-bit coefficient
/// domain always fits below the pool cap.
pub(crate) fn blob(coeff: u16) -> Option<*const u8> {
    blob_keyed(coeff as u64, || generate(coeff, true))
}

fn blob_keyed(key: u64, gen: impl FnOnce() -> Vec<u8>) -> Option<*const u8> {
    let mut c = jit_cache().lock().unwrap();
    if c.broken {
        return None;
    }
    if let Some(&p) = c.map.get(&key) {
        return Some(p);
    }
    let code = gen();
    loop {
        if c.pools.is_empty() {
            c.pools.push(alloc_pool()?);
        }
        let pool = c.pools.last_mut().unwrap();
        if pool.used + code.len() <= pool.len {
            let p = unsafe { pool.base.add(pool.used) };
            unsafe {
                std::ptr::copy_nonoverlapping(code.as_ptr(), p, code.len());
            }
            pool.used += code.len();
            c.map.insert(key, p);
            return Some(p);
        }
        let total: usize = c.pools.iter().map(|p| p.len).sum();
        if total >= POOL_MAX_TOTAL {
            c.broken = true;
            return None;
        }
        c.pools.push(alloc_pool()?);
    }
}

/// Look up (or compile-and-cache) the joint packed blob for a coefficient
/// tuple. Same pool/mmap lifecycle as the per-coefficient cache.
pub(crate) fn blob_joint(coeffs: &[u16]) -> Option<*const u8> {
    {
        let c = jit_cache().lock().unwrap();
        if c.broken {
            return None;
        }
        if let Some(&p) = c.joint_map.get(coeffs) {
            return Some(p);
        }
    }
    let code = generate_joint(coeffs);
    let mut c = jit_cache().lock().unwrap();
    if let Some(&p) = c.joint_map.get(coeffs) {
        return Some(p);
    }
    loop {
        if c.pools.is_empty() {
            c.pools.push(alloc_pool()?);
        }
        let pool = c.pools.last_mut().unwrap();
        if pool.used + code.len() <= pool.len {
            let p = unsafe { pool.base.add(pool.used) };
            unsafe {
                std::ptr::copy_nonoverlapping(code.as_ptr(), p, code.len());
            }
            pool.used += code.len();
            c.joint_map.insert(coeffs.into(), p);
            return Some(p);
        }
        let total: usize = c.pools.iter().map(|p| p.len).sum();
        if total >= POOL_MAX_TOTAL {
            c.broken = true;
            return None;
        }
        c.pools.push(alloc_pool()?);
    }
}

pub(crate) type JitFn = unsafe extern "C" fn(*mut u8, *const u8, usize);

/// Execute the jit multiply-accumulate over the block-aligned prefix of
/// src; returns the number of bytes processed (floor to 256). The caller
/// handles any sub-block tail. `src` must be 16-byte aligned - checked
/// here, so callers can use this unconditionally and treat a 0 return for
/// nonempty input as the fallback signal.
pub static JIT_ENGAGED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Counter of JIT runs that fell back to the scalar path (diagnostics).
pub static JIT_FALLBACK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) unsafe fn jit_run(dst: &mut [u8], src: &[u8], coeff: u16, add: bool) -> usize {
    use std::sync::atomic::Ordering::Relaxed;
    let n = src.len() & !255;
    if n == 0 || coeff == 0 {
        return src.len() & !255;
    }
    if (src.as_ptr() as usize) & 15 != 0 {
        JIT_FALLBACK.fetch_add(1, Relaxed);
        return 0;
    }
    let Some(p) = blob(coeff) else {
        JIT_FALLBACK.fetch_add(1, Relaxed);
        return 0;
    };
    if !add {
        dst[..n].fill(0);
    }
    let f: JitFn = std::mem::transmute(p);
    JIT_ENGAGED.fetch_add(1, Relaxed);
    f(dst.as_mut_ptr(), src.as_ptr(), n);
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gf::gf16_mul;

    /// Joint packed kernel: interleave width inputs at 256B granularity,
    /// run the joint blob, compare against per-input scalar gf references
    /// accumulated into the same planar dst.
    #[test]
    fn joint_matches_scalar() {
        if !std::arch::is_x86_feature_detected!("sse2") {
            return;
        }
        let mut seed = 0x9923u64;
        let mut rnd = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as u8
        };
        for width in [1usize, 2, 3, 4] {
            for tcase in 0..4 {
                let coeffs: Vec<u16> = (0..width)
                    .map(|i| [2u16, 3, 0x8001, 0xffff, 7, 0x100][(tcase + i) % 6])
                    .collect();
                let blocks = 3usize;
                let len = blocks * 256;
                // build interleaved region: input k block j at 256*(k+width*j)
                let mut region = vec![0u8; len * width];
                let mut inputs: Vec<Vec<u8>> = Vec::new();
                for k in 0..width {
                    let mut inp = vec![0u8; len];
                    for b in inp.iter_mut() {
                        *b = rnd();
                    }
                    for j in 0..blocks {
                        region[256 * (k + width * j)..256 * (k + width * j) + 256]
                            .copy_from_slice(&inp[256 * j..256 * j + 256]);
                    }
                    inputs.push(inp);
                }
                let mut dst = vec![0u8; len];
                for b in dst.iter_mut() {
                    *b = rnd();
                }
                let mut dst_ref = dst.clone();
                let p = blob_joint(&coeffs).expect("joint blob");
                let f: JitFn = unsafe { std::mem::transmute(p) };
                unsafe {
                    f(dst.as_mut_ptr(), region.as_ptr(), len);
                }
                // reference: per output block, per row bit logic per input
                for (k, &coeff) in coeffs.iter().enumerate() {
                    let deps = make_deps(coeff);
                    for blk in 0..blocks {
                        for bit in 0..16 {
                            let row = 15 - bit;
                            let off = blk * 256 + row * 16;
                            let mut m = deps[bit];
                            while m != 0 {
                                let i = m.trailing_zeros() as usize;
                                let soff = blk * 256 + (15 - i) * 16;
                                for x in 0..16 {
                                    dst_ref[off + x] ^= inputs[k][soff + x];
                                }
                                m &= m - 1;
                            }
                        }
                    }
                }
                assert_eq!(dst, dst_ref, "width {} case {}", width, tcase);
            }
        }
    }

    #[test]
    fn blob_stats() {
        for c in [0xBEEFu16, 0x1234, 0x9ABC] {
            let code = generate(c, true);
            let mut xorps = 0usize;
            let mut pxor = 0usize;
            let mut movdqa = 0usize;
            let mut movdqu = 0usize;
            let mut pf = 0usize;
            let mut i = 0;
            while i + 4 < code.len() {
                let (b0, b1, b2) = (code[i], code[i + 1], code[i + 2]);
                if b0 == 0x0f && b1 == 0x57 {
                    xorps += 1;
                    i += 3;
                    continue;
                }
                if b0 == 0x66 && b1 == 0x0f && b2 == 0xef {
                    pxor += 1;
                    i += 4;
                    continue;
                }
                if b0 == 0x66 && b1 == 0x0f && b2 == 0x6f {
                    movdqa += 1;
                    i += 4;
                    continue;
                }
                if b0 == 0xf3 && b1 == 0x0f && (b2 == 0x6f || b2 == 0x7f) {
                    movdqu += 1;
                    i += 4;
                    continue;
                }
                if b0 == 0x0f && b1 == 0x18 {
                    pf += 1;
                    i += 3;
                    continue;
                }
                i += 1;
            }
            eprintln!(
                "coeff {:#x}: blob={}B xorps={} pxor={} movdqa={} movdqu={} pf={} sum={}",
                c,
                code.len(),
                xorps,
                pxor,
                movdqa,
                movdqu,
                pf,
                xorps + pxor + movdqa + movdqu + pf
            );
        }
    }

    /// End-to-end through the bit-plane layout: pack random words into the
    /// plane layout like prepare would, run jit, compare against scalar gf.
    #[test]
    fn jit_matches_scalar() {
        if !std::arch::is_x86_feature_detected!("sse2") {
            return;
        }
        let mut seed = 0x5150u64;
        let mut rnd = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as u8
        };
        for coeff in [2u16, 3, 0x8001, 0xffff, 7] {
            for add in [true, false] {
                // build a plane-laid-out block: 16 rows x 16B, row r =
                // bit-plane of word-bit 15-r (word w at row u32 w%… - the
                // exact interleave doesn't matter for this test as long as
                // packing and reference use the same mapping)
                let mut src = vec![0u8; 512];
                let mut dst = vec![0u8; 512];
                let mut dst0 = vec![0u8; 512];
                for b in src.iter_mut() {
                    *b = rnd();
                }
                for (a, b) in dst.iter_mut().zip(dst0.iter_mut()) {
                    *a = rnd();
                    *b = *a;
                }
                let len = unsafe { jit_run(&mut dst, &src, coeff, add) };
                assert_eq!(len, 512);

                // reference: same loop over rows with scalar bit logic,
                // per 256-byte block (the plane layout repeats per block)
                let deps = make_deps(coeff);
                for blk in 0..2usize {
                    let b = blk * 256;
                    for k in 0..16usize {
                        let out_row = 15 - k;
                        let mut acc = [0u8; 16];
                        if add {
                            acc.copy_from_slice(
                                &dst0[b + out_row * 16..b + out_row * 16 + 16],
                            );
                        }
                        let mut m = deps[k];
                        while m != 0 {
                            let i = m.trailing_zeros() as usize;
                            let row = 15 - i;
                            for j in 0..16 {
                                acc[j] ^= src[b + row * 16 + j];
                            }
                            m &= m - 1;
                        }
                        assert_eq!(
                            &dst[b + out_row * 16..b + out_row * 16 + 16],
                            &acc[..],
                            "coeff={:#x} add={} blk {} row {} mismatch",
                            coeff,
                            add,
                            blk,
                            out_row
                        );
                    }
                }
            }
        }
    }

}

