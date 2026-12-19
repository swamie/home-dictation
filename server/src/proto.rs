//! Streaming receive loop, kept free of the model so it can be tested.

use crate::segment;
use std::io::Read;
use std::net::TcpStream;
use std::sync::mpsc::{channel, TryRecvError};
use std::time::Instant;

pub fn read_u32(r: &mut impl Read) -> std::io::Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

pub fn read_samples(r: &mut impl Read, n: usize) -> std::io::Result<Vec<f32>> {
    let mut raw = vec![0u8; n * 2];
    r.read_exact(&mut raw)?;
    Ok(raw
        .chunks_exact(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0)
        .collect())
}

enum Frame {
    Audio(Vec<f32>),
    End,
    Failed(String),
}

/// New audio needed before another draft, in seconds.
const DRAFT_EVERY: f32 = 0.6;
/// Unfinished pieces longer than this get no drafts, to keep the laptop
/// from re-reading a long stretch over and over.
const DRAFT_MAX_SECONDS: u32 = 10;

/// Reads audio frames on a second thread and transcribes finished pieces on
/// this one, so the network never waits on the model. Each finished piece's
/// text goes to `on_piece` as soon as it is ready, the tail included.
/// Returns the pieces' text joined with spaces, without filler removal.
///
/// With `on_draft`, whenever the model has caught up with the audio, the
/// unfinished piece is also transcribed as a rough draft so words show up
/// while the user is still mid-sentence. Drafts never delay real pieces:
/// they only run when no audio is waiting, so a slow laptop just sends
/// fewer of them.
pub fn stream_pieces(
    stream: &mut TcpStream,
    rate: u32,
    max_seconds: u32,
    transcribe: &mut dyn FnMut(Vec<f32>) -> Result<String, String>,
    on_piece: &mut dyn FnMut(&str),
    mut on_draft: Option<&mut dyn FnMut(&str)>,
) -> Result<String, String> {
    let mut reader = stream.try_clone().map_err(|e| e.to_string())?;
    let (tx, rx) = channel::<Frame>();
    let max_frame = rate * 10;
    let reader_thread = std::thread::spawn(move || loop {
        let frame = match read_u32(&mut reader) {
            Ok(0) => Frame::End,
            Ok(n) if n > max_frame => Frame::Failed(format!("frame of {n} samples is too large")),
            Ok(n) => match read_samples(&mut reader, n as usize) {
                Ok(s) => Frame::Audio(s),
                Err(e) => Frame::Failed(e.to_string()),
            },
            Err(e) => Frame::Failed(e.to_string()),
        };
        let last = !matches!(frame, Frame::Audio(_));
        if tx.send(frame).is_err() || last {
            return;
        }
    });

    let started = Instant::now();
    let mut pending: Vec<f32> = Vec::new();
    let mut pieces: Vec<String> = Vec::new();
    let mut total = 0usize;
    // Length of `pending` when the last draft was made.
    let mut drafted = 0usize;
    loop {
        let frame = match rx.try_recv() {
            Ok(f) => f,
            Err(TryRecvError::Disconnected) => return Err("connection closed".into()),
            Err(TryRecvError::Empty) => {
                let fresh = pending.len().saturating_sub(drafted);
                let due = pending.len() >= rate as usize / 2
                    && pending.len() <= (rate * DRAFT_MAX_SECONDS) as usize
                    && fresh >= (rate as f32 * DRAFT_EVERY) as usize;
                if let (true, Some(draft)) = (due, on_draft.as_mut()) {
                    drafted = pending.len();
                    // A failed draft is not worth ending the recording for.
                    if let Ok(text) = transcribe(pending.clone()) {
                        draft(&text);
                    }
                    continue;
                }
                rx.recv().map_err(|_| "connection closed".to_string())?
            }
        };
        match frame {
            Frame::Audio(chunk) => {
                total += chunk.len();
                if total > (rate * max_seconds) as usize {
                    return Err("clip too long".into());
                }
                pending.extend_from_slice(&chunk);
                while let Some(cut) = segment::find_cut(&pending, rate) {
                    let piece: Vec<f32> = pending.drain(..cut).collect();
                    drafted = drafted.saturating_sub(cut);
                    let t = Instant::now();
                    let secs = piece.len() as f32 / rate as f32;
                    let text = transcribe(piece)?;
                    eprintln!(
                        "  piece {}: {secs:.1}s in {:.0?}, {:.1?} behind live",
                        pieces.len() + 1,
                        t.elapsed(),
                        // Audio still waiting: if this keeps growing the laptop
                        // cannot keep up and the wait after stopping grows too.
                        std::time::Duration::from_secs_f32(pending.len() as f32 / rate as f32),
                    );
                    if !text.is_empty() {
                        on_piece(&text);
                        pieces.push(text);
                    }
                }
            }
            Frame::End => break,
            Frame::Failed(e) => return Err(e),
        }
    }
    let _ = reader_thread.join();

    // Only the tail is left, so this is the only wait after the user stops.
    let tail_started = Instant::now();
    let tail_secs = pending.len() as f32 / rate as f32;
    let text = transcribe(pending)?;
    if !text.is_empty() {
        on_piece(&text);
        pieces.push(text);
    }
    eprintln!(
        "streamed {:.1}s at {rate} Hz in {} piece(s); last {tail_secs:.1}s took {:.0?} after stop ({:.1?} total)",
        total as f32 / rate as f32,
        pieces.len(),
        tail_started.elapsed(),
        started.elapsed()
    );
    Ok(pieces.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;

    /// Builds frames exactly like the Windows client does.
    fn frame(samples: &[i16]) -> Vec<u8> {
        let mut f = (samples.len() as u32).to_le_bytes().to_vec();
        for s in samples {
            f.extend_from_slice(&s.to_le_bytes());
        }
        f
    }

    fn run(chunks: Vec<Vec<i16>>, rate: u32) -> (Result<String, String>, Vec<usize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = std::thread::spawn(move || {
            let mut s = TcpStream::connect(addr).unwrap();
            for c in chunks {
                s.write_all(&frame(&c)).unwrap();
            }
            s.write_all(&0u32.to_le_bytes()).unwrap();
            s
        });
        let (mut conn, _) = listener.accept().unwrap();
        let mut sizes = Vec::new();
        let mut fake = |audio: Vec<f32>| {
            sizes.push(audio.len());
            Ok(format!("[{}]", sizes.len()))
        };
        let mut seen = Vec::new();
        let out = stream_pieces(&mut conn, rate, 120, &mut fake, &mut |t| seen.push(t.to_string()), None);
        drop(client.join().unwrap());
        // Every piece was reported live, in order, before the final reply.
        if let Ok(text) = &out {
            assert_eq!(seen.join(" "), *text);
        }
        (out, sizes)
    }

    #[test]
    fn short_clip_is_one_piece() {
        let rate = 16_000;
        let chunks = vec![vec![1000i16; 4000]; 12]; // 3 s in 250 ms frames
        let (out, sizes) = run(chunks, rate);
        assert_eq!(out.unwrap(), "[1]");
        assert_eq!(sizes, vec![48_000]);
    }

    #[test]
    fn long_clip_is_split_and_nothing_is_lost() {
        let rate = 16_000;
        let mut chunks = Vec::new();
        // 40 s of loud audio with a quiet 0.3 s gap every 8 s.
        for i in 0..160 {
            let quiet = i % 32 == 31;
            chunks.push(vec![if quiet { 0 } else { 8000 }; 4000]);
        }
        let (out, sizes) = run(chunks, rate);
        let out = out.unwrap();
        assert!(sizes.len() >= 3, "expected several pieces, got {sizes:?}");
        assert_eq!(sizes.iter().sum::<usize>(), 160 * 4000, "samples lost");
        assert!(*sizes.last().unwrap() < rate as usize * 10, "tail too long: {sizes:?}");
        assert!(out.starts_with("[1] [2]"), "{out}");
    }

    #[test]
    fn drafts_show_up_and_do_not_change_the_result() {
        let rate = 16_000;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = std::thread::spawn(move || {
            let mut s = TcpStream::connect(addr).unwrap();
            // 2 s of talking, sent in real time so the model keeps catching up.
            for _ in 0..8 {
                s.write_all(&frame(&[8000i16; 4000])).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
            s.write_all(&0u32.to_le_bytes()).unwrap();
            s
        });
        let (mut conn, _) = listener.accept().unwrap();
        let mut fake = |audio: Vec<f32>| Ok(format!("{}ms", audio.len() / 16));
        let mut drafts = Vec::new();
        let mut on_draft = |t: &str| drafts.push(t.to_string());
        let out = stream_pieces(&mut conn, rate, 120, &mut fake, &mut |_| {}, Some(&mut on_draft));
        drop(client.join().unwrap());
        assert_eq!(out.unwrap(), "2000ms");
        assert!(!drafts.is_empty(), "no drafts");
    }

    #[test]
    fn rejects_oversized_clip() {
        let rate = 8_000;
        let chunks = vec![vec![500i16; 8000]; 125]; // 125 s, over the 120 s cap
        let (out, _) = run(chunks, rate);
        assert_eq!(out.unwrap_err(), "clip too long");
    }
}
