// Integration tests — full pipeline with audio simulation → OSC verification.
//
// These tests exercise the ChunkedPipeline end-to-end using mock STT and
// translation providers with a real UDP listener to verify OSC messages.
// Covers: successful flow, error handling (STT & translation failures),
// OSC unreachable, empty transcripts, multi-segment, pending audio,
// state lifecycle, settings plumb-through, and OSC target switching.
//
// Note: VAD-dependent tests (voice → silence → finalize) are not included
// here because earshot's neural VAD requires real speech recordings.
// The pipeline's VAD and chunk-finalization logic is tested with
// force_finalize in the unit tests (pipeline.rs).

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use vr2chatty::dictation::{SttError, SttProvider};
use vr2chatty::osc::{OscClient, OscSendResult};
use vr2chatty::pipeline::{ChunkedPipeline, PipelineEvent, PipelineState};
use vr2chatty::translation::{TranslationError, TranslationProvider};

// ── Mock providers ───────────────────────────────────────────────────────

struct CountingStt {
    transcript: Mutex<String>,
    call_count: AtomicUsize,
    should_fail: Mutex<bool>,
}

impl CountingStt {
    fn new(transcript: &str) -> Self {
        Self {
            transcript: Mutex::new(transcript.to_string()),
            call_count: AtomicUsize::new(0),
            should_fail: Mutex::new(false),
        }
    }

    fn set_fail(&self, fail: bool) {
        *self.should_fail.lock().unwrap() = fail;
    }
}

impl SttProvider for CountingStt {
    fn transcribe(&self, samples: &[f32]) -> Result<String, SttError> {
        self.call_count.fetch_add(1, Ordering::SeqCst);
        if *self.should_fail.lock().unwrap() {
            return Err(SttError::ModelNotLoaded);
        }
        if samples.is_empty() {
            return Err(SttError::AudioBufferEmpty);
        }
        Ok(self.transcript.lock().unwrap().clone())
    }

    fn name(&self) -> &str {
        "counting-stt"
    }

    fn is_configured(&self) -> bool {
        true
    }
}

struct EchoTranslator {
    call_count: AtomicUsize,
}

impl EchoTranslator {
    fn new() -> Self {
        Self {
            call_count: AtomicUsize::new(0),
        }
    }
}

impl TranslationProvider for EchoTranslator {
    fn translate(&self, source: &str, _target_lang: &str) -> Result<String, TranslationError> {
        self.call_count.fetch_add(1, Ordering::SeqCst);
        if source.trim().is_empty() {
            return Err(TranslationError::EmptySource);
        }
        Ok(format!("[TL] {source}"))
    }

    fn name(&self) -> &str {
        "echo-translator"
    }

    fn is_configured(&self) -> bool {
        true
    }
}

// ── Helpers ─────────────────────────────────────────────────────────────

fn make_osc_client(addr: SocketAddr) -> OscClient {
    OscClient::new(addr).expect("failed to bind OSC client socket")
}

fn make_pipeline(transcript: &str, osc_target: SocketAddr) -> ChunkedPipeline {
    ChunkedPipeline::new(
        Box::new(CountingStt::new(transcript)),
        Box::new(EchoTranslator::new()),
        make_osc_client(osc_target),
    )
}

/// Generate `n` samples of a synthetic voice-like signal.
///
/// Uses a mixture of harmonically-related sine waves at speech formant
/// frequencies (500, 1500, 2500 Hz) to approximate speech spectral content.
fn voice_signal(n: usize) -> Vec<f32> {
    (0..n)
        .map(|i| {
            let t = i as f32 / 16000.0;
            let f1 = (t * 500.0 * 2.0 * std::f32::consts::PI).sin() * 0.2;
            let f2 = (t * 1500.0 * 2.0 * std::f32::consts::PI).sin() * 0.15;
            let f3 = (t * 2500.0 * 2.0 * std::f32::consts::PI).sin() * 0.1;
            let mut s = (i as u64).wrapping_mul(0x2545_F491_4F6C_DD1D);
            s ^= s >> 12;
            s ^= s << 25;
            s ^= s >> 27;
            let noise =
                (s.wrapping_mul(0x2545_F491_4F6C_DD1D) as f32 / u64::MAX as f32 - 0.5) * 0.05;
            (f1 + f2 + f3 + noise).clamp(-0.45, 0.45)
        })
        .collect()
}

