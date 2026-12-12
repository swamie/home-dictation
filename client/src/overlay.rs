//! Small "speaking" pill at the bottom centre of the screen.
//!
//! Hidden and timer-free while idle. While visible it redraws about 30 times
//! a second with plain GDI. It never takes focus and clicks pass through it.
//! It shows over windowed and borderless games, not over exclusive fullscreen.

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateSolidBrush, DeleteDC,
    DeleteObject, Ellipse, EndPaint, FillRect, GetStockObject, InvalidateRect, RoundRect,
    SelectObject, NULL_PEN, PAINTSTRUCT, SRCCOPY,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, KillTimer, PostMessageW, RegisterClassW, SetLayeredWindowAttributes,
    SetTimer, SetWindowPos, ShowWindow, SystemParametersInfoW, HWND_TOPMOST, LWA_ALPHA,
    LWA_COLORKEY, SPI_GETWORKAREA, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_HIDE, SW_SHOWNOACTIVATE,
    WM_APP, WM_ERASEBKGND, WM_PAINT, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

const WM_OVERLAY: u32 = WM_APP + 1;
const W: i32 = 132;
const H: i32 = 38;
const KEY: COLORREF = rgb(255, 0, 255);
const TIMER_ID: usize = 1;

static HWND_VAL: AtomicIsize = AtomicIsize::new(0);
static LEVEL: AtomicU32 = AtomicU32::new(0);
static ENABLED: AtomicBool = AtomicBool::new(true);

pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
    if !on {
        show_raw(State::Hidden);
    }
}

pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

#[derive(Clone, Copy, PartialEq)]
pub enum State {
    Hidden = 0,
    Listening = 1,
    Working = 2,
}

struct Anim {
    state: usize,
    frame: u32,
    bars: [f32; 5],
}

thread_local! {
    static ANIM: std::cell::RefCell<Anim> = const {
        std::cell::RefCell::new(Anim { state: 0, frame: 0, bars: [0.0; 5] })
    };
}

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    r as u32 | (g as u32) << 8 | (b as u32) << 16
}

/// Microphone loudness, 0 to 1. Called from the audio thread.
pub fn set_level(level: f32) {
    LEVEL.store(level.to_bits(), Ordering::Relaxed);
}

/// Thread safe. Does nothing if the overlay is turned off.
pub fn show(state: State) {
    if enabled() || state == State::Hidden {
        show_raw(state);
    }
}

fn show_raw(state: State) {
    let hwnd = HWND_VAL.load(Ordering::Relaxed);
    if hwnd != 0 {
        unsafe { PostMessageW(hwnd as HWND, WM_OVERLAY, state as usize, 0) };
    }
}

