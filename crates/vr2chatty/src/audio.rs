// Audio capture module — microphone input via cpal, resampled to 16 kHz mono.
//
// Captures from the default input device, converts to 16 kHz mono f32 PCM,
// and delivers resampled audio chunks to the pipeline via a channel.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use log::{error, info};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

const TARGET_SAMPLE_RATE: u32 = 16_000;
/// Number of (target-rate) frames per emitted chunk.
const OUTPUT_CHUNK_FRAMES: usize = 4096;

/// Errors that can occur when initializing audio capture.
#[derive(Debug)]
pub enum AudioError {
    /// No default input device was found on the system.
    DeviceNotFound,
    /// Failed to query the device's default input configuration.
    DefaultConfigFailed(String),
    /// Failed to build the cpal input stream.
    BuildStreamFailed(String),
    /// Failed to start the cpal input stream.
    StreamStartFailed(String),
    /// Unsupported sample format (only F32 and I16 are supported).
    UnsupportedFormat,
}

impl std::fmt::Display for AudioError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DeviceNotFound => write!(f, "no default input device found"),
            Self::DefaultConfigFailed(e) => write!(f, "failed to get input config: {e}"),
            Self::BuildStreamFailed(e) => write!(f, "failed to build audio stream: {e}"),
            Self::StreamStartFailed(e) => write!(f, "failed to start audio stream: {e}"),
            Self::UnsupportedFormat => write!(
                f,
                "unsupported sample format (only F32 and I16 are supported)"
            ),
        }
    }
}

impl std::error::Error for AudioError {}

/// Shared state between the cpal callback (audio thread) and the consumer.
struct AudioState {
    /// Accumulated mono f32 samples at the native device sample rate.
    accumulator: Vec<f32>,
    /// Channel to send resampled output chunks.
    sender: mpsc::SyncSender<Vec<f32>>,
    /// Native device sample rate (Hz).
    native_rate: u32,
    /// Number of channels from the device.
    native_channels: u16,
}

impl AudioState {
    /// Process a block of interleaved f32 samples from the device, feeding
    /// the accumulator and emitting resampled chunks when enough data is
    /// available.
    fn feed_interleaved_f32(&mut self, data: &[f32]) {
        let num_frames = data.len() / self.native_channels as usize;

        // Convert to mono by averaging channels.
        if self.native_channels == 1 {
            self.accumulator.extend_from_slice(data);
        } else {
            for frame_idx in 0..num_frames {
                let mut sum = 0.0f32;
                for ch in 0..self.native_channels as usize {
                    sum += data[frame_idx * self.native_channels as usize + ch];
                }
                self.accumulator.push(sum / self.native_channels as f32);
            }
        }

        // Drain completed chunks: resample to 16 kHz.
        self.drain_chunks();
    }

    /// Process a block of interleaved i16 samples, converting to f32 and
    /// averaging to mono.
    fn feed_interleaved_i16(&mut self, data: &[i16]) {
        let num_frames = data.len() / self.native_channels as usize;
        if self.native_channels == 1 {
            self.accumulator
                .extend(data.iter().map(|&s| s as f32 / 32768.0));
        } else {
            for frame_idx in 0..num_frames {
                let mut sum = 0.0f32;
                for ch in 0..self.native_channels as usize {
                    sum += data[frame_idx * self.native_channels as usize + ch] as f32 / 32768.0;
                }
                self.accumulator.push(sum / self.native_channels as f32);
            }
        }

        self.drain_chunks();
    }

    /// If enough native-rate samples are accumulated, resample them to
    /// 16 kHz and send the output chunk via the channel.
    fn drain_chunks(&mut self) {
        // How many native-rate frames we need to produce one output chunk
        // of OUTPUT_CHUNK_FRAMES at the target rate.
        let needed_native = (OUTPUT_CHUNK_FRAMES as u64 * self.native_rate as u64)
            .div_ceil(TARGET_SAMPLE_RATE as u64) as usize;

        while self.accumulator.len() >= needed_native {
            let input: Vec<f32> = self.accumulator.drain(..needed_native).collect();

            // If native rate equals target, no resampling needed.
            let output = if self.native_rate == TARGET_SAMPLE_RATE {
                input
            } else {
                resample_chunk(&input, self.native_rate, TARGET_SAMPLE_RATE)
            };

            // Send to consumer; if the channel is full, try_send returns
            // Err(Full) and this chunk is dropped (newest is discarded).
            let _ = self.sender.try_send(output);
        }
    }
}

