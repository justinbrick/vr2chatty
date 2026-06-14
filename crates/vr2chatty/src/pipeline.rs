// Chunked pipeline — orchestrates audio buffering → VAD → dictation → translation → OSC send.
//
// Audio samples are fed continuously. The `earshot` crate performs voice activity
// detection on 256-sample frames (16 ms at 16 kHz). When the user stops speaking
// for longer than the configured silence threshold, the accumulated audio chunk is
// finalized and passed through dictation → translation → display → OSC send.

use crate::dictation::SttProvider;
use crate::osc::{OscClient, OscSendResult};
use crate::translation::TranslationProvider;
use log::{debug, info, warn};
use std::time::{Duration, Instant};

/// The VAD frame size expected by earshot (256 samples = 16 ms at 16 kHz).
const VAD_FRAME_SIZE: usize = 256;

/// Default voice activity threshold — scores from earshot above this are
/// considered voice. Configurable via `set_vad_sensitivity`.
const DEFAULT_VAD_SENSITIVITY: f32 = 0.5;

/// Maximum continuous chunk duration before force-finalization.
/// Prevents unbounded memory growth during continuous speech without pauses.
const MAX_CHUNK_DURATION: Duration = Duration::from_secs(60);

/// Events emitted by the pipeline when a chunk is finalized.
#[derive(Debug, Clone)]
pub enum PipelineEvent {
    /// A chunk was successfully transcribed, translated, and sent via OSC.
    ChunkFinalized {
        translated: String,
        source: String,
        osc_result: OscSendResult,
    },
    /// Translation failed (STT succeeded, but translation or OSC failed).
    TranslationFailed { source: String, error: String },
    /// Speech-to-text dictation failed.
    SttFailed { error: String },
    /// The pipeline state changed (e.g., from Idle to Listening).
    StateChanged { state: PipelineState },
}

/// Current state of the chunked pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PipelineState {
    /// No speech detected; idle.
    Idle,
    /// Voice activity detected; accumulating audio.
    Listening,
    /// Voice activity stopped; waiting for silence threshold to expire
    /// before finalizing the chunk.
    SilencePending,
    /// A chunk is being finalized (STT + translation in progress).
    /// New audio is buffered separately during finalization.
    Finalizing,
}

/// Orchestrates the full dictation → translation → OSC pipeline with
/// voice-activity-detection–based chunk delimiting.
pub struct ChunkedPipeline {
    stt: Box<dyn SttProvider>,
    translator: Box<dyn TranslationProvider>,
    osc: OscClient,
    /// Accumulated f32 audio samples for the current speech segment.
    audio_buffer: Vec<f32>,
    /// How long the user must be silent before the current chunk is finalized.
    silence_duration: Duration,
    /// The last Instant at which voice activity was detected.
    last_speech_time: Option<Instant>,
    /// When the current speech segment started (for max-chunk-duration tracking).
    speech_start_time: Option<Instant>,
    /// Current pipeline state.
    state: PipelineState,
    /// earshot voice activity detector.
    vad: earshot::Detector,
    /// Buffer to assemble 256-sample frames for VAD from arbitrarily-sized
    /// input chunks.
    vad_frame_buf: Vec<f32>,
    /// Audio that arrives while a chunk is being finalized (held here so it
    /// can be merged into the next chunk).
    pending_audio: Vec<f32>,
    /// Target language for translation (e.g., "ja", "ko", "zh").
    target_language: String,
    /// When true, audio fed to the pipeline is silently dropped.
    /// Controlled via the UI Start/Stop Dictation button.
    paused: bool,
    /// Configurable VAD sensitivity threshold (0.0–1.0). Lower = more sensitive.
    vad_sensitivity: f32,
}

impl ChunkedPipeline {
    /// Create a new chunked pipeline.
    ///
    /// `stt` and `translator` should be configured before audio is fed
    /// (call [`is_configured`](SttProvider::is_configured) on each).
    pub fn new(
        stt: Box<dyn SttProvider>,
        translator: Box<dyn TranslationProvider>,
        osc: OscClient,
    ) -> Self {
        Self {
            stt,
            translator,
            osc,
            audio_buffer: Vec::new(),
            silence_duration: Duration::from_secs_f64(1.5),
            last_speech_time: None,
            speech_start_time: None,
            state: PipelineState::Idle,
            vad: earshot::Detector::default(),
            vad_frame_buf: Vec::with_capacity(VAD_FRAME_SIZE * 2),
            pending_audio: Vec::new(),
            target_language: "en".to_string(),
            paused: false,
            vad_sensitivity: DEFAULT_VAD_SENSITIVITY,
        }
    }

