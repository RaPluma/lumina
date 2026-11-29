//! Theme engine: what the current theme is, how to change it, and when to.
//!
//! Two ways to switch, mirroring Light Switch:
//!   · colours only — flip `AppsUseLightTheme`/`SystemUsesLightTheme` and tell
//!     the shell, which restyles every app without touching the wallpaper
//!   · full theme  — apply a `.theme` file through the undocumented but stable
//!     `IThemeManager2` COM object (same API Settings uses)
//!
//! The schedule is a pure function so it can be tested without a clock.

use chrono::{Datelike, Local, TimeZone, Timelike};
use windows::core::{GUID, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::WindowsAndMessaging::{
    SendMessageTimeoutW, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE,
};

use crate::config::{format_hhmm, parse_hhmm, ApplyMode, Config};

// ---------------------------------------------------------------- registry --

const PERSONALIZE: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
const EXPLORER_ADV: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced";

fn read_dword(root: windows::Win32::System::Registry::HKEY, sub: &str, name: &str) -> Option<u32> {
    use windows::core::HSTRING;
    use windows::Win32::System::Registry::{RegGetValueW, RRF_RT_REG_DWORD};
    let sub = HSTRING::from(sub);
    let name = HSTRING::from(name);
    let mut value = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            root,
            PCWSTR(sub.as_ptr()),
            PCWSTR(name.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut _ as *mut _),
            Some(&mut size),
        )
    };
    (status.0 == 0).then_some(value)
}

fn write_dword(root: windows::Win32::System::Registry::HKEY, sub: &str, name: &str, value: u32) {
    use windows::core::HSTRING;
    use windows::Win32::System::Registry::{RegSetKeyValueW, REG_DWORD};
    let sub = HSTRING::from(sub);
    let name = HSTRING::from(name);
    unsafe {
        let _ = RegSetKeyValueW(
            root,
            PCWSTR(sub.as_ptr()),
            PCWSTR(name.as_ptr()),
            REG_DWORD.0,
            Some(&value as *const _ as *const core::ffi::c_void),
            std::mem::size_of::<u32>() as u32,
        );
    }
}

/// `true` = light theme currently active.
pub fn current_is_light() -> Option<bool> {
    use windows::Win32::System::Registry::HKEY_CURRENT_USER;
    read_dword(HKEY_CURRENT_USER, PERSONALIZE, "AppsUseLightTheme").map(|v| v != 0)
}

/// Colours-only switch: registry plus the broadcast the shell listens for.
pub fn apply_colors(is_light: bool) -> Result<(), String> {
    use windows::Win32::System::Registry::HKEY_CURRENT_USER;
    let value = u32::from(is_light);
    write_dword(HKEY_CURRENT_USER, PERSONALIZE, "AppsUseLightTheme", value);
    write_dword(HKEY_CURRENT_USER, PERSONALIZE, "SystemUsesLightTheme", value);
    broadcast_theme_change();
    Ok(())
}

fn broadcast_theme_change() {
    let area: Vec<u16> = "ImmersiveColorSet\0".encode_utf16().collect();
    let mut result = 0usize;
    unsafe {
        let _ = SendMessageTimeoutW(
            HWND(-1isize as *mut core::ffi::c_void),
            WM_SETTINGCHANGE,
            windows::Win32::Foundation::WPARAM(0),
            windows::Win32::Foundation::LPARAM(area.as_ptr() as isize),
            SMTO_ABORTIFHUNG,
            1000,
            Some(&mut result),
        );
    }
}

// ------------------------------------------------------- IThemeManager2 COM --

