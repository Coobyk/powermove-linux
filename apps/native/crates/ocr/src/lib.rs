//! Text in a frame off macOS: the stand-in for Vision's text recognizer
//! (`VNRecognizeTextRequest`) and its text-rectangle detector. Tesseract
//! reads the frame, through the `tesseract` command (`tesseract-ocr` with
//! English data, `tesseract-ocr-eng`), found on `PATH` or at `PM_TESSERACT`.
//!
//! Tesseract reads dark print on a light page; captions and titles over
//! footage are light letters with a dark outline, shadow or plate, or dark
//! letters on a light card, over moving pictures it reads as letters too.
//! So each frame is read twice, as two pages of black ink on white: the
//! light pixels, then the dark ones. Of each ink only the shapes with a
//! sharp edge are kept (a letter stands off what is around it; a bright
//! sky or a dark coat fades into it), drawn in grey with their
//! anti-aliasing so small letters keep their shape. Each page has the
//! lines drawn in its ink and little of the footage around them; a line
//! both find is kept once.
//!
//! Boxes are `[x0, y0, x1, y1]` fractions of the frame from the top left,
//! as on macOS. Without the reader nothing is found, and [`unavailable`]
//! says why.
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// One line of text in a frame.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    /// Its words, as read, joined by spaces.
    pub text: String,
    /// `[x0, y0, x1, y1]`, fractions of the frame from the top left.
    pub bounds: [f64; 4],
    /// Tesseract's mean confidence in its words, 0–100.
    pub confidence: f64,
}

/// Pixels at least this light (Rec. 601 luma) are the light ink: white and
/// yellow letters, not their outline or the footage's mid tones.
const LIGHT: f32 = 190.;
/// Pixels at most this dark are the dark ink: dark letters on a card.
const DARK: f32 = 60.;
/// A shape of ink is a letter when the pixels just around it are at least
/// this much further from the ink than its threshold.
const EDGE: f32 = 20.;
/// Lumas this far either side of an ink's threshold are drawn in grey.
const RAMP: f32 = 40.;
/// Words read with less confidence are footage taken for letters.
const MIN_CONFIDENCE: f64 = 40.;
/// A read that takes longer is stopped (a stuck reader must not hold up an
/// export's check).
const TIMEOUT: Duration = Duration::from_secs(30);

fn reader() -> Result<&'static PathBuf, &'static str> {
    static FOUND: OnceLock<Result<PathBuf, &'static str>> = OnceLock::new();
    FOUND
        .get_or_init(|| {
            let path = match std::env::var_os("PM_TESSERACT") {
                Some(path) => Some(PathBuf::from(path)).filter(|p| p.is_file()),
                None => std::env::var_os("PATH").and_then(|path| {
                    std::env::split_paths(&path)
                        .map(|dir| dir.join("tesseract"))
                        .find(|p| p.is_file())
                }),
            };
            let Some(path) = path else {
                return Err("there is no `tesseract` command (install tesseract-ocr)");
            };
            // 4.x lists the languages on stdout, some builds on stderr.
            let langs = Command::new(&path)
                .arg("--list-langs")
                .stdin(Stdio::null())
                .output()
                .map_err(|_| "the `tesseract` command does not run")?;
            let listed = [langs.stdout, langs.stderr].iter().any(|out| {
                String::from_utf8_lossy(out)
                    .lines()
                    .any(|l| l.trim() == "eng")
            });
            if !listed {
                return Err("tesseract has no English data (install tesseract-ocr-eng)");
            }
            Ok(path)
        })
        .as_ref()
        .map_err(|e| *e)
}

/// Why text can't be read on this machine; `None` when it can.
pub fn unavailable() -> Option<&'static str> {
    reader().err()
}

/// The lines of text in one RGBA8 frame `w`×`h`, top to bottom. Empty when
/// there are none, the frame is too small, or the reader isn't there (said
/// once on stderr).
pub fn lines(pixels: &[u8], w: u32, h: u32) -> Vec<Line> {
    let (w, h) = (w as usize, h as usize);
    if w < 16 || h < 16 || pixels.len() < w * h * 4 {
        return vec![];
    }
    let path = match reader() {
        Ok(path) => path,
        Err(why) => {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| eprintln!("pm-ocr: text in frames is not read: {why}"));
            return vec![];
        }
    };
    let luma: Vec<f32> = pixels[..w * h * 4]
        .chunks_exact(4)
        .map(|p| 0.299 * f32::from(p[0]) + 0.587 * f32::from(p[1]) + 0.114 * f32::from(p[2]))
        .collect();
    let read_ink = |light| {
        page(&luma, w, h, light)
            .map(|page| read(path, &page, w, h))
            .unwrap_or_default()
    };
    let (light, dark) = std::thread::scope(|scope| {
        let light = scope.spawn(|| read_ink(true));
        let dark = read_ink(false);
        (light.join().unwrap_or_default(), dark)
    });
    merge(light, dark)
}

