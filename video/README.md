# lsd launch video

The 20 second launch video, made in code: Remotion draws the picture and
`gen_music.py` writes the music. It needs bun, Python 3 and ffmpeg.

```sh
bun install
python3 -m venv .venv && .venv/bin/pip install numpy scipy
./render.sh        # writes out/lsd-launch.mp4
```

The scenes and their timing are in `src/Video.tsx` and `src/timeline.json`.
The terminal on screen is the website's copy of lsd (`web/src/lsd`), so a
change there shows up in the next render.
