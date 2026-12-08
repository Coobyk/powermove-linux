//! Sample from Screen on Linux. macOS shows `NSColorSampler`'s loupe; the
//! cross-desktop equivalent is the XDG desktop portal's colour picker
//! (`org.freedesktop.portal.Screenshot.PickColor`), whose magnifier the
//! desktop draws (GNOME Shell, KDE Plasma, wlroots via the portal backend).
//! Without a portal answering, the common standalone pickers are tried
//! (`hyprpicker`, `xcolor`, `gpick`). Escape cancels with `None`, as the
//! macOS sampler does; the colour comes back as `#RRGGBB` (sRGB).
use std::process::{Command, Stdio};

/// What the portal said.
#[derive(Debug, PartialEq)]
enum Portal {
    Picked(String),
    Cancelled,
    Unavailable,
}

/// The screen colour the person picks, or `None` when they cancel (or no
/// picker is available). Resolves off the main thread.
pub fn sample_screen_colour() -> async_channel::Receiver<Option<String>> {
    let (tx, rx) = async_channel::bounded(1);
    std::thread::Builder::new()
        .name("pm-colour-sample".into())
        .spawn(move || {
            let _ = tx.try_send(pick());
        })
        .ok();
    rx
}

fn pick() -> Option<String> {
    match futures_lite::future::block_on(portal()) {
        Portal::Picked(hex) => Some(hex),
        Portal::Cancelled => None,
        Portal::Unavailable => fallback(),
    }
}

async fn portal() -> Portal {
    use ashpd::desktop::{Color, ResponseError};
    let request = match Color::pick().send().await {
        Ok(request) => request,
        Err(_) => return Portal::Unavailable,
    };
    match request.response() {
        Ok(colour) => Portal::Picked(hex(colour.red(), colour.green(), colour.blue())),
        Err(ashpd::Error::Response(ResponseError::Cancelled)) => Portal::Cancelled,
        Err(_) => Portal::Unavailable,
    }
}

/// Standalone pickers, in order, and the arguments that make each print one
/// colour as hex and exit.
const PICKERS: [(&str, &[&str]); 3] = [
    ("hyprpicker", &["--format=hex", "--no-fancy"]),
    ("xcolor", &["--format", "hex"]),
    ("gpick", &["--single", "--output", "--no-newline"]),
];

fn fallback() -> Option<String> {
    for (program, args) in PICKERS {
        let Ok(output) = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
        else {
            continue;
        };
        // Present but cancelled (Escape): the person chose nothing.
        if !output.status.success() {
            return None;
        }
        return parse(&String::from_utf8_lossy(&output.stdout));
    }
    None
}

/// Portal channels (0…1, sRGB) as `#RRGGBB`.
fn hex(red: f64, green: f64, blue: f64) -> String {
    let channel = |v: f64| {
        if v.is_finite() {
            (v.clamp(0., 1.) * 255.).round() as u8
        } else {
            0
        }
    };
    format!(
        "#{:02X}{:02X}{:02X}",
        channel(red),
        channel(green),
        channel(blue)
    )
}

/// A picker's printed colour (`#rrggbb`, `rrggbb`, `#rgb`) as `#RRGGBB`.
fn parse(text: &str) -> Option<String> {
    let token = text.split_whitespace().find(|t| !t.is_empty())?;
    let digits = token.trim_start_matches('#');
    if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let full = match digits.len() {
        6 => digits.to_owned(),
        8 => digits[..6].to_owned(),
        3 => digits.chars().flat_map(|c| [c, c]).collect(),
        _ => return None,
    };
    Some(format!("#{}", full.to_ascii_uppercase()))
}

#[cfg(test)]
mod tests {
    use super::{PICKERS, hex, parse};

    #[test]
    fn portal_channels_round_to_srgb_bytes() {
        assert_eq!(hex(0., 0., 0.), "#000000");
        assert_eq!(hex(1., 1., 1.), "#FFFFFF");
        assert_eq!(hex(0.5, 0.25, 0.75), "#8040BF");
        assert_eq!(hex(-1., 2., f64::NAN), "#00FF00");
    }

    #[test]
    fn picker_output_reads_as_document_hex() {
        assert_eq!(parse("#1a2b3c\n").as_deref(), Some("#1A2B3C"));
        assert_eq!(parse("1A2B3C").as_deref(), Some("#1A2B3C"));
        assert_eq!(parse("  #abc  ").as_deref(), Some("#AABBCC"));
        assert_eq!(parse("#11223344").as_deref(), Some("#112233"));
        assert_eq!(parse(""), None);
        assert_eq!(parse("#12345"), None);
        assert_eq!(parse("rgb(1,2,3)"), None);
    }

    #[test]
    fn the_portal_is_first_and_standalone_pickers_follow() {
        let names: Vec<&str> = PICKERS.iter().map(|(name, _)| *name).collect();
        assert_eq!(names, ["hyprpicker", "xcolor", "gpick"]);
    }
}
