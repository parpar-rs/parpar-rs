//! Sliding-window block scanner for PAR2 verification - finds slices of
//! target files inside arbitrary disk files, even when data has shifted
//! byte-wise (misnamed, concatenated, or partially damaged files).
//!
//! Port of the FileCheckSummer scan mechanics: a rolling CRC32 window of
//! slice_size bytes slides over the file; CRC hits confirm with MD5; on a
//! confirmed match the scanner jumps past the block. Slice checksums cover
//! the block zero-padded to slice_size, matching IFSC semantics.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::packets::Par2Set;

// ---------- rolling crc32 (port of par2cmdline-turbo crc.cpp) ----------

const CRC_POLY: u32 = 0xEDB88320;

const fn make_crc_table() -> [u32; 256] {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                (c >> 1) ^ CRC_POLY
            } else {
                c >> 1
            };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
}
static CRC_TABLE: [u32; 256] = make_crc_table();

#[inline]
fn negate(n: u32) -> u32 {
    0u32.wrapping_sub(n)
}

/// GF(2^32) multiply modulo the CRC polynomial (GF32Multiply in crc.cpp).
fn gf32_multiply(mut a: u32, mut b: u32) -> u32 {
    let mut product = 0u32;
    for _ in 0..31 {
        product ^= negate(b >> 31) & a;
        a = (a >> 1) ^ (CRC_POLY & negate(a & 1));
        b <<= 1;
    }
    product ^ (negate(b >> 31) & a)
}

/// Power table as constructed by crc32table's constructor:
/// power[(i-3)&31] = x^(2^(i+?)) chain built by repeated squaring.
fn crc_power_table() -> [u32; 32] {
    let mut power = [0u32; 32];
    let mut k = 0x80000000u32 >> 1;
    for i in 0..32usize {
        power[(i.wrapping_sub(3)) & 31] = k;
        k = gf32_multiply(k, k);
    }
    power
}

/// CRCExp8(n) - the x^(8n) coefficient for window subtraction.
fn crc_exp8(n: u64, power: &[u32; 32]) -> u32 {
    let mut result = 0x80000000u32;
    let mut power_idx = 0usize;
    let mut n = n % 0xffffffff;
    while n != 0 {
        if n & 1 != 0 {
            result = gf32_multiply(result, power[power_idx]);
        }
        n >>= 1;
        power_idx = (power_idx + 1) & 31;
    }
    result
}

/// GenerateWindowTable(window, target) - per-outgoing-byte subtraction
/// values for a sliding window of `window` bytes.
pub fn generate_window_table(window: u64) -> [u32; 256] {
    let power = crc_power_table();
    let coeff = crc_exp8(window, &power);
    let mut mask = gf32_multiply(!0u32, coeff);
    mask = gf32_multiply(mask, 0x80800000);
    mask ^= !0u32;
    let mut target = [0u32; 256];
    for (i, t) in target.iter_mut().enumerate() {
        *t = gf32_multiply(CRC_TABLE[i], coeff) ^ mask;
    }
    target
}

/// CRCSlideChar - advance the window by one byte. Takes and returns the
/// final-form (complemented) crc; the window table embeds the conversion.
#[inline]
pub fn crc_slide_char(crc: u32, ch_new: u8, ch_old: u8, windowtable: &[u32; 256]) -> u32 {
    let crc = crc ^ !0u32;
    ((crc >> 8) & 0x00ffffff)
        ^ CRC_TABLE[((crc as u8) ^ ch_new) as usize]
        ^ windowtable[ch_old as usize]
}

/// Standard one-shot crc32 (zlib semantics, complemented), zero-padded to
/// `padded_len` total bytes. Uses the SIMD clmul/ARM engine when available.
pub fn crc32_zero_padded(data: &[u8], padded_len: usize) -> u32 {
    let raw = crc32_fast(data);
    let extra = padded_len - data.len();
    if extra == 0 {
        raw
    } else {
        parpar_hasher::crc32::crc_zero_pad(raw, extra as u64)
    }
}

