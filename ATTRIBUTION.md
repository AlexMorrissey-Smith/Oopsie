# Attribution

Oopsie is GPL-3.0-or-later. It includes or links the following.

| Component | Licence | Use |
|---|---|---|
| [TestDisk / PhotoRec](https://github.com/cgsecurity/testdisk) by Christophe Grenier | GPL-2.0-or-later | Carving engine, vendored in `vendor/testdisk`, compiled into `oopsie-engine-sys` |
| [egui / eframe](https://github.com/emilk/egui) | MIT OR Apache-2.0 | User interface |
| [zlib](https://zlib.net) via `libz-sys` | Zlib | Decompression inside PhotoRec's format checks |
| [cc](https://crates.io/crates/cc) | MIT OR Apache-2.0 | Build-time C compiler driver |
| [fatfs](https://crates.io/crates/fatfs) | MIT | Test-only: builds FAT images for the file system reader round-trip tests |
