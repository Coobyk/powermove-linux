//! Faces and upper bodies in image files, as `pm-vision` finds them:
//! `cargo run -p pm-vision --release --example detect -- a.jpg b.png`.
//! Prints one JSON line per image (boxes as top-left fractions).
fn main() {
    for path in std::env::args().skip(1) {
        let img = match image::open(&path) {
            Ok(i) => i.to_rgba8(),
            Err(e) => {
                eprintln!("{path}: {e}");
                continue;
            }
        };
        let (w, h) = img.dimensions();
        let t = std::time::Instant::now();
        let faces = pm_vision::faces(img.as_raw(), w, h);
        let bodies = pm_vision::upper_bodies(img.as_raw(), w, h);
        let fmt = |r: &Result<Vec<pm_vision::Rect>, pm_vision::Error>| match r {
            Ok(v) => format!(
                "[{}]",
                v.iter()
                    .map(|b| format!("[{:.3},{:.3},{:.3},{:.3}]", b[0], b[1], b[2], b[3]))
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            Err(e) => format!("{:?}", e.to_string()),
        };
        println!(
            "{{\"image\":{path:?},\"size\":[{w},{h}],\"faces\":{},\"bodies\":{},\"ms\":{}}}",
            fmt(&faces),
            fmt(&bodies),
            t.elapsed().as_millis()
        );
    }
}
