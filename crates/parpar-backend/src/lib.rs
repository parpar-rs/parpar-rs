//! Shared backend contracts for ParPar compute backends.
//!
//! Both the transitional C++ FFI backend (parpar-ffi) and the eventual
//! pure-Rust backend (parpar-gf16/parpar-hasher) implement these traits.
//! The orchestration layer (parpar) depends only on these contracts -
//! backend crates must never depend on parpar.
//!
//! Buffer ownership mirrors the JS addon: submitted buffers are captured by
//! the backend and returned through the completion event, exactly as Node
//! attached the Buffer to the callback and handed it back in the callback
//! arguments. This preserves zero-copy behaviour without unsafe borrows
//! crossing an async boundary.

use std::fmt;

pub mod composite;
pub use composite::{CanAdd, CompositeProc, EventQueues, RangeBackend};

/// An error equivalent to what the JS addon would raise.
/// `message` carries the JS-equivalent error text.
#[derive(Debug, Clone)]
pub struct BackendError {
    /// JS-equivalent error text.
    pub message: String,
}

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for BackendError {}

/// Result type for backend operations.
pub type Result<T> = std::result::Result<T, BackendError>;

impl BackendError {
    /// Construct from anything string-like; the text is the JS-equivalent error message.
    pub fn new(msg: impl Into<String>) -> Self {
        BackendError {
            message: msg.into(),
        }
    }
}

/// Shared backing for zero-copy slice views: several SliceBufs can point
/// at disjoint windows of one allocation (a multi-slice read buffer). The
/// Arc refcount tracks live views; when the last view drops the storage is
/// handed to the reclaim callback instead of the allocator - the same
/// contract as SliceBuf::reclaim, amortised across all viewers.
/// The bytes are immutable for the backing's lifetime, so window reads are
/// sound for as long as a viewer holds its Arc.
pub struct SharedVec {
    vec: Vec<u8>,
    reclaim: std::sync::Mutex<Option<Box<dyn FnOnce(Vec<u8>) + Send>>>,
}

impl SharedVec {
    /// Wrap `vec` in shared backing; when the last viewer drops, `reclaim` receives the storage instead of the allocator.
    pub fn new(vec: Vec<u8>, reclaim: impl FnOnce(Vec<u8>) + Send + 'static) -> std::sync::Arc<Self> {
        std::sync::Arc::new(SharedVec {
            vec,
            reclaim: std::sync::Mutex::new(Some(Box::new(reclaim))),
        })
    }
    /// Length of the backing allocation in bytes.
    pub fn len(&self) -> usize {
        self.vec.len()
    }
    /// Immutable window `off..off+len` into the backing bytes.
    pub fn window(&self, off: usize, len: usize) -> &[u8] {
        &self.vec[off..off + len]
    }
}

impl Drop for SharedVec {
    fn drop(&mut self) {
        let v = std::mem::take(&mut self.vec);
        if v.capacity() > 0 {
            if let Some(r) = self.reclaim.lock().unwrap().take() {
                r(v);
            }
        }
    }
}

/// Buffer type moved into and out of the backend.
/// `len` tracks the meaningful bytes; the allocation may be larger.
pub struct SliceBuf {
    /// Byte storage. Empty when this buffer is a zero-copy shared view.
    pub data: Box<[u8]>,
    /// Number of meaningful bytes; the allocation may be larger.
    pub len: usize,
    /// invoked with the storage Vec when the SliceBuf is dropped - lets an
    /// origin buffer pool (e.g. the reader's) reclaim it instead of freeing
    #[doc(hidden)]
    pub reclaim: Option<Box<dyn FnOnce(Vec<u8>) + Send>>,
    /// zero-copy view: (backing, byte offset) - `data` is empty in this
    /// mode and as_bytes() reads the backing window [offset, offset+len)
    shared: Option<(std::sync::Arc<SharedVec>, usize)>,
}

