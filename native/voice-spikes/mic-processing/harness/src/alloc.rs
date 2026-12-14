//! Allocation counting.
//!
//! Linux (glibc): the binary defines malloc/free/calloc/realloc/memalign itself and
//! forwards to glibc's __libc_* entry points, so allocations from C and C++
//! libraries are counted as well as Rust's.
//! Elsewhere: a counting Rust global allocator, which sees Rust allocations only.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

pub static COUNT: AtomicU64 = AtomicU64::new(0);
pub static LIVE: AtomicUsize = AtomicUsize::new(0);
pub static PEAK: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy, Debug)]
pub struct Snap {
    pub count: u64,
    pub live: usize,
}

pub fn snap() -> Snap {
    Snap { count: COUNT.load(Relaxed), live: LIVE.load(Relaxed) }
}

pub fn reset_peak() {
    PEAK.store(LIVE.load(Relaxed), Relaxed);
}

pub fn peak() -> usize {
    PEAK.load(Relaxed)
}

#[inline]
fn on_alloc(n: usize) {
    COUNT.fetch_add(1, Relaxed);
    let live = LIVE.fetch_add(n, Relaxed) + n;
    PEAK.fetch_max(live, Relaxed);
}

#[inline]
fn on_free(n: usize) {
    LIVE.fetch_sub(n, Relaxed);
}

pub const COVERS_C: bool = cfg!(all(target_os = "linux", target_env = "gnu"));

#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod hook {
    use super::*;
    use std::os::raw::c_void;
    extern "C" {
        fn __libc_malloc(n: usize) -> *mut c_void;
        fn __libc_free(p: *mut c_void);
        fn __libc_calloc(a: usize, b: usize) -> *mut c_void;
        fn __libc_realloc(p: *mut c_void, n: usize) -> *mut c_void;
        fn __libc_memalign(al: usize, n: usize) -> *mut c_void;
        fn malloc_usable_size(p: *mut c_void) -> usize;
    }
    #[no_mangle]
    pub unsafe extern "C" fn malloc(n: usize) -> *mut c_void {
        let p = __libc_malloc(n);
        if !p.is_null() {
            on_alloc(malloc_usable_size(p));
        }
        p
    }
    #[no_mangle]
    pub unsafe extern "C" fn free(p: *mut c_void) {
        if !p.is_null() {
            on_free(malloc_usable_size(p));
        }
        __libc_free(p)
    }
    #[no_mangle]
    pub unsafe extern "C" fn calloc(a: usize, b: usize) -> *mut c_void {
        let p = __libc_calloc(a, b);
        if !p.is_null() {
            on_alloc(malloc_usable_size(p));
        }
        p
    }
    #[no_mangle]
    pub unsafe extern "C" fn realloc(p: *mut c_void, n: usize) -> *mut c_void {
        if !p.is_null() {
            on_free(malloc_usable_size(p));
        }
        let q = __libc_realloc(p, n);
        if !q.is_null() {
            on_alloc(malloc_usable_size(q));
        }
        q
    }
    #[no_mangle]
    pub unsafe extern "C" fn memalign(al: usize, n: usize) -> *mut c_void {
        let p = __libc_memalign(al, n);
        if !p.is_null() {
            on_alloc(malloc_usable_size(p));
        }
        p
    }
    #[no_mangle]
    pub unsafe extern "C" fn aligned_alloc(al: usize, n: usize) -> *mut c_void {
        memalign(al, n)
    }
    #[no_mangle]
    pub unsafe extern "C" fn posix_memalign(out: *mut *mut c_void, al: usize, n: usize) -> i32 {
        let p = memalign(al, n);
        if p.is_null() {
            return 12; // ENOMEM
        }
        *out = p;
        0
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
mod global {
    use super::*;
    use std::alloc::{GlobalAlloc, Layout, System};
    pub struct Counting;
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, l: Layout) -> *mut u8 {
            on_alloc(l.size());
            System.alloc(l)
        }
        unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
            on_free(l.size());
            System.dealloc(p, l)
        }
        unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
            on_free(l.size());
            on_alloc(n);
            System.realloc(p, l, n)
        }
    }
    #[global_allocator]
    static A: Counting = Counting;
}
