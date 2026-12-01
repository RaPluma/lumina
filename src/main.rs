#![windows_subsystem = "windows"]

//! Lumina — a two-window tray utility.
//!
//! · flyout (left-click the tray icon) — per-monitor brightness, DDC/CI
//! · main window (tray menu) — theme schedule: colours or full .theme files
//!
//! Everything is drawn by hand on the DWM Mica backdrop through a
//! DirectComposition swap chain with premultiplied alpha.

mod audio;
mod config;
mod icon;
mod locksmith;
mod motion;
mod pump;
mod display;
mod render;
mod theme;
mod ui;

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::{Duration, Instant};

use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows::core::{HSTRING, Interface};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, SetLastError};
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Layer, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_LAYER_OPTIONS1_NONE,
    D2D1_LAYER_PARAMETERS1,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteTextFormat, DWRITE_TEXT_METRICS, DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, InvalidateRect, MonitorFromPoint, MonitorFromWindow, ScreenToClient,
    UpdateWindow, ValidateRect, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegGetValueW, RegSetKeyValueW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
    RRF_RT_REG_SZ,
};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, IShellItem, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS,
    SIGDN_FILESYSPATH,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
RegisterHotKey, ReleaseCapture, SetCapture, MOD_ALT, MOD_CONTROL,
    TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use config::{format_hhmm, parse_hhmm, ApplyMode, Config, ThemeMode};
use motion::{Motion, Tween, FLYOUT, FLYOUT_CLOSE, HOVER, MENU_TRAVEL_DIP, PRESS, SLIDE, SLIDER, SWITCH};
use render::Renderer;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap, ID2D1Bitmap1, ID2D1DeviceContext, ID2D1SolidColorBrush,
    D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_PROPERTIES1, D2D1_INTERPOLATION_MODE_LINEAR,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use ui::*;

const CLS_MAIN: &str = "LuminaMain";
const CLS_FLYOUT: &str = "LuminaFlyout";

/// Sidebar navigation pane, laid out like the PowerToys Settings app.
const NAV_W: f32 = 216.0;
const TITLE_H: f32 = 48.0;
const NAV_TOP: f32 = 80.0;
const NAV_ITEM_H: f32 = 40.0;
const NAV_INSET: f32 = 8.0;

/// Content pane: 24 DIP page padding around a PowerToys-style setting list.
const PAGE_PAD: f32 = 24.0;
const PAGE_TITLE_Y: f32 = 62.0;
const PAGE_DESC_Y: f32 = 88.0;
const ROWS_TOP: f32 = 140.0;
const SETTINGS_ROW_H: f32 = 64.0;

const FLYOUT_W: f32 = 392.0;
const FLYOUT_PAD: f32 = 14.0;
const FLYOUT_HEAD: f32 = 52.0;
const FLYOUT_ROW: f32 = 76.0;
const FLYOUT_FOOT: f32 = 44.0;
const AUDIO_HEAD: f32 = 28.0;
const AUDIO_ROW: f32 = 34.0;

const WM_TRAY_CLICK: u32 = WM_APP + 1;
const WM_TRAY_SETTINGS: u32 = WM_APP + 2;
const WM_FLYOUT_HIDE_COMMIT: u32 = WM_APP + 68;
const WM_TRAY_QUIT: u32 = WM_APP + 3;
const WM_TRAY_SWITCH: u32 = WM_APP + 4;
/// Tray menu: open the "who is using this file" page.
const WM_TRAY_LOCKSMITH: u32 = WM_APP + 6;
/// `COPYDATASTRUCT.dwData` discriminator for a locksmith path forwarded from a
/// second process (`lumina.exe --locksmith <path>` while another instance runs).
const COPYDATA_LOCKSMITH: usize = 1;

// File-locksmith page geometry, all in DIP.
const LOCK_PAD: f32 = 16.0;
const LOCK_ROW: f32 = 52.0;
const LOCK_HANDLE_ROW: f32 = 22.0;
const LOCK_BUTTON_H: f32 = 32.0;
/// DIP per wheel notch; roughly one 52 DIP row plus padding.
const LOCK_WHEEL_STEP: f32 = 56.0;

const TIMER_ID: usize = 1;
/// Same slot Pulse uses (`app_messages.h`): one display frame of motion.
/// One-shot timer that hides the flyout after it loses focus.
const HIDE_TIMER_ID: usize = 2;
const WM_FRAME_PUMP: u32 = WM_APP + 67;
const TIMER_MS: u32 = 30_000;
const HOTKEY_ID: i32 = 1;

static MAIN_HWND: AtomicIsize = AtomicIsize::new(0);
static FLYOUT_HWND: AtomicIsize = AtomicIsize::new(0);
static KEEP_FLYOUT: AtomicIsize = AtomicIsize::new(0);

/// A `WM_COPYDATA` locksmith path that arrived before `App` existed (the window
/// is created a moment before the app state is installed).
static PENDING_LOCK_PATH: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Mirrors `COPYDATASTRUCT`; the windows crate only exposes it with the
/// `Win32_System_DataExchange` feature, and one struct is not worth a feature.
#[repr(C)]
struct CopyData {
    dw_data: usize,
    cb_data: u32,
    lp_data: *mut core::ffi::c_void,
}


// --------------------------------------------------------------- background --

/// DDC/CI writes take tens of milliseconds; they must never run on the UI
/// thread. One worker owns the handles and collapses bursts to the newest value.
struct SendMon(display::Display);
unsafe impl Send for SendMon {}

enum BrightCmd {
    Set(usize, u32),
    All(u32),
    /// Force the pending value out without waiting for the next tick.
    Flush,
}

struct BrightWorker {
    tx: std::sync::mpsc::Sender<BrightCmd>,
    _join: std::thread::JoinHandle<()>,
}

impl BrightWorker {
    fn spawn(
        monitors: Vec<display::Display>,
        dry_run: bool,
        debounce_ms: u32,
        debounce_internal_ms: u32,
    ) -> Self {
        let (tx, rx) = std::sync::mpsc::channel::<BrightCmd>();
        let monitors: Vec<SendMon> = monitors.into_iter().map(SendMon).collect();
        let ddc_pace = std::time::Duration::from_millis(debounce_ms.clamp(0, 500) as u64);
        let internal_pace =
            std::time::Duration::from_millis(debounce_internal_ms.clamp(0, 500) as u64);
        let join = std::thread::spawn(move || {
            let count = monitors.len();
            // Internal panels skip the DDC/I2C round trip and can follow faster.
            let paces: Vec<std::time::Duration> = monitors
                .iter()
                .map(|m| if m.0.internal { internal_pace } else { ddc_pace })
                .collect();
            let mut pending: Vec<Option<u32>> = vec![None; count];
            let mut applied: Vec<Option<u32>> = vec![None; count];
            let mut last_write: Vec<std::time::Instant> = vec![
                std::time::Instant::now() - std::time::Duration::from_secs(10);
                count
            ];
            let mut ask_flush = false;

            let mut absorb = |cmd: BrightCmd, pending: &mut Vec<Option<u32>>, ask_flush: &mut bool| {
                match cmd {
                    BrightCmd::Set(i, v) => {
                        if let Some(slot) = pending.get_mut(i) {
                            *slot = Some(v);
                        }
                    }
                    BrightCmd::All(v) => {
                        for slot in pending.iter_mut() {
                            *slot = Some(v);
                        }
                    }
                    BrightCmd::Flush => *ask_flush = true,
                }
            };

            loop {
                // Wake up when the earliest pending write becomes due.
                let waiting = pending.iter().any(|p| p.is_some());
                let wait = if waiting {
                    let mut soonest = std::time::Duration::from_millis(20);
                    for i in 0..count {
                        if pending[i].is_some() {
                            let due_in = paces[i].saturating_sub(last_write[i].elapsed());
                            if due_in < soonest {
                                soonest = due_in;
                            }
                        }
                    }
                    soonest.max(std::time::Duration::from_millis(2))
                } else {
                    std::time::Duration::from_millis(250)
                };
                match rx.recv_timeout(wait) {
                    Ok(cmd) => {
                        absorb(cmd, &mut pending, &mut ask_flush);
                        while let Ok(more) = rx.try_recv() {
                            absorb(more, &mut pending, &mut ask_flush);
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }

                for i in 0..count {
                    let Some(value) = pending[i] else { continue };
                    if !ask_flush && last_write[i].elapsed() < paces[i] {
                        continue;
                    }
                    pending[i] = None;
                    if applied[i] == Some(value) {
                        continue;
                    }
                    log(&format!(
                        "ddc: #{i} -> {value}%{}",
                        if dry_run { " (dry-run)" } else { "" }
                    ));
                    if !dry_run {
                        if let Some(m) = monitors.get(i) {
                            let _ = m.0.set_percent(value);
                        }
                    }
                    applied[i] = Some(value);
                    last_write[i] = std::time::Instant::now();
                }
                ask_flush = false;
            }
        });
        Self { tx, _join: join }
    }

    fn set(&self, index: usize, pct: u32) {
        let _ = self.tx.send(BrightCmd::Set(index, pct));
    }

    fn flush(&self) {
        let _ = self.tx.send(BrightCmd::Flush);
    }

    fn all(&self, pct: u32) {
        let _ = self.tx.send(BrightCmd::All(pct));
    }
}

// ---------------------------------------------------------------------- app --

struct Win {
    hwnd: HWND,
    /// Created lazily: the flyout only allocates a GPU device while it is
    /// visible, and drops it again when hidden.
    renderer: Option<Renderer>,
    formats: Option<Formats>,
    brushes: Option<Brushes>,
    /// Procedural app icon, built once from the painting code in `icon.rs`.
    icon_bmp: Option<ID2D1Bitmap>,
    /// Client size in DIP, cached so layout works without a renderer.
    size: (f32, f32),
    dpi: f32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Target {
    None,
    ModeSeg(u8),
    ApplySeg(u8),
    SunriseMinus,
    SunrisePlus,
    SunsetMinus,
    SunsetPlus,
    SwitchNow,
    AutoStart,
    EnabledToggle,
    ShortcutEdit,
    ModeDrop,
    LocationBtn,
    LatMinus,
    LatPlus,
    LonMinus,
    LonPlus,
    OffSunriseMinus,
    OffSunrisePlus,
    OffSunsetMinus,
    OffSunsetPlus,
    /// Immediate light/dark flip from the flyout footer.
    FlyoutTheme,
    FlyoutReset,
    FlyoutSettings,
    Slider(usize),
    Audio(usize),
    CloseBtn,
    MinBtn,
    MaxBtn,
    // ---- file-locksmith page ----
    LockChooseFile,
    LockChooseFolder,
    LockRefresh,
    LockEndTask(usize),
    LockRestart(usize),
    LockRow(usize),
    // ---- settings sidebar ----
    NavGeneral,
    NavSchedule,
    NavApply,
    NavLocksmith,
    NavAbout,
    // ---- about page links ----
    AboutRepo,
    AboutFolder,

}

struct App {
    main: Win,
    flyout: Win,
    cfg: Config,
    status: String,
    toast: Option<(String, Instant)>,
    hover: Target,
    /// Hit-test code of the caption button under the pointer (0 = none).
    caption_hover: u32,
    flyout_visible: bool,
    flyout_fading: bool,
    /// True while the dismiss animation is playing; the window is still
    /// visible and fades/ slides out before it is actually hidden.
    flyout_closing: bool,
    flyout_close_started: Option<Instant>,
    names: Vec<String>,
    vals: Vec<f32>,
    sup: Vec<bool>,
    devices: Vec<audio::AudioDevice>,
    dragging: Option<usize>,
    worker: Option<BrightWorker>,
    last_applied: Option<bool>,
    /// (start, end) minutes-of-day while a manual pick overrides the schedule.
    override_window: Option<(u32, u32)>,
    hover_prog: Vec<(Target, Tween)>,
    press_prog: Vec<(Target, Tween)>,
    maximized: bool,
    restore_rect: Option<(i32, i32, i32, i32)>,
    flyout_started: Option<Instant>,
    switch_tween: Tween,
    mode_slide: Tween,
    apply_slide: Tween,
    enabled_tween: Tween,
    editing_location: bool,
    /// True once displays/audio were enumerated; the flyout reuses this
    /// cache so opening it does not re-scan hardware every time.
    devices_loaded: bool,
    flyout_anim: f32,
    flyout_base: (i32, i32, i32, i32),
    light: bool,
    /// Page selected in the sidebar; the sidebar and its pages always exist, so
    /// the locksmith scan data is kept separately from navigation state.
    page: Page,
    /// `None` = no scan yet; the locksmith page data, whatever the last
    /// `find_holders` scan reported.
    locksmith: Option<locksmith::Scan>,
    lock_target: String,
    lock_expanded: Vec<bool>,
    lock_restart: Vec<bool>,
    lock_scroll: f32,
    lock_message: String,
    _tray: TrayIcon,
}

impl App {
    fn hover_amount(&self, target: Target) -> f32 {
        self.hover_prog
            .iter()
            .find(|(t, _)| *t == target)
            .map(|(_, tween)| tween.value())
            .unwrap_or(0.0)
    }

    /// Start a Pulse-style tween towards 0 or 1 for this target.
    fn animate_hover(&mut self, target: Target) {
        let current = self.hover_amount(target);
        let goal = if self.hover == target { 1.0 } else { 0.0 };
        match self.hover_prog.iter_mut().find(|(t, _)| *t == target) {
            Some((_, tween)) => *tween = Tween::new(current, goal, HOVER),
            None => self.hover_prog.push((target, Tween::new(0.0, goal, HOVER))),
        }


    }
    fn press_amount(&self, target: Target) -> f32 {
        self.press_prog
            .iter()
            .find(|(t, _)| *t == target)
            .map(|(_, tween)| tween.value())
            .unwrap_or(0.0)
    }

    /// Grow the thumb while the pointer holds the slider.
    fn animate_press(&mut self, target: Target, on: bool) {
        let current = self.press_amount(target);
        let goal = if on { 1.0 } else { 0.0 };
        match self.press_prog.iter_mut().find(|(t, _)| *t == target) {
            Some((_, tween)) => *tween = Tween::new(current, goal, PRESS),
            None => self.press_prog.push((target, Tween::new(current, goal, PRESS))),
        }
    }
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

pub(crate) fn log(msg: &str) {
    use std::io::Write;
    let path = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("lumina.log")));
    if let Some(path) = path {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{msg}");
        }
    }
}

/// Convenience alias so startup helpers can use `?` with any error type.
type BoxResult<T> = Result<T, Box<dyn std::error::Error>>;

/// True when `--flyout` was requested for this launch.
fn launch_wants_flyout() -> bool {
    std::env::args().any(|a| a == "--flyout")
}

/// Path requested with `--locksmith <path>` (an empty string when the flag is
/// present without a value, which opens the page with no selection).
fn launch_locksmith_path() -> Option<String> {
    let args: Vec<String> = std::env::args().collect();
    let index = args.iter().position(|a| a == "--locksmith")?;
    Some(args.get(index + 1).cloned().unwrap_or_default())
}

/// Hand `path` to the running instance as UTF-16 through `WM_COPYDATA`.
fn forward_locksmith_path(hwnd: HWND, path: &str) {
    let mut wide_path: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let mut data = CopyData {
        dw_data: COPYDATA_LOCKSMITH,
        cb_data: (wide_path.len() * 2) as u32,
        lp_data: wide_path.as_mut_ptr() as *mut core::ffi::c_void,
    };
    // WM_COPYDATA requires SendMessage (the data is only valid for the call).
    unsafe {
        let _ = SendMessageW(
            hwnd,
            WM_COPYDATA,
            Some(WPARAM(0)),
            Some(LPARAM(&mut data as *mut CopyData as isize)),
        );
    }
    log(&format!("forwarded locksmith path to the running instance: {path}"));
}

/// Bring the already-running window to the front and tell it to show itself.
/// Returns false when no instance window exists yet.
///
/// `lock_path` forwards a `--locksmith` request to that instance instead of
/// opening the settings page.
fn activate_existing_instance(lock_path: Option<&str>) -> bool {
    let class_w = wide(CLS_MAIN);
    let hwnd = match unsafe {
        FindWindowW(
            windows::core::PCWSTR(class_w.as_ptr()),
            windows::core::PCWSTR::null(),
        )
    } {
        Ok(hwnd) if !hwnd.0.is_null() => hwnd,
        _ => return false,
    };
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        } else {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        let _ = SetForegroundWindow(hwnd);
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(hwnd));
    }
    if let Some(path) = lock_path {
        forward_locksmith_path(hwnd, path);
        return true;
    }
    unsafe {
        // The second process holds the foreground right the shell granted it,
        // so it can raise the running window even though that window is idle.
        let message = if launch_wants_flyout() {
            WM_TRAY_CLICK
        } else {
            WM_TRAY_SETTINGS
        };
        let _ = PostMessageW(Some(hwnd), message, WPARAM(0), LPARAM(0));
    }
    log("another instance is running; activating the existing window");
    true
}