/// The page (PGM) of one ink, the light (`light`) or the dark: its
/// sharp-edged shapes in black and grey on white. `None` when it has none.
fn page(luma: &[f32], w: usize, h: usize, light: bool) -> Option<Vec<u8>> {
    let inked = |l: f32| if light { l >= LIGHT } else { l <= DARK };
    // Each shape (8-connected) of the ink, numbered from 1.
    let mut shape = vec![0u32; w * h];
    let mut shapes = 0;
    let mut todo = vec![];
    for start in 0..w * h {
        if shape[start] != 0 || !inked(luma[start]) {
            continue;
        }
        shapes += 1;
        shape[start] = shapes;
        todo.push(start);
        while let Some(i) = todo.pop() {
            let (x, y) = (i % w, i / w);
            for ny in y.saturating_sub(1)..=(y + 1).min(h - 1) {
                for nx in x.saturating_sub(1)..=(x + 1).min(w - 1) {
                    let j = ny * w + nx;
                    if shape[j] == 0 && inked(luma[j]) {
                        shape[j] = shapes;
                        todo.push(j);
                    }
                }
            }
        }
    }
    if shapes == 0 {
        return None;
    }
    // The mean luma of the pixels within two of each shape.
    let near = within_two(&shape, w, h);
    let mut sum = vec![0f64; shapes as usize + 1];
    let mut count = vec![0u32; shapes as usize + 1];
    for i in 0..w * h {
        if shape[i] == 0 && near[i] != 0 {
            sum[near[i] as usize] += f64::from(luma[i]);
            count[near[i] as usize] += 1;
        }
    }
    let letter: Vec<bool> = (0..=shapes as usize)
        .map(|s| {
            let around = (sum[s] / f64::from(count[s].max(1))) as f32;
            count[s] > 0
                && if light {
                    around <= LIGHT - EDGE
                } else {
                    around >= DARK + EDGE
                }
        })
        .collect();
    if !letter.contains(&true) {
        return None;
    }
    let kept: Vec<u32> = shape
        .iter()
        .map(|&s| u32::from(letter[s as usize]))
        .collect();
    let drawn = within_two(&kept, w, h);
    let mut page = format!("P5\n{w} {h}\n255\n").into_bytes();
    page.extend(luma.iter().zip(&drawn).map(|(&l, &drawn)| {
        let ink = if light {
            l - (LIGHT - RAMP)
        } else {
            (DARK + RAMP) - l
        };
        if drawn == 0 {
            255
        } else {
            (255. - ink * 255. / (2. * RAMP)).clamp(0., 255.) as u8
        }
    }));
    Some(page)
}

/// The greatest value within two steps across or down (a diamond) of each
/// pixel.
fn within_two(values: &[u32], w: usize, h: usize) -> Vec<u32> {
    let step = |values: &[u32]| {
        let mut out = values.to_vec();
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                let mut most = values[i];
                if x > 0 {
                    most = most.max(values[i - 1]);
                }
                if x + 1 < w {
                    most = most.max(values[i + 1]);
                }
                if y > 0 {
                    most = most.max(values[i - w]);
                }
                if y + 1 < h {
                    most = most.max(values[i + w]);
                }
                out[i] = most;
            }
        }
        out
    };
    step(&step(values))
}

/// One page read: its lines. Empty when the read fails.
fn read(path: &PathBuf, page: &[u8], w: usize, h: usize) -> Vec<Line> {
    // Sparse text (captions, banners and tags, wherever they sit); the page
    // is already black on white; one thread a read, several reads at once.
    let Ok(mut child) = Command::new(path)
        .args([
            "stdin",
            "stdout",
            "-l",
            "eng",
            "--psm",
            "11",
            "-c",
            "tessedit_do_invert=0",
            "tsv",
        ])
        .env("OMP_THREAD_LIMIT", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return vec![];
    };
    let (Some(mut stdin), Some(mut stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill();
        let _ = child.wait();
        return vec![];
    };
    let tsv = std::thread::scope(|scope| {
        // Written beside the read: a large frame fills the pipe before the
        // reader starts.
        scope.spawn(move || {
            let _ = stdin.write_all(page);
        });
        let reading = scope.spawn(move || {
            let mut out = String::new();
            stdout.read_to_string(&mut out).ok().map(|_| out)
        });
        let started = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if started.elapsed() < TIMEOUT => {
                    std::thread::sleep(Duration::from_millis(5))
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
            }
        };
        let out = reading.join().ok().flatten();
        status.filter(|s| s.success()).and(out)
    });
    tsv.map(|tsv| parse(&tsv, w, h)).unwrap_or_default()
}

