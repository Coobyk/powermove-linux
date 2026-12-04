//! The Linux output device: cpal's PulseAudio-protocol host (PulseAudio, and
//! PipeWire through pipewire-pulse) when a server is reachable, ALSA
//! otherwise.
//!
//! What differs from CoreAudio and is handled here:
//!
//! * cpal's Linux callback timestamps count from the stream's creation, not
//!   from the host clock. Each buffer's heard time is mapped to
//!   [`host_now_us`] (CLOCK_MONOTONIC) as "now + the backend's queued
//!   playback delay", smoothed by [`HeardFilter`] so the master clock does
//!   not inherit the backend's latency interpolation jitter.
//! * One host is kept for the process ([`host`]): cpal's PulseAudio host
//!   performs a socket handshake on creation, and the device watch polls
//!   every second.
//! * alsa-lib prints every failed PCM open to stderr (`ALSA lib
//!   pcm.c:...: Unknown PCM default` on a machine without a sound card).
//!   Those reports are routed to a silent handler ([`quiet_alsa_errors`]);
//!   the failure itself still returns as an [`AudioError::Device`].
//! * Callback periods follow the backend's scheduling: a sound server mixes
//!   in ~10 ms quanta, so smaller requests only add underruns.
//! * Streams whose device does not take f32 are converted in the callback.
//! * When the default sink changes or the server restarts, the stream is
//!   rebuilt on the new default with its original rate and channel count
//!   ([`OutputStream::follow_default`]); the server converts as needed.

use std::ffi::{c_char, c_int};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::clock::host_now_us;
use crate::device::DeviceInfo;
use crate::error::{AudioError, Result};

/// `1`: keep alsa-lib's own error reports on stderr (diagnosing a device).
pub const ALSA_ERRORS_ENV: &str = "POWERMOVE_AUDIO_ALSA_ERRORS";
/// A callback period in frames (16..=8192) instead of the backend default.
pub const BUFFER_FRAMES_ENV: &str = "POWERMOVE_AUDIO_BUFFER_FRAMES";

// alsa-lib's handler is variadic (`fmt, ...`). The silent handler reads
// none of its arguments, and on the SysV x86-64 and AAPCS64 Linux ABIs a
// variadic call into a non-variadic function that ignores the variadic
// part is well defined.
type AlsaErrorHandler =
    unsafe extern "C" fn(*const c_char, c_int, *const c_char, c_int, *const c_char);

#[link(name = "asound")]
unsafe extern "C" {
    fn snd_lib_error_set_handler(handler: Option<AlsaErrorHandler>) -> c_int;
}

unsafe extern "C" fn silent_alsa_error(
    _file: *const c_char,
    _line: c_int,
    _function: *const c_char,
    _err: c_int,
    _fmt: *const c_char,
) {
}

/// Routes alsa-lib's stderr reports to a silent handler, once per process,
/// unless [`ALSA_ERRORS_ENV`] is `1`.
pub fn quiet_alsa_errors() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        if std::env::var(ALSA_ERRORS_ENV).as_deref() != Ok("1") {
            // SAFETY: sets a process-global function pointer to a function
            // with no side effects.
            unsafe {
                snd_lib_error_set_handler(Some(silent_alsa_error));
            }
        }
    });
}

struct HostCache {
    host: Option<Arc<cpal::Host>>,
    created: Option<Instant>,
}

static HOST: Mutex<HostCache> = Mutex::new(HostCache {
    host: None,
    created: None,
});

/// The shortest interval between two host connections.
const HOST_RETRY: Duration = Duration::from_secs(2);

fn sound_server_reachable() -> bool {
    cpal::available_hosts().contains(&cpal::HostId::PulseAudio)
}

