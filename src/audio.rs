//! Audio output switching.
//!
//! Enumeration goes through WASAPI; actually changing the default device needs
//! the undocumented `IPolicyConfig` object that the Sound control panel uses.
//! Friendly names are read from the MMDevices registry instead of a property
//! store, which keeps the COM surface here to just two interfaces.

use windows::core::{GUID, PCWSTR};
use windows::Win32::Foundation::WIN32_ERROR;
use windows::Win32::Media::Audio::{
    eConsole, eRender, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};

const FRIENDLY_NAME_KEY: &str = "{a45c254e-df1c-4efd-8020-67d146a850e0},2";
/// The adapter/driver name Windows shows in parentheses, e.g. "Realtek(R) Audio".
const INTERFACE_NAME_KEY: &str = "{b3f8fa53-0004-438e-9003-51a46e139bfc},6";
/// Physical device name Windows puts in front of the adapter, e.g. "HECATE G1200"
/// for a USB speaker whose audio adapter is the Intel Smart Sound stack.
const DEVICE_NAME_KEY: &str = "{b3f8fa53-0004-438e-9003-51a46e139bfc},26";

pub struct AudioDevice {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

fn wide(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    unsafe {
        while *p.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
    }
}

/// `{0.0.1.00000000}.{d3c0...}` or `SWD\MMDEVAPI\...` -> `{d3c0...}`
fn endpoint_guid(id: &str) -> Option<&str> {
    let start = id.rfind('{')?;
    let end = id.rfind('}')?;
    if end > start {
        Some(&id[start..=end])
    } else {
        None
    }
}

fn registry_string(key: &[u16], value: &str) -> Option<String> {
    let name_w: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    let mut buffer = [0u16; 512];
    let mut size = (buffer.len() * 2) as u32;
    let status: WIN32_ERROR = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(key.as_ptr()),
            PCWSTR(name_w.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr() as *mut core::ffi::c_void),
            Some(&mut size),
        )
    };
    if status.0 != 0 {
        return None;
    }
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    let text = String::from_utf16_lossy(&buffer[..len]);
    (!text.trim().is_empty()).then(|| text.trim().to_string())
}

/// Windows formats endpoints as "Endpoint (Adapter)"; mirror that so the list
/// reads the same as Settings.
fn registry_name(guid: &str) -> Option<String> {
    let key = format!(
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render\{guid}\Properties"
    );
    let key_w: Vec<u16> = key.encode_utf16().chain(std::iter::once(0)).collect();
    let endpoint = registry_string(&key_w, FRIENDLY_NAME_KEY);
    let adapter = registry_string(&key_w, DEVICE_NAME_KEY)
        .or_else(|| registry_string(&key_w, INTERFACE_NAME_KEY));
    match (endpoint, adapter) {
        (Some(endpoint), Some(adapter)) => {
            if endpoint.contains(&adapter) || adapter.is_empty() {
                Some(endpoint)
            } else {
                Some(format!("{endpoint} ({adapter})"))
            }
        }
        (Some(endpoint), None) => Some(endpoint),
        (None, Some(adapter)) => Some(adapter),
        (None, None) => None,
    }
}

fn default_id() -> Option<String> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let device: IMMDevice = enumerator.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
        let raw = device.GetId().ok()?;
        let id = wide(raw.0);
        CoTaskMemFree(Some(raw.0 as *const core::ffi::c_void));
        Some(id)
    }
}

