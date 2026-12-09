# Attribution

Oopsie is GPL-3.0-or-later. It includes or links the following.

| Component | Licence | Use |
|---|---|---|
| [TestDisk / PhotoRec](https://github.com/cgsecurity/testdisk) by Christophe Grenier | GPL-2.0-or-later | Carving engine, vendored in `vendor/testdisk`, compiled into `oopsie-engine-sys` |
| [egui / eframe](https://github.com/emilk/egui) | MIT OR Apache-2.0 | User interface |
| [zlib](https://zlib.net) via `libz-sys` | Zlib | Decompression inside PhotoRec's format checks |
| [cc](https://crates.io/crates/cc) | MIT OR Apache-2.0 | Build-time C compiler driver |
| [fatfs](https://crates.io/crates/fatfs) | MIT | Test-only: builds FAT images for the file system reader round-trip tests |
| [image](https://github.com/image-rs/image) | MIT OR Apache-2.0 | Decoding photos and writing thumbnails |
| [jpeg-decoder](https://github.com/image-rs/jpeg-decoder) | MIT OR Apache-2.0 | Reduced-size decoding of the JPEG previews inside RAW files |
| [kamadak-exif](https://github.com/kamadak/exif-rs) | BSD-2-Clause | Reading camera, lens and capture time from EXIF |
| [memchr](https://github.com/BurntSushi/memchr) | Unlicense OR MIT | Fast byte searches when looking for previews and file endings |
| [winresource](https://crates.io/crates/winresource) | MIT | Build-time, Windows only: embeds the app icon in the executable |