/// Claim the single-instance mutex.
///
/// Returns true when another process already owns it (this process should
/// activate that instance and exit).
fn claim_single_instance() -> bool {
    let name = wide(r"Local\LuminaSingleInstance");
    unsafe {
        let _ = SetLastError(windows::Win32::Foundation::ERROR_SUCCESS);
    }
    match unsafe { CreateMutexW(None, false, windows::core::PCWSTR(name.as_ptr())) } {
        Ok(_handle) => unsafe { GetLastError() == ERROR_ALREADY_EXISTS },
        Err(e) => {
            log(&format!("single-instance mutex failed: {e}"));
            false
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
        );
    }
    std::panic::set_hook(Box::new(|info| log(&format!("PANIC: {info}"))));
    // WM_TIMER is clamped to the system timer resolution; without this an
    // 8 ms animation timer would still fire at ~15.6 ms.
    unsafe {
        windows::Win32::Media::timeBeginPeriod(1);
    }
    log("=== start ===");

    if std::env::args().any(|a| a == "--selftest") {
        return selftest();
    }
    if std::env::args().any(|a| a == "--theme-test") {
        return theme_roundtrip_test();
    }

    if std::env::args().any(|a| a == "--display-test") {
        return display_test();
    }
    if std::env::args().any(|a| a == "--audio-test") {
        return audio_test();
    }
    if std::env::args().any(|a| a == "--lock-test") {
        let args: Vec<String> = std::env::args().collect();
        let index = args.iter().position(|a| a == "--lock-test").unwrap_or(0);
        let path = args.get(index + 1).cloned().unwrap_or_default();
        let scan = locksmith::find_holders(std::path::Path::new(&path));
        log(&format!("lock-test: {} holder(s), denied={}, error={}", scan.holders.len(), scan.denied, scan.error));
        for holder in &scan.holders {
            log(&format!("lock-test: {} (pid {}) handles={}", holder.name, holder.pid, holder.handles.len()));
            for handle in &holder.handles {
                log(&format!("lock-test:   [{}] {}", handle.kind, handle.path));
            }
        }
        return Ok(());
    }
    if std::env::args().any(|a| a == "--keep-flyout") {
        KEEP_FLYOUT.store(1, Ordering::Relaxed);
    }

    // A second launch must not create a second tray icon or scheduler; a
    // `--locksmith` request is forwarded to the running instance instead.
    let locksmith_path = launch_locksmith_path();
    if claim_single_instance() {
        for _ in 0..20 {
            if activate_existing_instance(locksmith_path.as_deref()) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        return Ok(());
    }

    // Per-user Explorer context menu entries; registry problems are logged and
    // never abort startup.
    register_context_menu();

    let (mut cfg, warning) = Config::load();
    if let Some(w) = warning {
        log(&format!("config warning: {w}"));
    }
    // The Light Switch page no longer has a mode selector: the schedule always
    // follows sunrise and sunset.
    cfg.theme.mode = ThemeMode::Auto;

    let main_hwnd = create_main_window(&cfg)?;
    let flyout_hwnd = create_flyout_window()?;
    MAIN_HWND.store(main_hwnd.0 as isize, Ordering::Relaxed);
    FLYOUT_HWND.store(flyout_hwnd.0 as isize, Ordering::Relaxed);

    let main = unsafe { build_window(main_hwnd, 1120.0, 720.0, true)? };
    let flyout = unsafe { build_window(flyout_hwnd, FLYOUT_W, flyout_height(0, 0), false)? };
    let tray = make_tray(main_hwnd)?;

    let light = theme::current_is_light().unwrap_or(false);
    let switch_start = if cfg.auto_start { 1.0 } else { 0.0 };
    let enabled_start = if cfg.theme.enabled { 1.0 } else { 0.0 };
    let apply_start = match cfg.theme.apply_mode {
        ApplyMode::Colors => 0.0,
        ApplyMode::Full => 1.0,
    };
    APP.with(|slot| {
        *slot.borrow_mut() = Some(App {
            main,
            flyout,
            status: theme::status_line(&cfg),
            toast: None,
            hover: Target::None,
            caption_hover: 0,
            flyout_visible: false,
            flyout_fading: false,
            flyout_closing: false,
            flyout_close_started: None,
            names: Vec::new(),
            vals: Vec::new(),
            sup: Vec::new(),
            devices: Vec::new(),
            dragging: None,
            worker: None,
            last_applied: None,
            override_window: None,
            hover_prog: Vec::new(),
            press_prog: Vec::new(),
            maximized: false,
            restore_rect: None,
            flyout_started: None,
            switch_tween: Tween::new(switch_start, switch_start, SWITCH),
            mode_slide: Tween::new(0.0, 0.0, SWITCH),
            apply_slide: Tween::new(apply_start, apply_start, SWITCH),
            enabled_tween: Tween::new(enabled_start, enabled_start, SWITCH),
            editing_location: false,
            devices_loaded: false,
            flyout_anim: 1.0,
            flyout_base: (0, 0, 0, 0),
            light,
            page: Page::General,
            locksmith: None,
            lock_target: String::new(),
            lock_expanded: Vec::new(),
            lock_restart: Vec::new(),
            lock_scroll: 0.0,
            lock_message: String::new(),
            cfg,
            _tray: tray,
        });
    });

    // Keep the Run key in sync with the persisted switch.
    APP.with(|slot| {
        if let Ok(g) = slot.try_borrow() {
            if let Some(app) = g.as_ref() {
                set_autostart(app.cfg.auto_start);
            }
        }
    });

    pump::start(main_hwnd, WM_FRAME_PUMP);
    unsafe {
        icon::apply_to_window(main_hwnd);
        let _ = SetTimer(Some(main_hwnd), TIMER_ID, TIMER_MS, None);
        let _ = RegisterHotKey(Some(main_hwnd), HOTKEY_ID, MOD_CONTROL | MOD_ALT, 0x44);
        ShowWindow(main_hwnd, SW_SHOW);
        UpdateWindow(main_hwnd);
    }
    if std::env::args().any(|a| a == "--flyout") {
        unsafe {
            let _ = PostMessageW(Some(main_hwnd), WM_TRAY_CLICK, WPARAM(0), LPARAM(0));
        }
    }
    // A WM_COPYDATA forwarded path may have arrived while the window existed
    // but the app state did not; prefer it over this launch's own argument.
    let pending_lock = PENDING_LOCK_PATH
        .lock()
        .ok()
        .and_then(|mut pending| pending.take());
    if let Some(path) = pending_lock.or(locksmith_path) {
        open_locksmith(Some(path));
    }

    // Catch up immediately: the machine may have been off when the schedule
    // said "switch", so reconcile the current theme now instead of waiting for
    // the first timer tick.
    tick();

    log("entering message loop");
    message_loop()?;
    log("message loop exited");
    Ok(())
}

fn message_loop() -> windows::core::Result<()> {
    let mut msg = MSG::default();
    loop {
        let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if ret.0 == 0 || ret.0 == -1 {
            break;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ windows --

fn wide(text: &str) -> Vec<u16> {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    wide
}

fn register_class(class: &str) -> BoxResult<()> {
    let hinstance = unsafe { GetModuleHandleW(None)? };
    let class_w = wide(class);
    let wc = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wndproc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance.into(),
        hIcon: unsafe { LoadIconW(None, IDI_APPLICATION).unwrap_or_default() },
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? },
        hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(std::ptr::null_mut()),
        lpszMenuName: windows::core::PCWSTR::null(),
        lpszClassName: windows::core::PCWSTR(class_w.as_ptr()),
    };
    let atom = unsafe { RegisterClassW(&wc) };
    if atom == 0 {
        let err = std::io::Error::last_os_error();
        log(&format!("RegisterClassW({class}) failed: {err}"));
        return Err(Box::new(err));
    }
    Ok(())
}

/// Primary monitor work area — enough to centre the settings window.
fn primary_work_area() -> RECT {
    let point = POINT { x: 0, y: 0 };
    let monitor = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        info.rcWork
    } else {
        RECT { left: 0, top: 0, right: 1280, bottom: 720 }
    }
}

fn create_main_window(_cfg: &Config) -> BoxResult<HWND> {
    register_class(CLS_MAIN)?;
    let hinstance = unsafe { GetModuleHandleW(None)? };
    let class_w = wide(CLS_MAIN);
    let title_w = wide("Lumina");
    let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForSystem() } as f32 / 96.0;
    let w = (1120.0 * dpi) as i32;
    let h = (720.0 * dpi) as i32;
    let work = primary_work_area();
    let x = work.left + ((work.right - work.left) - w) / 2;
    let y = work.top + ((work.bottom - work.top) - h) / 2;
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP,
            windows::core::PCWSTR(class_w.as_ptr()),
            windows::core::PCWSTR(title_w.as_ptr()),
            WS_POPUP | WS_CAPTION | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX,
            x,
            y,
            w,
            h,
            None,
            None,
            Some(hinstance.into()),
            None,
        )?
    };
    Ok(hwnd)
}

fn create_flyout_window() -> BoxResult<HWND> {
    register_class(CLS_FLYOUT)?;
    let hinstance = unsafe { GetModuleHandleW(None)? };
    let class_w = wide(CLS_FLYOUT);
    let title_w = wide("Lumina");
    let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForSystem() } as f32 / 96.0;
    let w = (FLYOUT_W * dpi) as i32;
    let h = (flyout_height(0, 0) * dpi) as i32;
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            windows::core::PCWSTR(class_w.as_ptr()),
            windows::core::PCWSTR(title_w.as_ptr()),
            WS_POPUP,
            0,
            0,
            w,
            h,
            None,
            None,
            Some(hinstance.into()),
            None,
        )?
    };
    Ok(hwnd)
}

/// Mica Alt plus the rounded corner / dark-mode hints DWM needs to draw it.
unsafe fn apply_backdrop(hwnd: HWND, light: bool) {
    let dark: i32 = if light { 0 } else { 1 };
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_USE_IMMERSIVE_DARK_MODE,
        &dark as *const i32 as *const core::ffi::c_void,
        std::mem::size_of::<i32>() as u32,
    );
    // Suppress the DWM accent caption band over our hand-drawn title bar.
    // DWMWA_COLOR_NONE = 0xFFFFFFFE.
    let no_caption: u32 = 0xFFFF_FFFE;
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_CAPTION_COLOR,
        &no_caption as *const u32 as *const core::ffi::c_void,
        std::mem::size_of::<u32>() as u32,
    );
    // DWMSBT_TABBEDWINDOW == Mica Alt.
    let backdrop: i32 = 4;
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_SYSTEMBACKDROP_TYPE,
        &backdrop as *const i32 as *const core::ffi::c_void,
        std::mem::size_of::<i32>() as u32,
    );
    let corner: i32 = 2;
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_WINDOW_CORNER_PREFERENCE,
        &corner as *const i32 as *const core::ffi::c_void,
        std::mem::size_of::<i32>() as u32,
    );
    let margins = MARGINS {
        cxLeftWidth: -1,
        cxRightWidth: -1,
        cyTopHeight: -1,
        cyBottomHeight: -1,
    };
    let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
}

// ------------------------------------------------------------------- build --

unsafe fn build_window(hwnd: HWND, w: f32, h: f32, with_gpu: bool) -> windows::core::Result<Win> {
    unsafe {
        apply_backdrop(hwnd, theme::current_is_light().unwrap_or(false));
        let dpi = GetDpiForWindow(hwnd) as f32 / 96.0;
        let pw = (w * dpi) as i32;
        let ph = (h * dpi) as i32;
        let mut rect = RECT::default();
        GetWindowRect(hwnd, &mut rect)?;
        let _ = SetWindowPos(
            hwnd,
            None,
            rect.left,
            rect.top,
            pw,
            ph,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        let renderer = if with_gpu {
            Some(Renderer::new(hwnd, pw as u32, ph as u32, dpi)?)
        } else {
            None
        };
        Ok(Win {
            hwnd,
            renderer,
            formats: None,
            brushes: None,
            icon_bmp: None,
            size: (w, h),
            dpi,
        })
    }
}

/// Create the GPU device for a window on demand (the flyout only needs one
/// while it is on screen).
fn ensure_renderer(win: &mut Win) -> bool {
    if win.renderer.is_some() {
        return true;
    }
    let (w, h) = win.size;
    let pw = (w * win.dpi).round().max(1.0) as u32;
    let ph = (h * win.dpi).round().max(1.0) as u32;
    match unsafe { Renderer::new(win.hwnd, pw, ph, win.dpi) } {
        Ok(r) => {
            win.renderer = Some(r);
            win.formats = None;
            win.brushes = None;
            true
        }
        Err(e) => {
            log(&format!("renderer create failed: {e}"));
            false
        }
    }
}

/// Build the procedural app icon once as a D2D bitmap (premultiplied BGRA).
fn create_icon_bitmap(ctx: &ID2D1DeviceContext) -> Option<ID2D1Bitmap> {
    const S: u32 = 96;
    let pixels = icon::render_premul_bgra(S);
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
        colorContext: std::mem::ManuallyDrop::new(None),
    };
    unsafe {
        let bmp: ID2D1Bitmap1 = ctx
            .CreateBitmap(
                D2D_SIZE_U { width: S, height: S },
                Some(pixels.as_ptr() as *const core::ffi::c_void),
                S * 4,
                &props,
            )
            .ok()?;
        bmp.cast::<ID2D1Bitmap>().ok()
    }
}

// -------------------------------------------------------------------- tray --

fn make_tray(hwnd: HWND) -> BoxResult<TrayIcon> {
    let menu = Menu::new();
    let settings = MenuItem::new("打开设置", true, None);
    let locksmith_item = MenuItem::new("谁在占用文件…", true, None);
    let switch_now = MenuItem::new("立即切换主题", true, None);
    let quit_item = MenuItem::new("退出", true, None);
    menu.append(&settings)?;
    menu.append(&locksmith_item)?;
    menu.append(&switch_now)?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&quit_item)?;

    let icon = tray_icon::Icon::from_rgba(icon::render_rgba(32), 32, 32)?;
    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        // Left click must toggle the flyout, not open the context menu:
        // the menu would steal focus and make the flyout flash shut.
        .with_menu_on_left_click(false)
        .with_tooltip("Lumina")
        .with_icon(icon)
        .build()?;

    let raw = hwnd.0 as isize;
    let settings_id = settings.id().clone();
    let locksmith_id = locksmith_item.id().clone();
    let switch_id = switch_now.id().clone();
    let quit_id = quit_item.id().clone();
    std::thread::spawn(move || {
        let mut last_post: Option<Instant> = None;
        let post = |msg: u32| {
            unsafe {
                let _ = PostMessageW(Some(HWND(raw as *mut core::ffi::c_void)), msg, WPARAM(0), LPARAM(0));
            }
        };
        loop {
            while let Ok(event) = TrayIconEvent::receiver().try_recv() {
                if let TrayIconEvent::Click {
                    button,
                    button_state,
                    ..
                } = event
                {
                    if button == MouseButton::Left && button_state == MouseButtonState::Up {
                        // The shell emits extra Up/DoubleClick events for one
                        // physical click; keep a single toggle per press.
                        let duplicate = last_post
                            .map(|t| t.elapsed() < Duration::from_millis(350))
                            .unwrap_or(false);
                        if !duplicate {
                            last_post = Some(Instant::now());
                            post(WM_TRAY_CLICK);
                        }
                    }
                }
            }
            while let Ok(event) = MenuEvent::receiver().try_recv() {
                if event.id == settings_id {
                    post(WM_TRAY_SETTINGS);
                } else if event.id == locksmith_id {
                    post(WM_TRAY_LOCKSMITH);
                } else if event.id == switch_id {
                    post(WM_TRAY_SWITCH);
                } else if event.id == quit_id {
                    post(WM_TRAY_QUIT);
                }
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    });
    Ok(tray)
}

// ------------------------------------------------------------------ flyout --

fn flyout_height(rows: usize, devices: usize) -> f32 {
    FLYOUT_PAD
        + FLYOUT_HEAD
        + rows as f32 * FLYOUT_ROW
        + AUDIO_HEAD
        + devices as f32 * AUDIO_ROW
        + FLYOUT_FOOT
}

fn show_flyout() {
    APP.with(|slot| {
        let Ok(mut g) = slot.try_borrow_mut() else { return };
        let Some(app) = g.as_mut() else { return };
        if app.flyout_visible {
            return;
        }
        if !app.devices_loaded {
            let displays = display::enumerate();
            let names: Vec<String> = displays.iter().map(|d| d.name.clone()).collect();
            let vals: Vec<f32> = displays
                .iter()
                .map(|d| d.percent().unwrap_or(50) as f32 / 100.0)
                .collect();
            let sup: Vec<bool> = displays.iter().map(|d| d.supports_brightness()).collect();
            let devices = audio::enumerate();
            app.names = names;
            app.vals = vals;
            app.sup = sup;
            app.devices = devices;
            app.worker = Some(BrightWorker::spawn(
                displays,
                app.cfg.display.dry_run,
                app.cfg.display.debounce_ms,
                app.cfg.display.debounce_internal_ms,
            ));
            app.devices_loaded = true;
        }
        let rows = app.names.len();
        let device_count = app.devices.len();
        app.dragging = None;

        let hwnd = app.flyout.hwnd;
        let dpi = unsafe { GetDpiForWindow(hwnd) } as f32 / 96.0;
        let w = (FLYOUT_W * dpi) as i32;
        let h = (flyout_height(rows, device_count) * dpi) as i32;

        let mut cursor = POINT { x: 0, y: 0 };
        unsafe {
            let _ = GetCursorPos(&mut cursor);
        }
        let monitor = unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST) };
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let work = if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
            info.rcWork
        } else {
            RECT { left: 0, top: 0, right: 1920, bottom: 1040 }
        };
        let x = work.right - w - (12.0 * dpi) as i32;
        let y = work.bottom - h - (12.0 * dpi) as i32;

        app.flyout.size = (w as f32 / dpi, h as f32 / dpi);
        app.flyout.dpi = dpi;
        ensure_renderer(&mut app.flyout);
        let animate = animations_enabled();
        let travel = if animate {
            (MENU_TRAVEL_DIP * dpi).round() as i32
        } else {
            0
        };
        // Start transparent and one travel-step lower so the very first visible
        // frame already matches the animation, instead of flashing in place.
        if animate {
            if let Some(r) = app.flyout.renderer.as_mut() {
                r.set_visual_opacity(0.0);
            }
        }
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                x,
                y + travel,
                w,
                h,
                SWP_SHOWWINDOW,
            );
            if let Some(r) = app.flyout.renderer.as_mut() {
                let _ = r.resize(w as u32, h as u32, dpi);
            }
        }
        app.flyout.formats = None;
        app.flyout.brushes = None;
        unsafe {
            let _ = SetForegroundWindow(hwnd);
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        app.flyout_visible = true;
        unsafe {
            let _ = KillTimer(Some(hwnd), HIDE_TIMER_ID);
        }
        app.flyout_base = (x, y, w, h);
        app.flyout_anim = if animate { 0.0 } else { 1.0 };
        app.flyout_started = Some(Instant::now());
        app.flyout_fading = false;
        app.flyout_closing = false;
        app.flyout_close_started = None;
        if animate {
            if let Some(r) = app.flyout.renderer.as_mut() {
                r.set_visual_opacity(0.0);
            }
        } else if let Some(r) = app.flyout.renderer.as_mut() {
            r.set_visual_opacity(1.0);
        }
        ensure_anim();
        log(&format!(
            "flyout shown: {rows} display(s) {:?}, {device_count} audio output(s)",
            app.sup
        ));
    });
}

// ------------------------------------------------------------------ layout --

/// Pages reachable from the sidebar, in navigation order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Page {
    General,
    Schedule,
    Apply,
    Locksmith,
    About,
}

const NAV_PAGES: [Page; 5] = [
    Page::General,
    Page::Schedule,
    Page::Apply,
    Page::Locksmith,
    Page::About,
];

fn nav_target(page: Page) -> Target {
    match page {
        Page::General => Target::NavGeneral,
        Page::Schedule => Target::NavSchedule,
        Page::Apply => Target::NavApply,
        Page::Locksmith => Target::NavLocksmith,
        Page::About => Target::NavAbout,
    }
}

/// Inverse of `nav_target`: the page a sidebar hit selects, if any.
fn nav_page_of(target: Target) -> Option<Page> {
    match target {
        Target::NavGeneral => Some(Page::General),
        Target::NavSchedule => Some(Page::Schedule),
        Target::NavApply => Some(Page::Apply),
        Target::NavLocksmith => Some(Page::Locksmith),
        Target::NavAbout => Some(Page::About),
        _ => None,
    }
}

fn nav_label(page: Page) -> &'static str {
    match page {
        Page::General => "Light Switch",
        Page::Schedule => "日程",
        Page::Apply => "应用方式",
        Page::Locksmith => "文件占用",
        Page::About => "关于",
    }
}

/// Segoe MDL2 Assets glyphs; the first item keeps the Light Switch identity.
fn nav_glyph(page: Page) -> &'static str {
    match page {
        Page::General => "\u{E713}",
        Page::Schedule => "\u{E787}",
        Page::Apply => "\u{E771}",
        Page::Locksmith => "\u{E72E}",
        Page::About => "\u{E946}",
    }
}

