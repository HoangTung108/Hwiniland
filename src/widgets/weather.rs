//! Weather from Open-Meteo (free, no account). Asked only once the user has
//! selected a place or automatic location; only weather query data is sent.

use serde_json::Value;

use super::sky::Sky;
use crate::calendar::dates::Day;
use crate::config::TempUnit;
use crate::events::{AppEvent, EventSender};
use crate::log;
use crate::net::{Net, url_encode};

/// Days shown after today.
pub const DAYS: usize = 3;

#[derive(Clone, Debug, PartialEq)]
pub struct DayAhead {
    pub day: Day,
    pub sky: Sky,
    pub high: f32,
    pub low: f32,
}

/// Temperatures are in °C.
#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    /// The place's own name, as the service spells it.
    pub place: String,
    /// Its country's two letters.
    pub country: String,
    pub now: f32,
    pub feels: f32,
    pub sky: Sky,
    pub words: &'static str,
    pub is_day: bool,
    /// Today, then the next `DAYS`.
    pub days: Vec<DayAhead>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trouble {
    NoSuchPlace,
    Offline,
}

/// A WMO weather code's picture and words (in English: `tr` where shown).
pub fn describe(code: i64) -> (Sky, &'static str) {
    match code {
        0 => (Sky::Clear, k!("Clear sky")),
        1 => (Sky::Clear, k!("Mostly clear")),
        2 => (Sky::Partly, k!("Partly cloudy")),
        3 => (Sky::Cloudy, k!("Cloudy")),
        45 | 48 => (Sky::Fog, k!("Fog")),
        51..=57 => (Sky::Rain, k!("Drizzle")),
        61 | 63 | 66 => (Sky::Rain, k!("Rain")),
        65 | 67 => (Sky::Rain, k!("Heavy rain")),
        80..=82 => (Sky::Rain, k!("Showers")),
        71..=77 | 85 | 86 => (Sky::Snow, k!("Snow")),
        95..=99 => (Sky::Storm, k!("Thunderstorm")),
        _ => (Sky::Cloudy, k!("Cloudy")),
    }
}

/// "12°", in the user's unit.
pub fn degrees(celsius: f32, fahrenheit: bool) -> String {
    let t = if fahrenheit { celsius * 9.0 / 5.0 + 32.0 } else { celsius };
    // Never "-0°".
    format!("{}°", t.round() as i32)
}

/// "12°C": for the one that stands alone.
pub fn degrees_unit(celsius: f32, fahrenheit: bool) -> String {
    format!("{}{}", degrees(celsius, fahrenheit), if fahrenheit { 'F' } else { 'C' })
}

/// Where people read temperatures in °F.
const FAHRENHEIT: [&str; 12] = ["US", "PR", "GU", "VI", "AS", "MP", "BS", "KY", "LR", "PW", "FM", "MH"];