/// Tesseract's TSV as lines: the confident words of one line joined, in
/// their union. A line of fewer than two letters or digits is left out
/// (footage read as a stray letter).
fn parse(tsv: &str, w: usize, h: usize) -> Vec<Line> {
    let mut found: Vec<((u32, u32, u32), Line, usize)> = vec![];
    for row in tsv.lines().skip(1) {
        let cells: Vec<&str> = row.splitn(12, '\t').collect();
        let [
            level,
            _,
            block,
            par,
            line,
            _,
            left,
            top,
            width,
            height,
            conf,
            text,
        ] = cells[..]
        else {
            continue;
        };
        let text = text.trim();
        let Ok(conf) = conf.trim().parse::<f64>() else {
            continue;
        };
        if level != "5" || conf < MIN_CONFIDENCE || !text.chars().any(char::is_alphanumeric) {
            continue;
        }
        let number = |cell: &str| cell.parse::<f64>().ok();
        let (Some(left), Some(top), Some(width), Some(height)) =
            (number(left), number(top), number(width), number(height))
        else {
            continue;
        };
        let key = (
            block.parse().unwrap_or(0),
            par.parse().unwrap_or(0),
            line.parse().unwrap_or(0),
        );
        let r = [
            (left / w as f64).clamp(0., 1.),
            (top / h as f64).clamp(0., 1.),
            ((left + width) / w as f64).clamp(0., 1.),
            ((top + height) / h as f64).clamp(0., 1.),
        ];
        match found.iter_mut().find(|(k, _, _)| *k == key) {
            Some((_, l, n)) => {
                l.text.push(' ');
                l.text.push_str(text);
                let b = &mut l.bounds;
                *b = [
                    b[0].min(r[0]),
                    b[1].min(r[1]),
                    b[2].max(r[2]),
                    b[3].max(r[3]),
                ];
                l.confidence += conf;
                *n += 1;
            }
            None => found.push((
                key,
                Line {
                    text: text.to_owned(),
                    bounds: r,
                    confidence: conf,
                },
                1,
            )),
        }
    }
    found
        .into_iter()
        .map(|(_, mut l, n)| {
            l.confidence /= n as f64;
            l
        })
        .filter(|l| {
            let b = l.bounds;
            b[2] > b[0]
                && b[3] > b[1]
                && l.text.chars().filter(|c| c.is_alphanumeric()).count() >= 2
        })
        .collect()
}

/// How much a line was read: its letters and digits, by confidence.
fn weight(l: &Line) -> f64 {
    l.text.chars().filter(|c| c.is_alphanumeric()).count() as f64 * l.confidence
}

