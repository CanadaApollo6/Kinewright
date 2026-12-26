# Compare SDR output across CC8 changes

Use a Linux checkout with the [build dependencies and testgen tools](../docs/BUILDING.md)
already provisioned, Python 3 and `taskset`. Run from the repository root.
On a shared host, use the same build wrapper for each Python command.

Capture once on a clean pre-HDR checkout. Capture and comparison check
the reference's Rust sources, fixtures and build inputs against `8b06add8`
(base `d33cf274` plus the tests). Keep both commits and the capture revision
in the local Git history. Use the local lavapipe ICD path.

```sh
source ./scripts/setup-ffmpeg.sh
export VK_DRIVER_FILES=/usr/share/vulkan/icd.d/lvp_icd.json
export VK_ICD_FILENAMES="$VK_DRIVER_FILES"
baseline="$PWD/target/w3/sdr-lavapipe"
python3 scripts/cc8_sdr.py capture "$baseline"
python3 scripts/cc8_sdr.py compare "$baseline"
```

In the candidate checkout, keep the same environment and use the **original
absolute path** for `baseline`.

```sh
source ./scripts/setup-ffmpeg.sh
python3 scripts/cc8_sdr.py compare "$baseline"
```

For a separate hardware run, point both ICD variables at that driver's JSON
and add `--adapter hardware` to both actions. Use a new baseline path.
Both runs use headless Vulkan and decode audio into memory. The test processes
run on one CPU to keep x264's production thread count fixed.

Capture refuses an existing directory. Compare writes a fresh
`target/w3/compare-*` directory. Inspect its Cargo logs and `manifest.json`
for the revision, environment, case list, streams and file hashes. A missing
capture, failed render, environment change or byte difference fails the command.
The first differing offset is zero-based.

Each numbered v4 project uses paths relative to `files/`. Its
`<project>-<frame>/` directories hold working RGBA f16 LE, monitor RGBA8,
delivery RGBA64LE and SDR scopes. Projects 00–07 use MO2's Normal timelines
with generated BT.709 footage and sound. Project 08 adds CC6 matte grades,
a warm LUT, a screen-blended still and a multiply-blended freeze. The sampled
frames bracket LUT and clip enable keys. Its four full H.264/AAC exports
cover 8 and 10 bits with loudness normalization off and on.