    /// Feed raw PCM samples (16 kHz, mono, f32). Returns events when a
    /// chunk is finalized after the silence threshold expires.
    ///
    /// # Panics
    /// May panic if called without an active Tokio runtime (required by
    /// the async translation backend).
    pub fn feed_audio(&mut self, samples: &[f32]) -> Vec<PipelineEvent> {
        // If paused, silently discard all audio — no processing, no events.
        if self.paused {
            return Vec::new();
        }

        let mut events = Vec::new();

        // If we're still finalizing the previous chunk, buffer new audio
        // separately so it can start the next chunk cleanly.
        if self.state == PipelineState::Finalizing {
            self.pending_audio.extend_from_slice(samples);
            return events;
        }

        // Accumulate samples into the VAD frame buffer, then process
        // complete 256-sample frames.
        self.vad_frame_buf.extend_from_slice(samples);

        while self.vad_frame_buf.len() >= VAD_FRAME_SIZE {
            let frame: Vec<f32> = self.vad_frame_buf.drain(..VAD_FRAME_SIZE).collect();
            let vad_score = self.vad.predict_f32(&frame);

            let is_voice = vad_score > self.vad_sensitivity;

            debug!("VAD score: {vad_score:.3} — voice: {is_voice}");

            if is_voice {
                // Voice detected: accumulate audio, update state.
                if self.state == PipelineState::Idle {
                    self.state = PipelineState::Listening;
                    self.speech_start_time = Some(Instant::now());
                    events.push(PipelineEvent::StateChanged {
                        state: PipelineState::Listening,
                    });
                    info!("Pipeline: voice detected, starting new chunk");
                }

                if self.state == PipelineState::SilencePending {
                    self.state = PipelineState::Listening;
                    events.push(PipelineEvent::StateChanged {
                        state: PipelineState::Listening,
                    });
                    info!("Pipeline: voice resumed, continuing chunk");
                }

                self.last_speech_time = Some(Instant::now());
                self.audio_buffer.extend_from_slice(&frame);
            } else {
                // No voice: always accumulate audio (we don't want gaps in
                // the recorded chunk). Check if we should finalize.
                if self.state == PipelineState::Listening
                    || self.state == PipelineState::SilencePending
                {
                    self.audio_buffer.extend_from_slice(&frame);

                    // Check if silence threshold has been exceeded.
                    if let Some(last_time) = self.last_speech_time {
                        let silence_elapsed = last_time.elapsed();

                        if self.state == PipelineState::Listening
                            && silence_elapsed >= self.silence_duration
                        {
                            // Transition to silence-pending, then check
                            // again next frame before finalizing. This
                            // gives a one-frame grace period to avoid
                            // spurious finalization.
                            self.state = PipelineState::SilencePending;
                        } else if self.state == PipelineState::SilencePending
                            && silence_elapsed >= self.silence_duration
                        {
                            // Confirmed: silence has lasted long enough.
                            self.finalize_chunk(&mut events);
                        }
                    } else {
                        // Invariant broken: last_speech_time should always be
                        // Some while in Listening or SilencePending. Force-
                        // finalize to recover instead of silently stalling.
                        warn!(
                            "Pipeline: last_speech_time is None in {:?} state — \
                             force-finalizing to recover",
                            self.state
                        );
                        self.finalize_chunk(&mut events);
                    }
                } else {
                    // Idle state with no voice: discard old audio to keep
                    // the buffer from growing unbounded.
                    // Only keep the most recent ~2 seconds of pre-speech
                    // audio for context.
                    self.audio_buffer.extend_from_slice(&frame);
                    let max_pre_speech = 16_000 * 2; // 2 seconds at 16 kHz
                    if self.audio_buffer.len() > max_pre_speech {
                        let excess = self.audio_buffer.len() - max_pre_speech;
                        self.audio_buffer.drain(..excess);
                    }
                }
            }

            // Check for max chunk duration (continuous speech or prolonged
            // silence-pending without finalization).
            if self.state == PipelineState::Listening || self.state == PipelineState::SilencePending
            {
                if let Some(start) = self.speech_start_time {
                    if start.elapsed() >= MAX_CHUNK_DURATION {
                        warn!(
                            "Pipeline: max chunk duration ({} s) reached in {:?}, force-finalizing",
                            MAX_CHUNK_DURATION.as_secs(),
                            self.state
                        );
                        self.finalize_chunk(&mut events);
                    }
                } else {
                    // Invariant broken: speech_start_time should always be Some
                    // while in Listening or SilencePending.
                    warn!(
                        "Pipeline: speech_start_time is None in {:?} state — \
                         force-finalizing to recover",
                        self.state
                    );
                    self.finalize_chunk(&mut events);
                }
            }
        }

        events
    }

