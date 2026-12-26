# Building Kinewright

Kinewright is a native desktop app for **64-bit Linux** (glibc). Windows support was
dropped on 2026-12-21. The Windows notes below are kept for reference, are no longer
tested, and can stop working at any time. The media crate links FFmpeg at build time and loads its shared
libraries at test and run time. The Linux media helper links the same pinned GPL
FFmpeg 9 libraries. Each platform provisions them into `third_party/ffmpeg`.

## Linux (x86_64)

### Prerequisites

- A 64-bit GNU/Linux distribution with glibc matching the source-build host or newer. The dependency
  installer supports Ubuntu 22.04+, Debian 12+, current Arch, CachyOS, and
  Omarchy.
- Rust installed by `rustup`, using `stable` (`rust-version = "1.92"`).
- Python 3.12+, `pkg-config`, a C/C++ toolchain, CMake, and the packages listed in
  `scripts/install-linux-deps.sh` (ALSA, Vulkan/Mesa, X11/Wayland, GTK 3,
  libclang).

A GPU is optional. Headless tests fall back to Mesa's lavapipe software Vulkan
implementation. A display (or Xvfb) is required only to *launch* the GUI.

CI qualifies Rust 1.99.1. Use `cargo +1.99.1` to reproduce
that toolchain. Cargo 1.100 changes intermediate executable locations; the
existing subprocess fixtures assume the earlier layout. CI pins its qualified
version independently of the local `stable` default.

### Clean-clone setup

```bash
./scripts/install-linux-deps.sh
source ./scripts/setup-ffmpeg.sh
python3 scripts/build-ffmpeg.py --profile testgen
cargo build --workspace
systemd-run --user --scope --quiet --collect cargo test --workspace
cargo run -p kinewright-app
```

The workspace build puts `kinewright-media-helper` and
`kinewright-media-supervisor` beside the app in `target/debug`. On a system
that restricts unprivileged user namespaces, install the AppArmor profile
with `sudo ./scripts/install-apparmor-profile.sh install "$PWD/target/debug/kinewright-media-helper"`.
Set `KINEWRIGHT_MS2_USERNS_EXPECT=admitted` when running the fast tests with
the profile installed.

On distributions that mount `/tmp` as tmpfs (Arch and Fedora do), point
`TMPDIR` at a folder on a real disk before running the tests, for example
`mkdir -p target/tmp-disk && export TMPDIR="$PWD/target/tmp-disk"`. Studio's
durable save refuses tmpfs, so about two dozen tests otherwise fail with
`DurabilityUnsupported`.

`cargo test --workspace` runs the fast tier. For the slow tier, build the
helper witness and supervisor with their `slow-tests` features, then run the
manifest tests in the user session.

```bash
cargo build -p kinewright-media-helper -p kinewright-media-supervisor --features slow-tests --bins
systemd-run --user --scope --quiet --collect python3 scripts/slow_tests.py slow
```

Programme documents whose exit gate says `cargo test --workspace` mean the fast
tier unless they say otherwise; CI runs the slow tier on every push to `main`.

`source` the setup script in the same shell as Cargo. It builds the pinned minimal
FFmpeg 9.0.2 libraries and a separate recording-only CLI from verified upstream
source. See [MS1 minimal FFmpeg](MS1-MINIMAL-FFMPEG.md) for the exact profile,
checksum, prerequisites and measurements. The build uses four make jobs and the
shared heavy-build lock. An unchanged install is reused.

For tests, provision the isolated fixture generator separately:

```bash
python3 scripts/build-ffmpeg.py --profile testgen
```

The Linux test generator uses libaom and LAME for the sandbox's AV1 and MP3
fixtures. The test tools are installed in `third_party/ffmpeg-testgen`, outside
the app PATH and shipping bundle. The source build requires Python 3.12+ and
the codec development libraries listed in the dependency installer.
The glibc floor follows the Linux build host; use the CI Ubuntu output for release
packaging, rather than a rolling-distribution development build.

#### Why FFmpeg 9 is pinned

`ffmpeg-next` tracks FFmpeg's major/minor release line, and this workspace pins
`ffmpeg-next = 9.1.0`. Windows and Linux therefore provision the same FFmpeg 9
ABI instead of compiling against whichever incompatible version a host happens
to ship. This keeps media behavior and release bundles reproducible and avoids
mixing generated FFmpeg 9 bindings with a newer shared library.

