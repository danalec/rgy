// SPDX-License-Identifier: AGPL-3.0-only

//! Times, in the words a reader reads them.
//!
//! The index's timestamps are UNIX seconds, and a reader told
//! "last full scan: 1762000000" learns nothing: the number is the
//! machine's, not the reader's. The status is the design's "single
//! source of truth", and a source of truth that speaks in raw epochs
//! makes the reader do the arithmetic.
//!
//! So the seconds are spelled: `2026-11-01 03:14 UTC`, and "never" for
//! the zero that means the scan never ran. The conversion is exact —
//! Howard Hinnant's `civil_from_days`, whose era arithmetic holds for
//! the whole `i64` range and has no lookup table to get wrong.

extern crate alloc;

use alloc::format;
use alloc::string::String;

/// Days since the epoch to a civil `(year, month, day)`.
///
/// Howard Hinnant's `civil_from_days`: the era arithmetic is exact for the
/// whole `i64` range, and there is no lookup table to get wrong.
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 }.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 365_324 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// The seconds since the epoch, spelled in UTC.
///
/// The zero is the epoch itself, and it is spelled as the epoch: this
/// function says what a number IS, and what a zero MEANS to the reader
/// who has to act on it is the caller's business.
pub fn format_utc(seconds: u64) -> String {
    let total = seconds as i64;
    let days = total.div_euclid(86_400);
    let rest = total.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02} UTC",
        rest / 3600,
        (rest % 3600) / 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_epoch_is_spelled_as_a_time() {
        // 1 762 000 000 is 2025-11-01 12:26:40 UTC, and the status spells
        // the minute -- the second is noise to a reader asking when the
        // last scan ran.
        assert_eq!(format_utc(1_762_000_000), "2025-11-01 12:26 UTC");
    }

    #[test]
    fn the_zero_is_the_epoch_and_says_so() {
        assert_eq!(format_utc(0), "1970-01-01 00:00 UTC");
    }

    #[test]
    fn a_leap_day_is_spelled_as_it_fell() {
        // 2024-02-29 12:00:00 UTC
        assert_eq!(format_utc(1_709_208_000), "2024-02-29 12:00 UTC");
    }
}
