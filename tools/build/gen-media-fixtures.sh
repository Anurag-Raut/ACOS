#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
OUT="${1:-$ROOT/fixtures/build/media}"

if ! command -v ffmpeg >/dev/null 2>&1; then
    echo "gen-media-fixtures: ffmpeg not found; media-playback-probe assets are not generated" >&2
    exit 3
fi

mkdir -p "$OUT"
rm -f "$OUT"/sample.* "$OUT"/video-only.mp4

ffmpeg -nostdin -loglevel error -y \
    -f lavfi -i "sine=frequency=440:sample_rate=44100:duration=2" \
    -ac 1 -c:a pcm_s16le "$OUT/sample.wav"

ffmpeg -nostdin -loglevel error -y \
    -f lavfi -i "sine=frequency=440:sample_rate=44100:duration=2" \
    -ac 1 -c:a aac -b:a 64k -f adts "$OUT/sample.aac"

ffmpeg -nostdin -loglevel error -y \
    -f lavfi -i "testsrc=size=64x64:rate=10:duration=2" \
    -c:v libx264 -profile:v baseline -pix_fmt yuv420p -g 5 -bf 0 -x264-params "repeat-headers=1:aud=0" \
    -bsf:v h264_mp4toannexb -f h264 "$OUT/sample.h264"

ffmpeg -nostdin -loglevel error -y \
    -f lavfi -i "testsrc=size=64x64:rate=10:duration=2" \
    -f lavfi -i "sine=frequency=440:sample_rate=44100:duration=2" \
    -c:v libx264 -profile:v baseline -pix_fmt yuv420p -g 5 -bf 0 \
    -c:a aac -b:a 64k -ac 1 -shortest -movflags +faststart "$OUT/sample.mp4"

ffmpeg -nostdin -loglevel error -y \
    -f lavfi -i "testsrc=size=64x64:rate=10:duration=2" \
    -c:v libx264 -profile:v baseline -pix_fmt yuv420p -g 5 -bf 0 \
    -movflags +faststart "$OUT/video-only.mp4"

echo "gen-media-fixtures: $(ls "$OUT" | tr '\n' ' ')-> $OUT"
