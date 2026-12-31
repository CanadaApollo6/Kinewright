# Intel UHD playback in the Blood editor

**Intel submitted every picture on the 65.68-second cut at 25 fps.** The editor submitted the first picture of the Helen Hill project before Play. It then submitted all 1,641 remaining pictures, including all 100 in the guest title. The first new picture took 48.8 ms.

After the first second, Intel’s longest interval between pictures was 55.4 ms. The virtual audio clock never led a submission by a frame. The median offset from the schedule was 10.6 ms over the first 100 submissions and 10.2 ms over the last 100.

## Full cut

One run per renderer. For the repeated comparison, see the short trials below.

| 65.68-second cut | Intel UHD | Software |
| --- | ---: | ---: |
| New pictures out of 1,641 | 1,641 | 1,637 |
| Play to first new picture, ms | 48.8 | 118.5 |
| Median submission offset, ms | 10.7 | 33.7 |
| Average deviation from 40 ms | 4.64 | 3.84 |
| 95th percentile gap, ms | 46.9 | 48.4 |
| Longest gap, ms | 55.4 | 99.1 |
| Gaps over 60 ms | 0 | 12 |
| Submissions behind audio | 0 | 57 |

Software missed positions 1, 415, 1,145 and 1,146. All 12 launches recorded one reader seek each, zero synchronous fallback frames and zero full-frame readbacks or uploads between Kinewright and Blood.

We also timed the window updates that reached Weston. The longest gap was 52.5 ms on Intel and 99.8 ms in software. Each run’s count of gaps over 60 ms matched the player’s count. A window update can include just the controls, so this check cannot establish when a particular picture appeared.

## Five pairs of short runs

Each cell gives the median of five runs and the range in parentheses. Each run covers the first 14 seconds of the same cut.

| 14-second trials | Intel UHD | Software |
| --- | ---: | ---: |
| Open to Play, ms | 1404 (1376 to 1417) | 796 (751 to 839) |
| Play to first new picture, ms | 49.4 (48.9 to 50.0) | 120.4 (112.1 to 121.8) |
| New pictures out of 349 | 349 every run | 348 every run |
| Median submission offset, ms | 12.9 (11.8 to 13.3) | 34.5 (33.0 to 35.6) |
| Average deviation from 40 ms | 4.76 (4.59 to 4.91) | 3.71 (3.36 to 4.31) |
| 95th percentile gap, ms | 47.3 (46.7 to 47.8) | 48.4 (48.0 to 49.2) |
| Longest gap, ms | 54.1 (51.7 to 56.8) | 58.2 (57.4 to 80.4) |
| Gaps over 60 ms | 0 every run | 0 (0 to 4) |
| Submissions behind audio | 0 every run | 14 (12 to 26) |
| Player CPU, % of one core | 88.7 (83.6 to 94.9) | 142.0 (139.0 to 147.0) |

With a fresh cache, Intel took about 0.6 seconds longer to open the project and start playback. Once the player issued Play, Intel submitted the first new picture about 71 ms sooner. Software skipped picture 1 in every short run.

Intel kept the average rate at 25 fps, but the intervals followed a four-picture rhythm. Grouped by position in that cycle, the full run averaged 42.2, 42.7, 42.6 and 32.5 ms. All five short runs showed the same shorter fourth interval. Software stayed closer to 40 ms on average, even though its largest gaps were longer.

The next timing experiment should test whether a minimum interval between submissions smooths out the short gaps without adding a full frame of delay.

## What the test measured

The [release build](../README.md) at `531d2f77` opened the [same standalone cut](deadlines.md#how-to-reproduce) in the Blood editor. The project has 29 clips across six tracks at 960 × 640. Smear decoded H.264 on the CPU in both configurations. Kinewright composited the timeline and Blood sampled its SDR texture on the same Vulkan device. The window used the [panel cache](../painter.rs#L128) in both cases. Only the software renderer used [frame deadlines](../bridge.rs#L156), so the results compare the two playback defaults. We did not measure the GPU’s contribution separately.

All 12 runs used the same project and the same five binaries. We verified the hashes of the Blood executable, player library, Smear worker and two media helpers inside the sandbox at each launch. The player library’s SHA-256 starts with `74e37f2cef80`.

We ran the full cut on Intel, then five short pairs with software first in each pair, then the full cut in software. Each launch used a fresh home and cache. After detecting the first submission and checking the binaries, the local test harness waited 16 seconds in short trials and 67 seconds in full trials before closing the window. The harness and its Weston module are specific to this machine and are outside the repository.

The [CSV](intel.csv) summarizes runs validated with the [playback checks](playback.py#L32). Each row counts the first submission of each new timeline position from Play until the end of the 14-second or 65.68-second window. We counted new positions from startup and excluded position zero. A gap spans successive distinct positions, including jumps, beginning at position 25. The mean error averages the absolute difference from 40 ms. Percentiles use nearest rank.

- The [open timer](../bridge.rs#L96) starts inside the player. It excludes process and compositor startup. The first new picture timer starts at Play.
- Offset is elapsed time since Play minus the picture number times 40 ms. The start and end offsets are medians for the first and last 100 submissions from position 25.
- `audio_ahead` counts [submissions](../bridge.rs#L305) from position 25 where the virtual audio clock was at least one frame ahead of the picture.
- `buffer_updates` counts all Weston redraws that saw at least one new buffer attachment. The `window_` columns use intervals between those redraws. Weston has its own clock. We took the second update after launch as its reference, following a startup gap of over 500 ms in every run. For the short runs we counted gaps with both updates in seconds 1 to 14 after that reference. For the full cut we used seconds 1 to 65.68.
- `run_render_ms` is the change in the player’s i915 render-engine counter between samples shortly after the first submission and before closing the window. It includes redraws outside the scoring window.
- CPU use is the player process’s average since launch, sampled with `ps` just before close. One full core is 100%. It includes startup and excludes the separate Smear worker, media helpers and compositor.
- The four phase columns group intervals between consecutive pictures by the ending picture number modulo four. For example, phase zero contains the intervals ending at pictures 28, 32 and 36.

## Isolated display

We used a private 1,240 × 820 Weston 15.0.1 headless output at 60 Hz with the kiosk shell and a virtual PipeWire sink. Weston used Mesa Intel GL in both cases. The player used Intel Vulkan on Raptor Lake-P integrated graphics or Mesa lavapipe with two raster threads. The host used an i7-13620H and Mesa 26.2.7. Each trial ran in its own sandbox with a private runtime directory, temporary filesystems, a shared 3 GiB memory limit and a timeout. The only graphics device inside was the Intel render node. The test had no display control devices, NVIDIA devices or access to the desktop’s Wayland or X11 sockets.

Two display setups failed before measurement. Xvfb lacked DRI3 for Intel Vulkan. On stock headless Weston, the first picture appeared and playback stalled. The Wayland trace showed a requested commit time about 24 seconds ahead of the preceding presentation. On this host, the monotonic and raw monotonic clocks differed by 23.76 seconds. That discrepancy is consistent with a clock mismatch. With the optional `wp_commit_timing_manager_v1` protocol disabled in the private test compositor, the same player advanced. All measured runs used this setting. We left the system compositor and graphics drivers unchanged.

We measured the release player on this isolated Wayland output. Hyprland, NVIDIA, physical scanout and audible sync remain untested.