/// Page header copy: title plus one-line description.
fn page_heading(page: Page) -> (&'static str, &'static str) {
    match page {
        Page::General => ("Light Switch", "按日出和日落自动切换 Windows 浅色/深色主题"),
        Page::Schedule => ("日程", "计算切换时间：位置、偏移与今日时间表"),
        Page::Apply => ("应用方式", "选择切换主题时需要应用的内容"),
        Page::Locksmith => ("文件占用", "查看哪个进程正在使用文件或文件夹"),
        Page::About => ("关于", "版本信息与项目链接"),
    }
}

fn inside(r: (f32, f32, f32, f32), x: f32, y: f32) -> bool {
    x >= r.0 && x <= r.2 && y >= r.1 && y <= r.3
}

/// Content pane bounds: right of the sidebar, inset by the page padding.
fn content_x(w: f32) -> (f32, f32) {
    let x0 = NAV_W + PAGE_PAD;
    let x1 = (w - PAGE_PAD).max(x0 + 160.0);
    (x0, x1)
}

/// Rect of one 64 DIP settings row, `index` rows below the page header.
fn settings_row(x0: f32, x1: f32, index: usize) -> (f32, f32, f32, f32) {
    let top = ROWS_TOP + index as f32 * SETTINGS_ROW_H;
    (x0, top, x1, top + SETTINGS_ROW_H)
}

fn row_middle(row: (f32, f32, f32, f32)) -> f32 {
    (row.1 + row.3) * 0.5
}

/// Control rectangles of the whole main window, recomputed on every paint and
/// hit-test from the client size and the selected page.
struct MainLayout {
    /// One rect per `NAV_PAGES` entry.
    nav: [(f32, f32, f32, f32); 5],
    // ---- General ----
    general_switch: (f32, f32, f32, f32),
    autostart_switch: (f32, f32, f32, f32),
    shortcut_edit: (f32, f32, f32, f32),
    shortcut_keys_x: f32,
    switch_now: (f32, f32, f32, f32),
    // ---- Schedule ----
    location_btn: (f32, f32, f32, f32),
    location_value: (f32, f32, f32, f32),
    lat_minus: (f32, f32, f32, f32),
    lat_plus: (f32, f32, f32, f32),
    lon_minus: (f32, f32, f32, f32),
    lon_plus: (f32, f32, f32, f32),
    sr_minus: (f32, f32, f32, f32),
    sr_plus: (f32, f32, f32, f32),
    ss_minus: (f32, f32, f32, f32),
    ss_plus: (f32, f32, f32, f32),
    // ---- Apply ----
    apply_seg: (f32, f32, f32, f32),
    // ---- About ----
    about_icon: (f32, f32, f32, f32),
    about_repo: (f32, f32, f32, f32),
    about_folder_row: (f32, f32, f32, f32),
    about_folder: (f32, f32, f32, f32),
    // ---- Locksmith ----
    lock: LockLayout,
}

fn main_layout(w: f32, h: f32, app: &App) -> MainLayout {
    let (x0, x1) = content_x(w);

    let mut nav = [(0.0, 0.0, 0.0, 0.0); 5];
    for (index, slot) in nav.iter_mut().enumerate() {
        let top = NAV_TOP + index as f32 * NAV_ITEM_H;
        *slot = (NAV_INSET, top, NAV_W - NAV_INSET, top + NAV_ITEM_H);
    }

    // 48x28 switch, trailing and vertically centred in its row.
    let switch_rect = |row: (f32, f32, f32, f32)| {
        let cy = row_middle(row);
        (x1 - 16.0 - 48.0, cy - 14.0, x1 - 16.0, cy + 14.0)
    };
    // 32 DIP tall pill button, trailing and vertically centred.
    let button_rect = |row: (f32, f32, f32, f32), width: f32| {
        let cy = row_middle(row);
        (x1 - 16.0 - width, cy - 16.0, x1 - 16.0, cy + 16.0)
    };
    // Number box: − 32 DIP | value | + 32 DIP, 104 DIP overall.
    let stepper = |row: (f32, f32, f32, f32), left: f32| {
        let cy = row_middle(row);
        (
            (left, cy - 16.0, left + 32.0, cy + 16.0),
            (left + 72.0, cy - 16.0, left + 104.0, cy + 16.0),
        )
    };

    // ---- General: four rows ----
    let switch_row = settings_row(x0, x1, 0);
    let autostart_row = settings_row(x0, x1, 1);
    let shortcut_row = settings_row(x0, x1, 2);
    let switch_now_row = settings_row(x0, x1, 3);
    let shortcut_edit = {
        let cy = row_middle(shortcut_row);
        (x1 - 16.0 - 28.0, cy - 14.0, x1 - 16.0, cy + 14.0)
    };
    // Win(44) + Ctrl(44) + Shift(48) + D(28) with 6 DIP gaps = 182 DIP wide.
    let shortcut_keys_x = shortcut_edit.0 - 10.0 - 182.0;

    // ---- Schedule: 位置, optional inline location editor, two offsets ----
    let location_row = settings_row(x0, x1, 0);
    let editor_row = settings_row(x0, x1, 1);
    let offset_index = if app.editing_location { 2 } else { 1 };
    let sunrise_row = settings_row(x0, x1, offset_index);
    let sunset_row = settings_row(x0, x1, offset_index + 1);
    let location_btn = button_rect(location_row, 92.0);
    let location_value = (
        location_btn.0 - 16.0 - 160.0,
        location_row.1 + 21.0,
        location_btn.0 - 16.0,
        location_row.1 + 43.0,
    );
    let (sr_minus, sr_plus) = stepper(sunrise_row, x1 - 16.0 - 104.0);
    let (ss_minus, ss_plus) = stepper(sunset_row, x1 - 16.0 - 104.0);
    let (lat_minus, lat_plus) = stepper(editor_row, x0 + 44.0);
    let (lon_minus, lon_plus) = stepper(editor_row, x0 + 222.0);

    // ---- Apply ----
    let apply_row = settings_row(x0, x1, 0);
    let apply_seg = {
        let cy = row_middle(apply_row);
        (x1 - 16.0 - 192.0, cy - 15.0, x1 - 16.0, cy + 15.0)
    };

    // ---- About: identity block, repo link, then one settings row ----
    let about_icon = (x0, ROWS_TOP, x0 + 56.0, ROWS_TOP + 56.0);
    let about_repo = (x0, ROWS_TOP + 76.0, x0 + 280.0, ROWS_TOP + 108.0);
    let about_folder_row = settings_row(x0, x1, 2);
    let about_folder = button_rect(about_folder_row, 104.0);

    MainLayout {
        nav,
        general_switch: switch_rect(switch_row),
        autostart_switch: switch_rect(autostart_row),
        shortcut_edit,
        shortcut_keys_x,
        switch_now: button_rect(switch_now_row, 132.0),
        location_btn,
        location_value,
        lat_minus,
        lat_plus,
        lon_minus,
        lon_plus,
        sr_minus,
        sr_plus,
        ss_minus,
        ss_plus,
        apply_seg,
        about_icon,
        about_repo,
        about_folder_row,
        about_folder,
        lock: lock_layout(w, h, app),
    }
}

/// Sunrise/sunset day bar with the current-time marker.
fn draw_timeline(
    ctx: &ID2D1DeviceContext,
    r: &Renderer,
    f: &Formats,
    b: &Brushes,
    cfg: &Config,
    x: f32,
    y: f32,
    width: f32,
) {
    let (sunrise, sunset) = theme::today_bounds(cfg);
    let at = |minutes: u32| x + (minutes.min(1439) as f32 / 1440.0) * width;
    let bar_y = y + 24.0;
    let bar_h = 10.0;
    fill(ctx, rr(x, bar_y, x + width, bar_y + bar_h, 5.0), &b.track);
    if sunrise < sunset {
        fill(ctx, rr(at(sunrise), bar_y, at(sunset), bar_y + bar_h, 5.0), &b.accent);
    } else {
        fill(ctx, rr(x, bar_y, at(sunset), bar_y + bar_h, 5.0), &b.accent);
        fill(ctx, rr(at(sunrise), bar_y, x + width, bar_y + bar_h, 5.0), &b.accent);
    }
    // Hour ticks under the bar.
    for hour in (0..=24).step_by(3) {
        let mx = at(hour * 60);
        let long = hour % 12 == 0;
        fill(
            ctx,
            rr(mx - 0.5, bar_y + bar_h + 3.0, mx + 0.5, bar_y + bar_h + if long { 8.0 } else { 6.0 }, 0.5),
            &b.stroke,
        );
    }
    for (label, minutes, anchor) in [
        ("0:00", 0u32, 0.0f32),
        ("12:00", 720u32, 0.5f32),
        ("0:00", 1439u32, 1.0f32),
    ] {
        let mx = at(minutes);
        let mut bx = mx - 30.0;
        if anchor == 0.0 {
            bx = x;
        } else if anchor == 1.0 {
            bx = x + width - 60.0;
        }
        text(r, label, &f.caption, &b.text2, bx, bar_y + bar_h + 10.0, 60.0, 16.0);
    }
    // Current time marker.
    let now = theme::now_minutes();
    let mx = at(now);
    fill(ctx, rr(mx - 1.0, bar_y - 4.0, mx + 1.0, bar_y + bar_h + 2.0, 1.0), &b.text2);
    // Sunrise / sunset labels sit above the bar.
    text(
        r,
        &format_hhmm(sunrise),
        &f.center,
        &b.text,
        at(sunrise) - 40.0,
        bar_y - 20.0,
        80.0,
        18.0,
    );
    text(
        r,
        &format_hhmm(sunset),
        &f.center,
        &b.text,
        at(sunset) - 40.0,
        bar_y - 20.0,
        80.0,
        18.0,
    );
}

/// Coloured circular badge per audio endpoint category.
fn draw_device_icon(
    ctx: &ID2D1DeviceContext,
    r: &Renderer,
    f: &Formats,
    b: &Brushes,
    name: &str,
    x: f32,
    y: f32,
) {
    let lower = name.to_ascii_lowercase();
    let (glyph, color) = if lower.contains("耳机") || lower.contains("headphone") || lower.contains("headset") {
        ("\u{E7F6}", rgba(0.86, 0.42, 0.60, 1.0))
    } else if lower.contains("显示器")
        || lower.contains("display")
        || lower.contains("monitor")
        || lower.contains("hdmi")
        || lower.contains("nvidia")
    {
        ("\u{E7F4}", rgba(0.35, 0.55, 0.92, 1.0))
    } else {
        ("\u{E7F5}", rgba(0.20, 0.66, 0.58, 1.0))
    };
    fill_color(ctx, b, rr(x, y, x + 22.0, y + 22.0, 11.0), rgba(color.r, color.g, color.b, 0.18));
    fill(ctx, rr(x + 13.0, y + 5.0, x + 15.0, y + 17.0, 1.0), &b.stroke);
    text(r, glyph, &f.icon, &b.text2, x + 3.0, y + 3.0, 16.0, 16.0);
}

// ------------------------------------------------------------------ paint --

fn ensure_ui(win: &mut Win, light: bool) -> bool {
    let Some(renderer) = win.renderer.as_ref() else {
        return false;
    };
    if win.formats.is_none() {
        match build_formats(renderer) {
            Ok(f) => win.formats = Some(f),
            Err(e) => {
                log(&format!("formats FAILED: {e}"));
                return false;
            }
        }
    }
    if win.brushes.is_none() {
        match build_brushes(&renderer.ctx, light) {
            Ok(bs) => win.brushes = Some(bs),
            Err(e) => {
                log(&format!("brushes FAILED: {e}"));
                return false;
            }
        }
    }
    true
}

fn paint_main() {
    APP.with(|slot| {
        let Ok(mut guard) = slot.try_borrow_mut() else { return };
        let Some(app) = guard.as_mut() else { return };
        if !ensure_ui(&mut app.main, app.light) {
            return;
        }
        if app.main.icon_bmp.is_none() {
            if let Some(rr) = app.main.renderer.as_ref() {
                app.main.icon_bmp = create_icon_bitmap(&rr.ctx);
            }
        }
        let Some(r) = app.main.renderer.as_ref() else { return };
        if r.begin().is_err() {
            return;
        }
        let w = app.main.size.0;
        {
            let f = app.main.formats.as_ref().unwrap();
            let b = app.main.brushes.as_ref().unwrap();
            let ctx = &r.ctx;

            // ---- caption identity: icon plus wordmark ----
            if let Some(icon_bmp) = app.main.icon_bmp.as_ref() {
                let dst = D2D_RECT_F {
                    left: 20.0,
                    top: 11.0,
                    right: 46.0,
                    bottom: 37.0,
                };
                unsafe {
                    ctx.DrawBitmap(
                        icon_bmp,
                        Some(&dst),
                        1.0,
                        D2D1_INTERPOLATION_MODE_LINEAR,
                        None,
                        None,
                    );
                }
            }
            text(r, "Lumina", &f.title, &b.text, 54.0, 10.0, 220.0, 30.0);

            // ---- caption buttons (custom-drawn: the window paints its own
            // title bar, so minimise/maximise/close need hover feedback here).
            let zoomed = unsafe { IsZoomed(app.main.hwnd) }.as_bool();
            let cap_pad = 7.0;
            let cap_w = 46.0;
            let cap_h = 48.0;
            let close = (w - cap_pad - cap_w, 0.0, w - cap_pad, cap_h);
            let maxi = (close.0 - cap_w, 0.0, close.0, cap_h);
            let mini = (maxi.0 - cap_w, 0.0, maxi.0, cap_h);
            let hovered = app.caption_hover;
            for (index, rect, kind) in [
                (0u32, mini, 0u8),
                (1u32, maxi, if zoomed { 2u8 } else { 1u8 }),
                (2u32, close, 3u8),
            ] {
                let hit = match index {
                    0 => HTMINBUTTON as u32,
                    1 => HTMAXBUTTON as u32,
                    _ => HTCLOSE as u32,
                };
                let is_hover = hovered == hit;
                let is_close = index == 2;
                if is_hover {
                    let bg = rr(rect.0 + 1.0, 8.0, rect.2 - 1.0, 40.0, 5.0);
                    if is_close {
                        fill_color(ctx, b, bg, rgba(0.76, 0.17, 0.11, 1.0));
                    } else {
                        hover_fill(ctx, b, bg, 1.0);
                    }
                }
                let brush = if is_hover && is_close { &b.knob } else { &b.text2 };
                caption_glyph(ctx, kind, rect, brush);
            }

            // ---- page body: sidebar plus the selected page ----
            let h = app.main.size.1;
            let layout = main_layout(w, h, app);
            paint_sidebar(ctx, r, f, b, app, &layout);
            match app.page {
                Page::General => paint_page_general(ctx, r, f, b, app, &layout, w),
                Page::Schedule => paint_page_schedule(ctx, r, f, b, app, &layout, w),
                Page::Apply => paint_page_apply(ctx, r, f, b, app, &layout, w),
                Page::Locksmith => paint_locksmith(ctx, r, f, b, app, &layout.lock),
                Page::About => {
                    let icon = app.main.icon_bmp.as_ref();
                    paint_page_about(ctx, r, f, b, app, &layout, icon);
                }
            }
            paint_status_and_toast(ctx, r, f, b, app, w, h);
        }
        let _ = r.end();
    });
}

// --------------------------------------------------------------- settings --

/// Sidebar navigation pane: a slightly tinted layer over the Mica backdrop.
fn paint_sidebar(
    ctx: &ID2D1DeviceContext,
    r: &Renderer,
    f: &Formats,
    b: &Brushes,
    app: &App,
    layout: &MainLayout,
) {
    let h = app.main.size.1;
    let tone = if app.light {
        rgba(0.0, 0.0, 0.0, 0.04)
    } else {
        rgba(1.0, 1.0, 1.0, 0.04)
    };
    fill_color(ctx, b, rr(0.0, TITLE_H, NAV_W, h, 0.0), tone);
    fill(ctx, rr(NAV_W - 1.0, TITLE_H, NAV_W, h, 0.0), &b.stroke);
    text(
        r,
        "LUMINA",
        &f.caption,
        &b.text2,
        NAV_INSET + 16.0,
        58.0,
        140.0,
        16.0,
    );

    for (index, page) in NAV_PAGES.iter().enumerate() {
        let rect = layout.nav[index];
        let selected = app.page == *page;
        let hover = app.hover_amount(nav_target(*page));
        let shape = rr(rect.0, rect.1, rect.2, rect.3, 12.0);
        if selected {
            // Accent-tinted pill, like the PowerToys navigation highlight.
            fill_color(
                ctx,
                b,
                shape,
                rgba(b.accent_rgba.r, b.accent_rgba.g, b.accent_rgba.b, 0.16),
            );
        } else if hover > 0.001 {
            hover_fill(ctx, b, shape, hover * 0.7);
        }
        let (icon_brush, label_brush) = if selected {
            (&b.accent, &b.accent)
        } else {
            (&b.text2, &b.text)
        };
        text(
            r,
            nav_glyph(*page),
            &f.icon,
            icon_brush,
            rect.0 + 16.0,
            rect.1 + (NAV_ITEM_H - 20.0) * 0.5,
            20.0,
            20.0,
        );
        text(
            r,
            nav_label(*page),
            &f.body,
            label_brush,
            rect.0 + 46.0,
            rect.1 + (NAV_ITEM_H - 18.0) * 0.5,
            (rect.2 - rect.0 - 54.0).max(60.0),
            18.0,
        );
    }
}

fn paint_page_header(r: &Renderer, f: &Formats, b: &Brushes, page: Page) {
    let (title, description) = page_heading(page);
    text(
        r,
        title,
        &f.heading,
        &b.text,
        NAV_W + PAGE_PAD,
        PAGE_TITLE_Y,
        420.0,
        24.0,
    );
    text(
        r,
        description,
        &f.caption,
        &b.text2,
        NAV_W + PAGE_PAD,
        PAGE_DESC_Y,
        560.0,
        18.0,
    );
}

/// One PowerToys-style setting row: title, caption description and a 1 DIP
/// divider under everything but the last row. `trailing_x` is where the
/// trailing control starts, so the text never runs underneath it.
fn paint_settings_row(
    ctx: &ID2D1DeviceContext,
    r: &Renderer,
    f: &Formats,
    b: &Brushes,
    row: (f32, f32, f32, f32),
    title: &str,
    description: &str,
    trailing_x: f32,
    last: bool,
) {
    let text_width = (trailing_x - row.0 - 24.0).max(120.0);
    text(
        r,
        title,
        &f.body,
        &b.text,
        row.0,
        row.1 + 14.0,
        text_width,
        20.0,
    );
    text(
        r,
        description,
        &f.caption,
        &b.text2,
        row.0,
        row.1 + 36.0,
        text_width,
        16.0,
    );
    if !last {
        fill(ctx, rr(row.0, row.3, row.2, row.3 + 1.0, 0.0), &b.stroke);
    }
}

