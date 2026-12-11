use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};
use enigo::{Enigo, Keyboard, Settings};
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use std::error::Error;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Diagnostics::Debug::MessageBeep;
use windows_sys::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId,
    TranslateMessage, MB_ICONASTERISK, MB_ICONHAND, MB_OK, MSG,
};

type Res<T> = Result<T, Box<dyn Error>>;

/// What the hotkey asks the worker to do.
pub enum Cmd {
    Start,
    Stop,
    Toggle,
}

struct Config {
    server: String,
    token: String,
    hotkey: String,
    toggle: bool,
    clipboard_default: bool,
    clipboard_apps: Vec<String>,
    max_seconds: u32,
}

fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_default()
}

fn log(msg: &str) {
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(exe_dir().join("dictation.log"))
    {
        let _ = writeln!(f, "{msg}");
    }
}

fn load_config() -> Config {
    let mut cfg = Config {
        server: "192.168.1.50:7878".into(),
        token: String::new(),
        hotkey: "F13".into(),
        toggle: false,
        clipboard_default: false,
        clipboard_apps: vec![],
        max_seconds: 120,
    };
    let raw = std::fs::read_to_string(exe_dir().join("dictation.conf")).unwrap_or_default();
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let value = value.trim();
        match key.trim() {
            "server" => cfg.server = value.into(),
            "token" => cfg.token = value.into(),
            "hotkey" => cfg.hotkey = value.into(),
            "mode" => cfg.toggle = value.eq_ignore_ascii_case("toggle"),
            "default_mode" => cfg.clipboard_default = value.eq_ignore_ascii_case("clipboard"),
            "clipboard_apps" => {
                cfg.clipboard_apps = value
                    .split(',')
                    .map(|s| s.trim().to_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect()
            }
            "max_seconds" => cfg.max_seconds = value.parse().unwrap_or(120),
            _ => {}
        }
    }
    cfg
}

