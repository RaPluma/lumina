//! Displays and their DDC/CI brightness.
//!
//! Every attached display is listed, whether or not it answers DDC/CI: laptop
//! panels usually do not, and hiding them made the flyout look like it had
//! lost a monitor. Unsupported ones stay visible with a disabled slider.

use windows::Win32::Devices::Display::{
    DestroyPhysicalMonitors, GetMonitorBrightness, GetNumberOfPhysicalMonitorsFromHMONITOR,
    GetPhysicalMonitorsFromHMONITOR, SetMonitorBrightness, PHYSICAL_MONITOR,
};
use windows::Win32::Foundation::{
    CloseHandle, BOOL, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, LPARAM, RECT, TRUE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::Graphics::Gdi::{
    EnumDisplayDevicesW, EnumDisplayMonitors, GetMonitorInfoW, DISPLAY_DEVICEW, HDC, HMONITOR,
    MONITORINFO, MONITORINFOEXW,
};

pub struct Display {
    /// Friendly name from `EnumDisplayDevices`, e.g. "JU24F160L".
    pub name: String,
    /// True when this is the laptop panel driven through the internal API.
    pub internal: bool,
    physical: Option<PHYSICAL_MONITOR>,
    min: u32,
    max: u32,
}

impl Display {
    pub fn supports_brightness(&self) -> bool {
        self.internal || (self.physical.is_some() && self.max > self.min)
    }

    fn handle(&self) -> Option<windows::Win32::Foundation::HANDLE> {
        self.physical.as_ref().map(|p| p.hPhysicalMonitor)
    }

    pub fn percent(&self) -> Option<u32> {
        if self.internal {
            return internal_brightness().and_then(|b| b.percent());
        }
        let handle = self.handle()?;
        if self.max <= self.min {
            return None;
        }
        let (mut lo, mut cur, mut hi) = (0u32, 0u32, 0u32);
        let ok = unsafe { GetMonitorBrightness(handle, &mut lo, &mut cur, &mut hi) } != 0;
        if !ok || hi <= lo {
            return None;
        }
        Some((cur.saturating_sub(lo)) * 100 / (hi - lo))
    }

    pub fn set_percent(&self, pct: u32) -> bool {
        if self.internal {
            return internal_brightness().map(|b| b.set_percent(pct)).unwrap_or(false);
        }
        let Some(handle) = self.handle() else {
            return false;
        };
        if self.max <= self.min {
            return false;
        }
        let pct = pct.min(100);
        let value = self.min + (self.max - self.min) * pct / 100;
        unsafe { SetMonitorBrightness(handle, value) != 0 }
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        if let Some(physical) = self.physical.take() {
            unsafe {
                let _ = DestroyPhysicalMonitors(std::slice::from_ref(&physical));
            }
        }
    }
}

unsafe extern "system" fn collect_proc(
    monitor: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    data: LPARAM,
) -> BOOL {
    let list = &mut *(data.0 as *mut Vec<HMONITOR>);
    list.push(monitor);
    TRUE
}

/// `\\.\DISPLAY1` -> the monitor's model string, falling back to the adapter.
unsafe fn friendly_name(monitor: HMONITOR) -> String {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    let ok = unsafe {
        GetMonitorInfoW(
            monitor,
            &mut info as *mut MONITORINFOEXW as *mut MONITORINFO,
        )
    }
    .as_bool();

    if ok {
        let mut device = DISPLAY_DEVICEW::default();
        device.cb = std::mem::size_of::<DISPLAY_DEVICEW>() as u32;
        // EDD_GET_DEVICE_INTERFACE_NAME fills DeviceID with an interface path
        // containing the EDID model code; DeviceString alone is usually just
        // "Generic PnP Monitor" for every screen.
        const EDD_GET_DEVICE_INTERFACE_NAME: u32 = 0x0000_0001;
        let found = unsafe {
            EnumDisplayDevicesW(
                windows::core::PCWSTR(info.szDevice.as_ptr()),
                0,
                &mut device,
                EDD_GET_DEVICE_INTERFACE_NAME,
            )
        }
        .as_bool();
        if found {
            let end = device
                .DeviceString
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(device.DeviceString.len());
            let name = String::from_utf16_lossy(&device.DeviceString[..end]);
            let generic = name.trim().is_empty() || name.contains("Generic");
            if !generic {
                return name.trim().to_string();
            }
            // \?\DISPLAY#DELA1E8#5&...#{interface} -> DELA1E8
            let id_end = device
                .DeviceID
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(device.DeviceID.len());
            let device_id = String::from_utf16_lossy(&device.DeviceID[..id_end]);
            let model = device_id
                .split('#')
                .nth(1)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            if let Some(model) = model {
                return model;
            }
        }
        // Fall back to the GDI device name (always present).
        let end = info
            .szDevice
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(info.szDevice.len());
        let name = String::from_utf16_lossy(&info.szDevice[..end]);
        if !name.trim().is_empty() {
            return name.trim().to_string();
        }
    }
    "显示器".to_string()
}

// ------------------------------------------------------- internal panel ----

/// `CTL_CODE(FILE_DEVICE_VIDEO, ...)` from ntddvdeo.h — the interface Windows
/// Mobility Center uses for laptop panels, which never answer DDC/CI.
const IOCTL_VIDEO_QUERY_SUPPORTED_BRIGHTNESS: u32 = 0x0023_0494;
const IOCTL_VIDEO_QUERY_DISPLAY_BRIGHTNESS: u32 = 0x0023_0498;
const IOCTL_VIDEO_SET_DISPLAY_BRIGHTNESS: u32 = 0x0023_049C;
const MAX_LEVELS: usize = 256;

static INTERNAL: std::sync::OnceLock<Option<InternalBrightness>> = std::sync::OnceLock::new();

pub struct InternalBrightness {
    handle: HANDLE,
}

unsafe impl Send for InternalBrightness {}
unsafe impl Sync for InternalBrightness {}

impl InternalBrightness {
    fn open() -> Option<Self> {
        let handle = unsafe {
            CreateFileW(
                windows::core::w!("\\\\.\\LCD"),
                (GENERIC_READ | GENERIC_WRITE).0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        }
        .ok()?;
        if handle == INVALID_HANDLE_VALUE || handle.is_invalid() {
            return None;
        }
        let this = Self { handle };
        // Only hand it out when the driver really reports levels.
        this.max_level()?;
        Some(this)
    }

    fn ioctl(&self, code: u32, input: Option<&[u8]>, out: Option<&mut [u8]>) -> Option<u32> {
        let mut returned = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                self.handle,
                code,
                input.map(|b| b.as_ptr() as *const core::ffi::c_void),
                input.map(|b| b.len() as u32).unwrap_or(0),
                out.as_ref().map(|b| b.as_ptr() as *mut core::ffi::c_void),
                out.as_ref().map(|b| b.len() as u32).unwrap_or(0),
                Some(&mut returned),
                None,
            )
        };
        ok.is_ok().then_some(returned)
    }

    fn supported_levels(&self) -> Option<u32> {
        let mut levels = [0u8; MAX_LEVELS];
        let returned = self.ioctl(
            IOCTL_VIDEO_QUERY_SUPPORTED_BRIGHTNESS,
            None,
            Some(&mut levels),
        )?;
        (returned > 0).then_some(returned)
    }

    fn max_level(&self) -> Option<u32> {
        self.supported_levels().map(|n| n.saturating_sub(1))
    }

    pub fn percent(&self) -> Option<u32> {
        let max = self.max_level()?;
        if max == 0 {
            return None;
        }
        let mut out = [0u8; 3]; // DISPLAY_BRIGHTNESS { policy, ac, dc }
        self.ioctl(
            IOCTL_VIDEO_QUERY_DISPLAY_BRIGHTNESS,
            None,
            Some(&mut out),
        )?;
        // policy 2 = DC; otherwise AC.
        let mut current = if out[0] == 2 { out[2] } else { out[1] };
        if current == 0 {
            current = if out[1] != 0 { out[1] } else { out[2] };
        }
        Some((current as u32).min(max) * 100 / max)
    }

    pub fn set_percent(&self, pct: u32) -> bool {
        let Some(max) = self.max_level() else {
            return false;
        };
        if max == 0 {
            return false;
        }
        let value = ((pct.min(100) * max + 50) / 100).min(max) as u8;
        let input = [2u8, value, value]; // policy 2: apply to both AC and DC
        self.ioctl(IOCTL_VIDEO_SET_DISPLAY_BRIGHTNESS, Some(&input), None)
            .is_some()
    }
}