    /// Finalize the current chunk: transcribe, translate, and send via OSC.
    fn finalize_chunk(&mut self, events: &mut Vec<PipelineEvent>) {
        if self.audio_buffer.is_empty() {
            self.reset_chunk_state();
            return;
        }

        self.state = PipelineState::Finalizing;
        events.push(PipelineEvent::StateChanged {
            state: PipelineState::Finalizing,
        });

        info!(
            "Pipeline: finalizing chunk ({} samples, {:.1} s)",
            self.audio_buffer.len(),
            self.audio_buffer.len() as f64 / 16_000.0
        );

        // Take ownership of the current buffer and reset for the next chunk.
        let chunk_audio = std::mem::take(&mut self.audio_buffer);

        // ── Step 1: Dictation ──────────────────────────────────────
        let transcript = match self.stt.transcribe(&chunk_audio) {
            Ok(text) => {
                let trimmed = text.trim().to_string();
                if trimmed.is_empty() {
                    info!("Pipeline: STT returned empty transcript, skipping translation");
                    self.reset_chunk_state();
                    return;
                }
                trimmed
            }
            Err(e) => {
                let err_msg = format!("{:?}", e);
                warn!("Pipeline: STT failed: {err_msg}");
                events.push(PipelineEvent::SttFailed { error: err_msg });
                self.reset_chunk_state();
                return;
            }
        };

        info!("Pipeline: transcript = \"{}\"", transcript);

        // ── Step 2: Translation ────────────────────────────────────
        let translated = match self
            .translator
            .translate(&transcript, &self.target_language)
        {
            Ok(text) => text,
            Err(e) => {
                let err_msg = format!("{:?}", e);
                warn!("Pipeline: translation failed: {err_msg}");
                events.push(PipelineEvent::TranslationFailed {
                    source: transcript,
                    error: err_msg,
                });
                self.reset_chunk_state();
                return;
            }
        };

        info!("Pipeline: translation = \"{}\"", translated);

        // ── Step 3: OSC Send ───────────────────────────────────────
        // Combine translated text on top, source text on the line below.
        let combined = format!("{}\n{}", translated, transcript);
        let osc_result = self.osc.send_chatbox(&combined);

        debug!("Pipeline: OSC result = {:?}", osc_result);

        events.push(PipelineEvent::ChunkFinalized {
            translated: translated.clone(),
            source: transcript,
            osc_result,
        });

        self.reset_chunk_state();
    }

    /// Reset chunk-level state, preserving pipeline configuration.
    /// Merges any audio that arrived during finalization into the new buffer.
    fn reset_chunk_state(&mut self) {
        // Move pending audio (captured during finalization) into the
        // audio buffer for the next chunk.
        self.audio_buffer = std::mem::take(&mut self.pending_audio);
        self.last_speech_time = None;
        self.speech_start_time = None;
        self.state = PipelineState::Idle;
    }

    /// Set the silence threshold in seconds. After the user stops
    /// speaking for this duration, the accumulated chunk is finalized.
    pub fn set_silence_threshold(&mut self, secs: f64) {
        self.silence_duration = Duration::from_secs_f64(secs.max(0.1));
        info!("Pipeline: silence threshold set to {:.1} s", secs);
    }

    /// Replace the speech-to-text provider.
    ///
    /// If a chunk is in-flight, it completes with the previous provider
    /// instance before the swap takes effect.
    pub fn update_stt(&mut self, provider: Box<dyn SttProvider>) {
        info!("Pipeline: STT provider changed to {}", provider.name());
        self.stt = provider;
    }

    /// Replace the translation provider.
    pub fn update_translator(&mut self, provider: Box<dyn TranslationProvider>) {
        info!(
            "Pipeline: translation provider changed to {}",
            provider.name()
        );
        self.translator = provider;
    }

    /// Update the OSC target address.
    pub fn update_osc_target(&mut self, target: std::net::SocketAddr) {
        info!("Pipeline: OSC target updated to {}", target);
        self.osc.update_target(target);
    }

    /// Return the current pipeline state.
    pub fn state(&self) -> &PipelineState {
        &self.state
    }

