//! Raw FFI bindings to the ParPar C++ compute backend via parpar_shim.h.
//!
//! These declarations are hand-maintained to mirror the shim header exactly.
//! All functions are unsafe; callers must uphold the buffer-lifetime and
//! serialisation contracts documented in parpar_shim.h.

use std::os::raw::{c_char, c_int, c_void};

#[repr(C)]
/// Opaque backend context (event hub); see parpar_shim.h.
pub struct pps_ctx {
    _private: [u8; 0],
}
#[repr(C)]
/// Opaque GF processor instance.
pub struct pps_gfp {
    _private: [u8; 0],
}
#[repr(C)]
/// Opaque per-file input hasher.
pub struct pps_hin {
    _private: [u8; 0],
}
#[repr(C)]
/// Opaque multi-region output hasher.
pub struct pps_hout {
    _private: [u8; 0],
}

/// Event kind: an input slice was consumed.
pub const PPS_EV_INPUT_DONE: c_int = 1;
/// Event kind: end_input processing finished.
pub const PPS_EV_ENDED: c_int = 2;
/// Event kind: output fetch completed.
pub const PPS_EV_OUTPUT_DONE: c_int = 3;
/// Event kind: progress report.
pub const PPS_EV_PROGRESS: c_int = 4;
/// Event kind: asynchronous error.
pub const PPS_EV_ERROR: c_int = 5;

#[repr(C)]
#[derive(Copy, Clone)]
/// Event envelope delivered by pps_wait_event.
pub struct pps_event {
    /// Processor instance the event originated from.
    pub proc_: *mut pps_gfp,
    /// Event kind (PPS_EV_* constants).
    pub kind: c_int,
    /// Submission token correlating the event with its request.
    pub token: u64,
    /// Kind-dependent payload (input index, staged-input count, checksum-valid flag).
    pub value: i64,
    /// Nonzero when the event carries an error; `errbuf` then holds the message.
    pub err: c_int,
    /// Nul-terminated error text, valid when `err` is nonzero.
    pub errbuf: [c_char; 192],
}

#[repr(C)]
#[derive(Copy, Clone)]
/// CPU backend allocation for a processor; mirrors the C++ PAR2Proc cpu spec.
pub struct pps_cpu_spec {
    /// GF method id; 0 = auto.
    pub method: c_int,
    /// Inputs per multiply batch.
    pub input_batchsize: u32,
    /// Minimum inputs per multiply batch.
    pub input_minbatchsize: u32,
    /// Chunk size override; 0 = method default.
    pub chunk_size: u32,
    /// Byte offset within each slice where this proc's range starts; the composite splits slices across devices by byte range.
    pub slice_offset: u64,
    /// Bytes of each slice this proc covers; 0 means the full slice.
    pub slice_size: u64,
}

