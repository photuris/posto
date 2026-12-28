//! Pure display helpers: avatars, dates, sizes, address labels.

use std::fmt::Display;

#[cfg(test)]
use chrono::FixedOffset;
use chrono::{DateTime, Datelike, Local, TimeZone, Utc};
use posto_core::store::Address;

/// Avatar letters: first letters of the first two words, or the first
/// letter of an email's local part. `"?"` when there is nothing to use.
pub fn initials(name_or_email: &str) -> String {
    let s = name_or_email.trim();
    let first = |w: &str| w.chars().find(|c| c.is_alphanumeric());

    let letters: String = if s.contains('@') && !s.contains(char::is_whitespace) {
        s.split('@').next().and_then(first).into_iter().collect()
    } else {
        s.split_whitespace().take(2).filter_map(first).collect()
    };

    if letters.is_empty() {
        "?".to_string()
    } else {
        letters.to_uppercase()
    }
}

/// Stable hue in `0..360` for an avatar colour (FNV-1a hash of `seed`).
pub fn avatar_hue(seed: &str) -> u16 {
    let hash = seed.bytes().fold(0x811c_9dc5_u32, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    });

    (hash % 360) as u16
}

/// Chronological section bucket for grouping messages in newest-first lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DateBucket {
    /// Same calendar day as `now` (or future clock skew).
    Today,
    /// One calendar day before `now`.
    Yesterday,
    /// Two to six calendar days before `now`.
    ThisWeek,
    /// Seven or more calendar days before `now`, or an unparseable timestamp.
    Older,
}

impl DateBucket {
    /// Human-readable section heading for this bucket.
    pub fn label(self) -> &'static str {
        match self {
            Self::Today => "Today",
            Self::Yesterday => "Yesterday",
            Self::ThisWeek => "This week",
            Self::Older => "Older",
        }
    }
}

/// Classifies an RFC 3339 timestamp into a [`DateBucket`] relative to `now`
/// in the local time zone.
pub fn date_bucket(rfc3339: &str, now: DateTime<Utc>) -> DateBucket {
    date_bucket_in(rfc3339, now, &Local)
}

/// Classifies an RFC 3339 timestamp into a [`DateBucket`] relative to `now`
/// in time zone `tz`.
pub fn date_bucket_in<Tz: TimeZone>(rfc3339: &str, now: DateTime<Utc>, tz: &Tz) -> DateBucket {
    let Ok(parsed) = DateTime::parse_from_rfc3339(rfc3339) else {
        return DateBucket::Older;
    };
    let days = now
        .with_timezone(tz)
        .date_naive()
        .signed_duration_since(parsed.with_timezone(tz).date_naive())
        .num_days();

    match days {
        ..=0 => DateBucket::Today,
        1 => DateBucket::Yesterday,
        2..=6 => DateBucket::ThisWeek,
        _ => DateBucket::Older,
    }
}

/// Show local time today, a short weekday for the past six days, then month and day.
/// Unparsable input is returned as is.
pub fn short_date(rfc3339: &str, now: DateTime<Utc>) -> String {
    let Ok(parsed) = DateTime::parse_from_rfc3339(rfc3339) else {
        return rfc3339.to_string();
    };
    let when = parsed.with_timezone(&Local);
    let today = now.with_timezone(&Local).date_naive();
    let days = today.signed_duration_since(when.date_naive()).num_days();

    match days {
        0 => when.format("%H:%M").to_string(),
        1..=6 => when.format("%a").to_string(),
        _ if when.year() == today.year() => when.format("%b %-d").to_string(),
        _ => when.format("%b %-d %Y").to_string(),
    }
}

/// Reader date like `29 Aug 2026 at 17.00` in the local time zone.
///
/// The offset is the one in force at the email's own time, so winter and
/// summer mail both match the list dates.
pub fn long_date(rfc3339: &str) -> String {
    long_date_with(rfc3339, &Local)
}

/// [`long_date`] in a fixed offset, for testing.
#[cfg(test)]
pub fn long_date_in(rfc3339: &str, offset: FixedOffset) -> String {
    long_date_with(rfc3339, &offset)
}

/// [`long_date`] in the time zone `tz`.
fn long_date_with<Tz>(rfc3339: &str, tz: &Tz) -> String
where
    Tz: TimeZone,
    Tz::Offset: Display,
{
    match DateTime::parse_from_rfc3339(rfc3339) {
        Ok(parsed) => parsed
            .with_timezone(tz)
            .format("%-d %b %Y at %-H.%M")
            .to_string(),
        Err(_) => rfc3339.to_string(),
    }
}