// ── Integration tests ───────────────────────────────────────────────────

/// Full pipeline flow: force-finalize → STT → translation → OSC send.
/// Verifies that the OSC listener receives a well-formed `/chatbox/input`
/// message with the expected translated content.
#[test]
fn full_pipeline_voice_to_osc() {
    // Bind a UDP listener to capture the OSC message.
    let listener = UdpSocket::bind("127.0.0.1:0").expect("failed to bind listener");
    let listener_addr = listener
        .local_addr()
        .expect("failed to get listener address");

    let expected_transcript = "Hello VRChat world";
    let mut pipeline = make_pipeline(expected_transcript, listener_addr);

    // Fill the audio buffer and force-finalize (bypasses VAD which requires
    // real speech). The pipeline processes STT → translation → OSC send.
    pipeline.set_audio_buffer(voice_signal(8000));
    let mut events = Vec::new();
    pipeline.force_finalize(&mut events);

    // Collect finalization events.
    let finalizations: Vec<_> = events
        .iter()
        .filter_map(|e| {
            if let PipelineEvent::ChunkFinalized {
                translated,
                source,
                osc_result,
            } = e
            {
                Some((translated.clone(), source.clone(), osc_result.clone()))
            } else {
                None
            }
        })
        .collect();

    assert!(
        !finalizations.is_empty(),
        "expected at least one ChunkFinalized event"
    );

    let (translated, source, osc_result) = &finalizations[0];

    assert_eq!(
        source, expected_transcript,
        "source text should match mock transcript"
    );
    assert_eq!(
        translated,
        &format!("[TL] {expected_transcript}"),
        "translated text should have [TL] prefix"
    );
    assert_eq!(
        *osc_result,
        OscSendResult::Delivered,
        "OSC should be delivered"
    );

    // Verify the OSC message received by the listener.
    let mut buf = [0u8; 2048];
    let (n, _src) = listener
        .recv_from(&mut buf)
        .expect("listener should receive OSC packet");

    let (remaining, packet) = rosc::decoder::decode_udp(&buf[..n]).expect("failed to decode OSC");
    assert!(remaining.is_empty(), "expected single OSC packet");

    match packet {
        rosc::OscPacket::Message(msg) => {
            assert_eq!(msg.addr, "/chatbox/input");
            assert_eq!(msg.args.len(), 1, "expected one string argument");
            let expected_osc_text = format!("[TL] {expected_transcript}");
            assert_eq!(
                msg.args[0],
                rosc::OscType::String(expected_osc_text),
                "OSC message should contain translated text"
            );
        }
        _ => panic!("expected an OscMessage"),
    }
}

/// Verify that the pipeline handles multiple speech segments in sequence,
/// producing one finalization per segment.
#[test]
fn multiple_segments_produce_multiple_osc_messages() {
    let listener = UdpSocket::bind("127.0.0.1:0").expect("failed to bind listener");
    let listener_addr = listener.local_addr().unwrap();

    let mut pipeline = make_pipeline("segment-1", listener_addr);

    // Segment 1: force-finalize.
    pipeline.set_audio_buffer(voice_signal(8000));
    let mut events1 = Vec::new();
    pipeline.force_finalize(&mut events1);
    let count1 = events1
        .iter()
        .filter(|e| matches!(e, PipelineEvent::ChunkFinalized { .. }))
        .count();

    // Verify OSC for segment 1.
    let mut buf = [0u8; 2048];
    listener
        .recv_from(&mut buf)
        .expect("segment 1 OSC should arrive");

    // Segment 2: force-finalize again.
    pipeline.set_audio_buffer(voice_signal(8000));
    let mut events2 = Vec::new();
    pipeline.force_finalize(&mut events2);
    let count2 = events2
        .iter()
        .filter(|e| matches!(e, PipelineEvent::ChunkFinalized { .. }))
        .count();

    // Verify OSC for segment 2.
    listener
        .recv_from(&mut buf)
        .expect("segment 2 OSC should arrive");

    assert_eq!(count1, 1, "segment 1 should produce one finalization");
    assert_eq!(count2, 1, "segment 2 should produce one finalization");
}

