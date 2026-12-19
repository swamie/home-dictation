//! System tray icon with a settings menu.
//!
//! The icon turns red while recording. Right or left click opens the menu.
//! Overlay, sounds and typing change instantly and are saved to
//! dictation.conf. Switching between toggle and hold restarts the client.
//! Nothing here runs while idle: it is one hidden window.

use std::sync::atomic::{AtomicIsize, Ordering};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, DeleteObject, GetDC, ReleaseDC, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{
    ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
    DestroyIcon, DestroyMenu, GetCursorPos, GetSystemMetrics, PostMessageW, PostQuitMessage,
    RegisterClassW, RegisterWindowMessageW, SetForegroundWindow, TrackPopupMenu, HICON,
    ICONINFO, MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, MF_UNCHECKED,
    SM_CXSMICON, SW_SHOWNORMAL, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP, WM_LBUTTONUP, WM_NULL,
    WM_RBUTTONUP, WNDCLASSW, WS_POPUP,
};

use crate::{app, format, overlay, sound};

const WM_TRAY: u32 = WM_APP + 10;
const WM_RECORDING: u32 = WM_APP + 11;

const CMD_OVERLAY: usize = 1;
const CMD_SOUNDS: usize = 2;
const CMD_TYPE: usize = 3;
const CMD_TOGGLE: usize = 4;
const CMD_HOLD: usize = 5;
const CMD_EDIT: usize = 6;
const CMD_LOG: usize = 7;
const CMD_RESTART: usize = 8;
const CMD_QUIT: usize = 9;
const CMD_TRANSCRIPT: usize = 10;
/// Formatting toggles use CMD_FORMAT + their index in format::KINDS.
const CMD_FORMAT: usize = 100;

static HWND_VAL: AtomicIsize = AtomicIsize::new(0);
static ICON_IDLE: AtomicIsize = AtomicIsize::new(0);
static ICON_REC: AtomicIsize = AtomicIsize::new(0);
static TASKBAR_CREATED: AtomicIsize = AtomicIsize::new(0);