/// Creates the hidden window. Must run on the thread with the message loop.
pub fn create() -> Result<(), String> {
    let class: Vec<u16> = "dictation_overlay\0".encode_utf16().collect();
    unsafe {
        let hinstance = GetModuleHandleW(std::ptr::null());
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            lpszClassName: class.as_ptr(),
            hInstance: hinstance,
            ..std::mem::zeroed()
        };
        RegisterClassW(&wc);

        let mut work: RECT = std::mem::zeroed();
        SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut work as *mut RECT as *mut _, 0);
        let x = work.left + (work.right - work.left - W) / 2;
        let y = work.bottom - H - 48;

        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT,
            class.as_ptr(),
            std::ptr::null(),
            WS_POPUP,
            x,
            y,
            W,
            H,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return Err(format!("overlay window: {}", std::io::Error::last_os_error()));
        }
        // Magenta is transparent, which gives the pill its rounded ends.
        SetLayeredWindowAttributes(hwnd, KEY, 235, LWA_COLORKEY | LWA_ALPHA);
        HWND_VAL.store(hwnd as isize, Ordering::Relaxed);
    }
    Ok(())
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_OVERLAY => {
            ANIM.with(|a| {
                let mut a = a.borrow_mut();
                a.state = wparam;
                a.frame = 0;
            });
            if wparam == State::Hidden as usize {
                KillTimer(hwnd, TIMER_ID);
                ShowWindow(hwnd, SW_HIDE);
            } else {
                SetTimer(hwnd, TIMER_ID, 33, None);
                SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE);
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                InvalidateRect(hwnd, std::ptr::null(), 0);
            }
            0
        }
        WM_TIMER => {
            ANIM.with(|a| {
                let mut a = a.borrow_mut();
                a.frame = a.frame.wrapping_add(1);
                let level = f32::from_bits(LEVEL.load(Ordering::Relaxed));
                let t = a.frame as f32 * 0.33;
                for i in 0..5 {
                    // Each bar wobbles at its own phase, scaled by loudness.
                    let wobble = 0.55 + 0.45 * (t + i as f32 * 1.3).sin();
                    let centre = 1.0 - (i as f32 - 2.0).abs() * 0.18;
                    let target = (level * wobble * centre).clamp(0.0, 1.0);
                    a.bars[i] += (target - a.bars[i]) * 0.45;
                }
            });
            InvalidateRect(hwnd, std::ptr::null(), 0);
            0
        }
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mem = CreateCompatibleDC(hdc);
            let bmp = CreateCompatibleBitmap(hdc, W, H);
            let old_bmp = SelectObject(mem, bmp as _);
            ANIM.with(|a| draw(mem, &a.borrow()));
            BitBlt(hdc, 0, 0, W, H, mem, 0, 0, SRCCOPY);
            SelectObject(mem, old_bmp);
            DeleteObject(bmp as _);
            DeleteDC(mem);
            EndPaint(hwnd, &ps);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn draw(dc: windows_sys::Win32::Graphics::Gdi::HDC, a: &Anim) {
    let key = CreateSolidBrush(KEY);
    let bg = CreateSolidBrush(rgb(24, 24, 28));
    let fg = CreateSolidBrush(rgb(235, 235, 240));
    let red = CreateSolidBrush(rgb(239, 68, 68));

    let full = RECT { left: 0, top: 0, right: W, bottom: H };
    FillRect(dc, &full, key);

    let old_pen = SelectObject(dc, GetStockObject(NULL_PEN));
    let old_brush = SelectObject(dc, bg as _);
    RoundRect(dc, 0, 0, W + 1, H + 1, H, H);

    if a.state == State::Listening as usize {
        // Pulsing red dot, then the level bars.
        let pulse = 1 + ((a.frame / 15) % 2) as i32;
        SelectObject(dc, red as _);
        Ellipse(dc, 16 - pulse, H / 2 - 4 - pulse, 25 + pulse, H / 2 + 5 + pulse);
        for (i, v) in a.bars.iter().enumerate() {
            let h = 4 + (v * (H - 14) as f32) as i32;
            let x = 44 + i as i32 * 14;
            let r = RECT { left: x, top: H / 2 - h / 2, right: x + 6, bottom: H / 2 + h / 2 + 1 };
            FillRect(dc, &r, fg);
        }
    } else if a.state == State::Working as usize {
        // Three dots taking turns: transcribing.
        let active = (a.frame / 8) % 3;
        for i in 0..3u32 {
            let x = W / 2 - 22 + i as i32 * 18;
            let s = if i == active { 5 } else { 3 };
            SelectObject(dc, if i == active { fg as _ } else { bg as _ });
            if i != active {
                let dim = CreateSolidBrush(rgb(120, 120, 130));
                SelectObject(dc, dim as _);
                Ellipse(dc, x - s, H / 2 - s, x + s + 1, H / 2 + s + 1);
                SelectObject(dc, bg as _);
                DeleteObject(dim as _);
            } else {
                Ellipse(dc, x - s, H / 2 - s, x + s + 1, H / 2 + s + 1);
            }
        }
    }

    SelectObject(dc, old_brush);
    SelectObject(dc, old_pen);
    for b in [key, bg, fg, red] {
        DeleteObject(b as _);
    }
}
