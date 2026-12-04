//! A bundled sound through the default output (PipeWire, PulseAudio or ALSA
//! via pm-audio's cpal stream), for what macOS plays with NSSound: the
//! first-run chime and the notification sound. 16-bit PCM WAV only.
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

/// Whether the desktop asked for no animation (GNOME's and most GTK desktops'
/// `enable-animations`), the closest Linux has to macOS's Reduce Motion.
pub fn animations_disabled() -> bool {
    std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "enable-animations"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .is_some_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "false")
}

/// Interleaved samples and their format.
#[derive(Debug, PartialEq)]
pub struct Pcm {
    pub rate: u32,
    pub channels: usize,
    pub samples: Vec<f32>,
}

/// The `fmt ` and `data` chunks of a 16-bit PCM RIFF/WAVE file.
pub fn decode(bytes: &[u8]) -> Option<Pcm> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let (mut at, mut format) = (12, None);
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let size = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().ok()?) as usize;
        let body = bytes.get(at + 8..(at + 8 + size).min(bytes.len()))?;
        match id {
            b"fmt " if body.len() >= 16 => {
                let tag = u16::from_le_bytes([body[0], body[1]]);
                let channels = u16::from_le_bytes([body[2], body[3]]) as usize;
                let rate = u32::from_le_bytes(body[4..8].try_into().ok()?);
                let bits = u16::from_le_bytes([body[14], body[15]]);
                if !(tag == 1 || tag == 0xFFFE) || bits != 16 || channels == 0 || rate == 0 {
                    return None;
                }
                format = Some((rate, channels));
            }
            b"data" => {
                let (rate, channels) = format?;
                let samples = body
                    .chunks_exact(2)
                    .map(|s| i16::from_le_bytes([s[0], s[1]]) as f32 / 32768.)
                    .collect();
                return Some(Pcm {
                    rate,
                    channels,
                    samples,
                });
            }
            _ => {}
        }
        at += 8 + size + (size & 1);
    }
    None
}

/// Plays `pcm` once on a thread of its own while `keep` holds. Linear
/// resampling and channel mapping to the device's format.
pub fn play(pcm: Arc<Pcm>, keep: impl Fn() -> bool + Send + 'static) {
    let _ = std::thread::Builder::new()
        .name("powermove-sound".into())
        .spawn(move || {
            if !keep() {
                return;
            }
            let stop = Arc::new(AtomicBool::new(false));
            let done = Arc::new(AtomicBool::new(false));
            let finished = done.clone();
            let halt = stop.clone();
            let source = pcm.clone();
            let mut position = 0f64;
            let mut step = None;
            let stream = pm_audio::device::OutputStream::open(move |out, channels, _| {
                let step = *step.get_or_insert(source.rate as f64 / device_rate() as f64);
                let frames = source.samples.len() / source.channels;
                for frame in out.chunks_mut(channels.max(1)) {
                    let i = position as usize;
                    if halt.load(Ordering::Relaxed) || i + 1 >= frames {
                        frame.fill(0.);
                        finished.store(true, Ordering::Relaxed);
                        continue;
                    }
                    let t = (position - i as f64) as f32;
                    for (c, out) in frame.iter_mut().enumerate() {
                        let ch = c.min(source.channels - 1);
                        let a = source.samples[i * source.channels + ch];
                        let b = source.samples[(i + 1) * source.channels + ch];
                        *out = a + (b - a) * t;
                    }
                    position += step;
                }
            });
            let Ok(stream) = stream else { return };
            DEVICE_RATE.store(stream.info.sample_rate, Ordering::Relaxed);
            let seconds = pcm.samples.len() as f64 / pcm.channels as f64 / pcm.rate as f64;
            let deadline =
                std::time::Instant::now() + std::time::Duration::from_secs_f64(seconds + 0.5);
            while !done.load(Ordering::Relaxed) && std::time::Instant::now() < deadline {
                if !keep() {
                    stop.store(true, Ordering::Relaxed);
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            // Let the device drain the last buffer before the stream closes.
            std::thread::sleep(std::time::Duration::from_millis(80));
            drop(stream);
        });
}

static DEVICE_RATE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
fn device_rate() -> u32 {
    match DEVICE_RATE.load(Ordering::Relaxed) {
        0 => pm_audio::device::default_output_info()
            .map(|i| i.sample_rate)
            .unwrap_or(48_000),
        rate => rate,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_the_bundled_chime() {
        let pcm = decode(include_bytes!("../assets/onboarding-chime.wav")).unwrap();
        assert_eq!((pcm.rate, pcm.channels), (48_000, 2));
        assert!(pcm.samples.len() > 48_000);
        assert!(pcm.samples.iter().all(|s| (-1.0..=1.0).contains(s)));
    }

    #[test]
    fn refuses_what_is_not_pcm16_wave() {
        assert_eq!(decode(b"RIFF\0\0\0\0WAVEjunk"), None);
        assert_eq!(decode(b"not a wav"), None);
    }
}
