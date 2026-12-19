use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};
use enigo::{Direction, Enigo, Key, Keyboard, Settings};
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use std::error::Error;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use crate::overlay::{self, State};
use crate::sound::{self, Chime};
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
use windows_sys::Win32::System::Threading::{
    CreateMutexW, OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId,
    TranslateMessage, MSG,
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
    sounds: bool,
    overlay: bool,
    transcript: bool,
    clipboard_apps: Vec<String>,
    max_seconds: u32,
}

/// Type into the focused app (true) or only copy to the clipboard (false).
/// Changed live from the tray menu.
static TYPE_INTO_APPS: AtomicBool = AtomicBool::new(true);

pub fn type_into_apps() -> bool {
    TYPE_INTO_APPS.load(Ordering::Relaxed)
}

pub fn set_type_into_apps(on: bool) {
    TYPE_INTO_APPS.store(on, Ordering::Relaxed);
}

pub fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_default()
}

/// Appends a line to dictation.log with a UTC time stamp.
pub fn log(msg: &str) {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now);
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
        % 86_400;
    let line = format!(
        "{:02}:{:02}:{:02} UTC  {msg}",
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    );
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(exe_dir().join("dictation.log"))
    {
        let _ = writeln!(f, "{line}");
    }
}

pub fn config_path() -> PathBuf {
    exe_dir().join("dictation.conf")
}

/// Writes one setting back to dictation.conf, keeping comments and order.
pub fn save_setting(key: &str, value: &str) {
    let path = config_path();
    let raw = std::fs::read_to_string(&path).unwrap_or_default();
    let mut found = false;
    let mut lines: Vec<String> = raw
        .lines()
        .map(|line| {
            let t = line.trim_start();
            let is_key = !t.starts_with('#')
                && t.split_once('=').map(|(k, _)| k.trim() == key).unwrap_or(false);
            if is_key && !found {
                found = true;
                format!("{key} = {value}")
            } else {
                line.to_string()
            }
        })
        .collect();
    if !found {
        lines.push(format!("{key} = {value}"));
    }
    if let Err(e) = std::fs::write(&path, lines.join("\r\n") + "\r\n") {
        log(&format!("could not save {key}: {e}"));
    } else {
        log(&format!("saved {key} = {value}"));
    }
}

/// Starts a fresh copy of the client and exits this one.
pub fn restart() -> ! {
    log("restarting");
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).current_dir(exe_dir()).spawn();
    }
    crate::tray::remove();
    std::process::exit(0);
}

