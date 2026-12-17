//! Speaker volume, output device and microphone mute (Core Audio).

use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Foundation::S_OK;
use windows::Win32::Media::Audio::{
    AudioSessionStateExpired, DEVICE_STATE_ACTIVE, EDataFlow, IAudioSessionControl2, IAudioSessionManager2, IMMDevice,
    IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator, eCapture, eConsole, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, STGM_READ};
use windows::core::{Interface, PCWSTR, Result};

use crate::i18n::tr;
use crate::support::{Support, guard};

/// An output device: endpoint id, friendly name, whether it is the default.
#[derive(Clone, Debug, PartialEq)]
pub struct Output {
    pub id: String,
    pub name: String,
    pub default: bool,
}

/// An app playing through the speakers: its program (`key`), the name
/// shown, and its own level.
#[derive(Clone, Debug, PartialEq)]
pub struct AppVolume {
    pub key: String,
    pub name: String,
    pub level: f32,
    pub muted: bool,
}

/// One audio session; an app can have several.
struct Session {
    key: String,
    name: String,
    level: f32,
    muted: bool,
}

/// One row per program, its sessions together (the loudest stands for it),
/// in name order so rows keep their places between reads.
fn app_rows(sessions: Vec<Session>) -> Vec<AppVolume> {
    let mut rows: Vec<AppVolume> = Vec::new();
    for s in sessions {
        match rows.iter_mut().find(|r| r.key.eq_ignore_ascii_case(&s.key)) {
            Some(r) if s.level > r.level => (r.level, r.muted) = (s.level, s.muted),
            Some(_) => {}
            None => rows.push(AppVolume { key: s.key, name: s.name, level: s.level, muted: s.muted }),
        }
    }
    rows.sort_by_key(|r| r.name.to_lowercase());
    rows
}

pub struct Audio {
    enumerator: IMMDeviceEnumerator,
}

impl Audio {
    pub fn new() -> Result<Audio> {
        let enumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
        Ok(Audio { enumerator })
    }

    fn endpoint(&self, flow: EDataFlow) -> Result<IAudioEndpointVolume> {
        unsafe { self.enumerator.GetDefaultAudioEndpoint(flow, eConsole)?.Activate(CLSCTX_ALL, None) }
    }

    /// Speaker level (0..=1) and mute, or None without an output device.
    pub fn volume(&self) -> Option<(f32, bool)> {
        let e = self.endpoint(eRender).ok()?;
        unsafe { Some((e.GetMasterVolumeLevelScalar().ok()?, e.GetMute().ok()?.as_bool())) }
    }

    pub fn set_volume(&self, v: f32) -> Result<()> {
        let e = self.endpoint(eRender)?;
        unsafe {
            e.SetMasterVolumeLevelScalar(v.clamp(0.0, 1.0), std::ptr::null())?;
            if let Some(mute) = mute_for_level(v, e.GetMute()?.as_bool()) {
                e.SetMute(mute, std::ptr::null())?;
            }
        }
        Ok(())
    }

    pub fn set_speaker_mute(&self, on: bool) -> Result<()> {
        unsafe { self.endpoint(eRender)?.SetMute(on, std::ptr::null()) }
    }

    pub fn mic_muted(&self) -> Option<bool> {
        let e = self.endpoint(eCapture).ok()?;
        unsafe { e.GetMute().ok().map(|b| b.as_bool()) }
    }

    pub fn set_mic_mute(&self, on: bool) -> Result<()> {
        unsafe { self.endpoint(eCapture)?.SetMute(on, std::ptr::null()) }
    }

    /// The apps playing through the default speakers, each with its level.
    pub fn apps(&self) -> Vec<AppVolume> {
        app_rows(self.sessions().into_iter().map(|(s, _)| s).collect())
    }

