//! Times as the Mac's owner writes them: their time zone, 12 or 24 hours, their language.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use objc2::rc::autoreleasepool;
use objc2_foundation::{NSDate, NSDateFormatter, NSDateFormatterStyle};

fn formatter(days: NSDateFormatterStyle) -> objc2::rc::Retained<NSDateFormatter> {
    let f = NSDateFormatter::new();
    f.setDateStyle(days);
    f.setTimeStyle(NSDateFormatterStyle::ShortStyle);
    // "Today" and "Yesterday" where that fits.
    f.setDoesRelativeDateFormatting(true);
    f
}

fn date(at: Duration) -> objc2::rc::Retained<NSDate> {
    NSDate::dateWithTimeIntervalSince1970(at.as_secs_f64())
}

/// The time of day at `at`, such as "14:05".
pub fn time_of_day(at: SystemTime) -> String {
    let at = at.duration_since(UNIX_EPOCH).unwrap_or_default();
    // A pool of its own: the window's worker thread asks every second.
    autoreleasepool(|_| {
        formatter(NSDateFormatterStyle::NoStyle)
            .stringFromDate(&date(at))
            .to_string()
    })
}

/// The days and times of `times` (since 1970), such as "Today at 14:05".
pub fn days_and_times(times: &[Duration]) -> Vec<String> {
    autoreleasepool(|_| {
        let f = formatter(NSDateFormatterStyle::MediumStyle);
        times
            .iter()
            .map(|at| f.stringFromDate(&date(*at)).to_string())
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The words depend on this Mac's settings; that they say when does not.
    #[test]
    fn times_are_written_out() {
        let now = SystemTime::now();
        let time = time_of_day(now);
        assert!(time.chars().any(char::is_numeric), "{time}");
        let since = now.duration_since(UNIX_EPOCH).expect("after 1970");
        let old = Duration::from_secs(1_000_000_000);
        let days = days_and_times(&[since, old]);
        assert!(days[0].contains(&time), "{} {time}", days[0]);
        assert!(days[1].contains("2001"), "{}", days[1]);
        // Without the time: "Today at 7:20 AM" has a 20 that is no year.
        let day = days[0].replace(&time, "");
        assert!(!day.contains("20"), "a word for today: {}", days[0]);
    }
}
