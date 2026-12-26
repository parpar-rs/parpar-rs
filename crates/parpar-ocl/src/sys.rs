//! Raw OpenCL API loaded at runtime via dlopen - keeps libOpenCL an
//! optional dependency: `load()` returns None when no ICD is present.

#[cfg(unix)]
use std::ffi::CStr;
use std::ffi::{c_char, c_int, c_uint, c_ulong, c_void, CString};
use std::sync::OnceLock;

/// cl_platform_id handle.
pub type ClPlatformId = *mut c_void;
/// cl_device_id handle.
pub type ClDeviceId = *mut c_void;
/// cl_context handle.
pub type ClContext = *mut c_void;
/// cl_command_queue handle.
pub type ClQueue = *mut c_void;
/// cl_mem handle.
pub type ClMem = *mut c_void;
/// cl_program handle.
pub type ClProgram = *mut c_void;
/// cl_kernel handle.
pub type ClKernel = *mut c_void;
/// cl_event handle.
pub type ClEvent = *mut c_void;
/// cl_int.
pub type ClInt = c_int;
/// cl_uint.
pub type ClUint = c_uint;
/// cl_ulong.
pub type ClUlong = c_ulong;
/// cl_bool.
pub type ClBool = ClUint;
/// cl_device_type bitfield.
pub type ClDeviceType = u64;
/// cl_device_local_mem_type.
pub type ClDeviceLocalMemType = c_uint;
/// cl_map_flags bitfield.
pub type ClMapFlags = u64;
/// cl_mem_flags bitfield.
pub type ClMemFlags = u64;
/// cl_device_info selector.
pub type ClDeviceInfo = c_uint;
/// cl_platform_info selector.
pub type ClPlatformInfo = c_uint;
/// cl_kernel_work_group_info selector.
pub type ClKernelWorkGroupInfo = c_uint;
/// cl_context_properties element.
pub type ClContextProperties = isize;
/// cl_queue_properties element.
pub type ClQueueProperties = isize;
/// cl_program_build_info selector.
pub type ClProgramBuildInfo = c_uint;
/// cl_kernel_info selector.
pub type ClKernelInfo = c_uint;

