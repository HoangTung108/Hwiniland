//! Night light. Windows keeps its on/off state in a CloudStore registry
//! blob and applies a change when a newer blob is written. The format is
//! undocumented, so anything that doesn't match it is left alone.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

const KEY: windows::core::PCWSTR = windows::core::w!(
    r"Software\Microsoft\Windows\CurrentVersion\CloudStore\Store\DefaultAccount\Current\default$windows.data.bluelightreduction.bluelightreductionstate\windows.data.bluelightreduction.bluelightreductionstate"
);

/// The value Windows writes before night light was ever turned on.
const NEVER_USED_LEN: usize = 13;
const STATE_AT: usize = 18;
const ON: u8 = 0x15;
const OFF: u8 = 0x13;

/// Unsigned LEB128, as the blob stores its timestamps.
pub fn leb128(mut v: u64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let b = (v & 0x7F) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return out;
        }
        out.push(b | 0x80);
    }
}

const HEAD: [u8; 10] = [0x43, 0x42, 0x01, 0x00, 0x0A, 0x02, 0x01, 0x00, 0x2A, 0x06];
const MID: [u8; 3] = [0x2A, 0x2B, 0x0E];

/// Whether the blob says night light is on; None for a format we don't know.
pub fn is_on(data: &[u8]) -> Option<bool> {
    if data.len() == NEVER_USED_LEN && data[..9] == HEAD[..9] {
        return Some(false);
    }
    if data.len() <= STATE_AT || data[..10] != HEAD || data[15..18] != MID {
        return None;
    }
    match data[STATE_AT] {
        ON => Some(true),
        OFF => Some(false),
        _ => None,
    }
}

/// A state blob saying `on`, stamped `unix_secs` (and `filetime` inside).
pub fn blob(on: bool, unix_secs: u64, filetime: u64) -> Vec<u8> {
    let mut b = HEAD.to_vec();
    b.extend(leb128(unix_secs));
    b.extend(MID);
    b.push(if on { ON } else { OFF });
    b.extend([0x43, 0x42, 0x01, 0x00]);
    if on {
        b.extend([0x10, 0x00]);
    }
    b.extend([0xD0, 0x0A, 0x02, 0xC6, 0x14]);
    b.extend(leb128(filetime));
    b.extend([0x00, 0x00, 0x00, 0x00]);
    b
}

/// The second a state blob was written in.
fn stamp(data: &[u8]) -> Option<u64> {
    let bytes = data.get(HEAD.len()..HEAD.len() + 5)?;
    Some(bytes.iter().enumerate().fold(0, |v, (i, b)| v | u64::from(b & 0x7F) << (7 * i)))
}

/// How long to wait so that a change made `now` is in a later second than the
/// `last` one: Windows takes only newer ones, and counts in seconds. A `last`
/// from the future (the clock was set back) isn't waited for.
fn pause(now: Duration, last: u64) -> Duration {
    if now.as_secs() == last { Duration::from_secs(last + 1) - now } else { Duration::ZERO }
}

/// The current state; None when the value is missing or unfamiliar.
pub fn read() -> Option<bool> {
    is_on(&stored()?)
}

fn stored() -> Option<Vec<u8>> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RegGetValueW};
    let mut buf = vec![0u8; 256];
    let mut len = buf.len() as u32;
    let r = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, KEY, windows::core::w!("Data"), RRF_RT_REG_BINARY, None, Some(buf.as_mut_ptr().cast()), Some(&mut len))
    };
    if r.is_err() {
        return None;
    }
    buf.truncate(len as usize);
    Some(buf)
}

/// Turns night light on or off. Refuses when the stored value isn't one
/// this code understands, so an unknown format is never overwritten.
pub fn set(on: bool) -> Result<(), String> {
    let Some(old) = stored().filter(|b| is_on(b).is_some()) else {
        return Err(k!("Night light can't be changed on this Windows build").into());
    };
    let unix = || SystemTime::now().duration_since(UNIX_EPOCH).map_err(|e| e.to_string());
    if let Some(last) = stamp(&old) {
        std::thread::sleep(pause(unix()?, last));
    }
    let unix = unix()?;
    // FILETIME: 100 ns ticks since 1601.
    let filetime = unix.as_nanos() as u64 / 100 + 116_444_736_000_000_000;
    let data = blob(on, unix.as_secs(), filetime);
    super::registry::write_bytes(KEY, windows::core::w!("Data"), &data)?;
    // Windows' own CloudStore sends this "store changed" ping when it saves;
    // without it Windows notices a direct write only later.
    super::system::publish_wnf(CLOUDSTORE_CHANGED, &[])
}

/// The empty notification Windows.CloudStore.dll publishes after a save.
const CLOUDSTORE_CHANGED: u64 = 0x1282_0D3A_A3BC_0875;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_are_unsigned_leb128() {
        assert_eq!(leb128(1_752_830_477), [0x8D, 0xA4, 0xE8, 0xC3, 0x06]);
        assert_eq!(leb128(5), [0x05]);
        assert_eq!(leb128(300), [0xAC, 0x02]);
    }

    #[test]
    fn two_changes_are_never_in_the_same_second() {
        let ts = 1_752_830_477;
        assert_eq!(stamp(&blob(true, ts, 1)), Some(ts));
        assert_eq!(stamp(&[1, 2, 3]), None);
        let at = |ms| Duration::from_secs(ts) + Duration::from_millis(ms);
        assert_eq!(pause(at(300), ts), Duration::from_millis(700));
        assert_eq!(pause(at(1000), ts), Duration::ZERO);
        assert_eq!(pause(at(0), ts + 60), Duration::ZERO);
    }

    #[test]
    fn the_never_used_value_reads_as_off() {
        let never = [0x43, 0x42, 0x01, 0x00, 0x0A, 0x02, 0x01, 0x00, 0x2A, 0x2A, 0x00, 0x00, 0x00];
        assert_eq!(is_on(&never), Some(false));
        assert_eq!(is_on(&[1, 2, 3]), None);
    }

    #[test]
    fn on_differs_from_off_by_the_state_byte_and_two_inserted_bytes() {
        let (ts, ft) = (1_752_830_477, 133_960_000_000_000_000);
        let on = blob(true, ts, ft);
        let off = blob(false, ts, ft);
        assert_eq!(is_on(&on), Some(true));
        assert_eq!(is_on(&off), Some(false));
        assert_eq!(&off[..10], [0x43, 0x42, 0x01, 0x00, 0x0A, 0x02, 0x01, 0x00, 0x2A, 0x06]);
        assert_eq!(&off[10..15], leb128(ts).as_slice());
        assert_eq!(&off[15..23], [0x2A, 0x2B, 0x0E, OFF, 0x43, 0x42, 0x01, 0x00]);
        assert_eq!((on[STATE_AT], &on[23..25]), (ON, &[0x10, 0x00][..]));
        let mut stripped = on.clone();
        stripped.drain(23..25);
        stripped[STATE_AT] = OFF;
        assert_eq!(stripped, off);
        assert!(off.ends_with(&[0x00, 0x00, 0x00, 0x00]));
    }
}