#[repr(C)]
struct ThemeManager2Vtbl {
    query_interface:
        unsafe extern "system" fn(*mut core::ffi::c_void, *const GUID, *mut *mut core::ffi::c_void) -> i32,
    add_ref: unsafe extern "system" fn(*mut core::ffi::c_void) -> u32,
    release: unsafe extern "system" fn(*mut core::ffi::c_void) -> u32,
    init: unsafe extern "system" fn(*mut core::ffi::c_void, i32) -> i32,
    _init_async: unsafe extern "system" fn(*mut core::ffi::c_void, HWND, i32) -> i32,
    _refresh: unsafe extern "system" fn(*mut core::ffi::c_void) -> i32,
    _refresh_async: unsafe extern "system" fn(*mut core::ffi::c_void, HWND, i32) -> i32,
    _refresh_complete: unsafe extern "system" fn(*mut core::ffi::c_void) -> i32,
    get_theme_count: unsafe extern "system" fn(*mut core::ffi::c_void, *mut i32) -> i32,
    get_theme: unsafe extern "system" fn(*mut core::ffi::c_void, i32, *mut *mut core::ffi::c_void) -> i32,
    _is_theme_disabled: unsafe extern "system" fn(*mut core::ffi::c_void, i32, *mut i32) -> i32,
    _get_current_theme: unsafe extern "system" fn(*mut core::ffi::c_void, *mut i32) -> i32,
    set_current_theme:
        unsafe extern "system" fn(*mut core::ffi::c_void, HWND, i32, i32, i32, i32) -> i32,
}

#[repr(C)]
struct ThemeVtbl {
    query_interface:
        unsafe extern "system" fn(*mut core::ffi::c_void, *const GUID, *mut *mut core::ffi::c_void) -> i32,
    add_ref: unsafe extern "system" fn(*mut core::ffi::c_void) -> u32,
    release: unsafe extern "system" fn(*mut core::ffi::c_void) -> u32,
    get_display_name: unsafe extern "system" fn(*mut core::ffi::c_void, *mut *mut u16) -> i32,
}

const CLSID_THEME_MANAGER2: GUID = GUID {
    data1: 0x9324da94,
    data2: 0x50ec,
    data3: 0x4a14,
    data4: [0xa7, 0x70, 0xe9, 0x0c, 0xa0, 0x3e, 0x7c, 0x8f],
};
const IID_THEME_MANAGER2: GUID = GUID {
    data1: 0xc1e8c83e,
    data2: 0x845d,
    data3: 0x4d95,
    data4: [0x81, 0xdb, 0xe2, 0x83, 0xfd, 0xff, 0xc0, 0x00],
};

struct ThemeMgr {
    _unknown: windows::core::IUnknown,
    ptr: *mut core::ffi::c_void,
}

impl ThemeMgr {
    unsafe fn create() -> Result<Self, i32> {
        // Ask for IUnknown: ThemeManager2 supports it, and the raw pointer is
        // all the hand-written vtable needs.
        let unknown: windows::core::IUnknown =
            match windows::Win32::System::Com::CoCreateInstance(
                &CLSID_THEME_MANAGER2,
                None,
                CLSCTX_INPROC_SERVER,
            ) {
                Ok(u) => u,
                Err(e) => return Err(e.code().0),
            };
        let ptr = windows::core::Interface::as_raw(&unknown) as *mut core::ffi::c_void;
        let vtbl = Self::vtbl_of(ptr);
        let hr = unsafe { (vtbl.init)(ptr, 0) };
        if hr < 0 {
            return Err(hr);
        }
        Ok(Self {
            _unknown: unknown,
            ptr,
        })
    }

    unsafe fn vtbl_of(ptr: *mut core::ffi::c_void) -> &'static ThemeManager2Vtbl {
        unsafe { &**(ptr as *const *const ThemeManager2Vtbl) }
    }

    unsafe fn vtbl(&self) -> &ThemeManager2Vtbl {
        unsafe { Self::vtbl_of(self.ptr) }
    }

    unsafe fn count(&self) -> i32 {
        let mut n = 0i32;
        let hr = unsafe { (self.vtbl().get_theme_count)(self.ptr, &mut n) };
        if hr < 0 {
            0
        } else {
            n
        }
    }

    unsafe fn display_name(&self, index: i32) -> Option<String> {
        let mut theme_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
        let hr = unsafe { (self.vtbl().get_theme)(self.ptr, index, &mut theme_ptr) };
        if hr < 0 || theme_ptr.is_null() {
            return None;
        }
        let tv = unsafe { &**(theme_ptr as *const *const ThemeVtbl) };
        let mut bstr: *mut u16 = std::ptr::null_mut();
        let hr = unsafe { (tv.get_display_name)(theme_ptr, &mut bstr) };
        if hr < 0 || bstr.is_null() {
            unsafe { (tv.release)(theme_ptr) };
            return None;
        }
        let mut len = 0usize;
        while unsafe { *bstr.add(len) } != 0 {
            len += 1;
        }
        let name = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(bstr, len) });
        unsafe {
            // BSTR owns the allocation; dropping it calls SysFreeString.
            drop(windows::core::BSTR::from_raw(bstr));
            (tv.release)(theme_ptr);
        }
        Some(name)
    }

    unsafe fn apply(&self, index: i32) -> bool {
        let hr = unsafe { (self.vtbl().set_current_theme)(self.ptr, HWND::default(), index, 1, 0, 0) };
        hr >= 0
    }
}



