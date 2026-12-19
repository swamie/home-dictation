//! Picks where to cut a recording so pieces can be transcribed, and shown,
//! while the user is still talking.
//!
//! A cut only lands in a real pause (a 30 ms frame much quieter than the
//! speech around it), so no word is split in half. If someone talks for a
//! long time without pausing, it cuts at the quietest point anyway.

/// Do not look for a cut until this much audio is waiting.
const MIN_SECONDS: f32 = 3.0;
/// Pieces are never shorter than this.
const EARLIEST_CUT: f32 = 1.5;
/// Past this, cut at the quietest point even without a clear pause.
const FORCE_SECONDS: f32 = 12.0;
/// A frame counts as a pause when its energy is below this share of the
/// average frame energy in the search window.
const PAUSE_RATIO: f32 = 0.15;
const FRAME_SECONDS: f32 = 0.03;

/// Returns the sample index to cut `pending` at, or None to keep waiting.
pub fn find_cut(pending: &[f32], rate: u32) -> Option<usize> {
    let rate = rate as f32;
    if (pending.len() as f32) < MIN_SECONDS * rate {
        return None;
    }
    let frame = ((FRAME_SECONDS * rate) as usize).max(1);
    let from = (EARLIEST_CUT * rate) as usize;
    let to = pending.len() - frame;

    let (mut best, mut best_at) = (f32::MAX, from);
    let (mut total, mut frames) = (0.0f32, 0usize);
    let mut start = from;
    while start + frame <= to {
        let energy: f32 = pending[start..start + frame].iter().map(|s| s * s).sum();
        total += energy;
        frames += 1;
        if energy < best {
            best = energy;
            best_at = start + frame / 2;
        }
        start += frame / 2;
    }
    let mean = total / frames.max(1) as f32;
    let paused = best <= mean * PAUSE_RATIO;
    let forced = pending.len() as f32 >= FORCE_SECONDS * rate;
    (paused || forced).then_some(best_at)
}

#[cfg(test)]
mod tests {
    use super::find_cut;

    fn noise(n: usize, amp: f32, seed: &mut u32) -> Vec<f32> {
        (0..n)
            .map(|_| {
                *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (*seed >> 8) as f32 / (1u32 << 24) as f32 * 2.0 * amp - amp
            })
            .collect()
    }

    #[test]
    fn waits_for_enough_audio() {
        let mut s = 1;
        let rate = 16_000;
        let mut audio = noise(rate * 2, 0.3, &mut s);
        audio.extend(noise(rate / 2, 0.0, &mut s));
        assert_eq!(find_cut(&audio, rate as u32), None);
    }

    #[test]
    fn cuts_in_the_pause() {
        let mut s = 7;
        let rate = 16_000;
        // 2.5 s of "speech", 0.2 s pause, 1 s of "speech".
        let mut audio = noise(rate * 5 / 2, 0.3, &mut s);
        audio.extend(noise(rate / 5, 0.001, &mut s));
        audio.extend(noise(rate, 0.3, &mut s));
        let cut = find_cut(&audio, rate as u32).unwrap();
        let pause = rate * 5 / 2..rate * 5 / 2 + rate / 5;
        assert!(pause.contains(&cut), "cut at {cut}, pause is {pause:?}");
    }

    #[test]
    fn waits_for_a_pause() {
        let mut s = 5;
        let rate = 16_000;
        // Steady talking with no pause: keep waiting until the force limit.
        assert_eq!(find_cut(&noise(rate * 8, 0.3, &mut s), rate as u32), None);
        assert!(find_cut(&noise(rate * 12, 0.3, &mut s), rate as u32).is_some());
    }

    #[test]
    fn never_cuts_too_early() {
        let mut s = 3;
        let rate = 16_000;
        // Silence at 1 s must be ignored, the piece would be too short.
        let mut audio = noise(rate, 0.3, &mut s);
        audio.extend(noise(rate / 4, 0.0, &mut s));
        audio.extend(noise(rate * 3, 0.3, &mut s));
        if let Some(cut) = find_cut(&audio, rate as u32) {
            assert!(cut >= rate * 3 / 2, "cut at {cut}");
        }
    }
}