pub fn enumerate() -> Vec<AudioDevice> {
    let current = default_id();
    let mut out = Vec::new();
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            match CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) {
                Ok(e) => e,
                Err(_) => return out,
            };
        let Ok(collection) = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) else {
            return out;
        };
        let count = collection.GetCount().unwrap_or(0);
        for i in 0..count {
            let Ok(device) = collection.Item(i) else {
                continue;
            };
            let raw = match device.GetId() {
                Ok(id) => id,
                Err(_) => continue,
            };
            let id = wide(raw.0);
            CoTaskMemFree(Some(raw.0 as *const core::ffi::c_void));
            let name = endpoint_guid(&id)
                .and_then(registry_name)
                .unwrap_or_else(|| "未知音频设备".to_string());
            out.push(AudioDevice {
                is_default: current.as_deref() == Some(id.as_str()),
                id,
                name,
            });
        }
    }
    // Deterministic order that never depends on which device is selected:
    // name only, case-insensitively. Switching the default output must not
    // reshuffle the list under the pointer.
    out.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.name.cmp(&b.name))
    });
    let mut seen: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    for device in out.iter_mut() {
        let count = seen.entry(device.name.clone()).or_insert(0);
        *count += 1;
        if *count > 1 {
            device.name = format!("{} ({})", device.name, count);
        }
    }
    out
}

// ------------------------------------------------------- IPolicyConfig COM ---

#[repr(C)]
pub struct PolicyConfigVtbl {
    query_interface:
        unsafe extern "system" fn(*mut core::ffi::c_void, *const GUID, *mut *mut core::ffi::c_void) -> i32,
    add_ref: unsafe extern "system" fn(*mut core::ffi::c_void) -> u32,
    release: unsafe extern "system" fn(*mut core::ffi::c_void) -> u32,
    /// GetMixFormat … SetEndpointVisibility: skipped, never called.
    _before: [unsafe extern "system" fn(*mut core::ffi::c_void) -> i32; 10],
    set_default_endpoint:
        unsafe extern "system" fn(*mut core::ffi::c_void, *const u16, i32) -> i32,
}

const CLSID_POLICY_CONFIG: GUID = GUID {
    data1: 0x870af99c,
    data2: 0x171d,
    data3: 0x4f9e,
    data4: [0xaf, 0x0d, 0xe6, 0x3d, 0xf4, 0x0c, 0x2b, 0xc9],
};
const IID_POLICY_CONFIG: GUID = GUID {
    data1: 0xf8679f50,
    data2: 0x850a,
    data3: 0x41cf,
    data4: [0x9c, 0x72, 0x43, 0x0f, 0x29, 0x02, 0x90, 0xc8],
};

/// Minimal typed view of the undocumented interface. Declaring it as a real
/// COM interface (instead of poking at the IUnknown vtable) makes windows-rs
/// perform the QueryInterface and hand back the correct vtable pointer.
#[repr(transparent)]
#[derive(Clone)]
pub struct PolicyConfig(pub windows::core::IUnknown);

unsafe impl windows::core::Interface for PolicyConfig {
    type Vtable = PolicyConfigVtbl;
    const IID: GUID = IID_POLICY_CONFIG;
}

pub fn set_default(device_id: &str) -> Result<(), String> {
    unsafe {
        let config: PolicyConfig = CoCreateInstance(&CLSID_POLICY_CONFIG, None, CLSCTX_ALL)
            .map_err(|e| format!("PolicyConfig 创建失败: {e}"))?;
        let vtbl = windows::core::Interface::vtable(&config);
        let raw = windows::core::Interface::as_raw(&config);

        let mut id: Vec<u16> = device_id.encode_utf16().collect();
        id.push(0);
        // Console, multimedia and communications each keep their own default.
        for role in [0, 1, 2] {
            let hr = (vtbl.set_default_endpoint)(raw, id.as_ptr(), role);
            if hr < 0 {
                return Err(format!("SetDefaultEndpoint(role={role}) hr=0x{hr:08x}"));
            }
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_guid_extracts_last_braces() {
        let id = r"{0.0.1.00000000}.{d3c0d5a0-1111-2222-3333-444455556666}";
        assert_eq!(
            endpoint_guid(id),
            Some("{d3c0d5a0-1111-2222-3333-444455556666}")
        );
        assert_eq!(endpoint_guid("no-braces"), None);
    }
}