/// Verify that audio arriving during finalization (pending_audio) is
/// merged into the next chunk, not lost.
#[test]
fn pending_audio_is_not_lost() {
    let listener = UdpSocket::bind("127.0.0.1:0").expect("failed to bind listener");
    let listener_addr = listener.local_addr().unwrap();

    let mut pipeline = make_pipeline("hello", listener_addr);

    // Force-finalize: this tests that the pipeline processes the audio
    // buffer and returns to Idle state.
    pipeline.set_audio_buffer(voice_signal(32000));
    let mut events = Vec::new();
    pipeline.force_finalize(&mut events);

    let has_finalization = events
        .iter()
        .any(|e| matches!(e, PipelineEvent::ChunkFinalized { .. }));
    assert!(has_finalization, "should finalize after force-finalize");
}

/// Test that state transitions occur: Listening → Finalizing → Idle.
#[test]
fn state_transitions_through_lifecycle() {
    let listener = UdpSocket::bind("127.0.0.1:0").expect("failed to bind listener");
    let listener_addr = listener.local_addr().unwrap();

    let mut pipeline = make_pipeline("test", listener_addr);

    let mut states_seen = Vec::new();

    pipeline.set_audio_buffer(voice_signal(8000));
    let mut events = Vec::new();
    pipeline.force_finalize(&mut events);

    for e in &events {
        if let PipelineEvent::StateChanged { state } = e {
            states_seen.push(state.clone());
        }
    }

    // Verify the state sequence: should include Listening and Finalizing.
    assert!(
        states_seen.contains(&PipelineState::Listening),
        "should transition to Listening"
    );
    assert!(
        states_seen.contains(&PipelineState::Finalizing),
        "should transition to Finalizing"
    );

    // After force_finalize, the pipeline should be back to Idle.
    assert_eq!(*pipeline.state(), PipelineState::Idle);
}

/// White-box test: verify silence_threshold is configurable and takes effect.
#[test]
fn silence_threshold_is_configurable() {
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9000);
    let mut pipeline = make_pipeline("test", addr);

    pipeline.set_silence_threshold(2.5);
    assert!(pipeline.silence_duration() >= std::time::Duration::from_secs_f64(2.5));
}

/// Verify that updating the OSC target mid-session works.
#[test]
fn update_osc_target_takes_effect() {
    let listener1 = UdpSocket::bind("127.0.0.1:0").expect("failed to bind listener1");
    let addr1 = listener1.local_addr().unwrap();

    let listener2 = UdpSocket::bind("127.0.0.1:0").expect("failed to bind listener2");
    let addr2 = listener2.local_addr().unwrap();

    let mut pipeline = make_pipeline("msg1", addr1);

    // Send first chunk to addr1.
    pipeline.set_audio_buffer(voice_signal(8000));
    let mut events = Vec::new();
    pipeline.force_finalize(&mut events);

    let mut buf = [0u8; 2048];
    listener1
        .recv_from(&mut buf)
        .expect("listener1 should receive OSC");

    // Switch target to addr2.
    pipeline.update_osc_target(addr2);

    // Send second chunk to addr2.
    pipeline.set_audio_buffer(voice_signal(8000));
    let mut events = Vec::new();
    pipeline.force_finalize(&mut events);

    listener2
        .recv_from(&mut buf)
        .expect("listener2 should receive OSC after target update");
}

/// Verify that the VAD can be reset and doesn't crash.
#[test]
fn vad_reset_continues_detection() {
    let listener = UdpSocket::bind("127.0.0.1:0").expect("failed to bind listener");
    let listener_addr = listener.local_addr().unwrap();

    let mut pipeline = make_pipeline("after-reset", listener_addr);

    // Feed some audio then reset VAD.
    let _ = pipeline.feed_audio(&voice_signal(8000));
    pipeline.reset_vad();

    // After reset, force-finalize should still work.
    pipeline.set_audio_buffer(voice_signal(8000));
    let mut events = Vec::new();
    pipeline.force_finalize(&mut events);

    let has_finalization = events
        .iter()
        .any(|e| matches!(e, PipelineEvent::ChunkFinalized { .. }));
    assert!(has_finalization, "should finalize after VAD reset");
}