/// Simple linear-interpolation resampler for converting a buffer from
/// `input_rate` to `output_rate`.
///
/// rubato requires a structured frame-by-frame processing loop with fixed
/// resampler instances. For our use case — where we want to resample
/// arbitrarily sized buffers — a straightforward linear resampler is
/// sufficient and avoids the complexity of managing rubato's state across
/// the audio callback boundary.
fn resample_chunk(samples: &[f32], input_rate: u32, output_rate: u32) -> Vec<f32> {
    if samples.is_empty() {
        return Vec::new();
    }

    let ratio = input_rate as f64 / output_rate as f64;
    let output_len = ((samples.len() as f64 / ratio).ceil() as usize).max(1);
    let mut output = Vec::with_capacity(output_len);

    for i in 0..output_len {
        let src_idx = i as f64 * ratio;
        let src_idx_floor = src_idx.floor() as usize;
        let src_idx_ceil = (src_idx_floor + 1).min(samples.len() - 1);
        let frac = src_idx - src_idx_floor as f64;

        let sample =
            samples[src_idx_floor] as f64 * (1.0 - frac) + samples[src_idx_ceil] as f64 * frac;
        output.push(sample as f32);
    }

    output
}

/// Captures audio from the default microphone, resamples to 16 kHz mono f32,
/// and delivers chunks via [`take_receiver`](AudioCapture::take_receiver).
pub struct AudioCapture {
    #[allow(dead_code)]
    stream: Option<cpal::Stream>,
    /// The receiver end of the audio chunk channel. Wrapped in a `Mutex<Option>`
    /// so it can be taken exactly once for transfer to a background processing
    /// thread.
    chunk_rx: Mutex<Option<mpsc::Receiver<Vec<f32>>>>,
    /// The sample rate of output audio chunks (always 16000 Hz).
    sample_rate: u32,
}

impl AudioCapture {
    /// Lock the receiver slot, tolerating a poisoned mutex so a panic in one
    /// consumer doesn't permanently break audio capture.
    fn lock_chunk_rx(&self) -> std::sync::MutexGuard<'_, Option<mpsc::Receiver<Vec<f32>>>> {
        self.chunk_rx
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Start capturing from the default input device.
    ///
    /// Returns an `AudioCapture` that can be polled for 16 kHz mono f32
    /// audio chunks. If the native device rate differs from 16 kHz or the
    /// device provides more than one channel, automatic conversion is applied.
    pub fn start() -> Result<Self, AudioError> {
        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .ok_or(AudioError::DeviceNotFound)?;

        let config = device
            .default_input_config()
            .map_err(|e| AudioError::DefaultConfigFailed(e.to_string()))?;

        let native_rate = config.sample_rate();
        let native_channels = config.channels();

        info!(
            "Audio device: {} ({} Hz, {} channel(s))",
            device, native_rate, native_channels
        );

        let (tx, rx) = mpsc::sync_channel::<Vec<f32>>(64);

        let state = Arc::new(Mutex::new(AudioState {
            accumulator: Vec::with_capacity(native_rate as usize * 4), // ~4 seconds buffer
            sender: tx,
            native_rate,
            native_channels,
        }));

        let stream = match config.sample_format() {
            cpal::SampleFormat::F32 => build_f32_stream(&device, config.config(), state)?,
            cpal::SampleFormat::I16 => build_i16_stream(&device, config.config(), state)?,
            _ => return Err(AudioError::UnsupportedFormat),
        };

        stream
            .play()
            .map_err(|e| AudioError::StreamStartFailed(e.to_string()))?;

        info!("Audio capture started (→ {} Hz mono)", TARGET_SAMPLE_RATE);

        Ok(Self {
            stream: Some(stream),
            chunk_rx: Mutex::new(Some(rx)),
            sample_rate: TARGET_SAMPLE_RATE,
        })
    }

    /// Try to receive the next chunk of resampled audio without blocking.
    /// Returns `None` if no chunk is available yet, or if the receiver has
    /// been taken via [`take_receiver`].
    pub fn try_recv_chunk(&self) -> Option<Vec<f32>> {
        self.lock_chunk_rx().as_ref()?.try_recv().ok()
    }