/// One-shot crc32 through the hardware-accelerated Crc32 engine.
pub fn crc32_fast(data: &[u8]) -> u32 {
    let mut c = parpar_hasher::crc32::Crc32::new();
    let blocks = data.len() / 64 * 64;
    if blocks > 0 {
        c.update(&data[..blocks]);
    }
    c.finish(&data[blocks..])
}

// ---------- block index ----------

#[derive(Debug, Clone, Copy)]
/// One slice of one target file, indexed by crc32 for scan lookup.
pub struct BlockTarget {
    /// File ID the slice belongs to.
    pub file_id: [u8; 16],
    /// Slice index within the file.
    pub slice_index: u32,
    /// Expected MD5 of the (zero-padded) slice.
    pub md5: [u8; 16],
}

/// Open-addressed crc32 -> targets table with identity-style cheap
/// hashing. scan probes this once per bitmap false positive, millions of
/// times per foreign gigabyte - std HashMap's SipHash would dominate the
/// scan cost. slots are (crc+1, target_range_index+1); zero means empty.
struct CrcMap {
    slots: Vec<(u32, u32)>,
    mask: usize,
    /// flattened target lists: ranges[i] = (start, len) into targets
    ranges: Vec<(u32, u32)>,
    targets: Vec<BlockTarget>,
}

impl CrcMap {
    #[inline]
    fn probe<'a>(&'a self, crc: u32) -> Option<&'a [BlockTarget]> {
        // fibonacci hashing: one multiply, no dependency chain worth naming.
        // slots are (crc, range_index+1) with the VALUE marking emptiness -
        // keying emptiness on the crc itself would collide with the real
        // crc value 0xFFFFFFFF whose +1 sentinel wraps to zero
        let mut i = (crc.wrapping_mul(0x9E3779B1) as usize) & self.mask;
        loop {
            let (k, v) = self.slots[i];
            if v == 0 {
                return None;
            }
            if k == crc {
                let (start, len) = self.ranges[(v - 1) as usize];
                return Some(&self.targets[start as usize..(start + len) as usize]);
            }
            i = (i + 1) & self.mask;
        }
    }
}

/// crc32 -> target slices. Multiple slices in the set can share a crc
/// (duplicate content), and crc collisions are possible - hence the
/// flattened vec-of-vecs layout.
pub struct BlockIndex {
    map: CrcMap,
    /// Slice size in bytes the index was built for.
    pub slice_size: u64,
    /// 2^16-bit presence filter over crc low bits: a scan position whose
    /// crc has no bit set can never match any target, so the table probe
    /// is skipped for the overwhelming majority of positions. 8 KiB -
    /// L1-resident even under sustained scan load.
    pub crc_filter: Box<[u64; 1024]>,
}

impl BlockIndex {
    #[inline]
    /// Look up candidate targets by crc32; None when the crc indexes nothing.
    pub fn probe(&self, crc: u32) -> Option<&[BlockTarget]> {
        self.map.probe(crc)
    }

