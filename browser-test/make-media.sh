#!/usr/bin/env bash
# Generates H.264 + AAC test files for the browser harness.
#   moov-end.mp4   index (moov box) after the media data, ffmpeg's default.
#                  The player must fetch a tail range to find frame offsets.
#   faststart.mp4  index at the front (-movflags +faststart).
# Both are 30 s, 1280x720, 30 fps, one keyframe per second, with a visible
# clock so frames are distinguishable.
set -euo pipefail
out="${1:-$(dirname "$0")/media}"
mkdir -p "$out"
common=(-hide_banner -loglevel error -y
  -f lavfi -i "testsrc2=size=1280x720:rate=30:duration=30"
  -f lavfi -i "sine=frequency=440:duration=30"
  -c:v libx264 -profile:v main -pix_fmt yuv420p -g 30 -b:v 2M
  -c:a aac -b:a 128k -shortest)
[ -f "$out/moov-end.mp4" ]  || ffmpeg "${common[@]}" "$out/moov-end.mp4"
[ -f "$out/faststart.mp4" ] || ffmpeg "${common[@]}" -movflags +faststart "$out/faststart.mp4"
ls -l "$out"
