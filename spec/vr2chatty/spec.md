---
name: vr2chatty
title: VR2Chatty — AI-Powered Speech-to-Text Translation for VRChat
description: A desktop application for Linux and Windows that uses AI-powered speech-to-text dictation, machine translation, and the VRChat OSC protocol to send translated text into VRChat's text box, with the translated text displayed above the source text. Settings are persisted to disk with password-based encryption for secrets.
tags:
- vrchat
- osc
- speech-to-text
- translation
- desktop
- ai
- settings
- encryption
version: 1.2.0
dependencies: []
requires_implementation: null
---

# Specification — VR2Chatty

VR2Chatty is a desktop application that captures the user's spoken words via AI speech-to-text, translates them into a target language via AI translation, and transmits the translated text into the VRChat text box using the VRChat OSC protocol. The application displays the translated text prominently above the original source text.

## Terminology & References

This document uses the normative keywords defined in [RFC 2119](https://www.rfc-editor.org/rfc/rfc2119).

Readers SHOULD be familiar with the following:

- [VRChat OSC Overview](https://docs.vrchat.com/docs/osc-overview) — describes the OSC API surface exposed by the VRChat client, including the `/chatbox/input` address and expected parameter formats.
- [Open Sound Control (OSC) 1.0](https://opensoundcontrol.stanford.edu/spec-1_0.html) — the base protocol specification for OSC message encoding.

## Concepts

### Concept: Platform Compatibility

The application MUST run as a native desktop process on both Linux and Windows operating systems. The application SHOULD use cross-platform frameworks and avoid OS-specific lock-in where practical.

- The application MUST function correctly on Windows 10 or later (64-bit).
- The application MUST function correctly on mainstream Linux distributions (kernel 5.x or later, 64-bit) with standard desktop environments.
- The application SHOULD NOT require elevated privileges (administrator / root) for normal operation.
- The application SHOULD log diagnostic information (provider selection, translation latency, OSC send status) at a configurable verbosity level to aid troubleshooting.

### Concept: OSC Messaging

The application communicates with the VRChat client exclusively through the VRChat OSC interface. It sends composed text strings to the VRChat chatbox so that other users in the same VRChat instance can see the translated output.

!group.osc-messaging.protocol:
- The application MUST encode all OSC messages in accordance with the OSC 1.0 specification.
- The application MUST send chatbox text to the VRChat-defined OSC address `/chatbox/input`.
- The application MUST send the text payload as a single OSC string argument.

!group.osc-messaging.addressing:
- The application MUST allow the user to configure the OSC send target (IP address and port).
- The default OSC send target MUST be `127.0.0.1:9000` (the VRChat default OSC listener).

### Concept: Speech-to-Text

The application captures the user's spoken words and converts them to written text using one or more AI-powered speech-to-text providers.

!group.speech-to-text.provider:
- The application MUST produce a text transcript of the user's speech in the source language before translation can occur.
- The application MUST support at least one speech-to-text provider implementation.
- The application MAY support multiple speech-to-text provider implementations (e.g., local models, cloud APIs).
- The application MUST require the user to configure a speech-to-text provider before dictation can begin; the application is NOT REQUIRED to ship with a built-in provider.
- If the application supports local inference for dictation, it MUST allow the user to select a speech-to-text model from their local filesystem. Supported model formats and model types are implementation-defined.

!group.speech-to-text.vad:
- The application MUST use a voice activity detection mechanism to distinguish speech from silence in the audio input stream.
- The application MUST allow the user to configure the VAD sensitivity via the audio sensitivity threshold described in `Concept: Audio Sensitivity Threshold`.
- The application SHOULD use an adaptive or configurable VAD implementation that accommodates varying microphone levels and background noise conditions.

### Concept: Translation

After dictation produces source text, the application translates that text into a user-selected target language using one or more AI-powered translation providers.

!group.translation.pipeline:
- The application MUST perform translation only after speech-to-text has produced a non-empty transcript.
- The application MUST allow the user to select a target language for translation.
- The application MUST support at least one translation provider implementation.
- The application MAY support multiple translation provider implementations (e.g., local models, cloud APIs).
- The application MUST require the user to configure a translation provider before translation can begin; the application is NOT REQUIRED to ship with a built-in provider.
- If the application supports local inference for translation, it MUST allow the user to select a translation model from their local filesystem. Supported model formats and model types are implementation-defined.

### Concept: Send Delay

The application uses chunked processing: it buffers dictated speech and waits for a configurable period of silence before finalizing a chunk for translation and OSC transmission. This prevents mid-sentence fragments from being sent to VRChat.

!group.send-delay.configuration:
- The application MUST define a configurable silence threshold, expressed in seconds, that controls how long the application waits after the user stops speaking before treating the buffered speech as a complete chunk.
- The application MUST expose this threshold as a user-facing setting with a seconds-format input.
- The application MUST NOT send translated text to VRChat until the silence threshold has elapsed without new speech input.
- The application SHOULD use a reasonable default silence threshold (e.g., 1.5 seconds).
- If the user speaks continuously without pausing longer than the silence threshold, the application buffers the entire utterance as a single chunk and SHOULD handle this without data loss or corruption.

### Concept: Audio Sensitivity Threshold

The application uses voice activity detection (VAD) to classify audio frames as speech or silence. The sensitivity of this classification is governed by a configurable threshold that the user can adjust to suit their microphone, ambient noise environment, and speaking style.

!group.audio-sensitivity-threshold.configuration:
- The application MUST expose a user-facing audio sensitivity setting that controls how aggressively the VAD classifier distinguishes speech from silence.
- The audio sensitivity setting MUST accept a numeric value within an implementation-defined range (e.g., 0.0–1.0 or a decibel level).
- The application SHOULD provide a reasonable default sensitivity value that works for typical desktop microphones in quiet environments.
- The application SHOULD provide real-time visual feedback (e.g., a level meter or indicator) so the user can calibrate the sensitivity threshold against their current audio input.

!group.audio-sensitivity-threshold.relationship:
- The audio sensitivity threshold is independent of the silence threshold defined in `Concept: Send Delay`. The sensitivity threshold determines *whether* audio is speech; the silence threshold determines *when* a speech chunk is finalized.
- Changing the audio sensitivity threshold MUST take effect immediately for subsequent audio frames; in-flight chunks SHOULD NOT be affected.

### Concept: Text Display

The application displays both the translated text and the original source text in its user interface.

!group.text-display.ordering:
- The application MUST display the translated text above the source text in the primary UI panel.
- The application MUST visually distinguish translated text from source text (e.g., by font weight, color, size, or a label).
- The application SHOULD update the display as each chunk of dictation is finalized and translated, reflecting the most recent complete result.
- If translation fails, the application MUST display an appropriate error indicator in the UI and the previous successful translation SHOULD remain visible.

### Concept: UI Localization

The application provides a mechanism for contributors to translate the user interface into additional languages without modifying application source code.

!group.ui-localization.system-locale:
- On first run (when no UI locale has been explicitly set by the user), the application MUST attempt to detect the user's system locale and use it as the default UI locale.
- The application MUST detect the system locale by inspecting the `LANG` environment variable on Unix systems, falling back to `LC_ALL` and `LC_MESSAGES` if `LANG` is unset or empty.
- The application MUST map recognized POSIX locale strings (e.g., `en_US.UTF-8`, `zh_CN`) to BCP 47 language tags (e.g., `en-US`, `zh-CN`).
- If the system locale cannot be determined, or if the detected locale maps to a language that the application does not yet support, the application MUST fall back to `en-US` as the default UI locale.
- Once the user explicitly selects a UI locale in the settings, the user's choice MUST take precedence over the system locale and MUST be persisted to disk.
- The localization format MUST be human-readable and editable with a plain-text editor.
- The application MUST load locale-specific UI strings from localization data files rather than hard-coding them in the application source.
- The application MUST allow the user to select their preferred UI locale at runtime.
- The application SHOULD fall back to a default locale (English) when a requested locale has missing translations.
- The application MUST document the chosen localization format and the process for contributors to add a new locale.

### Concept: Language Configuration

The application distinguishes between two language settings: the *dictation language* (the language the user is speaking, used by the speech-to-text provider) and the *target language* (the language into which dictated text is translated).

!group.language-configuration.source-language:
- The application MUST provide a user-facing setting for the dictation (source) language, identified by an ISO 639-1 language code (e.g., `"en"`, `"zh"`, `"ja"`).
- The dictation language setting MUST be persisted to disk as part of the settings file.
- The dictation language MUST default to `"en"` (English) when no explicit value has been set.
- The application MUST pass the configured dictation language to the active speech-to-text provider so it can optimize recognition for the given language (equivalent to whisper.cpp's `-l` / `--language` flag).
- If the speech-to-text provider does not support the configured dictation language, the application SHOULD log a warning and the provider MAY fall back to its default behavior.

!group.language-configuration.target-language:
- The application MUST provide a user-facing setting for the target (translation) language, identified by an ISO 639-1 language code.
- The target language setting MUST be persisted to disk as part of the settings file.
- The target language MUST default to `"en"` (English) when no explicit value has been set.
- The application MUST pass the configured target language to the active translation provider when requesting translations.

!group.language-configuration.ui:
- The application MUST allow the user to change both the dictation language and the target language through the settings UI.
- Changes to language settings MUST take effect immediately for subsequent dictation and translation operations; in-flight chunks MAY complete with the previously configured language.
- The application SHOULD provide a dropdown or selection list of supported languages rather than requiring the user to type a language code manually.

### Concept: Settings Persistence

The application persists user-configurable settings to disk so that preferences survive application restarts. Settings are stored in a single JSON file in the user's home directory.

!group.settings-persistence.location:
- The application MUST store settings in the file `~/.vr2chatty/settings.json`.
- The application MUST create the `~/.vr2chatty/` directory if it does not exist.
- The application MUST use the JSON format for the settings file.
- On Unix systems, the application MUST create `settings.json` with file permissions that restrict read and write access to the file owner only (e.g., `0600`).
- The application MUST read settings from this file on startup.
- The application MUST write settings to this file whenever the user modifies a setting through the UI.

!group.settings-persistence.defaults:
- If the settings file does not exist on startup, the application MUST create it with default values for all non-secret settings.
- If the settings file exists but a key is missing, the application MUST use the default value for that key and SHOULD write the full set of keys back to disk.
- If the settings file is unreadable or contains invalid JSON, the application MUST log a warning, fall back to default values for all settings, and MUST NOT overwrite the corrupted file without user confirmation.

!group.settings-persistence.secrets:
- Settings fields that contain secrets (e.g., API keys, tokens) MUST be encrypted before being written to disk, in accordance with `Concept: Secret Encryption`.
- Non-secret settings (e.g., silence threshold, OSC target, language preferences) MUST be stored in plaintext within the same JSON file.

### Concept: Secret Encryption

Settings fields classified as secrets (e.g., API keys, authentication tokens) are encrypted before being persisted to disk. The user provides a password on application startup that is used to derive the encryption key. The password itself is never persisted.

!group.secret-encryption.password-prompt:
- On every application startup, the application MUST prompt the user to enter their encryption password, regardless of whether encrypted secrets currently exist in the settings file.
- On first run (no password has ever been set), the application MUST prompt the user to create a new password.
- The application MUST NOT persist the password to disk, logs, or any other storage medium.
- The application MUST keep the password (or derived key) in memory only for the duration of the session.
- The application MUST NOT display the password as the user types it.
- If the application is started in a non-interactive environment where a password prompt cannot be displayed, the application MUST exit immediately with a clear error message on stderr.

!group.secret-encryption.verification:
- The application MUST store a known, fixed magic string encrypted alongside the secrets, using the same password-derived key.
- The magic string value is implementation-defined and MAY be hardcoded in the application source.
- After the user enters their password, the application MUST attempt to decrypt the magic string.
- If the decrypted magic string matches the expected known value, the password is considered correct and the application proceeds to decrypt the remaining secrets.
- If the decrypted magic string does NOT match, the application MUST inform the user that the password is incorrect.

!group.secret-encryption.failure-recovery:
- When password verification fails, the application MUST offer the user two options:
  1. Re-enter the password (return to the password prompt).
  2. Clear all encrypted secrets, resetting them to empty/unset values.
- If the user chooses to clear secrets, the application MUST remove all encrypted fields from the settings file and MUST proceed with default/empty secret values for the session.
- Clearing secrets MUST NOT affect non-secret settings.

!group.secret-encryption.password-change:
- The application MUST provide a "Change Password" option accessible from the settings UI.
- When the user initiates a password change, the application MUST:
  1. Prompt for the current password and verify it against the stored magic string.
  2. Prompt for the new password (with confirmation).
  3. Decrypt all secrets with the old password-derived key.
  4. Re-encrypt all secrets and the magic string with the new password-derived key.
  5. Persist the re-encrypted values to the settings file.
- If the current password verification fails, the application MUST abort the password change and MUST NOT modify any encrypted data.

!group.secret-encryption.algorithm:
- The encryption algorithm used is implementation-defined.
- The implementation SHOULD use a secure, modern encryption scheme.
- The implementation is RECOMMENDED to use post-quantum-safe algorithms where feasible.
- The implementation MUST use a key derivation function (KDF) to derive the encryption key from the user's password; the raw password MUST NOT be used directly as an encryption key.
- The implementation MUST use an authenticated encryption mode (e.g., AES-GCM, ChaCha20-Poly1305) that provides both confidentiality and integrity.

## Key Entities

### Entity: Speech-to-Text Provider

A Speech-to-Text Provider is a pluggable component that converts audio input into a text transcript. The application delegates dictation to one active provider at a time.

!group.speech-to-text-provider.interface:
- Every provider MUST implement a common interface that accepts audio input and returns a text string.
- The application MUST allow the user to switch the active speech-to-text provider mid-session, without restarting the application, via a UI control in the desktop application.
- If the user switches providers while a chunk is being processed, the application SHOULD complete the in-flight chunk with the previously active provider and apply the new provider to subsequent chunks.
- Providers MAY use local models, remote APIs, or any other implementation strategy.
- Implementations MAY expose provider-specific configuration (API keys, model paths, endpoint URLs) through the application's settings UI.
- If a provider uses local inference, the application MUST allow the user to browse and select the model file from their local filesystem. Supported model formats and types are implementation-defined.

### Entity: Translation Provider

A Translation Provider is a pluggable component that translates a source-language text string into a target-language text string. The application delegates translation to one active provider at a time.

!group.translation-provider.interface:
- Every provider MUST implement a common interface that accepts a source text string and a target language identifier and returns a translated text string.
- The application MUST allow the user to switch the active translation provider mid-session, without restarting the application, via a UI control in the desktop application.
- If the user switches providers while a chunk is being processed, the application SHOULD complete the in-flight chunk with the previously active provider and apply the new provider to subsequent chunks.
- Providers MAY use local models, remote APIs, or any other implementation strategy.
- Implementations MAY expose provider-specific configuration (API keys, model paths, endpoint URLs) through the application's settings UI.
- If a provider uses local inference, the application MUST allow the user to browse and select the model file from their local filesystem. Supported model formats and types are implementation-defined.

### Entity: OSC Client

The OSC Client is the component responsible for constructing and transmitting OSC messages to the VRChat client on behalf of the application.

!group.osc-client.behavior:
- The OSC Client MUST maintain a configurable target address and port.
- The OSC Client MUST encode and transmit messages to `/chatbox/input` whenever the application produces translated text that is ready to send.
- The OSC Client MUST NOT send an OSC message when the transcript is empty or whitespace-only.
- The OSC Client MUST NOT send an empty or partial OSC message if translation fails.
- The OSC Client SHOULD handle connection errors gracefully (e.g., when VRChat is not running) and MUST NOT crash or hang.
- If the OSC target is unreachable, the OSC Client SHOULD provide an indication in the UI that the message was not delivered to VRChat.

### Entity: Localization Bundle

A Localization Bundle is a collection of locale-specific UI string mappings that the application loads to localize its interface.

!group.localization-bundle.structure:
- Each locale MUST be represented by exactly one localization data file.
- A localization bundle file MUST contain key-value pairs where keys are stable string identifiers and values are the localized UI text for that locale.
- The set of keys MUST be consistent across all locale files; adding a new locale MUST NOT require adding new keys.
- The application MUST validate that required keys are present in the active locale file at startup and SHOULD log warnings for any missing keys.

## Workflow

The intended operational workflow is as follows:

1. On startup, the application prompts the user for their encryption password. Saved settings are loaded from `~/.vr2chatty/settings.json`, any encrypted secrets are decrypted using the password, and all settings are applied automatically. The user may then configure a speech-to-text provider, a translation provider, a target language, and (optionally) a UI locale — or rely on previously persisted values. The user may change providers or settings at any time mid-session; changes are persisted immediately to disk.
2. The user speaks, and the active speech-to-text provider converts the audio to source text in real time, buffering the transcript.
3. When the user pauses for longer than the configured silence threshold (see **Concept: Send Delay**), the buffered speech is treated as a complete chunk.
4. The active translation provider translates the completed chunk of source text into the target language.
5. The translated text is displayed at the top of the UI panel and the source text below it.
6. The OSC Client sends the translated text to the VRChat chatbox via `/chatbox/input`.


