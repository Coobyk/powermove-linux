//! Tesseract reading captions as Powermove draws them (the presets in
//! `pm-captions/src/styles.json`) over footage-like frames, as stills and
//! through an encoded video. Skipped without `tesseract` (with English
//! data) unless `PM_OCR_REQUIRE` is set; the video test also needs `ffmpeg`.
use ab_glyph::{Font, FontVec, PxScale, ScaleFont, VariableFont, point};
use std::io::Write;
use std::process::{Command, Stdio};

fn reader_here() -> bool {
    match pm_ocr::unavailable() {
        None => true,
        Some(why) if std::env::var_os("PM_OCR_REQUIRE").is_some() => {
            panic!("PM_OCR_REQUIRE: {why}")
        }
        Some(why) => {
            eprintln!("skipped: {why}");
            false
        }
    }
}

fn font(weight: f32) -> FontVec {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../../engine/crates/pm-text/tests/fixtures/Geist-Variable.ttf"
    );
    let mut font =
        FontVec::try_from_vec(std::fs::read(path).expect("Geist fixture")).expect("font");
    font.set_variation(b"wght", weight);
    font
}

type Rgb = [u8; 3];

/// A frame of RGBA8 pixels.
struct Frame {
    w: usize,
    h: usize,
    px: Vec<u8>,
}

/// Deterministic footage: smooth blotches of colour, as an out-of-focus
/// shot looks to a reader (no letters, plenty of edges and tones).
fn footage(w: usize, h: usize, seed: u64) -> Frame {
    let mut state = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    let mut next = || {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (state >> 33) as u32
    };
    const CELL: usize = 48;
    let (gw, gh) = (w / CELL + 2, h / CELL + 2);
    let grid: Vec<[f32; 3]> = (0..gw * gh)
        .map(|_| [next() % 256, next() % 256, next() % 256].map(|v| v as f32))
        .collect();
    let mut px = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            let (fx, fy) = (x as f32 / CELL as f32, y as f32 / CELL as f32);
            let (ix, iy) = (fx as usize, fy as usize);
            let (tx, ty) = (fx - ix as f32, fy - iy as f32);
            let (tx, ty) = (tx * tx * (3. - 2. * tx), ty * ty * (3. - 2. * ty));
            let at = |gx: usize, gy: usize| grid[gy * gw + gx];
            for c in 0..3 {
                let top = at(ix, iy)[c] * (1. - tx) + at(ix + 1, iy)[c] * tx;
                let bottom = at(ix, iy + 1)[c] * (1. - tx) + at(ix + 1, iy + 1)[c] * tx;
                px.push((top * (1. - ty) + bottom * ty) as u8);
            }
            px.push(255);
        }
    }
    Frame { w, h, px }
}

/// How a caption is drawn: a preset's look.
#[derive(Clone, Copy)]
struct Look {
    weight: f32,
    size: f32,
    fill: Rgb,
    /// Outline colour, width (px) and opacity.
    stroke: Option<(Rgb, f32, f32)>,
    /// Plate colour, opacity and padding (px).
    plate: Option<(Rgb, f32, f32)>,
    /// One word in another colour (a highlight preset's spoken word).
    highlight: Option<(usize, Rgb)>,
    upper: bool,
}

const WHITE: Rgb = [255, 255, 255];
const BLACK: Rgb = [0, 0, 0];

/// pm-captions' presets, as they draw at a 1080-wide frame scaled to the
/// frame read.
fn presets() -> Vec<(&'static str, Look)> {
    let base = Look {
        weight: 600.,
        size: 56.,
        fill: WHITE,
        stroke: Some((BLACK, 3., 1.)),
        plate: None,
        highlight: None,
        upper: false,
    };
    vec![
        ("classic", base),
        (
            "boxed",
            Look {
                weight: 500.,
                size: 48.,
                stroke: None,
                plate: Some((BLACK, 0.72, 14.)),
                ..base
            },
        ),
        (
            "whisper",
            Look {
                weight: 400.,
                size: 38.,
                stroke: Some((BLACK, 2., 0.6)),
                ..base
            },
        ),
        (
            "spotlight",
            Look {
                weight: 800.,
                size: 64.,
                stroke: Some((BLACK, 4., 1.)),
                highlight: Some((1, [0x24, 0xD5, 0xFF])),
                ..base
            },
        ),
        (
            "pop",
            Look {
                weight: 900.,
                size: 82.,
                stroke: Some((BLACK, 7., 1.)),
                highlight: Some((0, [0xFF, 0xD4, 0x3B])),
                upper: true,
                ..base
            },
        ),
        (
            "cinematic",
            Look {
                weight: 300.,
                size: 44.,
                stroke: Some((BLACK, 2., 0.4)),
                ..base
            },
        ),
        (
            "documentary",
            Look {
                weight: 500.,
                size: 40.,
                stroke: Some((BLACK, 2., 0.7)),
                ..base
            },
        ),
        (
            "paper",
            Look {
                weight: 500.,
                size: 46.,
                fill: [0x15, 0x15, 0x15],
                stroke: None,
                plate: Some((WHITE, 0.94, 16.)),
                ..base
            },
        ),
    ]
}