/// The process's audio host. A fallback ALSA host is replaced by the sound
/// server's once one becomes reachable (checked at most every 2 s).
pub fn host() -> Arc<cpal::Host> {
    quiet_alsa_errors();
    let mut cache = HOST.lock().unwrap_or_else(|e| e.into_inner());
    let retry = cache.created.is_none_or(|t| t.elapsed() >= HOST_RETRY);
    let replace = match &cache.host {
        None => true,
        Some(host) => host.id() != cpal::HostId::PulseAudio && retry && sound_server_reachable(),
    };
    if replace {
        cache.host = Some(Arc::new(cpal::default_host()));
        cache.created = Some(Instant::now());
    }
    cache.host.clone().expect("a host was just created")
}

/// Drops the cached host (its server went away) so the next [`host`]
/// reconnects, at most every 2 s.
pub fn invalidate_host() {
    let mut cache = HOST.lock().unwrap_or_else(|e| e.into_inner());
    if cache.created.is_none_or(|t| t.elapsed() >= HOST_RETRY) {
        cache.host = None;
    }
}

/// The default output device, reconnecting a sound server that stopped
/// answering.
pub fn default_device() -> Option<(Arc<cpal::Host>, cpal::Device)> {
    let host = host();
    if let Some(device) = host.default_output_device() {
        return Some((host, device));
    }
    if host.id() == cpal::HostId::PulseAudio {
        invalidate_host();
        let host = self::host();
        let device = host.default_output_device()?;
        return Some((host, device));
    }
    None
}

/// A nonzero id for an output device, stable while it stays connected.
pub fn output_id(device: &cpal::Device) -> Option<u32> {
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    if let Ok(id) = device.id() {
        id.hash(&mut hash);
    } else {
        let description = device.description().ok()?;
        description.name().hash(&mut hash);
        description.driver().hash(&mut hash);
        description.address().hash(&mut hash);
    }
    Some((hash.finish() as u32).max(1))
}

/// The callback period requested from `host` at `rate`: about 10 ms on a
/// sound server (its mixing quantum), about 5 ms on raw ALSA, as a power of
/// two. `fixed` overrides it ([`BUFFER_FRAMES_ENV`]).
pub fn buffer_frames(host: cpal::HostId, rate: u32, fixed: Option<u32>) -> u32 {
    if let Some(frames) = fixed.filter(|f| (16..=8192).contains(f)) {
        return frames;
    }
    let ms = if host == cpal::HostId::PulseAudio {
        10
    } else {
        5
    };
    let frames = (u64::from(rate) * ms / 1000).max(1) as u32;
    frames.next_power_of_two().clamp(64, 4096)
}

fn buffer_override() -> Option<u32> {
    std::env::var(BUFFER_FRAMES_ENV).ok()?.parse().ok()
}

/// The buffer size to request, within what the device advertises.
pub fn requested_buffer(
    host: cpal::HostId,
    supported: &cpal::SupportedBufferSize,
    rate: u32,
) -> cpal::BufferSize {
    let frames = buffer_frames(host, rate, buffer_override());
    match *supported {
        cpal::SupportedBufferSize::Range { min, max } if min <= max => {
            cpal::BufferSize::Fixed(frames.clamp(min, max))
        }
        _ => cpal::BufferSize::Default,
    }
}

/// Maps raw per-buffer heard times onto a steady line: each buffer is
/// predicted to follow the previous one by its length in device frames,
/// and the prediction moves toward the measurement by [`Self::GAIN`].
/// A measurement more than [`Self::SNAP_US`] away (a first buffer, an
/// underrun, a sink move, the server's first latency report) replaces the
/// line.
#[derive(Clone, Debug)]
pub struct HeardFilter {
    rate: f64,
    next_us: Option<f64>,
}

impl HeardFilter {
    pub const SNAP_US: f64 = 10_000.0;
    pub const GAIN: f64 = 1.0 / 16.0;

    pub fn new(rate: u32) -> Self {
        Self {
            rate: f64::from(rate.max(1)),
            next_us: None,
        }
    }

