//! Short chimes, built in memory at first use and played asynchronously.
//! They do not depend on the Windows sound scheme, so they play even when
//! system sounds are turned off.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};

static ENABLED: AtomicBool = AtomicBool::new(true);

pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

#[derive(Clone, Copy)]
pub enum Chime {
    /// Recording started.
    Start,
    /// Recording stopped, sending.
    Stop,
    /// Text is on the clipboard, ready to paste.
    Ready,
    /// Something failed. Always plays, even with sounds off.
    Error,
}

pub fn play(chime: Chime) {
    if !ENABLED.load(Ordering::Relaxed) && !matches!(chime, Chime::Error) {
        return;
    }
    static START: OnceLock<Vec<u8>> = OnceLock::new();
    static STOP: OnceLock<Vec<u8>> = OnceLock::new();
    static READY: OnceLock<Vec<u8>> = OnceLock::new();
    static ERROR: OnceLock<Vec<u8>> = OnceLock::new();
    let wav: &'static [u8] = match chime {
        Chime::Start => START.get_or_init(|| wav(&[(880.0, 0.07), (1318.5, 0.11)], 0.22)),
        Chime::Stop => STOP.get_or_init(|| wav(&[(1318.5, 0.07), (880.0, 0.11)], 0.22)),
        Chime::Ready => READY.get_or_init(|| wav(&[(1760.0, 0.09)], 0.18)),
        Chime::Error => ERROR.get_or_init(|| wav(&[(196.0, 0.14), (0.0, 0.05), (196.0, 0.14)], 0.3)),
    };
    // The buffers live for the whole process, which SND_ASYNC with
    // SND_MEMORY requires.
    unsafe {
        PlaySoundW(
            wav.as_ptr() as *const u16,
            std::ptr::null_mut(),
            SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
        );
    }
}

/// 16-bit mono WAV of soft sine notes. A frequency of 0 is a rest.
fn wav(notes: &[(f32, f32)], volume: f32) -> Vec<u8> {
    const RATE: u32 = 22_050;
    let mut pcm: Vec<i16> = Vec::new();
    for &(freq, secs) in notes {
        let n = (RATE as f32 * secs) as usize;
        for i in 0..n {
            let t = i as f32 / RATE as f32;
            // Quick attack, exponential decay: sounds like a chime, not a beep.
            let attack = (i as f32 / (RATE as f32 * 0.004)).min(1.0);
            let env = attack * (-t * 18.0).exp();
            let s = (2.0 * std::f32::consts::PI * freq * t).sin() * env * volume;
            pcm.push((s * 32767.0) as i16);
        }
    }
    let data_len = (pcm.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&RATE.to_le_bytes());
    out.extend_from_slice(&(RATE * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for s in pcm {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}
