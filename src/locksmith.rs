//! "What is using this file?" — the toolbox page.
//!
//! Two independent, hang-free detectors feed the list:
//!  * Restart Manager reports processes holding open files (works for files and
//!    for every file inside a folder);
//!  * a PEB current-directory scan catches processes whose working directory is
//!    the folder itself — the classic "closed the app but the folder is still in
//!    use" case, which Restart Manager cannot see.
//!
//! Handle-table enumeration via `NtQueryObject` was deliberately avoided: on this
//! machine a single OneDrive handle blocks it forever.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, TerminateProcess, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, PROCESS_VM_READ,
};

const PROCESS_BASIC_INFORMATION_CLASS: u32 = 0;

extern "system" {
    fn NtQueryInformationProcess(
        process: HANDLE,
        class: u32,
        buffer: *mut core::ffi::c_void,
        length: u32,
        returned: *mut u32,
    ) -> i32;
    fn ReadProcessMemory(
        process: HANDLE,
        base: *const core::ffi::c_void,
        buffer: *mut core::ffi::c_void,
        size: usize,
        read: *mut usize,
    ) -> i32;
    fn CreateProcessW(
        application: *const u16,
        command_line: *mut u16,
        process_attributes: *const core::ffi::c_void,
        thread_attributes: *const core::ffi::c_void,
        inherit_handles: i32,
        creation_flags: u32,
        environment: *const core::ffi::c_void,
        current_directory: *const u16,
        startup_info: *mut core::ffi::c_void,
        process_information: *mut core::ffi::c_void,
    ) -> i32;
}

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *mut u16,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct HandlePath {
    pub path: String,
    pub kind: String,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Holder {
    pub pid: u32,
    pub name: String,
    pub exe: String,
    pub command_line: String,
    pub handles: Vec<HandlePath>,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Scan {
    pub holders: Vec<Holder>,
    pub denied: usize,
    pub error: String,
}

fn normalize(text: &str) -> String {
    let mut value = text.replace('/', "\\");
    while value.ends_with('\\') && value.len() > 3 {
        value.pop();
    }
    value.to_lowercase()
}

fn strip_extended(text: &str) -> String {
    text.strip_prefix(r"\\?\").unwrap_or(text).to_string()
}

fn path_matches(candidate: &str, target: &str, target_is_dir: bool) -> bool {
    let candidate = normalize(candidate);
    let target = normalize(target);
    if candidate == target {
        return true;
    }
    target_is_dir
        && candidate.len() > target.len()
        && candidate.starts_with(&target)
        && candidate.as_bytes().get(target.len()) == Some(&b'\\')
}

fn read_wide(process: HANDLE, address: usize, size: usize) -> Option<Vec<u16>> {
    let mut buffer = vec![0u8; size];
    let mut read = 0usize;
    let ok = unsafe {
        ReadProcessMemory(
            process,
            address as *const core::ffi::c_void,
            buffer.as_mut_ptr() as *mut core::ffi::c_void,
            size,
            &mut read,
        )
    };
    if ok == 0 || read < size {
        return None;
    }
    Some(unsafe { std::slice::from_raw_parts(buffer.as_ptr() as *const u16, size / 2) }.to_vec())
}

fn read_pointer(process: HANDLE, address: usize) -> Option<usize> {
    let words = read_wide(process, address, 8)?;
    let mut bytes = [0u8; 8];
    for index in 0..4 {
        bytes[index * 2] = words[index] as u8;
        bytes[index * 2 + 1] = (words[index] >> 8) as u8;
    }
    Some(u64::from_ne_bytes(bytes) as usize)
}

fn read_unicode(process: HANDLE, address: usize) -> Option<String> {
    let header = read_wide(process, address, 16)?;
    let length = header[0] as usize;
    if length == 0 || length > 32_768 {
        return None;
    }
    let mut bytes = [0u8; 8];
    for index in 0..4 {
        bytes[index * 2] = header[4 + index] as u8;
        bytes[index * 2 + 1] = (header[4 + index] >> 8) as u8;
    }
    let buffer = u64::from_ne_bytes(bytes) as usize;
    if buffer == 0 {
        return None;
    }
    let chars = read_wide(process, buffer, length)?;
    Some(String::from_utf16_lossy(&chars))
}

/// Current directory of a process, read from its PEB (x64).
fn current_directory(process: HANDLE) -> Option<String> {
    #[repr(C)]
    struct ProcessBasicInformation {
        exit_status: i32,
        peb_base_information: usize,
        affinity_mask: usize,
        base_priority: i32,
        unique_process_id: usize,
        inherited_from_unique_process_id: usize,
    }
    let mut info = ProcessBasicInformation {
        exit_status: 0,
        peb_base_information: 0,
        affinity_mask: 0,
        base_priority: 0,
        unique_process_id: 0,
        inherited_from_unique_process_id: 0,
    };
    let mut returned = 0u32;
    let status = unsafe {
        NtQueryInformationProcess(
            process,
            PROCESS_BASIC_INFORMATION_CLASS,
            &mut info as *mut _ as *mut core::ffi::c_void,
            std::mem::size_of::<ProcessBasicInformation>() as u32,
            &mut returned,
        )
    };
    if status < 0 || info.peb_base_information == 0 {
        return None;
    }
    let params = read_pointer(process, info.peb_base_information + 0x20)?;
    if params == 0 {
        return None;
    }
    // RTL_USER_PROCESS_PARAMETERS.CurrentDirectory is a CURDIR at 0x38 whose
    // first member is the DOS path UNICODE_STRING.
    read_unicode(process, params + 0x38)
}

fn command_line(process: HANDLE) -> Option<String> {
    #[repr(C)]
    struct ProcessBasicInformation {
        exit_status: i32,
        peb_base_information: usize,
        affinity_mask: usize,
        base_priority: i32,
        unique_process_id: usize,
        inherited_from_unique_process_id: usize,
    }
    let mut info = ProcessBasicInformation {
        exit_status: 0,
        peb_base_information: 0,
        affinity_mask: 0,
        base_priority: 0,
        unique_process_id: 0,
        inherited_from_unique_process_id: 0,
    };
    let mut returned = 0u32;
    let status = unsafe {
        NtQueryInformationProcess(
            process,
            PROCESS_BASIC_INFORMATION_CLASS,
            &mut info as *mut _ as *mut core::ffi::c_void,
            std::mem::size_of::<ProcessBasicInformation>() as u32,
            &mut returned,
        )
    };
    if status < 0 || info.peb_base_information == 0 {
        return None;
    }
    let params = read_pointer(process, info.peb_base_information + 0x20)?;
    if params == 0 {
        return None;
    }
    // RTL_USER_PROCESS_PARAMETERS.CommandLine is a UNICODE_STRING at 0x70.
    read_unicode(process, params + 0x70)
}

fn process_details(pid: u32) -> Option<(String, String, String)> {
    let process = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ,
            false,
            pid,
        )
    }
    .ok()?;
    let mut buffer = [0u16; 1024];
    let mut length = buffer.len() as u32;
    let queried = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buffer.as_mut_ptr()),
            &mut length,
        )
    };
    let (name, exe) = if queried.is_ok() {
        let full = String::from_utf16_lossy(&buffer[..length as usize]);
        let name = full.rsplit('\\').next().unwrap_or(&full).trim_end_matches(".exe").to_string();
        (name, full)
    } else {
        (String::from("未知进程"), String::new())
    };
    let cmdline = command_line(process).unwrap_or_else(|| exe.clone());
    unsafe { let _ = CloseHandle(process); }
    Some((name, exe, cmdline))
}

