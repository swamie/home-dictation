//! The speaking pill at the bottom centre of the screen, and the optional
//! live transcript panel above it. What they look like is in theme.rs.
//!
//! Hidden and timer-free while idle. While visible it redraws about 30 times
//! a second into a per-pixel alpha window, at the monitor's real resolution,
//! so edges are smooth and sharp. It never takes focus and clicks pass
//! through it. It shows over windowed and borderless games, not over
//! exclusive fullscreen.

use crate::theme::{self, Canvas, Fonts, Panel, Phase, Pill};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::Instant;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, GetDC, GetDeviceCaps, ReleaseDC, SelectObject,
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION,
    DIB_RGB_COLORS, HDC, LOGPIXELSY,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, KillTimer, PostMessageW, RegisterClassW, SetProcessDPIAware,
    SetTimer, SetWindowPos, ShowWindow, SystemParametersInfoW, UpdateLayeredWindow, HWND_TOPMOST,
    SPI_GETWORKAREA, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_HIDE, SW_SHOWNOACTIVATE,
    ULW_ALPHA, WM_APP, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

const WM_OVERLAY: u32 = WM_APP + 1;
const TIMER_ID: usize = 1;

static HWND_VAL: AtomicIsize = AtomicIsize::new(0);
static LEVEL: AtomicU32 = AtomicU32::new(0);
static ENABLED: AtomicBool = AtomicBool::new(true);
static TRANSCRIPT: AtomicBool = AtomicBool::new(true);

struct Live {
    /// Finished pieces, oldest first.
    pieces: Vec<String>,
    /// When the newest piece arrived.
    newest: Option<Instant>,
    /// Rough draft of the piece still being spoken.
    draft: String,
}

static TEXT: Mutex<Live> = Mutex::new(Live { pieces: Vec::new(), newest: None, draft: String::new() });

pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

pub fn set_transcript(on: bool) {
    TRANSCRIPT.store(on, Ordering::Relaxed);
}

pub fn transcript() -> bool {
    TRANSCRIPT.load(Ordering::Relaxed)
}

/// Adds a piece of live text. Thread safe.
pub fn push_text(text: &str) {
    let mut t = TEXT.lock().unwrap();
    t.pieces.push(crate::format::apply(text));
    t.newest = Some(Instant::now());
    t.draft.clear();
}

/// Replaces the draft of the piece still being spoken. Thread safe.
pub fn set_draft(text: &str) {
    TEXT.lock().unwrap().draft = crate::format::apply(text);
}

fn clear_text() {
    let mut t = TEXT.lock().unwrap();
    t.pieces.clear();
    t.newest = None;
    t.draft.clear();
}

#[derive(Clone, Copy, PartialEq)]
pub enum State {
    Hidden = 0,
    Listening = 1,
    Working = 2,
}

/// Microphone loudness, 0 to 1. Called from the audio thread.
pub fn set_level(level: f32) {
    LEVEL.store(level.to_bits(), Ordering::Relaxed);
}

/// Thread safe. Shows nothing if both the pill and the transcript are off.
pub fn show(state: State) {
    if state == State::Listening {
        clear_text();
    }
    let hwnd = HWND_VAL.load(Ordering::Relaxed);
    if hwnd != 0 {
        unsafe { PostMessageW(hwnd as HWND, WM_OVERLAY, state as usize, 0) };
    }
}

struct Ui {
    state: usize,
    frame: u32,
    bars: [f32; 5],
    scale: f32,
    canvas: Canvas,
    fonts: Option<Fonts>,
    dc: HDC,
    bits: *mut u32,
    pos: POINT,
}

thread_local! {
    static UI: std::cell::RefCell<Option<Ui>> = const { std::cell::RefCell::new(None) };
}

fn load_fonts() -> Option<Fonts> {
    let dir = std::path::PathBuf::from(std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into()))
        .join("Fonts");
    for name in ["segoeui.ttf", "arial.ttf"] {
        if let Ok(bytes) = std::fs::read(dir.join(name)) {
            if let Ok(body) = ab_glyph::FontArc::try_from_vec(bytes) {
                return Some(Fonts { body });
            }
        }
    }
    crate::app::log("no font found, the transcript panel will be empty");
    None
}