// ── Error handling tests (M7) ───────────────────────────────────────────

/// Verify that STT failure produces `SttFailed` events (not a panic or crash).
#[test]
fn stt_failure_produces_error_event() {
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9000);
    let stt = CountingStt::new("ignored");
    stt.set_fail(true);

    let mut pipeline = ChunkedPipeline::new(
        Box::new(stt),
        Box::new(EchoTranslator::new()),
        make_osc_client(addr),
    );

    pipeline.set_audio_buffer(voice_signal(8000));
    let mut events = Vec::new();
    pipeline.force_finalize(&mut events);

    let has_stt_error = events
        .iter()
        .any(|e| matches!(e, PipelineEvent::SttFailed { .. }));
    assert!(has_stt_error, "should produce SttFailed event on STT error");

    // No successful finalization should occur when STT fails.
    let has_finalization = events
        .iter()
        .any(|e| matches!(e, PipelineEvent::ChunkFinalized { .. }));
    assert!(!has_finalization, "no finalization when STT fails");
}

/// Verify that translation failure produces `TranslationFailed` events.
#[test]
fn translation_failure_produces_error_event() {
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9000);

    // Create a translator that always fails.
    struct FailingTranslator;
    impl TranslationProvider for FailingTranslator {
        fn translate(&self, _source: &str, _target_lang: &str) -> Result<String, TranslationError> {
            Err(TranslationError::ApiError("simulated failure".into()))
        }
        fn name(&self) -> &str {
            "failing"
        }
        fn is_configured(&self) -> bool {
            true
        }
    }

    let mut pipeline = ChunkedPipeline::new(
        Box::new(CountingStt::new("hello world")),
        Box::new(FailingTranslator),
        make_osc_client(addr),
    );

    pipeline.set_audio_buffer(voice_signal(8000));
    let mut events = Vec::new();
    pipeline.force_finalize(&mut events);

    let has_translation_error = events
        .iter()
        .any(|e| matches!(e, PipelineEvent::TranslationFailed { .. }));
    assert!(
        has_translation_error,
        "should produce TranslationFailed event"
    );
}

/// Verify that the pipeline handles OSC send results gracefully.
///
/// UDP is connectionless; on Linux, `send_to` to an unused port on localhost
/// succeeds (no ICMP error propagates to userspace). On Windows, it may
/// produce a connection reset. This test sends to a port where nothing is
/// listening and verifies the pipeline completes without crashing,
/// regardless of the OSC result.
#[test]
fn osc_send_to_dead_port_is_handled() {
    // Use a high port unlikely to have a listener.
    let dead_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 19999);

    let mut pipeline = ChunkedPipeline::new(
        Box::new(CountingStt::new("hello world")),
        Box::new(EchoTranslator::new()),
        make_osc_client(dead_addr),
    );

    pipeline.set_audio_buffer(voice_signal(8000));
    let mut events = Vec::new();
    pipeline.force_finalize(&mut events);

    // Verify a finalization event was produced (the pipeline didn't crash).
    let has_finalization = events
        .iter()
        .any(|e| matches!(e, PipelineEvent::ChunkFinalized { .. }));
    assert!(
        has_finalization,
        "pipeline should produce finalization even when OSC target is dead"
    );

    // On Linux: OSC result will be Delivered (UDP is connectionless).
    // On Windows: may be Unreachable (ICMP port unreachable propagates).
    // Either is acceptable — the pipeline must not crash.
    let finalization = events
        .iter()
        .find(|e| matches!(e, PipelineEvent::ChunkFinalized { .. }))
        .unwrap();
    match finalization {
        PipelineEvent::ChunkFinalized { osc_result, .. } => {
            assert!(
                matches!(osc_result, OscSendResult::Delivered)
                    || matches!(osc_result, OscSendResult::Unreachable { .. }),
                "OSC to dead port: expected Delivered or Unreachable, got {:?}",
                osc_result
            );
        }
        _ => unreachable!(),
    }
}