The host may still install and use another FFmpeg version. In particular,
rolling Arch-family distributions such as CachyOS can move to a newer ABI
without affecting Kinewright: the setup script prepends the bundled headers,
libraries, and CLI, then verifies that `libavcodec` ABI 63 was selected.

### Environment variables

`setup-ffmpeg.sh` exports these for the current shell:

```text
PKG_CONFIG_PATH=<repo>/third_party/ffmpeg/lib/pkgconfig
FFMPEG_DIR=<repo>/third_party/ffmpeg
PATH=<repo>/third_party/ffmpeg-recorder/bin:<existing PATH>
LD_LIBRARY_PATH=<repo>/third_party/ffmpeg/lib:<existing LD_LIBRARY_PATH>
RUSTFLAGS=-Lnative=<repo>/third_party/ffmpeg/lib <existing RUSTFLAGS>
```

Outside CI it also sets `CARGO_PROFILE_DEV_INCREMENTAL` and
`CARGO_PROFILE_TEST_INCREMENTAL` to `true`. After an edit to two core crates,
rebuilding the `kinewright-project` tests took 28 CPU seconds instead of 103, and
`target` grew from 3.6 to 6.5 GB. Set `CARGO_INCREMENTAL=0` to save the disk space
instead.

If the script is executed rather than sourced, it still provisions the archive
and prints the `source` command to run next.

### Packaging

After a release build:

```bash
source ./scripts/setup-ffmpeg.sh
cargo build --release --locked -p kinewright-app -p kinewright-media-helper -p kinewright-media-supervisor
./scripts/package-linux.sh --version 0.1.0 --no-binary-cache
```

The staged bundle is `dist/linux-x64`. It contains `Kinewright`, the media
helper and supervisor beside it, the recording CLI `ffmpeg`, the FFmpeg and
NeMo-Speech libraries under `lib/`, licenses, and a `.desktop` file.
`package-linux.sh` writes `dist/tarball/Kinewright-<version>-linux-x64.tar.gz`.
It requires `patchelf` to set `$ORIGIN/lib`. The helper loads FFmpeg at exec,
before it enters its namespaces and switches to an empty mount root. The
supervisor manages the resource scope and has no FFmpeg dependency.

On a system where AppArmor restricts unprivileged user namespaces, install
the bundled profile for the exact helper path before importing owned media.
From the unpacked `linux-x64` directory, run:

```bash
sudo ./scripts/install-apparmor-profile.sh install "$(pwd -P)/kinewright-media-helper"
```

Run the command again if you move the unpacked directory. The same command
and template ship in the tarball with instructions in `README.txt`.

From the repository root, run `./scripts/test-linux-bundle.sh --bundle-dir
/absolute/path/to/linux-x64` against that directory. The test checks dynamic
library resolution and admits a WAV fixture through the app's owned-media
import path. The GUI check uses Xvfb and Mesa lavapipe. Use `--admission-only`
to run the loader and import checks without starting the GUI.

The test creates a temporary session directory beside the bundle and removes
it on exit. To use another location, pass `--scratch-dir DIR` with an existing
writable directory on Btrfs, ext4, or XFS.

## Windows (x86_64 MSVC)

M0 targets 64-bit Windows with the MSVC Rust toolchain. The media crate links
FFmpeg and NeMo-Speech at build time and loads their DLLs at test and run time.
The Windows installer must also ship the MSVC OpenMP runtime (`vcomp140.dll`) required by the NeMo-Speech DLLs.

### Prerequisites

- Windows 10 or newer.
- Visual Studio 2019 Build Tools or newer with **Desktop development with C++**.
- Rust installed by `rustup`, using `stable-x86_64-pc-windows-msvc`.
- Python 3.12 or newer available as `python`.
- MSYS2 with make, diffutils, pkgconf, and nasm.

No system FFmpeg is used. The source-build dependencies are listed below.

### Clean-clone setup

Open PowerShell in the repository root and run:

```powershell
rustup default stable-x86_64-pc-windows-msvc
& .\scripts\prepare-ffmpeg-windows.ps1
& .\scripts\setup-ffmpeg.ps1
python scripts/build-ffmpeg.py --profile testgen
cargo build --workspace
cargo test --workspace
cargo run -p kinewright-app
```

Keep the setup and Cargo commands in the same PowerShell process. The setup
script sets process-local environment variables needed by `ffmpeg-sys-next`.

