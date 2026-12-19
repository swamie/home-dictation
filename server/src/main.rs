//! Dictation server. Runs on the laptop, keeps the Parakeet model loaded and
//! answers one clip at a time over plain TCP.
//!
//! Usage:
//!   dictation-server <model_dir>                  listen on 0.0.0.0:7878
//!   dictation-server <model_dir> --bench clip.wav transcribe a WAV and print timing
//!
//! Environment:
//!   DICT_BIND      listen address, default 0.0.0.0:7878
//!   DICT_TOKEN     shared secret the client must send (optional, recommended)
//!   DICT_THREADS   CPU threads for inference, default 6
//!   DICT_HOTWORDS  path to a text file, one name or term per line (optional)
//!
//! Wire format, all integers little endian:
//!   one-shot:  "DCT1" | u8 token_len | token | u32 sample_rate | u32 n_samples | i16 mono samples
//!   streaming: "DCT2" | u8 token_len | token | u32 sample_rate
//!              then frames of u32 n_samples | i16 mono samples, ended by a frame with n = 0
//!   live:      "DCT3", same as DCT2, but each piece's text is also sent back
//!              as soon as it is transcribed, as a message with status 2
//!   drafts:    "DCT4", same as DCT3, plus rough drafts of the unfinished piece
//!              as messages with status 3. Each draft replaces the last one.
//!   response:  u8 status (0 ok, 1 error, 2 live piece, 3 draft) | u32 len | utf8 text
//!
//! Streaming lets long recordings be transcribed in pieces while the user is
//! still talking, so only the last few seconds are left when they stop.

mod filter;
mod resample;
mod proto;
mod segment;

use parakeet_rs::{ExecutionConfig, ParakeetTDT, TimestampMode, Transcriber};
use std::error::Error;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

type Res<T> = Result<T, Box<dyn Error>>;

/// Clips shorter than this are treated as an accidental tap.
const MIN_SECONDS: f32 = 0.35;
/// Clips quieter than this RMS (of full scale) are treated as silence.
/// Both gates stop the model inventing text from nothing.
const MIN_RMS: f32 = 0.004;
/// Hard cap on one clip.
const MAX_SECONDS: u32 = 180;

fn main() -> Res<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(model_dir) = args.first() else {
        eprintln!("usage: dictation-server <model_dir> [--bench clip.wav]");
        std::process::exit(2);
    };

    let threads = std::env::var("DICT_THREADS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(6);

    let started = Instant::now();
    let env = parakeet_rs::ort::init().build()?;
    let config = ExecutionConfig::new()
        .with_environment(env)
        .with_intra_threads(threads);
    let mut model = ParakeetTDT::from_pretrained(model_dir, Some(config))?;

    if let Ok(path) = std::env::var("DICT_HOTWORDS") {
        let raw = std::fs::read_to_string(&path)?;
        let words: Vec<&str> = raw.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        if !words.is_empty() {
            model.set_hotwords(&words, 1.0);
            eprintln!("loaded {} hotwords from {path}", words.len());
        }
    }
    eprintln!("model loaded in {:.1?} ({threads} threads)", started.elapsed());

    if args.get(1).map(String::as_str) == Some("--bench") {
        let wav = args.get(2).ok_or("--bench needs a WAV path")?;
        return bench(&mut model, wav);
    }

    let bind = std::env::var("DICT_BIND").unwrap_or_else(|_| "0.0.0.0:7878".into());
    let token = std::env::var("DICT_TOKEN").unwrap_or_default();
    if token.is_empty() {
        eprintln!("warning: DICT_TOKEN is not set, anyone on the LAN can use this server");
    }
    let listener = TcpListener::bind(&bind)?;
    eprintln!("listening on {bind}");

    for conn in listener.incoming() {
        let mut stream = match conn {
            Ok(s) => s,
            Err(e) => {
                eprintln!("accept failed: {e}");
                continue;
            }
        };
        let peer = stream.peer_addr().map(|a| a.to_string()).unwrap_or_default();
        let reply = match handle(&mut stream, &mut model, &token) {
            Ok(text) => {
                eprintln!("{peer}: {text:?}");
                (0u8, text)
            }
            Err(e) => {
                eprintln!("{peer}: error: {e}");
                (1u8, e.to_string())
            }
        };
        let _ = send_reply(&mut stream, reply.0, &reply.1);
    }
    Ok(())
}

fn send_reply(stream: &mut TcpStream, status: u8, text: &str) -> std::io::Result<()> {
    let mut out = Vec::with_capacity(5 + text.len());
    out.push(status);
    out.extend_from_slice(&(text.len() as u32).to_le_bytes());
    out.extend_from_slice(text.as_bytes());
    stream.write_all(&out)
}

fn read_u32(stream: &mut TcpStream) -> std::io::Result<u32> {
    proto::read_u32(stream)
}