fn blend(px: &mut [u8], c: Rgb, a: f32) {
    for k in 0..3 {
        px[k] = (f32::from(px[k]) * (1. - a) + f32::from(c[k]) * a).round() as u8;
    }
}

/// Draws `text` centred on `cy` (a fraction of the frame's height) and
/// returns its box (fractions).
fn caption(frame: &mut Frame, text: &str, look: Look, cy: f64) -> [f64; 4] {
    let text = if look.upper {
        text.to_uppercase()
    } else {
        text.to_owned()
    };
    let font = font(look.weight);
    let scale = PxScale::from(look.size * frame.w.min(frame.h) as f32 / 1080.);
    let sf = font.as_scaled(scale);
    // Glyph coverage per word: (word index, coverage) over the frame.
    let (w, h) = (frame.w, frame.h);
    let mut cover = vec![0f32; w * h];
    let mut word_of = vec![usize::MAX; w * h];
    let width: f32 = text.chars().map(|c| sf.h_advance(sf.glyph_id(c))).sum();
    let mut x = (w as f32 - width) / 2.;
    let baseline = (cy * h as f64) as f32 + (sf.ascent() + sf.descent()) / 2.;
    let mut word = 0;
    for c in text.chars() {
        if c == ' ' {
            word += 1;
        }
        let g = sf
            .glyph_id(c)
            .with_scale_and_position(scale, point(x, baseline));
        x += sf.h_advance(sf.glyph_id(c));
        if let Some(o) = font.outline_glyph(g) {
            let b = o.px_bounds();
            o.draw(|gx, gy, v| {
                let (px, py) = (b.min.x as i64 + gx as i64, b.min.y as i64 + gy as i64);
                if (0..w as i64).contains(&px) && (0..h as i64).contains(&py) {
                    let i = py as usize * w + px as usize;
                    cover[i] = cover[i].max(v);
                    if v > 0.3 {
                        word_of[i] = word;
                    }
                }
            });
        }
    }
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
    for (i, &v) in cover.iter().enumerate() {
        if v > 0. {
            let (px, py) = (i % w, i / w);
            (x0, y0, x1, y1) = (x0.min(px), y0.min(py), x1.max(px), y1.max(py));
        }
    }
    if let Some((color, opacity, pad)) = look.plate {
        let pad = (pad * w.min(h) as f32 / 1080.) as usize;
        for y in y0.saturating_sub(pad)..(y1 + pad).min(h) {
            for x in x0.saturating_sub(pad)..(x1 + pad).min(w) {
                blend(&mut frame.px[(y * w + x) * 4..], color, opacity);
            }
        }
    }
    if let Some((color, width, opacity)) = look.stroke {
        let r = (width * w.min(h) as f32 / 1080.).max(1.);
        let ri = r.ceil() as i64;
        let mut outline = vec![0f32; w * h];
        for y in y0.saturating_sub(ri as usize)..(y1 + ri as usize + 1).min(h) {
            for x in x0.saturating_sub(ri as usize)..(x1 + ri as usize + 1).min(w) {
                let mut best = 0f32;
                for dy in -ri..=ri {
                    for dx in -ri..=ri {
                        let d = ((dx * dx + dy * dy) as f32).sqrt();
                        let (sx, sy) = (x as i64 + dx, y as i64 + dy);
                        if d <= r + 0.5
                            && (0..w as i64).contains(&sx)
                            && (0..h as i64).contains(&sy)
                        {
                            best = best
                                .max(cover[sy as usize * w + sx as usize] * (r + 0.5 - d).min(1.));
                        }
                    }
                }
                outline[y * w + x] = best;
            }
        }
        for (i, &v) in outline.iter().enumerate() {
            if v > 0. {
                blend(&mut frame.px[i * 4..], color, v * opacity);
            }
        }
    }
    for (i, &v) in cover.iter().enumerate() {
        if v > 0. {
            let fill = match look.highlight {
                Some((k, c)) if word_of[i] == k => c,
                _ => look.fill,
            };
            blend(&mut frame.px[i * 4..], fill, v);
        }
    }
    [
        x0 as f64 / w as f64,
        y0 as f64 / h as f64,
        x1 as f64 / w as f64,
        y1 as f64 / h as f64,
    ]
}

