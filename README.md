# VR2Chatty

**AI-powered speech-to-text dictation and translation for VRChat via OSC.**

VR2Chatty captures your microphone audio, runs local speech-to-text (Whisper)
to transcribe your speech, translates the transcript via the Deepseek API, and
sends the translated text to your VRChat chatbox over OSC — all in real time.

## Features

- **Local Whisper inference** — Privacy-first dictation; your voice never
  leaves your machine.
- **Deepseek translation** — High-quality LLM translations to any language
  Deepseek supports.
- **Silence-delimited chunking** — Speak naturally; VR2Chatty detects when
  you pause and sends the full sentence.
- **GPU-accelerated UI** — Built on [gpui](https://github.com/zed-industries/zed),
  the same framework powering the Zed editor.
- **Localized** — UI strings in English (default) with community-contributed
  locales via Project Fluent.
- **Cross-platform** — Runs on Linux (X11/Wayland) and Windows (DirectX).

## Platform Support

| Platform | Status      | Audio Backend |
| -------- | ----------- | ------------- |
| Linux    | Supported   | ALSA          |
| Windows  | Supported   | WASAPI        |

macOS is not currently supported.

## Prerequisites

### Both Platforms

- A **Whisper GGML model file** (e.g., `ggml-base.en.bin`).
  Download from [Hugging Face](https://huggingface.co/ggerganov/whisper.cpp).
- A **[Deepseek API key](https://platform.deepseek.com/api_keys)** for translation.

### Linux

- Rust nightly toolchain (the project pins to nightly via `rust-toolchain.toml`).
- System libraries:
  ```bash
  # Debian / Ubuntu
  sudo apt install libasound2-dev cmake libclang-dev \
    libxkbcommon-dev libwayland-dev libx11-dev libxcb1-dev

  # Fedora
  sudo dnf install alsa-lib-devel cmake clang-devel \
    libxkbcommon-devel wayland-devel libX11-devel libxcb-devel
  ```

### Windows

- Rust nightly toolchain (pinned via `rust-toolchain.toml`).
- [LLVM](https://github.com/llvm/llvm-project/releases) (needed by `whisper-rs`).
  Install via `choco install llvm` or the official installer.
- Visual Studio Build Tools with C++ workload (for the MSVC linker).

## Build

```bash
# Clone
git clone https://github.com/your-org/vrtoochatty.git
cd vrtoochatty

# Build (debug)
cargo build

# Build (release, optimized)
cargo build --release
```

The binary will be at `target/release/vr2chatty` (Linux) or
`target/release/vr2chatty.exe` (Windows).

## Run

```bash
cargo run --release
```

On first launch:

1. Click **Select Model…** in the Settings panel and choose your Whisper
   `.bin` model file.
2. Paste your **Deepseek API key** into the API key field.
3. Set your **Target Language** (e.g., `Japanese`, `Korean`, `French`).
4. Ensure your **OSC Target** matches VRChat's OSC port (default
   `127.0.0.1:9000`).
5. Click **Start Dictation** to begin.

## VRChat OSC Setup

1. In VRChat, open the **Action Menu** → **Options** → **OSC**.
2. Enable OSC.
3. Verify the OSC port (default `9000`). If you changed it, update
   VR2Chatty's OSC Target setting to match.

VR2Chatty sends to `/chatbox/input` with a single string argument — this is
the standard VRChat chatbox OSC address.

## Logging

Set the `RUST_LOG` environment variable for diagnostic output:

```bash
RUST_LOG=info cargo run --release     # Operational logs
RUST_LOG=debug cargo run --release    # Verbose traces
```

## Localization

See [`src/i18n/README.md`](crates/vr2chatty/src/i18n/README.md) for
instructions on contributing a new locale.

## License

MIT — see [LICENSE](LICENSE) for details.