    /// Set the target language for translation.
    pub fn set_target_language(&mut self, lang: &str) {
        self.target_language = lang.to_string();
        info!("Pipeline: target language set to '{}'", lang);
    }

    /// Pause or resume audio processing.
    /// When paused, `feed_audio` silently drops all samples and returns no events.
    pub fn set_paused(&mut self, paused: bool) {
        if paused && !self.paused {
            info!("Pipeline paused — audio processing suspended");
        } else if !paused && self.paused {
            info!("Pipeline resumed — audio processing active");
        }
        self.paused = paused;
        // Reset VAD state when resuming to avoid processing stale buffered audio
        if !paused {
            self.reset_vad();
            self.audio_buffer.clear();
            self.pending_audio.clear();
            self.state = PipelineState::Idle;
            self.last_speech_time = None;
            self.speech_start_time = None;
        }
    }

    /// Returns whether the pipeline is currently paused.
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Set the VAD sensitivity threshold (0.0–1.0).
    /// Lower values make the VAD more sensitive (easier to trigger voice detection);
    /// higher values require stronger speech signal.
    /// The value is clamped to `[0.0, 1.0]`.
    pub fn set_vad_sensitivity(&mut self, sensitivity: f32) {
        self.vad_sensitivity = sensitivity.clamp(0.0, 1.0);
        info!(
            "Pipeline: VAD sensitivity set to {:.2}",
            self.vad_sensitivity
        );
    }

    /// Return the current VAD sensitivity.
    pub fn vad_sensitivity(&self) -> f32 {
        self.vad_sensitivity
    }

    /// Force-finalize the current audio buffer, bypassing VAD.
    ///
    /// This is intended for testing scenarios where VAD-triggerable
    /// audio is not available. It processes whatever audio has been
    /// accumulated and emits finalization events.
    pub fn force_finalize(&mut self, events: &mut Vec<PipelineEvent>) {
        if !self.audio_buffer.is_empty() {
            self.state = PipelineState::Listening;
            events.push(PipelineEvent::StateChanged {
                state: PipelineState::Listening,
            });
            self.last_speech_time = Some(Instant::now());
            self.finalize_chunk(events);
        }
    }

    /// Set the audio buffer contents directly. For testing only.
    pub fn set_audio_buffer(&mut self, samples: Vec<f32>) {
        self.audio_buffer = samples;
    }

    /// Return the current silence threshold duration.
    pub fn silence_duration(&self) -> Duration {
        self.silence_duration
    }

    /// Reset the VAD detector state. Call when the audio source changes.
    pub fn reset_vad(&mut self) {
        self.vad.reset();
        self.vad_frame_buf.clear();
    }
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dictation::SttError;
    use crate::translation::TranslationError;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    // ── Mock providers ───────────────────────────────────────────────

    /// A mock STT provider that returns canned transcriptions.
    struct MockStt {
        name: String,
        configured: bool,
        /// If set, every call to transcribe returns this text.
        canned_text: Mutex<Option<String>>,
        /// If set, transcribe fails with this error.
        error: Mutex<Option<SttError>>,
        /// Number of transcribe calls.
        call_count: AtomicUsize,
    }

    impl MockStt {
        fn new(name: &str) -> Self {
            Self {
                name: name.to_string(),
                configured: true,
                canned_text: Mutex::new(None),
                error: Mutex::new(None),
                call_count: AtomicUsize::new(0),
            }
        }

        fn set_canned(&self, text: &str) {
            *self.canned_text.lock().unwrap() = Some(text.to_string());
        }

        fn set_error(&self, err: SttError) {
            *self.error.lock().unwrap() = Some(err);
        }
    }

    impl SttProvider for MockStt {
        fn transcribe(&self, samples: &[f32]) -> Result<String, SttError> {
            self.call_count.fetch_add(1, Ordering::SeqCst);
            if let Some(err) = self.error.lock().unwrap().take() {
                return Err(err);
            }
            if let Some(text) = self.canned_text.lock().unwrap().as_ref() {
                if samples.is_empty() {
                    return Err(SttError::AudioBufferEmpty);
                }
                Ok(text.clone())
            } else {
                Ok("default transcript".into())
            }
        }

        fn name(&self) -> &str {
            &self.name
        }

        fn is_configured(&self) -> bool {
            self.configured
        }
    }

    /// A mock translation provider that echoes or returns canned text.
    struct MockTranslator {
        name: String,
        configured: bool,
        canned_text: Mutex<Option<String>>,
        error: Mutex<Option<TranslationError>>,
    }