fn paint_page_general(
    ctx: &ID2D1DeviceContext,
    r: &Renderer,
    f: &Formats,
    b: &Brushes,
    app: &App,
    layout: &MainLayout,
    w: f32,
) {
    let (x0, x1) = content_x(w);
    let hover = |target: Target| app.hover_amount(target);
    paint_page_header(r, f, b, Page::General);

    // 自动切换主题
    let row = settings_row(x0, x1, 0);
    paint_settings_row(
        ctx,
        r,
        f,
        b,
        row,
        "自动切换主题",
        "按日出/日落自动切换系统浅色/深色主题",
        layout.general_switch.0,
        false,
    );
    switch(
        ctx,
        b,
        layout.general_switch.0,
        layout.general_switch.1,
        48.0,
        28.0,
        app.enabled_tween.value() > 0.5,
    );

    // 开机自启
    let row = settings_row(x0, x1, 1);
    paint_settings_row(
        ctx,
        r,
        f,
        b,
        row,
        "开机自启",
        "登录 Windows 后自动在托盘里运行",
        layout.autostart_switch.0,
        false,
    );
    switch(
        ctx,
        b,
        layout.autostart_switch.0,
        layout.autostart_switch.1,
        48.0,
        28.0,
        app.switch_tween.value() > 0.5,
    );

    // 主题快捷键
    let row = settings_row(x0, x1, 2);
    paint_settings_row(
        ctx,
        r,
        f,
        b,
        row,
        "主题快捷键",
        "全局快捷键，立即在浅色和深色之间切换",
        layout.shortcut_keys_x,
        false,
    );
    let mut key_x = layout.shortcut_keys_x;
    for (label, width) in [("Win", 44.0f32), ("Ctrl", 44.0), ("Shift", 48.0), ("D", 28.0)] {
        keycap(ctx, r, f, b, key_x, row.1 + 19.0, width, label);
        key_x += width + 6.0;
    }
    icon_button(
        ctx,
        r,
        f,
        b,
        layout.shortcut_edit,
        "\u{E70F}",
        hover(Target::ShortcutEdit),
    );

    // 立即切换
    let row = settings_row(x0, x1, 3);
    paint_settings_row(
        ctx,
        r,
        f,
        b,
        row,
        "立即切换",
        "手动切换会一直保持，直到下一个日程切换点",
        layout.switch_now.0,
        true,
    );
    button(
        ctx,
        r,
        f,
        b,
        layout.switch_now,
        "立即切换主题",
        true,
        hover(Target::SwitchNow),
    );
}

fn paint_page_schedule(
    ctx: &ID2D1DeviceContext,
    r: &Renderer,
    f: &Formats,
    b: &Brushes,
    app: &App,
    layout: &MainLayout,
    w: f32,
) {
    let (x0, x1) = content_x(w);
    let hover = |target: Target| app.hover_amount(target);
    paint_page_header(r, f, b, Page::Schedule);
    let (lat, lon) = theme::effective_location(&app.cfg);
    let offset_text = |value: i32| {
        if value >= 0 {
            format!("+{value}")
        } else {
            format!("{value}")
        }
    };

    // 位置
    let row = settings_row(x0, x1, 0);
    paint_settings_row(
        ctx,
        r,
        f,
        b,
        row,
        "位置",
        "用于自动计算准确的日出和日落时间",
        layout.location_btn.0,
        false,
    );
    text(
        r,
        &format!("{}°, {}°", lat.round() as i32, lon.round() as i32),
        &f.value,
        &b.text2,
        layout.location_value.0,
        layout.location_value.1,
        layout.location_value.2 - layout.location_value.0,
        22.0,
    );
    button(
        ctx,
        r,
        f,
        b,
        layout.location_btn,
        if app.editing_location { "完成" } else { "设置位置" },
        false,
        hover(Target::LocationBtn),
    );

    let mut index = 1usize;
    // 纬度 / 经度 inline steppers, opened by 设置位置.
    if app.editing_location {
        let row = settings_row(x0, x1, index);
        text(
            r,
            "纬度",
            &f.caption,
            &b.text2,
            row.0,
            row.1 + 23.0,
            40.0,
            16.0,
        );
        number_box(
            ctx,
            r,
            f,
            b,
            layout.lat_minus,
            layout.lat_plus,
            &format!("{}°", lat.round() as i32),
            hover(Target::LatMinus),
            hover(Target::LatPlus),
        );
        text(
            r,
            "经度",
            &f.caption,
            &b.text2,
            row.0 + 178.0,
            row.1 + 23.0,
            40.0,
            16.0,
        );
        number_box(
            ctx,
            r,
            f,
            b,
            layout.lon_minus,
            layout.lon_plus,
            &format!("{}°", lon.round() as i32),
            hover(Target::LonMinus),
            hover(Target::LonPlus),
        );
        fill(ctx, rr(row.0, row.3, row.2, row.3 + 1.0, 0.0), &b.stroke);
        index += 1;
    }

    // 日出偏移
    let row = settings_row(x0, x1, index);
    paint_settings_row(
        ctx,
        r,
        f,
        b,
        row,
        "日出偏移",
        "在计算出的日出时间上提前或推迟",
        layout.sr_minus.0,
        false,
    );
    number_box(
        ctx,
        r,
        f,
        b,
        layout.sr_minus,
        layout.sr_plus,
        &offset_text(app.cfg.theme.offset_sunrise),
        hover(Target::OffSunriseMinus),
        hover(Target::OffSunrisePlus),
    );
    index += 1;

    // 日落偏移
    let row = settings_row(x0, x1, index);
    paint_settings_row(
        ctx,
        r,
        f,
        b,
        row,
        "日落偏移",
        "在计算出的日落时间上提前或推迟",
        layout.ss_minus.0,
        false,
    );
    number_box(
        ctx,
        r,
        f,
        b,
        layout.ss_minus,
        layout.ss_plus,
        &offset_text(app.cfg.theme.offset_sunset),
        hover(Target::OffSunsetMinus),
        hover(Target::OffSunsetPlus),
    );

    // 今日时间表: full-width block on the Mica surface, no card.
    let top = row.3 + 8.0;
    text(
        r,
        "今日时间表",
        &f.caption,
        &b.text2,
        x0,
        top + 6.0,
        220.0,
        16.0,
    );
    draw_timeline(ctx, r, f, b, &app.cfg, x0, top + 34.0, x1 - x0);
}

fn paint_page_apply(
    ctx: &ID2D1DeviceContext,
    r: &Renderer,
    f: &Formats,
    b: &Brushes,
    app: &App,
    layout: &MainLayout,
    w: f32,
) {
    let (x0, x1) = content_x(w);
    paint_page_header(r, f, b, Page::Apply);
    let row = settings_row(x0, x1, 0);
    paint_settings_row(
        ctx,
        r,
        f,
        b,
        row,
        "应用方式",
        "仅颜色只切换浅色/深色模式；完整主题会应用整套主题文件",
        layout.apply_seg.0,
        true,
    );
    segment_animated(
        ctx,
        r,
        f,
        b,
        layout.apply_seg.0,
        layout.apply_seg.1,
        192.0,
        30.0,
        &["仅颜色", "完整主题"],
        app.apply_slide.value(),
    );
}

fn paint_page_about(
    ctx: &ID2D1DeviceContext,
    r: &Renderer,
    f: &Formats,
    b: &Brushes,
    app: &App,
    layout: &MainLayout,
    icon: Option<&ID2D1Bitmap>,
) {
    let hover = |target: Target| app.hover_amount(target);
    paint_page_header(r, f, b, Page::About);

    let icon_rect = layout.about_icon;
    match icon {
        Some(bitmap) => {
            let dst = D2D_RECT_F {
                left: icon_rect.0,
                top: icon_rect.1,
                right: icon_rect.2,
                bottom: icon_rect.3,
            };
            unsafe {
                ctx.DrawBitmap(
                    bitmap,
                    Some(&dst),
                    1.0,
                    D2D1_INTERPOLATION_MODE_LINEAR,
                    None,
                    None,
                );
            }
        }
        None => {
            fill_color(
                ctx,
                b,
                rr(icon_rect.0, icon_rect.1, icon_rect.2, icon_rect.3, 12.0),
                rgba(0.0, 0.0, 0.0, 0.05),
            );
            text(
                r,
                "\u{E708}",
                &f.icon,
                &b.accent,
                icon_rect.0 + 16.0,
                icon_rect.1 + 16.0,
                24.0,
                24.0,
            );
        }
    }
    let text_x = icon_rect.2 + 18.0;
    text(
        r,
        "Lumina",
        &f.heading,
        &b.text,
        text_x,
        icon_rect.1 + 1.0,
        320.0,
        24.0,
    );
    text(
        r,
        &format!("版本 {}", env!("CARGO_PKG_VERSION")),
        &f.caption,
        &b.text2,
        text_x,
        icon_rect.1 + 28.0,
        320.0,
        16.0,
    );
    text(
        r,
        "按日出/日落自动切换浅色/深色主题，并附带显示器亮度、音频输出与文件占用工具。",
        &f.caption,
        &b.text2,
        text_x,
        icon_rect.1 + 46.0,
        560.0,
        16.0,
    );

    // GitHub 项目链接，做成可点击的文字按钮。
    let link = layout.about_repo;
    let link_hover = hover(Target::AboutRepo);
    if link_hover > 0.001 {
        hover_fill(
            ctx,
            b,
            rr(link.0 - 6.0, link.1, link.2 + 6.0, link.3, 8.0),
            link_hover * 0.7,
        );
    }
    text(
        r,
        "\u{E71B}",
        &f.icon,
        &b.accent,
        link.0,
        link.1 + 5.0,
        20.0,
        20.0,
    );
    text(
        r,
        "GitHub · RaPluma/lumina",
        &f.body,
        &b.accent,
        link.0 + 26.0,
        link.1 + 4.0,
        link.2 - link.0 - 26.0,
        20.0,
    );

    let row = layout.about_folder_row;
    paint_settings_row(
        ctx,
        r,
        f,
        b,
        row,
        "配置文件所在文件夹",
        "lumina.json 与 lumina.log 就放在程序目录",
        layout.about_folder.0,
        true,
    );
    button(
        ctx,
        r,
        f,
        b,
        layout.about_folder,
        "打开文件夹",
        false,
        hover(Target::AboutFolder),
    );
}

/// Caption-sized status line pinned to the bottom of the content area, plus the
/// transient toast pill above it.
fn paint_status_and_toast(
    ctx: &ID2D1DeviceContext,
    r: &Renderer,
    f: &Formats,
    b: &Brushes,
    app: &App,
    w: f32,
    h: f32,
) {
    let (x0, x1) = content_x(w);
    text(
        r,
        &app.status,
        &f.caption,
        &b.text2,
        x0,
        h - 30.0,
        (x1 - x0).max(120.0),
        18.0,
    );
    if let Some((message, started)) = app.toast.as_ref() {
        if started.elapsed() < Duration::from_secs(9) {
            let left = (x1 - 420.0).max(x0);
            let pill = rr(left, h - 68.0, x1, h - 38.0, 8.0);
            fill_color(ctx, b, pill, rgba(0.0, 0.45, 0.36, 0.92));
            text(
                r,
                message,
                &f.caption,
                &b.knob,
                left + 12.0,
                h - 62.0,
                396.0,
                18.0,
            );
        }
    }
}

fn paint_flyout() {
    APP.with(|slot| {
        let Ok(mut guard) = slot.try_borrow_mut() else { return };
        let Some(app) = guard.as_mut() else { return };
        if app.flyout.renderer.is_none() {
            return;
        }
        if !ensure_ui(&mut app.flyout, app.light) {
            return;
        }
        let Some(r) = app.flyout.renderer.as_ref() else { return };
        if r.begin().is_err() {
            return;
        }
        let w = app.flyout.size.0;
        let h = app.flyout.size.1;
        {
            let f = app.flyout.formats.as_ref().unwrap();
            let b = app.flyout.brushes.as_ref().unwrap();
            let ctx = &r.ctx;
            let hover = |t: Target| app.hover_amount(t);
            let rows = app.names.len();
            let devices = app.devices.len();

            // Panel background sits on the Mica backdrop.
            fill_color(ctx, b, rr(0.0, 0.0, w, h, 12.0), b.overlay_rgba);
            stroke(ctx, rr(0.5, 0.5, w - 0.5, h - 0.5, 12.0), &b.stroke);

            text(r, "显示器亮度", &f.heading, &b.text, FLYOUT_PAD + 6.0, 17.0, 240.0, 22.0);

            for i in 0..rows {
                let top = FLYOUT_PAD + FLYOUT_HEAD + i as f32 * FLYOUT_ROW;
                fill(
                    ctx,
                    rr(FLYOUT_PAD - 4.0, top - 6.0, w - FLYOUT_PAD + 4.0, top + FLYOUT_ROW - 14.0, 8.0),
                    &b.card,
                );
                text(
                    r,
                    &app.names[i],
                    &f.body,
                    &b.text,
                    FLYOUT_PAD + 10.0,
                    top - 2.0,
                    240.0,
                    22.0,
                );
                let percent = (app.vals.get(i).copied().unwrap_or(0.5) * 100.0).round() as u32;
                text(
                    r,
                    &format!("{percent}%"),
                    &f.caption,
                    &b.text2,
                    w - FLYOUT_PAD - 56.0,
                    top - 2.0,
                    50.0,
                    22.0,
                );
                let (sy, sw) = flyout_slider_geom(w, i);
                let supported = app.sup.get(i).copied().unwrap_or(false);
                if supported {
                    slider(
                        ctx,
                        b,
                        FLYOUT_PAD + 34.0,
                        sy,
                        sw,
                        app.vals.get(i).copied().unwrap_or(0.5),
                        hover(Target::Slider(i + 1)),
                        app.press_amount(Target::Slider(i + 1)),
                    );
                } else {
                    text(
                        r,
                        "此显示器不支持软件调光",
                        &f.caption,
                        &b.text2,
                        FLYOUT_PAD + 34.0,
                        sy - 8.0,
                        240.0,
                        18.0,
                    );
                }
            }

            let audio_top = FLYOUT_PAD + FLYOUT_HEAD + rows as f32 * FLYOUT_ROW;
            text(
                r,
                "音频输出",
                &f.caption,
                &b.text2,
                FLYOUT_PAD + 4.0,
                audio_top + 4.0,
                200.0,
                18.0,
            );
            for (i, device) in app.devices.iter().enumerate() {
                let y = audio_top + AUDIO_HEAD + i as f32 * AUDIO_ROW;
                let (rx1, ry1, rx2, ry2) = (
                    FLYOUT_PAD - 4.0,
                    y - 2.0,
                    w - FLYOUT_PAD + 4.0,
                    y + AUDIO_ROW - 6.0,
                );
                let row = rr(rx1, ry1, rx2, ry2, 6.0);
                if device.is_default {
                    // Selected output: lift the row off the panel with a soft
                    // shadow, a card fill and an accent edge.
                    for (dy, alpha) in [(4.0f32, 0.12f32), (3.0, 0.18), (2.0, 0.24), (1.0, 0.30)] {
                        fill_color(
                            ctx,
                            b,
                            rr(rx1, ry1 + dy, rx2, ry2 + dy, 6.0),
                            rgba(0.0, 0.0, 0.0, alpha),
                        );
                    }
                    // Slightly lifted surface: dark theme gets a light wash,
                    // light theme a neutral one, on top of the shadow.
                    fill_color(
                        ctx,
                        b,
                        row,
                        if app.light {
                            rgba(1.0, 1.0, 1.0, 0.85)
                        } else {
                            rgba(1.0, 1.0, 1.0, 0.07)
                        },
                    );
                    stroke(ctx, row, &b.accent);
                    fill(
                        ctx,
                        rr(rx1 + 2.0, ry1 + 6.0, rx1 + 4.5, ry2 - 6.0, 1.3),
                        &b.accent,
                    );
                }
                if hover(Target::Audio(i)) > 0.01 {
                    hover_fill(
                        ctx,
                        b,
                        rr(FLYOUT_PAD - 4.0, y - 2.0, w - FLYOUT_PAD + 4.0, y + AUDIO_ROW - 6.0, 6.0),
                        hover(Target::Audio(i)),
                    );
                }
                draw_device_icon(ctx, r, f, b, &device.name, FLYOUT_PAD + 2.0, y + 2.0);
                text(
                    r,
                    &device.name,
                    &f.caption,
                    &b.text,
                    FLYOUT_PAD + 30.0,
                    y + 3.0,
                    w - FLYOUT_PAD * 2.0 - 70.0,
                    20.0,
                );
                if device.is_default {
                    fill(ctx, rr(w - FLYOUT_PAD - 14.0, y + 10.0, w - FLYOUT_PAD - 8.0, y + 16.0, 3.0), &b.accent);
                }
            }

            let foot_top = audio_top + AUDIO_HEAD + devices as f32 * AUDIO_ROW;
            let footer_y = foot_top + 4.0;
            let gear_x1 = w - FLYOUT_PAD - 34.0;
            let refresh_x1 = gear_x1 - 40.0;
            let theme_x2 = refresh_x1 - 6.0;
            let theme_x1 = theme_x2 - 34.0;

            if hover(Target::FlyoutTheme) > 0.01 {
                hover_fill(ctx, b, rr(theme_x1, footer_y, theme_x2, footer_y + 34.0, 6.0), hover(Target::FlyoutTheme));
            }
            text(
                r,
                if app.light { "\u{E708}" } else { "\u{E706}" },
                &f.icon,
                &b.text2,
                theme_x1 + 9.0,
                footer_y + 9.0,
                16.0,
                22.0,
            );
            if hover(Target::FlyoutReset) > 0.01 {
                hover_fill(
                    ctx,
                    b,
                    rr(refresh_x1, footer_y, gear_x1 - 6.0, footer_y + 34.0, 6.0),
                    hover(Target::FlyoutReset),
                );
            }
            text(
                r,
                "\u{E777}",
                &f.icon,
                &b.text2,
                refresh_x1 + 9.0,
                footer_y + 9.0,
                16.0,
                22.0,
            );
            if hover(Target::FlyoutSettings) > 0.01 {
                hover_fill(
                    ctx,
                    b,
                    rr(gear_x1, footer_y, w - FLYOUT_PAD, footer_y + 34.0, 6.0),
                    hover(Target::FlyoutSettings),
                );
            }
            text(
                r,
                "\u{E713}",
                &f.icon,
                &b.text2,
                gear_x1 + 9.0,
                footer_y + 9.0,
                16.0,
                22.0,
            );

        }
        let _ = r.end();
    });
}

// ------------------------------------------------------------- locksmith --

/// Geometry of the file-locksmith page, in DIP. The page lives inside the
/// settings content pane (right of the sidebar), not in the whole window.
struct LockLayout {
    choose_file: (f32, f32, f32, f32),
    choose_folder: (f32, f32, f32, f32),
    refresh: (f32, f32, f32, f32),
    path: (f32, f32, f32, f32),
    path_text_y: f32,
    message_y: f32,
    section_y: f32,
    list_top: f32,
    list_bottom: f32,
    hint_y: f32,
    row_heights: Vec<f32>,
    /// Content pane left/right edges shared with the settings rows.
    x0: f32,
    x1: f32,
}

