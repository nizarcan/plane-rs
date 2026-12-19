// Copyright (c) 2023-present Plane Software, Inc. and contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.

//! Point-estimate numeric validation (`plane/utils/estimate.py`).
//!
//! A points estimate must be a plain non-negative decimal: no sign, exponent,
//! nan/inf, hex or underscore. ASCII classes only, so Python `float()` and
//! Postgres `CAST(text AS double precision)` read every match alike.

/// A plain non-negative decimal with optional surrounding spaces
/// (`NUMERIC_ESTIMATE_PATTERN`, `estimate.py:16`).
pub const NUMERIC_ESTIMATE_PATTERN: &str = r" *([0-9]+\.?[0-9]*|\.[0-9]+) *";

/// `NON_NUMERIC_ESTIMATE_ERROR` (`estimate.py:18`).
pub const NON_NUMERIC_ESTIMATE_ERROR: &str = "Value must be a number for a points estimate";

/// `is_numeric_estimate(value)` (`estimate.py:21-23`): full match of the
/// ASCII decimal pattern against the string form of the value.
#[must_use]
pub fn is_numeric_estimate(value: &str) -> bool {
    let bytes = value.as_bytes();
    let mut start = 0;
    while start < bytes.len() && bytes[start] == b' ' {
        start += 1;
    }
    let mut end = bytes.len();
    while end > start && bytes[end - 1] == b' ' {
        end -= 1;
    }
    let core = &value[start..end];
    if core.is_empty() {
        return false;
    }
    let mut digits_before = 0usize;
    let mut digits_after = 0usize;
    let mut saw_dot = false;
    for byte in core.bytes() {
        match byte {
            b'0'..=b'9' => {
                if saw_dot {
                    digits_after += 1;
                } else {
                    digits_before += 1;
                }
            }
            b'.' if !saw_dot => saw_dot = true,
            _ => return false,
        }
    }
    // `[0-9]+\.?[0-9]*` or `\.[0-9]+`
    digits_before > 0 || digits_after > 0
}

/// `estimate_to_float(value)` (`estimate.py:26-28`): the parsed float, or 0.0
/// for a non-numeric value such as `"M = 2"`.
#[must_use]
pub fn estimate_to_float(value: &str) -> f64 {
    if !is_numeric_estimate(value) {
        return 0.0;
    }
    let mut start = 0;
    while start < value.len() && value.as_bytes()[start] == b' ' {
        start += 1;
    }
    value[start..].trim().parse::<f64>().unwrap_or(0.0)
}

/// `estimate_value_as_float()`'s SQL CASE expression for an estimate point
/// value column: non-numeric text becomes NULL, which `SUM` skips.
#[must_use]
pub fn estimate_value_as_float_sql(column: &str) -> String {
    format!(
        "CASE WHEN {column} ~ '^{NUMERIC_ESTIMATE_PATTERN}$' \
         THEN CAST({column} AS double precision) END"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_estimates_follow_the_pattern() {
        for value in ["1", "0", "12.5", ".5", "5.", " 12.5 ", "001"] {
            assert!(is_numeric_estimate(value), "{value:?}");
        }
        for value in [
            "", " ", ".", "-1", "+1", "1e3", "nan", "inf", "1_0", "0x10", "1,5",
        ] {
            assert!(!is_numeric_estimate(value), "{value:?}");
        }
        assert_eq!(estimate_to_float("M = 2"), 0.0);
        assert_eq!(estimate_to_float(" 2.5 "), 2.5);
    }
}
