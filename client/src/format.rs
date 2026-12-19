//! Optional clean-up of the transcribed text: each kind of capitalisation
//! or punctuation can be kept or stripped on its own. Applied to the live
//! transcript and to the final text. Changed live from the tray menu and
//! saved as one `formatting` line in dictation.conf listing what to keep.

#![cfg_attr(not(windows), allow(dead_code))]

use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Capitals,
    Periods,
    Commas,
    Questions,
    Exclamations,
    Apostrophes,
    /// Colons, semicolons, quotes, dashes and hyphens.
    Symbols,
}

/// Every kind, in menu order, with its config word and menu label.
pub const KINDS: [(Kind, &str, &str); 7] = [
    (Kind::Capitals, "capitals", "Capital letters"),
    (Kind::Periods, "periods", "Full stops ."),
    (Kind::Commas, "commas", "Commas ,"),
    (Kind::Questions, "questions", "Question marks ?"),
    (Kind::Exclamations, "exclamations", "Exclamation marks !"),
    (Kind::Apostrophes, "apostrophes", "Apostrophes '"),
    (Kind::Symbols, "symbols", "Other: colons, quotes, dashes"),
];

const ALL: u8 = (1 << KINDS.len()) - 1;

/// Bit set of the kinds that are kept. Everything by default.
static KEEP: AtomicU8 = AtomicU8::new(ALL);

fn bit(kind: Kind) -> u8 {
    1 << KINDS.iter().position(|k| k.0 == kind).unwrap()
}

pub fn keeps(kind: Kind) -> bool {
    KEEP.load(Ordering::Relaxed) & bit(kind) != 0
}

pub fn toggle(kind: Kind) {
    KEEP.fetch_xor(bit(kind), Ordering::Relaxed);
}

/// Reads the config value: a comma list of kinds to keep, "all" or "none".
pub fn set_from_config(value: &str) {
    let mut keep = 0;
    for word in value.split(',').map(|w| w.trim().to_ascii_lowercase()) {
        match word.as_str() {
            "all" => keep = ALL,
            "none" | "" => {}
            w => match KINDS.iter().find(|k| k.1 == w) {
                Some(k) => keep |= bit(k.0),
                None => crate_log(&format!("formatting: unknown word {w:?}, ignored")),
            },
        }
    }
    KEEP.store(keep, Ordering::Relaxed);
}

/// The config value for the current settings.
pub fn config_value() -> String {
    let words: Vec<&str> = KINDS.iter().filter(|k| keeps(k.0)).map(|k| k.1).collect();
    match words.len() {
        0 => "none".into(),
        n if n == KINDS.len() => "all".into(),
        _ => words.join(", "),
    }
}

#[cfg(windows)]
fn crate_log(msg: &str) {
    crate::app::log(msg);
}

#[cfg(not(windows))]
fn crate_log(_msg: &str) {}

/// Applies the current settings.
pub fn apply(text: &str) -> String {
    apply_with(text, KEEP.load(Ordering::Relaxed))
}

fn apply_with(text: &str, keep: u8) -> String {
    if keep == ALL {
        return text.to_string();
    }
    let has = |kind| keep & bit(kind) != 0;
    let chars: Vec<char> = text.chars().collect();
    let digit = |i: Option<usize>| i.and_then(|i| chars.get(i)).is_some_and(|c| c.is_ascii_digit());
    let mut out = String::with_capacity(text.len());

    for (i, &c) in chars.iter().enumerate() {
        // Points and commas inside numbers (3.5, 1,000) are never touched.
        let in_number = digit(i.checked_sub(1)) && digit(Some(i + 1));
        let kept = match c {
            '.' | '…' => has(Kind::Periods) || in_number,
            ',' => has(Kind::Commas) || in_number,
            '?' => has(Kind::Questions),
            '!' => has(Kind::Exclamations),
            '\'' | '’' | '‘' => has(Kind::Apostrophes),
            ':' | ';' | '"' | '“' | '”' | '—' | '–' => has(Kind::Symbols),
            '-' => {
                if !has(Kind::Symbols) {
                    // "well-known" becomes "well known", not "wellknown".
                    out.push(' ');
                }
                has(Kind::Symbols)
            }
            _ => true,
        };
        if !kept {
            continue;
        }
        if has(Kind::Capitals) {
            out.push(c);
        } else {
            out.extend(c.to_lowercase());
        }
    }
    // Removing a dash or quote can leave double spaces.
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keep(kinds: &[Kind]) -> u8 {
        kinds.iter().fold(0, |m, &k| m | bit(k))
    }

    #[test]
    fn everything_kept_changes_nothing() {
        let s = "Hello, I'm here. Are you? Yes!";
        assert_eq!(apply_with(s, ALL), s);
    }

    #[test]
    fn commas_only() {
        let s = "Okay, so I don't know. Is it 3.5 or 1,000? Well-known: \"yes\" — fine!";
        assert_eq!(
            apply_with(s, keep(&[Kind::Commas])),
            "okay, so i dont know is it 3.5 or 1,000 well known yes fine"
        );
    }

    #[test]
    fn each_kind_is_independent() {
        let s = "Hi, it's me. Ok?";
        assert_eq!(apply_with(s, ALL & !bit(Kind::Capitals)), "hi, it's me. ok?");
        assert_eq!(apply_with(s, ALL & !bit(Kind::Periods)), "Hi, it's me Ok?");
        assert_eq!(apply_with(s, ALL & !bit(Kind::Apostrophes)), "Hi, its me. Ok?");
        assert_eq!(apply_with(s, ALL & !bit(Kind::Questions)), "Hi, it's me. Ok");
        assert_eq!(apply_with(s, ALL & !bit(Kind::Commas)), "Hi it's me. Ok?");
    }

    #[test]
    fn config_round_trip() {
        set_from_config("commas");
        assert_eq!(config_value(), "commas");
        assert!(keeps(Kind::Commas) && !keeps(Kind::Capitals));
        toggle(Kind::Capitals);
        assert_eq!(config_value(), "capitals, commas");
        set_from_config("all");
        assert_eq!(config_value(), "all");
        set_from_config("none");
        assert_eq!(config_value(), "none");
        set_from_config("all");
    }
}
