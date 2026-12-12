//! Picks where to cut a long recording so pieces can be transcribed while
//! the user is still talking.
//!
//! Cuts land in the quietest 30 ms of a window, which is almost always a
//! pause between words, so no word is split in half.

/// Do not cut until at least this much audio is waiting.
const MIN_SECONDS: f32 = 10.0;
/// Pieces are never shorter than this.
const EARLIEST_CUT: f32 = 5.0;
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

    let mut best = (f32::MAX, from);
    let mut start = from;
    while start + frame <= to {
        let energy: f32 = pending[start..start + frame].iter().map(|s| s * s).sum();
        if energy < best.0 {
            best = (energy, start + frame / 2);
        }
        start += frame / 2;
    }
    Some(best.1)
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
        assert_eq!(find_cut(&noise(16_000 * 9, 0.3, &mut s), 16_000), None);
    }

    #[test]
    fn cuts_in_the_pause() {
        let mut s = 7;
        let rate = 16_000;
        // 7 s of "speech", 0.3 s pause, 5 s of "speech".
        let mut audio = noise(rate * 7, 0.3, &mut s);
        audio.extend(noise(rate * 3 / 10, 0.001, &mut s));
        audio.extend(noise(rate * 5, 0.3, &mut s));
        let cut = find_cut(&audio, rate as u32).unwrap();
        let pause = rate * 7..rate * 7 + rate * 3 / 10;
        assert!(pause.contains(&cut), "cut at {cut}, pause is {pause:?}");
    }

    #[test]
    fn never_cuts_too_early() {
        let mut s = 3;
        let rate = 16_000;
        // Silence at 1 s must be ignored, the piece would be too short.
        let mut audio = noise(rate, 0.3, &mut s);
        audio.extend(noise(rate / 2, 0.0, &mut s));
        audio.extend(noise(rate * 10, 0.3, &mut s));
        assert!(find_cut(&audio, rate as u32).unwrap() >= rate * 5);
    }
}