thread_local! {
    static INFO: std::cell::RefCell<(String, bool)> = const {
        std::cell::RefCell::new((String::new(), false))
    };
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Adds the tray icon. Must run on the thread with the message loop.
pub fn create(hotkey: &str, toggle: bool) -> Result<(), String> {
    INFO.with(|i| *i.borrow_mut() = (hotkey.to_string(), toggle));
    let class = wide("dictation_tray");
    unsafe {
        let hinstance = GetModuleHandleW(std::ptr::null());
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            lpszClassName: class.as_ptr(),
            hInstance: hinstance,
            ..std::mem::zeroed()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            std::ptr::null(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return Err(format!("tray window: {}", std::io::Error::last_os_error()));
        }
        HWND_VAL.store(hwnd as isize, Ordering::Relaxed);

        let size = GetSystemMetrics(SM_CXSMICON).max(16);
        ICON_IDLE.store(make_icon(size, false) as isize, Ordering::Relaxed);
        ICON_REC.store(make_icon(size, true) as isize, Ordering::Relaxed);
        // Explorer sends this after it restarts, so the icon can come back.
        let msg = RegisterWindowMessageW(wide("TaskbarCreated").as_ptr());
        TASKBAR_CREATED.store(msg as isize, Ordering::Relaxed);

        if !notify(NIM_ADD, false) {
            return Err("Shell_NotifyIcon failed".into());
        }
    }
    Ok(())
}

/// Thread safe. Red icon while recording.
pub fn set_recording(on: bool) {
    let hwnd = HWND_VAL.load(Ordering::Relaxed);
    if hwnd != 0 {
        unsafe { PostMessageW(hwnd as HWND, WM_RECORDING, on as usize, 0) };
    }
}

/// Removes the icon so it does not linger after exit.
pub fn remove() {
    if HWND_VAL.load(Ordering::Relaxed) != 0 {
        unsafe { notify(NIM_DELETE, false) };
    }
}

unsafe fn notify(action: u32, recording: bool) -> bool {
    let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = HWND_VAL.load(Ordering::Relaxed) as HWND;
    nid.uID = 1;
    nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    nid.uCallbackMessage = WM_TRAY;
    let icon = if recording { &ICON_REC } else { &ICON_IDLE };
    nid.hIcon = icon.load(Ordering::Relaxed) as HICON;
    let tip = INFO.with(|i| {
        let (key, toggle) = &*i.borrow();
        let state = if recording { "recording" } else { "ready" };
        let how = if *toggle { "tap" } else { "hold" };
        format!("Dictation: {state} ({how} {key})")
    });
    for (dst, src) in nid.szTip.iter_mut().zip(tip.encode_utf16().take(127)) {
        *dst = src;
    }
    Shell_NotifyIconW(action, &nid) != 0
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_TRAY {
        let event = (lparam & 0xFFFF) as u32;
        if event == WM_RBUTTONUP || event == WM_LBUTTONUP {
            show_menu(hwnd);
        }
        return 0;
    }
    if msg == WM_RECORDING {
        notify(NIM_MODIFY, wparam != 0);
        return 0;
    }
    if msg as isize == TASKBAR_CREATED.load(Ordering::Relaxed) && msg != 0 {
        notify(NIM_ADD, false);
        return 0;
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

unsafe fn show_menu(hwnd: HWND) {
    let toggle = INFO.with(|i| i.borrow().1);
    let check = |on: bool| if on { MF_CHECKED } else { MF_UNCHECKED };

    let menu = CreatePopupMenu();
    let mode = CreatePopupMenu();
    AppendMenuW(mode, MF_STRING | check(toggle), CMD_TOGGLE, wide("Toggle (tap to start and stop)").as_ptr());
    AppendMenuW(mode, MF_STRING | check(!toggle), CMD_HOLD, wide("Hold to talk").as_ptr());

    let title = INFO.with(|i| format!("Dictation v{} ({})", env!("CARGO_PKG_VERSION"), i.borrow().0));
    AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, wide(&title).as_ptr());
    AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
    AppendMenuW(menu, MF_STRING | check(overlay::enabled()), CMD_OVERLAY, wide("Show speaking overlay").as_ptr());
    AppendMenuW(menu, MF_STRING | check(overlay::transcript()), CMD_TRANSCRIPT, wide("Show live transcript").as_ptr());
    AppendMenuW(menu, MF_STRING | check(sound::enabled()), CMD_SOUNDS, wide("Play chimes").as_ptr());
    AppendMenuW(menu, MF_STRING | check(app::type_into_apps()), CMD_TYPE, wide("Type into apps (off: clipboard only)").as_ptr());
    AppendMenuW(menu, MF_POPUP, mode as usize, wide("Mode").as_ptr());
    let fmt = CreatePopupMenu();
    for (i, (kind, _, label)) in format::KINDS.iter().enumerate() {
        AppendMenuW(fmt, MF_STRING | check(format::keeps(*kind)), CMD_FORMAT + i, wide(label).as_ptr());
    }
    AppendMenuW(menu, MF_POPUP, fmt as usize, wide("Formatting to keep").as_ptr());
    AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
    AppendMenuW(menu, MF_STRING, CMD_EDIT, wide("Edit all settings...").as_ptr());
    AppendMenuW(menu, MF_STRING, CMD_LOG, wide("Open log").as_ptr());
    AppendMenuW(menu, MF_STRING, CMD_RESTART, wide("Restart (apply edited settings)").as_ptr());
    AppendMenuW(menu, MF_STRING, CMD_QUIT, wide("Quit").as_ptr());

    let mut pt = POINT { x: 0, y: 0 };
    GetCursorPos(&mut pt);
    // Required so the menu closes when clicking elsewhere.
    SetForegroundWindow(hwnd);
    let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, 0, hwnd, std::ptr::null());
    PostMessageW(hwnd, WM_NULL, 0, 0);
    DestroyMenu(menu);

    let onoff = |on: bool| if on { "on" } else { "off" };
    match cmd as usize {
        CMD_OVERLAY => {
            let on = !overlay::enabled();
            overlay::set_enabled(on);
            app::save_setting("overlay", onoff(on));
        }
        c if (CMD_FORMAT..CMD_FORMAT + format::KINDS.len()).contains(&c) => {
            format::toggle(format::KINDS[c - CMD_FORMAT].0);
            app::save_setting("formatting", &format::config_value());
        }
        CMD_TRANSCRIPT => {
            let on = !overlay::transcript();
            overlay::set_transcript(on);
            app::save_setting("transcript", onoff(on));
        }
        CMD_SOUNDS => {
            let on = !sound::enabled();
            sound::set_enabled(on);
            app::save_setting("sounds", onoff(on));
        }
        CMD_TYPE => {
            let on = !app::type_into_apps();
            app::set_type_into_apps(on);
            app::save_setting("default_mode", if on { "type" } else { "clipboard" });
        }
        CMD_TOGGLE if !toggle => {
            app::save_setting("mode", "toggle");
            app::restart();
        }
        CMD_HOLD if toggle => {
            app::save_setting("mode", "hold");
            app::restart();
        }
        CMD_EDIT => open_in_notepad(&app::config_path()),
        CMD_LOG => open_in_notepad(&app::exe_dir().join("dictation.log")),
        CMD_RESTART => app::restart(),
        CMD_QUIT => {
            app::log("quit from tray");
            remove();
            PostQuitMessage(0);
        }
        _ => {}
    }
}

fn open_in_notepad(path: &std::path::Path) {
    let file = wide(&format!("\"{}\"", path.display()));
    unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            wide("open").as_ptr(),
            wide("notepad.exe").as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        );
    }
}