    /// The heard time of a buffer of `frames` frames measured as `raw_us`.
    pub fn heard(&mut self, raw_us: u64, frames: usize) -> u64 {
        let raw = raw_us as f64;
        let at = match self.next_us {
            Some(predicted) if (raw - predicted).abs() <= Self::SNAP_US => {
                predicted + (raw - predicted) * Self::GAIN
            }
            _ => raw,
        };
        self.next_us = Some(at + frames as f64 * 1e6 / self.rate);
        at.max(0.0).round() as u64
    }
}

type Callback = Box<dyn FnMut(&mut [f32], usize, u64) + Send>;
type Latency = Box<dyn Fn() -> u32 + Send + Sync>;

struct Shared {
    callback: Mutex<Callback>,
    /// The latency the callback's consumer adds to the host time it is
    /// given (the device side's presentation latency).
    latency_us: Latency,
    failed: AtomicBool,
    cpal_delay_us: AtomicU64,
    callbacks: AtomicU64,
    overloads: AtomicU64,
}

impl Shared {
    fn render(
        &self,
        filter: &mut HeardFilter,
        out: &mut [f32],
        channels: usize,
        info: &cpal::OutputCallbackInfo,
    ) {
        let now = host_now_us();
        let ts = info.timestamp();
        let delay_us = (ts
            .playback
            .as_nanos()
            .saturating_sub(ts.callback.as_nanos())
            / 1_000) as u64;
        self.cpal_delay_us.store(delay_us, Ordering::Relaxed);
        self.callbacks.fetch_add(1, Ordering::Relaxed);
        let heard = filter.heard(now + delay_us, out.len() / channels.max(1));
        let host_us = heard.saturating_sub(u64::from((self.latency_us)()));
        match self.callback.try_lock() {
            Ok(mut callback) => callback(out, channels, host_us),
            // Only while a rebuilt stream overlaps its predecessor.
            Err(_) => out.fill(0.0),
        }
    }

    fn error(&self, e: cpal::Error) {
        if e.kind() == cpal::ErrorKind::Xrun {
            self.overloads.fetch_add(1, Ordering::Relaxed);
        } else {
            self.failed.store(true, Ordering::Relaxed);
        }
    }
}

fn build_f32(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    shared: &Arc<Shared>,
) -> std::result::Result<cpal::Stream, cpal::Error> {
    let channels = usize::from(config.channels);
    let mut filter = HeardFilter::new(config.sample_rate);
    let data = shared.clone();
    let errors = shared.clone();
    device.build_output_stream::<f32, _, _>(
        config,
        move |out: &mut [f32], info: &cpal::OutputCallbackInfo| {
            data.render(&mut filter, out, channels, info)
        },
        move |e| errors.error(e),
        None,
    )
}

fn build_converted<T>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    shared: &Arc<Shared>,
) -> std::result::Result<cpal::Stream, cpal::Error>
where
    T: cpal::SizedSample + cpal::FromSample<f32> + Send + 'static,
{
    let channels = usize::from(config.channels);
    let mut filter = HeardFilter::new(config.sample_rate);
    // Sized for the requested period; a larger backend buffer grows it once.
    let frames = match config.buffer_size {
        cpal::BufferSize::Fixed(f) => f as usize,
        cpal::BufferSize::Default => 8192,
    };
    let mut scratch = vec![0f32; frames * 2 * channels];
    let data = shared.clone();
    let errors = shared.clone();
    device.build_output_stream::<T, _, _>(
        config,
        move |out: &mut [T], info: &cpal::OutputCallbackInfo| {
            if scratch.len() < out.len() {
                scratch.resize(out.len(), 0.0);
            }
            let mix = &mut scratch[..out.len()];
            data.render(&mut filter, mix, channels, info);
            convert(mix, out);
        },
        move |e| errors.error(e),
        None,
    )
}

