//! Text for sizes and dates, shared by every view so the same value always reads the same.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{
    DateTime, Datelike, NaiveDate, NaiveDateTime, NaiveTime, Offset, TimeDelta, TimeZone,
};

const NO_VALUE: &str = "—";

const MONTHS_PT: [&str; 12] = [
    "jan", "fev", "mar", "abr", "mai", "jun", "jul", "ago", "set", "out", "nov", "dez",
];

/// Formats a size in base 1024, as in `2,1 KB` or `220 MB`. Pass `None` for folders and unknown
/// sizes, which read `—`.
pub fn format_size(bytes: Option<u64>) -> String {
    let Some(bytes) = bytes else {
        return NO_VALUE.to_string();
    };
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value.round() >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    let tenths = (value * 10.0).round() as u64;
    if tenths < 100 {
        format!("{},{} {}", tenths / 10, tenths % 10, UNITS[unit])
    } else {
        format!("{} {}", value.round(), UNITS[unit])
    }
}

/// Formats a time as seen in `tz`: `Hoje 09:12`, `Ontem 17:40`, or `09 dez 2026` for any other
/// day. `today` is the current date in `tz`. An unknown time reads `—`.
pub fn format_date<Tz: TimeZone>(time: Option<SystemTime>, today: NaiveDate, tz: &Tz) -> String {
    let Some(local) = time.and_then(|time| naive_in(time, tz)) else {
        return NO_VALUE.to_string();
    };
    if local.date() == today {
        format!("Hoje {}", local.format("%H:%M"))
    } else if Some(local.date()) == today.pred_opt() {
        format!("Ontem {}", local.format("%H:%M"))
    } else {
        day_text(local.date())
    }
}

/// Formats a time as seen in `tz` with both date and time: `09 dez 2026 14:37`. An unknown time
/// reads `—`.
pub fn format_date_long<Tz: TimeZone>(time: Option<SystemTime>, tz: &Tz) -> String {
    match time.and_then(|time| naive_in(time, tz)) {
        Some(local) => format!("{} {}", day_text(local.date()), local.format("%H:%M")),
        None => NO_VALUE.to_string(),
    }
}

/// How long after `now` the next calendar day starts in the time zone of `now`.
pub fn time_until_next_day<Tz: TimeZone>(now: DateTime<Tz>) -> Duration {
    let local = now.naive_local();
    let midnight = local.date().and_time(NaiveTime::MIN) + TimeDelta::days(1);
    let tz = now.timezone();
    let candidates = midnight.and_local_timezone(tz.clone());
    // On a clock change chrono may return the candidates in either order, and include an instant
    // at which the clock does not read midnight.
    let next_day = [candidates.clone().earliest(), candidates.latest()]
        .into_iter()
        .flatten()
        .filter(|start| *start > now && start.with_timezone(&tz).naive_local() == midnight)
        .min();
    let wait = match next_day {
        Some(start) => start.signed_duration_since(now),
        // The clock skips midnight, so the day starts at the skip.
        None => midnight - local,
    };
    wait.to_std().unwrap_or_default()
}

fn day_text(date: NaiveDate) -> String {
    let month = MONTHS_PT[date.month0() as usize];
    format!("{:02} {month} {}", date.day(), date.year())
}

