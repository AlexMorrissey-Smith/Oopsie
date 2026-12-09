# Oopsie — build plan (standalone, one shot)

## Context
Oopsie is a free GPL file-recovery app: TestDisk/PhotoRec power with a polished, calm UI. It ships standalone now; Alter integration comes later. So the recovery crate must be self-contained (no UI, no app dep), and the UI must use Alter's stack (egui/eframe 0.32.3, same token/widget conventions) so it can move across later. Toolchain is present: cargo/rustc 1.94, and Homebrew testdisk 7.2 (binaries only, used as a reference oracle).

Decisions already made:
- Repo: `github.com/AlexMorrissey-Smith/Oopsie`, **public**. Licence GPL-3.0-or-later (TestDisk is GPL-2.0+, so it's compatible; matches Alter).
- Engine linked by **FFI**: vendored TestDisk C, compiled with the `cc` crate from `build.rs`. No external photorec binary.
- UI: mock up first in **Claude Design** (Design artifact type, slug `bcd2878f-a88d-4094-a616-8e39d8a5fd8a`), following the frontend-design skill rules, then build it in egui.
- Commits are pushed to `main` at each milestone.

## Key research findings that shape the design
- PhotoRec has **no library API**. QPhotoRec compiles `photorec_C + file_C + base_C + fs_C` (no ncurses) and runs its own scan loop, a copy of `photorec_aux` in `qpsearch.cpp`. We do the same in a C shim. The engine uses global state, so **one carve per process**.
- `disk_t` is a struct of function pointers (`pread`, `pwrite`, …). We build a `disk_t` whose `pread` calls a Rust `BlockSource::read_at` and whose `pwrite` always fails. That gives one path for devices, images and E01, and guarantees reads only.
- Carved files must pass through a `FILE*` (the engine re-reads them to check and truncate). The shim writes each one to a **staging dir that is refused if it sits on the source volume**. On `file_finish` the shim reports extension, size and **byte runs** (`file_recovery.location`, the same data DFXML uses). Rust makes a thumbnail and verdict, then deletes the staged file. Recover later re-reads the byte runs from the source.
- TestDisk's undelete code is tangled with ncurses. Filesystem recovery is therefore **native Rust**, following TestDisk's approach:
  - FAT12/16/32 and exFAT deleted entries.
  - **Orphan-directory scan** (finds `.`/`..` directory clusters after a quick format, so camera cards get original names like `IMG_1234.CR3` back).
  - NTFS through the `ntfs` crate (MIT), walking MFT records that are no longer in use.
- Do **not** link The Sleuth Kit (its CPL/IPL licences are GPL-incompatible). Foremost, Scalpel and bulk_extractor: borrow ideas only. ddrescue: write our own Rust imager that uses ddrescue's mapfile format. Notes go in `docs/open-source-survey.md`.
- macOS raw access for dev builds: `/usr/libexec/authopen -stdoutpipe -o O_RDONLY /dev/rdiskN` hands back an fd (SCM_RIGHTS) after an admin prompt. No signing or root daemon needed. The app first triggers the TCC "Removable Volumes" prompt. SMAppService waits for signed release builds.
- Honest messaging:
  - Internal Apple-silicon/T2 SSDs are hardware-encrypted and TRIMmed, so carving them is pointless. For those disks, offer Trash, APFS local snapshots and backups instead.
  - Cards and USB drives are where recovery works.
  - A camera quick-format leaves data recoverable; a low-level format/SD erase does not.
- UI lessons from Disk Drill, EaseUS, Recoverit, R-Studio and others:
  - Volumes nested under their disks; one scan that escalates on its own.
  - Live results with "Browse now"; progress by data covered, not a jumping ETA.
  - A hard block on recovering to the source drive; recovery verdicts backed by evidence, not stars.
  - No paywall moment, no jargon, a receipt after recovery.

## Repo layout
```
Oopsie/
  Cargo.toml            workspace, edition 2024, GPL-3.0-or-later, Alter's lint set
                        (unsafe_code forbid except engine-sys + platform mods)
  rust-toolchain.toml rustfmt.toml clippy.toml deny.toml   copied from Alter
  AGENTS.md CLAUDE.md README.md LICENSE CONTRIBUTING.md log/devlog.md docs/
  vendor/testdisk/      pinned cgsecurity/testdisk master commit, needed C only, plus UPSTREAM.md
  vendor/{eframe,egui-wgpu,epaint,accesskit_consumer,wgpu-hal}/  copied from Alter with PATCHES.md
  crates/
    engine-sys/   oopsie-engine-sys: build.rs (cc), config.h per target, shim/carve.c, safe wrapper
    recovery/     oopsie-recovery: THE crate Alter will copy. No UI.
      source.rs   BlockSource trait (read_at only), ImageSource, DeviceSource, error counting
      drives.rs   enumeration + plain labels (diskutil -plist / lsblk -J / Win32), kind, TRIM/encryption flags
      platform/   macos authopen fd, linux pkexec, windows elevated reopen
      fs/         detect.rs, fat.rs, exfat.rs, ntfs.rs, orphan_dirs.rs
      carve.rs    runs a carve in a child process (host re-execs itself), JSON-lines events
      scan.rs     Scan job: quick then deep, pause/resume/cancel, events, auto-offer deep
      merge.rs    dedupe on first-byte offset; FS name wins, carve check wins
      preview.rs  JPEG/PNG/TIFF, RAW embedded-JPEG extraction (ported from Alter rawfmt/preview.rs),
                  video/doc thumbnails via qlmanage on macOS, metadata elsewhere
      verdict.rs  Opens fine / Partly damaged / Probably damaged / Not checked yet + reason
      exif.rs     nom-exif: camera, lens, capture date, file number
      recover.rs  byte runs to destination, same-volume block, free-space check, hash verify, receipt
      rename.rs   carved-file naming and date folders
      image.rs    ddrescue-style imager (copy, trim, scrape, retry) with GNU mapfile format
      partition.rs lost-partition finder (read-only); repair writes only after backup and confirm
      session.rs  save/load scans as JSON + thumb cache in app support dir
    ui-kit/       oopsie-ui-kit: Theme tokens, fonts (system SF like Alter), code-drawn icons, widgets.
                  Mirrors Alter ui-base API (theme::current, Segmented, IconButton, note) so screens port.
    ui/           oopsie-ui: screens + egui_kittest tests
  apps/oopsie/    desktop binary (also `--carve-worker` mode); apps/oopsie-cli/ for scripting + tests
  xtask/          `cargo xtask bundle` → Oopsie.app, Info.plist with usage strings, ad-hoc sign
  .github/workflows/ci.yml   fmt, clippy, test on macOS; build on Linux + Windows (x86_64-pc-windows-gnu)
```

## Usability bar: anyone can do it
Design target: a photographer with almost no technical knowledge, under stress. If a step needs a tech word, the step is wrong.
- **Guided path is the app.** One question per screen, one big obvious button, and a back button. Everything expert sits behind a single "More options" link that the main path never needs.
- **No jargon on the main path.** Never show "file system", "partition", "carving", "sector", "exFAT", "quick/deep scan" or "/dev". Say "memory card", "USB drive", "this Mac". Each drive shows an icon, its name, its size and a picture of what it is ("Memory card, 64 GB").
- **Oopsie decides.** No scan-mode choice: it always looks for named files first, then digs deeper by itself. Photos and videos are pre-selected. If it can, it fills the destination for you: `Pictures/Recovered by Oopsie/<date>` on this Mac. It blocks the source drive with a plain reason.
- **Big default action:** "Get my photos back" saves everything that opens fine. Picking files by hand is optional.
- **Plain progress:** "Looking through your memory card. Found 1,204 photos so far." Show a percentage plus the drive map, not jargon. Say that it's safe to wait and that nothing on the card is changed.
- **Always say what to do next.** Every problem screen names one action:
  - Card unplugged: "Plug the card back in."
  - Failing drive: "Make a safe copy first", with one button.
  - Mac SSD with low chances: an honest explanation, then "Check Time Machine".
- **Recognisable results.** Big thumbnails grouped by day taken ("Saturday 14 March"), never `f1234567.jpg`. Damaged files sit in their own "Might not open" group.
- **Mistake-proof:**
  - Nothing ever writes to the card.
  - Partition repair lives only under More options, behind typed confirmation.
  - Quitting mid-scan asks first and keeps the scan so it can be resumed.
- **Permission prompts explained.** Before the macOS admin or Removable Volumes prompt, a screen explains in one sentence why it appears and what to click.
- **Check:** a non-technical walkthrough script in `docs/usability-check.md`. Every main-path screen is read aloud and checked for words a photographer wouldn't know. A word on the banned list fails an `xtask` copy lint, as Alter's `user_text` lint does.

## UI (Claude Design first, then egui)
- Design pass in a Design artifact. Token plan (to be confirmed in the design pass):
  - Structure: Alter's greys and sizes, so it feels at home in Alter.
  - Its own calm accent, avoiding Alter's purple and the AI-default clichés.
  - System SF type at Alter's weights 470/530/590.
- **The one memorable element: a live drive map.** A grid of the drive's surface fills as it is read; found files appear as marks; bad areas show red. The same map is reused for imaging.
- Screens (guided, one decision each):
  1. **Start**:
     - "Where were your files?" Big drive tiles: memory cards first, then USB drives, then this Mac.
     - Honest chance line under each tile.
     - "Stop using this card until you're done" banner.
     - "Don't see your card?" help, with pictures of a card reader.
     - Then one triage question, "What happened?": deleted, formatted, card won't open, drive making noises. It only tunes the defaults.
  2. **Scanning**:
     - Drive map.
     - Live counts by type.
     - "% of drive checked".
     - Pause, Stop, and Browse now.
     - Read-error warning that leads to imaging.
  3. **Results**:
     - Sidebar views: Folders (names kept), Types, Timeline by capture date.
     - Grid and list.
     - Preview pane with EXIF and verdict.
     - Search and filters (type, size, date, verdict).
     - Footer with ticked count, total size and Recover.
  4. **Recover sheet**:
     - Destination, with the source volume blocked.
     - Free space.
     - Keep folders / sort by date / rename carved files.
     - Then a **receipt** listing what was saved, what failed and why, with Show in Finder.
  5. **Failing drive**: explanation, image-first flow on the drive map, and lab advice.
  6. **Advanced**: lost partitions (find and scan; repair behind typed confirmation with backup), and open a disk image.
- Copy rules (from Alter, plus the skill): sentence case, active verbs, no ellipses, no jargon without a one-line explanation, no paywall-style language.

## Milestones (each ends with tests green, devlog entry, commit, push)
1. **Scaffold**:
   - `git init`, workspace, conventions copied from Alter (adapted names), CI.
   - `gh repo create AlexMorrissey-Smith/Oopsie --public --source . --push`.
2. **Design**:
   - Claude Design artifact with all screens and tokens.
   - Record the final tokens in `docs/design.md` and `crates/ui-kit/src/theme.rs`.
3. **Engine**:
   - Vendor TestDisk; generate and commit `config.h` from a one-off `./configure` on macOS.
   - `build.rs` with `cc` and the shim carve loop.
   - Rust `disk_t` adapter, callbacks for progress, file found, cancel and pause.
   - Test: a synthetic image with generated JPEG/PNG/PDF files carves back byte-exact (hash compare).
4. **Recovery core**:
   - Sources, drive enumeration, authopen.
   - FAT/exFAT/NTFS undelete and orphan dirs; merge; scan job; sessions.
   - `oopsie-cli list|scan|recover`.
   - Tests use `fatfs` (MIT) to build FAT images in memory, write files, delete them and quick-format, then assert names and bytes come back. exFAT via `hdiutil`/`newfs_exfat` (macOS-only tests). NTFS via hand-built MFT record fixtures.
5. **Preview, verdict, recover, rename**: embedded-RAW previews, EXIF naming, recover with hash verify and receipt, same-volume block tests.
6. **App UI**:
   - ui-kit, all screens, carve worker re-exec.
   - `cargo xtask bundle`.
   - egui_kittest snapshot tests; screenshot review against the design.
7. **Failing drives and partitions**: imager with mapfile and a fault-injecting test source; failing-drive flow; lost-partition finder; repair with backup.
8. **Polish and release prep**:
   - `docs/open-source-survey.md`, README with screenshots, CI green on all three OSes.
   - Release workflow drafted; no public release is published without asking.

Parallel work: after milestone 3 fixes the `BlockSource` trait, FS parsers, imager and ui-kit are independent. I'll run them as subagents in worktrees and merge them back here.

## Risks and fallbacks
- C build trouble:
  - Windows needs the GNU target (upstream builds with MinGW).
  - libjpeg is optional: build without it first, then add `mozjpeg-sys` if JPEG checking is weak.
- authopen fd into the engine: we never pass paths, because the `disk_t` adapter reads through Rust. Geometry comes from DKIOCGETBLOCKSIZE/COUNT ioctls on the fd.
- APFS: detect it and explain; offer local snapshots (`tmutil listlocalsnapshots`) and carving of unencrypted externals only.
- Linux and Windows raw access get implemented but are verified only to the point of compiling in CI plus image-file scans. Real-device testing is macOS only for now.

## Verification
- `cargo fmt --check`, `cargo clippy --workspace -D warnings`, `cargo test --workspace` (FAT/exFAT/NTFS round-trips, carve byte-exact, merge dedupe, recover refuses the source volume, imager with injected bad sectors, rename).
- CLI end to end:
  - Make a FAT32 and an exFAT `.dmg`/`.img` with `hdiutil`, copy test files, delete some, quick-format.
  - `oopsie-cli scan` and `oopsie-cli recover` to another folder; diff hashes.
  - Cross-check counts against Homebrew `photorec` on the same image.
- App: `cargo xtask bundle && open target/Oopsie.app`. Walk start, scan (image file), results, recover, receipt, taking screenshots and comparing them with the Design artifact.
- Real device (needs you there for the admin prompt): a spare SD card with test photos, camera-formatted, scanned through authopen. Confirm names come back and the card is never written (checksum the raw device before and after).
