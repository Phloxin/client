//! One clock both processes read the same: the system's monotonic one, in microseconds.

use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
pub fn now_us() -> u64 {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `time` is a valid place for the result, and the clock always exists.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) };
    time.tv_sec as u64 * 1_000_000 + time.tv_nsec as u64 / 1000
}

#[cfg(windows)]
pub fn now_us() -> u64 {
    use std::sync::OnceLock;
    use windows_sys::Win32::System::Performance::{
        QueryPerformanceCounter, QueryPerformanceFrequency,
    };
    static FREQUENCY: OnceLock<u64> = OnceLock::new();
    let frequency = *FREQUENCY.get_or_init(|| {
        let mut frequency = 0;
        // SAFETY: a valid place for the result.
        unsafe { QueryPerformanceFrequency(&mut frequency) };
        frequency.max(1) as u64
    });
    let mut count = 0;
    // SAFETY: a valid place for the result.
    unsafe { QueryPerformanceCounter(&mut count) };
    let count = count as u64;
    count / frequency * 1_000_000 + count % frequency * 1_000_000 / frequency
}

/// How long ago `at_us` was. Nothing when it is still to come, which only a wrong time from the
/// other process can be.
pub fn since(at_us: u64) -> Duration {
    Duration::from_micros(now_us().saturating_sub(at_us))
}

/// `at_us` as this process's own kind of time. Never in the future.
pub fn instant(at_us: u64) -> Instant {
    let now = Instant::now();
    now.checked_sub(since(at_us)).unwrap_or(now)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_runs_as_fast_as_the_standard_librarys_clock() {
        let (start, began) = (now_us(), Instant::now());
        std::thread::sleep(Duration::from_millis(50));
        let (ours, theirs) = (now_us() - start, began.elapsed().as_micros() as u64);
        assert!(ours.abs_diff(theirs) < 2000, "{ours} and {theirs}");
        assert!(instant(start) <= Instant::now());
        assert!(instant(u64::MAX) <= Instant::now());
    }
}