/// Whether to show °F: as chosen, or as they do in the place's country.
/// (Windows' region says little: many keep it American elsewhere.)
pub fn fahrenheit(unit: TempUnit, country: &str) -> bool {
    match unit {
        TempUnit::Celsius => false,
        TempUnit::Fahrenheit => true,
        TempUnit::Auto => FAHRENHEIT.contains(&country),
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Place {
    name: String,
    country: String,
    at: (f64, f64),
}

/// The best match.
fn parse_place(v: &Value) -> Option<Place> {
    let hit = v.get("results")?.get(0)?;
    let text = |key| hit.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
    Some(Place { name: hit.get("name")?.as_str()?.to_string(), country: text("country_code"), at: (hit.get("latitude")?.as_f64()?, hit.get("longitude")?.as_f64()?) })
}

/// "2026-12-07"
fn parse_day(s: &str) -> Option<Day> {
    let mut it = s.split('-');
    let day = Day { year: it.next()?.parse().ok()?, month: it.next()?.parse().ok()?, day: it.next()?.parse().ok()? };
    ((1..=12).contains(&day.month) && (1..=31).contains(&day.day)).then_some(day)
}

fn parse_report(place: Place, v: &Value) -> Option<Report> {
    let now = v.get("current")?;
    let num = |v: &Value, key: &str| v.get(key)?.as_f64().map(|n| n as f32);
    let (sky, words) = describe(now.get("weather_code")?.as_i64()?);
    let daily = v.get("daily")?;
    let col = |key: &str| daily.get(key).and_then(Value::as_array);
    let (dates, codes) = (col("time")?, col("weather_code")?);
    let (highs, lows) = (col("temperature_2m_max")?, col("temperature_2m_min")?);
    let days = (0..dates.len())
        .filter_map(|i| {
            Some(DayAhead {
                day: parse_day(dates[i].as_str()?)?,
                sky: describe(codes.get(i)?.as_i64()?).0,
                high: highs.get(i)?.as_f64()? as f32,
                low: lows.get(i)?.as_f64()? as f32,
            })
        })
        .collect();
    let is_day = now.get("is_day").and_then(Value::as_i64) != Some(0);
    Some(Report { place: place.name, country: place.country, now: num(now, "temperature_2m")?, feels: num(now, "apparent_temperature")?, sky, words, is_day, days })
}

// Resolve only on the existing weather worker, never on the UI thread.
fn region() -> String {
    windows::Globalization::GeographicRegion::new()
        .and_then(|r| r.CodeTwoLetter())
        .map(|s| String::from_utf16_lossy(&s))
        .unwrap_or_default()
}

fn timezone() -> String {
    use windows::Win32::System::Time::{DYNAMIC_TIME_ZONE_INFORMATION, GetDynamicTimeZoneInformation};
    let mut info = DYNAMIC_TIME_ZONE_INFORMATION::default();
    if unsafe { GetDynamicTimeZoneInformation(&mut info) } == u32::MAX { return String::new(); }
    let n = info.TimeZoneKeyName.iter().position(|&c| c == 0).unwrap_or(info.TimeZoneKeyName.len());
    String::from_utf16_lossy(&info.TimeZoneKeyName[..n])
}

fn representative(zone: &str, country: &str) -> Option<(&'static str, &'static str)> {
    Some(match (zone, country) {
        ("SE Asia Standard Time", "VN") => ("Hanoi", "VN"),
        ("SE Asia Standard Time", "KH") => ("Phnom Penh", "KH"),
        ("SE Asia Standard Time", "LA") => ("Vientiane", "LA"),
        ("SE Asia Standard Time", _) => ("Bangkok", "TH"),
        ("Tokyo Standard Time", _) => ("Tokyo", "JP"),
        ("Korea Standard Time", _) => ("Seoul", "KR"),
        ("China Standard Time", _) => ("Beijing", "CN"),
        ("Singapore Standard Time", "MY") => ("Kuala Lumpur", "MY"),
        ("Singapore Standard Time", _) => ("Singapore", "SG"),
        ("India Standard Time", _) => ("New Delhi", "IN"),
        ("GMT Standard Time", "IE") => ("Dublin", "IE"),
        ("GMT Standard Time", _) => ("London", "GB"),
        ("W. Europe Standard Time", "IT") => ("Rome", "IT"),
        ("W. Europe Standard Time", _) => ("Berlin", "DE"),
        ("Romance Standard Time", "ES") => ("Madrid", "ES"),
        ("Romance Standard Time", _) => ("Paris", "FR"),
        ("Eastern Standard Time", "CA") => ("Toronto", "CA"),
        ("Eastern Standard Time", _) => ("New York", "US"),
        ("Central Standard Time", _) => ("Chicago", "US"),
        ("Mountain Standard Time", _) => ("Denver", "US"),
        ("Pacific Standard Time", "CA") => ("Vancouver", "CA"),
        ("Pacific Standard Time", _) => ("Los Angeles", "US"),
        ("AUS Eastern Standard Time", _) => ("Sydney", "AU"),
        ("New Zealand Standard Time", _) => ("Auckland", "NZ"),
        (_, "VN") => ("Hanoi", "VN"),
        (_, "TH") => ("Bangkok", "TH"),
        (_, "GB") => ("London", "GB"),
        (_, "FR") => ("Paris", "FR"),
        (_, "DE") => ("Berlin", "DE"),
        _ => return None,
    })
}

fn device_place(country: &str) -> Option<Place> {
    use windows::Devices::Geolocation::{Geolocator, PositionStatus};
    use windows::Foundation::TimeSpan;
    let locator = Geolocator::new().ok()?;
    if matches!(locator.LocationStatus().ok()?, PositionStatus::Disabled | PositionStatus::NotAvailable) { return None; }
    // Do not request permission or change Windows privacy settings.
    let position = locator.GetGeopositionAsyncWithAgeAndTimeout(
        TimeSpan { duration: 300 * 10_000_000 }, TimeSpan { duration: 5 * 10_000_000 }
    ).ok()?.join().ok()?;
    let point = position.Coordinate().ok()?.Point().ok()?.Position().ok()?;
    let (lat, lon) = (point.Latitude, point.Longitude);
    if !lat.is_finite() || !lon.is_finite() || lat.abs() > 90.0 || lon.abs() > 180.0 { return None; }
    Some(Place { name: format!("{lat:.2}, {lon:.2}"), country: country.into(), at: (lat, lon) })
}

fn look_up(asked: &str) -> windows::core::Result<Result<Report, Trouble>> {
    let net = Net::new()?;
    let automatic = asked.trim().eq_ignore_ascii_case("auto") || asked.trim().is_empty();
    let country = if automatic { region() } else { String::new() };
    let direct = if automatic { device_place(&country) } else { None };
    let place = if let Some(place) = direct { place } else {
        let (name, filter) = if automatic {
            let Some((name, code)) = representative(&timezone(), &country) else { return Ok(Err(Trouble::NoSuchPlace)); };
            (name, format!("&countryCode={code}"))
        } else {
            (match asked.trim() { "Hà Nội" | "hà nội" | "Ha Noi" | "ha noi" => "Hanoi", other => other }, String::new())
        };
        let find = format!("https://geocoding-api.open-meteo.com/v1/search?name={}&count=1&language=en&format=json{filter}", url_encode(name));
        let Some(found) = net.bytes_up_to(&find, 128 * 1024)?.and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else { return Ok(Err(Trouble::Offline)) };
        let Some(place) = parse_place(&found) else { return Ok(Err(Trouble::NoSuchPlace)) };
        place
    };
    let (lat, lon) = place.at;
    let url = format!(
        "https://api.open-meteo.com/v1/forecast?latitude={lat:.2}&longitude={lon:.2}\
         &current=temperature_2m,apparent_temperature,weather_code,is_day\
         &daily=weather_code,temperature_2m_max,temperature_2m_min&timezone=auto&forecast_days={}",
        DAYS + 1
    );
    Ok(net.bytes_up_to(&url, 128 * 1024)?.and_then(|b| serde_json::from_slice::<Value>(&b).ok()).and_then(|v| parse_report(place, &v)).ok_or(Trouble::Offline))
}

/// Asks in the background; `AppEvent::Weather` brings the answer.
pub fn fetch(place: String, tx: EventSender) {
    crate::net::spawn("weather", move || {
        let answer = look_up(&place).unwrap_or_else(|e| {
            log::debug(&format!("weather failed: {:#010x}", e.code().0));
            Err(Trouble::Offline)
        });
        tx.send(AppEvent::Weather { place, answer });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANSWER: &str = r#"{"current":{"time":"2026-12-06T21:00","temperature_2m":9.0,"apparent_temperature":7.1,"weather_code":3,"is_day":0},
        "daily":{"time":["2026-12-06","2026-12-07"],"weather_code":[3,61],"temperature_2m_max":[9.4,8.9],"temperature_2m_min":[8.7,-7.4]}}"#;

    #[test]
    fn timezone_fallback_respects_region() {
        assert_eq!(representative("SE Asia Standard Time", "VN"), Some(("Hanoi", "VN")));
        assert_eq!(representative("SE Asia Standard Time", "TH"), Some(("Bangkok", "TH")));
        assert_eq!(representative("unknown", ""), None);
    }

    fn london() -> Place {
        Place { name: "London".into(), country: "GB".into(), at: (51.5, -0.12) }
    }

    #[test]
    fn the_unit_is_the_places_own_unless_chosen() {
        assert!(!fahrenheit(TempUnit::Auto, "IN") && fahrenheit(TempUnit::Auto, "US") && !fahrenheit(TempUnit::Auto, ""));
        assert!(fahrenheit(TempUnit::Fahrenheit, "IN") && !fahrenheit(TempUnit::Celsius, "US"));
        assert_eq!((degrees_unit(19.4, false), degrees_unit(19.4, true)), ("19°C".into(), "67°F".into()));
    }

    #[test]
    fn reads_the_services_answer() {
        let r = parse_report(london(), &serde_json::from_str(ANSWER).unwrap()).unwrap();
        assert_eq!((r.place.as_str(), r.country.as_str()), ("London", "GB"));
        assert_eq!((r.now, r.feels, r.words, r.is_day), (9.0, 7.1, "Cloudy", false));
        assert_eq!(r.days[1], DayAhead { day: Day { year: 2026, month: 12, day: 7 }, sky: Sky::Rain, high: 8.9, low: -7.4 });
    }

    #[test]
    fn an_answer_without_a_place_or_weather_is_no_answer() {
        assert_eq!(parse_place(&serde_json::json!({ "generationtime_ms": 0.1 })), None);
        assert_eq!(parse_report(london(), &serde_json::json!({ "error": true })), None);
        let hit = serde_json::json!({ "results": [{ "name": "London", "country_code": "GB", "latitude": 51.5, "longitude": -0.12 }] });
        assert_eq!(parse_place(&hit), Some(london()));
    }

    #[test]
    fn degrees_round_in_either_unit() {
        assert_eq!(degrees(9.4, false), "9°");
        assert_eq!(degrees(-0.4, false), "0°");
        assert_eq!(degrees(0.0, true), "32°");
        assert_eq!(degrees(37.0, true), "99°");
    }

    #[test]
    fn unknown_codes_still_have_a_picture() {
        assert_eq!(describe(95).0, Sky::Storm);
        assert_eq!(describe(1234).0, Sky::Cloudy);
    }

    /// Network check, run by hand: `cargo test weather_for_a_big_city -- --ignored`.
    #[test]
    #[ignore]
    fn weather_for_a_big_city() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let r = look_up("London").unwrap().unwrap();
        assert_eq!((r.place.as_str(), r.country.as_str(), r.days.len()), ("London", "GB", DAYS + 1));
        assert_eq!(look_up("Qqzzxxyyvv").unwrap(), Err(Trouble::NoSuchPlace));
    }
}