pub fn apply_full_theme(theme_file: &str) -> Result<(), String> {
    let stem = std::path::Path::new(theme_file)
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| theme_file.to_string());
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let mgr = ThemeMgr::create().map_err(|hr| format!("IThemeManager2 创建失败 hr=0x{hr:08x}"))?;
        let count = mgr.count();
        for i in 0..count {
            if let Some(name) = mgr.display_name(i) {
                if name.eq_ignore_ascii_case(&stem) {
                    return if mgr.apply(i) {
                        Ok(())
                    } else {
                        Err(format!("应用主题 '{name}' 失败"))
                    };
                }
            }
        }
        Err(format!("没找到名为 '{stem}' 的主题"))
    }
}

/// Switch the system to `is_light` using the configured strategy.
pub fn apply(cfg: &Config, is_light: bool) -> Result<(), String> {
    if cfg.theme.dry_run {
        return Ok(());
    }
    match cfg.theme.apply_mode {
        ApplyMode::Colors => apply_colors(is_light),
        ApplyMode::Full => {
            let file = if is_light {
                cfg.theme.day_theme.as_deref()
            } else {
                cfg.theme.night_theme.as_deref()
            };
            match file {
                Some(path) => apply_full_theme(path),
                None => apply_colors(is_light),
            }
        }
    }
}

// ----------------------------------------------------------------- schedule --

/// Minutes-of-day for sunrise and sunset, local time.
pub fn solar_times(
    latitude: f64,
    longitude: f64,
    year: i32,
    month: u32,
    day: u32,
    tz_offset_minutes: i32,
) -> Option<(u32, u32)> {
    let date = chrono::NaiveDate::from_ymd_opt(year, month, day)?;
    let doy = date.ordinal() as f64;
    let gamma = 2.0 * std::f64::consts::PI / 365.0 * (doy - 1.0);

    let eqtime = 229.18
        * (0.000075 + 0.001868 * gamma.cos()
            - 0.032077 * gamma.sin()
            - 0.014615 * (2.0 * gamma).cos()
            - 0.040849 * (2.0 * gamma).sin());
    let decl = 0.006918 - 0.399912 * gamma.cos() + 0.070257 * gamma.sin()
        - 0.006758 * (2.0 * gamma).cos()
        + 0.000907 * (2.0 * gamma).sin()
        - 0.002697 * (3.0 * gamma).cos()
        + 0.00148 * (3.0 * gamma).sin();

    let lat = latitude.to_radians();
    let zenith = 90.833f64.to_radians();
    let cos_ha = (zenith.cos() / (lat.cos() * decl.cos())) - lat.tan() * decl.tan();
    if !(-1.0..=1.0).contains(&cos_ha) {
        return None; // polar day or night
    }
    let ha = cos_ha.acos().to_degrees();

    let sunrise_utc = 720.0 - 4.0 * (longitude + ha) - eqtime;
    let sunset_utc = 720.0 - 4.0 * (longitude - ha) - eqtime;

    let to_local = |m: f64| -> Option<u32> {
        let v = m + tz_offset_minutes as f64;
        if !(0.0..1440.0).contains(&v) {
            return None;
        }
        Some(v.round() as u32)
    };
    Some((to_local(sunrise_utc)?, to_local(sunset_utc)?))
}

