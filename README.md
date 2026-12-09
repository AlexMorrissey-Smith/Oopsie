# Oopsie

Free, open-source file recovery for people who aren't technical.

You deleted the photos, formatted the card, or the drive stopped opening. Oopsie walks you through getting your files back, one plain question at a time. It never writes to the drive you're recovering from.

Under the hood it uses the proven [TestDisk and PhotoRec](https://www.cgsecurity.org/) recovery engine, plus native readers for FAT, exFAT and NTFS that bring back original file names and folders where they still exist.

> **Status:** early development. Not ready for real recoveries yet.

## What it does

- **One scan.** Pick the drive. Oopsie first looks for files that still have their names, then searches the raw data for anything else (480+ file types, including camera RAW).
- **See before you save.** Thumbnails and previews for photos, RAW files and videos, grouped by the day they were taken.
- **Honest chances.** Each file is marked "Opens fine", "Partly damaged" or "Might not open", based on a real check rather than a guess.
- **Safe by default.** The drive you're recovering from is only ever read. Oopsie won't save recovered files back onto it.
- **Failing drives.** If a drive is struggling, Oopsie can make a safe copy first and scan that instead.
- **Free.** No accounts, no limits, nothing to buy.

## Building

You need Rust (the version is pinned in `rust-toolchain.toml`) and a C compiler.

```sh
cargo build --release
cargo xtask bundle   # macOS: builds Oopsie.app
```

## Licence

GPL-3.0-or-later. TestDisk and PhotoRec are © Christophe Grenier, GPL-2.0-or-later. See `ATTRIBUTION.md`.
