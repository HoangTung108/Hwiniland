//! The bar clock: its text and when to redraw it next.

use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::Globalization::{DATE_LONGDATE, DATE_SHORTDATE, ENUM_DATE_FORMATS_FLAGS, GetDateFormatEx, GetTimeFormatEx, TIME_FORMAT_FLAGS, TIME_NOSECONDS, TIME_NOTIMEMARKER};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::core::{PCWSTR, w};

const MINUTE_MS: u32 = 60_000;

/// Milliseconds from `sec:ms` past the minute to the next minute (1..=60000).
pub fn ms_to_next_minute(sec: u16, ms: u16) -> u32 {
    let into = u32::from(sec.min(59)) * 1_000 + u32::from(ms.min(999));
    MINUTE_MS - into
}

/// Milliseconds until the clock next changes.
pub fn delay_now() -> u32 {
    let t = unsafe { GetLocalTime() };
    ms_to_next_minute(t.wSecond, t.wMilliseconds)
}

/// (time, date) in the user's own formats, e.g. ("8:45 PM", "12/6/2026").
pub fn clock_text() -> (String, String) {
    (time_text(TIME_NOSECONDS), date_text())
}

/// The narrow bar's clock, as Windows shows it there: ("8:45", "12/6").
pub fn clock_text_short() -> (String, String) {
    let year = unsafe { GetLocalTime() }.wYear;
    (time_text(TIME_NOSECONDS | TIME_NOTIMEMARKER), strip_year(&date_text(), year))
}

/// A time of day (minutes from midnight) in the user's format.
pub fn time_of(minute: u16) -> String {
    let t = SYSTEMTIME { wHour: minute / 60 % 24, wMinute: minute % 60, ..Default::default() };
    let mut buf = [0u16; 64];
    let n = unsafe { GetTimeFormatEx(PCWSTR::null(), TIME_NOSECONDS, Some(&t), PCWSTR::null(), Some(&mut buf)) };
    wide_to_string(&buf, n)
}

// A null locale name is LOCALE_NAME_USER_DEFAULT.
fn time_text(flags: TIME_FORMAT_FLAGS) -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetTimeFormatEx(PCWSTR::null(), flags, None, PCWSTR::null(), Some(&mut buf)) };
    wide_to_string(&buf, n)
}

fn date_text() -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetDateFormatEx(PCWSTR::null(), DATE_SHORTDATE, None, PCWSTR::null(), Some(&mut buf), PCWSTR::null()) };
    wide_to_string(&buf, n)
}

/// A single local-time snapshot, with no redundant locale date formatting.
pub fn compact_status() -> (String, String) {
    let t = unsafe { GetLocalTime() };
    let mut buf = [0u16; 64];
    let n = unsafe { GetDateFormatEx(PCWSTR::null(), ENUM_DATE_FORMATS_FLAGS(0), Some(&t), w!("ddd d MMM"), Some(&mut buf), PCWSTR::null()) };
    let date = if n > 0 { wide_to_string(&buf, n) } else { format!("{:02}/{:02}", t.wDay, t.wMonth) };
    (format!("{:02}:{:02}", t.wHour, t.wMinute), date)
}

/// Localized weekday and date from the same clock snapshot.
pub fn signature_status() -> (String, String, String) {
    let t = unsafe { GetLocalTime() };
    let format_date = |pattern: PCWSTR| {
        let mut buf = [0u16; 64];
        let n = unsafe { GetDateFormatEx(PCWSTR::null(), ENUM_DATE_FORMATS_FLAGS(0), Some(&t), pattern, Some(&mut buf), PCWSTR::null()) };
        wide_to_string(&buf, n)
    };
    let weekday = format_date(w!("dddd"));
    let date = format_date(w!("d MMM yyyy"));
    (format!("{:02}:{:02}", t.wHour, t.wMinute), weekday,
        if date.is_empty() { format!("{:02}/{:02}/{:04}", t.wDay, t.wMonth, t.wYear) } else { date })
}

/// Today in short, with its weekday ("Mon 7 Dec").
pub fn day_text() -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetDateFormatEx(PCWSTR::null(), ENUM_DATE_FORMATS_FLAGS(0), None, w!("ddd d MMM"), Some(&mut buf), PCWSTR::null()) };
    wide_to_string(&buf, n)
}

/// Today in the user's long format ("Monday, December 7, 2026"), for the
/// clock's tip.
pub fn long_date() -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetDateFormatEx(PCWSTR::null(), DATE_LONGDATE, None, PCWSTR::null(), Some(&mut buf), PCWSTR::null()) };
    wide_to_string(&buf, n)
}

/// A short date without its year (four digits, or two), wherever the
/// user's format puts it, and without the separator next to it.
pub fn strip_year(date: &str, year: u16) -> String {
    let not_part = |c: char| !c.is_alphanumeric();
    for y in [year.to_string(), format!("{:02}", year % 100)] {
        if let Some(rest) = date.strip_suffix(y.as_str()) {
            return rest.trim_end_matches(not_part).to_string();
        }
        if let Some(rest) = date.strip_prefix(y.as_str()) {
            return rest.trim_start_matches(not_part).to_string();
        }
    }
    date.to_string()
}

/// The text GetTimeFormatEx/GetDateFormatEx wrote (`n` counts the trailing nul).
fn wide_to_string(buf: &[u16], n: i32) -> String {
    let len = usize::try_from(n).unwrap_or(0).saturating_sub(1).min(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_minute_delay_counts_to_the_top_of_the_minute() {
        assert_eq!(ms_to_next_minute(15, 250), 44_750);
        assert_eq!(ms_to_next_minute(59, 999), 1);
        assert_eq!(ms_to_next_minute(0, 0), 60_000);
    }

    #[test]
    fn short_date_drops_the_year_in_any_order() {
        assert_eq!(strip_year("12/6/2026", 2026), "12/6");
        assert_eq!(strip_year("06-12-2026", 2026), "06-12");
        assert_eq!(strip_year("2026-12-06", 2026), "12-06");
        assert_eq!(strip_year("6.12.26", 2026), "6.12");
    }
}