/// Draws a microphone on a round badge: grey when idle, red when recording.
unsafe fn make_icon(size: i32, recording: bool) -> HICON {
    let mut bmi: BITMAPINFO = std::mem::zeroed();
    bmi.bmiHeader = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: size,
        biHeight: -size,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB,
        ..std::mem::zeroed()
    };
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    let screen = GetDC(std::ptr::null_mut());
    let color = CreateDIBSection(screen, &bmi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
    ReleaseDC(std::ptr::null_mut(), screen);
    if color.is_null() || bits.is_null() {
        return std::ptr::null_mut();
    }
    let n = size as usize;
    let px = std::slice::from_raw_parts_mut(bits as *mut u32, n * n);
    let (br, bg, bb) = if recording { (220u32, 45u32, 45u32) } else { (52u32, 54u32, 62u32) };

    for y in 0..n {
        for x in 0..n {
            // 4x4 supersampling for smooth edges.
            let (mut badge, mut mic) = (0.0f32, 0.0f32);
            for sy in 0..4 {
                for sx in 0..4 {
                    let u = (x as f32 + (sx as f32 + 0.5) / 4.0) / n as f32;
                    let v = (y as f32 + (sy as f32 + 0.5) / 4.0) / n as f32;
                    if (u - 0.5).hypot(v - 0.5) <= 0.48 {
                        badge += 1.0 / 16.0;
                        if in_mic(u, v) {
                            mic += 1.0 / 16.0;
                        }
                    }
                }
            }
            let a = badge;
            let mix = |c: u32| ((c as f32 * (1.0 - mic / a.max(1e-6)) + 255.0 * (mic / a.max(1e-6))) as u32).min(255);
            let (r, g, b) = if a > 0.0 { (mix(br), mix(bg), mix(bb)) } else { (0, 0, 0) };
            let alpha = (a * 255.0) as u32;
            px[y * n + x] = alpha << 24 | r << 16 | g << 8 | b;
        }
    }

    let mask_bytes = vec![0u8; n.div_ceil(16) * 2 * n];
    let mask = CreateBitmap(size, size, 1, 1, mask_bytes.as_ptr() as *const _);
    let info = ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
    let icon = CreateIconIndirect(&info);
    DeleteObject(mask as _);
    DeleteObject(color as _);
    icon
}

/// Microphone shape in unit coordinates.
fn in_mic(u: f32, v: f32) -> bool {
    // Capsule head.
    let cy = v.clamp(0.27, 0.45);
    if (u - 0.5).hypot(v - cy) <= 0.11 {
        return true;
    }
    // U-shaped holder below the head.
    let d = (u - 0.5).hypot(v - 0.45);
    if v >= 0.45 && (0.17..=0.22).contains(&d) {
        return true;
    }
    // Stem and base.
    ((0.475..=0.525).contains(&u) && (0.66..=0.76).contains(&v))
        || ((0.37..=0.63).contains(&u) && (0.74..=0.79).contains(&v))
}

#[allow(dead_code)]
fn free_icons() {
    for icon in [&ICON_IDLE, &ICON_REC] {
        let h = icon.swap(0, Ordering::Relaxed);
        if h != 0 {
            unsafe { DestroyIcon(h as HICON) };
        }
    }
}
