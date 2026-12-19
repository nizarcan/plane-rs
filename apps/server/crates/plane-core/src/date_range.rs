// Copyright (c) 2023-present Plane Software, Inc. and contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.

//! Bound the date ranges of cycles and modules
//! (`plane/utils/date_range.py`).
//!
//! Charts build one entry per day between the start and end dates, so an
//! unbounded range lets a member tie up an API worker.

use chrono::{Duration, NaiveDate};

/// `MAX_RANGE_DAYS` (`date_range.py:14`): about ten years.
pub const MAX_RANGE_DAYS: i64 = 3660;

/// `TIMEZONE_SLACK_DAYS` (`date_range.py:17`): stored datetimes are converted
/// to the project timezone, so the same calendar date can sit a day apart.
pub const TIMEZONE_SLACK_DAYS: i64 = 1;

/// Whether a start/end pair is longer than the allowed range.
#[must_use]
pub fn range_too_long(start: NaiveDate, end: NaiveDate) -> bool {
    (end - start).num_days() > MAX_RANGE_DAYS + TIMEZONE_SLACK_DAYS
}

/// The message `validate_range` raises (`date_range.py:39`).
#[must_use]
pub fn range_error_message() -> String {
    format!("The date range cannot be longer than {MAX_RANGE_DAYS} days")
}

/// `clamp_end(start, end)` (`date_range.py:42-48`): cut the end back to
/// `MAX_RANGE_DAYS` after start for ranges stored before the limit existed.
#[must_use]
pub fn clamp_end(start: NaiveDate, end: NaiveDate) -> NaiveDate {
    if (end - start).num_days() <= MAX_RANGE_DAYS {
        return end;
    }
    start + Duration::days(MAX_RANGE_DAYS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_validation_uses_the_slack_day() {
        let start = NaiveDate::from_ymd_opt(2020, 1, 1).unwrap();
        assert!(!range_too_long(start, start + Duration::days(3661)));
        assert!(range_too_long(start, start + Duration::days(3662)));
    }

    #[test]
    fn clamp_end_caps_long_ranges() {
        let start = NaiveDate::from_ymd_opt(2020, 1, 1).unwrap();
        assert_eq!(
            clamp_end(start, start + Duration::days(10)),
            start + Duration::days(10)
        );
        assert_eq!(
            clamp_end(start, start + Duration::days(5000)),
            start + Duration::days(MAX_RANGE_DAYS)
        );
    }
}
