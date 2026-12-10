# Devlog

Append-only. One entry per session: date, what changed, what's next.

## 2026-12-10

- Started the repo: workspace, conventions, CI. Plan in `plan/build-plan.md`.
- Design: Claude Design canvas with 9 screens; tokens and anti-slop rules in docs/design.md; usability check in docs/usability-check.md.
- Engine: vendored TestDisk 7.3-dev C (442 files), oopsie_carve shim drives PhotoRec passes over a Rust-read disk with writes refused; byte-exact carve test passes.
- Recovery: safe-copy imager (`image.rs`: copy, trim, scrape, retry; GNU ddrescue mapfile format, atomic saves, resume, 288-cell card map) and lost-volume finder with guarded MBR repair (`partition.rs`). Fault-injecting source and fuzz tests.
- Named-file recovery: hand-written readers for MBR/GPT and whole-disk volumes, FAT12/16/32 (long names, deleted entries and folders), exFAT (entry sets, NoFatChain) and NTFS (every MFT record with fixups, resident data mapped to disk). Orphan-folder search brings back `DCIM/100CANON` after a quick format. Round-trip tests with fatfs, hand-built exFAT and NTFS images, and a real macOS exFAT image; fuzz-style tests for mangled input. Next: wire `scan_names` into the scan pipeline and the CLI.
- UI: ui-kit (tokens, system font through variable axes, drawn card and card map, widgets with accessibility labels) and all screens in egui 0.38, rendered headless by egui_kittest for review.
- Previews: `oopsie_recovery::preview::inspect` checks a found file (verdict with a plain reason), reads camera, lens, time and size from EXIF, and writes a 320 px JPEG thumbnail. RAW files use their embedded previews (about 3 to 5 ms for a 25 MB file, 48 ms when only a full-size preview exists); videos, HEIC, PDF and zip-based files get structural checks; macOS falls back to Quick Look. Next: wire it into the scan's checking stage.
- Added cargo xtask bundle (ad-hoc signed Oopsie.app with usage strings) and cargo xtask copy-lint (in CI).
- Open-source survey, README with screenshots, and a tag-triggered release workflow that only makes drafts.
- App icon added: Oopsie.icns in the bundle, window icon on every system, and the icon embedded in the Windows executable.
- macOS password prompt now names Oopsie: the app asks Authorization Services for the read-only right with its own prompt, then hands it to authopen with -extauth. Permission screen preview redrawn to match.
- Added a "Some photos are missing" answer to What happened; minimum window height 700.
- Folder search after a format now covers only the first 2 GB of the data area (millions of tiny reads made large cards sit at 0%); the scan screen names the first stage; card size unit sits on the number's baseline.
- The deep search now marks sectors that look like folders as it reads, and a naming pass afterwards uses those marks, so camera folders anywhere on a large card get their names back without probing every free cluster. The first pass shows a moving bar instead of sitting at 0%. Results start with nothing chosen: click photos, choose a day, or choose all that open fine.
- Videos read straight from the drive get their opening frame as a thumbnail (a sparse stand-in with the start and end, trimmed by avconvert, pictured by Quick Look). Hovering a thumbnail shows Look (or press Space) to open it in Quick Look. Quitting mid-scan no longer waits for queued checks: the worker is ended at once, thumbnailers stop, and the scan's working folder is removed; old folders are cleaned at start.
- The deep search no longer writes found files to disk on macOS and Linux: the shim redirects PhotoRec's handle to a stream whose writes are dropped and whose reads come from the source through the file's location list. Carved files are checked from the source. Checked: 291 carved 11 MB photos and an 86 MB MP4 match byte for byte, with thumbnails, and nothing lands in the staging folder. Scan folders now record their owner process, and startup removes folders whose owner has gone.
- Space looks closer (Quick Look) at the photo under the mouse, or the one clicked last; the Look button is gone.
- Released v0.1.0 (notarised Mac build added by hand). The release workflow no longer builds for Mac, since that build must be signed and notarised locally.
- Results hide files still on the card (not deleted) by default; a link shows them.
- Lost CR3s get the camera's own name (e.g. 2I8A1195.CR3) by learning where the camera keeps its count from named photos on the same drive. Works on EOS R6 Mark III; EOS R5 keeps its count in the timed-metadata track, not yet read.
- v0.2.0: EOS R5 numbering from the CR3 timed-metadata track; byte-by-byte scan for JPEGs partway through a block (raw previews whose file start was lost); split-JPEG repair by gap carving with restart-marker checks; the engine now keeps damaged files so they can be repaired or shown under "Might not open".
