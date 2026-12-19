//! The agent's voice, played on this computer.
//!
//! The brain sends its speech as `MediaKind::VoiceOut` frames: PCM16 mono at
//! 24 kHz. A sound card rarely takes that shape, so [`VoicePlayer`] asks the
//! default output device for its own configuration and converts: the 24 kHz
//! stream is resampled to the device's rate, spread over its channels, and
//! written in whatever sample format it asked for (f32 and i16 on Windows,
//! more formats elsewhere).
//!
//! The player owns one output stream for the life of a session. [`push_pcm16`]
//! appends a frame to a queue the audio callback drains; [`flush`] drops what
//! has not been played yet (the user interrupted the agent, or live mode
//! ended). Nothing here captures audio: the microphone is a later step.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream, StreamConfig};

/// The rate the brain speaks at (`audio_rate` in `live.state`).
pub const VOICE_RATE: u32 = 24_000;

/// A voice that could not be played on this machine.
#[derive(Debug)]
pub struct VoiceError(pub String);

impl std::fmt::Display for VoiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for VoiceError {}

impl From<String> for VoiceError {
    fn from(s: String) -> Self {
        VoiceError(s)
    }
}

/// A microphone that could not be opened on this machine.
#[derive(Debug)]
pub struct MicError(pub String);

impl std::fmt::Display for MicError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for MicError {}

impl From<String> for MicError {
    fn from(s: String) -> Self {
        MicError(s)
    }
}

/// What a microphone writes into: the session drains it on its own thread
/// and sends each chunk as a `MediaKind::AudioIn` frame.
pub type MicSink = Arc<Mutex<Vec<i16>>>;

/// A device's input stream, kept open, writing the microphone's PCM16 mono
/// at 24 kHz into a shared buffer the session drains.
pub struct VoiceMic {
    /// The open input stream, `None` for the device-less player tests build.
    _stream: Option<Stream>,
    buf: MicSink,
    /// The device's rate and shape, kept so the log line can say what the
    /// microphone is (the resampler works from `rate / VOICE_RATE`).
    step_num: u32,
    channels: u16,
    format: SampleFormat,
}

impl VoiceMic {
    /// Open the default input device and start capturing. Fails when the
    /// machine has no microphone or will not give it to us; the caller then
    /// runs without a microphone instead of failing the session.
    pub fn open() -> Result<VoiceMic, MicError> {
        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .ok_or_else(|| "no input device".to_string())?;
        let supported = device
            .default_input_config()
            .map_err(|e| format!("no input configuration: {e}"))?;
        let format = supported.sample_format();
        let channels = supported.channels();
        let rate = supported.sample_rate();
        let config: StreamConfig = supported.config();
        let buf: MicSink = Arc::new(Mutex::new(Vec::new()));
        let stream = build_input(&device, &config, format, channels, rate, buf.clone())?;
        stream.play().map_err(|e| format!("could not start the input stream: {e}"))?;
        Ok(VoiceMic {
            _stream: Some(stream),
            buf,
            step_num: rate,
            channels,
            format,
        })
    }

    /// The device's own shape, for the log line that says where the mic goes.
    pub fn describe(&self) -> String {
        format!("{} Hz, {} channel(s), {:?}", self.step_num, self.channels, self.format)
    }

    /// Take the PCM16 24 kHz mono samples captured since the last call.
    /// Empty when the callback has not run yet.
    pub fn take_pcm16(&mut self) -> Vec<i16> {
        let mut b = self.buf.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *b)
    }

    /// Samples captured so far (a test view; the session drains as it goes).
    pub fn queued(&self) -> usize {
        self.buf.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// A microphone with no device behind it: tests push PCM16 into it as
    /// the audio callback would.
    #[doc(hidden)]
    pub fn silent_for_test(rate: u32, channels: u16) -> VoiceMic {
        VoiceMic {
            _stream: None,
            buf: Arc::new(Mutex::new(Vec::new())),
            step_num: rate,
            channels,
            format: SampleFormat::F32,
        }
    }

    /// Push PCM16 into the buffer as the audio callback would (tests only).
    #[doc(hidden)]
    pub fn push_for_test(&mut self, pcm: &[i16]) {
        self.buf.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(pcm);
    }
}

