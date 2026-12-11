//! Hotkey on a lone modifier key (for example Right Shift), read through
//! Raw Input.
//!
//! RegisterHotKey cannot bind a bare modifier, and it would swallow the key.
//! Raw Input only observes: the key still reaches the focused app, and this
//! code is not in the input path, so it cannot add input lag. The process
//! wakes for a few microseconds per keystroke and is otherwise blocked.

use crate::app::Cmd;
use std::cell::RefCell;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::{
    GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE,
    RAWINPUTHEADER, RIDEV_INPUTSINK, RID_INPUT, RIM_TYPEKEYBOARD,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, RegisterClassW, WM_INPUT, WNDCLASSW, WS_POPUP,
};

/// A tap longer than this is treated as holding the modifier, not a tap.
const TAP_MAX: Duration = Duration::from_millis(400);

const RI_KEY_BREAK: u16 = 1;
const RI_KEY_E0: u16 = 2;

/// Scan code and extended flag for the supported modifier keys.
pub fn parse(name: &str) -> Option<(u16, bool)> {
    let key: String = name
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect::<String>()
        .to_lowercase();
    match key.as_str() {
        "rightshift" | "rshift" | "shiftright" => Some((0x36, false)),
        "leftshift" | "lshift" | "shiftleft" => Some((0x2A, false)),
        "rightctrl" | "rctrl" | "rightcontrol" | "controlright" => Some((0x1D, true)),
        "rightalt" | "ralt" | "altright" => Some((0x38, true)),
        _ => None,
    }
}

struct State {
    make: u16,
    e0: bool,
    toggle: bool,
    tx: Sender<Cmd>,
    /// When the target key went down, if it is down.
    down_at: Option<Instant>,
    /// Another key was pressed while the target was down, so it was used as
    /// a modifier (typing a capital) and is not a tap.
    used_as_modifier: bool,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// Creates a hidden message window on the calling thread and starts
/// receiving keyboard events. The caller must then run a message loop.
pub fn install(make: u16, e0: bool, toggle: bool, tx: Sender<Cmd>) -> Result<(), String> {
    STATE.with(|s| {
        *s.borrow_mut() = Some(State {
            make,
            e0,
            toggle,
            tx,
            down_at: None,
            used_as_modifier: false,
        })
    });

    let class: Vec<u16> = "dictation_rawkey\0".encode_utf16().collect();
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
            // A hidden top-level window, never shown. Message-only windows
            // are not reliable targets for background raw input.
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
            return Err(format!("message window: {}", std::io::Error::last_os_error()));
        }
        // Generic desktop page, keyboard usage. INPUTSINK delivers events
        // while another window (the game) has focus.
        let device = RAWINPUTDEVICE {
            usUsagePage: 0x01,
            usUsage: 0x06,
            dwFlags: RIDEV_INPUTSINK,
            hwndTarget: hwnd,
        };
        if RegisterRawInputDevices(&device, 1, std::mem::size_of::<RAWINPUTDEVICE>() as u32) == 0 {
            return Err(format!("raw input: {}", std::io::Error::last_os_error()));
        }
    }
    Ok(())
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_INPUT {
        let mut raw: RAWINPUT = std::mem::zeroed();
        let mut size = std::mem::size_of::<RAWINPUT>() as u32;
        let got = GetRawInputData(
            lparam as HRAWINPUT,
            RID_INPUT,
            &mut raw as *mut RAWINPUT as *mut _,
            &mut size,
            std::mem::size_of::<RAWINPUTHEADER>() as u32,
        );
        if got != u32::MAX && raw.header.dwType == RIM_TYPEKEYBOARD {
            let kb = raw.data.keyboard;
            // VKey 0xFF marks the fake shift events some keys generate.
            if kb.VKey != 0xFF {
                on_key(kb.MakeCode, kb.Flags & RI_KEY_E0 != 0, kb.Flags & RI_KEY_BREAK != 0);
            }
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn on_key(make: u16, e0: bool, released: bool) {
    STATE.with(|s| {
        let mut guard = s.borrow_mut();
        let Some(st) = guard.as_mut() else { return };
        let is_target = make == st.make && e0 == st.e0;

        if !is_target {
            if !released && st.down_at.is_some() {
                st.used_as_modifier = true;
            }
            return;
        }

        if !released {
            // Ignore auto-repeat while the key is held.
            if st.down_at.is_none() {
                st.down_at = Some(Instant::now());
                st.used_as_modifier = false;
                if !st.toggle {
                    let _ = st.tx.send(Cmd::Start);
                }
            }
            return;
        }

        let Some(down_at) = st.down_at.take() else { return };
        let held = down_at.elapsed();
        if !st.toggle {
            let _ = st.tx.send(Cmd::Stop);
        } else if st.used_as_modifier {
            // Typing a capital: not a tap. Not logged, it happens constantly.
        } else if held <= TAP_MAX {
            let _ = st.tx.send(Cmd::Toggle);
        } else {
            crate::app::log(&format!("key held {} ms, too long for a tap", held.as_millis()));
        }
    });
}
