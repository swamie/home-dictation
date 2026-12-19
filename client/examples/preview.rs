//! Renders the overlay to PNG files with the same drawing code the client
//! uses, so the look can be checked without a Windows machine.
//!
//!   cargo run -p dictation-client --example preview -- <font.ttf> <out_dir> [scale]

#[path = "../src/format.rs"]
mod format;
#[path = "../src/theme.rs"]
mod theme;

use theme::{Canvas, Fonts, Panel, Phase, Pill};

fn save(c: &Canvas, path: &std::path::Path) {
    let file = std::io::BufWriter::new(std::fs::File::create(path).unwrap());
    let mut enc = png::Encoder::new(file, c.w as u32, c.h as u32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().unwrap().write_image_data(&c.to_rgba8()).unwrap();
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let font = ab_glyph::FontArc::try_from_vec(std::fs::read(&args[0]).unwrap()).unwrap();
    let out = std::path::Path::new(&args[1]);
    let scale: f32 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1.0);
    let fonts = Fonts { body: font };
    let (w, h) = theme::window_size(scale);
    let mut c = Canvas::new(w, h);

    let listening = Pill { phase: Phase::Listening, frame: 0, bars: [0.35, 0.7, 0.95, 0.6, 0.3] };
    let working = Pill { phase: Phase::Working, frame: 0, bars: [0.0; 5] };
    let pieces: Vec<String> = [
        "Okay so for the dictation can we make it look a little bit more futuristic.",
        "I like the little beep sound and I like how it works,",
        "but there are two main problems with it.",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();

    let frames: [(&str, Option<&Pill>, Option<Panel>); 4] = [
        ("1-listening-empty", Some(&listening), Some(Panel { draft: "", pieces: &[], newest_age: 9.0, working: false, frame: 25 })),
        ("2-listening-text", Some(&listening), Some(Panel { draft: "but there are two", pieces: &pieces[..2], newest_age: 0.15, working: false, frame: 0 })),
        ("3-working-text", Some(&working), Some(Panel { draft: "", pieces: &pieces, newest_age: 9.0, working: true, frame: 0 })),
        ("4-pill-only", Some(&listening), None),
    ];
    for (name, pill, panel) in frames {
        theme::draw(&mut c, scale, Some(&fonts), pill, panel.as_ref());
        save(&c, &out.join(format!("{name}.png")));
    }

    // The same words with only commas kept.
    format::set_from_config("commas");
    let plain: Vec<String> = pieces[..2].iter().map(|p| format::apply(p)).collect();
    let draft = format::apply("But there are two");
    let panel = Panel { draft: &draft, pieces: &plain, newest_age: 0.15, working: false, frame: 0 };
    theme::draw(&mut c, scale, Some(&fonts), Some(&listening), Some(&panel));
    save(&c, &out.join("5-commas-only.png"));
}