impl SliceBuf {
    /// Construct an owning buffer; panics if `len` exceeds the allocation so blame lands on the caller.
    pub fn new(data: Box<[u8]>, len: usize) -> Self {
        // hard invariant - as_bytes() would panic anyway; fail at
        // construction so the blame lands on the caller
        assert!(len <= data.len(), "SliceBuf len exceeds allocation");
        SliceBuf {
            data,
            len,
            reclaim: None,
            shared: None,
        }
    }
    /// Attach a reclaim callback; when this SliceBuf drops the storage Vec
    /// is handed to `f` instead of the allocator.
    pub fn with_reclaim(mut self, f: impl FnOnce(Vec<u8>) + Send + 'static) -> Self {
        self.reclaim = Some(Box::new(f));
        self
    }
    /// Zero-copy view into shared backing: the SliceBuf exposes
    /// backing bytes [offset, offset+len) without copying. Drops of the
    /// last viewer return the backing storage to its pool.
    pub fn shared_view(backing: &std::sync::Arc<SharedVec>, offset: usize, len: usize) -> Self {
        assert!(offset + len <= backing.len(), "shared view out of range");
        SliceBuf {
            data: Vec::new().into_boxed_slice(),
            len,
            reclaim: None,
            shared: Some((backing.clone(), offset)),
        }
    }
    /// Hand the storage Vec to the reclaim callback immediately (if set),
    /// leaving an empty buffer behind for bookkeeping. Called once the
    /// backend has consumed the bytes (e.g. after kernel prepare) so the
    /// origin pool can reuse the storage without waiting for InputDone.
    pub fn release_storage(&mut self) {
        if let Some(r) = self.reclaim.take() {
            r(std::mem::take(&mut self.data).into_vec());
        }
        // shared view: dropping our Arc early lets the backing recycle
        // as soon as the last consumer is done with it
        self.shared = None;
    }
    /// Consume into the storage Vec, discarding any reclaim callback.
    pub fn into_vec(mut self) -> Vec<u8> {
        if let Some((backing, off)) = self.shared.take() {
            let v = backing.vec[off..off + self.len].to_vec();
            drop(self.reclaim.take());
            return v;
        }
        let data = std::mem::take(&mut self.data).into_vec();
        drop(self.reclaim.take());
        std::mem::forget(self);
        data
    }
    /// Length of the readable storage backing this buffer without
    /// panicking - for validation of overlong `len` claims, which
    /// as_bytes() would reject by slice-index panic instead
    pub fn storage_len(&self) -> usize {
        match &self.shared {
            Some((backing, off)) => backing.len().saturating_sub(*off),
            None => self.data.len(),
        }
    }
    /// Construct without the len<=allocation invariant - exists only so
    /// downstream validation logic can be exercised in tests
    #[doc(hidden)]
    pub fn new_unchecked(data: Box<[u8]>, len: usize) -> Self {
        SliceBuf {
            data,
            len,
            reclaim: None,
            shared: None,
        }
    }
    /// Readable bytes: the shared window for views, `data[..len]` otherwise.
    pub fn as_bytes(&self) -> &[u8] {
        if let Some((backing, off)) = &self.shared {
            return &backing.vec[*off..*off + self.len];
        }
        &self.data[..self.len]
    }
    /// Mutable readable bytes; panics on shared views, which are immutable.
    pub fn as_bytes_mut(&mut self) -> &mut [u8] {
        assert!(self.shared.is_none(), "shared views are immutable");
        &mut self.data[..self.len]
    }
}

impl std::fmt::Debug for SliceBuf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SliceBuf")
            .field("data", &self.data)
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}

impl Drop for SliceBuf {
    fn drop(&mut self) {
        if let Some(r) = self.reclaim.take() {
            r(std::mem::take(&mut self.data).into_vec());
        }
        // shared views: Arc drop cascades; the backing's own Drop fires
        // the pool reclaim once the final viewer lets go
    }
}