/// OpenCL success status.
pub const CL_SUCCESS: ClInt = 0;
/// OpenCL device-not-found status.
pub const CL_DEVICE_NOT_FOUND: ClInt = -1;
/// Device type selector matching every device class.
pub const CL_DEVICE_TYPE_ALL: ClDeviceType = 0xFFFFFFFF;
/// GPU device type bit.
pub const CL_DEVICE_TYPE_GPU: ClDeviceType = 1 << 2;
/// Device info selector: device availability.
pub const CL_DEVICE_AVAILABLE: ClDeviceInfo = 0x1027;
/// Device info selector: compiler availability.
pub const CL_DEVICE_COMPILER_AVAILABLE: ClDeviceInfo = 0x1028;
/// Device info selector: little-endian flag.
pub const CL_DEVICE_ENDIAN_LITTLE: ClDeviceInfo = 0x1026;
/// Device info selector: device name string.
pub const CL_DEVICE_NAME: ClDeviceInfo = 0x102B;
/// Device info selector: PCI vendor id.
pub const CL_DEVICE_VENDOR_ID: ClDeviceInfo = 0x1001;
/// Device info selector: device type bitfield.
pub const CL_DEVICE_TYPE: ClDeviceInfo = 0x1000;
/// Device info selector: global memory size.
pub const CL_DEVICE_GLOBAL_MEM_SIZE: ClDeviceInfo = 0x101F;
/// Device info selector: maximum workgroup size.
pub const CL_DEVICE_MAX_WORK_GROUP_SIZE: ClDeviceInfo = 0x1004;
/// Device info selector: compute unit count.
pub const CL_DEVICE_MAX_COMPUTE_UNITS: ClDeviceInfo = 0x1002;
/// Device info selector: global memory cache size.
pub const CL_DEVICE_GLOBAL_MEM_CACHE_SIZE: ClDeviceInfo = 0x101E;
/// Device info selector: maximum constant buffer size.
pub const CL_DEVICE_MAX_CONSTANT_BUFFER_SIZE: ClDeviceInfo = 0x1020;
/// Device info selector: local memory size.
pub const CL_DEVICE_LOCAL_MEM_SIZE: ClDeviceInfo = 0x1023;
/// Device info selector: local memory type.
pub const CL_DEVICE_LOCAL_MEM_TYPE: ClDeviceInfo = 0x1022;
/// Device info selector: maximum single allocation size.
pub const CL_DEVICE_MAX_MEM_ALLOC_SIZE: ClDeviceInfo = 0x1010;
/// Device info selector: unified host memory flag.
pub const CL_DEVICE_HOST_UNIFIED_MEMORY: ClDeviceInfo = 0x1035;
/// Platform info selector: platform name string.
pub const CL_PLATFORM_NAME: ClPlatformInfo = 0x0902;
/// OpenCL boolean true.
pub const CL_TRUE: ClBool = 1;
/// OpenCL boolean false.
pub const CL_FALSE: ClBool = 0;
/// Map flag: read access.
pub const CL_MAP_READ: ClMapFlags = 1;
/// Map flag: write access.
pub const CL_MAP_WRITE: ClMapFlags = 1 << 1;
/// Map flag: write access with region invalidation.
pub const CL_MAP_WRITE_INVALIDATE_REGION: ClMapFlags = 1 << 2;
/// Memory flag: read-write buffer.
pub const CL_MEM_READ_WRITE: ClMemFlags = 1 << 0;
/// Local memory type: global memory backing.
pub const CL_GLOBAL: ClDeviceLocalMemType = 2;
/// Kernel info selector: preferred workgroup size multiple.
pub const CL_KERNEL_PREFERRED_WORK_GROUP_SIZE_MULTIPLE: ClKernelWorkGroupInfo = 0x11B3;
/// Program build info selector: build log string.
pub const CL_PROGRAM_BUILD_LOG: ClProgramBuildInfo = 0x1183;
/// Kernel info selector: function name string.
pub const CL_KERNEL_FUNCTION_NAME: ClKernelInfo = 0x1190;
/// Kernel info selector: argument count.
pub const CL_KERNEL_NUM_ARGS: ClKernelInfo = 0x1191;
/// Platform info selector: platform version string.
pub const CL_PLATFORM_VERSION: ClPlatformInfo = 0x0901;
/// Device info selector: OpenCL version string.
pub const CL_DEVICE_VERSION: ClDeviceInfo = 0x102F;
/// Device info selector: preferred vector width for short.
pub const CL_DEVICE_PREFERRED_VECTOR_WIDTH_SHORT: ClDeviceInfo = 0x1007;
/// Device info selector: preferred vector width for char.
pub const CL_DEVICE_PREFERRED_VECTOR_WIDTH_CHAR: ClDeviceInfo = 0x1006;
/// Memory flag: read-only buffer.
pub const CL_MEM_READ_ONLY: ClMemFlags = 1 << 2;
/// Memory flag: allocate in host memory.
pub const CL_MEM_ALLOC_HOST_PTR: ClMemFlags = 1 << 4;
/// Memory flag: host writes only.
pub const CL_MEM_HOST_WRITE_ONLY: ClMemFlags = 1 << 7;
/// Memory flag: host reads only.
pub const CL_MEM_HOST_READ_ONLY: ClMemFlags = 1 << 8;
/// Event info selector: command execution status.
pub const CL_EVENT_COMMAND_EXECUTION_STATUS: c_uint = 0x11D3;
/// Event execution status: complete.
pub const CL_COMPLETE: ClInt = 0x0;