/// Build the input stream for `format`, converting what the device gives to
/// PCM16 mono at [`VOICE_RATE`] in `buf`.
fn build_input(
    device: &cpal::Device,
    config: &StreamConfig,
    format: SampleFormat,
    channels: u16,
    rate: u32,
    buf: MicSink,
) -> Result<Stream, MicError> {
    // An overrun means a callback's buffer was late: the stream is still
    // running and the next buffer arrives, so the line is worth saying once
    // and not every time a busy machine drops one.
    let reported = Arc::new(AtomicBool::new(false));
    let err = move |e: cpal::Error| {
        if !reported.swap(true, Ordering::Relaxed) {
            eprintln!("audio: input stream error: {e}");
        }
    };
    let step_den = rate as f64 / VOICE_RATE as f64;
    let b = buf;
    let stream = match format {
        SampleFormat::F32 => device.build_input_stream::<f32, _, _>(
            config.clone(),
            move |data: &[f32], _| {
                let pcm = resample_input(data, channels, step_den);
                b.lock().unwrap_or_else(|e| e.into_inner()).extend(pcm);
            },
            err,
            None,
        ),
        SampleFormat::I16 => device.build_input_stream::<i16, _, _>(
            config.clone(),
            move |data: &[i16], _| {
                let pcm = resample_input(data, channels, step_den);
                b.lock().unwrap_or_else(|e| e.into_inner()).extend(pcm);
            },
            err,
            None,
        ),
        SampleFormat::U16 => device.build_input_stream::<u16, _, _>(
            config.clone(),
            move |data: &[u16], _| {
                let pcm = resample_input(data, channels, step_den);
                b.lock().unwrap_or_else(|e| e.into_inner()).extend(pcm);
            },
            err,
            None,
        ),
        other => return Err(MicError(format!("unsupported sample format {other:?}"))),
    };
    stream.map_err(|e| MicError(format!("could not open the input stream: {e}")))
}

/// One device buffer, already converted to i16. Each conversion is done here
/// so the resampler has a single input type.
trait ToI16 {
    fn to_i16(self) -> i16;
}

impl ToI16 for f32 {
    fn to_i16(self) -> i16 {
        (self.clamp(-1.0, 1.0) * 32767.0).round() as i16
    }
}
impl ToI16 for i16 {
    fn to_i16(self) -> i16 {
        self
    }
}
impl ToI16 for u16 {
    fn to_i16(self) -> i16 {
        (self as i32 - 32768).clamp(-32768, 32767) as i16
    }
}

/// Downmix to mono, then resample by `step` (device rate / 24 kHz) with
/// linear interpolation and a carried fraction so buffers join seamlessly.
fn resample_input<T: Copy + ToI16>(data: &[T], channels: u16, step: f64) -> Vec<i16> {
    if data.is_empty() {
        return Vec::new();
    }
    let ch = channels.max(1) as usize;
    let frames = data.len() / ch;
    if frames == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(frames);
    let mut next = 0.0f64;
    while next < frames as f64 {
        let i = next.floor() as usize;
        let j = (i + 1).min(frames - 1);
        let frac = next - i as f64;
        let a = data[i * ch].to_i16() as f64;
        let b = data[j * ch].to_i16() as f64;
        out.push((a + (b - a) * frac).round() as i16);
        next += step;
    }
    out
}

/// The queue the audio callback reads and the session writes.
#[derive(Default)]
struct Queue {
    samples: VecDeque<f32>,
    /// Samples dropped because the callback fell behind. A voice that skips
    /// is better than one that grows further and further behind.
    dropped: u64,
}

/// How much audio may wait to be played: eight seconds at 48 kHz, a bound
/// that keeps a runaway brain from growing the queue without limit.
const MAX_QUEUED: usize = 48_000 * 8;

