# Devlog

Append-only. One entry per session: date, what changed, what's next.

## 2026-12-10

- Started the repo: workspace, conventions, CI. Plan in `plan/build-plan.md`.
- Design: Claude Design canvas with 9 screens; tokens and anti-slop rules in docs/design.md; usability check in docs/usability-check.md.
- Engine: vendored TestDisk 7.3-dev C (442 files), oopsie_carve shim drives PhotoRec passes over a Rust-read disk with writes refused; byte-exact carve test passes.
- Previews: `oopsie_recovery::preview::inspect` checks a found file (verdict with a plain reason), reads camera, lens, time and size from EXIF, and writes a 320 px JPEG thumbnail. RAW files use their embedded previews (about 3 to 5 ms for a 25 MB file, 48 ms when only a full-size preview exists); videos, HEIC, PDF and zip-based files get structural checks; macOS falls back to Quick Look. Next: wire it into the scan's checking stage.