/// GF16 multiplication method identifiers (Galois16Methods order).
/// `Auto = 0` resolves to the platform default.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
#[repr(i32)]
pub enum GfMethod {
    /// Resolve to the platform default kernel.
    Auto = 0,
    /// Portable 16-bit lookup-table multiply.
    Lookup = 1,
    /// Lookup variant using SSE2 (lookup-sse).
    LookupSse2 = 2,
    /// Three-way parallel lookup-table variant (3p_lookup).
    Lookup3 = 3,
    /// NEON shuffle kernel (aarch64/armv7).
    ShuffleNeon = 4,
    /// 128-bit SVE shuffle kernel.
    Shuffle128Sve = 5,
    /// 128-bit SVE2 shuffle kernel.
    Shuffle128Sve2 = 6,
    /// 128-bit two-way SVE2 shuffle kernel.
    Shuffle2x128Sve2 = 7,
    /// 512-bit SVE2 shuffle kernel.
    Shuffle512Sve2 = 8,
    /// 128-bit RISC-V vector shuffle kernel.
    Shuffle128Rvv = 9,
    /// SSSE3 shuffle kernel (pre-AVX2 x86 fallback).
    ShuffleSsse3 = 10,
    /// AVX shuffle kernel.
    ShuffleAvx = 11,
    /// AVX2 shuffle kernel.
    ShuffleAvx2 = 12,
    /// AVX-512 shuffle kernel.
    ShuffleAvx512 = 13,
    /// AVX-512 VBMI shuffle kernel.
    ShuffleVbmi = 14,
    /// AVX2 two-way interleaved shuffle kernel.
    Shuffle2xAvx2 = 15,
    /// AVX-512 two-way interleaved shuffle kernel.
    Shuffle2xAvx512 = 16,
    /// SSE2 XOR kernel.
    XorSse2 = 17,
    /// JIT-compiled SSE2 XOR kernel.
    XorJitSse2 = 18,
    /// JIT-compiled AVX2 XOR kernel.
    XorJitAvx2 = 19,
    /// JIT-compiled AVX-512 XOR kernel.
    XorJitAvx512 = 20,
    /// GFNI affine kernel.
    AffineGfni = 21,
    /// AVX2 affine kernel.
    AffineAvx2 = 22,
    /// AVX-512 affine kernel.
    AffineAvx512 = 23,
    /// GFNI two-way affine kernel.
    Affine2xGfni = 24,
    /// AVX2 two-way affine kernel.
    Affine2xAvx2 = 25,
    /// AVX-512 two-way affine kernel.
    Affine2xAvx512 = 26,
    /// Affine kernel using bit-matrix multiply.
    AffineBmm = 27,
    /// NEON carryless-multiply (PMULL) kernel.
    ClmulNeon = 28,
    /// SHA3-instruction carryless-multiply kernel.
    ClmulSha3 = 29,
    /// SVE2 carryless-multiply kernel.
    ClmulSve2 = 30,
    /// RISC-V vector carryless-multiply kernel.
    ClmulRvv = 31,
}

impl GfMethod {
    /// Convert a raw method id; None outside 0..=31.
    pub fn from_i32(v: i32) -> Option<GfMethod> {
        (0..=31)
            .contains(&v)
            .then(|| unsafe { std::mem::transmute::<i32, GfMethod>(v) })
    }
}

/// OpenCL kernel variants (Galois16OCLMethods order).
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
#[repr(i32)]
pub enum GfOclMethod {
    /// Resolve to the implementation default.
    Auto = 0,
    /// Standard kernel.
    Normal = 1,
    /// Log/exp-table kernel.
    Log = 2,
    /// Log/exp-table kernel with sequential access pattern.
    LogSeq = 3,
    /// Log/exp-table kernel, beta variant.
    LogBeta = 4,
    /// Log/exp-table kernel, gamma variant.
    LogGamma = 5,
}

impl GfOclMethod {
    /// Convert a raw method id; None outside 0..=5.
    pub fn from_i32(v: i32) -> Option<GfOclMethod> {
        (0..=5)
            .contains(&v)
            .then(|| unsafe { std::mem::transmute::<i32, GfOclMethod>(v) })
    }
}

/// Input-hasher method identifiers (HasherInputMethods order).
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
#[repr(i32)]
pub enum InHashMethod {
    /// Scalar MD5+CRC32.
    Scalar = 0,
    /// SIMD MD5, scalar CRC32.
    Simd = 1,
    /// Scalar MD5, SIMD CRC32.
    Crc = 2,
    /// SIMD MD5 and CRC32.
    SimdCrc = 3,
    /// BMI1-accelerated dual-block MD5.
    Bmi1 = 4,
    /// AVX-512 multi-lane MD5.
    Avx512 = 5,
}

/// Output-hasher method identifiers (MD5MultiLevels order).
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
#[repr(i32)]
pub enum OutHashMethod {
    /// Scalar MD5.
    Scalar = 0,
    /// SSE multi-buffer MD5.
    Sse = 1,
    /// AVX2 multi-buffer MD5.
    Avx2 = 2,
    /// XOP multi-buffer MD5.
    Xop = 3,
    /// AVX-512F multi-buffer MD5.
    Avx512f = 4,
    /// AVX-512VL multi-buffer MD5.
    Avx512vl = 5,
    /// NEON multi-buffer MD5.
    Neon = 6,
    /// SVE2 multi-buffer MD5.
    Sve2 = 7,
}

