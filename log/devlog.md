# Devlog

Append-only. One entry per session: date, what changed, what's next.

## 2026-12-10

- Started the repo: workspace, conventions, CI. Plan in `plan/build-plan.md`.
- Design: Claude Design canvas with 9 screens; tokens and anti-slop rules in docs/design.md; usability check in docs/usability-check.md.
- Engine: vendored TestDisk 7.3-dev C (442 files), oopsie_carve shim drives PhotoRec passes over a Rust-read disk with writes refused; byte-exact carve test passes.
- Recovery: safe-copy imager (`image.rs`: copy, trim, scrape, retry; GNU ddrescue mapfile format, atomic saves, resume, 288-cell card map) and lost-volume finder with guarded MBR repair (`partition.rs`). Fault-injecting source and fuzz tests.