/// Coordinates used for the solar calculation. Without explicit settings the
/// local time zone gives a usable longitude (15 degrees per hour) and a middle
/// latitude, so `auto` still works out of the box.
pub fn effective_location(cfg: &Config) -> (f64, f64) {
    let now = Local::now();
    let offset_hours = now.offset().local_minus_utc() as f64 / 3600.0;
    let lon = cfg
        .theme
        .longitude
        .unwrap_or((offset_hours * 15.0).clamp(-180.0, 180.0));
    let lat = cfg.theme.latitude.unwrap_or(35.0);
    (lat, lon)
}

fn shifted(minutes: u32, offset: i32) -> u32 {
    (minutes as i32 + offset).rem_euclid(1440) as u32
}

/// Effective sunrise/sunset for the current day, honouring config and offsets.
pub fn today_bounds(cfg: &Config) -> (u32, u32) {
    let fallback = (
        parse_hhmm(&cfg.theme.sunrise).unwrap_or(7 * 60),
        parse_hhmm(&cfg.theme.sunset).unwrap_or(19 * 60),
    );
    let (sunrise, sunset) = if cfg.theme.mode != crate::config::ThemeMode::Auto {
        fallback
    } else {
        let (lat, lon) = effective_location(cfg);
        let now = Local::now();
        let offset = now.offset().local_minus_utc() / 60;
        solar_times(lat, lon, now.year(), now.month(), now.day(), offset).unwrap_or(fallback)
    };
    (
        shifted(sunrise, cfg.theme.offset_sunrise),
        shifted(sunset, cfg.theme.offset_sunset),
    )
}

/// Should the light theme be active at `minutes` of the day?
pub fn should_be_light(minutes: u32, sunrise: u32, sunset: u32) -> bool {
    if sunrise <= sunset {
        minutes >= sunrise && minutes < sunset
    } else {
        // Handles a sunset past midnight (high latitudes in summer).
        minutes >= sunrise || minutes < sunset
    }
}

/// `(is_light_target, minutes_until_it_happens)` — the next scheduled flip.
pub fn next_switch(minutes: u32, sunrise: u32, sunset: u32) -> (bool, u32) {
    let wrap = |from: u32, to: u32| -> u32 {
        if to > from {
            to - from
        } else {
            1440 - from + to
        }
    };
    if minutes < sunrise {
        (true, wrap(minutes, sunrise))
    } else if minutes < sunset {
        (false, wrap(minutes, sunset))
    } else {
        (true, wrap(minutes, sunrise))
    }
}

/// Minute-of-day of the next scheduled switch, and the wait until it happens.
pub fn next_boundary(now: u32, sunrise: u32, sunset: u32) -> (u32, u32) {
    let (_, wait) = next_switch(now, sunrise, sunset);
    ((now + wait) % 1440, wait)
}

/// Is `now` inside `[start, end)`, allowing the window to wrap past midnight?
pub fn in_window(now: u32, start: u32, end: u32) -> bool {
    if start == end {
        return false;
    }
    if start < end {
        now >= start && now < end
    } else {
        now >= start || now < end
    }
}
pub fn now_minutes() -> u32 {
    let now = Local::now();
    now.hour() * 60 + now.minute()
}

pub fn status_line(cfg: &Config) -> String {
    let now = now_minutes();
    let (sunrise, sunset) = today_bounds(cfg);
    if !cfg.theme.enabled {
        return format!(
            "自动切换已关闭 · 手动切换仍可用（日出 {} · 日落 {}）",
            format_hhmm(sunrise),
            format_hhmm(sunset)
        );
    }
    let light = current_is_light().unwrap_or(false);
    let (target, wait) = next_switch(now, sunrise, sunset);
    let when = Local::now() + chrono::Duration::minutes(wait as i64);
    let stamp = format_hhmm(when.hour() * 60 + when.minute());
    format!(
        "当前 {} · 日出 {}{} · 日落 {} · {} 后切换到{}",
        if light { "浅色" } else { "深色" },
        format_hhmm(sunrise),
        if cfg.theme.latitude.is_some() && cfg.theme.mode == crate::config::ThemeMode::Auto {
            "(计算)"
        } else {
            ""
        },
        format_hhmm(sunset),
        if wait >= 60 {
            format!("{} 小时 {} 分", wait / 60, wait % 60)
        } else {
            format!("{wait} 分钟")
        },
        if target { "浅色" } else { "深色" }
    ) + &format!("（{stamp}）")
}