    /// Build from a loaded PAR2 set: every slice of every file with IFSC
    /// data becomes findable.
    pub fn from_set(set: &Par2Set) -> Self {
        let mut by_crc: HashMap<u32, Vec<BlockTarget>> = HashMap::new();
        for (file_id, ifsc) in &set.ifsc {
            for (idx, &(md5, crc)) in ifsc.entries.iter().enumerate() {
                by_crc.entry(crc).or_default().push(BlockTarget {
                    file_id: *file_id,
                    slice_index: idx as u32,
                    md5,
                });
            }
        }
        // flatten into open-addressed table at 50% load
        let n = by_crc.len().max(1);
        let cap = (n * 2).next_power_of_two();
        let mut slots = vec![(0u32, 0u32); cap];
        let mask = cap - 1;
        let mut ranges = Vec::with_capacity(n);
        let mut targets = Vec::new();
        for (crc, list) in &by_crc {
            let start = targets.len() as u32;
            targets.extend(list.iter().copied());
            ranges.push((start, list.len() as u32));
            let ri = ranges.len() as u32; // 1-based
            let mut i = (crc.wrapping_mul(0x9E3779B1) as usize) & mask;
            while slots[i].1 != 0 {
                i = (i + 1) & mask;
            }
            slots[i] = (*crc, ri);
        }
        let mut crc_filter = Box::new([0u64; 1024]);
        for &crc in by_crc.keys() {
            let bit = (crc & 0xffff) as usize;
            crc_filter[bit / 64] |= 1u64 << (bit % 64);
        }
        BlockIndex {
            map: CrcMap {
                slots,
                mask,
                ranges,
                targets,
            },
            slice_size: set.slice_size,
            crc_filter,
        }
    }
}

// ---------- scanner ----------

#[derive(Debug, Clone)]
/// One slice instance located by the scanner.
pub struct FoundBlock {
    /// File ID the slice belongs to.
    pub file_id: [u8; 16],
    /// Slice index within the file.
    pub slice_index: u32,
    /// Byte offset within the scanned file.
    pub offset: u64,
    /// Data length within the file (slice_size except tail blocks).
    pub len: usize,
}

#[derive(Debug)]
/// Everything the scanner found in one scanned file.
pub struct ScanOutcome {
    /// Blocks found, in scan order.
    pub found: Vec<FoundBlock>,
    /// Size of the scanned file in bytes.
    pub file_size: u64,
}

const IO_CHUNK: usize = 4 << 20; // 4MB streaming chunks

/// Scan one file for target blocks. Streams the file in overlapping chunks;
/// memory use is IO_CHUNK + slice_size regardless of file size.
pub fn scan_file(path: &Path, index: &BlockIndex) -> std::io::Result<ScanOutcome> {
    let mut file = File::open(path)?;
    let file_size = file.metadata()?.len();
    scan_reader(&mut file, file_size, index)
}

/// Scan one position range of a file - the unit of work for parallel
/// scanning. Correct because the window state at any position depends only
/// on the preceding slice_size bytes of file content, not on scan history:
/// each segment initializes its chain with one fresh window CRC and rolls
/// independently. Position ranges must be disjoint across workers, making
/// results mergeable without deduplication.
pub fn scan_file_segment(
    path: &Path,
    index: &BlockIndex,
    skip: Vec<(u64, u64)>,
    pos_start: u64,
    pos_end: u64,
) -> std::io::Result<ScanOutcome> {
    scan_file_segment_progress(path, index, skip, pos_start, pos_end, None, None)
}

/// Progress-reporting segment scan. The callback receives batched counts of
/// scan positions owned by this segment; it runs on worker threads and must
/// therefore be thread-safe. `io_gate` serializes buffer refills across
/// workers: each refill's seek+read runs inside the gate while the rolling
/// hash work between refills stays ungated and parallel.
pub fn scan_file_segment_progress(
    path: &Path,
    index: &BlockIndex,
    skip: Vec<(u64, u64)>,
    pos_start: u64,
    pos_end: u64,
    progress: Option<&(dyn Fn(u64) + Sync)>,
    io_gate: Option<&crate::readers::IoGate>,
) -> std::io::Result<ScanOutcome> {
    let mut file = File::open(path)?;
    let file_size = file.metadata()?.len();
    scan_reader_impl(
        &mut file, file_size, index, skip, pos_start, pos_end, progress, io_gate,
    )
}

