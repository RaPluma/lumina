//! Frame pump, ported from Pulse's `src/app/frame_pump.cpp`.
//!
//! A dedicated thread waits for the system compositor clock (falling back to
//! `DwmFlush`) and posts one frame message to the UI thread. That replaces a
//! `WM_TIMER`-driven animation loop: timers are clamped to ~15.6 ms and get
//! coalesced, while the compositor clock ticks exactly when a frame can be
//! presented, so motion lands on the display refresh.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use windows::Win32::Graphics::DirectComposition::DCompositionWaitForCompositorClock;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};

static ARMED: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);
static POSTED: AtomicBool = AtomicBool::new(false);
/// Signalled whenever the pump is armed, so the idle loop can sleep instead of
/// polling (polling every few ms cost ~1% CPU on an otherwise idle desktop).
static WAKE: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// Start the pump. `message` is delivered to `hwnd` once per display frame
/// while the pump is armed.
pub fn start(hwnd: HWND, message: u32) {
    if WAKE.load(Ordering::Relaxed) == 0 {
        if let Ok(event) = unsafe { CreateEventW(None, false, false, None) } {
            WAKE.store(event.0 as isize, Ordering::Release);
        }
    }
    let hwnd_raw = hwnd.0 as isize;
    std::thread::spawn(move || {
        unsafe {
            // Frame timing matters more than throughput; the work per wake-up
            // is a single PostMessage (Pulse does the same).
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
        }
        while !STOP.load(Ordering::Relaxed) {
            if !ARMED.load(Ordering::Relaxed) {
                // Block until armed instead of polling.
                let raw = WAKE.load(Ordering::Relaxed);
                if raw != 0 {
                    unsafe {
                        let _ = WaitForSingleObject(
                            windows::Win32::Foundation::HANDLE(raw as *mut core::ffi::c_void),
                            500,
                        );
                    }
                } else {
                    std::thread::sleep(Duration::from_millis(50));
                }
                continue;
            }
            wait_for_frame();
            if STOP.load(Ordering::Relaxed) || !ARMED.load(Ordering::Relaxed) {
                continue;
            }
            if POSTED.swap(true, Ordering::AcqRel) {
                continue;
            }
            let posted = unsafe {
                PostMessageW(
                    Some(HWND(hwnd_raw as *mut core::ffi::c_void)),
                    message,
                    WPARAM(0),
                    LPARAM(0),
                )
            };
            if posted.is_err() {
                POSTED.store(false, Ordering::Release);
            }
        }
    });
}

/// One display frame: compositor clock first, DWM as the documented fallback.
fn wait_for_frame() {
    // Returns 0 (WAIT_OBJECT_0) when the compositor clock ticked.
    let ticked = unsafe { DCompositionWaitForCompositorClock(None, 100) } == 0;
    if !ticked && unsafe { DwmFlush() }.is_err() {
        // Display off / no composition: pace ourselves so we do not spin.
        std::thread::sleep(Duration::from_millis(8));
    }
}

fn log_pump(msg: &str) {
    use std::io::Write;
    let path = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("lumina.log")));
    if let Some(path) = path {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "pump: {msg}");
        }
    }
}

pub fn arm(on: bool) {
    ARMED.store(on, Ordering::Release);
    if on {
        let raw = WAKE.load(Ordering::Relaxed);
        if raw != 0 {
            unsafe {
                let _ = SetEvent(windows::Win32::Foundation::HANDLE(raw as *mut core::ffi::c_void));
            }
        }
    } else {
        POSTED.store(false, Ordering::Release);
    }
}

/// Called from the window procedure when a frame message arrives.
pub fn on_frame() {
    POSTED.store(false, Ordering::Release);
}

#[allow(dead_code)]
pub fn stop() {
    STOP.store(true, Ordering::Release);
}
