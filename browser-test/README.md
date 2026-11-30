# Browser playback check

Plays H.264/AAC MP4 files through `axum-range` in a real Chromium-family
browser and checks that playback works from the start and after seeking.
This is the end-to-end safety net for refactoring: the Rust characterization
test (`tests/characterization.rs`) pins the exact bytes on the wire, and this
harness confirms a real media player is still happy with them.

## What it covers

- Two MP4 layouts: `moov-end.mp4` keeps the index (`moov` box) after the
  media data, so the player has to fetch a tail range before it can find any
  frame; `faststart.mp4` has the index up front.
- Two server wirings: `KnownSize::file` and `KnownSize::file_blocks` with a
  1 MiB block length.
- For each: load metadata, play from 0 s, then seek to 10, 25, 3, 28.5 and
  15 s. After every seek, playback must advance at least 0.9 s from the new
  position with frames decoded and a non-blank picture.
- Every media request is checked: a 206 must carry a valid `Content-Range`
  matching the requested start and the bytes received.

## Running

Needs Rust, Node 18+, and ffmpeg with libx264.

```sh
cd browser-test
npm install && npx playwright install chromium   # once
./make-media.sh                                  # once
cargo build --example media_server
node run.js                                      # bundled Chromium and Google Chrome
node run.js --browsers chromium                  # just one
node run.js --headed                             # visible window (use xvfb-run on a headless box)
```

The browser named `chrome` is your installed Google Chrome, which is the
closest match to what end users run. Exit status is non-zero on any failure,
and `report.json` holds every request and step.
