Kinewright and bundled native software licensing
===============================================

Kinewright
--------

Kinewright is licensed under the GNU General Public License, version 3 only
(GPL-3.0-only). The complete license text is installed beside this file as
Kinewright-GPL-3.0.txt.

Project and corresponding source:
https://github.com/CanadaApollo6/Kinewright

FFmpeg
------

This Linux bundle includes the shared libraries and CLI from the pinned
FFmpeg 8.0 x86_64 Linux GPL shared build (BtbN linux64 gpl-shared, published
as mifi/ffmpeg-builds 8.0-1). This GPL-enabled build is used deliberately
because Kinewright is GPLv3 software.

Exact binary build and build-provider source:
https://github.com/mifi/ffmpeg-builds/releases/tag/8.0-1
https://github.com/BtbN/FFmpeg-Builds

FFmpeg upstream source and licensing information:
https://ffmpeg.org/download.html#get-sources
https://ffmpeg.org/legal.html

The FFmpeg license text shipped by the pinned build is installed beside this
file as FFmpeg-GPL.txt. FFmpeg is a trademark of Fabrice Bellard, originator of
the FFmpeg project.

Local speech recognition
------------------------

This package includes an isolated Cohere Transcribe 2 runtime (cohere_v2_c)
built from pinned CrispASR, ggml, and llamafile_sgemm sources under the MIT
license, together with the Khronos Vulkan ICD loader (libvulkan.so.1,
Apache-2.0) so CPU-only Linux systems without a host Vulkan loader can start.
The complete licenses and source pins are in cohere-v2/ beside this file.
Cohere Transcribe 2 (2B) and Cohere Transcribe 2 Nano (456M) GGUF weights are
downloaded separately under Apache-2.0; see Cohere-models-NOTICE.txt.

This package also includes NVIDIA NeMo-Speech.cpp v0.3.0, built from pinned
source under Apache-2.0, for additional European language hints. The complete
licence and upstream third-party notices are in nemo-speech/ beside this file.
Source: https://github.com/NVIDIA/NeMo-Speech.cpp

The NVIDIA Nemotron and Parakeet weights are downloaded separately.
See NVIDIA-models-NOTICE.txt for the pinned model sources and attribution.

Embedded fonts
--------------

The Kinewright interface embeds Inter from The Inter Project Authors.
The Studio clock and timestamps use Kinewright Time, a subset of Inter
Medium with tabular digits.
Inter is licensed under the SIL Open Font License, Version 1.1. The complete
license text is installed beside this file as Inter-OFL.txt.

Project source:
https://github.com/rsms/inter

Editor timecodes and machine-readable data use JetBrains Mono Variable from
The JetBrains Mono Project Authors. JetBrains Mono is licensed under the SIL Open
Font License, Version 1.1. The complete license text is installed beside this
file as JetBrains-Mono-OFL.txt.

Project source:
https://github.com/JetBrains/JetBrainsMono

Kinewright's SVG interface icons are original project assets and are covered by
Kinewright's GPL-3.0-only license.