/// cl_event_info selector type.
pub type ClEventInfo = c_uint;

#[allow(non_snake_case)]
/// Dynamically loaded OpenCL library entry points.
pub struct Cl {
    /// clGetPlatformIDs entry point.
    pub clGetPlatformIDs: unsafe extern "C" fn(c_uint, *mut ClPlatformId, *mut c_uint) -> ClInt,
    /// clGetPlatformInfo entry point.
    pub clGetPlatformInfo:
        unsafe extern "C" fn(ClPlatformId, ClPlatformInfo, usize, *mut c_void, *mut usize) -> ClInt,
    /// clGetDeviceIDs entry point.
    pub clGetDeviceIDs: unsafe extern "C" fn(
        ClPlatformId,
        ClDeviceType,
        c_uint,
        *mut ClDeviceId,
        *mut c_uint,
    ) -> ClInt,
    /// clGetDeviceInfo entry point.
    pub clGetDeviceInfo:
        unsafe extern "C" fn(ClDeviceId, ClDeviceInfo, usize, *mut c_void, *mut usize) -> ClInt,
    /// clCreateContext entry point.
    pub clCreateContext: unsafe extern "C" fn(
        *const ClContextProperties,
        c_uint,
        *const ClDeviceId,
        *mut c_void,
        *mut c_void,
        *mut ClInt,
    ) -> ClContext,
    /// clCreateCommandQueue entry point.
    pub clCreateCommandQueue:
        unsafe extern "C" fn(ClContext, ClDeviceId, ClQueueProperties, *mut ClInt) -> ClQueue,
    /// clCreateBuffer entry point.
    pub clCreateBuffer:
        unsafe extern "C" fn(ClContext, ClMemFlags, usize, *mut c_void, *mut ClInt) -> ClMem,
    /// clEnqueueWriteBuffer entry point.
    pub clEnqueueWriteBuffer: unsafe extern "C" fn(
        ClQueue,
        ClMem,
        ClBool,
        usize,
        usize,
        *const c_void,
        c_uint,
        *const ClEvent,
        *mut ClEvent,
    ) -> ClInt,
    /// clEnqueueMapBuffer entry point.
    pub clEnqueueMapBuffer: unsafe extern "C" fn(
        ClQueue,
        ClMem,
        ClBool,
        ClMapFlags,
        usize,
        usize,
        c_uint,
        *const ClEvent,
        *mut ClEvent,
        *mut ClInt,
    ) -> *mut c_void,
    /// clEnqueueUnmapMemObject entry point.
    pub clEnqueueUnmapMemObject: unsafe extern "C" fn(
        ClQueue,
        ClMem,
        *mut c_void,
        c_uint,
        *const ClEvent,
        *mut ClEvent,
    ) -> ClInt,
    /// clCreateProgramWithSource entry point.
    pub clCreateProgramWithSource: unsafe extern "C" fn(
        ClContext,
        c_uint,
        *const *const c_char,
        *const usize,
        *mut ClInt,
    ) -> ClProgram,
    /// clBuildProgram entry point.
    pub clBuildProgram: unsafe extern "C" fn(
        ClProgram,
        c_uint,
        *const ClDeviceId,
        *const c_char,
        *mut c_void,
        *mut c_void,
    ) -> ClInt,
    /// clGetProgramBuildInfo entry point.
    pub clGetProgramBuildInfo: unsafe extern "C" fn(
        ClProgram,
        ClDeviceId,
        ClProgramBuildInfo,
        usize,
        *mut c_void,
        *mut usize,
    ) -> ClInt,
    /// clCreateKernel entry point.
    pub clCreateKernel: unsafe extern "C" fn(ClProgram, *const c_char, *mut ClInt) -> ClKernel,
    /// clGetKernelInfo entry point.
    pub clGetKernelInfo:
        unsafe extern "C" fn(ClKernel, ClKernelInfo, usize, *mut c_void, *mut usize) -> ClInt,
    /// clGetKernelWorkGroupInfo entry point.
    pub clGetKernelWorkGroupInfo: unsafe extern "C" fn(
        ClKernel,
        ClDeviceId,
        ClKernelWorkGroupInfo,
        usize,
        *mut c_void,
        *mut usize,
    ) -> ClInt,
    /// clSetKernelArg entry point.
    pub clSetKernelArg: unsafe extern "C" fn(ClKernel, c_uint, usize, *const c_void) -> ClInt,
    /// clEnqueueNDRangeKernel entry point.
    pub clEnqueueNDRangeKernel: unsafe extern "C" fn(
        ClQueue,
        ClKernel,
        c_uint,
        *const usize,
        *const usize,
        *const usize,
        c_uint,
        *const ClEvent,
        *mut ClEvent,
    ) -> ClInt,
    /// clFlush entry point.
    pub clFlush: unsafe extern "C" fn(ClQueue) -> ClInt,
    /// clFinish entry point.
    pub clFinish: unsafe extern "C" fn(ClQueue) -> ClInt,
    /// clWaitForEvents entry point.
    pub clWaitForEvents: unsafe extern "C" fn(c_uint, *const ClEvent) -> ClInt,
    /// clGetEventInfo entry point.
    pub clGetEventInfo:
        unsafe extern "C" fn(ClEvent, ClEventInfo, usize, *mut c_void, *mut usize) -> ClInt,
    /// clReleaseEvent entry point.
    pub clReleaseEvent: unsafe extern "C" fn(ClEvent) -> ClInt,
    /// clReleaseMemObject entry point.
    pub clReleaseMemObject: unsafe extern "C" fn(ClMem) -> ClInt,
    /// clReleaseKernel entry point.
    pub clReleaseKernel: unsafe extern "C" fn(ClKernel) -> ClInt,
    /// clReleaseProgram entry point.
    pub clReleaseProgram: unsafe extern "C" fn(ClProgram) -> ClInt,
    /// clReleaseCommandQueue entry point.
    pub clReleaseCommandQueue: unsafe extern "C" fn(ClQueue) -> ClInt,
    /// clReleaseContext entry point.
    pub clReleaseContext: unsafe extern "C" fn(ClContext) -> ClInt,
}