/// A device's output stream, kept open, with the agent's voice queued into it.
pub struct VoicePlayer {
    /// The open stream, `None` for the queue-only player tests build.
    _stream: Option<Stream>,
    queue: Arc<Mutex<Queue>>,
    /// Device rate divided by [`VOICE_RATE`], kept as the pair so the
    /// resampler advances by a whole fraction instead of a float.
    step_num: u32,
    step_den: u32,
    channels: u16,
    format: SampleFormat,
    /// Where the next input sample is read from: a fraction of a sample
    /// between the last and the next one, so frames join without a click.
    carry: f64,
    last: f32,
}

impl VoicePlayer {
    /// Open the default output device. Fails when this computer has no
    /// output device or will not give it to us: the session keeps working
    /// without a voice, and the caller says so once.
    pub fn open() -> Result<VoicePlayer, VoiceError> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| "no output device".to_string())?;
        let supported = device
            .default_output_config()
            .map_err(|e| format!("no output configuration: {e}"))?;
        let format = supported.sample_format();
        let channels = supported.channels();
        let rate = supported.sample_rate();
        let config: StreamConfig = supported.config();
        let queue = Arc::new(Mutex::new(Queue::default()));
        let stream = build_stream(&device, &config, format, channels, queue.clone())?;
        stream.play().map_err(|e| format!("could not start the output stream: {e}"))?;
        Ok(VoicePlayer {
            _stream: Some(stream),
            queue,
            step_num: rate,
            step_den: VOICE_RATE,
            channels,
            format,
            carry: 0.0,
            last: 0.0,
        })
    }

    /// The device's own shape, for the log line that says where the voice goes.
    pub fn describe(&self) -> String {
        format!(
            "{} Hz, {} channel(s), {:?}",
            self.step_num, self.channels, self.format
        )
    }

    /// Queue one `VoiceOut` frame: PCM16 little-endian mono at 24 kHz, as the
    /// brain sends it. A trailing odd byte is ignored (the brain always sends
    /// whole samples).
    pub fn push_pcm16(&mut self, pcm: &[u8]) {
        if pcm.len() < 2 {
            return;
        }
        let mut out = Vec::with_capacity(pcm.len() / 2);
        for chunk in pcm.chunks_exact(2) {
            let sample = i16::from_le_bytes([chunk[0], chunk[1]]) as f32 / 32768.0;
            // Linear interpolation between the previous sample and this one:
            // `carry` says how far into that gap the device's next sample
            // falls. The device rate is usually a whole multiple of 24 kHz
            // (48 kHz), where this is a plain sample-and-hold.
            while self.carry < 1.0 {
                out.push(self.last + (sample - self.last) * self.carry as f32);
                self.carry += self.step_den as f64 / self.step_num as f64;
            }
            self.carry -= 1.0;
            self.last = sample;
        }
        let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        let room = MAX_QUEUED.saturating_sub(queue.samples.len());
        let take = room.min(out.len());
        queue.samples.extend(out[..take].iter().copied());
        queue.dropped += (out.len() - take) as u64;
    }

    /// Drop everything queued and not yet played: the agent was interrupted
    /// or live mode ended. The stream stays open for the next thing said.
    pub fn flush(&mut self) {
        let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        queue.samples.clear();
        self.carry = 0.0;
        self.last = 0.0;
    }

    /// Samples dropped because the device could not keep up, since opening.
    pub fn dropped(&self) -> u64 {
        self.queue.lock().unwrap_or_else(|e| e.into_inner()).dropped
    }

    /// Samples waiting to be played (read by the audio callback as it drains
    /// them). A test-only view: the session never needs it.
    pub fn queued(&self) -> usize {
        self.queue.lock().unwrap_or_else(|e| e.into_inner()).samples.len()
    }

    /// A player with no device behind it: the queue and the resampler are
    /// real, nothing is played. Tests on machines without a sound card use it.
    #[doc(hidden)]
    pub fn silent_for_test(rate: u32, channels: u16) -> VoicePlayer {
        VoicePlayer {
            _stream: None,
            queue: Arc::new(Mutex::new(Queue::default())),
            step_num: rate,
            step_den: VOICE_RATE,
            channels,
            format: SampleFormat::F32,
            carry: 0.0,
            last: 0.0,
        }
    }
}