/// Static info for a GF16 method (mirrors addon gf_info()).
#[derive(Debug, Clone)]
pub struct MethodInfo {
    /// Method identifier (GfMethod discriminant).
    pub id: i32,
    /// Human-readable kernel name.
    pub name: String,
    /// Required input alignment in bytes.
    pub alignment: u64,
    /// Output stride in bytes.
    pub stride: u64,
    /// Preferred chunk size in bytes.
    pub target_chunk: u64,
    /// Preferred number of inputs grouped per multiply batch.
    pub target_grouping: u32,
}

/// Runtime info for a configured processor (mirrors addon .info()).
#[derive(Debug, Clone)]
pub struct GfCpuInfo {
    /// Number of compute threads in use.
    pub threads: i32,
    /// Human-readable kernel description.
    pub method_desc: String,
    /// Configured chunk size in bytes.
    pub chunk_size: u64,
    /// Number of staging areas.
    pub staging_count: u32,
    /// Bytes per staging area.
    pub staging_size: u64,
    /// Required input alignment in bytes.
    pub alignment: u32,
    /// Output stride in bytes.
    pub stride: u64,
    /// Bytes of memory per slice.
    pub slice_mem: u64,
    /// Number of recovery output slices configured.
    pub num_output_slices: i32,
}

#[derive(Debug, Clone)]
/// Runtime info for a configured OpenCL processor (mirrors addon .info()).
pub struct GfOclInfo {
    /// OpenCL device name.
    pub device_name: String,
    /// Human-readable kernel description.
    pub method_desc: String,
    /// Number of staging areas.
    pub staging_count: u32,
    /// Bytes per staging area.
    pub staging_size: u64,
    /// Configured chunk size in bytes.
    pub chunk_size: u64,
    /// Number of output chunks per pass.
    pub output_chunks: u32,
    /// Bytes of memory per slice.
    pub slice_mem: u64,
    /// Number of recovery output slices configured.
    pub num_output_slices: i32,
}

#[derive(Debug, Clone)]
/// Runtime info for a processor: optional CPU part plus one entry per OpenCL allocation.
pub struct GfInfo {
    /// CPU backend info; None when no CPU allocation exists.
    pub cpu: Option<GfCpuInfo>,
    /// Per-device OpenCL backend info.
    pub ocl: Vec<GfOclInfo>,
}

/// OpenCL device descriptor (mirrors OclDeviceToJS fields).
#[derive(Debug, Clone)]
pub struct OclDevice {
    /// Device index within its platform.
    pub id: i32,
    /// Device name.
    pub name: String,
    /// PCI vendor id.
    pub vendor_id: i32,
    /// Whether the device is available for use.
    pub available: bool,
    /// Whether the device is supported by the kernels.
    pub supported: bool,
    /// Device type string ("cpu"/"gpu"/"accelerator").
    pub device_type: String,
    /// Global memory size in bytes.
    pub memory_global: u64,
    /// Global memory cache size in bytes.
    pub cache_global: u64,
    /// Whether the device uses unified host/device memory.
    pub memory_unified: bool,
    /// Maximum constant buffer size in bytes.
    pub memory_constant: u64,
    /// None when JS would omit the field (unified && local == global).
    pub memory_local: Option<u64>,
    /// Maximum single allocation size in bytes.
    pub memory_max_alloc: u64,
    /// Maximum workgroup size.
    pub workgroup_limit: u32,
    /// Required workgroup size multiple.
    pub workgroup_multiple: u32,
    /// Number of compute units.
    pub compute_units: u32,
}

#[derive(Debug, Clone)]
/// OpenCL platform with its enumerated devices.
pub struct OclPlatform {
    /// Platform index.
    pub id: i32,
    /// Platform name.
    pub name: String,
    /// Devices belonging to this platform.
    pub devices: Vec<OclDevice>,
}

/// CPU backend allocation for a GfProc.
#[derive(Debug, Clone)]
pub struct CpuSpec {
    /// GF method id (GfMethod); 0 = auto.
    pub method: i32,
    /// Inputs per multiply batch.
    pub input_batchsize: u32,
    /// Minimum inputs per multiply batch.
    pub input_minbatchsize: u32,
    /// Chunk size override; 0 = method default.
    pub chunk_size: u32,
    /// Byte offset within each slice where this proc's range starts; the composite splits slices across devices by byte range.
    pub slice_offset: u64,
    /// 0 means "the full slice" (mirrors absent JS property).
    pub slice_size: u64,
    /// cap on compute threads per non-tail flush. 0 = automatic
    /// (nouts/6+1, tuned for creation shapes where the input feed
    /// genuinely competes for cores). Reconstruction feeds are cheap
    /// reads while the multiply dominates, so repair overrides this.
    pub flush_threads: u32,
}

