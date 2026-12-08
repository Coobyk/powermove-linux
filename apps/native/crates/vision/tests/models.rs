//! The models as found on this machine, and the fetch script kept in step.
//! Tests that need the models skip (with a note) when they aren't on disk;
//! nothing here downloads.
use pm_vision::models::{self, ALL};
use std::path::{Path, PathBuf};

#[test]
fn the_fetch_script_and_licence_notes_name_the_same_files() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let script =
        std::fs::read_to_string(here.join("../../scripts/linux-vision-models.sh")).unwrap();
    let notes = std::fs::read_to_string(here.join("MODELS.md")).unwrap();
    for m in ALL {
        for text in [&script, &notes] {
            assert!(
                text.contains(m.file) && text.contains(m.sha256),
                "{} out of step",
                m.file
            );
        }
        for url in m.urls {
            let tail = url.rsplit("/models/").next().unwrap();
            assert!(script.contains(tail), "{url} missing from the script");
        }
    }
}

fn have_models() -> bool {
    let ok = ALL.iter().all(|m| models::find(m).is_some());
    if !ok {
        eprintln!(
            "skipped: models not on disk (scripts/linux-vision-models.sh, or PM_VISION_MODELS)"
        );
    }
    ok
}

#[test]
fn flat_frames_have_no_faces_or_people_every_time() {
    if !have_models() {
        return;
    }
    for (w, h, v) in [(384, 216, 0u8), (216, 384, 128), (300, 300, 255)] {
        let px = vec![v; (w * h * 4) as usize];
        for _ in 0..2 {
            assert_eq!(pm_vision::faces(&px, w, h), Ok(vec![]), "{w}×{h} at {v}");
            assert_eq!(
                pm_vision::upper_bodies(&px, w, h),
                Ok(vec![]),
                "{w}×{h} at {v}"
            );
        }
    }
}

/// Expected results beside each fixture image: `<name>.json` with `faces`
/// and `bodies` counts, and optionally `faceBoxes` / `bodyBoxes` that a
/// found box must match (IoU ≥ 0.5).
#[test]
fn fixture_images_match_their_expectations() {
    let Some(dir) = std::env::var_os("PM_VISION_FIXTURES").map(PathBuf::from) else {
        eprintln!("skipped: PM_VISION_FIXTURES is unset");
        return;
    };
    if !have_models() {
        panic!("PM_VISION_FIXTURES is set but the models are not on disk");
    }
    let mut seen = 0;
    let mut entries: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    entries.sort();
    for json in entries
        .iter()
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
    {
        let want = parse(&std::fs::read_to_string(json).unwrap());
        let image = ["png", "jpg", "jpeg"]
            .iter()
            .map(|e| json.with_extension(e))
            .find(|p| p.is_file())
            .unwrap_or_else(|| panic!("no image for {}", json.display()));
        let img = image::open(&image).unwrap().to_rgba8();
        let (w, h) = img.dimensions();
        let faces = pm_vision::faces(img.as_raw(), w, h).unwrap();
        let bodies = pm_vision::upper_bodies(img.as_raw(), w, h).unwrap();
        let name = image.display();
        if let Some(n) = want.faces {
            assert_eq!(faces.len(), n, "{name}: faces {faces:?}");
        }
        if let Some(n) = want.bodies {
            assert_eq!(bodies.len(), n, "{name}: bodies {bodies:?}");
        }
        for (wanted, found) in [(&want.face_boxes, &faces), (&want.body_boxes, &bodies)] {
            for b in wanted {
                assert!(
                    found.iter().any(|f| iou(f, b) >= 0.5),
                    "{name}: nothing near {b:?} in {found:?}"
                );
            }
        }
        seen += 1;
    }
    assert!(seen > 0, "no fixtures in {}", dir.display());
}

#[derive(Default)]
struct Want {
    faces: Option<usize>,
    bodies: Option<usize>,
    face_boxes: Vec<[f64; 4]>,
    body_boxes: Vec<[f64; 4]>,
}

/// A tiny reader for the fixture's flat JSON (no serde in this crate).
fn parse(text: &str) -> Want {
    let squeezed: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let field = |key: &str| -> Option<&str> {
        let at = squeezed.find(&format!("\"{key}\":"))? + key.len() + 3;
        Some(&squeezed[at..])
    };
    let count = |key| field(key).and_then(|v| v.split([',', '}']).next()?.parse().ok());
    let boxes = |key| -> Vec<[f64; 4]> {
        let Some(v) = field(key) else { return vec![] };
        let end = v.find("]]").map_or(0, |e| e + 2);
        v[..end]
            .split("],[")
            .filter_map(|b| {
                let n: Vec<f64> = b
                    .trim_matches(['[', ']'])
                    .split(',')
                    .filter_map(|x| x.parse().ok())
                    .collect();
                (n.len() == 4).then(|| [n[0], n[1], n[2], n[3]])
            })
            .collect()
    };
    Want {
        faces: count("faces"),
        bodies: count("bodies"),
        face_boxes: boxes("faceBoxes"),
        body_boxes: boxes("bodyBoxes"),
    }
}

fn iou(a: &[f64; 4], b: &[f64; 4]) -> f64 {
    let iw = (a[2].min(b[2]) - a[0].max(b[0])).max(0.);
    let ih = (a[3].min(b[3]) - a[1].max(b[1])).max(0.);
    let area = |r: &[f64; 4]| (r[2] - r[0]) * (r[3] - r[1]);
    let inter = iw * ih;
    inter / (area(a) + area(b) - inter)
}

#[test]
fn the_fixture_reader_reads_counts_and_boxes() {
    let w = parse(
        r#"{"faces": 1, "bodies": 2, "faceBoxes": [[0.1, 0.2, 0.3, 0.4]], "bodyBoxes": [[0,0,1,1],[0.5,0.5,0.6,0.7]]}"#,
    );
    assert_eq!((w.faces, w.bodies), (Some(1), Some(2)));
    assert_eq!(w.face_boxes, vec![[0.1, 0.2, 0.3, 0.4]]);
    assert_eq!(w.body_boxes, vec![[0., 0., 1., 1.], [0.5, 0.5, 0.6, 0.7]]);
    assert!(parse("{}").faces.is_none());
}