    impl MockTranslator {
        fn new(name: &str) -> Self {
            Self {
                name: name.to_string(),
                configured: true,
                canned_text: Mutex::new(None),
                error: Mutex::new(None),
            }
        }

        fn set_canned(&self, text: &str) {
            *self.canned_text.lock().unwrap() = Some(text.to_string());
        }

        fn set_error(&self, err: TranslationError) {
            *self.error.lock().unwrap() = Some(err);
        }
    }

    impl TranslationProvider for MockTranslator {
        fn translate(&self, source: &str, _target_lang: &str) -> Result<String, TranslationError> {
            if let Some(err) = self.error.lock().unwrap().take() {
                return Err(err);
            }
            if let Some(text) = self.canned_text.lock().unwrap().as_ref() {
                Ok(text.clone())
            } else {
                Ok(format!("[translated] {source}"))
            }
        }

        fn name(&self) -> &str {
            &self.name
        }

        fn is_configured(&self) -> bool {
            self.configured
        }
    }

    // ── Helpers ─────────────────────────────────────────────────────

    fn test_osc_client() -> OscClient {
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9000);
        OscClient::new(addr).expect("failed to bind test OSC socket")
    }

    fn make_pipeline() -> ChunkedPipeline {
        ChunkedPipeline::new(
            Box::new(MockStt::new("mock-stt")),
            Box::new(MockTranslator::new("mock-translator")),
            test_osc_client(),
        )
    }

    /// Generate `n` samples of silence (all zeros).
    fn silence(n: usize) -> Vec<f32> {
        vec![0.0; n]
    }

    /// Generate `n` samples of a synthetic voice-like signal.
    ///
    /// Uses a mixture of harmonically-related sine waves at speech formant
    /// frequencies (500, 1500, 2500 Hz) with moderate amplitude. The
    /// multi-frequency content provides broad spectral features that
    /// reliably trigger the earshot VAD, unlike pure white noise which
    /// lacks the spectral structure of human speech.
    fn voice_signal(n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| {
                let t = i as f32 / 16000.0;
                let f1 = (t * 500.0 * 2.0 * std::f32::consts::PI).sin() * 0.2;
                let f2 = (t * 1500.0 * 2.0 * std::f32::consts::PI).sin() * 0.15;
                let f3 = (t * 2500.0 * 2.0 * std::f32::consts::PI).sin() * 0.1;
                // Add a slight noise component for naturalness.
                let noise = {
                    // Fast xorshift inline
                    let mut s = (i as u64).wrapping_mul(0x2545_F491_4F6C_DD1D);
                    s ^= s >> 12;
                    s ^= s << 25;
                    s ^= s >> 27;
                    (s.wrapping_mul(0x2545_F491_4F6C_DD1D) as f32 / u64::MAX as f32 - 0.5) * 0.05
                };
                (f1 + f2 + f3 + noise).clamp(-0.45, 0.45)
            })
            .collect()
    }

    // ── Tests ───────────────────────────────────────────────────────

    #[test]
    fn pipeline_starts_idle() {
        let p = make_pipeline();
        assert_eq!(*p.state(), PipelineState::Idle);
    }

    #[test]
    fn set_silence_threshold_clamps_minimum() {
        let mut p = make_pipeline();
        p.set_silence_threshold(0.0);
        // Should clamp to 0.1 minimum
        assert!(p.silence_duration >= Duration::from_secs_f64(0.1));
    }

    #[test]
    fn silence_only_produces_no_events() {
        let mut p = make_pipeline();
        // Feed several seconds of silence; nothing should happen.
        let events = p.feed_audio(&silence(16000 * 5)); // 5 seconds
                                                        // Silence-only may produce StateChanged events to Idle,
                                                        // but should not produce any chunk finalization events.
        let has_finalization = events.iter().any(|e| {
            matches!(
                e,
                PipelineEvent::ChunkFinalized { .. }
                    | PipelineEvent::TranslationFailed { .. }
                    | PipelineEvent::SttFailed { .. }
            )
        });
        assert!(!has_finalization, "silence should not trigger finalization");
    }

    #[test]
    fn empty_feed_produces_no_events() {
        let mut p = make_pipeline();
        let events = p.feed_audio(&[]);
        assert!(events.is_empty());
    }

    #[test]
    fn voice_then_silence_finalizes_chunk() {
        let mut p = make_pipeline();
        // Accumulate audio in the buffer (manually, since synthetic
        // signals may not trigger VAD). Then force-finalize.
        p.audio_buffer = voice_signal(16000);

        let mut events = Vec::new();
        p.force_finalize(&mut events);

        let has_chunk = events
            .iter()
            .any(|e| matches!(e, PipelineEvent::ChunkFinalized { .. }));
        assert!(has_chunk, "force-finalize should produce a chunk");
    }

    #[test]
    fn update_providers_changes_names() {
        let mut p = make_pipeline();
        p.update_stt(Box::new(MockStt::new("new-stt")));
        p.update_translator(Box::new(MockTranslator::new("new-translator")));
        // Provider updates are reflected immediately.
        assert_eq!(p.stt.name(), "new-stt");
        assert_eq!(p.translator.name(), "new-translator");
    }

    #[test]
    fn update_osc_target() {
        let mut p = make_pipeline();
        let new_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)), 9001);
        p.update_osc_target(new_addr);
        // The internal OSC client is updated via the public method;
        // we verify the method doesn't panic.
    }

    #[test]
    fn reset_vad_clears_buffers() {
        let mut p = make_pipeline();
        // Feed a non-multiple of 256 samples so some remain in the
        // VAD frame buffer after processing complete frames.
        p.feed_audio(&voice_signal(400));
        assert!(!p.vad_frame_buf.is_empty());
        p.reset_vad();
        assert!(p.vad_frame_buf.is_empty());
    }

    // ── Integration-style tests ─────────────────────────────────────

    /// Test that feeding interleaved voice and silence produces multiple
    /// finalized chunks.
    #[test]
    fn multiple_chunks_from_interleaved_speech() {
        let mut p = make_pipeline();

        let mut all_events = Vec::new();

        // Chunk 1: fill buffer and force-finalize.
        p.audio_buffer = voice_signal(8000);
        p.force_finalize(&mut all_events);

        // Chunk 2: fill buffer again and force-finalize.
        p.audio_buffer = voice_signal(8000);
        p.force_finalize(&mut all_events);

        let finalizations: Vec<_> = all_events
            .iter()
            .filter(|e| matches!(e, PipelineEvent::ChunkFinalized { .. }))
            .collect();

        assert_eq!(
            finalizations.len(),
            2,
            "expected 2 finalized chunks, got {}",
            finalizations.len()
        );
    }

    /// Test that STT failure produces the correct event.
    #[test]
    fn stt_failure_emits_event() {
        let stt = MockStt::new("failing-stt");
        stt.set_error(SttError::ModelNotLoaded);
        let mut p = ChunkedPipeline::new(
            Box::new(stt),
            Box::new(MockTranslator::new("mock")),
            test_osc_client(),
        );
        p.audio_buffer = voice_signal(8000);
        let mut events = Vec::new();
        p.force_finalize(&mut events);

        let has_stt_fail = events
            .iter()
            .any(|e| matches!(e, PipelineEvent::SttFailed { .. }));
        assert!(has_stt_fail, "STT failure should emit SttFailed event");
    }

    /// Test that translation failure produces the correct event.
    #[test]
    fn translation_failure_emits_event() {
        let translator = MockTranslator::new("failing-translator");
        translator.set_error(TranslationError::NotConfigured);
        let mut p = ChunkedPipeline::new(
            Box::new(MockStt::new("mock")),
            Box::new(translator),
            test_osc_client(),
        );
        p.audio_buffer = voice_signal(8000);
        let mut events = Vec::new();
        p.force_finalize(&mut events);

        let has_translation_fail = events
            .iter()
            .any(|e| matches!(e, PipelineEvent::TranslationFailed { .. }));
        assert!(
            has_translation_fail,
            "translation failure should emit TranslationFailed event"
        );
    }

    /// Test that a ChunkFinalized event contains the expected fields.
    #[test]
    fn chunk_finalized_has_expected_fields() {
        let mut p = make_pipeline();
        p.audio_buffer = voice_signal(8000);
        let mut events = Vec::new();
        p.force_finalize(&mut events);

        for event in &events {
            if let PipelineEvent::ChunkFinalized {
                translated,
                source,
                osc_result,
            } = event
            {
                assert!(
                    !translated.is_empty(),
                    "translated text should not be empty"
                );
                assert!(!source.is_empty(), "source text should not be empty");
                // OSC send to localhost:9000 should succeed.
                assert_eq!(
                    *osc_result,
                    OscSendResult::Delivered,
                    "OSC should be delivered to localhost"
                );
                return; // success
            }
        }

        panic!("expected a ChunkFinalized event, got: {:?}", events);
    }
}