/// Processes whose working directory is `target` (or inside it).
fn working_directory_holders(target: &str, target_is_dir: bool, scan: &mut Scan) -> Vec<(u32, String)> {
    let mut result = Vec::new();
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    let Ok(snapshot) = snapshot else {
        scan.error = "无法枚举进程".into();
        return result;
    };
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut more = unsafe { Process32FirstW(snapshot, &mut entry) }.is_ok();
    while more {
        let pid = entry.th32ProcessID;
        more = unsafe { Process32NextW(snapshot, &mut entry) }.is_ok();
        if pid == 0 {
            continue;
        }
        let Some(process) = (unsafe {
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, false, pid)
        })
        .ok() else {
            continue;
        };
        if let Some(directory) = current_directory(process) {
            let candidate = strip_extended(&directory);
            if path_matches(&candidate, target, target_is_dir) {
                result.push((pid, candidate));
            }
        }
        unsafe { let _ = CloseHandle(process); }
    }
    unsafe { let _ = CloseHandle(snapshot); }
    result
}

// ---------------------------------------------------------------------------
// Restart Manager
// ---------------------------------------------------------------------------

#[repr(C)]
struct RmUniqueProcess {
    process_id: u32,
    process_start_time: windows::Win32::Foundation::FILETIME,
}