// The `From<SystemTime>` conversions of chrono panic on times outside its range, which a file
// system or a server can report.
fn naive_in<Tz: TimeZone>(time: SystemTime, tz: &Tz) -> Option<NaiveDateTime> {
    let utc = match time.duration_since(UNIX_EPOCH) {
        Ok(after) => DateTime::UNIX_EPOCH.checked_add_signed(TimeDelta::from_std(after).ok()?),
        Err(before) => {
            DateTime::UNIX_EPOCH.checked_sub_signed(TimeDelta::from_std(before.duration()).ok()?)
        }
    }?
    .naive_utc();
    utc.checked_add_offset(tz.offset_from_utc_datetime(&utc).fix())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{FixedOffset, MappedLocalTime, Utc};

    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    const TB: u64 = 1024 * GB;

    fn brasilia() -> FixedOffset {
        FixedOffset::west_opt(3 * 3600).unwrap()
    }

    fn day(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).unwrap()
    }

    fn at<Tz: TimeZone>(tz: Tz, date: NaiveDate, hour: u32, minute: u32) -> DateTime<Tz> {
        date.and_hms_opt(hour, minute, 0)
            .unwrap()
            .and_local_timezone(tz)
            .unwrap()
    }

    #[test]
    fn a_file_saved_at_night_keeps_its_local_day() {
        let saved = Some(at(Utc, day(2026, 12, 13), 0, 30).into());
        let tz = brasilia();

        assert_eq!(format_date_long(saved, &tz), "12 dez 2026 21:30");
        assert_eq!(format_date(saved, day(2026, 12, 12), &tz), "Hoje 21:30");
        assert_eq!(format_date(saved, day(2026, 12, 14), &tz), "12 dez 2026");
    }

    #[test]
    fn dates_are_relative_only_for_today_and_yesterday() {
        let tz = brasilia();
        let today = day(2026, 3, 1);
        let text =
            |date, hour, minute| format_date(Some(at(tz, date, hour, minute).into()), today, &tz);

        assert_eq!(text(today, 9, 12), "Hoje 09:12");
        assert_eq!(text(today, 0, 0), "Hoje 00:00");
        assert_eq!(text(today, 23, 59), "Hoje 23:59");
        assert_eq!(text(day(2026, 2, 28), 17, 40), "Ontem 17:40");
        assert_eq!(text(day(2026, 2, 27), 23, 59), "27 fev 2026");
        assert_eq!(text(day(2026, 3, 2), 0, 0), "02 mar 2026");
        assert_eq!(text(day(2027, 8, 9), 12, 0), "09 ago 2027");
        assert_eq!(format_date(None, today, &tz), "—");
        assert_eq!(format_date_long(None, &tz), "—");
    }

    #[test]
    fn months_are_abbreviated_in_portuguese() {
        let months = (1..=12).map(|month| {
            let time = at(brasilia(), day(2026, month, 1), 12, 0).into();
            format_date_long(Some(time), &brasilia())
        });
        let names = "jan fev mar abr mai jun jul ago set out nov dez".split(' ');
        let expected = names.map(|name| format!("01 {name} 2026 12:00"));
        assert!(months.eq(expected));
    }

    #[test]
    fn times_chrono_cannot_represent_read_as_unknown() {
        let today = day(2026, 12, 12);
        // The last and the first instants of chrono, which a time zone can push out of its range,
        // and one far beyond them.
        let (max, min) = (DateTime::<Utc>::MAX_UTC, DateTime::<Utc>::MIN_UTC);
        let (east, west) = (FixedOffset::east_opt(3600).unwrap(), brasilia());
        let far = Duration::from_secs(9_000_000_000_000_000_000);
        let (last, first) = (
            Duration::from_secs(max.timestamp().unsigned_abs()),
            Duration::from_secs(min.timestamp().unsigned_abs()),
        );
        for (time, tz) in [
            (UNIX_EPOCH.checked_add(last), east),
            (UNIX_EPOCH.checked_add(far), east),
            (UNIX_EPOCH.checked_sub(first), west),
            (UNIX_EPOCH.checked_sub(far), west),
        ] {
            assert_eq!(format_date(time, today, &tz), "—");
            assert_eq!(format_date_long(time, &tz), "—");
        }
        let before_epoch = UNIX_EPOCH.checked_sub(Duration::from_secs(60));
        assert_eq!(format_date_long(before_epoch, &west), "31 dez 1969 20:59");
    }

    #[test]
    fn sizes_show_one_decimal_only_below_ten() {
        for (bytes, text) in [
            (0, "0 B"),
            (500, "500 B"),
            (1023, "1023 B"),
            (KB, "1,0 KB"),
            (2150, "2,1 KB"),
            (10 * KB, "10 KB"),
            (220 * MB, "220 MB"),
            (3 * GB, "3,0 GB"),
            (2 * TB + TB / 2, "2,5 TB"),
            (2048 * TB, "2048 TB"),
        ] {
            assert_eq!(format_size(Some(bytes)), text, "{bytes} bytes");
        }
        assert_eq!(format_size(None), "—");
    }

    #[test]
    fn sizes_are_rounded_before_the_decimals_and_the_unit_are_chosen() {
        for (bytes, text) in [
            (10_189, "10 KB"), // 9.95 KB
            (10_199, "10 KB"), // 9.96 KB
            (10_180, "9,9 KB"),
            (1023 * KB + 400, "1023 KB"),
            (1023 * KB + 922, "1,0 MB"), // 1023.9 KB
            (MB - 1, "1,0 MB"),
            (GB - 1, "1,0 GB"),
            (TB - 1, "1,0 TB"),
        ] {
            assert_eq!(format_size(Some(bytes)), text, "{bytes} bytes");
        }
    }

    #[test]
    fn the_next_day_starts_at_local_midnight() {
        let late = at(brasilia(), day(2026, 12, 12), 23, 59);
        assert_eq!(time_until_next_day(late), Duration::from_secs(60));
        let midnight = at(brasilia(), day(2026, 12, 31), 0, 0);
        assert_eq!(time_until_next_day(midnight), Duration::from_secs(86_400));
    }

    /// A zone whose clock changes once, at `at` (UTC). `midnight` is what chrono answers for the
    /// local midnight under test: its order and its edge cases vary between platforms.
    #[derive(Clone, Copy, Debug)]
    struct ClockChange {
        at: NaiveDateTime,
        before: FixedOffset,
        after: FixedOffset,
        midnight: MappedLocalTime<FixedOffset>,
    }

    #[derive(Clone, Copy, Debug)]
    struct ChangingOffset(ClockChange, FixedOffset);

    impl Offset for ChangingOffset {
        fn fix(&self) -> FixedOffset {
            self.1
        }
    }

    impl TimeZone for ClockChange {
        type Offset = ChangingOffset;

        fn from_offset(offset: &ChangingOffset) -> Self {
            offset.0
        }

        fn offset_from_local_date(&self, _: &NaiveDate) -> MappedLocalTime<ChangingOffset> {
            unimplemented!()
        }

        fn offset_from_local_datetime(&self, _: &NaiveDateTime) -> MappedLocalTime<ChangingOffset> {
            self.midnight.map(|offset| ChangingOffset(*self, offset))
        }

        fn offset_from_utc_date(&self, _: &NaiveDate) -> ChangingOffset {
            unimplemented!()
        }

        fn offset_from_utc_datetime(&self, utc: &NaiveDateTime) -> ChangingOffset {
            let offset = if *utc < self.at {
                self.before
            } else {
                self.after
            };
            ChangingOffset(*self, offset)
        }
    }

    fn hours(hours: i32) -> FixedOffset {
        FixedOffset::east_opt(hours * 3600).unwrap()
    }

    fn minutes_until_next_day(zone: ClockChange, utc: &str) -> u64 {
        let utc: NaiveDateTime = utc.parse().unwrap();
        time_until_next_day(zone.from_utc_datetime(&utc)).as_secs() / 60
    }

    #[test]
    fn a_repeated_midnight_starts_the_day_the_first_time() {
        // Azores, 2026-10-25: 01:00 goes back to 00:00.
        let (before, after) = (hours(0), hours(-1));
        for midnight in [
            MappedLocalTime::Ambiguous(after, before),
            MappedLocalTime::Ambiguous(before, after),
        ] {
            let zone = ClockChange {
                at: "2026-10-25T01:00:00".parse().unwrap(),
                before,
                after,
                midnight,
            };
            assert_eq!(minutes_until_next_day(zone, "2026-10-24T23:30:00"), 30);
        }
    }

    #[test]
    fn a_clock_going_back_at_midnight_repeats_the_last_hour_of_the_day() {
        // São Paulo, 2019-02-17: 00:00 goes back to 23:00 of the 16th.
        let (before, after) = (hours(-2), hours(-3));
        for midnight in [
            MappedLocalTime::Single(after),
            MappedLocalTime::Ambiguous(after, before),
            MappedLocalTime::Ambiguous(before, after),
        ] {
            let zone = ClockChange {
                at: "2019-02-17T02:00:00".parse().unwrap(),
                before,
                after,
                midnight,
            };
            assert_eq!(minutes_until_next_day(zone, "2019-02-17T01:30:00"), 90);
            assert_eq!(minutes_until_next_day(zone, "2019-02-17T02:30:00"), 30);
        }
    }

    #[test]
    fn a_skipped_midnight_starts_the_day_at_the_skip() {
        // São Paulo, 2018-11-04: 00:00 goes forward to 01:00.
        let (before, after) = (hours(-3), hours(-2));
        for midnight in [MappedLocalTime::None, MappedLocalTime::Single(before)] {
            let zone = ClockChange {
                at: "2018-11-04T03:00:00".parse().unwrap(),
                before,
                after,
                midnight,
            };
            assert_eq!(minutes_until_next_day(zone, "2018-11-04T02:30:00"), 30);
        }
    }
}
