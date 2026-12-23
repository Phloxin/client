// The allocator's settings a program that processes audio and video needs.

/// Lower threshold for direct `mmap`/`munmap` allocations under glibc: 320 KB sits above
/// 720p30 MJPEG packets (256-274 KB) while returning OpenH264 (510/1020 KB), FFmpeg (471/942 KB),
/// str0m (285-464 KB), and PipeWire (549 KB) buffers directly to the OS instead of fragmenting
/// glibc arenas.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const MMAP_THRESHOLD_BYTES: libc::c_int = 320 << 10;

/// Cap the number of glibc malloc arenas so per-thread pools do not strand freed memory across
/// many short-lived media threads.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const ARENA_MAX: libc::c_int = 4;

/// Tunes glibc so large media buffers get mappings of their own (returned to the OS immediately on
/// free) and limits the number of malloc arenas. To be called once, when the program starts.
///
/// Left alone glibc raises the mmap threshold each time a large block is freed, up to 32 MB, and
/// spreads allocations across up to `8 * cores` arenas, stranding tens of megabytes of freed
/// encoder, decoder, transport, and capture buffers in heap arenas.
///
/// Nothing on other systems and with other C libraries.
pub fn return_large_blocks_to_the_system() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        // SAFETY: mallopt takes two integers and configures allocator thresholds globally.
        let mmap_taken = unsafe { libc::mallopt(libc::M_MMAP_THRESHOLD, MMAP_THRESHOLD_BYTES) };
        if mmap_taken != 1 {
            tracing::warn!("the allocator did not take M_MMAP_THRESHOLD: memory may grow with large media buffers");
        }
        // SAFETY: mallopt takes two integers and caps the maximum number of malloc arenas.
        let arena_taken = unsafe { libc::mallopt(libc::M_ARENA_MAX, ARENA_MAX) };
        if arena_taken != 1 {
            tracing::warn!("the allocator did not take M_ARENA_MAX: freed memory may stay stranded across arenas");
        }
    }
}

/// Asks glibc to return unused free pages from the heap back to the OS. Call at coarse teardown
/// boundaries (closing a media session, switching channels, removing a video decoder, or stopping
/// a camera), never on hot per-frame or audio paths.
///
/// Nothing on other systems and with other C libraries.
pub fn reclaim_unused_heap() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        // SAFETY: malloc_trim(0) releases free top-of-heap memory back to the OS safely at any time.
        unsafe {
            libc::malloc_trim(0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allocator_tuning_and_trim_execute_cleanly() {
        return_large_blocks_to_the_system();
        reclaim_unused_heap();
    }
}
