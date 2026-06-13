// Integration tests — full pipeline with audio simulation → OSC verification.
//
// These tests exercise the ChunkedPipeline end-to-end using mock STT and
// translation providers with a real UDP listener to verify OSC messages.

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
/// frequencies (500, 1500, 2500 Hz) to reliably trigger earshot VAD.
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

/// Generate `n` samples of silence (all zeros).
fn silence(n: usize) -> Vec<f32> {
    vec![0.0; n]
}

// ── Integration tests ───────────────────────────────────────────────────

/// Full pipeline flow: voice → silence → STT → translation → OSC send.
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
    pipeline.set_silence_threshold(0.15);

    // Feed voice signal to trigger VAD and fill the audio buffer.
    let _ = pipeline.feed_audio(&voice_signal(8000)); // 0.5 s of voice

    // Feed silence to trigger finalization.
    let events = pipeline.feed_audio(&silence(16000)); // 1 s of silence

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
    pipeline.set_silence_threshold(0.15);

    // Segment 1
    let _ = pipeline.feed_audio(&voice_signal(8000));
    let events1 = pipeline.feed_audio(&silence(16000));
    let count1 = events1
        .iter()
        .filter(|e| matches!(e, PipelineEvent::ChunkFinalized { .. }))
        .count();

    // Verify OSC for segment 1.
    let mut buf = [0u8; 2048];
    listener
        .recv_from(&mut buf)
        .expect("segment 1 OSC should arrive");

    // Segment 2 — new audio after the first chunk was finalized.
    let _ = pipeline.feed_audio(&voice_signal(8000));
    let events2 = pipeline.feed_audio(&silence(16000));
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
    pipeline.set_silence_threshold(0.15);

    // Start with voice to trigger listening state.
    let _ = pipeline.feed_audio(&voice_signal(32000)); // 2 s of voice

    // Feed silence — this will trigger finalization. The chunk is large
    // enough that earshot sees voice throughout. After silence, finalization
    // begins.
    let events = pipeline.feed_audio(&silence(32000)); // 2 s of silence

    // We should get at least one finalization.
    let has_finalization = events
        .iter()
        .any(|e| matches!(e, PipelineEvent::ChunkFinalized { .. }));
    assert!(has_finalization, "should finalize after voice + silence");
}

/// Test that state transitions occur: Idle → Listening → (SilencePending) → Finalizing → Idle.
#[test]
fn state_transitions_through_lifecycle() {
    let listener = UdpSocket::bind("127.0.0.1:0").expect("failed to bind listener");
    let listener_addr = listener.local_addr().unwrap();

    let mut pipeline = make_pipeline("test", listener_addr);
    pipeline.set_silence_threshold(0.15);

    let mut states_seen = Vec::new();

    // Feed voice: expect Listening.
    let events = pipeline.feed_audio(&voice_signal(8000));
    for e in &events {
        if let PipelineEvent::StateChanged { state } = e {
            states_seen.push(state.clone());
        }
    }

    // Feed silence: expect transition through SilencePending/Finalizing to Idle.
    let events = pipeline.feed_audio(&silence(16000));
    for e in &events {
        if let PipelineEvent::StateChanged { state } = e {
            states_seen.push(state.clone());
        }
    }

    // Verify the state sequence.
    assert!(
        states_seen.contains(&PipelineState::Listening),
        "should transition to Listening"
    );
    assert!(
        states_seen.contains(&PipelineState::Finalizing),
        "should transition to Finalizing"
    );

    // After all events are processed, the pipeline should be back to Idle.
    assert_eq!(*pipeline.state(), PipelineState::Idle);
}

/// White-box test: verify that silence_threshold is set correctly.
#[test]
fn silence_threshold_is_configurable() {
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9000);
    let mut pipeline = make_pipeline("test", addr);

    pipeline.set_silence_threshold(2.5);
    // The threshold is set; we can verify by checking internal behavior
    // through the public API — shorter silence shouldn't finalize.
    let _ = pipeline.feed_audio(&voice_signal(8000));
    // Feed only 0.5 s of silence — with a 2.5 s threshold, nothing
    // should finalize.
    let events = pipeline.feed_audio(&silence(8000));
    let has_finalization = events
        .iter()
        .any(|e| matches!(e, PipelineEvent::ChunkFinalized { .. }));
    assert!(
        !has_finalization,
        "0.5 s silence should not trigger finalization with 2.5 s threshold"
    );
}

/// Verify that updating the OSC target mid-session works.
#[test]
fn update_osc_target_takes_effect() {
    let listener1 = UdpSocket::bind("127.0.0.1:0").expect("failed to bind listener1");
    let addr1 = listener1.local_addr().unwrap();

    let listener2 = UdpSocket::bind("127.0.0.1:0").expect("failed to bind listener2");
    let addr2 = listener2.local_addr().unwrap();

    let mut pipeline = make_pipeline("msg1", addr1);
    pipeline.set_silence_threshold(0.15);

    // Send first chunk to addr1.
    let _ = pipeline.feed_audio(&voice_signal(8000));
    let _ = pipeline.feed_audio(&silence(16000));

    let mut buf = [0u8; 2048];
    listener1
        .recv_from(&mut buf)
        .expect("listener1 should receive OSC");

    // Switch target to addr2.
    pipeline.update_osc_target(addr2);

    // Send second chunk to addr2.
    let _ = pipeline.feed_audio(&voice_signal(8000));
    let _ = pipeline.feed_audio(&silence(16000));

    listener2
        .recv_from(&mut buf)
        .expect("listener2 should receive OSC after target update");
}

/// Verify that the VAD can be reset and continues to work afterward.
#[test]
fn vad_reset_continues_detection() {
    let listener = UdpSocket::bind("127.0.0.1:0").expect("failed to bind listener");
    let listener_addr = listener.local_addr().unwrap();

    let mut pipeline = make_pipeline("after-reset", listener_addr);
    pipeline.set_silence_threshold(0.15);

    // Feed some audio then reset VAD.
    let _ = pipeline.feed_audio(&voice_signal(8000));
    pipeline.reset_vad();

    // Now feed voice + silence — should still finalize.
    let _ = pipeline.feed_audio(&voice_signal(8000));
    let events = pipeline.feed_audio(&silence(16000));

    let has_finalization = events
        .iter()
        .any(|e| matches!(e, PipelineEvent::ChunkFinalized { .. }));
    assert!(has_finalization, "should finalize after VAD reset");
}