/// Parallel scan entry: partitions scan positions across up to
/// `max_workers` segments scanned in parallel. For multi-file scans prefer
/// scheduling scan_file_segment pieces onto one shared worker pool (see
/// verify.rs) - it load-balances without thread oversubscription.
pub fn scan_file_parallel(
    path: &Path,
    index: &BlockIndex,
    skip: Vec<(u64, u64)>,
    max_workers: usize,
) -> std::io::Result<ScanOutcome> {
    let file_size = std::fs::metadata(path)?.len();
    // minimum segment size: small files scan single-threaded; overlap
    // reads of slice_size per boundary stay negligible
    let min_seg = (8 << 20).max(4 * index.slice_size);
    let segs = if max_workers < 2 || file_size < min_seg * 2 {
        1
    } else {
        ((file_size / min_seg).max(1) as usize).min(max_workers)
    };
    if segs == 1 {
        return scan_file_skipping(path, index, skip);
    }
    let skip = std::sync::Arc::new(skip);
    let mut results: Vec<std::io::Result<ScanOutcome>> = Vec::new();
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for i in 0..segs {
            let skip = skip.clone();
            let start = file_size * i as u64 / segs as u64;
            let end = file_size * (i as u64 + 1) / segs as u64;
            handles.push(
                scope.spawn(move || scan_file_segment(path, index, (*skip).clone(), start, end)),
            );
        }
        for h in handles {
            results.push(h.join().unwrap_or_else(|_| {
                Err(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    "scan worker panicked",
                ))
            }));
        }
    });
    let mut found = Vec::new();
    for r in results {
        found.extend(r?.found);
    }
    Ok(ScanOutcome { found, file_size })
}

/// Scan with verified regions skipped: byte ranges already confirmed
/// in-place by aligned verification are jumped over without hashing or
/// sliding. The scan still covers gap regions byte-wise, so shifted data
/// remains recoverable there.
pub fn scan_file_skipping(
    path: &Path,
    index: &BlockIndex,
    skip: Vec<(u64, u64)>,
) -> std::io::Result<ScanOutcome> {
    let mut file = File::open(path)?;
    let file_size = file.metadata()?.len();
    scan_reader_impl(&mut file, file_size, index, skip, 0, file_size, None, None)
}

/// Core scan over any readable+seekable source. `file_size` must be the
/// exact stream length.
pub fn scan_reader(
    file: &mut File,
    file_size: u64,
    index: &BlockIndex,
) -> std::io::Result<ScanOutcome> {
    scan_reader_impl(file, file_size, index, Vec::new(), 0, file_size, None, None)
}

fn scan_reader_impl(
    file: &mut File,
    file_size: u64,
    index: &BlockIndex,
    skip: Vec<(u64, u64)>,
    pos_start: u64,
    pos_end: u64,
    progress: Option<&(dyn Fn(u64) + Sync)>,
    io_gate: Option<&crate::readers::IoGate>,
) -> std::io::Result<ScanOutcome> {
    let slice_size = index.slice_size as usize;
    let windowtable = generate_window_table(index.slice_size);
    let mut scanner = Scanner {
        file,
        file_size,
        slice_size,
        // capacity invariant: the buffer must cover the maximal
        // real-byte window span min(slice+1, file_size) - bytes past EOF
        // read as zero by design. min(IO+slice, file_size) satisfies it
        // (IO+slice >= slice+1) while never scaling past real data: a
        // hostile set with an absurd slice size can no longer force a
        // matching absurd allocation
        buf: vec![0u8; (IO_CHUNK + slice_size).min((file_size as usize).max(1))],
        buf_start: 0,
        buf_len: 0,
        windowtable,
        skip,
        pos_start,
        pos_end,
        io_gate,
    };
    scanner.run(index, progress)
}