#[repr(C)]
struct RmProcessInfo {
    process: RmUniqueProcess,
    app_name: [u16; 256],
    service_name: [u16; 64],
    application_type: u32,
    app_status: u32,
    session_id: u32,
    restartable: windows::Win32::Foundation::BOOL,
}

#[link(name = "rstrtmgr")]
extern "system" {
    fn RmStartSession(session: *mut u32, flags: u32, key: *mut u16) -> u32;
    fn RmRegisterResources(
        session: u32,
        files: u32,
        file_names: *const *const u16,
        applications: u32,
        app_names: *const *const u16,
        services: u32,
        service_names: *const *const u16,
    ) -> u32;
    fn RmGetList(
        session: u32,
        needed: *mut u32,
        count: *mut u32,
        infos: *mut RmProcessInfo,
        reboot_reasons: *mut u32,
    ) -> u32;
    fn RmEndSession(session: u32) -> u32;
}

fn restart_manager_holders(paths: &[PathBuf]) -> Vec<u32> {
    if paths.is_empty() {
        return Vec::new();
    }
    let mut session = 0u32;
    // RmStartSession *writes* the generated session key here: a 32-digit
    // hexadecimal string plus a terminator (CCH_RM_SESSION_KEY + 1). A smaller
    // buffer is overflowed by the call and corrupts the process heap.
    let mut key: Vec<u16> = vec![0; 33];
    if unsafe { RmStartSession(&mut session, 0, key.as_mut_ptr()) } != 0 {
        return Vec::new();
    }
    let wide: Vec<Vec<u16>> = paths
        .iter()
        .map(|path| path.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect())
        .collect();
    let pointers: Vec<*const u16> = wide.iter().map(|value| value.as_ptr()).collect();
    let registered = unsafe {
        RmRegisterResources(
            session,
            pointers.len() as u32,
            pointers.as_ptr(),
            0,
            std::ptr::null(),
            0,
            std::ptr::null(),
        )
    };
    let mut pids = Vec::new();
    if registered == 0 {
        let mut needed = 0u32;
        let mut count = 0u32;
        let mut reasons = 0u32;
        let status = unsafe { RmGetList(session, &mut needed, &mut count, std::ptr::null_mut(), &mut reasons) };
        if status == 234 && needed > 0 {
            let mut infos: Vec<RmProcessInfo> = Vec::with_capacity(needed as usize);
            unsafe { infos.set_len(needed as usize) };
            count = needed;
            let status = unsafe {
                RmGetList(session, &mut needed, &mut count, infos.as_mut_ptr(), &mut reasons)
            };
            if status == 0 {
                for info in infos.iter().take(count as usize) {
                    pids.push(info.process.process_id);
                }
            }
        }
    }
    unsafe { RmEndSession(session); }
    pids
}

