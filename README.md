# Oopsie

Free, open-source file recovery for people who aren't technical.

You deleted the photos, formatted the card, or the drive stopped opening. Oopsie walks you through getting your files back, one plain question at a time. It never writes to the drive you're recovering from.

Under the hood it uses the proven [TestDisk and PhotoRec](https://www.cgsecurity.org/) recovery engine, plus native readers for FAT, exFAT and NTFS that bring back original file names and folders where they still exist.

> **Status:** early development. Not ready for real recoveries yet.

![Choosing the memory card](docs/screenshots/01-start.png)

## What it does

- **One scan.** Pick the drive. Oopsie first looks for files that still have their names, then searches the raw data for anything else (480+ file types, including camera RAW).
- **See before you save.** Thumbnails and previews for photos, RAW files and videos, grouped by the day they were taken.
- **Honest chances.** Each file is marked "Opens fine", "Partly damaged" or "Might not open", based on a real check rather than a guess.
- **Safe by default.** The drive you're recovering from is only ever read. Oopsie won't save recovered files back onto it.
- **Failing drives.** If a drive is struggling, Oopsie can make a safe copy first and scan that instead.
- **Free.** No accounts, no limits, nothing to buy.

![Looking through the card, with the drive map filling in](docs/screenshots/05-scanning.png)

![Found photos, grouped by the day they were taken](docs/screenshots/06-results.png)

## Where it works

| | macOS | Linux | Windows |
|---|---|---|---|
| Memory cards and USB drives | Yes. Asks for your password once (`authopen`). | Yes. Asks through `pkexec`. | Yes, when run as administrator. |
| Disk images (`.img`, `.dd`, `.dmg`, `.iso`) | Yes | Yes | Yes |
| Tested so far | Image tests; real cards not yet | Builds and image tests in CI | Builds in CI |

Internal SSDs on modern computers clean up deleted files within minutes and are often encrypted, so Oopsie points you to the Trash, backups and photo libraries first.

## Command line

`oopsie-cli` runs the same recovery without the window, for scripts and tests:

```sh
oopsie-cli list
oopsie-cli scan card.img
oopsie-cli recover card.img --to ~/Recovered --layout dates
```

## Building

You need Rust (the version is pinned in `rust-toolchain.toml`) and a C compiler.

```sh
cargo build --release
cargo xtask bundle      # macOS: builds target/Oopsie.app
cargo xtask copy-lint   # checks the main path for technical words
```

On Linux you also need the usual windowing headers (`libxkbcommon-dev`, `libwayland-dev`). Windows builds use the GNU toolchain (`x86_64-pc-windows-gnu`, MSYS2 MinGW-w64), because the engine's C code needs it.

How it fits together: `AGENTS.md`. Design and words: `docs/design.md`, `docs/usability-check.md`. What it builds on: `docs/open-source-survey.md`.

## Licence

GPL-3.0-or-later. TestDisk and PhotoRec are © Christophe Grenier, GPL-2.0-or-later. See `ATTRIBUTION.md`.