/// `s` cut to `n` characters, the last being `…` when anything was removed.
pub fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }

    let mut out: String = s.chars().take(n.saturating_sub(1)).collect();

    out.push('…');
    out
}

/// Byte count as `34 kB` / `1.2 MB`.
pub fn size(bytes: i64) -> String {
    let b = bytes.max(0) as f64;

    if b < 1000.0 {
        format!("{bytes} B")
    } else if b < 1_000_000.0 {
        format!("{:.0} kB", b / 1000.0)
    } else {
        format!("{:.1} MB", b / 1_000_000.0)
    }
}

/// Display name of an address: its name, else the email.
pub fn who(a: &Address) -> &str {
    match a.name.as_deref() {
        Some(name) if !name.trim().is_empty() => name,
        _ => &a.email,
    }
}

/// `Name <email>` for editing in a header field.
pub fn address_text(a: &Address) -> String {
    match a.name.as_deref() {
        Some(name) if !name.trim().is_empty() => format!("{name} <{}>", a.email),
        _ => a.email.clone(),
    }
}

/// Comma-separated [`address_text`] list.
pub fn addresses_text(list: &[Address]) -> String {
    list.iter().map(address_text).collect::<Vec<_>>().join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    #[test]
    fn initials_cases() {
        assert_eq!(initials("Building Management"), "BM");
        assert_eq!(initials("Linear"), "L");
        assert_eq!(initials("ho@x.io"), "H");
        assert_eq!(initials(""), "?");
    }

    #[test]
    fn short_date_buckets() {
        let now = Utc.with_ymd_and_hms(2026, 11, 8, 12, 0, 0).unwrap();
        let local = |d: DateTime<Utc>, fmt: &str| d.with_timezone(&Local).format(fmt).to_string();
        let three = now - Duration::days(3);
        let thirty = now - Duration::days(30);
        let old = now - Duration::days(400);

        assert_eq!(short_date(&now.to_rfc3339(), now), local(now, "%H:%M"));
        assert_eq!(short_date(&three.to_rfc3339(), now), local(three, "%a"));
        assert_eq!(
            short_date(&thirty.to_rfc3339(), now),
            local(thirty, "%b %-d")
        );
        assert_eq!(short_date(&old.to_rfc3339(), now), local(old, "%b %-d %Y"));
        assert_eq!(short_date("junk", now), "junk");
    }

    #[test]
    fn long_date_format() {
        let plus_two = FixedOffset::east_opt(2 * 3600).unwrap();

        assert_eq!(
            long_date_in("2026-08-29T15:00:00Z", plus_two),
            "29 Aug 2026 at 17.00"
        );
    }

    /// A zone with daylight saving: UTC+1 from April to October, else UTC.
    #[derive(Clone, Copy)]
    struct SummerTime;

    #[derive(Clone, Copy, Debug)]
    struct SummerOffset(FixedOffset);

    impl std::fmt::Display for SummerOffset {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            self.0.fmt(f)
        }
    }

    impl chrono::Offset for SummerOffset {
        fn fix(&self) -> FixedOffset {
            self.0
        }
    }

    impl TimeZone for SummerTime {
        type Offset = SummerOffset;

        fn from_offset(_: &SummerOffset) -> Self {
            SummerTime
        }

        fn offset_from_local_date(
            &self,
            _: &chrono::NaiveDate,
        ) -> chrono::LocalResult<SummerOffset> {
            unreachable!("only UTC to local conversion is used")
        }

        fn offset_from_local_datetime(
            &self,
            _: &chrono::NaiveDateTime,
        ) -> chrono::LocalResult<SummerOffset> {
            unreachable!("only UTC to local conversion is used")
        }

        fn offset_from_utc_date(&self, d: &chrono::NaiveDate) -> SummerOffset {
            self.offset_from_utc_datetime(&d.and_hms_opt(12, 0, 0).unwrap())
        }

        fn offset_from_utc_datetime(&self, dt: &chrono::NaiveDateTime) -> SummerOffset {
            use chrono::Datelike;

            let hours = if (4..=10).contains(&dt.month()) { 1 } else { 0 };

            SummerOffset(FixedOffset::east_opt(hours * 3600).unwrap())
        }
    }

    #[test]
    fn long_date_uses_offset_in_force_at_that_time() {
        assert_eq!(
            long_date_with("2026-01-15T15:00:00Z", &SummerTime),
            "15 Jan 2026 at 15.00"
        );
        assert_eq!(
            long_date_with("2026-07-15T15:00:00Z", &SummerTime),
            "15 Jul 2026 at 16.00"
        );
    }

    #[test]
    fn avatar_hue_stable_and_in_range() {
        assert_eq!(avatar_hue("Linear"), avatar_hue("Linear"));
        assert_ne!(avatar_hue("Linear"), avatar_hue("Mailhost"));

        for seed in ["", "a", "Birgitte Holm", "ho@x.io", "ÆØÅ"] {
            assert!(avatar_hue(seed) < 360);
        }
    }

    #[test]
    fn date_bucket_covers_boundaries_and_invalid_inputs() {
        assert_eq!(DateBucket::Today.label(), "Today");
        assert_eq!(DateBucket::Yesterday.label(), "Yesterday");
        assert_eq!(DateBucket::ThisWeek.label(), "This week");
        assert_eq!(DateBucket::Older.label(), "Older");

        let utc_minus_6 = FixedOffset::west_opt(6 * 3600).unwrap();

        // Timezone sensitivity: 2026-12-09T00:30:00Z is Dec 8 18:30 in UTC-06,
        // and 2026-12-08T23:30:00Z is Dec 8 17:30 in UTC-06 -> Today in UTC-06,
        // Yesterday in UTC.
        let tz_now = DateTime::parse_from_rfc3339("2026-12-09T00:30:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let tz_msg = "2026-12-08T23:30:00Z";
        assert_eq!(
            date_bucket_in(tz_msg, tz_now, &utc_minus_6),
            DateBucket::Today
        );
        assert_eq!(date_bucket_in(tz_msg, tz_now, &Utc), DateBucket::Yesterday);

        // Same-zone midnight crossing < 24h apart must be Yesterday (calendar day, not 24h elapsed).
        let midnight_now = DateTime::parse_from_rfc3339("2026-12-09T01:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(
            date_bucket_in("2026-12-08T23:00:00Z", midnight_now, &Utc),
            DateBucket::Yesterday
        );

        // Exact day boundaries in UTC (and local wrapper sanity check).
        let base_now = DateTime::parse_from_rfc3339("2026-12-09T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(
            date_bucket(&base_now.to_rfc3339(), base_now),
            DateBucket::Today
        );
        assert_eq!(
            date_bucket_in("2026-12-09T08:00:00Z", base_now, &Utc),
            DateBucket::Today
        );
        assert_eq!(
            date_bucket_in("2026-12-10T12:00:00Z", base_now, &Utc),
            DateBucket::Today,
            "future clock skew (-1d) must bucket as Today"
        );
        assert_eq!(
            date_bucket_in("2026-12-08T12:00:00Z", base_now, &Utc),
            DateBucket::Yesterday
        );
        assert_eq!(
            date_bucket_in("2026-12-07T12:00:00Z", base_now, &Utc),
            DateBucket::ThisWeek
        );
        assert_eq!(
            date_bucket_in("2026-12-03T12:00:00Z", base_now, &Utc),
            DateBucket::ThisWeek
        );
        assert_eq!(
            date_bucket_in("2026-12-02T12:00:00Z", base_now, &Utc),
            DateBucket::Older
        );

        // SummerTime DST boundary:
        // In SummerTime (UTC+1 from April through October, else UTC):
        // - 2026-04-01T23:30:00Z is 2026-04-02 00:30+01
        // - 2026-04-01T22:30:00Z is 2026-04-01 23:30+01 -> Yesterday in SummerTime, Today in UTC.
        // - 2026-03-31T23:30:00Z is 2026-03-31 23:30+00 -> ThisWeek (2d) relative to Apr 2 in SummerTime.
        let dst_now = DateTime::parse_from_rfc3339("2026-04-01T23:30:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(
            date_bucket_in("2026-04-01T22:30:00Z", dst_now, &SummerTime),
            DateBucket::Yesterday
        );
        assert_eq!(
            date_bucket_in("2026-04-01T22:30:00Z", dst_now, &Utc),
            DateBucket::Today
        );
        assert_eq!(
            date_bucket_in("2026-03-31T23:30:00Z", dst_now, &SummerTime),
            DateBucket::ThisWeek
        );

        // Unparseable inputs map to Older.
        for bad in ["", "   ", "bad"] {
            assert_eq!(
                date_bucket_in(bad, base_now, &Utc),
                DateBucket::Older,
                "invalid input {bad:?} must map to Older"
            );
            assert_eq!(date_bucket(bad, base_now), DateBucket::Older);
        }
    }
}