fn lock_layout(w: f32, h: f32, app: &App) -> LockLayout {
    let (x0, x1) = content_x(w);
    // Header row: title/description on the left, the two pickers on the right.
    let choose_folder = (x1 - 96.0, PAGE_TITLE_Y, x1, PAGE_TITLE_Y + LOCK_BUTTON_H);
    let choose_file = (
        choose_folder.0 - 8.0 - 84.0,
        PAGE_TITLE_Y,
        choose_folder.0 - 8.0,
        PAGE_TITLE_Y + LOCK_BUTTON_H,
    );
    let section_y = 224.0;
    let refresh = (x1 - 26.0, section_y - 4.0, x1, section_y + 22.0);
    let list_top = 252.0;
    // Leave room for the bottom hint and the pinned status line.
    let list_bottom = (h - 72.0).max(list_top + LOCK_ROW);
    let hint_y = (h - 60.0).max(list_bottom + 2.0);

    let mut row_heights = Vec::new();
    if let Some(scan) = app.locksmith.as_ref() {
        row_heights.reserve(scan.holders.len());
        for (index, holder) in scan.holders.iter().enumerate() {
            let expanded = app.lock_expanded.get(index).copied().unwrap_or(false);
            let extra = if expanded {
                holder.handles.len() as f32 * LOCK_HANDLE_ROW
            } else {
                0.0
            };
            row_heights.push(LOCK_ROW + extra);
        }
    }
    LockLayout {
        choose_file,
        choose_folder,
        refresh,
        path: (x0, 140.0, x1, 196.0),
        path_text_y: 170.0,
        message_y: 201.0,
        section_y,
        list_top,
        list_bottom,
        hint_y,
        row_heights,
        x0,
        x1,
    }
}

/// Right-hand controls of one holder row: (`结束后重启` checkbox, `结束任务`
/// button). All rows share the same x positions.
fn lock_row_actions(right: f32, row_y: f32) -> ((f32, f32, f32, f32), (f32, f32, f32, f32)) {
    let end = (right - 12.0 - 84.0, row_y + 11.0, right - 12.0, row_y + 41.0);
    let label_x2 = end.0 - 10.0;
    let label_x1 = label_x2 - 64.0;
    let check = (label_x1 - 19.0, row_y + 19.0, label_x1 - 5.0, row_y + 33.0);
    (check, end)
}

fn lock_max_scroll(app: &App) -> f32 {
    let layout = lock_layout(app.main.size.0, app.main.size.1, app);
    let content: f32 = layout.row_heights.iter().sum();
    let viewport = (layout.list_bottom - layout.list_top).max(1.0);
    (content - viewport).max(0.0)
}

fn lock_hit(layout: &LockLayout, app: &App, x: f32, y: f32) -> Target {
    if inside(layout.choose_file, x, y) {
        return Target::LockChooseFile;
    }
    if inside(layout.choose_folder, x, y) {
        return Target::LockChooseFolder;
    }
    if inside(layout.refresh, x, y) {
        return Target::LockRefresh;
    }
    let Some(scan) = app.locksmith.as_ref() else {
        return Target::None;
    };
    let mut row_y = layout.list_top - app.lock_scroll;
    for (index, _) in scan.holders.iter().enumerate() {
        let block_h = layout.row_heights.get(index).copied().unwrap_or(LOCK_ROW);
        if y >= row_y
            && y < row_y + block_h
            && y >= layout.list_top
            && y < layout.list_bottom
            && x >= layout.x0
            && x <= layout.x1
        {
            let (check, end) = lock_row_actions(layout.x1, row_y);
            // The checkbox owns its label too, so the whole control is one hit
            // target instead of a 14 DIP square.
            let restart_hit = (check.0 - 4.0, check.1 - 4.0, end.0 - 10.0, check.3 + 4.0);
            if inside(end, x, y) {
                return Target::LockEndTask(index);
            }
            if inside(restart_hit, x, y) {
                return Target::LockRestart(index);
            }
            if y < row_y + LOCK_ROW {
                return Target::LockRow(index);
            }
            // Expanded handle lines are informative only.
            return Target::None;
        }
        row_y += block_h;
    }
    Target::None
}

/// Width of `value` in DIP, measured with DirectWrite so eliding long paths
/// follows the real glyph advances rather than a character-count guess.
fn measure_text(r: &Renderer, value: &str, format: &IDWriteTextFormat) -> f32 {
    let wide_value: Vec<u16> = value.encode_utf16().collect();
    if wide_value.is_empty() {
        return 0.0;
    }
    let Ok(layout) = (unsafe {
        r.dwrite
            .CreateTextLayout(&wide_value, format, 100_000.0, 100.0)
    }) else {
        return 0.0;
    };
    unsafe {
        let _ = layout.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
    }
    let mut metrics = DWRITE_TEXT_METRICS::default();
    if unsafe { layout.GetMetrics(&mut metrics) }.is_err() {
        return 0.0;
    }
    metrics.width
}

/// Clip `value` to `max_width` with a trailing ellipsis.
fn ellipsize(r: &Renderer, value: &str, format: &IDWriteTextFormat, max_width: f32) -> String {
    if max_width <= 0.0 {
        return String::new();
    }
    if measure_text(r, value, format) <= max_width {
        return value.to_string();
    }
    let chars: Vec<char> = value.chars().collect();
    let (mut low, mut high) = (0usize, chars.len());
    while low < high {
        let mid = (low + high + 1) / 2;
        let candidate: String = chars[..mid].iter().collect::<String>() + "…";
        if measure_text(r, &candidate, format) <= max_width {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    chars[..low].iter().collect::<String>() + "…"
}

fn paint_lock_row(
    ctx: &ID2D1DeviceContext,
    r: &Renderer,
    f: &Formats,
    b: &Brushes,
    app: &App,
    holder: &locksmith::Holder,
    index: usize,
    row_y: f32,
    layout: &LockLayout,
    block_h: f32,
) {
    let expanded = app.lock_expanded.get(index).copied().unwrap_or(false);
    let (x0, x1) = (layout.x0, layout.x1);

    let card = rr(x0, row_y + 3.0, x1, row_y + block_h - 3.0, 8.0);
    fill(ctx, card, &b.card);
    let row_hover = app.hover_amount(Target::LockRow(index));
    if row_hover > 0.001 {
        hover_fill(ctx, b, card, row_hover * 0.7);
    }

    // Expand chevron.
    text(
        r,
        if expanded { "\u{E70D}" } else { "\u{E76C}" },
        &f.icon,
        &b.text2,
        x0 + 10.0,
        row_y + 18.0,
        16.0,
        18.0,
    );

    // Process icon placeholder: tinted rounded square with the initial.
    let icon = (x0 + 32.0, row_y + 12.0, x0 + 60.0, row_y + 40.0);
    fill_color(
        ctx,
        b,
        rr(icon.0, icon.1, icon.2, icon.3, 8.0),
        rgba(b.accent_rgba.r, b.accent_rgba.g, b.accent_rgba.b, 0.16),
    );
    let initial = holder
        .name
        .chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "?".to_string());
    text(
        r,
        &initial,
        &f.center,
        &b.accent,
        icon.0,
        icon.1 + 4.0,
        icon.2 - icon.0,
        20.0,
    );

    let (check, end) = lock_row_actions(x1, row_y);
    let name_x = x0 + 72.0;
    let name_w = (check.0 - 12.0 - name_x).max(60.0);
    let name = ellipsize(r, &holder.name, &f.body, name_w);
    text(r, &name, &f.body, &b.text, name_x, row_y + 8.0, name_w, 20.0);
    text(
        r,
        &format!("PID {}", holder.pid),
        &f.caption,
        &b.text2,
        name_x,
        row_y + 29.0,
        name_w,
        16.0,
    );

    // "结束后重启" checkbox.
    let checked = app.lock_restart.get(index).copied().unwrap_or(false);
    let check_hover = app.hover_amount(Target::LockRestart(index));
    if check_hover > 0.001 {
        hover_fill(
            ctx,
            b,
            rr(check.0 - 4.0, check.1 - 4.0, check.2 + 4.0, check.3 + 4.0, 4.0),
            check_hover,
        );
    }
    let box_shape = rr(check.0, check.1, check.2, check.3, 4.0);
    let box_color = if checked {
        b.accent_rgba
    } else if app.light {
        rgba(1.0, 1.0, 1.0, 0.92)
    } else {
        rgba(1.0, 1.0, 1.0, 0.10)
    };
    fill_color(ctx, b, box_shape, box_color);
    stroke(ctx, box_shape, &b.stroke);
    if checked {
        // MDL2 CheckMark; the glyph box is wider than the square so it is
        // nudged up/left to sit centred on the fill.
        text(
            r,
            "\u{E73E}",
            &f.icon,
            &b.knob,
            check.0 - 2.0,
            check.1 - 2.0,
            18.0,
            18.0,
        );
    }
    text(
        r,
        "结束后重启",
        &f.caption,
        &b.text2,
        check.2 + 5.0,
        row_y + 18.0,
        64.0,
        16.0,
    );

    // "结束任务": an accent-less button surface with hover feedback.
    let end_shape = rr(end.0, end.1, end.2, end.3, 8.0);
    fill_color(
        ctx,
        b,
        end_shape,
        if app.light {
            rgba(0.0, 0.0, 0.0, 0.045)
        } else {
            rgba(1.0, 1.0, 1.0, 0.07)
        },
    );
    let end_hover = app.hover_amount(Target::LockEndTask(index));
    if end_hover > 0.001 {
        hover_fill(ctx, b, end_shape, end_hover);
    }
    stroke(ctx, end_shape, &b.stroke);
    text(
        r,
        "结束任务",
        &f.center,
        &b.text,
        end.0,
        end.1 + (end.3 - end.1 - 18.0) / 2.0,
        end.2 - end.0,
        18.0,
    );

    // Expanded handle paths sit under the row body.
    if expanded {
        let handle_x = x0 + 72.0;
        let handle_w = (x1 - 12.0 - handle_x).max(80.0);
        for (offset, handle) in holder.handles.iter().enumerate() {
            let line = format!("· {}：{}", handle.kind, handle.path);
            let shown = ellipsize(r, &line, &f.caption, handle_w);
            text(
                r,
                &shown,
                &f.caption,
                &b.text2,
                handle_x,
                row_y + LOCK_ROW + offset as f32 * LOCK_HANDLE_ROW + 3.0,
                handle_w,
                16.0,
            );
        }
    }
}

fn paint_locksmith(
    ctx: &ID2D1DeviceContext,
    r: &Renderer,
    f: &Formats,
    b: &Brushes,
    app: &App,
    layout: &LockLayout,
) {
    // Entering the page always creates a scan, but stay defensive so a first
    // frame can never panic.
    let empty;
    let scan = match app.locksmith.as_ref() {
        Some(scan) => scan,
        None => {
            empty = locksmith::Scan::default();
            &empty
        }
    };
    let hover = |target: Target| app.hover_amount(target);
    let (x0, x1) = (layout.x0, layout.x1);
    let (title, description) = page_heading(Page::Locksmith);

    text(r, title, &f.heading, &b.text, x0, PAGE_TITLE_Y, 300.0, 22.0);
    text(
        r,
        description,
        &f.caption,
        &b.text2,
        x0,
        PAGE_DESC_Y,
        (layout.choose_file.0 - x0 - 16.0).max(120.0),
        18.0,
    );
    button(
        ctx,
        r,
        f,
        b,
        layout.choose_file,
        "选择文件",
        false,
        hover(Target::LockChooseFile),
    );
    button(
        ctx,
        r,
        f,
        b,
        layout.choose_folder,
        "选择文件夹",
        false,
        hover(Target::LockChooseFolder),
    );

    // Path card.
    let (pl, pt, pr, pb) = layout.path;
    let card = rr(pl, pt, pr, pb, 12.0);
    fill(ctx, card, &b.card);
    stroke(ctx, card, &b.stroke);
    text(r, "路径", &f.caption, &b.text2, pl + 18.0, pt + 10.0, 80.0, 16.0);
    let path_width = (pr - pl - 36.0).max(80.0);
    if app.lock_target.is_empty() {
        text(
            r,
            "尚未选择，点击右上角选择文件或文件夹",
            &f.body,
            &b.text2,
            pl + 18.0,
            layout.path_text_y,
            path_width,
            20.0,
        );
    } else {
        let shown = ellipsize(r, &app.lock_target, &f.body, path_width);
        text(
            r,
            &shown,
            &f.body,
            &b.text,
            pl + 18.0,
            layout.path_text_y,
            path_width,
            20.0,
        );
    }

    // Status / error line.
    if !app.lock_message.is_empty() {
        text(
            r,
            &app.lock_message,
            &f.caption,
            &b.text2,
            x0,
            layout.message_y,
            (x1 - x0).max(80.0),
            16.0,
        );
    }

    // Section header: title on the left, count plus refresh on the right.
    text(
        r,
        "占用进程",
        &f.body,
        &b.text,
        x0,
        layout.section_y,
        200.0,
        18.0,
    );
    let checking = app.lock_message == "正在检查…";
    let count = if checking {
        "正在检查…".to_string()
    } else if scan.denied > 0 {
        format!("共 {} 个进程 · {} 个无权限", scan.holders.len(), scan.denied)
    } else {
        format!("共 {} 个进程", scan.holders.len())
    };
    let count_x2 = layout.refresh.0 - 8.0;
    text(
        r,
        &count,
        &f.value,
        &b.text2,
        count_x2 - 220.0,
        layout.section_y,
        220.0,
        18.0,
    );
    icon_button(
        ctx,
        r,
        f,
        b,
        layout.refresh,
        "\u{E72C}",
        hover(Target::LockRefresh),
    );

    // Scrollable process list.
    let viewport = (layout.list_bottom - layout.list_top).max(1.0);
    let content: f32 = layout.row_heights.iter().sum();
    let max_scroll = (content - viewport).max(0.0);
    let clip = D2D_RECT_F {
        left: x0,
        top: layout.list_top,
        right: x1,
        bottom: layout.list_bottom,
    };
    unsafe {
        let _ = ctx.PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
    }

    if scan.holders.is_empty() {
        let empty = if !scan.error.is_empty() {
            scan.error.clone()
        } else if app.lock_target.is_empty() {
            "选择文件或文件夹以查看占用情况".to_string()
        } else {
            "没有进程正在使用这个路径".to_string()
        };
        text(
            r,
            &empty,
            &f.center,
            &b.text2,
            x0,
            layout.list_top + (viewport - 20.0) * 0.5,
            (x1 - x0).max(80.0),
            20.0,
        );
    }

    let mut row_y = layout.list_top - app.lock_scroll;
    for (index, holder) in scan.holders.iter().enumerate() {
        let block_h = layout.row_heights.get(index).copied().unwrap_or(LOCK_ROW);
        if row_y + block_h > layout.list_top && row_y < layout.list_bottom {
            paint_lock_row(ctx, r, f, b, app, holder, index, row_y, layout, block_h);
        }
        row_y += block_h;
    }

    unsafe {
        let _ = ctx.PopAxisAlignedClip();
    }

    // Thin scrollbar while the list overflows, in the right page padding.
    if max_scroll > 0.0 {
        let track_x1 = x1 + 2.0;
        let track_x2 = x1 + 6.0;
        fill(
            ctx,
            rr(track_x1, layout.list_top, track_x2, layout.list_bottom, 1.5),
            &b.track,
        );
        let ratio = (viewport / content).clamp(0.0, 1.0);
        let thumb_h = (viewport * ratio).clamp(28.0, viewport);
        let t = (app.lock_scroll / max_scroll).clamp(0.0, 1.0);
        let thumb_y = layout.list_top + t * (viewport - thumb_h);
        let color = if app.light {
            rgba(0.0, 0.0, 0.0, 0.30)
        } else {
            rgba(1.0, 1.0, 1.0, 0.32)
        };
        fill_color(
            ctx,
            b,
            rr(track_x1, thumb_y, track_x2, thumb_y + thumb_h, 1.5),
            color,
        );
    }

    // Bottom hint, just above the pinned status line.
    text(
        r,
        "提示：结束任务只应在确认对方没有未保存内容时使用。",
        &f.caption,
        &b.text2,
        x0,
        layout.hint_y,
        (x1 - x0).max(80.0),
        18.0,
    );
}




enum LockAction {
    ChooseFile,
    ChooseFolder,
    Refresh,
    EndTask(usize),
}

/// Enter the page, paint one frame, then run the scan. Returns the target that
/// was scanned so the caller can log it.
fn open_locksmith(target: Option<String>) {
    let hwnd = APP.with(|slot| {
        let Ok(mut guard) = slot.try_borrow_mut() else { return None };
        let Some(app) = guard.as_mut() else { return None };
        if let Some(path) = target {
            app.lock_target = path;
            app.lock_scroll = 0.0;
        }
        app.page = Page::Locksmith;
        app.locksmith = Some(locksmith::Scan::default());
        app.lock_expanded.clear();
        app.lock_restart.clear();
        app.lock_scroll = 0.0;
        app.lock_message = if app.lock_target.trim().is_empty() {
            String::new()
        } else {
            "正在检查…".to_string()
        };
        unsafe {
            let _ = ShowWindow(app.main.hwnd, SW_SHOW);
            if IsIconic(app.main.hwnd).as_bool() {
                let _ = ShowWindow(app.main.hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(app.main.hwnd);
            let _ = InvalidateRect(Some(app.main.hwnd), None, false);
        }
        Some(app.main.hwnd)
    });
    let Some(hwnd) = hwnd else { return };

    // Paint the "checking" frame before the synchronous scan blocks the UI
    // thread, so the page never looks unresponsive.
    unsafe {
        let _ = UpdateWindow(hwnd);
    }
    let target = APP.with(|slot| {
        slot.try_borrow()
            .ok()
            .and_then(|guard| guard.as_ref().map(|app| app.lock_target.clone()))
            .unwrap_or_default()
    });
    let scan = if target.trim().is_empty() {
        locksmith::Scan::default()
    } else {
        locksmith::find_holders(std::path::Path::new(&target))
    };
    APP.with(|slot| {
        let Ok(mut guard) = slot.try_borrow_mut() else { return };
        let Some(app) = guard.as_mut() else { return };
        app.lock_expanded = vec![false; scan.holders.len()];
        app.lock_restart = vec![false; scan.holders.len()];
        app.locksmith = Some(scan);
        app.lock_scroll = 0.0;
        app.lock_message.clear();
        unsafe {
            let _ = InvalidateRect(Some(app.main.hwnd), None, false);
        }
    });
    log(&format!("locksmith: opened for {target}"));
}

/// Re-run the scan for the current path (header refresh icon / after ending a
/// task).
fn refresh_locksmith() {
    let target = APP.with(|slot| {
        slot.try_borrow()
            .ok()
            .and_then(|guard| guard.as_ref().map(|app| app.lock_target.clone()))
            .unwrap_or_default()
    });
    if target.trim().is_empty() {
        APP.with(|slot| {
            let Ok(mut guard) = slot.try_borrow_mut() else { return };
            let Some(app) = guard.as_mut() else { return };
            app.lock_message = "请先选择文件或文件夹".to_string();
            unsafe {
                let _ = InvalidateRect(Some(app.main.hwnd), None, false);
            }
        });
        return;
    }
    open_locksmith(Some(target));
}

/// Pick a file or folder with the shell dialog (`IFileOpenDialog`).
fn choose_lock_path(folders: bool) -> Result<Option<String>, String> {
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(
            &FileOpenDialog,
            None::<&windows::core::IUnknown>,
            CLSCTX_INPROC_SERVER,
        )
        .map_err(|error| format!("{error}"))?;
        let mut options = FOS_FORCEFILESYSTEM;
        if folders {
            options = options | FOS_PICKFOLDERS;
        }
        dialog
            .SetOptions(options)
            .map_err(|error| format!("{error}"))?;
        match dialog.Show(None) {
            Ok(()) => {}
            // 0x800704C7 = HRESULT_FROM_WIN32(ERROR_CANCELLED): the user closed
            // the dialog, which is not an error worth reporting.
            Err(error) if error.code().0 as u32 == 0x8007_04C7 => return Ok(None),
            Err(error) => return Err(format!("{error}")),
        }
        let item: IShellItem = dialog.GetResult().map_err(|error| format!("{error}"))?;
        let name = item
            .GetDisplayName(SIGDN_FILESYSPATH)
            .map_err(|error| format!("{error}"))?;
        if name.is_null() {
            return Ok(None);
        }
        let path = String::from_utf16_lossy(name.as_wide());
        CoTaskMemFree(Some(name.0 as *const core::ffi::c_void));
        Ok(Some(path))
    }
}

fn pick_lock_target(folders: bool) {
    match choose_lock_path(folders) {
        Ok(Some(path)) => {
            log(&format!("locksmith: picked {path}"));
            open_locksmith(Some(path));
        }
        Ok(None) => {}
        Err(error) => {
            log(&format!("locksmith: file dialog failed: {error}"));
            APP.with(|slot| {
                let Ok(mut guard) = slot.try_borrow_mut() else { return };
                let Some(app) = guard.as_mut() else { return };
                app.lock_message = format!("无法打开选择窗口：{error}");
                unsafe {
                    let _ = InvalidateRect(Some(app.main.hwnd), None, false);
                }
            });
        }
    }
}

fn end_lock_task(index: usize) {
    let mut message = String::new();
    APP.with(|slot| {
        let Ok(mut guard) = slot.try_borrow_mut() else { return };
        let Some(app) = guard.as_mut() else { return };
        let Some(holder) = app
            .locksmith
            .as_ref()
            .and_then(|scan| scan.holders.get(index))
            .cloned()
        else {
            return;
        };
        let restart = app.lock_restart.get(index).copied().unwrap_or(false);
        match locksmith::end_process(holder.pid) {
            Ok(()) => {
                if restart {
                    // Give Windows a moment to tear the process down before
                    // relaunching its exe; ending is synchronous for the caller
                    // but the image lock is released asynchronously.
                    std::thread::sleep(Duration::from_millis(120));
                    match locksmith::restart_process(&holder.exe, &holder.command_line) {
                        Ok(()) => message = format!("已结束并重启 {}", holder.name),
                        Err(error) => {
                            message = format!("已结束 {}，但重启失败：{error}", holder.name)
                        }
                    }
                } else {
                    message = format!("已结束 {}", holder.name);
                }
                // Refresh the row list from the live process table.
                let target = app.lock_target.clone();
                let scan = locksmith::find_holders(std::path::Path::new(&target));
                app.lock_expanded = vec![false; scan.holders.len()];
                app.lock_restart = vec![false; scan.holders.len()];
                app.locksmith = Some(scan);
                app.lock_scroll = app.lock_scroll.clamp(0.0, lock_max_scroll(app));
            }
            Err(error) => message = format!("结束 {} 失败：{error}", holder.name),
        }
        app.lock_message = message.clone();
        unsafe {
            let _ = InvalidateRect(Some(app.main.hwnd), None, false);
        }
    });
    log(&format!("locksmith: {message}"));
}

fn toggle_lock_restart(app: &mut App, index: usize) {
    if let Some(flag) = app.lock_restart.get_mut(index) {
        *flag = !*flag;
    }
}

fn toggle_lock_row(app: &mut App, index: usize) {
    if let Some(flag) = app.lock_expanded.get_mut(index) {
        *flag = !*flag;
    }
    app.lock_scroll = app.lock_scroll.clamp(0.0, lock_max_scroll(app));
}

fn run_lock_action(action: LockAction) {
    match action {
        LockAction::ChooseFile => pick_lock_target(false),
        LockAction::ChooseFolder => pick_lock_target(true),
        LockAction::Refresh => refresh_locksmith(),
        LockAction::EndTask(index) => end_lock_task(index),
    }
}

/// Open a URL or folder with the shell (`ShellExecuteW`); failures are logged
/// instead of raising a dialog, and never block the paint thread.
fn shell_open(target: &str) {
    let operation = wide("open");
    let file = wide(target);
    let result = unsafe {
        windows::Win32::UI::Shell::ShellExecuteW(
            None,
            windows::core::PCWSTR(operation.as_ptr()),
            windows::core::PCWSTR(file.as_ptr()),
            windows::core::PCWSTR::null(),
            windows::core::PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    // ShellExecuteW returns a value > 32 on success (HINSTANCE is an int cast).
    if result.0 as isize <= 32 {
        log(&format!(
            "ShellExecuteW failed for {target}: code {}",
            result.0 as isize
        ));
    }
}

fn open_project_repo() {
    shell_open("https://github.com/RaPluma/lumina");
    log("about: opened the GitHub repository");
}

/// Open the folder that holds the executable (and therefore lumina.json).
fn open_config_folder() {
    let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(|dir| dir.to_path_buf()))
    else {
        log("about: cannot resolve the executable directory");
        return;
    };
    shell_open(&dir.display().to_string());
    log(&format!("about: opened {}", dir.display()));
}

/// Wheel scrolling for the locksmith list (`WM_MOUSEWHEEL` on the main window).
fn main_wheel(wparam: WPARAM) {
    let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as i32;
    if delta == 0 {
        return;
    }
    let mut moved = false;
    APP.with(|slot| {
        let Ok(mut guard) = slot.try_borrow_mut() else { return };
        let Some(app) = guard.as_mut() else { return };
        if app.page != Page::Locksmith || app.locksmith.is_none() {
            return;
        }
        let max_scroll = lock_max_scroll(app);
        if max_scroll <= 0.0 {
            return;
        }
        let next = (app.lock_scroll - delta as f32 / 120.0 * LOCK_WHEEL_STEP)
            .clamp(0.0, max_scroll);
        if (next - app.lock_scroll).abs() > 0.01 {
            app.lock_scroll = next;
            moved = true;
        }
    });
    if moved {
        let main = HWND(MAIN_HWND.load(Ordering::Relaxed) as *mut core::ffi::c_void);
        unsafe {
            let _ = InvalidateRect(Some(main), None, false);
        }
    }
}

/// Decode the UTF-16 path carried by a `WM_COPYDATA` message.
unsafe fn lock_path_from_copy_data(lparam: LPARAM) -> Option<String> {
    let data = lparam.0 as *const CopyData;
    if data.is_null() {
        return None;
    }
    let data = unsafe { &*data };
    if data.dw_data != COPYDATA_LOCKSMITH || data.lp_data.is_null() || data.cb_data < 2 {
        return None;
    }
    let units = data.cb_data as usize / 2;
    let buffer = unsafe { std::slice::from_raw_parts(data.lp_data as *const u16, units) };
    let path = String::from_utf16_lossy(buffer);
    Some(path.trim_end_matches('\0').to_string())
}

// -------------------------------------------------- Explorer integration --

fn registry_string(subkey: &str, name: Option<&str>) -> Option<String> {
    let subkey_w = wide(subkey);
    let name_w = name.map(wide);
    let name_ptr = name_w
        .as_ref()
        .map(|value| windows::core::PCWSTR(value.as_ptr()))
        .unwrap_or_else(windows::core::PCWSTR::null);
    let mut buffer = vec![0u16; 4096];
    let mut size = (buffer.len() * 2) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            windows::core::PCWSTR(subkey_w.as_ptr()),
            name_ptr,
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr() as *mut core::ffi::c_void),
            Some(&mut size),
        )
    };
    if status.0 != 0 || size < 2 {
        return None;
    }
    let chars = (size as usize / 2).saturating_sub(1).min(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..chars]))
}