struct Scanner<'a> {
    file: &'a mut File,
    file_size: u64,
    slice_size: usize,
    /// Buffer holds file data [buf_start, buf_start + buf_len).
    buf: Vec<u8>,
    buf_start: u64,
    buf_len: usize,
    windowtable: [u32; 256],
    /// Sorted byte ranges to jump over (aligned-verified regions).
    skip: Vec<(u64, u64)>,
    /// Position range owned by this scanner: positions in [pos_start,
    /// pos_end) are tested here; window bytes may read past pos_end into
    /// the next segment (reads are position-independent), but positions
    /// themselves never overlap between parallel workers.
    pos_start: u64,
    pos_end: u64,
    io_gate: Option<&'a crate::readers::IoGate>,
}

impl<'a> Scanner<'a> {
    /// Ensure the byte range [pos, pos+len) intersecting live data is in the
    /// buffer; returns the buffered window slice (zero-padded past EOF).
    /// Buffers in IO_CHUNK strides so total reads stay sequential.
    fn ensure(&mut self, pos: u64) -> std::io::Result<()> {
        // +1: the rolling slide consumes the byte at pos+slice_size, one
        // past the window end. clamped at file_size: tail bytes read as
        // zero and must not force impossible refills - otherwise every
        // position in the final slice_size bytes re-copies the whole
        // remaining buffer tail per byte, which is exactly the large-slice
        // scan collapse (copies scaled with slice_size per slow byte)
        let need_end = (pos + self.slice_size as u64 + 1).min(self.file_size);
        if pos >= self.buf_start && need_end <= self.buf_start + self.buf_len as u64 {
            return Ok(());
        }
        // reposition: keep overlap tail if contiguous, else fresh read
        let keep_from = if pos >= self.buf_start && pos < self.buf_start + self.buf_len as u64 {
            pos
        } else {
            // jumping or first fill: start exactly at pos
            self.buf_start = pos;
            self.buf_len = 0;
            pos
        };
        // shift retained tail down
        if self.buf_len > 0 && keep_from > self.buf_start {
            let tail_start = (keep_from - self.buf_start) as usize;
            let tail_len = self.buf_len - tail_start;
            self.buf.copy_within(tail_start..tail_start + tail_len, 0);
            self.buf_start = keep_from;
            self.buf_len = tail_len;
        } else if self.buf_len == 0 {
            self.buf_start = pos;
        }
        // fill forward up to buffer capacity
        let cap = self.buf.len() - self.buf_len;
        let want = std::cmp::min(
            cap as u64,
            self.file_size
                .saturating_sub(self.buf_start + self.buf_len as u64),
        );
        if want > 0 {
            let at = self.buf_start + self.buf_len as u64;
            let _permit = self.io_gate.map(|g| g.acquire());
            self.file.seek(SeekFrom::Start(at))?;
            // read_exact: a bare read() may legally return short on
            // regular files (signal interruption) and the scanner would
            // then hash zero-fill as if it were file content, silently
            // missing blocks. EOF cannot arrive early since want is
            // clamped to the file size - an error means concurrent
            // truncation and rightly propagates
            self.file
                .read_exact(&mut self.buf[self.buf_len..self.buf_len + want as usize])?;
            self.buf_len += want as usize;
        }
        Ok(())
    }

    #[inline]
    fn byte_at(&self, pos: u64) -> u8 {
        if pos >= self.file_size {
            return 0;
        }
        let idx = (pos - self.buf_start) as usize;
        if idx < self.buf_len {
            self.buf[idx]
        } else {
            0
        }
    }

    fn window_bytes(&self, pos: u64) -> &[u8] {
        let idx = (pos - self.buf_start) as usize;
        let avail = self.buf_len.saturating_sub(idx);
        &self.buf[idx..idx + avail.min(self.slice_size)]
    }

    fn fresh_window_crc(&self, pos: u64) -> u32 {
        crc32_zero_padded(self.window_bytes(pos), self.slice_size)
    }