/// Converts the f32 mix to a device format, clipping to full scale (an
/// integer device has no headroom; NaN becomes silence).
pub fn convert<T: cpal::FromSample<f32>>(mix: &[f32], out: &mut [T]) {
    for (o, &s) in out.iter_mut().zip(mix) {
        let s = if s.is_nan() { 0.0 } else { s.clamp(-1.0, 1.0) };
        *o = <T as cpal::FromSample<f32>>::from_sample_(s);
    }
}

fn build_format(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    format: cpal::SampleFormat,
    shared: &Arc<Shared>,
) -> std::result::Result<cpal::Stream, cpal::Error> {
    use cpal::SampleFormat::*;
    match format {
        F32 => build_f32(device, config, shared),
        F64 => build_converted::<f64>(device, config, shared),
        I16 => build_converted::<i16>(device, config, shared),
        I32 => build_converted::<i32>(device, config, shared),
        U16 => build_converted::<u16>(device, config, shared),
        I8 => build_converted::<i8>(device, config, shared),
        U8 => build_converted::<u8>(device, config, shared),
        other => Err(cpal::Error::with_message(
            cpal::ErrorKind::UnsupportedConfig,
            format!("sample format {other} is not supported"),
        )),
    }
}

/// Opens `config` on `device`: f32 first, then the device's own format,
/// each with the requested period and then the backend's default period
/// (an ALSA dmix or hardware device can refuse a period size).
fn build(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    native: cpal::SampleFormat,
    shared: &Arc<Shared>,
) -> Result<(cpal::Stream, cpal::StreamConfig)> {
    let mut formats = vec![cpal::SampleFormat::F32];
    if native != cpal::SampleFormat::F32 {
        formats.push(native);
    }
    let mut buffers = vec![config.buffer_size];
    if config.buffer_size != cpal::BufferSize::Default {
        buffers.push(cpal::BufferSize::Default);
    }
    let mut last = None;
    for &buffer_size in &buffers {
        for &format in &formats {
            let config = cpal::StreamConfig {
                buffer_size,
                ..config
            };
            match build_format(device, config, format, shared) {
                Ok(stream) => return Ok((stream, config)),
                Err(e) => last = Some(e),
            }
        }
    }
    Err(AudioError::Device(last.map_or_else(
        || "no stream format".into(),
        |e| e.to_string(),
    )))
}

/// The open stream's device and measured latency, for
/// [`default_output_state`] and [`default_output_info`].
static OPEN: Mutex<Option<(u32, u32)>> = Mutex::new(None);

fn open_latency(id: u32) -> Option<u32> {
    OPEN.lock()
        .unwrap_or_else(|e| e.into_inner())
        .filter(|(open, _)| *open == id)
        .map(|(_, latency)| latency)
}

/// The default output's format and latency. Before a stream measured the
/// device, the latency is one requested callback period.
pub fn default_output_info() -> Result<DeviceInfo> {
    let (host, device) =
        default_device().ok_or_else(|| AudioError::Device("no output device".into()))?;
    let config = device
        .default_output_config()
        .map_err(|e| AudioError::Device(e.to_string()))?;
    let name = device
        .description()
        .map(|d| d.name().to_string())
        .unwrap_or_default();
    let rate = config.sample_rate();
    let buffer = match requested_buffer(host.id(), config.buffer_size(), rate) {
        cpal::BufferSize::Fixed(frames) => frames,
        cpal::BufferSize::Default => buffer_frames(host.id(), rate, buffer_override()),
    };
    let latency = output_id(&device)
        .and_then(open_latency)
        .map_or(buffer, |us| {
            (u64::from(us) * u64::from(rate) / 1_000_000) as u32
        });
    Ok(DeviceInfo {
        name,
        sample_rate: rate,
        channels: usize::from(config.channels()),
        latency_frames: latency,
        safety_offset_frames: 0,
        buffer_frames: buffer,
    })
}