fn handle(stream: &mut TcpStream, model: &mut ParakeetTDT, token: &str) -> Res<String> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    stream.set_nodelay(true)?;

    let mut magic = [0u8; 4];
    stream.read_exact(&mut magic)?;
    let (streaming, live, drafts) = match &magic {
        b"DCT1" => (false, false, false),
        b"DCT2" => (true, false, false),
        b"DCT3" => (true, true, false),
        b"DCT4" => (true, true, true),
        _ => return Err("bad magic".into()),
    };

    let mut len = [0u8; 1];
    stream.read_exact(&mut len)?;
    let mut got = vec![0u8; len[0] as usize];
    stream.read_exact(&mut got)?;
    if !constant_time_eq(&got, token.as_bytes()) {
        return Err("bad token".into());
    }

    let sample_rate = read_u32(stream)?;
    if !(8_000..=192_000).contains(&sample_rate) {
        return Err(format!("unsupported sample rate {sample_rate}").into());
    }
    if streaming {
        return handle_stream(stream, model, sample_rate, live, drafts);
    }

    let n_samples = read_u32(stream)?;
    if n_samples > sample_rate * MAX_SECONDS {
        return Err("clip too long".into());
    }
    let samples = read_samples(stream, n_samples as usize)?;

    let started = Instant::now();
    let seconds = samples.len() as f32 / sample_rate as f32;
    let text = transcribe(model, samples, sample_rate)?;
    eprintln!("{seconds:.1}s of audio at {sample_rate} Hz in {:.0?}", started.elapsed());
    Ok(filter::strip_fillers(&text))
}

fn read_samples(stream: &mut TcpStream, n: usize) -> std::io::Result<Vec<f32>> {
    proto::read_samples(stream, n)
}

fn handle_stream(
    stream: &mut TcpStream,
    model: &mut ParakeetTDT,
    rate: u32,
    live: bool,
    drafts: bool,
) -> Res<String> {
    let mut writer = stream.try_clone()?;
    let mut draft_writer = stream.try_clone()?;
    let mut run = |audio: Vec<f32>| transcribe(model, audio, rate).map_err(|e| e.to_string());
    let mut on_piece = |text: &str| {
        if live {
            let clean = filter::strip_fillers(text);
            if !clean.is_empty() {
                // A failed write shows up as an error on the final reply.
                let _ = send_reply(&mut writer, 2, &clean);
            }
        }
    };
    let mut on_draft = |text: &str| {
        let _ = send_reply(&mut draft_writer, 3, &filter::strip_fillers(text));
    };
    let draft: Option<&mut dyn FnMut(&str)> = if drafts { Some(&mut on_draft) } else { None };
    let text = proto::stream_pieces(stream, rate, MAX_SECONDS, &mut run, &mut on_piece, draft)?;
    Ok(filter::strip_fillers(&text))
}

fn transcribe(model: &mut ParakeetTDT, samples: Vec<f32>, sample_rate: u32) -> Res<String> {
    let seconds = samples.len() as f32 / sample_rate as f32;
    if seconds < MIN_SECONDS {
        eprintln!("clip too short ({seconds:.2}s), ignored");
        return Ok(String::new());
    }
    let rms = (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt();
    if rms < MIN_RMS {
        eprintln!("clip is silent (rms {rms:.4}), ignored. Check the mic on the gaming PC");
        return Ok(String::new());
    }
    // The model only accepts 16 kHz. Windows mics are usually 48 kHz.
    let samples = resample::resample(&samples, sample_rate, 16_000);
    let result = model.transcribe_samples(samples, 16_000, 1, Some(TimestampMode::Sentences))?;
    Ok(result.text.trim().to_string())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn bench(model: &mut ParakeetTDT, path: &str) -> Res<()> {
    let mut reader = hound::WavReader::open(path)?;
    let spec = reader.spec();
    let interleaved: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader.samples::<f32>().collect::<Result<_, _>>()?,
        hound::SampleFormat::Int => {
            let scale = (1i64 << (spec.bits_per_sample - 1)) as f32;
            reader
                .samples::<i32>()
                .map(|s| s.map(|v| v as f32 / scale))
                .collect::<Result<_, _>>()?
        }
    };
    let ch = spec.channels.max(1) as usize;
    let mono: Vec<f32> = interleaved
        .chunks(ch)
        .map(|f| f.iter().sum::<f32>() / f.len() as f32)
        .collect();
    let seconds = mono.len() as f32 / spec.sample_rate as f32;

    // First run includes warm-up, so run twice and report both.
    for run in 1..=2 {
        let started = Instant::now();
        let text = filter::strip_fillers(&transcribe(model, mono.clone(), spec.sample_rate)?);
        let took = started.elapsed();
        println!(
            "run {run}: {seconds:.1}s audio in {took:.0?} ({:.1}x real time)\n{text}",
            seconds / took.as_secs_f32()
        );
    }

    // What streaming does: pieces are done while you talk, only the tail is
    // left when you stop.
    let mut pending = mono;
    let mut n = 0;
    while let Some(cut) = segment::find_cut(&pending, spec.sample_rate) {
        let piece: Vec<f32> = pending.drain(..cut).collect();
        transcribe(model, piece, spec.sample_rate)?;
        n += 1;
    }
    let started = Instant::now();
    transcribe(model, pending, spec.sample_rate)?;
    println!(
        "streamed: {n} piece(s) done while talking, wait after stop {:.0?}",
        started.elapsed()
    );
    Ok(())
}