    fn window_md5(&self, pos: u64) -> [u8; 16] {
        use parpar_hasher::md5::Md5Ctx;
        let data = self.window_bytes(pos);
        let mut h = Md5Ctx::new();
        h.update(data);
        // zero padding to full slice size
        let pad = self.slice_size - data.len();
        if pad > 0 {
            const ZEROS: [u8; 4096] = [0u8; 4096];
            let mut left = pad;
            while left > 0 {
                let take = left.min(4096);
                h.update(&ZEROS[..take]);
                left -= take;
            }
        }
        h.finish()
    }

    fn run(
        &mut self,
        index: &BlockIndex,
        progress: Option<&(dyn Fn(u64) + Sync)>,
    ) -> std::io::Result<ScanOutcome> {
        let mut found: Vec<FoundBlock> = Vec::new();
        if self.file_size == 0 || self.slice_size == 0 {
            return Ok(self.outcome(found));
        }
        const PROGRESS_BATCH: u64 = 1 << 20;
        let mut pending_progress = 0u64;
        macro_rules! note_progress {
            ($n:expr) => {{
                pending_progress += $n;
                if pending_progress >= PROGRESS_BATCH {
                    if let Some(cb) = progress {
                        cb(pending_progress);
                    }
                    pending_progress = 0;
                }
            }};
        }
        self.ensure(self.pos_start)?;
        let mut crc = self.fresh_window_crc(self.pos_start);
        let mut pos = self.pos_start;
        // sorted skip ranges for bounding bulk runs
        let mut skips = self.skip.clone();
        skips.sort_unstable();
        while pos < self.pos_end {
            // jump over aligned-verified regions: no hashing, no sliding
            let mut jumped = false;
            for &(s, e) in &skips {
                if pos >= s && pos < e {
                    let newpos = e.min(self.pos_end);
                    note_progress!(newpos - pos);
                    pos = newpos;
                    jumped = true;
                    break;
                }
            }
            if jumped {
                if pos >= self.pos_end {
                    break;
                }
                self.ensure(pos)?;
                crc = self.fresh_window_crc(pos);
                continue;
            }
            // ensure window data available
            self.ensure(pos)?;

            // ---- bulk fast path ----
            // tight loop over positions whose window AND incoming byte are
            // fully inside the buffer and inside the file, bounded before
            // the next skip range. per-position cost is one bit test, two
            // indexed byte reads and the rolling update - no calls.
            {
                let slice_sz = self.slice_size as u64;
                let buf_start = self.buf_start;
                let buf_end = buf_start + self.buf_len as u64;
                // positions are bulk-valid while both pos and pos+slice_size
                // are real in-file buffered bytes
                let mut bulk_end = buf_end
                    .saturating_sub(slice_sz + 1)
                    .min(self.file_size.saturating_sub(slice_sz + 1))
                    .min(self.pos_end);
                // never slide into a skip range: bound the run at the start
                // of the first skip range beginning at or after pos
                for &(s, _e) in &skips {
                    if s > pos {
                        bulk_end = bulk_end.min(s);
                        break;
                    }
                }
                if pos < bulk_end && pos >= buf_start {
                    let buf: &[u8] = &self.buf;
                    let wt = &self.windowtable;
                    let filter = &index.crc_filter;
                    let base = buf_start;
                    let start = (pos - base) as usize;
                    let n = (bulk_end - pos) as usize;
                    // zip iteration compiles to plain pointer bumps with no
                    // per-byte bounds checks; the two windows are exactly
                    // slice_size apart and both fully inside the buffer by
                    // the bulk_end construction above
                    let outgoing = &buf[start..start + n];
                    let incoming = &buf[start + self.slice_size..start + self.slice_size + n];
                    let mut hit = false;
                    let mut consumed = 0usize;
                    for (&outch, &inch) in outgoing.iter().zip(incoming.iter()) {
                        let bit = (crc & 0xffff) as usize;
                        if (filter[bit / 64] >> (bit % 64)) & 1 != 0 {
                            // probe inline: false positives (the overwhelming
                            // majority at dense target counts) cost a few ns
                            // and never break the tight loop - exiting and
                            // re-entering would reconstruct the zip state and
                            // re-run the skip/ensure bookkeeping per hit
                            if index.probe(crc).is_some() {
                                hit = true;
                                break;
                            }
                        }
                        crc = crc_slide_char(crc, inch, outch, wt);
                        consumed += 1;
                    }
                    pos += consumed as u64;
                    note_progress!(consumed as u64);
                    if !hit {
                        // ran to the region boundary; re-loop for refill,
                        // skip handling or the tail slow path
                        continue;
                    }
                    // else fall through to the probe below at this position
                }
            }

            // ---- probe + slow single-step path ----
            let bit = (crc & 0xffff) as usize;
            let maybe = (index.crc_filter[bit / 64] >> (bit % 64)) & 1 != 0;
            if maybe {
                if let Some(targets) = index.probe(crc) {
                    // confirm with md5 (the window data must be present,
                    // which ensure() guarantees for in-file bytes; tail is
                    // zero-padded)
                    let mut matched: Option<(BlockTarget, usize)> = None;
                    for t in targets {
                        if self.window_md5(pos) == t.md5 {
                            let remaining = self.file_size - pos;
                            let len = (self.slice_size as u64).min(remaining) as usize;
                            matched = Some((*t, len));
                            break;
                        }
                    }
                    if let Some((t, len)) = matched {
                        found.push(FoundBlock {
                            file_id: t.file_id,
                            slice_index: t.slice_index,
                            offset: pos,
                            len,
                        });
                        // jump past the consumed data and restart the window
                        let advance = (len as u64).min(self.pos_end.saturating_sub(pos));
                        pos += len as u64;
                        note_progress!(advance);
                        if pos >= self.pos_end {
                            break;
                        }
                        self.ensure(pos)?;
                        crc = self.fresh_window_crc(pos);
                        continue;
                    }
                }
            }
            // slide one byte
            let inch = self.byte_at(pos + self.slice_size as u64);
            let outch = self.byte_at(pos);
            crc = crc_slide_char(crc, inch, outch, &self.windowtable);
            pos += 1;
            note_progress!(1);
        }
        if pending_progress > 0 {
            if let Some(cb) = progress {
                cb(pending_progress);
            }
        }
        Ok(self.outcome(found))
    }