/// OpenCL backend allocation for a GfProc.
#[derive(Debug, Clone)]
pub struct OclSpec {
    /// Platform index; -1 = default platform.
    pub platform: i32,
    /// Device index; -1 = default device.
    pub device: i32,
    /// Bytes of each slice this device covers.
    pub slice_size: u64,
    /// Byte offset within each slice where this proc's range starts; the composite splits slices across devices by byte range.
    pub slice_offset: u64,
    /// OpenCL method id (GfOclMethod); 0 = auto.
    pub method: i32,
    /// 0 inherits the CPU checksum method.
    pub cksum_method: i32,
    /// Inputs per multiply batch; -1 = default.
    pub input_batchsize: i32,
    /// Minimum inputs per multiply batch; -1 = default.
    pub input_minbatchsize: i32,
    /// Target kernel iterations per launch.
    pub target_iters: u32,
    /// Preferred inputs grouped per multiply batch.
    pub target_grouping: u32,
}

/// Events delivered by a processor (replaces JS callbacks).
/// Completed buffers are returned inside the events, mirroring the
/// Buffer argument the JS callbacks received.
#[derive(Debug)]
pub enum ProcEvent {
    /// An input slice was consumed; the submission buffer is returned.
    InputDone {
        /// Submission token correlating the event with its request.
        token: u64,
        /// Index of the consumed input slice.
        input_index: i64,
        /// The submission buffer, returned for reuse.
        buf: SliceBuf,
    },
    /// end_input processing finished; outputs may now be fetched.
    Ended {
        /// Submission token correlating the event with its request.
        token: u64,
    },
    /// Output fetch completed; the output buffer is returned filled.
    OutputDone {
        /// Submission token correlating the event with its request.
        token: u64,
        /// Whether the output checksum was verified.
        cksum_valid: bool,
        /// The output buffer, filled with the fetched slice data.
        buf: SliceBuf,
    },
    /// Progress: number of inputs currently staged.
    Progress {
        /// Number of inputs currently staged.
        num_inputs: i64,
    },
    /// Asynchronous error.
    Error {
        /// Submission token correlating the event with its request.
        token: u64,
        /// JS-equivalent error text.
        message: String,
    },
}

/// Result of an add_input call.
#[derive(Debug)]
pub enum AddResult {
    /// Input accepted; an InputDone event will arrive for the token.
    Accepted,
    /// Staging areas full; the buffer is returned to the caller,
    /// who should wait for progress and retry.
    Full(SliceBuf),
}

/// One compute backend instance (equivalent to addon GfProc).
pub trait GfProc: Send {
    /// Opaque id identifying this proc in wait_event results.
    fn proc_id(&self) -> usize;

    /// Returns the actual number of threads in use.
    fn set_num_threads(&mut self, threads: i32) -> Result<i32>;
    /// Adjust the slice size for a trailing partial slice.
    fn set_current_slice_size(&mut self, slice_size: u64) -> Result<()>;
    /// exponents == None => all exponents default to 1 (C++ setRecoverySlices).
    fn set_recovery_slices(&mut self, exponents: Option<&[u16]>, count: usize) -> Result<()>;
    /// Release working memory without tearing the proc down.
    fn free_mem(&mut self) -> Result<()>;

    /// Submit one input slice. On Accepted the backend owns the buffer until
    /// the InputDone event returns it; on Full it is returned immediately.
    fn add_input(&mut self, buf: SliceBuf, input_index: i32, token: u64) -> Result<AddResult>;