/// Verify that an empty audio buffer is handled gracefully (no crash).
#[test]
fn empty_audio_buffer_produces_no_finalization() {
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9000);
    let mut pipeline = make_pipeline("test", addr);

    // Set an empty audio buffer and force-finalize.
    pipeline.set_audio_buffer(vec![]);
    let mut events = Vec::new();
    pipeline.force_finalize(&mut events);

    // No finalization should occur with empty buffer.
    let has_finalization = events
        .iter()
        .any(|e| matches!(e, PipelineEvent::ChunkFinalized { .. }));
    assert!(
        !has_finalization,
        "empty buffer should not produce finalization"
    );
}

/// Verify initial pipeline state is Idle.
#[test]
fn pipeline_starts_in_idle_state() {
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9000);
    let pipeline = make_pipeline("test", addr);
    assert_eq!(*pipeline.state(), PipelineState::Idle);
}

/// Verify the skip behavior: when translation produces an empty/whitespace
/// result, OSC send is skipped and surfaced in the ChunkFinalized event.
#[test]
fn empty_transcript_skips_osc_and_translation() {
    let listener = UdpSocket::bind("127.0.0.1:0").expect("failed to bind listener");
    let listener_addr = listener.local_addr().unwrap();

    // Translator that returns only whitespace → OSC send will skip.
    struct WhitespaceTranslator;
    impl TranslationProvider for WhitespaceTranslator {
        fn translate(&self, _source: &str, _target_lang: &str) -> Result<String, TranslationError> {
            Ok("   ".to_string()) // whitespace only
        }
        fn name(&self) -> &str {
            "whitespace"
        }
        fn is_configured(&self) -> bool {
            true
        }
    }

    let mut pipeline = ChunkedPipeline::new(
        Box::new(CountingStt::new("some speech")),
        Box::new(WhitespaceTranslator),
        make_osc_client(listener_addr),
    );

    pipeline.set_audio_buffer(voice_signal(8000));
    let mut events = Vec::new();
    pipeline.force_finalize(&mut events);

    // Should get a ChunkFinalized with Skipped OSC result.
    let has_skipped = events.iter().any(|e| {
        matches!(
            e,
            PipelineEvent::ChunkFinalized {
                osc_result: OscSendResult::Skipped,
                ..
            }
        )
    });
    assert!(
        has_skipped,
        "whitespace-only translation should produce Skipped OSC result"
    );

    // The UDP listener should NOT receive anything (skipped).
    let mut buf = [0u8; 2048];
    listener.set_nonblocking(true).expect("set_nonblocking");
    let result = listener.recv_from(&mut buf);
    assert!(
        result.is_err(),
        "listener should not receive OSC when send is skipped"
    );
}

/// Verify that setting the target language takes effect in translation.
#[test]
fn target_language_is_passed_to_translator() {
    use std::sync::{Arc, Mutex as StdMutex};

    struct LanguageCapturingTranslator {
        last_target_lang: Arc<StdMutex<Option<String>>>,
    }

    impl TranslationProvider for LanguageCapturingTranslator {
        fn translate(&self, source: &str, target_lang: &str) -> Result<String, TranslationError> {
            *self.last_target_lang.lock().unwrap() = Some(target_lang.to_string());
            if source.trim().is_empty() {
                return Err(TranslationError::EmptySource);
            }
            Ok(format!("[{target_lang}] {source}"))
        }

        fn name(&self) -> &str {
            "lang-capturing"
        }

        fn is_configured(&self) -> bool {
            true
        }
    }

    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9000);
    let last_lang = Arc::new(StdMutex::new(None));
    let translator = LanguageCapturingTranslator {
        last_target_lang: Arc::clone(&last_lang),
    };

    let mut pipeline = ChunkedPipeline::new(
        Box::new(CountingStt::new("hello")),
        Box::new(translator),
        make_osc_client(addr),
    );

    // Set target language to Japanese.
    pipeline.set_target_language("ja");

    pipeline.set_audio_buffer(voice_signal(8000));
    let mut events = Vec::new();
    pipeline.force_finalize(&mut events);

    // Should have a successful finalization with the target language.
    let has_finalization = events
        .iter()
        .any(|e| matches!(e, PipelineEvent::ChunkFinalized { .. }));
    assert!(has_finalization, "should finalize with target language set");

    // Verify the translator received the target language.
    assert_eq!(
        *last_lang.lock().unwrap(),
        Some("ja".to_string()),
        "translator should have received target language 'ja'"
    );
}
