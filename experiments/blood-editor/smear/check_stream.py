"""Check the Blood playback worker against FFmpeg, including backward seeks."""

import argparse
from hashlib import sha256
import json
from pathlib import Path
import struct
import subprocess

TARGET = Path(__file__).resolve().parents[3] / "target"
HEADER = struct.Struct("<QqQQ")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("clip", type=Path, nargs="?", default=TARGET / "title-shots/moving/source.mp4")
    parser.add_argument("--threads", type=int, default=4, choices=range(1, 17))
    parser.add_argument("--release", action="store_true", help="check the release build's worker")
    args = parser.parse_args()
    profile = "release" if args.release else "debug"
    worker_path = TARGET / "blood-editor/cargo" / profile / "kinewright-smear"
    video = json.loads(subprocess.check_output([
        "ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries",
        "stream=width,height,time_base,pix_fmt,has_b_frames,codec_name:packet=pos,pts,flags",
        "-of", "json", args.clip,
    ]))
    stream, = video["streams"]
    packets = video["packets"]
    width, height = stream["width"], stream["height"]
    num, scale = map(int, stream["time_base"].split("/"))
    if (stream["codec_name"], stream["pix_fmt"], stream["has_b_frames"], num) != ("h264", "yuv420p", 0, 1):
        parser.error("expected 8-bit YUV420 H.264 without B-frames, time base 1/N")
    keys = [i for i, packet in enumerate(packets) if "K" in packet["flags"]]
    if not keys or keys[0] != 0 or width % 2 or height % 2:
        parser.error("expected even dimensions and an initial key frame")

    size = width * height * 3 // 2
    hashes = []
    command = [
        "ffmpeg", "-nostdin", "-v", "error", "-noautorotate", "-i", args.clip, "-map", "0:v:0",
        "-fps_mode", "passthrough", "-pix_fmt", "yuv420p", "-threads:v", "1", "-f", "rawvideo", "-",
    ]
    with subprocess.Popen(command, stdout=subprocess.PIPE) as reference:
        for index in range(len(packets)):
            frame = reference.stdout.read(size)
            if len(frame) != size:
                raise ValueError(f"FFmpeg ended early at frame {index}")
            hashes.append(sha256(frame).digest())
        if reference.stdout.read(1) or reference.wait():
            raise ValueError("FFmpeg frame count or exit status disagrees")

    with subprocess.Popen([worker_path, args.clip, str(args.threads)],
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE) as worker:
        for turn, start in enumerate((0, keys[-1], keys[len(keys) // 2], 0)):
            end = min(start + 32, len(packets)) if turn else len(packets)
            for index in range(start, end):
                offset = int(packets[index]["pos"]) if index == start else -1
                worker.stdin.write(struct.pack("<q", offset))
                worker.stdin.flush()
                expected = HEADER.pack(scale, packets[index]["pts"], width, height)
                if worker.stdout.read(HEADER.size) != expected:
                    raise ValueError(f"Smear timestamp or shape mismatch at frame {index}")
                if sha256(worker.stdout.read(size)).digest() != hashes[index]:
                    raise ValueError(f"Smear pixel mismatch at frame {index}")
            print(f"{end - start} frames matched from frame {start}")
        worker.stdin.close()
        if worker.stdout.read(1) or worker.wait():
            raise ValueError("unexpected Smear output or exit status")


if __name__ == "__main__":
    main()