/// Only one client may run. A restart waits for the old one to exit.
fn single_instance() -> bool {
    let name: Vec<u16> = "Local\\home-dictation-client\0".encode_utf16().collect();
    for _ in 0..50 {
        unsafe {
            let h = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
            if !h.is_null() && GetLastError() != ERROR_ALREADY_EXISTS {
                // Held for the life of the process.
                return true;
            }
            if !h.is_null() {
                CloseHandle(h);
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

fn on(v: &str) -> bool {
    matches!(v.to_ascii_lowercase().as_str(), "on" | "yes" | "true" | "1")
}

fn load_config() -> Config {
    let mut cfg = Config {
        server: "192.168.1.50:7878".into(),
        token: String::new(),
        hotkey: "F13".into(),
        toggle: false,
        clipboard_default: false,
        sounds: true,
        overlay: true,
        transcript: true,
        clipboard_apps: vec![],
        max_seconds: 120,
    };
    let raw = std::fs::read_to_string(config_path()).unwrap_or_default();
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
            "sounds" => cfg.sounds = on(value),
            "overlay" => cfg.overlay = on(value),
            "transcript" => cfg.transcript = on(value),
            "formatting" => crate::format::set_from_config(value),
            "max_seconds" => cfg.max_seconds = value.parse().unwrap_or(120),
            _ => {}
        }
    }
    cfg
}

pub fn run() {
    if !single_instance() {
        log("another copy is already running, exiting");
        return;
    }
    let cfg = load_config();
    log(&format!(
        "started v{}: server={} hotkey={} mode={} output={} sounds={} overlay={} transcript={} formatting={} clipboard_apps={:?}",
        env!("CARGO_PKG_VERSION"),
        cfg.server,
        cfg.hotkey,
        if cfg.toggle { "toggle" } else { "hold" },
        if cfg.clipboard_default { "clipboard" } else { "type" },
        cfg.sounds,
        cfg.overlay,
        cfg.transcript,
        crate::format::config_value(),
        cfg.clipboard_apps,
    ));
    sound::set_enabled(cfg.sounds);
    set_type_into_apps(!cfg.clipboard_default);
    // Always created so the tray can turn it on later. Hidden costs nothing.
    overlay::set_enabled(cfg.overlay);
    overlay::set_transcript(cfg.transcript);
    if let Err(e) = overlay::create() {
        log(&format!("overlay unavailable: {e}"));
    }
    if let Err(e) = crate::tray::create(&cfg.hotkey, cfg.toggle) {
        log(&format!("tray icon unavailable: {e}"));
    }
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

    log("hotkey ready");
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
    log(&format!("ERROR {msg}"));
    sound::play(Chime::Error);
}

struct Recording {
    stream: cpal::Stream,
    samples: Arc<Mutex<Vec<i16>>>,
    sample_rate: u32,
    /// Dropping or sending on this tells the streamer the clip is complete.
    stop: Sender<()>,
    streamer: std::thread::JoinHandle<Result<String, String>>,
}

fn worker(rx: Receiver<Cmd>, cfg: Config) {
    // One-off check so the log says straight away if the laptop is down.
    match connect(&cfg) {
        Ok(_) => log(&format!("server {} reachable", cfg.server)),
        Err(e) => log(&format!("WARNING server {} not reachable: {e}", cfg.server)),
    }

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
                    Err(RecvTimeoutError::Timeout) => {
                        log("time limit reached, stopping");
                        Cmd::Stop
                    }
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
            match start_recording(&cfg) {
                Ok(r) => {
                    log(&format!("recording at {} Hz", r.sample_rate));
                    recording = Some((r, Instant::now()));
                    sound::play(Chime::Start);
                    overlay::show(State::Listening);
                    crate::tray::set_recording(true);
                }
                Err(e) => fail(&format!("mic: {e}")),
            }
            continue;
        }

        let Some((rec, started)) = recording.take() else { continue };
        // Dropping the stream closes the microphone, so every sample is in
        // the buffer before the streamer is told to finish.
        drop(rec.stream);
        overlay::set_level(0.0);
        sound::play(Chime::Stop);
        overlay::show(State::Working);
        crate::tray::set_recording(false);
        let _ = rec.stop.send(());

        let samples = rec.samples.lock().unwrap().clone();
        let peak = samples.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        log(&format!(
            "stopped after {:.1}s, {} samples, peak {:.0}%",
            started.elapsed().as_secs_f32(),
            samples.len(),
            peak as f32 / 327.67
        ));

        let sent = Instant::now();
        // Most of the audio is already transcribed if streaming worked.
        // If it failed, send the whole clip in one go instead.
        let result = match rec.streamer.join() {
            Ok(Ok(text)) => Ok(text),
            Ok(Err(e)) => {
                log(&format!("streaming failed ({e}), sending the whole clip"));
                request(&cfg, rec.sample_rate, &samples)
            }
            Err(_) => request(&cfg, rec.sample_rate, &samples),
        };
        overlay::show(State::Hidden);
        match result {
            Ok(text) if text.is_empty() => {
                log(&format!("server returned no text in {:.0?}", sent.elapsed()))
            }
            Ok(text) => {
                log(&format!("got {} chars in {:.0?}", text.chars().count(), sent.elapsed()));
                let text = crate::format::apply(&text);
                if let Err(e) = deliver(&cfg.clipboard_apps, &text) {
                    fail(&format!("output: {e}"));
                }
            }
            // Audible error so a sleeping laptop never fails silently.
            Err(e) => fail(&format!("server {}: {e}", cfg.server)),
        }
    }
}