// Runtime loader - same library names/semantics as gf16/opencl-include/cl.c:
// POSIX: libOpenCL.so -> .so.1 -> .so.1.0.0 via dlopen; Windows: OpenCL.dll
// via LoadLibrary. PARPAR_OCL_LIBRARY overrides the search.
#[cfg(unix)]
mod dl {
    use super::*;
    extern "C" {
        fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn dlclose(handle: *mut c_void) -> c_int;
        fn dlerror() -> *mut c_char;
    }
    // RTLD_LOCAL is 0 - do not OR it in. Value 4 is RTLD_NOLOAD, which
    // silently refuses to load anything not already mapped.
    const RTLD_NOW: c_int = 2;
    pub const CANDIDATES: [&str; 3] = ["libOpenCL.so", "libOpenCL.so.1", "libOpenCL.so.1.0.0"];
    pub fn open(name: &str) -> *mut c_void {
        let cname = CString::new(name).unwrap();
        unsafe { dlopen(cname.as_ptr(), RTLD_NOW) }
    }
    pub fn sym(h: *mut c_void, name: &str) -> *mut c_void {
        let s = CString::new(name).unwrap();
        unsafe { dlsym(h, s.as_ptr()) }
    }
    pub fn close(h: *mut c_void) {
        unsafe { dlclose(h) };
    }
    pub fn err() -> Option<String> {
        let e = unsafe { dlerror() };
        if e.is_null() {
            None
        } else {
            Some(unsafe { CStr::from_ptr(e) }.to_string_lossy().into_owned())
        }
    }
}