    /// Block until the next chunk of resampled audio is available.
    /// Returns an error if the channel is disconnected or the receiver
    /// has been taken.
    pub fn recv_chunk(&self) -> Result<Vec<f32>, mpsc::RecvError> {
        self.lock_chunk_rx().as_ref().ok_or(mpsc::RecvError)?.recv()
    }

    /// Get an iterator that yields available chunks without blocking.
    /// Returns an empty iterator if the receiver has been taken.
    pub fn try_iter(&self) -> impl Iterator<Item = Vec<f32>> {
        // Collect available items without blocking — after take_receiver
        // this returns empty.
        let mut items = Vec::new();
        if let Some(rx) = self.lock_chunk_rx().as_ref() {
            while let Ok(chunk) = rx.try_recv() {
                items.push(chunk);
            }
        }
        items.into_iter()
    }

    /// Take ownership of the receiver, transferring it to a background
    /// thread for continuous pipeline processing.
    ///
    /// After calling this, [`try_recv_chunk`], [`recv_chunk`], and
    /// [`try_iter`] will return empty/error results. This is a one-shot
    /// operation; subsequent calls return `None`.
    pub fn take_receiver(&self) -> Option<mpsc::Receiver<Vec<f32>>> {
        self.lock_chunk_rx().take()
    }

    /// Return the output sample rate (always 16000 Hz).
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
}

// ── Stream builders ────────────────────────────────────────────────────────

fn build_f32_stream(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    state: Arc<Mutex<AudioState>>,
) -> Result<cpal::Stream, AudioError> {
    device
        .build_input_stream(
            config,
            move |data: &[f32], _: &cpal::InputCallbackInfo| {
                if let Ok(mut s) = state.try_lock() {
                    s.feed_interleaved_f32(data);
                }
            },
            move |err| {
                error!("Audio capture error: {err}");
            },
            None,
        )
        .map_err(|e| AudioError::BuildStreamFailed(e.to_string()))
}

fn build_i16_stream(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    state: Arc<Mutex<AudioState>>,
) -> Result<cpal::Stream, AudioError> {
    device
        .build_input_stream(
            config,
            move |data: &[i16], _: &cpal::InputCallbackInfo| {
                if let Ok(mut s) = state.try_lock() {
                    s.feed_interleaved_i16(data);
                }
            },
            move |err| {
                error!("Audio capture error: {err}");
            },
            None,
        )
        .map_err(|e| AudioError::BuildStreamFailed(e.to_string()))
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resample_noop_same_rate() {
        let input: Vec<f32> = (0..100).map(|x| x as f32 / 100.0).collect();
        let output = resample_chunk(&input, 16000, 16000);
        assert_eq!(input.len(), output.len());
        for (a, b) in input.iter().zip(output.iter()) {
            assert!((a - b).abs() < 1e-6, "{a} != {b}");
        }
    }

    #[test]
    fn resample_downsample_48000_to_16000() {
        // 48000 Hz → 16000 Hz (3:1 ratio)
        let input: Vec<f32> = (0..4800).map(|x| (x as f32 * 0.001).sin()).collect();
        let output = resample_chunk(&input, 48000, 16000);
        // Output should be roughly 1/3 of input
        let expected_len = input.len() / 3;
        assert!(
            output.len() >= expected_len - 1 && output.len() <= expected_len + 1,
            "expected ~{expected_len}, got {}",
            output.len()
        );
        // Output should contain values in [-1, 1]
        for &sample in &output {
            assert!(
                sample >= -1.0 && sample <= 1.0,
                "sample {sample} out of range"
            );
        }
    }

    #[test]
    fn resample_downsample_44100_to_16000() {
        let input: Vec<f32> = (0..44100).map(|x| (x as f32 * 0.0001).sin()).collect();
        let output = resample_chunk(&input, 44100, 16000);
        // No crash, and output is non-empty
        assert!(!output.is_empty());
    }

    #[test]
    fn resample_empty_input() {
        let output = resample_chunk(&[], 48000, 16000);
        assert!(output.is_empty());
    }

    #[test]
    fn resample_single_sample() {
        let output = resample_chunk(&[0.5], 44100, 16000);
        // With one input sample, we should get at least one output
        assert!(!output.is_empty());
    }
}
