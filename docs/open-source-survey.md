# Open-source survey

What Oopsie links, ports or only learns from, and why. Oopsie is GPL-3.0-or-later, so every linked
dependency must be GPL-3.0-compatible (`AGENTS.md §2.5`).

## Linked

| Project | Licence | How Oopsie uses it |
|---|---|---|
| [TestDisk / PhotoRec](https://www.cgsecurity.org/) | GPL-2.0-or-later | The deep search. The C sources are vendored under `vendor/testdisk` at a pinned commit (`UPSTREAM.md`) and compiled with the `cc` crate. PhotoRec has no library API, so a small C shim (`crates/engine-sys/shim`) runs its search loop the way QPhotoRec does, without ncurses. Reads go through a custom read-only `disk_t` whose `pwrite` always fails. |
| [zlib](https://zlib.net) | Zlib | Used by PhotoRec's format checks. |
| [egui / eframe](https://github.com/emilk/egui) | MIT OR Apache-2.0 | The interface. Same stack as Alter, so the screens can move across later. |
| [image](https://github.com/image-rs/image), [jpeg-decoder](https://github.com/image-rs/jpeg-decoder) | MIT OR Apache-2.0 | Thumbnails, and checking that photos decode. |
| [kamadak-exif](https://github.com/kamadak/exif-rs) | BSD-2-Clause | Camera, lens and capture time, used to name files that lost their names. |
| [fatfs](https://crates.io/crates/fatfs) | MIT | Tests only: builds FAT images to delete from and format, then recover. |

The full list is in `ATTRIBUTION.md`.

## Written in Rust instead of linked

| Area | Why not link | What Oopsie does |
|---|---|---|
| Undelete for FAT, exFAT and NTFS | TestDisk's undelete code is tied to its ncurses screens. | Native readers in `crates/recovery/src/fs`, following the same on-disk rules. They also search for orphaned folders after a quick format, so camera folders such as `DCIM/100CANON` come back with their names. |
| NTFS | The `ntfs` crate (MIT OR Apache-2.0) reads live volumes well but hides records that are no longer in use and the raw fix-up bytes. | Hand-parsed MFT records, including deleted ones. |
| Failing-drive imaging | GNU ddrescue (GPL-3.0-or-later) is compatible, but it is a separate program with no library interface. | A Rust imager (`image.rs`) with the same copy, trim, scrape and retry passes. It writes ddrescue's mapfile format, so a copy started in Oopsie can be continued with ddrescue and the other way round. |
| Lost partitions | TestDisk's partition search is also tied to its screens. | `partition.rs` looks for FAT, exFAT and NTFS boot sectors and their backups. Repair writes one sector, only to disk images, after a backup and a typed confirmation. |

## Not used

| Project | Reason |
|---|---|
| The Sleuth Kit | Parts are under the CPL and IPL, which are not GPL-compatible. Not linked, and no code copied. |
| Foremost, Scalpel, bulk_extractor | PhotoRec already covers carving with more formats and better file checks. Ideas only, no code copied. |
| Closed recovery apps (Disk Drill, EaseUS, Recoverit, R-Studio and others) | Studied only from their public product pages and screenshots, for what a non-technical user expects to see. No code, text, icons or other assets are used. |