pub fn run() {
    let cfg = load_config();
    let (tx, rx) = channel::<Cmd>();
    let toggle = cfg.toggle;

    // Kept alive until the message loop ends.
    let mut _manager: Option<GlobalHotKeyManager> = None;

    if let Some((make, e0)) = crate::rawkey::parse(&cfg.hotkey) {
        // A lone modifier such as RightShift. Observed through Raw Input,
        // so the key still works normally everywhere.
        if let Err(e) = crate::rawkey::install(make, e0, toggle, tx) {
            return fail(&format!("hotkey {:?}: {e}", cfg.hotkey));
        }
    } else {
        let manager = match GlobalHotKeyManager::new() {
            Ok(m) => m,
            Err(e) => return fail(&format!("hotkey manager: {e}")),
        };
        let hotkey: HotKey = match cfg.hotkey.parse() {
            Ok(h) => h,
            Err(e) => return fail(&format!("bad hotkey {:?}: {e}", cfg.hotkey)),
        };
        if let Err(e) = manager.register(hotkey) {
            return fail(&format!("could not register {:?}: {e}", cfg.hotkey));
        }
        // The callback runs on this thread's message loop, so it only
        // forwards the event. All real work happens on the worker thread.
        GlobalHotKeyEvent::set_event_handler(Some(move |e: GlobalHotKeyEvent| {
            let cmd = match (toggle, e.state) {
                (true, HotKeyState::Pressed) => Cmd::Toggle,
                (true, HotKeyState::Released) => return,
                (false, HotKeyState::Pressed) => Cmd::Start,
                (false, HotKeyState::Released) => Cmd::Stop,
            };
            let _ = tx.send(cmd);
        }));
        _manager = Some(manager);
    }

    std::thread::spawn(move || worker(rx, cfg));

    // Blocks in the kernel until a message arrives. This is the idle state.
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn fail(msg: &str) {
    log(msg);
    unsafe { MessageBeep(MB_ICONHAND) };
}

struct Recording {
    stream: cpal::Stream,
    samples: Arc<Mutex<Vec<i16>>>,
    sample_rate: u32,
}

fn worker(rx: Receiver<Cmd>, cfg: Config) {
    let mut recording: Option<(Recording, Instant)> = None;
    loop {
        // Idle: block forever. Recording: wake at the time limit so a
        // forgotten toggle cannot leave the microphone open.
        let cmd = match &recording {
            None => match rx.recv() {
                Ok(c) => c,
                Err(_) => return,
            },
            Some((_, started)) => {
                let limit = Duration::from_secs(cfg.max_seconds as u64);
                match rx.recv_timeout(limit.saturating_sub(started.elapsed())) {
                    Ok(c) => c,
                    Err(RecvTimeoutError::Timeout) => Cmd::Stop,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
        };

        let start = match (&cmd, recording.is_some()) {
            (Cmd::Start, false) | (Cmd::Toggle, false) => true,
            (Cmd::Stop, true) | (Cmd::Toggle, true) => false,
            _ => continue,
        };

        if start {
            match start_recording(cfg.max_seconds) {
                Ok(r) => {
                    recording = Some((r, Instant::now()));
                    // In toggle mode there is no held key to tell you it is live.
                    if cfg.toggle {
                        unsafe { MessageBeep(MB_ICONASTERISK) };
                    }
                }
                Err(e) => fail(&format!("mic: {e}")),
            }
            continue;
        }

        let Some((rec, _)) = recording.take() else { continue };
        // Dropping the stream closes the microphone.
        drop(rec.stream);
        let samples = std::mem::take(&mut *rec.samples.lock().unwrap());
        match request(&cfg, rec.sample_rate, &samples) {
            Ok(text) if text.is_empty() => {}
            Ok(text) => {
                if let Err(e) = deliver(&cfg, &text) {
                    fail(&format!("output: {e}"));
                }
            }
            // Audible error so a sleeping laptop never fails silently.
            Err(e) => fail(&format!("server {}: {e}", cfg.server)),
        }
    }
}

fn start_recording(max_seconds: u32) -> Res<Recording> {
    let device = cpal::default_host()
        .default_input_device()
        .ok_or("no default microphone")?;
    let supported = device.default_input_config()?;
    let sample_rate = supported.sample_rate();
    let channels = supported.channels() as usize;
    let cap = sample_rate as usize * max_seconds as usize;
    let samples = Arc::new(Mutex::new(Vec::with_capacity(sample_rate as usize * 10)));

    fn build<T>(
        device: &cpal::Device,
        config: cpal::StreamConfig,
        channels: usize,
        cap: usize,
        sink: Arc<Mutex<Vec<i16>>>,
    ) -> Res<cpal::Stream>
    where
        T: SizedSample,
        f32: FromSample<T>,
    {
        let stream = device.build_input_stream(
            config,
            move |data: &[T], _: &cpal::InputCallbackInfo| {
                let mut buf = sink.lock().unwrap();
                // Downmix to mono i16. The server does the resampling.
                for frame in data.chunks(channels) {
                    if buf.len() >= cap {
                        break;
                    }
                    let sum: f32 = frame.iter().map(|s| f32::from_sample_(*s)).sum();
                    let mono = (sum / frame.len() as f32).clamp(-1.0, 1.0);
                    buf.push((mono * 32767.0) as i16);
                }
            },
            |e| log(&format!("stream: {e}")),
            None,
        )?;
        Ok(stream)
    }

    let config = supported.config();
    let sink = samples.clone();
    let stream = match supported.sample_format() {
        SampleFormat::F32 => build::<f32>(&device, config, channels, cap, sink)?,
        SampleFormat::I16 => build::<i16>(&device, config, channels, cap, sink)?,
        SampleFormat::I32 => build::<i32>(&device, config, channels, cap, sink)?,
        SampleFormat::U16 => build::<u16>(&device, config, channels, cap, sink)?,
        other => return Err(format!("unsupported sample format {other}").into()),
    };
    stream.play()?;
    Ok(Recording { stream, samples, sample_rate })
}

/// Sends one clip and returns the cleaned text. Outbound connection only.
fn request(cfg: &Config, sample_rate: u32, samples: &[i16]) -> Res<String> {
    if cfg.token.len() > 255 {
        return Err("token longer than 255 bytes".into());
    }
    let addr = cfg
        .server
        .to_socket_addrs()?
        .next()
        .ok_or("server address did not resolve")?;
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(1500))?;
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;

    let mut out = Vec::with_capacity(16 + cfg.token.len() + samples.len() * 2);
    out.extend_from_slice(b"DCT1");
    out.push(cfg.token.len() as u8);
    out.extend_from_slice(cfg.token.as_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(samples.len() as u32).to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    stream.write_all(&out)?;

    let mut head = [0u8; 5];
    stream.read_exact(&mut head)?;
    let len = u32::from_le_bytes([head[1], head[2], head[3], head[4]]) as usize;
    if len > 1 << 20 {
        return Err("reply too large".into());
    }
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body)?;
    let text = String::from_utf8(body)?;
    if head[0] != 0 {
        return Err(text.into());
    }
    Ok(text)
}

fn deliver(cfg: &Config, text: &str) -> Res<()> {
    let app = foreground_exe().unwrap_or_default().to_lowercase();
    // If the focused app cannot be identified (elevated or protected process),
    // fall back to the clipboard so nothing is ever typed into an unknown window.
    let to_clipboard = cfg.clipboard_default
        || app.is_empty()
        || cfg.clipboard_apps.iter().any(|a| *a == app);
    if to_clipboard {
        arboard::Clipboard::new()?.set_text(text.to_owned())?;
        // Short beep means the text is ready to paste.
        unsafe { MessageBeep(MB_OK) };
    } else {
        let mut enigo = Enigo::new(&Settings::default())?;
        enigo.text(text)?;
    }
    Ok(())
}

/// Exe name of the focused window, for example "Overwatch.exe".
fn foreground_exe() -> Option<String> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(handle);
        if ok == 0 {
            return None;
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        path.rsplit(['\\', '/']).next().map(str::to_owned)
    }
}