    /// Submit one input slice in repair mode: coefficients are supplied
    /// directly (one per recovery output, from the inverted recovery matrix)
    /// instead of being derived from an input index. Backends that only
    /// support creation reject this by default.
    fn add_input_coeffs(
        &mut self,
        buf: SliceBuf,
        coeffs: Vec<u16>,
        token: u64,
    ) -> Result<AddResult> {
        let _ = (buf, coeffs, token);
        Err(BackendError::new("repair inputs not supported by backend"))
    }
    /// Signal that no more inputs will arrive; an Ended event follows once processing finished.
    fn end_input(&mut self, token: u64) -> Result<()>;
    /// Fetch one recovery output slice into `out`; an OutputDone event returns it filled.
    fn get_output(&mut self, output_index: i32, out: SliceBuf, token: u64) -> Result<()>;
    /// Enable or disable Progress events.
    fn set_progress(&mut self, on: bool) -> Result<()>;
    /// Current runtime configuration of this proc.
    fn info(&mut self) -> Result<GfInfo>;
    /// Deinit: wait for in-flight work, release native resources.
    fn close(&mut self) -> Result<()>;
}

/// Factory + global capability surface for a compute backend.
pub trait ComputeBackend {
    /// Processor instances created by this backend.
    type Proc: GfProc;
    /// Per-file input hasher type.
    type InputHasher: HasherInput;
    /// Multi-region output hasher type.
    type OutputHasher: HasherOutput;

    /// Create a processor covering slices at the given size, split across CPU and/or OpenCL allocations, with the given number of staging areas.
    fn new_proc(
        &mut self,
        slice_size: u64,
        cpu: Option<&CpuSpec>,
        ocl: &[OclSpec],
        staging_areas: i32,
    ) -> Result<Self::Proc>;

    /// Wait for the next event from any processor owned by this backend.
    /// Returns (proc_id, event). None only if the backend is torn down.
    fn wait_event(&mut self, timeout_ms: i32) -> Option<(usize, ProcEvent)>;

    /// Static info for a GF16 method id.
    fn gf_info(method: i32) -> Result<MethodInfo>
    where
        Self: Sized;
    /// Select the input-hasher method; false when unsupported on this CPU.
    fn set_inhash_method(method: i32) -> bool
    where
        Self: Sized;
    /// Select the output-hasher method level.
    fn set_outhash_method(level: i32)
    where
        Self: Sized;
    /// Name of the active input-hasher method.
    fn inhash_method_name() -> &'static str
    where
        Self: Sized;
    /// Name of the active output-hasher method.
    fn outhash_method_name() -> &'static str
    where
        Self: Sized;

    /// Enumerate OpenCL platforms. Err when the runtime cannot load.
    fn opencl_platforms(&mut self) -> Result<Vec<OclPlatform>>;
    /// Index of the platform the implementation considers default.
    fn opencl_default_platform(&mut self) -> i32;
    /// `PAR2ProcOCL::defaultDeviceId` - first available GPU on the platform,
    /// else first available device, else -1.
    fn opencl_default_device(&mut self, platform: i32) -> i32;
    /// `opencl_device_info` - resolves -1 defaults; returns (resolved
    /// platform id, device info) or None when invalid (JS returns undefined).
    fn opencl_device_info(
        &mut self,
        platform: i32,
        device: i32,
    ) -> Result<Option<(i32, OclDevice)>>;

    /// Create a per-file input hasher; `block_out` is captured and receives the 20-byte per-slice records until `end` hands it back.
    fn new_input_hasher(
        &mut self,
        slice_size: u64,
        block_out: Box<[u8]>,
    ) -> Result<Self::InputHasher>;
    /// Create a multi-region output hasher for `regions` equal-length streams.
    fn new_output_hasher(&mut self, regions: u32) -> Result<Self::OutputHasher>;
}

/// Per-file input hasher: per-slice MD5+CRC32 records + final file MD5.
/// Mirrors addon HasherInput (slice-boundary splitting is internal).
/// block_out was captured at construction and receives 20-byte records;
/// `end` hands it back.
pub trait HasherInput: Send {
    /// Feed data; must be serialised by the caller per hasher.
    fn update(&mut self, buf: &[u8]) -> Result<()>;
    /// Writes the 16-byte file MD5 to `out`, then returns the block_out
    /// buffer (with all per-slice records written). The hasher is finished.
    fn end(&mut self, out: &mut [u8]) -> Result<Box<[u8]>>;
    /// Rewind for reuse with another file.
    fn reset(&mut self) -> Result<()>;
    /// Deposit a file MD5 computed outside the hasher (lane-split read
    /// thread). Backends that hash the file lane internally ignore it.
    fn set_file_md5(&mut self, _md5: &[u8; 16]) {}
    /// Deposit per-slice lane0 chain states emitted by the read thread
    /// (one per slice boundary, in order). Ignored by self-contained
    /// hashers.
    fn set_block_states(&mut self, _states: &[[u32; 4]]) {}
}