#[repr(C)]
#[derive(Copy, Clone)]
/// OpenCL backend allocation for a processor.
pub struct pps_ocl_spec {
    /// Platform index; -1 = default platform.
    pub platform: c_int,
    /// Device index; -1 = default device.
    pub device: c_int,
    /// Bytes of each slice this device covers.
    pub slice_size: u64,
    /// Byte offset within each slice where this proc's range starts; the composite splits slices across devices by byte range.
    pub slice_offset: u64,
    /// OpenCL method id; 0 = auto.
    pub method: c_int,
    /// Checksum method override; 0 inherits the CPU method.
    pub cksum_method: c_int,
    /// Inputs per multiply batch; -1 = default.
    pub input_batchsize: c_int,
    /// Minimum inputs per multiply batch; -1 = default.
    pub input_minbatchsize: c_int,
    /// Target kernel iterations per launch.
    pub target_iters: u32,
    /// Preferred inputs grouped per multiply batch.
    pub target_grouping: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
/// Runtime CPU-backend info reported by a processor.
pub struct pps_gf_cpu_info {
    /// Number of compute threads in use.
    pub threads: c_int,
    /// Nul-terminated human-readable kernel description.
    pub method_desc: [c_char; 64],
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
    pub num_output_slices: c_int,
}

#[repr(C)]
#[derive(Copy, Clone)]
/// Runtime OpenCL-backend info reported by a processor.
pub struct pps_gf_ocl_info {
    /// Nul-terminated device name.
    pub device_name: [c_char; 128],
    /// Nul-terminated human-readable kernel description.
    pub method_desc: [c_char; 64],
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
    pub num_output_slices: c_int,
}

#[repr(C)]
#[derive(Copy, Clone)]
/// Static info for one GF16 kernel method.
pub struct pps_method_info {
    /// Method identifier.
    pub id: c_int,
    /// Nul-terminated kernel name.
    pub name: [c_char; 64],
    /// Required input alignment in bytes.
    pub alignment: u64,
    /// Output stride in bytes.
    pub stride: u64,
    /// Preferred chunk size in bytes.
    pub target_chunk: u64,
    /// Preferred inputs grouped per multiply batch.
    pub target_grouping: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
/// OpenCL device descriptor.
pub struct pps_ocl_dev {
    /// Device index within its platform.
    pub id: c_int,
    /// Nul-terminated device name.
    pub name: [c_char; 256],
    /// PCI vendor id.
    pub vendor_id: i32,
    /// Nonzero when the device is available for use.
    pub available: c_int,
    /// Nonzero when the device is supported by the kernels.
    pub supported: c_int,
    /// Nul-terminated device type string ("cpu"/"gpu"/"accelerator").
    pub type_: [c_char; 16],
    /// Global memory size in bytes.
    pub memory_global: u64,
    /// Global memory cache size in bytes.
    pub cache_global: u64,
    /// Nonzero when the device uses unified host/device memory.
    pub memory_unified: c_int,
    /// Maximum constant buffer size in bytes.
    pub memory_constant: u64,
    /// Local memory size in bytes; meaningful only when `has_memory_local` is nonzero.
    pub memory_local: u64,
    /// Nonzero when `memory_local` is valid (absent for unified-memory devices).
    pub has_memory_local: c_int,
    /// Maximum single allocation size in bytes.
    pub memory_max_alloc: u64,
    /// Maximum workgroup size.
    pub workgroup_limit: u32,
    /// Required workgroup size multiple.
    pub workgroup_multiple: u32,
    /// Number of compute units.
    pub compute_units: u32,
}

unsafe impl Send for pps_ctx {}
unsafe impl Sync for pps_ctx {}
unsafe impl Send for pps_gfp {}
unsafe impl Send for pps_hin {}
unsafe impl Send for pps_hout {}

extern "C" {
    /// Create a backend context.
    pub fn pps_ctx_new() -> *mut pps_ctx;
    /// Destroy a backend context and all processors it owns.
    pub fn pps_ctx_free(ctx: *mut pps_ctx);
    /// Wait for the next event from any processor of the context into `out`; nonzero return means an event was written.
    pub fn pps_wait_event(ctx: *mut pps_ctx, out: *mut pps_event, timeout_ms: c_int) -> c_int;

    /// Create a processor covering slices of `slice_size`, split across the cpu spec and `n_ocl` OpenCL specs, with the given number of staging areas.
    pub fn pps_gfp_new(
        ctx: *mut pps_ctx,
        slice_size: u64,
        cpu: *const pps_cpu_spec,
        ocl: *const pps_ocl_spec,
        n_ocl: usize,
        staging_areas: c_int,
        out: *mut *mut pps_gfp,
        errbuf: *mut c_char,
        errlen: usize,
    ) -> c_int;
    /// Set the compute thread count; returns the actual number in use.
    pub fn pps_gfp_set_num_threads(
        g: *mut pps_gfp,
        threads: c_int,
        errbuf: *mut c_char,
        errlen: usize,
    ) -> c_int;
    /// Adjust the slice size for a trailing partial slice.
    pub fn pps_gfp_set_current_slice_size(
        g: *mut pps_gfp,
        slice_size: u64,
        errbuf: *mut c_char,
        errlen: usize,
    ) -> c_int;
    /// Select recovery output exponents; NULL means all-default (creation mode).
    pub fn pps_gfp_set_recovery_slices(
        g: *mut pps_gfp,
        exponents: *const u16,
        n: usize,
        errbuf: *mut c_char,
        errlen: usize,
    ) -> c_int;
    /// Release processing memory without tearing the processor down.
    pub fn pps_gfp_free_mem(g: *mut pps_gfp, errbuf: *mut c_char, errlen: usize) -> c_int;
    /// Submit one input slice of `len` bytes; the buffer must stay valid until the input-done event.
    pub fn pps_gfp_add_input(
        g: *mut pps_gfp,
        buf: *const c_void,
        len: usize,
        input_index: c_int,
        token: u64,
        errbuf: *mut c_char,
        errlen: usize,
    ) -> c_int;
    /// Signal that no more inputs will arrive for this pass.
    pub fn pps_gfp_end_input(
        g: *mut pps_gfp,
        token: u64,
        errbuf: *mut c_char,
        errlen: usize,
    ) -> c_int;
    /// Fetch one recovery output slice into `out` (`out_len` bytes).
    pub fn pps_gfp_get_output(
        g: *mut pps_gfp,
        output_index: c_int,
        out: *mut c_void,
        out_len: usize,
        token: u64,
        errbuf: *mut c_char,
        errlen: usize,
    ) -> c_int;
    /// Enable or disable progress events.
    pub fn pps_gfp_set_progress(
        g: *mut pps_gfp,
        on: c_int,
        errbuf: *mut c_char,
        errlen: usize,
    ) -> c_int;
    /// Fill in runtime info: `has_cpu` flags CPU-backend presence, `cpu` receives its info, `n_ocl` the number of OpenCL allocations.
    pub fn pps_gfp_info(
        g: *mut pps_gfp,
        has_cpu: *mut c_int,
        cpu: *mut pps_gf_cpu_info,
        n_ocl: *mut c_int,
        errbuf: *mut c_char,
        errlen: usize,
    ) -> c_int;
    /// Fetch runtime info for the `index`-th OpenCL allocation.
    pub fn pps_gfp_ocl_info(
        g: *mut pps_gfp,
        index: c_int,
        out: *mut pps_gf_ocl_info,
        errbuf: *mut c_char,
        errlen: usize,
    ) -> c_int;
    /// Deinit: wait for in-flight work and release native resources, keeping the handle.
    pub fn pps_gfp_close(g: *mut pps_gfp, errbuf: *mut c_char, errlen: usize) -> c_int;
    /// Destroy a closed processor handle.
    pub fn pps_gfp_free(g: *mut pps_gfp) -> c_int;

    /// Static info for a GF16 method id; nonzero return on success.
    pub fn pps_gf_info(method: c_int, out: *mut pps_method_info) -> c_int;
    /// Select the input-hasher method; zero when unsupported on this CPU.
    pub fn pps_set_inhash(method: c_int) -> c_int;
    /// Select the output-hasher method level.
    pub fn pps_set_outhash(level: c_int);
    /// Nul-terminated name of the active input-hasher method.
    pub fn pps_inhash_method() -> *const c_char;
    /// Nul-terminated name of the active output-hasher method.
    pub fn pps_outhash_method() -> *const c_char;

    /// Load the OpenCL runtime; nonzero return on success.
    pub fn pps_ocl_load(errbuf: *mut c_char, errlen: usize) -> c_int;
    /// Index of the default OpenCL platform.
    pub fn pps_ocl_default_platform() -> c_int;
    /// Default device on a platform: first available GPU, else first available device, else -1.
    pub fn pps_ocl_default_device(platform: c_int) -> c_int;
    /// Number of OpenCL platforms.
    pub fn pps_ocl_platform_count() -> c_int;
    /// Copy the platform name into `buf` (capacity `len`).
    pub fn pps_ocl_platform_name(platform: c_int, buf: *mut c_char, len: usize) -> c_int;
    /// Number of devices on a platform.
    pub fn pps_ocl_device_count(platform: c_int) -> c_int;
    /// Fill `out` with the device descriptor.
    pub fn pps_ocl_device_info(platform: c_int, device: c_int, out: *mut pps_ocl_dev) -> c_int;

    /// Create a per-file input hasher writing 20-byte per-slice records into `block_out` (capacity `block_out_len`).
    pub fn pps_hin_new(slice_size: u64, block_out: *mut u8, block_out_len: usize) -> *mut pps_hin;
    /// Feed data; must be serialised by the caller.
    pub fn pps_hin_update(
        h: *mut pps_hin,
        buf: *const c_void,
        len: usize,
        errbuf: *mut c_char,
        errlen: usize,
    ) -> c_int;
    /// Finish: write the 16-byte file MD5 to `out` (`out_len` >= 16).
    pub fn pps_hin_end(
        h: *mut pps_hin,
        out: *mut u8,
        out_len: usize,
        errbuf: *mut c_char,
        errlen: usize,
    ) -> c_int;
    /// Rewind for reuse with another file.
    pub fn pps_hin_reset(h: *mut pps_hin, errbuf: *mut c_char, errlen: usize) -> c_int;
    /// Destroy the input hasher.
    pub fn pps_hin_free(h: *mut pps_hin);

    /// Create a multi-region output hasher for `regions` equal-length streams.
    pub fn pps_hout_new(regions: u32) -> *mut pps_hout;
    /// Feed `num_bufs` region buffers of `len` bytes each.
    pub fn pps_hout_update(
        h: *mut pps_hout,
        bufs: *const *const c_void,
        num_bufs: usize,
        len: usize,
        errbuf: *mut c_char,
        errlen: usize,
    ) -> c_int;
    /// Write regions*16 bytes of MD5s to `out` (capacity `out_len`).
    pub fn pps_hout_get(
        h: *mut pps_hout,
        out: *mut u8,
        out_len: usize,
        errbuf: *mut c_char,
        errlen: usize,
    ) -> c_int;
    /// Rewind all region states for reuse.
    pub fn pps_hout_reset(h: *mut pps_hout, errbuf: *mut c_char, errlen: usize) -> c_int;
    /// Destroy the output hasher.
    pub fn pps_hout_free(h: *mut pps_hout);
}
