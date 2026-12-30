//! Process RSS sampling and a counting global allocator.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Resident set size of this process in bytes, or `None` if unavailable.
pub fn rss_bytes() -> Option<u64> {
    platform_rss()
}

#[cfg(target_os = "macos")]
fn platform_rss() -> Option<u64> {
    const MACH_TASK_BASIC_INFO: i32 = 20;

    // Matches `#pragma pack(push, 4)` in mach/task_info.h.
    #[repr(C, packed(4))]
    struct MachTaskBasicInfo {
        virtual_size: u64,
        resident_size: u64,
        resident_size_max: u64,
        user_time: [i32; 2],
        system_time: [i32; 2],
        policy: i32,
        suspend_count: i32,
    }

    extern "C" {
        static mach_task_self_: u32;
        fn task_info(task: u32, flavor: i32, info: *mut i32, count: *mut u32) -> i32;
    }

    let mut info = MachTaskBasicInfo {
        virtual_size: 0,
        resident_size: 0,
        resident_size_max: 0,
        user_time: [0; 2],
        system_time: [0; 2],
        policy: 0,
        suspend_count: 0,
    };
    let mut count = (std::mem::size_of::<MachTaskBasicInfo>() / std::mem::size_of::<i32>()) as u32;
    // SAFETY: `info` is a live, correctly sized out-buffer and `count` its length in i32 words.
    let kr = unsafe {
        task_info(
            mach_task_self_,
            MACH_TASK_BASIC_INFO,
            std::ptr::addr_of_mut!(info).cast::<i32>(),
            &mut count,
        )
    };
    (kr == 0).then_some(info.resident_size)
}

#[cfg(target_os = "linux")]
fn platform_rss() -> Option<u64> {
    const SC_PAGESIZE: i32 = 30;

    extern "C" {
        fn sysconf(name: i32) -> std::os::raw::c_long;
    }

    // SAFETY: `sysconf` has no preconditions.
    let page = u64::try_from(i64::from(unsafe { sysconf(SC_PAGESIZE) })).ok()?;
    parse_statm(&std::fs::read_to_string("/proc/self/statm").ok()?, page)
}

#[cfg(target_os = "windows")]
fn platform_rss() -> Option<u64> {
    use std::ffi::c_void;

    // Matches PROCESS_MEMORY_COUNTERS in psapi.h (two DWORDs, then SIZE_T fields).
    #[repr(C)]
    #[derive(Default)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn K32GetProcessMemoryInfo(
            process: *mut c_void,
            counters: *mut ProcessMemoryCounters,
            size: u32,
        ) -> i32;
    }

    let size = std::mem::size_of::<ProcessMemoryCounters>() as u32;
    let mut counters = ProcessMemoryCounters {
        cb: size,
        ..ProcessMemoryCounters::default()
    };
    // SAFETY: the pseudo-handle identifies this process, and `counters` is a writable
    // buffer with the Win32 layout and the supplied size.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) };
    (ok != 0).then_some(counters.working_set_size as u64)
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
fn platform_rss() -> Option<u64> {
    None
}

#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
fn parse_statm(statm: &str, page: u64) -> Option<u64> {
    let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    pages.checked_mul(page)
}

static ALLOC_COUNT: AtomicU64 = AtomicU64::new(0);
static ALLOC_BYTES: AtomicU64 = AtomicU64::new(0);

fn record(bytes: usize) {
    ALLOC_COUNT.fetch_add(1, Relaxed);
    ALLOC_BYTES.fetch_add(bytes as u64, Relaxed);
}

/// Global allocator wrapper over [`System`] that counts allocations and bytes.
///
/// Install with `#[global_allocator] static A: CountingAlloc = CountingAlloc;`.
pub struct CountingAlloc;

// SAFETY: every method delegates to `System` unchanged; counting only touches atomics.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        record(layout.size());
        // SAFETY: caller upholds `GlobalAlloc::alloc` contract.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        record(layout.size());
        // SAFETY: caller upholds `GlobalAlloc::alloc_zeroed` contract.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        record(new_size);
        // SAFETY: caller upholds `GlobalAlloc::realloc` contract.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: caller upholds `GlobalAlloc::dealloc` contract.
        unsafe { System.dealloc(ptr, layout) }
    }
}

/// Cumulative allocation count and bytes since process start.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct AllocTotals {
    /// Allocations performed.
    pub count: u64,
    /// Bytes requested.
    pub bytes: u64,
}

/// Current totals; all zero unless [`CountingAlloc`] is the global allocator.
pub fn alloc_totals() -> AllocTotals {
    AllocTotals {
        count: ALLOC_COUNT.load(Relaxed),
        bytes: ALLOC_BYTES.load(Relaxed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statm_second_field_times_page() {
        assert_eq!(parse_statm("1000 250 30 1 0 400 0", 4096), Some(1_024_000));
    }

    #[test]
    fn statm_garbage_is_none() {
        assert_eq!(parse_statm("", 4096), None);
        assert_eq!(parse_statm("a b", 4096), None);
    }

    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    #[test]
    fn rss_reads_on_this_os() {
        let n = rss_bytes().expect("rss available");
        assert!(n > 1_000_000, "{n}");
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn rss_increases_when_memory_is_committed() {
        const MIB: usize = 1024 * 1024;
        let before = rss_bytes().expect("Windows working set before allocation");
        let buffer = vec![0xA5_u8; 64 * MIB];
        // A nonzero fill touches the pages. Keep them alive through the sample.
        std::hint::black_box(&buffer);
        let after = rss_bytes().expect("Windows working set after allocation");
        drop(buffer);

        assert!(after >= before + (32 * MIB) as u64, "{before} -> {after}");
    }
}
