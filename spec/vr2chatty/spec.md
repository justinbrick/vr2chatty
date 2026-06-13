---
name: vr2chatty
title: VR2Chatty — AI-Powered Speech-to-Text Translation for VRChat
description: A desktop application for Linux and Windows that uses AI-powered speech-to-text dictation, machine translation, and the VRChat OSC protocol to send translated text into VRChat's text box, with the translated text displayed above the source text.
tags:
- vrchat
- osc
- speech-to-text
- translation
- desktop
- ai
version: 1.0.0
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

### Concept: Text Display

The application displays both the translated text and the original source text in its user interface.

!group.text-display.ordering:
- The application MUST display the translated text above the source text in the primary UI panel.
- The application MUST visually distinguish translated text from source text (e.g., by font weight, color, size, or a label).
- The application SHOULD update the display as each chunk of dictation is finalized and translated, reflecting the most recent complete result.
- If translation fails, the application MUST display an appropriate error indicator in the UI and the previous successful translation SHOULD remain visible.

### Concept: UI Localization

The application provides a mechanism for contributors to translate the user interface into additional languages without modifying application source code.

!group.ui-localization.format:
- The application MUST define a localization data format that maps UI string keys to localized text values on a per-locale basis.
- The localization format MUST be human-readable and editable with a plain-text editor.
- The application MUST load locale-specific UI strings from localization data files rather than hard-coding them in the application source.
- The application MUST allow the user to select their preferred UI locale at runtime.
- The application SHOULD fall back to a default locale (English) when a requested locale has missing translations.
- The application MUST document the chosen localization format and the process for contributors to add a new locale.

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

1. The user configures a speech-to-text provider, a translation provider, a target language, and (optionally) a UI locale. The user may change providers at any time mid-session.
2. The user speaks, and the active speech-to-text provider converts the audio to source text in real time, buffering the transcript.
3. When the user pauses for longer than the configured silence threshold (see **Concept: Send Delay**), the buffered speech is treated as a complete chunk.
4. The active translation provider translates the completed chunk of source text into the target language.
5. The translated text is displayed at the top of the UI panel and the source text below it.
6. The OSC Client sends the translated text to the VRChat chatbox via `/chatbox/input`.