/// Write one `REG_SZ` only when the stored value differs (or is missing).
fn ensure_registry_value(subkey: &str, name: Option<&str>, value: &str) {
    if registry_string(subkey, name).as_deref() == Some(value) {
        return;
    }
    let subkey_w = wide(subkey);
    let mut key = HKEY::default();
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            windows::core::PCWSTR(subkey_w.as_ptr()),
            None,
            windows::core::PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_QUERY_VALUE | KEY_SET_VALUE,
            None,
            &mut key,
            None,
        )
    };
    if status.0 != 0 {
        log(&format!("context menu: cannot create {subkey} ({})", status.0));
        return;
    }
    let name_w = name.map(wide);
    let name_ptr = name_w
        .as_ref()
        .map(|value| windows::core::PCWSTR(value.as_ptr()))
        .unwrap_or_else(windows::core::PCWSTR::null);
    let data: Vec<u8> = wide(value)
        .iter()
        .flat_map(|unit| unit.to_ne_bytes())
        .collect();
    let status = unsafe { RegSetValueExW(key, name_ptr, None, REG_SZ, Some(data.as_slice())) };
    unsafe {
        let _ = RegCloseKey(key);
    }
    if status.0 != 0 {
        log(&format!("context menu: cannot write {subkey} ({})", status.0));
    }
}

/// Register "用 Lumina 查看占用" on files and folders under HKCU (no admin).
/// Runs on every launch but only writes values that are missing or stale.
fn register_context_menu() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let exe = exe.display().to_string();
    // A padlock drawn by the same procedural renderer as the app icon keeps the
    // verb recognisable and matches Lumina's palette. Fall back to the exe icon
    // if the directory is not writable.
    let icon = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(|dir| dir.to_path_buf()))
        .and_then(|dir| icon::write_locksmith_ico(&dir))
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| exe.clone());
    let command_file = format!("\"{exe}\" --locksmith \"%1\"");
    let command_background = format!("\"{exe}\" --locksmith \"%V\"");
    let entries: [(&str, &str); 3] = [
        (
            r"Software\Classes\*\shell\LuminaLocksmith",
            command_file.as_str(),
        ),
        (
            r"Software\Classes\Directory\shell\LuminaLocksmith",
            command_file.as_str(),
        ),
        (
            r"Software\Classes\Directory\Background\shell\LuminaLocksmith",
            command_background.as_str(),
        ),
    ];
    for (key, command) in entries {
        ensure_registry_value(key, None, "用 Lumina 查看占用");
        ensure_registry_value(key, Some("Icon"), &icon);
        ensure_registry_value(&format!("{key}\\command"), None, command);
    }
}

// -------------------------------------------------------------------- tests --

fn selftest() -> BoxResult<()> {
    let mut failures = 0usize;
    let mut check = |name: &str, ok: bool, detail: &str| {
        if ok {
            log(&format!("selftest OK   {name} {detail}"));
        } else {
            failures += 1;
            log(&format!("selftest FAIL {name} {detail}"));
        }
    };

    let (cfg, warning) = Config::load();
    check("config-load", warning.is_none(), &format!("{:?}", warning));
    check(
        "config-debounce",
        cfg.display.debounce_ms >= 40 && cfg.display.debounce_internal_ms <= cfg.display.debounce_ms,
        &format!(
            "{}ms / {}ms",
            cfg.display.debounce_ms, cfg.display.debounce_internal_ms
        ),
    );

    let (sunrise, sunset) = theme::today_bounds(&cfg);
    check(
        "theme-bounds",
        sunrise < 1440 && sunset < 1440,
        &format!("{}..{}", format_hhmm(sunrise), format_hhmm(sunset)),
    );
    let day_light = theme::should_be_light(12 * 60, 6 * 60, 19 * 60);
    check("theme-day", day_light, "12:00 with 06:00..19:00 is light");
    let night_dark = !theme::should_be_light(23 * 60, 6 * 60, 19 * 60);
    check("theme-night", night_dark, "23:00 with 06:00..19:00 is dark");
    let (boundary, wait) = theme::next_boundary(theme::now_minutes(), sunrise, sunset);
    check(
        "theme-next-boundary",
        wait <= 1440 && boundary < 1440,
        &format!("{}({wait}m)", format_hhmm(boundary)),
    );

    let round = parse_hhmm(&format_hhmm(23 * 60 + 45));
    check("time-roundtrip", round == Some(23 * 60 + 45), &format!("{round:?}"));

    let pixels = icon::render_premul_bgra(32);
    let alpha_sum: u32 = pixels.chunks_exact(4).map(|p| p[3] as u32).sum();
    check(
        "icon-rgba",
        pixels.len() == 32 * 32 * 4 && alpha_sum > 0,
        &format!("{} bytes, alpha {alpha_sum}", pixels.len()),
    );

    let displays = display::enumerate();
    check("display-enumerate", !displays.is_empty(), &format!("{} found", displays.len()));

    let audio_devices = audio::enumerate();
    check("audio-enumerate", !audio_devices.is_empty(), &format!("{} found", audio_devices.len()));

    let status = theme::status_line(&cfg);
    check("status-line", !status.is_empty(), &status);

    if failures == 0 {
        log("selftest PASSED");
        Ok(())
    } else {
        Err(format!("selftest failed: {failures} check(s)").into())
    }
}

/// Real end-to-end check: flip the system theme, confirm the registry moved,
/// then put it back exactly as it was.
fn theme_roundtrip_test() -> BoxResult<()> {
    let before = theme::current_is_light().ok_or("读取当前主题失败")?;
    log(&format!("theme-test: before = {}", if before { "light" } else { "dark" }));

    theme::apply_colors(!before).map_err(|e| format!("切到目标主题失败: {e}"))?;
    std::thread::sleep(std::time::Duration::from_millis(400));
    let flipped = theme::current_is_light().unwrap_or(before);
    log(&format!("theme-test: after flip = {}", if flipped { "light" } else { "dark" }));

    theme::apply_colors(before).map_err(|e| format!("恢复主题失败: {e}"))?;
    std::thread::sleep(std::time::Duration::from_millis(400));
    let restored = theme::current_is_light().unwrap_or(!before);
    log(&format!("theme-test: restored = {}", if restored { "light" } else { "dark" }));

    if flipped == !before && restored == before {
        log("theme-test PASSED");
        Ok(())
    } else {
        Err("theme-test failed".into())
    }
}

fn display_test() -> BoxResult<()> {
    let displays = display::enumerate();
    log(&format!("display-test: {} display(s)", displays.len()));
    for (i, d) in displays.iter().enumerate() {
        let percent = d.percent();
        log(&format!(
            "display-test #{i}: {} brightness={:?} ddc={}",
            d.name,
            percent,
            d.supports_brightness()
        ));
    }
    if displays.is_empty() {
        return Err("no displays found".into());
    }
    Ok(())
}

fn audio_test() -> BoxResult<()> {
    let devices = audio::enumerate();
    log(&format!("audio-test: {} output(s)", devices.len()));
    for (i, d) in devices.iter().enumerate() {
        log(&format!(
            "audio-test #{i}: {} default={}",
            d.name, d.is_default
        ));
    }
    Ok(())
}

fn hide_flyout() {
    let mut immediate = false;
    APP.with(|slot| {
        let Ok(mut guard) = slot.try_borrow_mut() else { return };
        let Some(app) = guard.as_mut() else { return };
        if !app.flyout_visible || app.flyout_closing {
            return;
        }
        if animations_enabled() {
            app.flyout_closing = true;
            app.flyout_close_started = Some(Instant::now());
            app.dragging = None;
            ensure_anim();
        } else {
            immediate = true;
        }
    });
    if immediate {
        finish_hide_flyout();
    }
}

/// Commit an animated dismiss: hide the window and reset the visual state so
/// the next open starts from a clean slate.
fn finish_hide_flyout() {
    APP.with(|slot| {
        let Ok(mut g) = slot.try_borrow_mut() else { return };
        let Some(app) = g.as_mut() else { return };
        unsafe {
            let _ = ShowWindow(app.flyout.hwnd, SW_HIDE);
        }
        if let Some(r) = app.flyout.renderer.as_mut() {
            r.set_visual_opacity(1.0);
        }
        app.flyout_visible = false;
        app.flyout_closing = false;
        app.flyout_close_started = None;
        app.flyout_fading = false;
        app.flyout_anim = 1.0;
        app.flyout_started = None;
        app.dragging = None;
    });
}

fn toggle_flyout() {
    
    let visible = APP.with(|slot| {
        slot.try_borrow()
            .ok()
.and_then(|g| g.as_ref().map(|a| a.flyout_visible && !a.flyout_closing))
            .unwrap_or(false)
    });
    if visible {
        hide_flyout();
    } else {
        show_flyout();
    }
}

/// Status line, extended while a manual pick is in effect.
fn status_text(app: &App) -> String {
    // While a manual pick is active, show a short override line instead of the
    // full schedule sentence: the caption layout clips long strings.
    if let Some((_, end)) = app.override_window {
        let light = theme::current_is_light().unwrap_or(false);
        return format!(
            "手动模式 · 当前{} · {} 恢复自动（日出 {} · 日落 {}）",
            if light { "浅色" } else { "深色" },
            format_hhmm(end),
            format_hhmm(theme::today_bounds(&app.cfg).0),
            format_hhmm(theme::today_bounds(&app.cfg).1),
        );
    }
    theme::status_line(&app.cfg)
}

fn apply_theme_now() {
    let mut message = String::new();
    APP.with(|slot| {
        let Ok(mut g) = slot.try_borrow_mut() else { return };
        let Some(app) = g.as_mut() else { return };
        let target = !theme::current_is_light().unwrap_or(false);
        match theme::apply(&app.cfg, target) {
            Ok(()) => {
                if app.cfg.theme.dry_run {
                    message.push_str("（演练模式，未改动系统）");
                }
                app.last_applied = Some(target);
                // A manual pick wins until the next scheduled boundary.
                let now = theme::now_minutes();
                let (sunrise, sunset) = theme::today_bounds(&app.cfg);
                let (boundary, _) = theme::next_boundary(now, sunrise, sunset);
                app.override_window = Some((now, boundary));
                message = format!(
                    "手动切换到{}，{} 恢复自动",
                    if target { "浅色" } else { "深色" },
                    format_hhmm(boundary)
                );
            }
            Err(e) => message = format!("切换失败：{e}"),
        }
            // No toast: the highlighted row itself shows which output is live.
        app.status = status_text(app);
    });
    log(&format!("theme: {message}"));
    refresh_look();
}

fn refresh_look() {
    let light = theme::current_is_light().unwrap_or(false);
    let mut changed = false;
    APP.with(|slot| {
        let Ok(mut g) = slot.try_borrow_mut() else { return };
        let Some(app) = g.as_mut() else { return };
        if app.light != light {
            app.light = light;
            app.main.formats = None;
            app.main.brushes = None;
            app.flyout.formats = None;
            app.flyout.brushes = None;
            unsafe {
                apply_backdrop(app.main.hwnd, light);
                apply_backdrop(app.flyout.hwnd, light);
            }
            changed = true;
        }
        app.status = status_text(app);
    });
    let main = HWND(MAIN_HWND.load(Ordering::Relaxed) as *mut core::ffi::c_void);
    let fly = HWND(FLYOUT_HWND.load(Ordering::Relaxed) as *mut core::ffi::c_void);
    unsafe {
        let _ = InvalidateRect(Some(main), None, false);
        let _ = InvalidateRect(Some(fly), None, false);
    }
    if changed {
        log(&format!(
            "look refreshed -> {}",
            if light { "light" } else { "dark" }
        ));
    }
}