/// How the app compares words (`captions_seen::tokens`/`same_word`).
fn tokens(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|w| {
            w.chars()
                .filter(|c| c.is_alphanumeric())
                .flat_map(char::to_uppercase)
                .collect::<String>()
        })
        .filter(|w| w.chars().count() >= 2)
        .collect()
}
fn same_word(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if a.len().min(b.len()) < 4 || a.len().abs_diff(b.len()) > 1 {
        return false;
    }
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let next = (row[j + 1] + 1)
                .min(row[j] + 1)
                .min(prev + usize::from(ca != cb));
            prev = row[j + 1];
            row[j + 1] = next;
        }
    }
    row[b.len()] <= 1
}

/// The cue's words the lines show, and whether a line holding them sits
/// on the drawn box.
fn seen(lines: &[pm_ocr::Line], cue: &str, drawn: [f64; 4]) -> (usize, usize, bool) {
    let want = tokens(cue);
    let read: Vec<String> = lines.iter().flat_map(|l| tokens(&l.text)).collect();
    let shown = want
        .iter()
        .filter(|w| read.iter().any(|r| same_word(w, r)))
        .count();
    let placed = lines.iter().any(|l| {
        let b = l.bounds;
        let cy = (b[1] + b[3]) / 2.;
        tokens(&l.text)
            .iter()
            .any(|r| want.iter().any(|w| same_word(w, r)))
            && cy >= drawn[1] - 0.01
            && cy <= drawn[3] + 0.01
            && b[0] >= drawn[0] - 0.05
            && b[2] <= drawn[2] + 0.05
    });
    (shown, want.len(), placed)
}

const CUES: [&str; 4] = [
    "Stop working for free",
    "what nobody tells you",
    "Twenty dollars a month",
    "decisions matter",
];

#[test]
fn every_caption_preset_reads_back_over_footage_where_it_was_drawn() {
    if !reader_here() {
        return;
    }
    let mut failed = vec![];
    let mut cases = 0;
    let started = std::time::Instant::now();
    for (p, (name, look)) in presets().into_iter().enumerate() {
        for (k, cue) in CUES.iter().enumerate() {
            // Portrait reels and landscape footage, at the read-back size
            // (1280 on the long side).
            let (w, h) = if (p + k) % 2 == 0 {
                (720, 1280)
            } else {
                (1280, 720)
            };
            let mut frame = footage(w, h, (p * 31 + k) as u64);
            let cy = [0.72, 0.62, 0.85, 0.5][k];
            let drawn = caption(&mut frame, cue, look, cy);
            let lines = pm_ocr::lines(&frame.px, w as u32, h as u32);
            let (shown, want, placed) = seen(&lines, cue, drawn);
            cases += 1;
            if shown * 2 < want || shown == 0 || !placed {
                failed.push(format!(
                    "{name} {w}x{h} “{cue}”: {shown}/{want} placed={placed} read {:?}",
                    lines.iter().map(|l| &l.text).collect::<Vec<_>>()
                ));
            }
        }
    }
    eprintln!("{cases} caption frames in {:?}", started.elapsed());
    assert!(
        failed.is_empty(),
        "{} of {cases} not read:\n{}",
        failed.len(),
        failed.join("\n")
    );
}

#[test]
fn footage_without_text_reads_no_words() {
    if !reader_here() {
        return;
    }
    for seed in 0..6 {
        let (w, h) = if seed % 2 == 0 {
            (720, 1280)
        } else {
            (1280, 720)
        };
        let frame = footage(w, h, 1000 + seed);
        let lines = pm_ocr::lines(&frame.px, w as u32, h as u32);
        let words: Vec<&pm_ocr::Line> = lines
            .iter()
            .filter(|l| {
                l.text
                    .split_whitespace()
                    .any(|t| t.chars().filter(|c| c.is_alphanumeric()).count() >= 4)
            })
            .collect();
        assert!(words.is_empty(), "seed {seed}: {lines:?}");
    }
}