fn start_recording(cfg: &Config) -> Res<Recording> {
    let max_seconds = cfg.max_seconds;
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
                let (mut sq, mut count) = (0.0f32, 0usize);
                // Downmix to mono i16. The server does the resampling.
                for frame in data.chunks(channels) {
                    if buf.len() >= cap {
                        break;
                    }
                    let sum: f32 = frame.iter().map(|s| f32::from_sample_(*s)).sum();
                    let mono = (sum / frame.len() as f32).clamp(-1.0, 1.0);
                    sq += mono * mono;
                    count += 1;
                    buf.push((mono * 32767.0) as i16);
                }
                if count > 0 {
                    // Loudness for the overlay bars. Speech sits around 0.02 to 0.2 RMS.
                    let rms = (sq / count as f32).sqrt();
                    overlay::set_level((rms * 7.0).min(1.0).sqrt());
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

    let (stop, stop_rx) = channel::<()>();
    let (server, token, buf) = (cfg.server.clone(), cfg.token.clone(), samples.clone());
    // No reply can take longer than the longest recording plus transcription.
    let reply_timeout = Duration::from_secs(max_seconds as u64 + 60);
    let streamer = std::thread::spawn(move || {
        stream_clip(&server, &token, sample_rate, &buf, stop_rx, reply_timeout)
            .map_err(|e| e.to_string())
    });
    Ok(Recording { stream, samples, sample_rate, stop, streamer })
}

fn header(magic: &[u8; 4], token: &str, sample_rate: u32) -> Res<Vec<u8>> {
    if token.len() > 255 {
        return Err("token longer than 255 bytes".into());
    }
    let mut out = Vec::with_capacity(9 + token.len());
    out.extend_from_slice(magic);
    out.push(token.len() as u8);
    out.extend_from_slice(token.as_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    Ok(out)
}

/// Sends audio to the server every 250 ms while recording, so it can
/// transcribe the clip in pieces at each pause. Each piece's text comes
/// straight back and goes to the live transcript. Runs only while
/// recording. Returns the full text once the user stops.
fn stream_clip(
    server: &str,
    token: &str,
    sample_rate: u32,
    samples: &Mutex<Vec<i16>>,
    stop: Receiver<()>,
    reply_timeout: Duration,
) -> Res<String> {
    let mut stream = connect_to(server)?;
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    stream.set_read_timeout(Some(reply_timeout))?;
    stream.write_all(&header(b"DCT4", token, sample_rate)?)?;

    // Replies are read on their own thread so live pieces show up while
    // audio is still being sent.
    let mut reader = stream.try_clone()?;
    let replies = std::thread::spawn(move || -> Result<String, String> {
        loop {
            match read_message(&mut reader).map_err(|e| e.to_string())? {
                (2, piece) => overlay::push_text(&piece),
                (3, draft) => overlay::set_draft(&draft),
                (0, text) => return Ok(text),
                (_, err) => return Err(err),
            }
        }
    });

    let mut sent = 0usize;
    loop {
        let done = !matches!(
            stop.recv_timeout(Duration::from_millis(250)),
            Err(RecvTimeoutError::Timeout)
        );
        let chunk: Vec<i16> = samples.lock().unwrap()[sent..].to_vec();
        if !chunk.is_empty() {
            sent += chunk.len();
            let mut frame = Vec::with_capacity(4 + chunk.len() * 2);
            frame.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
            for s in &chunk {
                frame.extend_from_slice(&s.to_le_bytes());
            }
            stream.write_all(&frame)?;
        }
        if done {
            stream.write_all(&0u32.to_le_bytes())?;
            break;
        }
    }
    Ok(replies.join().map_err(|_| "reply reader crashed")??)
}

fn connect(cfg: &Config) -> Res<TcpStream> {
    connect_to(&cfg.server)
}

fn connect_to(server: &str) -> Res<TcpStream> {
    let addr = server
        .to_socket_addrs()?
        .next()
        .ok_or("server address did not resolve")?;
    Ok(TcpStream::connect_timeout(&addr, Duration::from_millis(1500))?)
}

/// Sends one whole clip and returns the cleaned text. Used when streaming
/// fails. Outbound connection only.
fn request(cfg: &Config, sample_rate: u32, samples: &[i16]) -> Res<String> {
    let mut stream = connect(cfg)?;
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    stream.set_read_timeout(Some(Duration::from_secs(60)))?;

    let mut out = header(b"DCT1", &cfg.token, sample_rate)?;
    out.reserve(4 + samples.len() * 2);
    out.extend_from_slice(&(samples.len() as u32).to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    stream.write_all(&out)?;
    read_reply(&mut stream)
}

fn read_reply(stream: &mut TcpStream) -> Res<String> {
    match read_message(stream)? {
        (0, text) => Ok(text),
        (_, err) => Err(err.into()),
    }
}

/// One server message: status (0 final text, 1 error, 2 live piece, 3 draft
/// of the unfinished piece) and text.
fn read_message(stream: &mut TcpStream) -> Res<(u8, String)> {
    let mut head = [0u8; 5];
    stream.read_exact(&mut head)?;
    let len = u32::from_le_bytes([head[1], head[2], head[3], head[4]]) as usize;
    if len > 1 << 20 {
        return Err("reply too large".into());
    }
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body)?;
    Ok((head[0], String::from_utf8(body)?))
}

fn deliver(clipboard_apps: &[String], text: &str) -> Res<()> {
    // Always on the clipboard, so the text is never lost.
    let copied = match arboard::Clipboard::new().and_then(|mut c| c.set_text(text.to_owned())) {
        Ok(()) => true,
        Err(e) => {
            log(&format!("clipboard: {e}"));
            false
        }
    };

    let app = foreground_exe().unwrap_or_default().to_lowercase();
    // Games in clipboard_apps never get keystrokes. Neither does a window
    // that cannot be identified (elevated or protected).
    let clipboard_only =
        !type_into_apps() || app.is_empty() || clipboard_apps.iter().any(|a| *a == app);

    if clipboard_only {
        if !copied {
            return Err("could not copy to clipboard".into());
        }
        log(&format!("copied to clipboard (focused: {:?})", app));
        sound::play(Chime::Ready);
    } else if copied {
        // Paste instead of typing key by key, so long text lands all at
        // once instead of trickling in. Right Shift is already up by now.
        let mut enigo = Enigo::new(&Settings::default())?;
        enigo.key(Key::Control, Direction::Press)?;
        let pasted = enigo.key(Key::V, Direction::Click);
        enigo.key(Key::Control, Direction::Release)?;
        pasted?;
        log(&format!("pasted into {app}"));
    } else {
        Enigo::new(&Settings::default())?.text(text)?;
        log(&format!("typed into {app} (clipboard failed)"));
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