/// Multi-region output hasher (MD5Multi): hashes N equal-length buffers.
/// Mirrors addon HasherOutput.
pub trait HasherOutput: Send {
    /// `bufs.len()` must equal the region count; all bufs must be equal len.
    fn update(&mut self, bufs: &[&[u8]]) -> Result<()>;
    /// Writes regions*16 bytes of MD5s to out.
    fn get(&mut self, out: &mut [u8]) -> Result<()>;
    /// Rewind all region states for reuse.
    fn reset(&mut self) -> Result<()>;
}

impl GfProc for Box<dyn GfProc> {
    fn proc_id(&self) -> usize {
        (**self).proc_id()
    }
    fn set_num_threads(&mut self, threads: i32) -> Result<i32> {
        (**self).set_num_threads(threads)
    }
    fn set_current_slice_size(&mut self, slice_size: u64) -> Result<()> {
        (**self).set_current_slice_size(slice_size)
    }
    fn set_recovery_slices(&mut self, exponents: Option<&[u16]>, count: usize) -> Result<()> {
        (**self).set_recovery_slices(exponents, count)
    }
    fn free_mem(&mut self) -> Result<()> {
        (**self).free_mem()
    }
    fn add_input(&mut self, buf: SliceBuf, input_index: i32, token: u64) -> Result<AddResult> {
        (**self).add_input(buf, input_index, token)
    }
    fn end_input(&mut self, token: u64) -> Result<()> {
        (**self).end_input(token)
    }
    fn get_output(&mut self, output_index: i32, out: SliceBuf, token: u64) -> Result<()> {
        (**self).get_output(output_index, out, token)
    }
    fn set_progress(&mut self, on: bool) -> Result<()> {
        (**self).set_progress(on)
    }
    fn info(&mut self) -> Result<GfInfo> {
        (**self).info()
    }
    fn close(&mut self) -> Result<()> {
        (**self).close()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    #[test]
    fn shared_views_expose_backing_windows() {
        let backing = SharedVec::new(vec![1u8, 2, 3, 4, 5, 6], |_v| {});
        let a = SliceBuf::shared_view(&backing, 0, 3);
        let b = SliceBuf::shared_view(&backing, 3, 3);
        assert_eq!(a.as_bytes(), &[1, 2, 3]);
        assert_eq!(b.as_bytes(), &[4, 5, 6]);
        assert_eq!(a.len, 3);
    }

    #[test]
    fn shared_backing_reclaims_only_after_last_view_drops() {
        let (tx, rx) = channel();
        let backing = SharedVec::new(vec![0u8; 8], move |v| {
            tx.send(v.len()).unwrap();
        });
        let a = SliceBuf::shared_view(&backing, 0, 4);
        let b = SliceBuf::shared_view(&backing, 4, 4);
        drop(backing); // the creator's handle going away must not reclaim
        assert!(rx.try_recv().is_err());
        drop(a);
        assert!(rx.try_recv().is_err());
        drop(b);
        assert_eq!(rx.try_recv().unwrap(), 8);
    }

    #[test]
    fn release_storage_drops_view_early_without_corrupting_others() {
        let (tx, rx) = channel();
        let backing = SharedVec::new(vec![9u8; 4], move |v| {
            tx.send(v.len()).unwrap();
        });
        let mut a = SliceBuf::shared_view(&backing, 0, 2);
        let b = SliceBuf::shared_view(&backing, 2, 2);
        drop(backing);
        a.release_storage();
        assert!(rx.try_recv().is_err());
        // the surviving view still reads correct bytes
        assert_eq!(b.as_bytes(), &[9, 9]);
        drop(b);
        assert_eq!(rx.try_recv().unwrap(), 4);
    }

    #[test]
    fn into_vec_copies_out_of_shared_view() {
        let backing = SharedVec::new(vec![5u8, 6, 7, 8], |_v| {});
        let v = SliceBuf::shared_view(&backing, 1, 2).into_vec();
        assert_eq!(v, vec![6, 7]);
    }

    #[test]
    fn shared_view_rejects_out_of_range() {
        let backing = SharedVec::new(vec![0u8; 4], |_v| {});
        let r = std::panic::catch_unwind(|| {
            let _ = SliceBuf::shared_view(&backing, 2, 3);
        });
        assert!(r.is_err());
    }
}