/// Convenience for tests and the timer: local timestamp string.
pub fn local_hm(minutes: u32) -> String {
    format_hhmm(minutes)
}

#[allow(dead_code)]
pub fn local_now_for_test(ts: i64) -> Option<u32> {
    Local.timestamp_opt(ts, 0).single().map(|d| d.hour() * 60 + d.minute())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn day_window_is_light() {
        assert!(!should_be_light(6 * 60, 7 * 60, 19 * 60));
        assert!(should_be_light(7 * 60, 7 * 60, 19 * 60));
        assert!(should_be_light(12 * 60, 7 * 60, 19 * 60));
        assert!(!should_be_light(19 * 60, 7 * 60, 19 * 60));
        assert!(!should_be_light(23 * 60, 7 * 60, 19 * 60));
    }

    #[test]
    fn short_day_window() {
        // Winter at a high latitude: sunrise 09:00, sunset 15:00.
        assert!(should_be_light(12 * 60, 9 * 60, 15 * 60));
        assert!(!should_be_light(16 * 60, 9 * 60, 15 * 60));
    }

    #[test]
    fn window_wrapping_past_midnight() {
        // Sunset 01:00, sunrise 03:00 — the "light" band spans midnight.
        assert!(should_be_light(30, 3 * 60, 60)); // 00:30, after sunset
        assert!(!should_be_light(2 * 60, 3 * 60, 60)); // 02:00, still dark
        assert!(should_be_light(3 * 60 + 20, 3 * 60, 60)); // 03:20, after sunrise
    }

    #[test]
    fn manual_override_window() {
        // Same-day window.
        assert!(in_window(12 * 60, 10 * 60, 14 * 60));
        assert!(!in_window(15 * 60, 10 * 60, 14 * 60));
        // Wrapped window: evening pick lasts until the next sunrise.
        assert!(in_window(23 * 60, 22 * 60, 6 * 60));
        assert!(in_window(3 * 60, 22 * 60, 6 * 60));
        assert!(!in_window(12 * 60, 22 * 60, 6 * 60));
        // Boundary is the upcoming scheduled switch.
        assert_eq!(next_boundary(12 * 60, 7 * 60, 19 * 60), (19 * 60, 7 * 60));
        assert_eq!(next_boundary(20 * 60, 7 * 60, 19 * 60).0, 7 * 60);
    }

    #[test]
    fn next_switch_sequence() {
        assert_eq!(next_switch(6 * 60, 7 * 60, 19 * 60), (true, 60));
        assert_eq!(next_switch(12 * 60, 7 * 60, 19 * 60), (false, 7 * 60));
        assert_eq!(next_switch(20 * 60, 7 * 60, 19 * 60), (true, 11 * 60));
        assert_eq!(next_switch(18 * 60 + 59, 7 * 60, 19 * 60), (false, 1));
    }

    #[test]
    fn shanghai_solar_times_are_plausible() {
        // 2026-06-21, UTC+8: sunrise ≈ 04:50, sunset ≈ 19:00.
        let (sunrise, sunset) = solar_times(31.23, 121.47, 2026, 6, 21, 480).unwrap();
        assert!(
            (4 * 60 + 20..=5 * 60 + 20).contains(&sunrise),
            "sunrise was {sunrise}"
        );
        assert!(
            (18 * 60 + 30..=19 * 60 + 30).contains(&sunset),
            "sunset was {sunset}"
        );
        assert!(sunrise < sunset);
    }

    #[test]
    fn winter_solar_times_are_later_and_shorter() {
        let (sunrise_summer, sunset_summer) = solar_times(31.23, 121.47, 2026, 6, 21, 480).unwrap();
        let (sunrise_winter, sunset_winter) = solar_times(31.23, 121.47, 2026, 12, 21, 480).unwrap();
        assert!(sunrise_winter > sunrise_summer);
        assert!(sunset_winter < sunset_summer);
    }
}