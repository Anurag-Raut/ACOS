#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
OUT="${1:-$ROOT/fixtures/build/media}"
OUT="${OUT%/}"

if ! command -v ffmpeg >/dev/null 2>&1; then
    echo "gen-media-fixtures: ffmpeg not found; media-playback-probe assets are not generated" >&2
    exit 3
fi

ENCODERS="$(ffmpeg -hide_banner -encoders 2>/dev/null || true)"
for enc in libx264 aac pcm_s16le; do
    if ! awk -v e="$enc" '$2==e{f=1} END{exit !f}' <<<"$ENCODERS"; then
        echo "gen-media-fixtures: this ffmpeg has no $enc encoder; install an ffmpeg build with libx264 and aac" >&2
        exit 4
    fi
done

mkdir -p "$(dirname "$OUT")"
STAGE="$(mktemp -d "$OUT.staging.XXXXXX")"
trap 'rm -rf "$STAGE"' EXIT

ffmpeg -nostdin -loglevel error -y \
    -f lavfi -i "sine=frequency=440:sample_rate=44100:duration=2" \
    -ac 1 -c:a pcm_s16le "$STAGE/sample.wav"

ffmpeg -nostdin -loglevel error -y \
    -f lavfi -i "sine=frequency=440:sample_rate=22050:duration=2" \
    -ac 2 -c:a pcm_s16le "$STAGE/stereo.wav"

ffmpeg -nostdin -loglevel error -y \
    -f lavfi -i "sine=frequency=440:sample_rate=44100:duration=0.25" \
    -ac 1 -c:a pcm_s16le "$STAGE/short.wav"

ffmpeg -nostdin -loglevel error -y \
    -f lavfi -i "sine=frequency=440:sample_rate=44100:duration=2" \
    -ac 1 -c:a aac -b:a 64k -f adts "$STAGE/sample.aac"

ffmpeg -nostdin -loglevel error -y \
    -f lavfi -i "testsrc=size=64x64:rate=10:duration=2" \
    -c:v libx264 -profile:v baseline -pix_fmt yuv420p -g 5 -bf 0 -x264-params "repeat-headers=1:aud=0" \
    -bsf:v h264_mp4toannexb -f h264 "$STAGE/sample.h264"

ffmpeg -nostdin -loglevel error -y \
    -f lavfi -i "testsrc=size=64x64:rate=10:duration=2" \
    -f lavfi -i "sine=frequency=440:sample_rate=44100:duration=2" \
    -c:v libx264 -profile:v baseline -pix_fmt yuv420p -g 5 -bf 0 \
    -c:a aac -b:a 64k -ac 1 -shortest -movflags +faststart "$STAGE/sample.mp4"

ffmpeg -nostdin -loglevel error -y \
    -f lavfi -i "testsrc=size=64x64:rate=10:duration=2" \
    -c:v libx264 -profile:v baseline -pix_fmt yuv420p -g 5 -bf 0 \
    -movflags +faststart "$STAGE/video-only.mp4"

for f in sample.wav stereo.wav short.wav sample.aac sample.h264 sample.mp4 video-only.mp4; do
    [ -s "$STAGE/$f" ] || { echo "gen-media-fixtures: $f was not generated" >&2; exit 4; }
done

rm -rf "$OUT"
mv "$STAGE" "$OUT"
trap - EXIT

echo "gen-media-fixtures: $(ls "$OUT" | tr '\n' ' ')-> $OUT"