/// The default output's id and presentation latency in µs.
pub fn default_output_state(_rate: u32) -> Option<(u32, u32)> {
    let (_, device) = default_device()?;
    let id = output_id(&device)?;
    if let Some(latency) = open_latency(id) {
        return Some((id, latency));
    }
    let info = default_output_info().ok()?;
    Some((id, info.latency_us()))
}

/// A running output stream (see [`crate::device::OutputStream`]).
pub struct OutputStream {
    stream: Option<cpal::Stream>,
    pub info: DeviceInfo,
    device_id: u32,
    config: cpal::StreamConfig,
    shared: Arc<Shared>,
    own_latency: Option<Arc<AtomicU32>>,
}

impl OutputStream {
    pub fn open(
        callback: impl FnMut(&mut [f32], usize, u64) + Send + 'static,
    ) -> Result<OutputStream> {
        let own = Arc::new(AtomicU32::new(0));
        let read = own.clone();
        let mut stream = Self::open_with_latency(callback, move || read.load(Ordering::Relaxed))?;
        own.store(stream.info.latency_us(), Ordering::Relaxed);
        stream.own_latency = Some(own);
        Ok(stream)
    }

    /// Opens the default output. The callback receives the host time of
    /// each buffer's heard time less `latency_us()`, the latency its
    /// consumer adds back (contract 6: the device latency is folded in by
    /// the clock).
    pub fn open_with_latency(
        callback: impl FnMut(&mut [f32], usize, u64) + Send + 'static,
        latency_us: impl Fn() -> u32 + Send + Sync + 'static,
    ) -> Result<OutputStream> {
        let (host, device) =
            default_device().ok_or_else(|| AudioError::Device("no output device".into()))?;
        let supported = device
            .default_output_config()
            .map_err(|e| AudioError::Device(e.to_string()))?;
        let rate = supported.sample_rate();
        let config = cpal::StreamConfig {
            channels: supported.channels(),
            sample_rate: rate,
            buffer_size: requested_buffer(host.id(), supported.buffer_size(), rate),
        };
        let shared = Arc::new(Shared {
            callback: Mutex::new(Box::new(callback)),
            latency_us: Box::new(latency_us),
            failed: AtomicBool::new(false),
            cpal_delay_us: AtomicU64::new(0),
            callbacks: AtomicU64::new(0),
            overloads: AtomicU64::new(0),
        });
        let (stream, config) = build(&device, config, supported.sample_format(), &shared)?;
        let device_id = output_id(&device).unwrap_or(1);
        let name = device
            .description()
            .map(|d| d.name().to_string())
            .unwrap_or_default();
        let mut out = OutputStream {
            stream: None,
            info: DeviceInfo {
                name,
                sample_rate: rate,
                channels: usize::from(config.channels),
                latency_frames: 0,
                safety_offset_frames: 0,
                buffer_frames: 0,
            },
            device_id,
            config,
            shared,
            own_latency: None,
        };
        out.start(stream)?;
        Ok(out)
    }

