# Releasing Kinewright

> Windows support was dropped on 2026-12-21. The workflow builds only the Linux tarball. The
> Windows sections below are kept for reference and no longer apply.

Kinewright releases are built by `.github/workflows/release.yml`. A pushed tag matching `v*` runs the Windows and Linux workspace tests, then publishes:

- a Windows installer that bundles the pinned GPL FFmpeg shared DLLs;
- a Linux x64 tarball that bundles the pinned GPL FFmpeg shared libraries and CLI.

Both jobs smoke-test the staged bundle with FFmpeg removed from `PATH`, and publish GitHub Actions artifacts plus GitHub Release assets.

Release jobs compile the minimal profiles from verified source without the binary
cache. Packaging requires `--no-binary-cache` (PowerShell `-NoBinaryCache`) and
rebuilds the shipping profiles even when local markers match. Fixture tools stay
in their test-only prefix and never enter a bundle. See [MS1](MS1-MINIMAL-FFMPEG.md).

## Installer toolchain

The release uses Inno Setup. GitHub's current `windows-latest` image includes both Inno Setup and WiX, but Inno Setup is the smaller fit for one executable plus adjacent DLLs. It provides the GPLv3 license page, install-directory and Start Menu pages, per-user installation, shortcuts, and an uninstaller without MSI component bookkeeping.

The packaging script locates `ISCC.exe`, prints its path and version, and fails if it is absent. This is an intentional check against runner-image drift. The current runner inventory is documented at <https://github.com/actions/runner-images/blob/main/images/windows/Windows2025-Readme.md>.

The `.kinewright` file association is deferred. The application does not yet accept a project path on its command line, so registering `%1` would create a shortcut that cannot open the selected project. Add the association after that CLI contract exists.

## Cut a release

1. Update `[workspace.package].version` in the root `Cargo.toml`. All package versions stay inherited from the workspace root.
2. Run the normal CI checks and merge the release commit.
3. Create and push the matching tag. The workflow rejects a tag that does not exactly match the workspace version.

```powershell
git tag v0.1.0
git push origin v0.1.0
```

4. Open the `Release` workflow run. Download `Kinewright-0.1.0-windows-x64` from the run summary if needed.
5. After the jobs succeed, verify the GitHub Release contains:

   - `Kinewright-0.1.0-windows-x64-setup.exe`
   - `Kinewright-0.1.0-windows-x64-setup.exe.sha256`
   - `Kinewright-0.1.0-linux-x64.tar.gz`
   - `Kinewright-0.1.0-linux-x64.tar.gz.sha256`

The installer is currently unsigned. Windows SmartScreen may warn until a code-signing certificate is wired into the workflow. Signing is not required to build or install the artifact.

## What is packaged

`scripts/package-windows.ps1` stages:

- `target/release/kinewright-app.exe` as `Kinewright.exe`;
- every shared DLL from the pinned `third_party/ffmpeg/bin` build, beside the executable;
- the recording-only CLI from `third_party/ffmpeg-recorder/bin`;
- the Kinewright GPLv3 license;
- the FFmpeg license, build metadata when present, attribution, and source-availability links.

Windows searches an unpackaged desktop application's executable directory when resolving its DLL imports. Keeping the FFmpeg DLLs beside `Kinewright.exe` therefore avoids a machine-level `PATH` or FFmpeg installation. See Microsoft's [dynamic-link library search order](https://learn.microsoft.com/en-us/windows/win32/dlls/dynamic-link-library-search-order).

The release build enables the MSVC static C runtime with `-C target-feature=+crt-static`, reducing clean-machine runtime dependencies. The workflow also prints `dumpbin /dependents` output for the executable in the build log.

## Local installer build

Use a separate release checkout or worktree with the prerequisites in
[Building Kinewright](BUILDING.md). Provision its owned source-build profiles:

```powershell
.\scripts\prepare-ffmpeg-windows.ps1
.\scripts\setup-ffmpeg.ps1 -NoBinaryCache
python scripts/build-ffmpeg.py --profile testgen --no-binary-cache

cargo test --workspace --locked
$env:RUSTFLAGS = '-C target-feature=+crt-static'
cargo build --package kinewright-app --release --locked
.\scripts\package-windows.ps1 -Version 0.1.0 -NoBinaryCache
.\scripts\test-windows-bundle.ps1 -BundleDir .\dist\windows-x64
Get-FileHash .\dist\installer\Kinewright-0.1.0-windows-x64-setup.exe -Algorithm SHA256
```

Inno Setup 6 or 7 is required locally. Its own installer supports `/PORTABLE=1`, so it can be installed into a worktree-local tools directory without an uninstall entry. Pass its compiler explicitly when it is not on `PATH`:

```powershell
.\scripts\package-windows.ps1 -Version 0.1.0 -NoBinaryCache -IsccPath .\.tools\innosetup\ISCC.exe
```

If local policy prevents running Inno Setup, stage and smoke-test the bundle without compiling the installer. The tag workflow remains the canonical installer builder.

```powershell
.\scripts\package-windows.ps1 -Version 0.1.0 -NoBinaryCache -StageOnly
.\scripts\test-windows-bundle.ps1 -BundleDir .\dist\windows-x64
```

## Linux tarball

`scripts/package-linux.sh` stages:

- `target/release/kinewright-app` as `Kinewright`;
- the recording-only CLI as `ffmpeg`;
- the libav/libsw shared libraries under `lib/`;
- the Kinewright GPLv3 license, FFmpeg license, font licenses, a `.desktop` file, and the app icon.

`patchelf` sets `RPATH` to `$ORIGIN/lib` on the executable and FFmpeg CLI so a clean machine does not need FFmpeg on `PATH` or `LD_LIBRARY_PATH`.

### Local tarball build

```bash
source ./scripts/setup-ffmpeg.sh --no-binary-cache
python3 scripts/build-ffmpeg.py --profile testgen --no-binary-cache
cargo test --workspace --locked
cargo build --package kinewright-app --release --locked
./scripts/package-linux.sh --version 0.1.0 --no-binary-cache
./scripts/test-linux-bundle.sh --bundle-dir ./dist/linux-x64
sha256sum ./dist/tarball/Kinewright-0.1.0-linux-x64.tar.gz
```

Stage without creating the tarball:

```bash
./scripts/package-linux.sh --version 0.1.0 --no-binary-cache --stage-only
./scripts/test-linux-bundle.sh --bundle-dir ./dist/linux-x64
```