#[test]
fn a_title_and_a_tag_are_two_lines_in_their_places() {
    if !reader_here() {
        return;
    }
    let (w, h) = (1280, 720);
    let mut frame = footage(w, h, 77);
    let look = presets()[1].1;
    let tag = caption(
        &mut frame,
        "Berlin, Germany",
        Look { size: 40., ..look },
        0.12,
    );
    let title = caption(
        &mut frame,
        "Anna Schmidt",
        Look {
            size: 64.,
            ..presets()[0].1
        },
        0.8,
    );
    let lines = pm_ocr::lines(&frame.px, w as u32, h as u32);
    for (text, drawn) in [("Berlin, Germany", tag), ("Anna Schmidt", title)] {
        let (shown, want, placed) = seen(&lines, text, drawn);
        assert!(shown == want && placed, "{text}: {lines:?}");
    }
}

fn have(tool: &str) -> bool {
    Command::new(tool)
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Encodes `frames` (RGBA8, `w`×`h`, at `fps`) to an H.264 (or MPEG-4)
/// file, as an export writes yuv420p.
fn encode(path: &std::path::Path, frames: &[Vec<u8>], w: usize, h: usize, fps: u32) -> bool {
    let codecs = Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let codec = if codecs.contains("libx264") {
        "libx264"
    } else {
        "mpeg4"
    };
    let size = format!("{w}x{h}");
    let rate = fps.to_string();
    let mut child = Command::new("ffmpeg")
        .args([
            "-v", "error", "-y", "-f", "rawvideo", "-pix_fmt", "rgba", "-s", &size, "-r", &rate,
            "-i", "-", "-c:v", codec, "-pix_fmt", "yuv420p", "-q:v", "4", "-crf", "23",
        ])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .expect("ffmpeg");
    let mut stdin = child.stdin.take().unwrap();
    for f in frames {
        stdin.write_all(f).unwrap();
    }
    drop(stdin);
    child.wait().is_ok_and(|s| s.success())
}

/// The frame of `path` shown at `at` seconds, decoded to RGBA8.
fn decode(path: &std::path::Path, at: f64, w: usize, h: usize) -> Vec<u8> {
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-ss", &format!("{at:.4}"), "-i"])
        .arg(path)
        .args(["-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgba", "-"])
        .output()
        .expect("ffmpeg");
    assert_eq!(
        out.stdout.len(),
        w * h * 4,
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

#[test]
fn captions_burned_into_an_encoded_video_read_back_at_their_times() {
    if !reader_here() {
        return;
    }
    if !have("ffmpeg") {
        if std::env::var_os("PM_OCR_REQUIRE").is_some() {
            panic!("PM_OCR_REQUIRE: no ffmpeg");
        }
        eprintln!("skipped: no ffmpeg");
        return;
    }
    // A 9:16 reel at the read-back size: three cues of 1 s with a gap, the
    // footage drifting under them.
    let (w, h, fps) = (720, 1280, 30u32);
    let cues = [
        (0.0, 1.0, "I got rich"),
        (1.0, 2.0, "STOP WORKING FOR FREE"),
        (2.6, 3.6, "keep going"),
    ];
    let looks = presets();
    let mut frames = vec![];
    let mut drawn = [[0.; 4]; 3];
    for n in 0..(3.6 * fps as f64) as usize {
        let t = n as f64 / fps as f64;
        let mut frame = footage(w, h, 5 + (n / 10) as u64);
        for (k, (a, b, text)) in cues.iter().enumerate() {
            if (*a..*b).contains(&t) {
                drawn[k] = caption(
                    &mut frame,
                    text,
                    [looks[0].1, looks[4].1, looks[7].1][k],
                    0.7,
                );
            }
        }
        frames.push(frame.px);
    }
    let dir = tempdir();
    let path = dir.join("reel.mp4");
    assert!(encode(&path, &frames, w, h, fps), "encode");
    for (k, (a, b, text)) in cues.iter().enumerate() {
        let at = ((a + b) / 2. * fps as f64).floor() / fps as f64 + 0.5 / fps as f64;
        let lines = pm_ocr::lines(&decode(&path, at, w, h), w as u32, h as u32);
        let (shown, want, placed) = seen(&lines, text, drawn[k]);
        assert!(
            shown * 2 >= want && shown > 0 && placed,
            "“{text}” at {at:.3}: {lines:?}"
        );
    }
    // Between the second and third cue no caption shows.
    let lines = pm_ocr::lines(
        &decode(&path, 2.3 + 0.5 / fps as f64, w, h),
        w as u32,
        h as u32,
    );
    let read: Vec<String> = lines.iter().flat_map(|l| tokens(&l.text)).collect();
    for (_, _, text) in cues {
        assert!(
            !tokens(text)
                .iter()
                .any(|t| t.len() >= 4 && read.iter().any(|r| same_word(t, r))),
            "gap reads {lines:?}"
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}

fn tempdir() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("pm-ocr-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