    /// Plays `stream` and measures what it reports: its period, and its
    /// queued delay less that period (the analogue of CoreAudio's device +
    /// stream latency).
    fn start(&mut self, stream: cpal::Stream) -> Result<()> {
        let rate = self.config.sample_rate.max(1);
        let requested = match self.config.buffer_size {
            cpal::BufferSize::Fixed(frames) => frames,
            cpal::BufferSize::Default => 0,
        };
        let before = self.shared.callbacks.load(Ordering::Relaxed);
        stream
            .play()
            .map_err(|e| AudioError::Device(e.to_string()))?;
        let deadline = Instant::now() + Duration::from_millis(120);
        while self.shared.callbacks.load(Ordering::Relaxed) < before + 4
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(2));
        }
        let buffer = stream
            .buffer_size()
            .ok()
            .filter(|&f| f > 0)
            .unwrap_or(if requested > 0 { requested } else { 512 });
        let buffer_us = u64::from(buffer) * 1_000_000 / u64::from(rate);
        let latency_us = if self.shared.callbacks.load(Ordering::Relaxed) > before {
            self.shared
                .cpal_delay_us
                .load(Ordering::Relaxed)
                .saturating_sub(buffer_us)
        } else {
            buffer_us
        }
        .min(1_000_000) as u32;
        self.info.buffer_frames = buffer;
        self.info.latency_frames = (u64::from(latency_us) * u64::from(rate) / 1_000_000) as u32;
        if let Some(own) = &self.own_latency {
            own.store(latency_us, Ordering::Relaxed);
        }
        *OPEN.lock().unwrap_or_else(|e| e.into_inner()) = Some((self.device_id, latency_us));
        self.stream = Some(stream);
        Ok(())
    }

    /// Moves the stream to the default output when that changed or the
    /// stream failed (a server restart), keeping its rate and channel
    /// count. True when a new stream plays. Call from a control thread,
    /// never the audio callback.
    pub fn follow_default(&mut self) -> bool {
        let failed = self.failed();
        if failed {
            invalidate_host();
        }
        let Some((_, device)) = default_device() else {
            return false;
        };
        let Some(id) = output_id(&device) else {
            return false;
        };
        if id == self.device_id && !failed && self.stream.is_some() {
            return false;
        }
        // Drop the old stream first: its threads stop before the new one
        // takes the callback.
        drop(self.stream.take());
        let native = device
            .default_output_config()
            .map(|c| c.sample_format())
            .unwrap_or(cpal::SampleFormat::F32);
        let Ok((stream, config)) = build(&device, self.config, native, &self.shared) else {
            self.shared.failed.store(true, Ordering::Relaxed);
            return false;
        };
        self.config = config;
        self.device_id = id;
        self.shared.failed.store(false, Ordering::Relaxed);
        if let Ok(d) = device.description() {
            self.info.name = d.name().to_string();
        }
        if self.start(stream).is_err() {
            self.shared.failed.store(true, Ordering::Relaxed);
            return false;
        }
        true
    }

    pub fn cpal_playback_delay_us(&self) -> u64 {
        self.shared.cpal_delay_us.load(Ordering::Relaxed)
    }

    pub fn callbacks(&self) -> u64 {
        self.shared.callbacks.load(Ordering::Relaxed)
    }

    pub fn overloads(&self) -> u64 {
        self.shared.overloads.load(Ordering::Relaxed)
    }

    pub fn failed(&self) -> bool {
        self.shared.failed.load(Ordering::Relaxed) || self.stream.is_none()
    }

    pub fn pause(&self) -> Result<()> {
        match &self.stream {
            Some(stream) => stream
                .pause()
                .map_err(|e| AudioError::Device(e.to_string())),
            None => Ok(()),
        }
    }
}