    /// Sets every session of the program `key` to `v` (0..=1).
    pub fn set_app_volume(&self, key: &str, v: f32) -> Result<()> {
        for (s, vol) in self.sessions() {
            if s.key.eq_ignore_ascii_case(key) {
                unsafe {
                    vol.SetMasterVolume(v.clamp(0.0, 1.0), std::ptr::null())?;
                    if v > 0.0 && s.muted {
                        vol.SetMute(false, std::ptr::null())?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Mutes or unmutes every session of the program `key`.
    pub fn set_app_mute(&self, key: &str, on: bool) -> Result<()> {
        for (s, vol) in self.sessions() {
            if s.key.eq_ignore_ascii_case(key) {
                unsafe { vol.SetMute(on, std::ptr::null())? };
            }
        }
        Ok(())
    }

    /// The default speakers' live app sessions, without Windows' own sounds.
    fn sessions(&self) -> Vec<(Session, ISimpleAudioVolume)> {
        let read = || -> Result<Vec<(Session, ISimpleAudioVolume)>> {
            let device = unsafe { self.enumerator.GetDefaultAudioEndpoint(eRender, eConsole)? };
            let manager: IAudioSessionManager2 = unsafe { device.Activate(CLSCTX_ALL, None)? };
            let list = unsafe { manager.GetSessionEnumerator()? };
            let n = unsafe { list.GetCount()? };
            Ok((0..n).filter_map(|i| session(unsafe { list.GetSession(i) }.ok()?.cast().ok()?)).collect())
        };
        read().unwrap_or_default()
    }

    pub fn list_outputs(&self) -> Vec<Output> {
        let default = unsafe { self.enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }.ok().and_then(|d| device_id(&d));
        let Ok(all) = (unsafe { self.enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) }) else { return Vec::new() };
        let n = unsafe { all.GetCount() }.unwrap_or(0);
        (0..n)
            .filter_map(|i| {
                let d = unsafe { all.Item(i) }.ok()?;
                let id = device_id(&d)?;
                let name = friendly_name(&d).unwrap_or_else(|| tr("Speakers").into());
                Some(Output { default: default.as_deref() == Some(id.as_str()), id, name })
            })
            .collect()
    }
}

/// A session with its program and level; None for Windows' own sounds, a
/// session that has ended, or one whose program can't be read.
fn session(c: IAudioSessionControl2) -> Option<(Session, ISimpleAudioVolume)> {
    unsafe {
        if c.IsSystemSoundsSession() == S_OK || c.GetState().ok()? == AudioSessionStateExpired {
            return None;
        }
        let key = crate::taskmgr::sys::exe_path(c.GetProcessId().ok()?)?;
        let name = crate::taskmgr::sys::file_description(&key)
            .filter(|d| !d.trim().is_empty())
            .unwrap_or_else(|| std::path::Path::new(&key).file_stem().map_or_else(|| key.clone(), |s| s.to_string_lossy().into_owned()));
        let vol: ISimpleAudioVolume = c.cast().ok()?;
        let level = vol.GetMasterVolume().ok()?;
        let muted = vol.GetMute().ok()?.as_bool();
        Some((Session { key, name, level, muted }, vol))
    }
}

fn device_id(d: &IMMDevice) -> Option<String> {
    unsafe {
        let p = d.GetId().ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        s
    }
}

fn friendly_name(d: &IMMDevice) -> Option<String> {
    unsafe {
        let store = d.OpenPropertyStore(STGM_READ).ok()?;
        let v = store.GetValue(&PKEY_Device_FriendlyName).ok()?;
        Some(v.to_string()).filter(|s| !s.is_empty())
    }
}

/// Makes `id` the default output for every role. Windows has no public API
/// for this; the policy-config COM object Windows' own sound settings use
/// does it, and may be missing on some builds.
pub fn set_default_output(id: &str) -> Support<()> {
    let wide: Vec<u16> = id.encode_utf16().chain([0]).collect();
    guard(|| policy::set_default(PCWSTR(wide.as_ptr())))
}

#[allow(non_snake_case)]
mod policy {
    use windows::Win32::Media::Audio::{ERole, eCommunications, eConsole, eMultimedia};
    use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
    use windows::core::{GUID, HRESULT, IUnknown, PCWSTR, Result, interface};

    const CLSID_POLICY_CONFIG: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

    /// `id` (a NUL-terminated endpoint id) becomes the default for every role.
    pub fn set_default(id: PCWSTR) -> Result<()> {
        unsafe {
            let pc: IPolicyConfig = CoCreateInstance(&CLSID_POLICY_CONFIG, None, CLSCTX_ALL)?;
            for role in [eConsole, eMultimedia, eCommunications] {
                pc.SetDefaultEndpoint(id, role).ok()?;
            }
        }
        Ok(())
    }

    /// Undocumented; only `SetDefaultEndpoint` is called. The earlier slots
    /// keep the vtable layout and are never used.
    #[interface("f8679f50-850a-41cf-9c72-430f290290c8")]
    unsafe trait IPolicyConfig: IUnknown {
        fn GetMixFormat(&self) -> HRESULT;
        fn GetDeviceFormat(&self) -> HRESULT;
        fn ResetDeviceFormat(&self) -> HRESULT;
        fn SetDeviceFormat(&self) -> HRESULT;
        fn GetProcessingPeriod(&self) -> HRESULT;
        fn SetProcessingPeriod(&self) -> HRESULT;
        fn GetShareMode(&self) -> HRESULT;
        fn SetShareMode(&self) -> HRESULT;
        fn GetPropertyValue(&self) -> HRESULT;
        fn SetPropertyValue(&self) -> HRESULT;
        fn SetDefaultEndpoint(&self, id: PCWSTR, role: ERole) -> HRESULT;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(key: &str, name: &str, level: f32) -> Session {
        Session { key: key.into(), name: name.into(), level, muted: false }
    }

    #[test]
    fn an_apps_sessions_share_one_row_and_rows_go_by_name() {
        let rows = app_rows(vec![session("c:\\b.exe", "Beta", 0.5), session("c:\\a.exe", "Alpha", 0.2), session("C:\\B.EXE", "Beta", 0.9)]);
        let got: Vec<(&str, f32)> = rows.iter().map(|r| (r.name.as_str(), r.level)).collect();
        assert_eq!(got, [("Alpha", 0.2), ("Beta", 0.9)], "the loudest session stands for the app");
        assert_eq!(rows[1].key, "c:\\b.exe");
    }

    /// Live check on this PC (run with --ignored): a count only, never names.
    #[test]
    #[ignore]
    fn live_apps_playing_sound_are_read() {
        use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let apps = Audio::new().expect("audio").apps();
        let named = apps.iter().filter(|a| !a.name.is_empty()).count();
        println!("apps with sound sessions: {}, named: {named}", apps.len());
        assert_eq!(named, apps.len());
    }
}

/// The mute a volume level `v` asks for, if it isn't so already: 0% mutes,
/// as Windows' own slider does, since a level of 0 alone still lets a faint
/// sound through on some devices (#83); any level above unmutes.
fn mute_for_level(v: f32, muted: bool) -> Option<bool> {
    let silent = v <= 0.0;
    (silent != muted).then_some(silent)
}

#[cfg(test)]
mod level_tests {
    use super::*;

    #[test]
    fn the_slider_at_zero_mutes_and_above_zero_unmutes() {
        // #83: at 0% Windows still lets a faint sound through unless muted.
        assert_eq!(mute_for_level(0.0, false), Some(true));
        assert_eq!(mute_for_level(0.0, true), None, "already muted");
        assert_eq!(mute_for_level(0.3, true), Some(false));
        assert_eq!(mute_for_level(0.3, false), None);
        assert_eq!(mute_for_level(-0.1, false), Some(true), "clamped to 0");
    }
}
