// SPDX-License-Identifier: AGPL-3.0-only

//! The clock, over the core's `Clock` trait.
//!
//! Two readings, and they answer two different questions:
//!
//! * the **monotonic** reading is a *duration* — the time since the clock
//!   was made — and it never goes backwards. It is for latency
//!   diagnostics, and two processes' monotonic readings are not
//!   comparable: each one is measured from its own base;
//! * the **wall** reading is the time since the unix epoch, and it is for
//!   display only.
//!
//! The core is explicit that ordering never comes from the wall clock:
//! a change event carries the platform's own sequence number, and a clock
//! that jumps backwards (or forwards) must not be able to reorder the
//! index. Nothing here is ever used to decide what is fresh.
//!
//! # The `std` feature
//!
//! With `std` on, the clock is `std::time::Instant` and
//! `std::time::SystemTime`. With `std` off, the platform's own calls are
//! declared by hand — `clock_gettime(2)` on unix,
//! `QueryPerformanceCounter` and `GetSystemTimeAsFileTime` on Windows —
//! so the clock keeps working in a build with no standard library.

use rgy_core::traits::Clock;

/// A clock backed by the operating system.
///
/// The monotonic reading is measured from the moment the clock was made, so
/// it is a **duration**, not an absolute time.
#[derive(Debug, Clone)]
pub struct SystemClock {
    /// The instant the monotonic reading is measured from.
    #[cfg(feature = "std")]
    base: std::time::Instant,
    /// The monotonic reading at the moment the clock was made, in
    /// nanoseconds.
    #[cfg(all(not(feature = "std"), unix))]
    base_mono_ns: u64,
    /// The performance counter at the moment the clock was made.
    #[cfg(all(not(feature = "std"), windows))]
    base_ticks: i64,
}

impl SystemClock {
    /// A clock whose base is now.
    pub fn new() -> Self {
        #[cfg(feature = "std")]
        {
            Self {
                base: std::time::Instant::now(),
            }
        }
        #[cfg(all(not(feature = "std"), unix))]
        {
            Self {
                base_mono_ns: imp::monotonic_ns(),
            }
        }
        #[cfg(all(not(feature = "std"), windows))]
        {
            Self {
                base_ticks: imp::performance_count(),
            }
        }
        #[cfg(all(not(feature = "std"), not(any(unix, windows))))]
        {
            Self {}
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn monotonic_ns(&self) -> u64 {
        #[cfg(feature = "std")]
        {
            self.base.elapsed().as_nanos() as u64
        }
        #[cfg(all(not(feature = "std"), unix))]
        {
            imp::monotonic_ns().saturating_sub(self.base_mono_ns)
        }
        #[cfg(all(not(feature = "std"), windows))]
        {
            imp::monotonic_ns_since(self.base_ticks)
        }
        #[cfg(all(not(feature = "std"), not(any(unix, windows))))]
        {
            0
        }
    }

    fn wall_ns(&self) -> i64 {
        #[cfg(feature = "std")]
        {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX))
                .unwrap_or(0)
        }
        #[cfg(all(not(feature = "std"), unix))]
        {
            imp::wall_ns()
        }
        #[cfg(all(not(feature = "std"), windows))]
        {
            imp::wall_ns()
        }
        #[cfg(all(not(feature = "std"), not(any(unix, windows))))]
        {
            0
        }
    }
}

/// The unix calls, declared by hand.
#[cfg(all(not(feature = "std"), unix))]
mod imp {
    use core::ffi::c_int;

    /// `CLOCK_REALTIME`: the wall clock.
    const CLOCK_REALTIME: c_int = 0;
    /// `CLOCK_MONOTONIC`: the clock that does not go backwards.
    ///
    /// The number is the platform's own, and the platforms disagree:
    /// Linux and FreeBSD use 1, and Darwin uses 6 (its 1 is
    /// `CLOCK_FAST_MONOTONIC`, a different clock with different rules).
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    const CLOCK_MONOTONIC: c_int = 1;
    #[cfg(target_os = "macos")]
    const CLOCK_MONOTONIC: c_int = 6;

    /// What `clock_gettime(2)` fills in.
    ///
    /// The struct is the platform's, and the platform writes all of it.
    /// `time_t` is 64 bits on every 64-bit unix the tree builds for.
    #[repr(C)]
    struct Timespec {
        tv_sec: i64,
        tv_nsec: i64,
    }

    const _: () = assert!(core::mem::size_of::<Timespec>() == 16);

    unsafe extern "C" {
        fn clock_gettime(clk_id: c_int, tp: *mut Timespec) -> c_int;
    }

    /// The monotonic clock, in nanoseconds since the platform's own origin.
    pub fn monotonic_ns() -> u64 {
        let mut ts = Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        if unsafe { clock_gettime(CLOCK_MONOTONIC, &mut ts) } != 0 {
            return 0;
        }
        (ts.tv_sec as u64)
            .saturating_mul(1_000_000_000)
            .saturating_add(ts.tv_nsec as u64)
    }