impl Drop for OutputStream {
    fn drop(&mut self) {
        drop(self.stream.take());
        let mut open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
        if open.is_some_and(|(id, _)| id == self.device_id) {
            *open = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cpal::HostId::{Alsa, PulseAudio};

    #[test]
    fn periods_follow_the_backend_quantum() {
        assert_eq!(buffer_frames(PulseAudio, 48_000, None), 512);
        assert_eq!(buffer_frames(PulseAudio, 44_100, None), 512);
        assert_eq!(buffer_frames(PulseAudio, 96_000, None), 1024);
        assert_eq!(buffer_frames(PulseAudio, 192_000, None), 2048);
        assert_eq!(buffer_frames(Alsa, 48_000, None), 256);
        assert_eq!(buffer_frames(Alsa, 44_100, None), 256);
        assert_eq!(buffer_frames(Alsa, 96_000, None), 512);
        assert_eq!(buffer_frames(Alsa, 8_000, None), 64);
        assert_eq!(buffer_frames(Alsa, 48_000, Some(128)), 128);
        assert_eq!(buffer_frames(Alsa, 48_000, Some(4)), 256);
        assert_eq!(buffer_frames(Alsa, 48_000, Some(100_000)), 256);
    }

    #[test]
    fn requested_buffer_stays_in_the_advertised_range() {
        use cpal::SupportedBufferSize::{Range, Unknown};
        assert_eq!(
            requested_buffer(
                PulseAudio,
                &Range {
                    min: 1,
                    max: 1 << 20
                },
                48_000
            ),
            cpal::BufferSize::Fixed(512)
        );
        assert_eq!(
            requested_buffer(
                Alsa,
                &Range {
                    min: 1024,
                    max: 8192
                },
                48_000
            ),
            cpal::BufferSize::Fixed(1024)
        );
        assert_eq!(
            requested_buffer(Alsa, &Range { min: 16, max: 128 }, 48_000),
            cpal::BufferSize::Fixed(128)
        );
        assert_eq!(
            requested_buffer(Alsa, &Unknown, 48_000),
            cpal::BufferSize::Default
        );
    }

    #[test]
    fn integer_devices_get_full_scale_clipped_samples() {
        let mix = [0.0f32, 1.0, -1.0, 0.5, 2.0, -3.0, f32::NAN];
        let mut i16s = [0i16; 7];
        convert(&mix, &mut i16s);
        assert_eq!(i16s, [0, i16::MAX, i16::MIN, 16384, i16::MAX, i16::MIN, 0]);
        let mut u8s = [0u8; 7];
        convert(&mix, &mut u8s);
        assert_eq!(u8s, [128, 255, 0, 192, 255, 0, 128]);
        let mut u16s = [0u16; 7];
        convert(&mix, &mut u16s);
        assert_eq!(u16s[..3], [32768, u16::MAX, 0]);
        let mut i32s = [0i32; 7];
        convert(&mix, &mut i32s);
        assert_eq!(i32s[..3], [0, i32::MAX, i32::MIN]);
        let mut f64s = [1f64; 7];
        convert(&mix, &mut f64s);
        assert_eq!(f64s, [0.0, 1.0, -1.0, 0.5, 1.0, -1.0, 0.0]);
    }

    #[test]
    fn heard_filter_follows_buffers_and_rejects_jitter() {
        let mut f = HeardFilter::new(48_000);
        // 480 frames = 10 ms.
        assert_eq!(f.heard(1_000_000, 480), 1_000_000);
        // ±2 ms jitter around the true line moves the output by 1/16 of it.
        let a = f.heard(1_012_000, 480);
        assert_eq!(a, 1_010_125);
        let b = f.heard(1_018_000, 480);
        assert!((b as i64 - 1_020_000).abs() < 300, "{b}");
        // Many buffers of steady jitter stay within a fraction of it.
        let mut at = 1_020_000u64;
        for i in 0..200 {
            at += 10_000;
            let raw = if i % 2 == 0 { at + 1_500 } else { at - 1_500 };
            let heard = f.heard(raw, 480);
            assert!(
                (heard as i64 - at as i64).abs() < 400,
                "{i}: {heard} vs {at}"
            );
        }
    }

    #[test]
    fn heard_filter_tracks_device_drift_and_snaps_on_jumps() {
        let mut f = HeardFilter::new(48_000);
        // The device runs 100 ppm slow against the host clock.
        let period = 10_001.0;
        let mut worst: f64 = 0.0;
        for i in 0..2_000 {
            let raw = 5_000_000.0 + i as f64 * period;
            let heard = f.heard(raw as u64, 480) as f64;
            if i > 200 {
                worst = worst.max((heard - raw).abs());
            }
        }
        assert!(worst < 50.0, "{worst}");
        // The server reports its latency late: a 30 ms jump is taken as is.
        let jump = 5_000_000 + 2_000 * 10_001 + 30_000;
        assert_eq!(f.heard(jump, 480), jump);
    }
}
