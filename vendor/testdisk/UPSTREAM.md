# TestDisk / PhotoRec, vendored

- Upstream: https://github.com/cgsecurity/testdisk
- Commit: `1656893508ab347212b9694e3fef40e6c26c3be4` (6 December 2026, 7.3 development)
- Licence: GPL-2.0-or-later (`COPYING`). Copyright Christophe Grenier and contributors (`AUTHORS`).

## What is here

Only the C files `crates/engine-sys/sources.txt` lists, plus every header. These are PhotoRec's carving core, its file signatures, and the disk and file system helpers. The ncurses and Qt front ends, TestDisk's interactive tools, and `dfxml.c` are left out. Oopsie's shim (`crates/engine-sys/shim`) provides the scan loop and the DFXML hooks.

No file here has been changed. To update, copy the same list from a new upstream commit. Regenerate `crates/engine-sys/config/config-macos.h` with:

```sh
autoreconf -if
./configure --without-ncurses --disable-qt --without-ntfs --without-ntfs3g --without-ewf --without-ext2fs --without-jpeg --without-iconv
```

Then rerun `cargo test -p oopsie-engine-sys`.