    fn outcome(&mut self, found: Vec<FoundBlock>) -> ScanOutcome {
        ScanOutcome {
            found,
            file_size: self.file_size,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct XorShift(u64);
    impl XorShift {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
    }

    fn fresh_crc(data: &[u8]) -> u32 {
        let mut c = 0xFFFF_FFFFu32;
        for &b in data {
            c = CRC_TABLE[((c ^ b as u32) & 0xff) as usize] ^ (c >> 8);
        }
        !c
    }

    #[test]
    fn rolling_crc_matches_fresh() {
        let mut rng = XorShift(99);
        for window in [16usize, 100, 1024] {
            let data: Vec<u8> = (0..window * 3).map(|_| rng.next() as u8).collect();
            let wt = generate_window_table(window as u64);
            let mut crc = fresh_crc(&data[..window]);
            for pos in 1..=(data.len() - window) {
                crc = crc_slide_char(crc, data[pos + window - 1], data[pos - 1], &wt);
                let want = fresh_crc(&data[pos..pos + window]);
                assert_eq!(crc, want, "window {} pos {}", window, pos);
            }
        }
    }

    #[test]
    fn crc_map_handles_max_crc_sentinel() {
        // crc32 value 0xFFFFFFFF must remain insertable and findable: the
        // original implementation keyed slot emptiness on crc+1 == 0, which
        // collided exactly with this value - entries were lost or probes
        // never matched
        let mut set = crate::packets::Par2Set::default();
        set.slice_size = 64;
        let fid = [7u8; 16];
        set.main_file_ids.push(fid);
        let mut entries = Vec::new();
        // include the sentinel value plus neighbors and ordinary values
        let crcs = [0xFFFFFFFFu32, 0xFFFFFFFE, 0, 1, 42, 0xDEADBEEF];
        for (i, &c) in crcs.iter().enumerate() {
            entries.push(([i as u8; 16], c));
        }
        set.ifsc.insert(
            fid,
            crate::packets::IfscEntry {
                file_id: fid,
                entries,
            },
        );
        let index = BlockIndex::from_set(&set);
        for (i, &c) in [0xFFFFFFFFu32, 0xFFFFFFFE, 0, 1, 42, 0xDEADBEEF]
            .iter()
            .enumerate()
        {
            let got = index
                .probe(c)
                .unwrap_or_else(|| panic!("crc {:#x} lost", c));
            assert!(
                got.iter().any(|t| t.slice_index == i as u32),
                "crc {:#x} does not map to slice {}",
                c,
                i
            );
        }
        assert!(index.probe(0x12345678).is_none());
    }

    #[test]
    fn crc_zero_padded_matches_manual() {
        let data = b"hello world";
        let manual = {
            let mut c = 0xFFFF_FFFFu32;
            for &b in data.iter().chain(std::iter::repeat(&0u8).take(21)) {
                c = CRC_TABLE[((c ^ b as u32) & 0xff) as usize] ^ (c >> 8);
            }
            !c
        };
        assert_eq!(crc32_zero_padded(data, 32), manual);
        assert_eq!(crc32_zero_padded(data, data.len()), fresh_crc(data));
    }

    #[test]
    fn segment_progress_covers_owned_positions_with_skips() {
        use std::sync::atomic::{AtomicU64, Ordering};

        let dir = std::env::temp_dir().join(format!("parpar_scan_progress_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("scan.bin");
        let mut rng = XorShift(1234);
        std::fs::write(
            &path,
            (0..8192).map(|_| rng.next() as u8).collect::<Vec<u8>>(),
        )
        .unwrap();

        let mut set = crate::packets::Par2Set::default();
        set.slice_size = 64;
        let fid = [3u8; 16];
        set.main_file_ids.push(fid);
        set.ifsc.insert(
            fid,
            crate::packets::IfscEntry {
                file_id: fid,
                entries: vec![([9u8; 16], 42)],
            },
        );
        let index = BlockIndex::from_set(&set);

        for skip in [Vec::new(), vec![(1000u64, 2000u64), (3000, 3100)]] {
            let total = AtomicU64::new(0);
            let cb = |n: u64| {
                total.fetch_add(n, Ordering::Relaxed);
            };
            scan_file_segment_progress(&path, &index, skip, 100, 7000, Some(&cb), None).unwrap();
            assert_eq!(
                total.load(Ordering::Relaxed),
                6900,
                "progress must cover every owned scan position exactly once"
            );
        }

        // Confirmed matches jump whole slices. Those jumps are scan coverage
        // too and must still add up exactly across the segment.
        let data = std::fs::read(&path).unwrap();
        let entries: Vec<_> = data[..1024]
            .chunks_exact(64)
            .map(|chunk| {
                let mut h = parpar_hasher::md5::Md5Ctx::new();
                h.update(chunk);
                (h.finish(), crc32_zero_padded(chunk, 64))
            })
            .collect();
        set.ifsc.insert(
            fid,
            crate::packets::IfscEntry {
                file_id: fid,
                entries,
            },
        );
        let index = BlockIndex::from_set(&set);
        let total = AtomicU64::new(0);
        let cb = |n: u64| {
            total.fetch_add(n, Ordering::Relaxed);
        };
        let outcome =
            scan_file_segment_progress(&path, &index, Vec::new(), 0, 1024, Some(&cb), None)
                .unwrap();
        assert_eq!(outcome.found.len(), 16);
        assert_eq!(total.load(Ordering::Relaxed), 1024);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