fn collect_target_files(target: &Path, is_dir: bool) -> Vec<PathBuf> {
    if !is_dir {
        return vec![target.to_path_buf()];
    }
    let mut files = Vec::new();
    let limited = 20_000usize;
    let mut stack = vec![target.to_path_buf()];
    while let Some(directory) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else { continue };
        for entry in entries.flatten() {
            if files.len() >= limited {
                break;
            }
            let path = entry.path();
            let Ok(metadata) = entry.metadata() else { continue };
            if metadata.is_dir() {
                stack.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files
}

/// Find every process holding `target` (or something inside it when it is a folder).
pub fn find_holders(target: &Path) -> Scan {
    let mut scan = Scan::default();
    let canonical = match std::fs::canonicalize(target) {
        Ok(path) => path,
        Err(error) => {
            scan.error = format!("无法访问该路径: {error}");
            return scan;
        }
    };
    let is_dir = canonical.is_dir();
    let target_text = strip_extended(&canonical.to_string_lossy());

    let mut entries: BTreeMap<u32, Vec<HandlePath>> = BTreeMap::new();
    for (pid, directory) in working_directory_holders(&target_text, is_dir, &mut scan) {
        entries.entry(pid).or_default().push(HandlePath {
            path: directory,
            kind: "工作目录".into(),
        });
    }
    let files = collect_target_files(&canonical, is_dir);
    for pid in restart_manager_holders(&files) {
        entries.entry(pid).or_default().push(HandlePath {
            path: target_text.clone(),
            kind: "打开的路径".into(),
        });
    }

    for (pid, handles) in entries {
        if pid == unsafe { GetCurrentProcessId() } {
            continue;
        }
        let Some((name, exe, command_line)) = process_details(pid) else {
            scan.denied += 1;
            continue;
        };
        let mut handles = handles;
        handles.sort_by(|a, b| a.path.cmp(&b.path));
        handles.dedup_by(|a, b| a.path.eq_ignore_ascii_case(&b.path) && a.kind == b.kind);
        scan.holders.push(Holder {
            pid,
            name,
            exe,
            command_line,
            handles,
        });
    }
    scan.holders.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    scan
}

/// End the process that holds the path.
pub fn end_process(pid: u32) -> Result<(), String> {
    if pid == unsafe { GetCurrentProcessId() } {
        return Err("不能结束 Lumina 自己".into());
    }
    let process = unsafe { OpenProcess(PROCESS_TERMINATE, false, pid) }
        .map_err(|error| format!("打开进程失败: {error}"))?;
    let result = unsafe { TerminateProcess(process, 1) };
    unsafe { let _ = CloseHandle(process); }
    result.map_err(|error| format!("结束进程失败: {error}"))
}

/// Relaunch the process with its original command line after it was ended.
pub fn restart_process(exe: &str, command_line: &str) -> Result<(), String> {
    if exe.is_empty() {
        return Err("没有可重启的可执行文件".into());
    }
    let mut application: Vec<u16> = exe.encode_utf16().chain(std::iter::once(0)).collect();
    let line = if command_line.trim().is_empty() { exe } else { command_line };
    let mut line_w: Vec<u16> = line.encode_utf16().chain(std::iter::once(0)).collect();
    let mut startup = [0u8; 104];
    unsafe { *(startup.as_mut_ptr() as *mut u32) = 104; }
    let mut info = [0u8; 24];
    let ok = unsafe {
        CreateProcessW(
            application.as_mut_ptr(),
            line_w.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            0,
            std::ptr::null(),
            std::ptr::null(),
            startup.as_mut_ptr() as *mut core::ffi::c_void,
            info.as_mut_ptr() as *mut core::ffi::c_void,
        )
    };
    if ok == 0 {
        return Err(format!("启动失败: {}", std::io::Error::last_os_error()));
    }
    let process = u64::from_ne_bytes(info[0..8].try_into().unwrap_or([0; 8]));
    let thread = u64::from_ne_bytes(info[8..16].try_into().unwrap_or([0; 8]));
    unsafe {
        if process != 0 {
            let _ = CloseHandle(HANDLE(process as *mut core::ffi::c_void));
        }
        if thread != 0 {
            let _ = CloseHandle(HANDLE(thread as *mut core::ffi::c_void));
        }
    }
    Ok(())
}