/// Pulse gates its motion on the system "show animations" preference
/// (`motion::SystemAnimationsEnabled()`); mirror that so reduced-motion users
/// get instant transitions.
fn animations_enabled() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION};
    let mut enabled: i32 = 1;
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut enabled as *mut i32 as *mut core::ffi::c_void),
            Default::default(),
        )
    };
    ok.is_ok() && enabled != 0
}

fn ensure_anim() {
    pump::arm(true);
}

fn stop_anim() {
    pump::arm(false);
}

/// Advances every tween and moves/fades the flyout while it opens.
fn anim_tick() {
    let mut hide_after_anim = false;
    let mut busy = false;
    let mut flyout: Option<(i32, i32, i32, i32, f32)> = None;
    APP.with(|slot| {
        let Ok(mut g) = slot.try_borrow_mut() else { return };
        let Some(app) = g.as_mut() else { return };
        // Hover and switch run as time-based tweens (Pulse MotionSpec), so a
        // dropped frame never changes how long they take.
        // Anything that is no longer hovered must settle back to zero even if
        // the leave event never arrived; otherwise highlights stick around.
        let hovered = app.hover;
        for (target, tween) in app.hover_prog.iter_mut() {
            if *target != hovered && tween.to > 0.0 {
                *tween = Tween::new(tween.value(), 0.0, HOVER);
            }
            if !tween.done() {
                busy = true;
            }
        }
        for (_, tween) in app.press_prog.iter() {
            if !tween.done() {
                busy = true;
            }
        }
        if !app.switch_tween.done() {
            busy = true;
        }
        if !app.enabled_tween.done() {
            busy = true;
        }
        if !app.mode_slide.done() || !app.apply_slide.done() {
            busy = true;
        }

        if app.flyout_visible {
            if app.flyout_closing {
                // Dismiss: 140 ms ease-in bezier, fading while sliding the panel
                // down by the same 8 DIP the open animation travels.
                let elapsed = app
                    .flyout_close_started
                    .map(|t| t.elapsed())
                    .unwrap_or(Duration::from_secs(1));
                let eased = FLYOUT_CLOSE.progress(elapsed);
                if let Some(r) = app.flyout.renderer.as_mut() {
                    r.set_visual_opacity((1.0 - eased).clamp(0.0, 1.0));
                }
                let dpi = app.flyout.dpi;
                let offset = (eased * MENU_TRAVEL_DIP * dpi) as i32;
                let (x, y, w, h) = app.flyout_base;
                flyout = Some((x, y + offset, w, h, 1.0 - eased));
                if FLYOUT_CLOSE.finished(elapsed) {
                    hide_after_anim = true;
                } else {
                    busy = true;
                }
            } else if app.flyout_anim < 0.999 {
                let elapsed = app
                    .flyout_started
                    .map(|t| t.elapsed().as_secs_f32())
                    .unwrap_or(1.0);
                // Open: 200 ms cubic-bezier(0.1, 0.9, 0.2, 1.0) over an 8 DIP
                // travel while fading in.
                let eased = FLYOUT.progress(Duration::from_secs_f32(elapsed));
                let linear = (elapsed * 1000.0 / FLYOUT.duration_ms).clamp(0.0, 1.0);
                app.flyout_anim = eased;
                if let Some(r) = app.flyout.renderer.as_mut() {
                    r.set_visual_opacity(eased);
                }
                busy = linear < 1.0;
                let dpi = app.flyout.dpi;
                let offset = ((1.0 - eased) * MENU_TRAVEL_DIP * dpi) as i32;
                let (x, y, w, h) = app.flyout_base;
                flyout = Some((x, y + offset, w, h, eased));
            }
        }

        if let Some((_, started)) = &app.toast {
            if started.elapsed() < Duration::from_secs(9) {
                busy = true;
            }
        }
    });

    if let Some((x, y, w, h, _alpha)) = flyout {
        let fly = HWND(FLYOUT_HWND.load(Ordering::Relaxed) as *mut core::ffi::c_void);
        unsafe {
            let _ = SetWindowPos(fly, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE);
        }
    }

    if hide_after_anim {
        finish_hide_flyout();
    }

    if busy {
        let main = HWND(MAIN_HWND.load(Ordering::Relaxed) as *mut core::ffi::c_void);
        let fly = HWND(FLYOUT_HWND.load(Ordering::Relaxed) as *mut core::ffi::c_void);
        unsafe {
            let _ = InvalidateRect(Some(main), None, false);
            let _ = InvalidateRect(Some(fly), None, false);
        }
    }
    if busy {
        ensure_anim();
    } else {
        stop_anim();
    }
}

fn tick() {    let mut due = false;
    let mut target = false;
    APP.with(|slot| {
        let Ok(mut g) = slot.try_borrow_mut() else { return };
        let Some(app) = g.as_mut() else { return };
        let (sunrise, sunset) = theme::today_bounds(&app.cfg);
        if !app.cfg.theme.enabled {
            app.status = status_text(app);
            return;
        }
        // Respect a manual pick until its schedule boundary arrives.
        let now = theme::now_minutes();
        if let Some((start, end)) = app.override_window {
            if theme::in_window(now, start, end) {
                app.status = status_text(app);
                return;
            }
            log("manual override ended; schedule resumes");
            app.override_window = None;
        }

        let desired = theme::should_be_light(now, sunrise, sunset);
        let current = theme::current_is_light().unwrap_or(!desired);
        app.status = status_text(app);
        if desired != current && app.last_applied != Some(desired) {
            due = true;
            target = desired;
        }
    });
    if due {
        if let Ok(()) = APP.with(|slot| {
            let Ok(mut g) = slot.try_borrow_mut() else { return Ok(()) };
            let Some(app) = g.as_mut() else { return Ok(()) };
            let res = theme::apply(&app.cfg, target);
            if res.is_ok() {
                app.last_applied = Some(target);
            }
            res
        }) {
            log(&format!("scheduled switch -> {}", if target { "light" } else { "dark" }));
        }
        APP.with(|slot| {
            if let Ok(mut g) = slot.try_borrow_mut() {
                if let Some(app) = g.as_mut() {
                    app.status = status_text(app);
                }
            }
        });
    }
    refresh_look();
}

fn set_autostart(enable: bool) {
    let path = std::env::current_exe().ok();
    let run_key = HSTRING::from(r"Software\Microsoft\Windows\CurrentVersion\Run");
    let name = HSTRING::from("Lumina");
    unsafe {
        if enable {
            if let Some(path) = path {
                let mut wide: Vec<u16> = format!("\"{}\"", path.display()).encode_utf16().collect();
                wide.push(0);
                let _ = RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    windows::core::PCWSTR(run_key.as_ptr()),
                    windows::core::PCWSTR(name.as_ptr()),
                    REG_SZ.0,
                    Some(wide.as_ptr() as *const core::ffi::c_void),
                    (wide.len() * 2) as u32,
                );
            }
        } else {
            let _ = RegDeleteValueW(
                HKEY_CURRENT_USER,
                windows::core::PCWSTR(name.as_ptr()),
            );
        }
    }
    log(&format!("autostart = {enable}"));
}

fn save_config() {
    APP.with(|slot| {
        if let Ok(g) = slot.try_borrow() {
            if let Some(app) = g.as_ref() {
                if let Err(e) = app.cfg.save() {
                    log(&format!("config save failed: {e}"));
                }
            }
        }
    });
}