/// Creates the hidden window. Must run on the thread with the message loop,
/// before any other window, because it makes the process DPI aware.
pub fn create() -> Result<(), String> {
    let class: Vec<u16> = "dictation_overlay\0".encode_utf16().collect();
    unsafe {
        // Without this Windows draws the overlay at 100% and stretches it,
        // which is what made it look blurry on a scaled display.
        SetProcessDPIAware();
        let screen = GetDC(std::ptr::null_mut());
        let scale = GetDeviceCaps(screen, LOGPIXELSY as _) as f32 / 96.0;

        let hinstance = GetModuleHandleW(std::ptr::null());
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            lpszClassName: class.as_ptr(),
            hInstance: hinstance,
            ..std::mem::zeroed()
        };
        RegisterClassW(&wc);

        let (w, h) = theme::window_size(scale);
        let mut work: RECT = std::mem::zeroed();
        SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut work as *mut RECT as *mut _, 0);
        let pos = POINT {
            x: work.left + (work.right - work.left - w as i32) / 2,
            y: work.bottom - h as i32 - (48.0 * scale) as i32,
        };

        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT,
            class.as_ptr(),
            std::ptr::null(),
            WS_POPUP,
            pos.x,
            pos.y,
            w as i32,
            h as i32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            ReleaseDC(std::ptr::null_mut(), screen);
            return Err(format!("overlay window: {}", std::io::Error::last_os_error()));
        }

        // One 32-bit bitmap, kept for the life of the process.
        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..std::mem::zeroed()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let dib = CreateDIBSection(screen, &bmi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        let dc = CreateCompatibleDC(screen);
        ReleaseDC(std::ptr::null_mut(), screen);
        if dib.is_null() || bits.is_null() || dc.is_null() {
            return Err("overlay bitmap".into());
        }
        SelectObject(dc, dib as _);

        UI.with(|u| {
            *u.borrow_mut() = Some(Ui {
                state: 0,
                frame: 0,
                bars: [0.0; 5],
                scale,
                canvas: Canvas::new(w, h),
                fonts: load_fonts(),
                dc,
                bits: bits as *mut u32,
                pos,
            })
        });
        HWND_VAL.store(hwnd as isize, Ordering::Relaxed);
        crate::app::log(&format!("overlay {w}x{h} at {:.0}% scale", scale * 100.0));
    }
    Ok(())
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_OVERLAY => {
            let visible = wparam != State::Hidden as usize && (enabled() || transcript());
            UI.with(|u| {
                if let Some(ui) = u.borrow_mut().as_mut() {
                    ui.state = wparam;
                    ui.frame = 0;
                }
            });
            if visible {
                SetTimer(hwnd, TIMER_ID, 33, None);
                SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE);
                render(hwnd);
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            } else {
                KillTimer(hwnd, TIMER_ID);
                ShowWindow(hwnd, SW_HIDE);
            }
            0
        }
        WM_TIMER => {
            UI.with(|u| {
                if let Some(a) = u.borrow_mut().as_mut() {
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
                }
            });
            render(hwnd);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Draws one frame and hands it to Windows with per-pixel alpha.
unsafe fn render(hwnd: HWND) {
    UI.with(|u| {
        let mut guard = u.borrow_mut();
        let Some(ui) = guard.as_mut() else { return };
        let phase = if ui.state == State::Working as usize { Phase::Working } else { Phase::Listening };
        let working = matches!(phase, Phase::Working);
        let pill = Pill { phase, frame: ui.frame, bars: ui.bars };
        let text = TEXT.lock().unwrap();
        let panel = Panel {
            pieces: &text.pieces,
            draft: &text.draft,
            newest_age: text.newest.map(|t| t.elapsed().as_secs_f32()).unwrap_or(f32::MAX),
            working,
            frame: ui.frame,
        };
        theme::draw(
            &mut ui.canvas,
            ui.scale,
            ui.fonts.as_ref(),
            enabled().then_some(&pill),
            transcript().then_some(&panel),
        );
        drop(text);

        let (w, h) = (ui.canvas.w, ui.canvas.h);
        ui.canvas.write_bgra(std::slice::from_raw_parts_mut(ui.bits, w * h));
        let size = SIZE { cx: w as i32, cy: h as i32 };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        UpdateLayeredWindow(hwnd, std::ptr::null_mut(), &ui.pos, &size, ui.dc, &src, 0, &blend, ULW_ALPHA);
    });
}