/// Build the output stream for `format`, writing the queue's samples in the
/// device's own sample type and channel count.
fn build_stream(
    device: &cpal::Device,
    config: &StreamConfig,
    format: SampleFormat,
    channels: u16,
    queue: Arc<Mutex<Queue>>,
) -> Result<Stream, VoiceError> {
    let err = |e: cpal::Error| eprintln!("audio: output stream error: {e}");
    let mut q = queue;
    let stream = match format {
        SampleFormat::F32 => device.build_output_stream::<f32, _, _>(
            config.clone(),
            move |data: &mut [f32], _| {
                let frames = fill(&mut q, data.len(), channels);
                write_f32(data, &frames);
            },
            err,
            None,
        ),
        SampleFormat::I16 => device.build_output_stream::<i16, _, _>(
            config.clone(),
            move |data: &mut [i16], _| {
                let frames = fill(&mut q, data.len(), channels);
                write_i16(data, &frames);
            },
            err,
            None,
        ),
        SampleFormat::U16 => device.build_output_stream::<u16, _, _>(
            config.clone(),
            move |data: &mut [u16], _| {
                let frames = fill(&mut q, data.len(), channels);
                write_u16(data, &frames);
            },
            err,
            None,
        ),
        other => return Err(VoiceError(format!("unsupported sample format {other:?}"))),
    };
    stream.map_err(|e| VoiceError(format!("could not open the output stream: {e}")))
}

/// Take as many mono samples as the callback needs (one per frame, `channels`
/// wide) and return them, zero-filled when the queue runs dry.
fn fill(queue: &mut Arc<Mutex<Queue>>, len: usize, channels: u16) -> Vec<f32> {
    let frames = len / channels.max(1) as usize;
    let mut out = Vec::with_capacity(frames);
    let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
    for _ in 0..frames {
        out.push(q.samples.pop_front().unwrap_or(0.0));
    }
    out
}

fn write_f32(data: &mut [f32], mono: &[f32]) {
    for (frame, &s) in data.chunks_mut(2).zip(mono) {
        for slot in frame {
            *slot = s;
        }
    }
}

fn write_i16(data: &mut [i16], mono: &[f32]) {
    for (frame, &s) in data.chunks_mut(2).zip(mono) {
        let v = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        for slot in frame {
            *slot = v;
        }
    }
}

fn write_u16(data: &mut [u16], mono: &[f32]) {
    for (frame, &s) in data.chunks_mut(2).zip(mono) {
        let v = ((s.clamp(-1.0, 1.0) * 32767.0).round() as i32 + 32768).clamp(0, 65535) as u16;
        for slot in frame {
            *slot = v;
        }
    }
}

#[cfg(test)]
mod mic_tests {
    use super::*;

    #[test]
    fn downmix_takes_the_first_channel_and_keeps_the_rate() {
        // Stereo 48 kHz: 96 frames of L=100, R=200 -> 48 kHz resampled to
        // 24 kHz gives half the frames, all from the left channel.
        let data: Vec<i16> = (0..96).flat_map(|_| [100i16, 200i16]).collect();
        let out = resample_input(&data, 2, 48_000.0 / 24_000.0);
        assert_eq!(out.len(), 48);
        assert!(out.iter().all(|&s| s == 100));
    }

    #[test]
    fn a_44k_microphone_is_resampled_to_24k_by_the_rate_ratio() {
        let data: Vec<i16> = vec![0i16; 44_100];
        let out = resample_input(&data, 1, 44_100.0 / 24_000.0);
        assert!((out.len() as i64 - 24_000).abs() <= 2, "{}", out.len());
    }

