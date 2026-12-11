//! Filler word removal. Plain token pass, no LLM, runs in microseconds.
//!
//! Only unambiguous fillers are dropped. "like" is never touched because it
//! is a real word far more often than it is a filler.

use regex::Regex;
use std::sync::OnceLock;

fn is_filler(core: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"^(?:u+m+|u+h+|u+h+m+|e+r+m*|a+h+|h+m+|mm+|m+h+m+)$").unwrap()
    });
    re.is_match(core)
}

fn you_know() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    // Only the comma-bounded aside, so "do you know him" is left alone.
    RE.get_or_init(|| Regex::new(r"(?i),\s*you know\s*,").unwrap())
}

fn ends_sentence(tok: &str) -> bool {
    tok.ends_with(['.', '!', '?'])
}

fn capitalise(tok: &str) -> String {
    let mut chars = tok.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

pub fn strip_fillers(text: &str) -> String {
    let text = you_know().replace_all(text, ",");
    let mut out: Vec<String> = Vec::new();
    // True when the next kept word starts a sentence.
    let mut sentence_start = true;

    for tok in text.split_whitespace() {
        let core: String = tok
            .trim_matches(|c: char| !c.is_alphanumeric())
            .to_lowercase();

        if !core.is_empty() && is_filler(&core) {
            // Keep the sentence ending if the filler carried it: "I think, uh." -> "I think."
            if let Some(term) = tok.chars().rev().find(|c| matches!(c, '.' | '!' | '?')) {
                if let Some(prev) = out.last_mut() {
                    if !ends_sentence(prev) {
                        let trimmed = prev.trim_end_matches([',', ';', ':']).to_string();
                        *prev = trimmed + &term.to_string();
                    }
                }
                sentence_start = true;
            }
            continue;
        }

        if sentence_start {
            out.push(capitalise(tok));
        } else {
            out.push(tok.to_string());
        }
        sentence_start = ends_sentence(tok);
    }

    out.join(" ")
}

#[cfg(test)]
mod tests {
    use super::strip_fillers;

    #[test]
    fn drops_basic_fillers() {
        assert_eq!(strip_fillers("I um think it works"), "I think it works");
        assert_eq!(strip_fillers("Well, um, I think so."), "Well, I think so.");
        assert_eq!(strip_fillers("Uh, hello there."), "Hello there.");
        assert_eq!(strip_fillers("Ummm uhh hmm okay"), "Okay");
    }

    #[test]
    fn keeps_sentence_endings() {
        assert_eq!(strip_fillers("I think, uh. Next one."), "I think. Next one.");
        assert_eq!(strip_fillers("Done. Um, so we go."), "Done. So we go.");
    }

    #[test]
    fn leaves_real_words_alone() {
        assert_eq!(strip_fillers("I like this umbrella"), "I like this umbrella");
        assert_eq!(strip_fillers("Do you know him?"), "Do you know him?");
        assert_eq!(strip_fillers("The summer hummus error"), "The summer hummus error");
    }

    #[test]
    fn drops_comma_bounded_you_know() {
        assert_eq!(
            strip_fillers("It was, you know, pretty good."),
            "It was, pretty good."
        );
    }

    #[test]
    fn empty_and_only_fillers() {
        assert_eq!(strip_fillers(""), "");
        assert_eq!(strip_fillers("Um. Uh."), "");
    }
}
