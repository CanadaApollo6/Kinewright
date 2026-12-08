# AGENTS.md

## Cursor Cloud specific instructions

### Platform reality: Windows/MSVC desktop app, Linux-native on this VM

Kinewright targets **64-bit Windows (MSVC)** and **64-bit Linux (glibc)** — see
`docs/BUILDING.md`. This Cloud Agent VM is Linux, so the full workspace is
buildable here after provisioning FFmpeg and the native desktop libraries:

- `kinewright-core` — pure logic (document model, `Operation` set, the `Core` actor,
  undo/redo, `.kinewright` JSON serde). No extra system deps.
- `kinewright-media`, `kinewright-agent`, `kinewright-app` — FFmpeg 9.x shared libs
  (not Ubuntu's FFmpeg 6.1), Vulkan (`wgpu`, including Mesa lavapipe), ALSA
  (`cpal`), NeMo-Speech.cpp (separately provisioned shared CPU libraries), GTK 3 (`rfd`), and X11/Wayland
  (`eframe`/`winit`). `scripts/install-linux-deps.sh` plus
  `source scripts/setup-ffmpeg.sh` provide these. Do **not** run
  `scripts/setup-ffmpeg.ps1` on Linux (it produces the Windows MSVC build).
  Setup builds only the minimal shared libraries and recording CLI; provision
  the isolated fixture tools separately with the command below.

Windows FFmpeg/GPU-dependent CI remains in `.github/workflows/ci.yml` on
`windows-2025`. Linux CI runs the same workspace commands on `ubuntu-latest`.
CI has a fast tier (every non-docs push) and a slow tier (push to `main`, manual
run, or `[slow-tier]` in the head commit message); the slow tests are listed in
`ci/slow-tests.txt` and gated by each crate's `slow-tests` feature. Kani runs in
`.github/workflows/kani.yml`, only when its source files change.

### Toolchain

The project needs Rust **>= 1.92** (edition 2024, `rust-version = "1.92"`). The VM's
default rustup toolchain can be older (1.83); the environment update script installs
and defaults to `stable`, which satisfies this. CI pins Rust 1.99.1 in
`.github/workflows/ci.yml` and `ci-tests.yml` (1.100 changed Cargo's build layout and
added lints; move the pin on purpose, with a local `rustup update`). There is no
`rust-toolchain.toml`, so `stable` is used.

### Commands (run from repo root)

```bash
./scripts/install-linux-deps.sh          # once per machine
source ./scripts/setup-ffmpeg.sh         # once per shell
python3 scripts/build-ffmpeg.py --profile testgen  # test-only fixture tools
cargo build --workspace
cargo test  --workspace                  # fast tier: slow tests are skipped
cargo test  --workspace --features kinewright-media/slow-tests,kinewright-agent/slow-tests,kinewright-app/slow-tests   # full suite
python3 scripts/slow_tests.py lint       # slow-test manifest and markers agree
cargo fmt   -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo run -p kinewright-app
```

Core-only (no FFmpeg) still works:

```bash
cargo build -p kinewright-core
cargo test  -p kinewright-core
```

There are no long-running services, databases, or dev servers — Kinewright is a
desktop GUI binary. The only "server" is an in-process, ephemeral, localhost MCP
endpoint the app starts for agent sessions. Launching the GUI needs a display
(`DISPLAY` is typically set on this VM).

Recognition defaults to Cohere Transcribe 2 (2B Q8_0 on a hardware Vulkan GPU
with >= 4 GiB VRAM, Nano 456M Q8_0 on CPU-only machines) for empty/auto hints,
English, and all 14 Cohere languages (`ar, de, el, en, es, fr, it, ja, ko, nl,
pl, pt, vi, zh`), with 10 ms word-boundary alignment heads and automatic
language detection on empty hints. Explicit hints for the 16 additional
European languages supported by Parakeet TDT v3 use Parakeet offline on the CPU
via NeMo-Speech.cpp. Unsupported hints return a typed error. All models use the
same session interface and exact source clock. Real-model tests use explicit
model roots; tests must never discover the person's application data. See
`docs/TRANSCRIPTION.md`.
