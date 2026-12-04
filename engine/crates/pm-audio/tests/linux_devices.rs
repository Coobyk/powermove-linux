//! Linux output against virtual ALSA devices, each in a child process with
//! its own ALSA configuration and no reachable PulseAudio server: a null
//! PCM must open and run callbacks without failing, and a missing default PCM
//! must fail to open quietly (no `Unknown PCM default` on stderr).
#![cfg(target_os = "linux")]

use std::process::Command;
use std::time::{Duration, Instant};

use pm_audio::playback::{Playback, PlaybackConfig};
use pm_audio::{MixFormat, SourceCache};

const SCENARIO: &str = "PM_AUDIO_LINUX_DEVICE_SCENARIO";

fn run(scenario: &str, alsa_conf: &str, extra: &[(&str, &str)]) -> std::process::Output {
    let dir = tempfile::tempdir().unwrap();
    let conf = dir.path().join("asound.conf");
    std::fs::write(&conf, alsa_conf).unwrap();
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", "child", "--nocapture", "--test-threads=1"])
        .env(SCENARIO, scenario)
        .env("ALSA_CONFIG_PATH", &conf)
        .env(
            "PULSE_SERVER",
            dir.path().join("no-server").display().to_string(),
        )
        .env_remove("POWERMOVE_AUDIO_ALSA_ERRORS")
        .env_remove("POWERMOVE_AUDIO_BUFFER_FRAMES");
    for (k, v) in extra {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "{scenario}: {}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

#[test]
fn null_pcm_opens_and_plays() {
    let out = run("null", "pcm.!default { type null }\n", &[]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("opened DeviceInfo"));
}

#[test]
fn null_pcm_takes_a_fixed_buffer_override() {
    run(
        "null-fixed",
        "pcm.!default { type null }\n",
        &[("POWERMOVE_AUDIO_BUFFER_FRAMES", "1024")],
    );
}

#[test]
fn a_missing_default_pcm_fails_quietly() {
    let out = run("missing", "\n", &[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains("Unknown PCM"), "ALSA spam: {stderr}");
    assert!(!stderr.contains("ALSA lib"), "ALSA spam: {stderr}");
}

#[test]
fn child() {
    let Ok(scenario) = std::env::var(SCENARIO) else {
        return;
    };
    let cache = SourceCache::new(1 << 20, 1);
    let opened = Playback::start(MixFormat::stereo(48_000), cache, PlaybackConfig::default());
    if scenario == "missing" {
        assert!(opened.is_err(), "a missing device opened");
        // Repeated attempts (the engine retries) stay quiet too.
        for _ in 0..3 {
            let cache = SourceCache::new(1 << 20, 1);
            assert!(
                Playback::start(MixFormat::stereo(48_000), cache, PlaybackConfig::default())
                    .is_err()
            );
        }
        return;
    }
    let mut playback = opened.expect("open the null device");
    let device = playback.device().cloned().unwrap();
    assert!(device.sample_rate > 0 && device.channels > 0, "{device:?}");
    assert!(device.buffer_frames > 0, "{device:?}");
    if scenario == "null-fixed" {
        assert_eq!(device.buffer_frames, 1024, "{device:?}");
    }
    let stream = playback.stream().unwrap();
    let before = stream.callbacks();
    let deadline = Instant::now() + Duration::from_secs(5);
    while stream.callbacks() < before + 8 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(stream.callbacks() >= before + 8, "the null device stalled");
    assert!(!stream.failed());
    println!("opened {device:?} after {} callbacks", stream.callbacks());
    playback.shutdown();
}
