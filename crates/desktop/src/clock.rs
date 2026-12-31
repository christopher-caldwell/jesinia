//! Times people read and type: `m:ss` or `h:mm:ss` with up to three decimals.
//! Whole milliseconds in and out; nothing is rounded or passed through floats.

/// Shows hours only when there are some and only the fraction the value has.
pub(super) fn format(ms: i64) -> String {
    let ms = ms.max(0);
    let (total, fraction) = (ms / 1000, ms % 1000);
    let (hours, minutes, seconds) = (total / 3600, total / 60 % 60, total % 60);
    let mut text = if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    };
    if fraction > 0 {
        text.push('.');
        text.push_str(format!("{fraction:03}").trim_end_matches('0'));
    }
    text
}

pub(super) fn range(start_ms: i64, end_ms: i64) -> String {
    format!("{} – {}", format(start_ms), format(end_ms))
}

fn digits(value: &str) -> Option<i64> {
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

fn fraction_ms(value: &str) -> Option<i64> {
    if value.len() > 3 {
        return None;
    }
    digits(&format!("{value:0<3}"))
}

/// A two-digit minutes or seconds field.
fn sixty(value: &str) -> Option<i64> {
    digits(value).filter(|number| value.len() == 2 && *number < 60)
}

/// `m:ss` or `h:mm:ss`. A number without a colon is not a time here. Minutes
/// may pass 59 when there is no hour field.
pub(super) fn parse(value: &str) -> Option<i64> {
    let value = value.trim();
    let (whole, fraction) = match value.split_once('.') {
        Some((whole, fraction)) if !fraction.is_empty() => (whole, fraction_ms(fraction)?),
        Some(_) => return None,
        None => (value, 0),
    };
    let fields: Vec<_> = whole.split(':').collect();
    let seconds = match fields[..] {
        [minutes, seconds] => digits(minutes)?
            .checked_mul(60)?
            .checked_add(sixty(seconds)?)?,
        [hours, minutes, seconds] => digits(hours)?
            .checked_mul(3600)?
            .checked_add(sixty(minutes)? * 60 + sixty(seconds)?)?,
        _ => return None,
    };
    seconds.checked_mul(1000)?.checked_add(fraction)
}

/// For fields that have always taken seconds: a plain number still means that.
pub(super) fn parse_or_seconds(value: &str) -> Option<i64> {
    let value = value.trim();
    if value.contains(':') {
        return parse(value);
    }
    let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
    digits(whole)?
        .checked_mul(1000)?
        .checked_add(fraction_ms(fraction)?)
}

#[cfg(test)]
mod tests {
    use super::{format, parse, parse_or_seconds};

    #[::core::prelude::v1::test]
    fn clock_times_round_trip_exactly() {
        for (ms, text) in [
            (0, "0:00"),
            (1, "0:00.001"),
            (10, "0:00.01"),
            (250, "0:00.25"),
            (1_500, "0:01.5"),
            (59_999, "0:59.999"),
            (60_000, "1:00"),
            (3_599_999, "59:59.999"),
            (3_600_000, "1:00:00"),
            (3_723_040, "1:02:03.04"),
            (360_000_000, "100:00:00"),
        ] {
            assert_eq!(format(ms), text);
            assert_eq!(parse(text), Some(ms));
        }
        for ms in [i64::MAX - 1, i64::MAX, 9_007_199_254_740_993] {
            assert_eq!(parse(&format(ms)), Some(ms));
            assert_eq!(parse_or_seconds(&format(ms)), Some(ms));
        }
        assert_eq!(parse(" 90:05 "), Some(5_405_000));
    }

    #[::core::prelude::v1::test]
    fn invalid_parts_and_overflow_are_refused() {
        for invalid in [
            "",
            ":",
            "1:",
            ":05",
            "1:5",
            "1:005",
            "1:60",
            "1:60:00",
            "1:5:00",
            "1:00:60",
            "1:2:3:4",
            "-1:00",
            "+1:00",
            "1:00.",
            "1:00.1234",
            "1.5:00",
            "1:0a",
            "１:00",
            "2562047788015:12:55.808",
            "9223372036854775807:00",
        ] {
            assert_eq!(parse(invalid), None, "{invalid}");
            assert_eq!(parse_or_seconds(invalid), None, "{invalid}");
        }
    }

    #[::core::prelude::v1::test]
    fn only_seconds_fields_accept_a_plain_number() {
        for (text, ms) in [("0", 0), ("10", 10_000), ("90.25", 90_250), ("5.", 5_000)] {
            assert_eq!(parse_or_seconds(text), Some(ms));
            assert_eq!(parse(text), None, "{text}");
        }
        for invalid in ["-1", "0.1234", "1.0.0", "NaN", ".5", "9223372036854776"] {
            assert_eq!(parse_or_seconds(invalid), None, "{invalid}");
        }
    }
}
