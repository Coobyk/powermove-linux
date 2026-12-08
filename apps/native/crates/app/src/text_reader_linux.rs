//! Reading text in frames off macOS. macOS asks the system's detector
//! (Vision); Linux asks Tesseract when it is installed (`tesseract` on PATH)
//! and finds nothing when it is not, as macOS does when its detector fails.
//! Faces and bodies are `pm-vision`'s (see `faces.rs`).
use std::io::Write;
use std::process::{Command, Stdio};

fn available() -> bool {
    static FOUND: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    if FOUND.get().is_some() {
        return true;
    }
    // The dependency can be installed while Powermove is open; cache a found
    // executable, never its earlier absence.
    let found = std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|dir| dir.join("tesseract").is_file())
    });
    if found {
        let _ = FOUND.set(());
    }
    found
}

/// Why text in frames can't be read on this machine; `None` when it can.
pub(crate) fn unavailable() -> Option<&'static str> {
    if available() {
        None
    } else {
        Some("tesseract is not installed")
    }
}

/// The lines of text in one RGBA8 frame: each line's text and its box
/// (`[x0, y0, x1, y1]` fractions of the frame from the top left).
pub(crate) fn lines(pixels: &[u8], w: u32, h: u32) -> Vec<(String, [f64; 4])> {
    let (w, h) = (w as usize, h as usize);
    if w < 16 || h < 16 || pixels.len() < w * h * 4 || !available() {
        return vec![];
    }
    let mut image = format!("P6\n{w} {h}\n255\n").into_bytes();
    image.extend(pixels[..w * h * 4].chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]));
    // Sparse text: captions, banners and tags, wherever they sit.
    let Ok(mut child) = Command::new("tesseract")
        .args(["stdin", "stdout", "--psm", "11", "tsv"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return vec![];
    };
    let Some(mut stdin) = child.stdin.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return vec![];
    };
    // Written beside the read: a large frame fills the pipe before the
    // reader starts.
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&image);
    });
    let output = child.wait_with_output();
    let _ = writer.join();
    match output {
        Ok(out) if out.status.success() => parse(&String::from_utf8_lossy(&out.stdout), w, h),
        _ => vec![],
    }
}

/// Tesseract's TSV as lines: the words of one line joined, in their union.
fn parse(tsv: &str, w: usize, h: usize) -> Vec<(String, [f64; 4])> {
    let mut found: Vec<((u32, u32, u32), String, [f64; 4])> = vec![];
    for row in tsv.lines().skip(1) {
        let cells: Vec<&str> = row.splitn(12, '\t').collect();
        let [level, _, block, par, line, _, left, top, width, height, conf, text] = cells[..] else {
            continue;
        };
        let text = text.trim();
        if level != "5" || text.is_empty() || conf.parse::<f64>().is_ok_and(|c| c < 0.) {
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
            Some((_, words, b)) => {
                words.push(' ');
                words.push_str(text);
                *b = [b[0].min(r[0]), b[1].min(r[1]), b[2].max(r[2]), b[3].max(r[3])];
            }
            None => found.push((key, text.to_owned(), r)),
        }
    }
    found
        .into_iter()
        .filter(|(_, _, r)| r[2] > r[0] && r[3] > r[1])
        .map(|(_, text, r)| (text, r))
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn words_of_a_line_join_into_one_box_and_unread_rows_are_left_out() {
        let tsv = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n\
                   4\t1\t1\t1\t1\t0\t10\t20\t90\t10\t-1\t\n\
                   5\t1\t1\t1\t1\t1\t10\t20\t40\t10\t96\tHello\n\
                   5\t1\t1\t1\t1\t2\t60\t20\t40\t10\t91\tthere\n\
                   5\t1\t2\t1\t1\t1\t0\t80\t50\t10\t88\tBye\n";
        assert_eq!(
            super::parse(tsv, 100, 100),
            vec![
                ("Hello there".to_owned(), [0.1, 0.2, 1., 0.3]),
                ("Bye".to_owned(), [0., 0.8, 0.5, 0.9]),
            ]
        );
    }
}