### Build-cache storage

The workspace profiles disable Cargo incremental state and full dependency
debug symbols. This keeps repeated Windows test builds from accumulating tens
of gigabytes of PDB, rlib, and incremental artifacts under `target`.

To reclaim build outputs without deleting benchmark runs or downloaded eval
fixtures:

```powershell
.\scripts\clean-build-cache.ps1
```

Use `-WhatIf` to inspect the exact directories first. The script removes only
known regenerable build-cache directories and preserves `target/evals` and
`target/eval-fixtures`.

This cleanup is also automatic. Every `setup-ffmpeg.ps1` invocation measures
the known Cargo build directories and prunes them once they reach 6 GiB. Eval
runs, fixture media, and other benchmark artifacts do not count toward that
limit and are never removed. Change the threshold for one invocation with
`-BuildCacheLimitGiB`, or use `-SkipBuildCachePrune` when deliberately retaining
a large diagnostic build:

```powershell
& .\scripts\setup-ffmpeg.ps1 -BuildCacheLimitGiB 6
& .\scripts\setup-ffmpeg.ps1 -SkipBuildCachePrune
```

The standalone cleaner supports the same size gate:

```powershell
.\scripts\clean-build-cache.ps1 -MaximumGiB 6
```

Before the first source build, install MSYS2 make, diffutils, pkgconf and nasm, then run:

```powershell
& .\scripts\prepare-ffmpeg-windows.ps1
& .\scripts\setup-ffmpeg.ps1
python scripts/build-ffmpeg.py --profile testgen
```

This builds the explicit static MSVC dependencies using pinned vcpkg, then the
same verified FFmpeg source and profile as Linux. Python 3.12+ is required.
`setup-ffmpeg.ps1` provisions the pinned pkgconf and libclang helpers locally.
Both scripts build with the Visual Studio 2022 C++ toolset (14.3x or 14.4x) when the
newest Visual Studio installation carries one. Visual Studio 2026 without that
toolset is not supported yet: its compiler stops on the pinned dav1d. In the
Visual Studio Installer, add "MSVC v143 build tools".
See [MS1 minimal FFmpeg](MS1-MINIMAL-FFMPEG.md) for the complete build contract.

### Environment variables

`setup-ffmpeg.ps1` sets every variable for the current PowerShell process:

```text
PKG_CONFIG=<repo>\third_party\pkgconf\pkgconf\.bin\pkgconf.exe
PKG_CONFIG_PATH=<repo>\third_party\ffmpeg\lib\pkgconfig
LIBCLANG_PATH=<directory containing provisioned libclang.dll>
FFMPEG_DIR=<repo>\third_party\ffmpeg
PATH=<repo>\third_party\ffmpeg\bin;<repo>\third_party\ffmpeg-recorder\bin;<repo>\third_party\pkgconf\pkgconf\.bin;<MSVC PATH>;<existing PATH>
BINDGEN_EXTRA_CLANG_ARGS=<MSVC and Windows SDK include directories from vcvars64.bat>
```

`PKG_CONFIG` and `PKG_CONFIG_PATH` let `ffmpeg-sys-next` find the MSVC import
libraries and headers. `LIBCLANG_PATH` lets its bindgen step load libclang.
`PATH` is required both for the crate's build-time feature probe and for loading
the FFmpeg DLLs when tests or Kinewright run. `FFMPEG_DIR` is an Kinewright
convenience variable for later media milestones; `ffmpeg-sys-next` itself uses
pkg-config. The script imports the complete environment emitted by
`vcvars64.bat`, including `INCLUDE`, `LIB`, `LIBPATH`, `WindowsSdkDir`,
`VCINSTALLDIR`, and `VCToolsInstallDir`; `BINDGEN_EXTRA_CLANG_ARGS` passes the
`INCLUDE` directories to bindgen's provisioned libclang. It then restores any
caller `PATH` entries so the Rust toolchain remains available.

Environment changes are not permanent. Run the setup script again in each new
PowerShell session before building, testing, or launching Kinewright.

## M0 contract notes

- All time-bearing values are integer frames. Mixed-rate conversion maps
  absolute source-frame boundaries with integer round-to-nearest arithmetic.
  Mapping both ends of a range preserves shared clip boundaries and prevents
  cumulative drift.