#[cfg(windows)]
mod dl {
    use super::*;
    extern "system" {
        fn LoadLibraryW(name: *const u16) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
        fn FreeLibrary(module: *mut c_void) -> i32;
    }
    pub const CANDIDATES: [&str; 1] = ["OpenCL.dll"];
    pub fn open(name: &str) -> *mut c_void {
        let w: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe { LoadLibraryW(w.as_ptr()) }
    }
    pub fn sym(h: *mut c_void, name: &str) -> *mut c_void {
        let s = CString::new(name).unwrap();
        unsafe { GetProcAddress(h, s.as_ptr()) }
    }
    pub fn close(h: *mut c_void) {
        unsafe { FreeLibrary(h) };
    }
    pub fn err() -> Option<String> {
        None
    }
}

static CL: OnceLock<Option<Cl>> = OnceLock::new();

/// Get the loaded OpenCL table, or None when no ICD is installed.
pub fn cl() -> Option<&'static Cl> {
    CL.get_or_init(load_cl).as_ref()
}

fn load_cl() -> Option<Cl> {
    // PARPAR_OCL_LIBRARY overrides the soname search (tests + custom ICDs)
    let candidates: Vec<String> = match std::env::var("PARPAR_OCL_LIBRARY") {
        Ok(v) if !v.is_empty() => vec![v],
        _ => dl::CANDIDATES.iter().map(|s| s.to_string()).collect(),
    };
    for name in &candidates {
        let h = dl::open(name);
        if h.is_null() {
            if let Some(e) = dl::err() {
                eprintln!("dlopen {}: {}", name, e);
            }
            continue;
        }
        macro_rules! sym {
            ($n:literal) => {{
                let p = dl::sym(h, $n);
                if p.is_null() {
                    dl::close(h);
                    eprintln!("libOpenCL: missing symbol {}", $n);
                    return None;
                }
                unsafe { std::mem::transmute(p) }
            }};
        }
        return Some(Cl {
            clGetPlatformIDs: sym!("clGetPlatformIDs"),
            clGetPlatformInfo: sym!("clGetPlatformInfo"),
            clGetDeviceIDs: sym!("clGetDeviceIDs"),
            clGetDeviceInfo: sym!("clGetDeviceInfo"),
            clCreateContext: sym!("clCreateContext"),
            clCreateCommandQueue: sym!("clCreateCommandQueue"),
            clCreateBuffer: sym!("clCreateBuffer"),
            clEnqueueWriteBuffer: sym!("clEnqueueWriteBuffer"),
            clEnqueueMapBuffer: sym!("clEnqueueMapBuffer"),
            clEnqueueUnmapMemObject: sym!("clEnqueueUnmapMemObject"),
            clCreateProgramWithSource: sym!("clCreateProgramWithSource"),
            clBuildProgram: sym!("clBuildProgram"),
            clGetProgramBuildInfo: sym!("clGetProgramBuildInfo"),
            clCreateKernel: sym!("clCreateKernel"),
            clGetKernelInfo: sym!("clGetKernelInfo"),
            clGetKernelWorkGroupInfo: sym!("clGetKernelWorkGroupInfo"),
            clSetKernelArg: sym!("clSetKernelArg"),
            clEnqueueNDRangeKernel: sym!("clEnqueueNDRangeKernel"),
            clFlush: sym!("clFlush"),
            clFinish: sym!("clFinish"),
            clWaitForEvents: sym!("clWaitForEvents"),
            clGetEventInfo: sym!("clGetEventInfo"),
            clReleaseEvent: sym!("clReleaseEvent"),
            clReleaseMemObject: sym!("clReleaseMemObject"),
            clReleaseKernel: sym!("clReleaseKernel"),
            clReleaseProgram: sym!("clReleaseProgram"),
            clReleaseCommandQueue: sym!("clReleaseCommandQueue"),
            clReleaseContext: sym!("clReleaseContext"),
        });
    }
    None
}