    /// The wall clock, in nanoseconds since the unix epoch.
    pub fn wall_ns() -> i64 {
        let mut ts = Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        if unsafe { clock_gettime(CLOCK_REALTIME, &mut ts) } != 0 {
            return 0;
        }
        (ts.tv_sec)
            .saturating_mul(1_000_000_000)
            .saturating_add(ts.tv_nsec)
    }
}

/// The Windows calls, declared by hand.
#[cfg(all(not(feature = "std"), windows))]
mod imp {
    /// The unix epoch in 100-nanosecond intervals since 1601-01-01.
    const WINDOWS_EPOCH_100NS: u64 = 116_444_736_000_000_000;

    /// The Windows clock: 100-nanosecond ticks since 1601-01-01.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct FileTime {
        dw_low_date_time: u32,
        dw_high_date_time: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn QueryPerformanceCounter(lpPerformanceCount: *mut i64) -> i32;
        fn QueryPerformanceFrequency(lpFrequency: *mut i64) -> i32;
        fn GetSystemTimeAsFileTime(lpSystemTimeAsFileTime: *mut FileTime);
    }

    /// The performance counter, in the platform's own ticks.
    pub fn performance_count() -> i64 {
        let mut count: i64 = 0;
        if unsafe { QueryPerformanceCounter(&mut count) } == 0 {
            return 0;
        }
        count
    }

    /// The performance counter's frequency, in ticks per second.
    fn frequency() -> i64 {
        let mut frequency: i64 = 0;
        if unsafe { QueryPerformanceFrequency(&mut frequency) } == 0 {
            return 0;
        }
        frequency
    }

    /// The time since the base, in nanoseconds.
    pub fn monotonic_ns_since(base: i64) -> u64 {
        let frequency = frequency();
        if frequency <= 0 {
            return 0;
        }
        let now = performance_count();
        let elapsed = now.saturating_sub(base);
        if elapsed <= 0 {
            return 0;
        }
        // The counter is in ticks; the reading is in nanoseconds.
        ((elapsed as u128 * 1_000_000_000) / (frequency as u128)) as u64
    }

    /// The wall clock, in nanoseconds since the unix epoch.
    pub fn wall_ns() -> i64 {
        let mut ft = FileTime::default();
        unsafe { GetSystemTimeAsFileTime(&mut ft) };
        let ticks = ((ft.dw_high_date_time as u64) << 32) | ft.dw_low_date_time as u64;
        if ticks <= WINDOWS_EPOCH_100NS {
            return 0;
        }
        let ns = (ticks - WINDOWS_EPOCH_100NS).saturating_mul(100);
        i64::try_from(ns).unwrap_or(i64::MAX)
    }
}

#[cfg(all(test, feature = "std"))]
mod tests {
    use super::*;
    use std::time::Duration;

    /// The monotonic reading never goes backwards.
    ///
    /// It is a duration from the moment the clock was made, so two readings
    /// are ordered, and the ordering holds however long the process runs
    /// and whatever the wall clock does.
    #[test]
    fn the_monotonic_reading_never_goes_backwards() {
        let clock = SystemClock::new();
        let mut last = clock.monotonic_ns();
        for _ in 0..1_000 {
            let now = clock.monotonic_ns();
            assert!(
                now >= last,
                "the monotonic reading went backwards: {now} < {last}"
            );
            last = now;
        }
        std::thread::sleep(Duration::from_millis(5));
        let after = clock.monotonic_ns();
        assert!(
            after >= last,
            "the monotonic reading went backwards while sleeping"
        );
    }

    /// The monotonic reading is a duration, not an absolute time.
    ///
    /// It starts near zero — the clock was made a moment ago — and it
    /// grows by about as much as the process waited.
    #[test]
    fn the_monotonic_reading_is_a_duration_from_the_base() {
        let clock = SystemClock::new();
        let first = clock.monotonic_ns();
        assert!(first < Duration::from_secs(1).as_nanos() as u64);
        std::thread::sleep(Duration::from_millis(20));
        let later = clock.monotonic_ns();
        let grew = later.saturating_sub(first);
        assert!(
            grew >= Duration::from_millis(10).as_nanos() as u64,
            "the clock did not grow with the wait: {grew} ns"
        );
    }

    /// The wall reading is a plausible time: after 2000-01-01 and before
    /// 2200-01-01.
    #[test]
    fn the_wall_reading_is_plausible() {
        let clock = SystemClock::new();
        let wall = clock.wall_ns();
        let year_2000: i64 = 946_684_800 * 1_000_000_000;
        let year_2200: i64 = 7_258_118_400 * 1_000_000_000;
        assert!(wall > year_2000, "the wall clock is before 2000: {wall}");
        assert!(wall < year_2200, "the wall clock is after 2200: {wall}");
    }
}