- `SplitClip.at` is a project-frame position. If that position does not map to
  an integer source-frame boundary, the operation is rejected with
  `UnrepresentableSplit`. The architecture leaves this ambiguity open; M0
  chooses rejection instead of storing hidden fractional time.
- CLI detection in M0 only checks `PATH`. Authentication and protocol-version
  checks require starting the CLI and are intentionally deferred to M3.

## Recognition runtime

The existing setup command also provisions two isolated native recognition
runtimes from pinned source:

- **Cohere Transcribe 2 (`cohere_v2_c`)** from pinned CrispASR (`2e486a97...`),
  ggml (`1c9bc994...`), and Khronos Vulkan/SPIR-V headers
  (`scripts/cohere-v2-pins.json`), with Vulkan GPU acceleration (automatic CPU
  AVX2 fallback when no hardware Vulkan GPU is present) and strict symbol
  hiding so its static `ggml` never collides with NeMo's `ggml`. Requires
  `glslc` on Linux (`glslc` on Ubuntu, `shaderc` on Arch) or the LunarG Vulkan
  SDK on Windows (`KINEWRIGHT_COHERE_V2_CPU_ONLY=1` disables Vulkan for
  CPU-only builds). Exported as `KINEWRIGHT_COHERE_V2_DIR`.
- **NeMo-Speech.cpp v0.3.0** from commit
  `20999cc921d2b14aa58708f61756a8b2e787ba20`, llama.cpp
  `bd4f514db14d87fded667787a7a963bfbaa98e89` and SentencePiece
  `31646a467d2051eb904e0b45de3a73e91fe1c1e3`, used for Parakeet's 16 European
  languages outside Cohere Transcribe 2's 14 languages. Exported as
  `KINEWRIGHT_NEMO_DIR`.

Each source is fetched by its full commit hash from its official GitHub
repository, and detached `HEAD` is checked against that pin. CMake builds
against the prepared dependency prefix without fetching anything. Each SDK
cache key includes pins, patches, compiler and build settings; CI additionally
keys by runner image. Missing CMake or Ninja is reported before compilation.
Only `lib`, `bin`, `include`, `share` and `.build-key` remain after
installation. Cargo's media `build.rs` only links.

Both CPU paths use `GGML_NATIVE=OFF`; they require AVX2, FMA, F16C, BMI2 and
SSE4.2. Model loading checks these features before calling either native
library. Set up each shell before cargo so `KINEWRIGHT_NEMO_DIR`,
`KINEWRIGHT_COHERE_V2_DIR`, the native search paths and the runtime loader path
are present. Direct rustc probes linking workspace crates also need
`-L native=$KINEWRIGHT_NEMO_DIR/lib -L native=$KINEWRIGHT_COHERE_V2_DIR/lib`.

Packaging copies both NeMo shared libraries, `cohere_v2_c`, and the notices
under `LICENSES/`.
Linux additionally requires the system OpenMP runtime (`libgomp.so.1`). Windows
OpenMP installer work remains the follow-up noted above. Recognition uses CPU
inference on both platforms. Model files and licences, cache identity, session
clocks and the real-model slow-tier witnesses are documented in
[TRANSCRIPTION.md](TRANSCRIPTION.md).

Models, media caches, recordings, investigator settings, recovery journals and
feedback captures use the persistent application data root:
`$XDG_DATA_HOME/kinewright` on Linux when that variable is absolute, otherwise
`$HOME/.local/share/kinewright`; `%LOCALAPPDATA%/Kinewright` on Windows. Linux
creates a private user-owned 0700 root. Linked or foreign-owned roots are refused,
and missing home configuration reports an error instead of using temporary storage.

Links above the chosen data or explicit model root are resolved through its parent;
the root itself and entries below it must be real entries, never links or reparse points.
The containing directory is trusted; Kinewright defends the root and its children.
On Linux, missing parents are created 0700 and existing parents keep their modes;
the application data root and its child directories must belong to the user and are
made 0700, including existing directories.

Recovery journals use `recovery/`, recordings use `recordings/<project>/`, and
investigator settings use `investigator.json` under that root. The app reuses the
media engine's resolved root. Missing storage stops a recording with a readable
error; unavailable investigator storage keeps settings in memory with a notice.
Cache reads, writes, inventory and clear check their original root and every
created directory component again, including after a family directory is replaced.
No data is read or migrated from the former temporary locations.