/// Both pages' lines, a line both read kept once (the one read better),
/// top to bottom, then left to right.
fn merge(a: Vec<Line>, b: Vec<Line>) -> Vec<Line> {
    let area = |r: &[f64; 4]| (r[2] - r[0]).max(0.) * (r[3] - r[1]).max(0.);
    let mut out = a;
    for line in b {
        let same = out.iter().position(|o| {
            let (p, q) = (&o.bounds, &line.bounds);
            let inter = [
                p[0].max(q[0]),
                p[1].max(q[1]),
                p[2].min(q[2]),
                p[3].min(q[3]),
            ];
            area(&inter) >= 0.5 * area(p).min(area(q))
        });
        match same {
            Some(k) if weight(&out[k]) >= weight(&line) => {}
            Some(k) => out[k] = line,
            None => out.push(line),
        }
    }
    out.sort_by(|a, b| {
        a.bounds[1]
            .total_cmp(&b.bounds[1])
            .then(a.bounds[0].total_cmp(&b.bounds[0]))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n";

    #[test]
    fn words_of_a_line_join_into_one_box_and_unread_rows_are_left_out() {
        let tsv = format!(
            "{HEAD}4\t1\t1\t1\t1\t0\t10\t20\t90\t10\t-1\t\n\
             5\t1\t1\t1\t1\t1\t10\t20\t40\t10\t96\tHello\n\
             5\t1\t1\t1\t1\t2\t60\t20\t40\t10\t90\tthere\n\
             5\t1\t2\t1\t1\t1\t0\t80\t50\t10\t88\tBye\n"
        );
        let lines = parse(&tsv, 100, 100);
        assert_eq!(lines.len(), 2);
        assert_eq!(
            (lines[0].text.as_str(), lines[0].bounds),
            ("Hello there", [0.1, 0.2, 1., 0.3])
        );
        assert_eq!(lines[0].confidence, 93.);
        assert_eq!(
            (lines[1].text.as_str(), lines[1].bounds),
            ("Bye", [0., 0.8, 0.5, 0.9])
        );
    }

    #[test]
    fn unsure_words_punctuation_and_stray_letters_are_footage() {
        let tsv = format!(
            "{HEAD}5\t1\t1\t1\t1\t1\t10\t20\t40\t10\t21\tSEIAKA\n\
             5\t1\t1\t1\t1\t2\t60\t20\t40\t10\t91\tKEEP\n\
             5\t1\t2\t1\t1\t1\t0\t50\t5\t10\t95\t|\n\
             5\t1\t3\t1\t1\t1\t0\t80\t5\t10\t95\tA\n"
        );
        let lines = parse(&tsv, 100, 100);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(
            (lines[0].text.as_str(), lines[0].bounds),
            ("KEEP", [0.6, 0.2, 1., 0.3])
        );
    }

    #[test]
    fn a_line_both_inks_read_is_kept_once_and_the_better_reading_wins() {
        let line = |text: &str, bounds: [f64; 4], confidence: f64| Line {
            text: text.into(),
            bounds,
            confidence,
        };
        let light = vec![
            line("STOP W0RKING", [0.2, 0.7, 0.8, 0.75], 60.),
            line("LIVE", [0.05, 0.05, 0.15, 0.1], 90.),
        ];
        let dark = vec![
            line("STOP WORKING", [0.21, 0.69, 0.79, 0.76], 92.),
            line("@city", [0.7, 0.05, 0.9, 0.1], 80.),
        ];
        let merged = merge(light, dark);
        let texts: Vec<&str> = merged.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, ["LIVE", "@city", "STOP WORKING"]);
    }

    fn luma_of(rows: &[&str]) -> (Vec<f32>, usize, usize) {
        let shade = |c| match c {
            '#' => 255.,
            'o' => 0.,
            '-' => 180.,
            _ => 120.,
        };
        (
            rows.iter().flat_map(|r| r.chars().map(shade)).collect(),
            rows[0].len(),
            rows.len(),
        )
    }

    #[test]
    fn a_letter_with_a_sharp_edge_is_inked_and_a_soft_glow_is_not() {
        // A letter (#) outlined (o), and a glow (#) fading into light grey (-).
        let (luma, w, h) = luma_of(&[
            "..........--------",
            ".ooooo....--------",
            ".o###o....--####--",
            ".ooooo....--------",
            "..........--------",
        ]);
        let light = page(&luma, w, h, true).unwrap();
        assert_eq!(&light[..12], b"P5\n18 5\n255\n");
        let px = |x, y| light[12 + y * w + x];
        assert_eq!(px(3, 2), 0, "the letter is black");
        assert_eq!(px(1, 1), 255, "its outline is not ink");
        assert_eq!(px(12, 2), 255, "the glow is left out");
        assert_eq!(px(17, 4), 255);
        let dark = page(&luma, w, h, false).unwrap();
        assert_eq!(
            dark[12 + 2 * w + 1],
            0,
            "the outline is the dark ink's shape"
        );
    }

    #[test]
    fn a_frame_of_one_shade_has_no_page() {
        assert!(page(&[255.; 64], 8, 8, true).is_none());
        assert!(page(&[0.; 64], 8, 8, false).is_none());
        assert!(page(&[120.; 64], 8, 8, true).is_none());
    }

    #[test]
    fn a_blank_or_tiny_frame_reads_nothing() {
        assert!(lines(&vec![0; 64 * 64 * 4], 64, 64).is_empty());
        assert!(lines(&vec![255; 64 * 64 * 4], 64, 64).is_empty());
        assert!(lines(&[0; 8 * 8 * 4], 8, 8).is_empty());
    }
}