    #[test]
    fn f32_and_u16_samples_are_converted_to_i16() {
        assert_eq!(0.5f32.to_i16(), 16384);
        assert_eq!((-1.0f32).to_i16(), -32767);
        assert_eq!(0u16.to_i16(), -32768);
        assert_eq!(32768u16.to_i16(), 0);
        assert_eq!(65535u16.to_i16(), 32767);
    }

    #[test]
    fn a_mono_48k_microphone_gives_half_as_many_24k_samples() {
        let data: Vec<i16> = (0..48).map(|i| (i * 10) as i16).collect();
        let out = resample_input(&data, 1, 48_000.0 / 24_000.0);
        assert_eq!(out.len(), 24);
        assert_eq!(out[0], 0);
        assert_eq!(out[1], 20);
    }

    #[test]
    fn the_mic_take_drains_what_the_callback_pushed() {
        let mut mic = VoiceMic::silent_for_test(48_000, 1);
        mic.push_for_test(&[1, 2, 3]);
        assert_eq!(mic.queued(), 3);
        assert_eq!(mic.take_pcm16(), vec![1, 2, 3]);
        assert!(mic.take_pcm16().is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A player with no device behind it: the queue and the resampler are
    /// what these tests exercise.
    fn quiet_player(rate: u32, channels: u16) -> VoicePlayer {
        VoicePlayer::silent_for_test(rate, channels)
    }

    #[test]
    fn a_24k_frame_at_48k_gives_two_device_samples_per_input_sample() {
        let mut p = quiet_player(48_000, 1);
        // One second of silence would be 24 000 samples; a quarter second is 6 000.
        let pcm: Vec<u8> = (0..6_000i16).flat_map(|_| 0i16.to_le_bytes()).collect();
        p.push_pcm16(&pcm);
        let queued = p.queue.lock().unwrap().samples.len();
        assert_eq!(queued, 12_000);
    }

    #[test]
    fn a_44k_device_is_resampled_by_the_rate_ratio() {
        let mut p = quiet_player(44_100, 1);
        let pcm: Vec<u8> = (0..24_000i16).flat_map(|_| 0i16.to_le_bytes()).collect();
        p.push_pcm16(&pcm);
        let queued = p.queue.lock().unwrap().samples.len();
        // One second at 24 kHz becomes one second at 44.1 kHz, within one sample.
        assert!((queued as i64 - 44_100).abs() <= 1, "queued {queued}");
    }

    #[test]
    fn a_runaway_brain_is_bounded_and_the_drops_are_counted() {
        let mut p = quiet_player(48_000, 1);
        // Two minutes of speech (2 × 60 × 24 000 samples), far past the queue bound.
        let pcm: Vec<u8> = (0..2_880_000i32).flat_map(|_| 0i16.to_le_bytes()).collect();
        p.push_pcm16(&pcm);
        let q = p.queue.lock().unwrap();
        assert!(q.samples.len() <= MAX_QUEUED);
        assert!(q.dropped > 0);
    }

    /// The queue is shared with the audio callback, so the tests read it
    /// through the same lock the device would; flush empties it.
    #[test]
    fn a_whole_frame_is_kept_and_flush_empties_it() {
        let mut p = quiet_player(48_000, 1);
        let pcm: Vec<u8> = (0..48i16).flat_map(|_| 1000i16.to_le_bytes()).collect();
        p.push_pcm16(&pcm);
        assert_eq!(p.queue.lock().unwrap().samples.len(), 96);
        p.flush();
        assert!(p.queue.lock().unwrap().samples.is_empty());
        assert_eq!(p.dropped(), 0);
    }

    #[test]
    fn an_odd_trailing_byte_is_ignored() {
        let mut p = quiet_player(48_000, 1);
        p.push_pcm16(&[1, 2, 3]);
        // One whole sample (2 bytes) became two device samples; the stray byte did nothing.
        assert_eq!(p.queue.lock().unwrap().samples.len(), 2);
    }
}