impl Drop for InternalBrightness {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

/// Lazily opened once; `None` when the machine has no internal panel API.
fn internal_brightness() -> Option<&'static InternalBrightness> {
    INTERNAL.get_or_init(InternalBrightness::open).as_ref()
}
pub fn enumerate() -> Vec<Display> {
    let mut handles: Vec<HMONITOR> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(collect_proc),
            LPARAM(&mut handles as *mut Vec<HMONITOR> as isize),
        );
    }

    let mut out = Vec::new();
    let mut internal_assigned = false;
    for monitor in handles {
        let name = unsafe { friendly_name(monitor) };

        // Take the first physical monitor that actually answers DDC/CI; keep
        // the display even when none does.
        let mut count = 0u32;
        let mut chosen: Option<(PHYSICAL_MONITOR, u32, u32)> = None;
        if unsafe { GetNumberOfPhysicalMonitorsFromHMONITOR(monitor, &mut count) }.is_ok()
            && count > 0
        {
            let mut array: Vec<PHYSICAL_MONITOR> =
                std::iter::repeat_with(PHYSICAL_MONITOR::default)
                    .take(count as usize)
                    .collect();
            if unsafe { GetPhysicalMonitorsFromHMONITOR(monitor, &mut array) }.is_ok() {
                for physical in array {
                    let (mut min, mut cur, mut max) = (0u32, 0u32, 0u32);
                    let ok = unsafe {
                        GetMonitorBrightness(physical.hPhysicalMonitor, &mut min, &mut cur, &mut max)
                    } != 0;
                    if ok && max > min && chosen.is_none() {
                        chosen = Some((physical, min, max));
                    } else {
                        unsafe {
                            let _ = DestroyPhysicalMonitors(std::slice::from_ref(&physical));
                        }
                    }
                }
            }
        }

        let (physical, min, max) = match chosen {
            Some((p, lo, hi)) => (Some(p), lo, hi),
            None => (None, 0, 0),
        };
        // A panel that does not answer DDC/CI is usually the built-in one; hook
        // it up to the internal brightness API (only once).
        let internal = physical.is_none() && !internal_assigned && internal_brightness().is_some();
        if internal {
            internal_assigned = true;
        }
        out.push(Display {
            name,
            internal,
            physical,
            min,
            max,
        });
    }

    // Disambiguate identical model names so the user can tell them apart.
    let mut seen: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    for display in out.iter_mut() {
        let count = seen.entry(display.name.clone()).or_insert(0);
        *count += 1;
        if *count > 1 {
            display.name = format!("{} ({})", display.name, count);
        }
    }
    out
}