// ------------------------------------------------------------------ wndproc --

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY_CLICK => {
            toggle_flyout();
            return LRESULT(0);
        }
        WM_TRAY_SETTINGS => {
            open_settings();
            return LRESULT(0);
        }
        WM_TRAY_LOCKSMITH => {
            // Keep whatever path is already selected; only re-scan when the
            // page is entered for the first time.
            open_locksmith(None);
            return LRESULT(0);
        }
        WM_COPYDATA => {
            // A second launch forwarded `--locksmith <path>` to this instance.
            if let Some(path) = unsafe { lock_path_from_copy_data(lparam) } {
                let ready = APP.with(|slot| {
                    slot.try_borrow()
                        .map(|guard| guard.is_some())
                        .unwrap_or(false)
                });
                if ready {
                    open_locksmith(Some(path));
                } else if let Ok(mut pending) = PENDING_LOCK_PATH.lock() {
                    *pending = Some(path);
                }
            }
            // TRUE: the message was handled and the sender may free its data.
            return LRESULT(1);
        }
        WM_TRAY_SWITCH => {
            apply_theme_now();
            return LRESULT(0);
        }
        WM_TRAY_QUIT => {
            quit();
            return LRESULT(0);
        }
        WM_TIMER if wparam.0 == HIDE_TIMER_ID => {
            unsafe {
                let _ = KillTimer(Some(hwnd), HIDE_TIMER_ID);
            }
            let still_unfocused = APP.with(|slot| {
                slot.try_borrow()
                    .ok()
                    .and_then(|g| g.as_ref().map(|a| a.flyout.hwnd))
                    .map(|fly| unsafe { GetForegroundWindow() } != fly)
                    .unwrap_or(false)
            });
            if still_unfocused {
                hide_flyout();
            }
            return LRESULT(0);
        }

        WM_TIMER if wparam.0 == TIMER_ID => {
            tick();
            return LRESULT(0);
        }
        WM_FRAME_PUMP => {
            pump::on_frame();
            anim_tick();
            return LRESULT(0);
        }
        WM_FLYOUT_HIDE_COMMIT => {
            APP.with(|slot| {
                let Ok(mut g) = slot.try_borrow_mut() else { return };
                if let Some(app) = g.as_mut() {
                    if app.flyout_fading {
                        unsafe {
                            let _ = ShowWindow(app.flyout.hwnd, SW_HIDE);
                        }
                        app.flyout_visible = false;
                        app.flyout_fading = false;
                        app.dragging = None;
                    }
                }
            });
            return LRESULT(0);
        }
        WM_HOTKEY if wparam.0 == HOTKEY_ID as usize => {
            apply_theme_now();
            return LRESULT(0);
        }

        WM_NCLBUTTONDOWN => {
            // With WS_CAPTION stripped USER32 no longer performs the caption
            // actions for us, so run them here; returning HTSTATUS codes from
            // WM_NCHITTEST keeps snap layouts working.
            let hit = wparam.0 as u32;
            if hit == HTCLOSE as u32 {
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                return LRESULT(0);
            }
            if hit == HTMAXBUTTON as u32 {
                let zoomed = unsafe { IsZoomed(hwnd) }.as_bool();
                unsafe {
                    let _ = ShowWindow(hwnd, if zoomed { SW_RESTORE } else { SW_MAXIMIZE });
                }
                return LRESULT(0);
            }
            if hit == HTMINBUTTON as u32 {
                unsafe {
                    let _ = ShowWindow(hwnd, SW_MINIMIZE);
                }
                return LRESULT(0);
            }
            // HTCAPTION falls through to DefWindowProc for move / double-click.
        }

        WM_NCMOUSEMOVE => {
            // The window draws its own caption buttons, so track which one the
            // pointer is over and ask for a leave notification to clear it.
            let hit = wparam.0 as u32;
            let next = if hit == HTCLOSE as u32 {
                HTCLOSE as u32
            } else if hit == HTMAXBUTTON as u32 {
                HTMAXBUTTON as u32
            } else if hit == HTMINBUTTON as u32 {
                HTMINBUTTON as u32
            } else {
                0
            };
            APP.with(|slot| {
                if let Ok(mut g) = slot.try_borrow_mut() {
                    if let Some(app) = g.as_mut() {
                        if app.caption_hover != next {
                            app.caption_hover = next;
                            unsafe {
                                let _ = InvalidateRect(Some(app.main.hwnd), None, false);
                            }
                        }
                    }
                }
            });
            let mut track = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_NONCLIENT | TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            unsafe {
                let _ = TrackMouseEvent(&mut track);
            }
            return LRESULT(0);
        }
        WM_NCMOUSELEAVE => {
            APP.with(|slot| {
                if let Ok(mut g) = slot.try_borrow_mut() {
                    if let Some(app) = g.as_mut() {
                        if app.caption_hover != 0 {
                            app.caption_hover = 0;
                            unsafe {
                                let _ = InvalidateRect(Some(app.main.hwnd), None, false);
                            }
                        }
                    }
                }
            });
            return LRESULT(0);
        }

        WM_NCACTIVATE => {
            // Keep DWM animations, but never repaint the classic caption.
            return unsafe { DefWindowProcW(hwnd, msg, wparam, LPARAM(-1)) };
        }
        0x00AE | 0x00AF => {
            // WM_NCUAHDRAWCAPTION / WM_NCUAHDRAWFRAME: block legacy caption paint.
            return LRESULT(0);
        }
        WM_SETTINGCHANGE => {
            refresh_look();
            return LRESULT(0);
        }
        _ => {}
    }

    let is_flyout = hwnd.0 as isize == FLYOUT_HWND.load(Ordering::Relaxed);

    match msg {
        WM_SETCURSOR => {
            // LOWORD(lParam) carries the hit-test code for this position.
            let hit = (lparam.0 & 0xFFFF) as u32;
            if hit == HTCLIENT as u32 {
                unsafe {
                    if let Ok(cursor) = LoadCursorW(None, IDC_ARROW) {
                        let _ = SetCursor(Some(cursor));
                    }
                }
                return LRESULT(1);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_NCCALCSIZE => {
            if is_flyout || wparam.0 == 0 {
                return LRESULT(0);
            }
            // Maximized borderless windows otherwise get the work area plus the
            // invisible frame. Pin the client rect to the work area instead.
            let params = lparam.0 as *mut NCCALCSIZE_PARAMS;
            if !params.is_null() && unsafe { IsZoomed(hwnd) }.as_bool() {
                unsafe {
                    let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                    let mut info = MONITORINFO {
                        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                        ..Default::default()
                    };
                    if GetMonitorInfoW(monitor, &mut info).as_bool() {
                        (*params).rgrc[0] = info.rcWork;
                    }
                }
            }
            LRESULT(0)
        }
        WM_NCHITTEST => {
            if is_flyout {
                return LRESULT(HTCLIENT as isize);
            }
            // With WS_CAPTION restored DefWindowProc would report the classic
            // caption bands, so compute every hit zone here instead.
            // WM_NCCALCSIZE = 0 kills the non-client area, so the caption
            // buttons DWM still paints need explicit hit rectangles. Windows 11
            // lays them out as a 46 DIP square group inset ~7 DIP from the
            // right edge, 48 DIP tall.
            let mut pt = POINT {
                x: (lparam.0 & 0xFFFF) as i16 as i32,
                y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
            };
            unsafe { ScreenToClient(hwnd, &mut pt) };
            let dpi = unsafe { GetDpiForWindow(hwnd) } as f32 / 96.0;
            let mut rect = RECT::default();
            unsafe { GetClientRect(hwnd, &mut rect) };
            // Resize borders: there is no non-client area, so recreate the
            // standard grab zone from the system frame metrics.
            let dpi_px = unsafe { GetDpiForWindow(hwnd) };
            let border = (unsafe { windows::Win32::UI::HiDpi::GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi_px) }
                + unsafe { windows::Win32::UI::HiDpi::GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi_px) }) as i32;
            let left = pt.x < border;
            let right = pt.x >= rect.right - border;
            let top = pt.y < border;
            let bottom = pt.y >= rect.bottom - border;
            match (left, right, top, bottom) {
                (true, _, true, _) => return LRESULT(HTTOPLEFT as isize),
                (_, true, true, _) => return LRESULT(HTTOPRIGHT as isize),
                (true, _, _, true) => return LRESULT(HTBOTTOMLEFT as isize),
                (_, true, _, true) => return LRESULT(HTBOTTOMRIGHT as isize),
                (true, _, _, _) => return LRESULT(HTLEFT as isize),
                (_, true, _, _) => return LRESULT(HTRIGHT as isize),
                (_, _, true, _) => return LRESULT(HTTOP as isize),
                (_, _, _, true) => return LRESULT(HTBOTTOM as isize),
                _ => {}
            }
            let button = 46.0 * dpi;
            let pad = 7.0 * dpi;
            let from_right = (rect.right - pt.x) as f32;
            if (pt.y as f32) <= 48.0 * dpi {
                if from_right <= pad + button {
                    return LRESULT(HTCLOSE as isize);
                }
                if from_right <= pad + button * 2.0 {
                    return LRESULT(HTMAXBUTTON as isize);
                }
                if from_right <= pad + button * 3.0 {
                    return LRESULT(HTMINBUTTON as isize);
                }
                // Drag and double-click-to-maximize live on the caption band.
                return LRESULT(HTCAPTION as isize);
            }
            LRESULT(HTCLIENT as isize)
        }
        WM_PAINT => {
            if is_flyout {
                paint_flyout();
            } else {
                paint_main();
            }
            unsafe {
                let _ = ValidateRect(Some(hwnd), None);
            }
            LRESULT(0)
        }
        WM_SIZE => {
            APP.with(|slot| {
                let Ok(mut g) = slot.try_borrow_mut() else { return };
                if let Some(app) = g.as_mut() {
                    let win = if is_flyout { &mut app.flyout } else { &mut app.main };
                    let w = (lparam.0 & 0xFFFF) as u32;
                    let h = ((lparam.0 >> 16) & 0xFFFF) as u32;
                    let dpi = unsafe { GetDpiForWindow(hwnd) } as f32 / 96.0;
                    win.size = (w as f32 / dpi, h as f32 / dpi);
                    win.dpi = dpi;
                    if let Some(renderer) = win.renderer.as_mut() {
                        let _ = renderer.resize(w, h, dpi);
                    }
                    win.formats = None;
                    win.brushes = None;
                    // A shorter window means less list viewport.
                    if !is_flyout && app.page == Page::Locksmith {
                        let max_scroll = lock_max_scroll(app);
                        app.lock_scroll = app.lock_scroll.clamp(0.0, max_scroll);
                    }
                }
            });
            unsafe { InvalidateRect(Some(hwnd), None, false) };
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            if is_flyout {
                flyout_move(x, y);
            } else {
                main_move(x, y);
            }
            unsafe { InvalidateRect(Some(hwnd), None, false) };
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            if !is_flyout {
                main_wheel(wparam);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            if is_flyout {
                flyout_down(x, y);
            } else {
                main_down(x, y);
            }
            unsafe { InvalidateRect(Some(hwnd), None, false) };
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            APP.with(|slot| {
                if let Ok(mut g) = slot.try_borrow_mut() {
                    if let Some(app) = g.as_mut() {
                        app.dragging = None;
                        let pressed: Vec<Target> = app
                            .press_prog
                            .iter()
                            .filter(|(_, tween)| tween.value() > 0.01)
                            .map(|(target, _)| *target)
                            .collect();
                        for target in pressed {
                            app.animate_press(target, false);
                        }
                    }
                }
            });
            ensure_anim();
            unsafe { ReleaseCapture() };
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            if is_flyout && KEEP_FLYOUT.load(Ordering::Relaxed) == 0 {
                // The click that opened the flyout also steals focus for a
                // moment; only arm the delayed hide once it has settled.
                let fresh = APP.with(|slot| {
                    slot.try_borrow()
                        .ok()
                        .and_then(|g| {
                            g.as_ref().map(|a| {
                                a.flyout_started
                                    .map(|t| t.elapsed() < Duration::from_millis(250))
                                    .unwrap_or(false)
                            })
                        })
                        .unwrap_or(false)
                });
                if !fresh {
                    unsafe {
                        let _ = SetTimer(Some(hwnd), HIDE_TIMER_ID, 180, None);
                    }
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN if is_flyout && wparam.0 == 0x1B => {
            hide_flyout();
            LRESULT(0)
        }
        WM_CLOSE => {
            if is_flyout {
                hide_flyout();
            } else {
                unsafe {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn open_settings() {
    APP.with(|slot| {
        if let Ok(mut g) = slot.try_borrow_mut() {
            if let Some(app) = g.as_mut() {
                // WM_TRAY_SETTINGS always lands on the General page.
                app.page = Page::General;
                unsafe {
                    let _ = ShowWindow(app.main.hwnd, SW_SHOW);
                    let _ = SetForegroundWindow(app.main.hwnd);
                    let _ = InvalidateRect(Some(app.main.hwnd), None, false);
                }
            }
        }
    });
}

fn quit() {
    APP.with(|slot| {
        let Ok(mut g) = slot.try_borrow_mut() else { return };
        if let Some(app) = g.as_mut() {
            unsafe {
                let _ = DestroyWindow(app.flyout.hwnd);
                let _ = DestroyWindow(app.main.hwnd);
            }
        }
        *g = None;
    });
    unsafe { PostQuitMessage(0) };
}

// -------------------------------------------------------------------- input --

fn hit_main(app: &App, x: f32, y: f32) -> Target {
    let w = app.main.size.0;
    let h = app.main.size.1;
    if y <= TITLE_H {
        // Caption buttons belong to the system frame.
        return Target::None;
    }
    let layout = main_layout(w, h, app);
    // Sidebar navigation is live on every page.
    for (index, page) in NAV_PAGES.iter().enumerate() {
        if inside(layout.nav[index], x, y) {
            return nav_target(*page);
        }
    }
    if x < NAV_W {
        return Target::None;
    }
    match app.page {
        Page::General => {
            if inside(layout.general_switch, x, y) {
                return Target::EnabledToggle;
            }
            if inside(layout.autostart_switch, x, y) {
                return Target::AutoStart;
            }
            if inside(layout.shortcut_edit, x, y) {
                return Target::ShortcutEdit;
            }
            if inside(layout.switch_now, x, y) {
                return Target::SwitchNow;
            }
        }
        Page::Schedule => {
            if inside(layout.location_btn, x, y) {
                return Target::LocationBtn;
            }
            // The lat/lon nudge boxes only exist while the editor is open.
            if app.editing_location {
                if inside(layout.lat_minus, x, y) {
                    return Target::LatMinus;
                }
                if inside(layout.lat_plus, x, y) {
                    return Target::LatPlus;
                }
                if inside(layout.lon_minus, x, y) {
                    return Target::LonMinus;
                }
                if inside(layout.lon_plus, x, y) {
                    return Target::LonPlus;
                }
            }
            if inside(layout.sr_minus, x, y) {
                return Target::OffSunriseMinus;
            }
            if inside(layout.sr_plus, x, y) {
                return Target::OffSunrisePlus;
            }
            if inside(layout.ss_minus, x, y) {
                return Target::OffSunsetMinus;
            }
            if inside(layout.ss_plus, x, y) {
                return Target::OffSunsetPlus;
            }
        }
        Page::Apply => {
            if inside(layout.apply_seg, x, y) {
                let half = (layout.apply_seg.2 - layout.apply_seg.0) / 2.0;
                return Target::ApplySeg(if x < layout.apply_seg.0 + half { 0 } else { 1 });
            }
        }
        Page::Locksmith => return lock_hit(&layout.lock, app, x, y),
        Page::About => {
            if inside(layout.about_repo, x, y) {
                return Target::AboutRepo;
            }
            if inside(layout.about_folder, x, y) {
                return Target::AboutFolder;
            }
        }
    }
    Target::None
}
fn main_move(x: f32, y: f32) {
    let mut anim_needed = false;
    APP.with(|slot| {
        let Ok(mut g) = slot.try_borrow_mut() else { return };
        let Some(app) = g.as_mut() else { return };
        let dpi = app.main.dpi;
        let target = hit_main(app, x / dpi, y / dpi);
        if app.hover != target {
            app.hover = target;
            anim_needed = true;
            app.animate_hover(target);
        }
    });
    if anim_needed {
        ensure_anim();
    }
}

fn main_down(x: f32, y: f32) {
    let mut switch_now = false;
    let mut slide_changed = false;
    let mut autostart = None;
    let mut lock_action: Option<LockAction> = None;
    let mut open_repo = false;
    let mut open_folder = false;
    let mut scan_locksmith = false;
    let mut navigated = false;
    APP.with(|slot| {
        let Ok(mut g) = slot.try_borrow_mut() else { return };
        let Some(app) = g.as_mut() else { return };
        let dpi = app.main.dpi;
        let target = hit_main(app, x / dpi, y / dpi);
        // Sidebar navigation is live on every page; switching pages does not
        // touch any persisted setting.
        if let Some(page) = nav_page_of(target) {
            app.page = page;
            // The first visit to 文件占用 scans the current path in.
            if page == Page::Locksmith && app.locksmith.is_none() {
                scan_locksmith = true;
            }
            navigated = true;
            return;
        }
        if app.page == Page::Locksmith {
            match target {
                Target::LockChooseFile => lock_action = Some(LockAction::ChooseFile),
                Target::LockChooseFolder => lock_action = Some(LockAction::ChooseFolder),
                Target::LockRefresh => lock_action = Some(LockAction::Refresh),
                Target::LockEndTask(index) => lock_action = Some(LockAction::EndTask(index)),
                Target::LockRestart(index) => toggle_lock_restart(app, index),
                Target::LockRow(index) => toggle_lock_row(app, index),
                _ => {}
            }
            return;
        }
        match target {
            Target::EnabledToggle => {
                app.cfg.theme.enabled = !app.cfg.theme.enabled;
                let goal = if app.cfg.theme.enabled { 1.0 } else { 0.0 };
                app.enabled_tween = Tween::new(app.enabled_tween.value(), goal, SWITCH);
                slide_changed = true;
            }
            Target::ShortcutEdit => {
                app.toast = Some(("快捷键固定为 Ctrl+Alt+D（可在配置文件中修改）".into(), Instant::now()));
            }
            Target::ModeDrop => {
                app.cfg.theme.mode = match app.cfg.theme.mode {
                    ThemeMode::Auto => ThemeMode::Custom,
                    ThemeMode::Custom => ThemeMode::Auto,
                };
                let goal = match app.cfg.theme.mode {
                    ThemeMode::Auto => 0.0,
                    ThemeMode::Custom => 1.0,
                };
                app.mode_slide = Tween::new(app.mode_slide.value(), goal, SLIDE);
                slide_changed = true;
            }
            Target::LocationBtn => {
                app.editing_location = !app.editing_location;
            }
            Target::LatMinus | Target::LatPlus | Target::LonMinus | Target::LonPlus => {
                let (mut lat, mut lon) = theme::effective_location(&app.cfg);
                match target {
                    Target::LatMinus => lat -= 1.0,
                    Target::LatPlus => lat += 1.0,
                    Target::LonMinus => lon -= 1.0,
                    Target::LonPlus => lon += 1.0,
                    _ => {}
                }
                app.cfg.theme.latitude = Some(lat.clamp(-89.0, 89.0));
                app.cfg.theme.longitude = Some(lon.clamp(-180.0, 180.0));
            }
            Target::OffSunriseMinus => {
                app.cfg.theme.offset_sunrise = (app.cfg.theme.offset_sunrise - 15).clamp(-720, 720);
            }
            Target::OffSunrisePlus => {
                app.cfg.theme.offset_sunrise = (app.cfg.theme.offset_sunrise + 15).clamp(-720, 720);
            }
            Target::OffSunsetMinus => {
                app.cfg.theme.offset_sunset = (app.cfg.theme.offset_sunset - 15).clamp(-720, 720);
            }
            Target::OffSunsetPlus => {
                app.cfg.theme.offset_sunset = (app.cfg.theme.offset_sunset + 15).clamp(-720, 720);
            }
            Target::ApplySeg(0) => {
                app.cfg.theme.apply_mode = ApplyMode::Colors;
                app.apply_slide = Tween::new(app.apply_slide.value(), 0.0, SLIDE);
                slide_changed = true;
            }
            Target::ApplySeg(_) => {
                app.cfg.theme.apply_mode = ApplyMode::Full;
                app.apply_slide = Tween::new(app.apply_slide.value(), 1.0, SLIDE);
                slide_changed = true;
            }
            Target::AutoStart => {
                app.cfg.auto_start = !app.cfg.auto_start;
                let goal = if app.cfg.auto_start { 1.0 } else { 0.0 };
                app.switch_tween = Tween::new(app.switch_tween.value(), goal, SWITCH);
                autostart = Some(app.cfg.auto_start);
                slide_changed = true;
            }
            Target::SwitchNow => switch_now = true,
            Target::AboutRepo => open_repo = true,
            Target::AboutFolder => open_folder = true,
            _ => return,
        }
        app.status = theme::status_line(&app.cfg);
    });
    if scan_locksmith {
        open_locksmith(None);
        return;
    }
    if navigated {
        // A page switch is pure navigation: nothing to persist or apply.
        return;
    }
    if let Some(action) = lock_action {
        run_lock_action(action);
        return;
    }
    if open_repo {
        open_project_repo();
    }
    if open_folder {
        open_config_folder();
    }
    if slide_changed || switch_now {
        ensure_anim();
    }
    if let Some(enable) = autostart {
        set_autostart(enable);
    }
    save_config();
    if switch_now {
        apply_theme_now();
    }
}

fn shift_time(field: &mut String, delta: i32) {
    let current = parse_hhmm(field).unwrap_or(7 * 60) as i32;
    let next = ((current + delta).rem_euclid(1440)) as u32;
    *field = format_hhmm(next);
}

fn flyout_metrics(app: &App) -> (f32, f32, usize) {
            let dpi = app.flyout.dpi;
    let w = app.flyout.size.0;
    (dpi, w, app.names.len())
}

fn flyout_slider_geom(w: f32, i: usize) -> (f32, f32) {
    let top = FLYOUT_PAD + FLYOUT_HEAD + i as f32 * FLYOUT_ROW;
    (top + 34.0, w - FLYOUT_PAD * 2.0 - 34.0)
}

fn flyout_move(x: f32, y: f32) {
    let mut anim_needed = false;
    APP.with(|slot| {
        let Ok(mut g) = slot.try_borrow_mut() else { return };
        let Some(app) = g.as_mut() else { return };
        let (dpi, w, rows) = flyout_metrics(app);
        let x = x / dpi;
        let y = y / dpi;
        let devices = app.devices.len();
        let audio_top = FLYOUT_PAD + FLYOUT_HEAD + rows as f32 * FLYOUT_ROW;
        let devices_top = audio_top + AUDIO_HEAD;
        let foot_top = devices_top + devices as f32 * AUDIO_ROW;

        let slider_hover = (0..rows).find_map(|i| {
            let (sy, sw) = flyout_slider_geom(w, i);
            ((y - sy).abs() < 26.0 && x >= FLYOUT_PAD + 10.0 && x <= FLYOUT_PAD + 34.0 + sw + 12.0)
                .then_some(i + 1)
        });
        let previous_hover = app.hover;
        app.hover = if y >= devices_top && y < foot_top && x >= FLYOUT_PAD - 4.0 && x <= w - FLYOUT_PAD + 4.0 {
            Target::Audio(((y - devices_top) / AUDIO_ROW) as usize)
        } else if x >= w - FLYOUT_PAD - 114.0 && x <= w - FLYOUT_PAD - 80.0 && y >= foot_top + 4.0 && y <= foot_top + 38.0 {
            Target::FlyoutTheme
        } else if x >= w - FLYOUT_PAD - 74.0 && x <= w - FLYOUT_PAD - 40.0 && y >= foot_top + 4.0 && y <= foot_top + 38.0 {
            Target::FlyoutReset
        } else if x >= w - FLYOUT_PAD - 34.0 && x <= w - FLYOUT_PAD && y >= foot_top + 4.0 && y <= foot_top + 38.0 {
            Target::FlyoutSettings
        } else {
            Target::None
        };
        if previous_hover != app.hover {
            anim_needed = true;
            app.animate_hover(previous_hover);
            app.animate_hover(app.hover);
        }

        if let Some(i) = app.dragging {
            if app.sup.get(i).copied().unwrap_or(false) {
                let (sy, sw) = flyout_slider_geom(w, i);
                if (y - sy).abs() < 26.0 {
                    let v = ((x - (FLYOUT_PAD + 34.0)) / sw).clamp(0.0, 1.0);
                    if let Some(slot) = app.vals.get_mut(i) {
                        *slot = v;
                    }
                    if let Some(worker) = app.worker.as_ref() {
                        worker.set(i, (v * 100.0).round() as u32);
                    }
                }
            }
        }
    });
    if anim_needed {
        ensure_anim();
    }
}

fn flyout_down(x: f32, y: f32) {
    let mut open = false;
    let mut toggle_theme = false;
    let mut refresh = false;
    let mut switch_audio: Option<usize> = None;
    APP.with(|slot| {
        let Ok(mut g) = slot.try_borrow_mut() else { return };
        let Some(app) = g.as_mut() else { return };
        let (dpi, w, rows) = flyout_metrics(app);
        let x = x / dpi;
        let y = y / dpi;
        let left = FLYOUT_PAD + 34.0;
        let devices = app.devices.len();
        let audio_top = FLYOUT_PAD + FLYOUT_HEAD + rows as f32 * FLYOUT_ROW;
        let devices_top = audio_top + AUDIO_HEAD;
        let foot_top = devices_top + devices as f32 * AUDIO_ROW;

        if y >= devices_top && y < foot_top {
            let idx = ((y - devices_top) / AUDIO_ROW) as usize;
            if idx < devices {
                switch_audio = Some(idx);
                return;
            }
        }

        for i in 0..rows {
            if !app.sup.get(i).copied().unwrap_or(false) {
                continue;
            }
            let (sy, sw) = flyout_slider_geom(w, i);
            if (y - sy).abs() < 26.0 && x >= left - 12.0 && x <= left + sw + 12.0 {
                app.dragging = Some(i);
                app.animate_press(Target::Slider(i + 1), true);
                let v = ((x - left) / sw).clamp(0.0, 1.0);
                if let Some(slot) = app.vals.get_mut(i) {
                    *slot = v;
                }
                if let Some(worker) = app.worker.as_ref() {
                    worker.set(i, (v * 100.0).round() as u32);
                }
                unsafe { SetCapture(app.flyout.hwnd) };
                return;
            }
        }

        if y >= foot_top + 4.0 && y <= foot_top + 38.0 {
            if x >= w - FLYOUT_PAD - 114.0 && x <= w - FLYOUT_PAD - 80.0 {
                toggle_theme = true;
                return;
            }
            if x >= w - FLYOUT_PAD - 74.0 && x <= w - FLYOUT_PAD - 40.0 {
                refresh = true;
                return;
            }
            if x >= w - FLYOUT_PAD - 34.0 && x <= w - FLYOUT_PAD {
                open = true;
            }
        }
    });

    ensure_anim();

    if toggle_theme {
        apply_theme_now();
        let fly = HWND(FLYOUT_HWND.load(Ordering::Relaxed) as *mut core::ffi::c_void);
        unsafe {
            let _ = InvalidateRect(Some(fly), None, false);
        }
    }

    if refresh {
        refresh_flyout();
    }

    if let Some(idx) = switch_audio {
        let mut message = String::new();
        APP.with(|slot| {
            let Ok(mut g) = slot.try_borrow_mut() else { return };
            let Some(app) = g.as_mut() else { return };
            if let Some(device) = app.devices.get(idx) {
                match audio::set_default(&device.id) {
                    Ok(()) => {
                        message = format!("音频输出 → {}", device.name);
                        // Windows applies the change asynchronously, so mark it
                        // locally instead of trusting an immediate re-read.
                        let chosen = device.id.clone();
                        for d in app.devices.iter_mut() {
                            d.is_default = d.id == chosen;
                        }
                    }
                    Err(e) => message = format!("切换失败：{e}"),
                }
            }
            app.toast = Some((message.clone(), Instant::now()));
        });
        log(&message);
        let main = HWND(MAIN_HWND.load(Ordering::Relaxed) as *mut core::ffi::c_void);
        unsafe {
            let _ = InvalidateRect(Some(main), None, false);
        }
    }

    if open {
        hide_flyout();
        open_settings();
    }
}

/// Re-enumerate monitors and audio endpoints. New hardware sometimes only
/// appears after a fresh scan, so the footer arrow re-reads the device lists.
fn refresh_flyout() {
    APP.with(|slot| {
        let Ok(mut g) = slot.try_borrow_mut() else { return };
        let Some(app) = g.as_mut() else { return };
        if !app.flyout_visible {
            return;
        }
        let displays = display::enumerate();
        let names: Vec<String> = displays.iter().map(|d| d.name.clone()).collect();
        let vals: Vec<f32> = displays
            .iter()
            .map(|d| d.percent().unwrap_or(50) as f32 / 100.0)
            .collect();
        let sup: Vec<bool> = displays.iter().map(|d| d.supports_brightness()).collect();
        let devices = audio::enumerate();
        let rows = displays.len();
        let device_count = devices.len();
        app.names = names;
        app.vals = vals;
        app.sup = sup;
        app.devices = devices;
        app.dragging = None;
        app.worker = Some(BrightWorker::spawn(
            displays,
            app.cfg.display.dry_run,
            app.cfg.display.debounce_ms,
            app.cfg.display.debounce_internal_ms,
        ));

        let hwnd = app.flyout.hwnd;
        let dpi = unsafe { GetDpiForWindow(hwnd) } as f32 / 96.0;
        let w = (FLYOUT_W * dpi) as i32;
        let h = (flyout_height(rows, device_count) * dpi) as i32;
        let mut cursor = POINT { x: 0, y: 0 };
        unsafe {
            let _ = GetCursorPos(&mut cursor);
        }
        let monitor = unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST) };
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let work = if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
            info.rcWork
        } else {
            RECT { left: 0, top: 0, right: 1920, bottom: 1040 }
        };
        let x = work.right - w - (12.0 * dpi) as i32;
        let y = work.bottom - h - (12.0 * dpi) as i32;
        app.flyout.size = (w as f32 / dpi, h as f32 / dpi);
        app.flyout.dpi = dpi;
        ensure_renderer(&mut app.flyout);
        unsafe {
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_SHOWWINDOW);
            if let Some(r) = app.flyout.renderer.as_mut() {
                let _ = r.resize(w as u32, h as u32, dpi);
            }
        }
        app.flyout.formats = None;
        app.flyout.brushes = None;
        app.flyout_base = (x, y, w, h);
        app.flyout_anim = 1.0;
        app.flyout_started = None;
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        log(&format!(
            "flyout refreshed: {rows} display(s), {device_count} audio output(s)"
        ));
    });
    ensure_anim();
}
