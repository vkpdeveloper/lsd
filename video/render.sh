#!/usr/bin/env bash
# ./render.sh  -> out/lsd-launch.mp4: the music, brought to -14 LUFS, under the picture.
set -euo pipefail
cd "$(dirname "$0")"
mkdir -p out
.venv/bin/python gen_music.py
# One fixed gain to reach -14 LUFS, so the quiet opening stays quiet.
LUFS=$(ffmpeg -hide_banner -nostats -i public/music_raw.wav -af ebur128 -f null - 2>&1 | awk '/I:/ {v=$2} END {print v}')
GAIN=$(awk -v l="$LUFS" 'BEGIN {printf "%.2f", -14 - l}')
ffmpeg -v error -y -i public/music_raw.wav -af "volume=${GAIN}dB,alimiter=limit=0.89:level=false" -ar 48000 public/music.wav
bunx remotion render src/index.ts LsdTrip out/silent.mp4 --concurrency="${CONCURRENCY:-4}" --crf=16 --muted --log=error
ffmpeg -v error -y -i out/silent.mp4 -i public/music.wav -map 0:v -map 1:a -c:v copy -c:a aac -b:a 256k -shortest -movflags +faststart out/lsd-launch.mp4
ffmpeg -v error -y -i public/music.wav -lavfi showspectrumpic=s=1600x500:legend=1:scale=log out/spectrum.png
echo "out/lsd-launch.mp4 (music was ${LUFS} LUFS, moved ${GAIN} dB)"
