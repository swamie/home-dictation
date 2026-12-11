//! Resampling to the 16 kHz the model expects.
//!
//! Windows microphones usually run at 48 kHz, and the model rejects anything
//! that is not 16 kHz. This is a windowed-sinc resampler: it low-passes below
//! the new Nyquist frequency while it interpolates, so there is no aliasing.
//! A 10 second clip takes a few milliseconds.

use std::f32::consts::PI;

/// Taps on each side of the centre. 16 is plenty for speech.
const HALF_TAPS: i64 = 16;

pub fn resample(input: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || input.is_empty() {
        return input.to_vec();
    }
    let ratio = from as f64 / to as f64;
    let out_len = ((input.len() as f64) / ratio).floor() as usize;
    // Cutoff relative to the input rate. When downsampling, cut at the
    // output Nyquist with a little headroom.
    let cutoff = if to < from { 0.95 * to as f64 / from as f64 } else { 0.95 };
    let half = (HALF_TAPS as f64 / cutoff).ceil() as i64;

    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let centre = i as f64 * ratio;
        let first = (centre.floor() as i64 - half + 1).max(0);
        let last = (centre.floor() as i64 + half).min(input.len() as i64 - 1);
        let mut acc = 0.0f64;
        let mut norm = 0.0f64;
        for n in first..=last {
            let x = n as f64 - centre;
            let w = sinc(x * cutoff) * hann(x / (half as f64 + 1.0));
            acc += input[n as usize] as f64 * w;
            norm += w;
        }
        out.push(if norm.abs() > 1e-9 { (acc / norm) as f32 } else { 0.0 });
    }
    out
}

fn sinc(x: f64) -> f64 {
    if x.abs() < 1e-9 {
        1.0
    } else {
        let px = std::f64::consts::PI * x;
        px.sin() / px
    }
}

/// Hann window over [-1, 1].
fn hann(x: f64) -> f64 {
    if x.abs() >= 1.0 {
        0.0
    } else {
        0.5 * (1.0 + (std::f64::consts::PI * x).cos())
    }
}

#[allow(dead_code)]
fn tone(freq: f32, rate: u32, seconds: f32) -> Vec<f32> {
    let n = (rate as f32 * seconds) as usize;
    (0..n).map(|i| (2.0 * PI * freq * i as f32 / rate as f32).sin()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn amplitude_at(signal: &[f32], freq: f32, rate: u32) -> f32 {
        // Single-bin DFT, skipping the edges.
        let s = &signal[rate as usize / 10..signal.len() - rate as usize / 10];
        let (mut re, mut im) = (0.0f64, 0.0f64);
        for (i, v) in s.iter().enumerate() {
            let a = 2.0 * std::f64::consts::PI * freq as f64 * i as f64 / rate as f64;
            re += *v as f64 * a.cos();
            im += *v as f64 * a.sin();
        }
        (2.0 * (re * re + im * im).sqrt() / s.len() as f64) as f32
    }

    #[test]
    fn length_and_passthrough() {
        let x = tone(440.0, 48_000, 1.0);
        assert_eq!(resample(&x, 48_000, 16_000).len(), 16_000);
        assert_eq!(resample(&x, 44_100, 16_000).len(), 16_000 * 48_000 / 44_100);
        assert_eq!(resample(&x, 16_000, 16_000), x);
    }

    #[test]
    fn keeps_speech_band() {
        let y = resample(&tone(1_000.0, 48_000, 1.0), 48_000, 16_000);
        let a = amplitude_at(&y, 1_000.0, 16_000);
        assert!((a - 1.0).abs() < 0.05, "1 kHz amplitude {a}");
    }

    #[test]
    fn removes_aliasing() {
        // 12 kHz cannot exist at 16 kHz. Without filtering it folds to 4 kHz.
        let y = resample(&tone(12_000.0, 48_000, 1.0), 48_000, 16_000);
        let a = amplitude_at(&y, 4_000.0, 16_000);
        assert!(a < 0.05, "aliased 4 kHz amplitude {a}");
    }
}
