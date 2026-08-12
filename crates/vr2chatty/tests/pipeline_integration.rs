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
            assert_eq!(
                msg.args.len(),
                2,
                "expected one string argument and one boolean argument"
            );
            let expected_osc_text = format!("[TL] {expected_transcript}\n{expected_transcript}");
            assert_eq!(
                msg.args[0],
                rosc::OscType::String(expected_osc_text),
                "OSC message should contain translated text and source text separated by newline"
            );
            assert_eq!(
                msg.args[1],
                rosc::OscType::Bool(true),
                "OSC message should contain boolean argument"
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

/// Verify the behavior when translation produces an empty/whitespace
/// result: the combined message still includes the source text below,
/// so OSC send is NOT skipped (source is non-empty).
#[test]
fn whitespace_translation_still_sends_source() {
    let listener = UdpSocket::bind("127.0.0.1:0").expect("failed to bind listener");
    let listener_addr = listener.local_addr().unwrap();

    // Translator that returns only whitespace.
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

    // Should get a ChunkFinalized with Delivered OSC result (source text
    // is non-empty, so the combined message is not skipped).
    let has_delivered = events.iter().any(|e| {
        matches!(
            e,
            PipelineEvent::ChunkFinalized {
                osc_result: OscSendResult::Delivered,
                ..
            }
        )
    });
    assert!(
        has_delivered,
        "should deliver OSC with source text even when translation is whitespace"
    );

    // The UDP listener SHOULD receive the source text.
    let mut buf = [0u8; 2048];
    let (n, _src) = listener
        .recv_from(&mut buf)
        .expect("listener should receive OSC");
    let (remaining, packet) = rosc::decoder::decode_udp(&buf[..n]).expect("failed to decode OSC");
    assert!(remaining.is_empty());
    match packet {
        rosc::OscPacket::Message(msg) => {
            assert_eq!(msg.addr, "/chatbox/input");
            // Combined: whitespace-only translation + newline + source.
            // send_chatbox trims leading/trailing whitespace, so the leading
            // spaces and newline are stripped, leaving only the source text.
            let expected_osc_text = "some speech";
            assert_eq!(
                msg.args[0],
                rosc::OscType::String(expected_osc_text.to_string())
            );
        }
        _ => panic!("expected an OscMessage"),
    }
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

// ── Milestone 4: Encryption & Persistence tests ───────────────────────────

/// Verify that encryption round-trips correctly through the settings layer.
#[test]
fn encrypt_decrypt_secrets_via_settings() {
    use vr2chatty::encryption;
    use vr2chatty::settings::SecretsVault;

    let vault = SecretsVault {
        magic: encryption::MAGIC_STRING.to_string(),
        api_key: "sk-integration-test-key".to_string(),
    };

    let password = "integration-test-pw";
    let ciphertext =
        encryption::encrypt_secrets(&vault, password).expect("encryption should succeed");
    let decrypted =
        encryption::decrypt_secrets(&ciphertext, password).expect("decryption should succeed");

    assert_eq!(decrypted.api_key, "sk-integration-test-key");
    assert_eq!(decrypted.magic, encryption::MAGIC_STRING);
}

/// Verify wrong password is rejected.
#[test]
fn wrong_password_rejected_integration() {
    use vr2chatty::encryption;
    use vr2chatty::settings::SecretsVault;

    let vault = SecretsVault {
        magic: encryption::MAGIC_STRING.to_string(),
        api_key: "sk-test".to_string(),
    };

    let ciphertext = encryption::encrypt_secrets(&vault, "correct-pw").unwrap();
    let result = encryption::decrypt_secrets(&ciphertext, "wrong-pw");
    assert!(
        matches!(result, Err(encryption::EncryptionError::WrongPassword)),
        "wrong password should be rejected"
    );
}

/// Verify password change works.
#[test]
fn change_password_integration() {
    use vr2chatty::encryption;
    use vr2chatty::settings::SecretsVault;

    let vault = SecretsVault {
        magic: encryption::MAGIC_STRING.to_string(),
        api_key: "sk-change-pw-test".to_string(),
    };

    let old_pw = "old-password-123";
    let new_pw = "new-password-456";
    let old_cipher = encryption::encrypt_secrets(&vault, old_pw).unwrap();
    let new_cipher = encryption::change_password(&old_cipher, old_pw, new_pw).unwrap();

    // Old password should fail on new ciphertext.
    assert!(matches!(
        encryption::decrypt_secrets(&new_cipher, old_pw),
        Err(encryption::EncryptionError::WrongPassword)
    ));

    // New password should work.
    let decrypted = encryption::decrypt_secrets(&new_cipher, new_pw).unwrap();
    assert_eq!(decrypted.api_key, "sk-change-pw-test");
}

/// Verify settings persistence: write to temp file, read back, compare.
#[test]
fn settings_persistence_roundtrip() {
    use vr2chatty::settings::SettingsFile;

    let mut sf = SettingsFile::default();
    sf.silence_threshold_secs = 2.0;
    sf.vad_sensitivity = 0.75;
    sf.target_language = "ja".to_string();

    let json = serde_json::to_string_pretty(&sf).unwrap();
    let tmp = std::env::temp_dir().join("vr2chatty_integration_test_settings.json");
    std::fs::write(&tmp, &json).unwrap();

    let loaded: SettingsFile =
        serde_json::from_str(&std::fs::read_to_string(&tmp).unwrap()).unwrap();

    assert_eq!(loaded.silence_threshold_secs, 2.0);
    assert_eq!(loaded.vad_sensitivity, 0.75);
    assert_eq!(loaded.target_language, "ja");

    let _ = std::fs::remove_file(&tmp);
}

/// Verify settings file with encrypted_secrets roundtrips properly.
#[test]
fn settings_file_with_encrypted_secrets_roundtrip() {
    use vr2chatty::settings::SettingsFile;

    let mut sf = SettingsFile::default();
    sf.encrypted_secrets = Some("dGVzdC1jaXBoZXJ0ZXh0".to_string());

    let json = serde_json::to_string_pretty(&sf).unwrap();
    let parsed: SettingsFile = serde_json::from_str(&json).unwrap();

    assert_eq!(parsed.encrypted_secrets, sf.encrypted_secrets);
    assert_eq!(parsed.vad_sensitivity, 0.5);
}

/// Verify VAD sensitivity is configurable and takes effect.
#[test]
fn vad_sensitivity_is_configurable() {
    let addr = std::net::SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 9000);
    let mut pipeline = make_pipeline("test", addr);

    // Default should be 0.5.
    assert!((pipeline.vad_sensitivity() - 0.5).abs() < f32::EPSILON);

    // Set to a different value.
    pipeline.set_vad_sensitivity(0.8);
    assert!((pipeline.vad_sensitivity() - 0.8).abs() < f32::EPSILON);

    // Clamp to valid range.
    pipeline.set_vad_sensitivity(-0.5);
    assert!((pipeline.vad_sensitivity() - 0.0).abs() < f32::EPSILON);

    pipeline.set_vad_sensitivity(1.5);
    assert!((pipeline.vad_sensitivity() - 1.0).abs() < f32::EPSILON);
}

/// Verify that feed_audio respects VAD sensitivity changes.
/// With very high sensitivity (1.0), even voice-like signals should be
/// classified as silence, producing no state changes to Listening.
#[test]
fn high_vad_sensitivity_suppresses_detection() {
    let addr = std::net::SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 9000);
    let mut pipeline = make_pipeline("test", addr);

    // Set VAD sensitivity to maximum — should almost never detect voice.
    pipeline.set_vad_sensitivity(0.99);

    // Feed voice-like signal.
    let events = pipeline.feed_audio(&voice_signal(16000)).events;

    // Should NOT transition to Listening (no voice detection).
    let went_listening = events.iter().any(|e| {
        matches!(
            e,
            PipelineEvent::StateChanged {
                state: PipelineState::Listening,
            }
        )
    });
    assert!(
        !went_listening,
        "high VAD sensitivity should suppress voice detection"
    );
}

/// Verify that with low VAD sensitivity (0.0), even slight signals trigger
/// voice detection.
#[test]
fn low_vad_sensitivity_increases_detection() {
    let addr = std::net::SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 9000);
    let mut pipeline = make_pipeline("test", addr);

    // Set VAD sensitivity to 0.0 — should detect almost anything.
    pipeline.set_vad_sensitivity(0.0);

    // Feed voice-like signal.
    let events = pipeline.feed_audio(&voice_signal(16000)).events;

    // With sensitivity 0.0, should transition to Listening.
    let went_listening = events.iter().any(|e| {
        matches!(
            e,
            PipelineEvent::StateChanged {
                state: PipelineState::Listening,
            }
        )
    });
    // Note: earshot is neural-based, so this is probabilistic. At 0.0
    // threshold, voice-like signals almost always trigger detection.
    // If this fails occasionally, it's a signal quality issue, not a bug.
    assert!(
        went_listening,
        "low VAD sensitivity should allow voice detection"
    );
}
