//! Round trips for FAT12, FAT16 and FAT32: build an image with the `fatfs` crate, delete some
//! files, quick-format it, and check that `scan_names` brings the files back byte for byte.
#![allow(clippy::unwrap_used, clippy::panic)]

use fatfs::{FatType, FileSystem, FormatVolumeOptions, FsOptions};
use oopsie_recovery::fs::{FsReport, looks_like_folder, scan_names, scan_names_at};
use oopsie_recovery::model::{Found, Origin, Verdict};
use oopsie_recovery::source::MemSource;
use std::io::{Cursor, Seek, SeekFrom, Write};

/// Stamps every file with 2024-05-06 07:08:10, so dates can be checked exactly.
#[derive(Debug)]
struct FixedTime;

static FIXED_TIME: FixedTime = FixedTime;

impl fatfs::TimeProvider for FixedTime {
    fn get_current_date(&self) -> fatfs::Date {
        fatfs::Date {
            year: 2024,
            month: 5,
            day: 6,
        }
    }

    fn get_current_date_time(&self) -> fatfs::DateTime {
        fatfs::DateTime {
            date: self.get_current_date(),
            time: fatfs::Time {
                hour: 7,
                min: 8,
                sec: 10,
                millis: 0,
            },
        }
    }
}

fn content(seed: u8, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| {
            (i as u32)
                .wrapping_mul(131)
                .wrapping_add(u32::from(seed) * 7 + 1) as u8
        })
        .collect()
}

struct Layout {
    size: usize,
    options: fn() -> FormatVolumeOptions,
    format: &'static str,
}

fn layouts() -> Vec<Layout> {
    vec![
        Layout {
            size: 2 * 1024 * 1024,
            options: || FormatVolumeOptions::new().bytes_per_cluster(1024),
            format: "FAT12",
        },
        Layout {
            size: 16 * 1024 * 1024,
            options: || FormatVolumeOptions::new().bytes_per_cluster(2048),
            format: "FAT16",
        },
        Layout {
            size: 40 * 1024 * 1024,
            options: || {
                FormatVolumeOptions::new()
                    .fat_type(FatType::Fat32)
                    .bytes_per_cluster(512)
            },
            format: "FAT32",
        },
    ]
}

fn format(img: &mut [u8], layout: &Layout) {
    fatfs::format_volume(Cursor::new(img), (layout.options)()).unwrap();
}

fn with_fs(img: &mut [u8], f: impl FnOnce(&FileSystem<Cursor<&mut [u8]>>)) {
    let options = FsOptions::new().time_provider(&FIXED_TIME);
    let fs = FileSystem::new(Cursor::new(img), options).unwrap();
    f(&fs);
    fs.unmount().unwrap();
}

fn write(fs: &FileSystem<Cursor<&mut [u8]>>, path: &str, data: &[u8]) {
    let mut file = fs.root_dir().create_file(path).unwrap();
    file.truncate().unwrap();
    file.write_all(data).unwrap();
}

fn scan(img: &[u8]) -> (FsReport, Vec<Found>) {
    let src = MemSource(img.to_vec());
    let mut found = Vec::new();
    let report = scan_names(&src, &|| false, &mut |f| found.push(f)).unwrap();
    (report, found)
}

fn bytes_of(img: &[u8], f: &Found) -> Vec<u8> {
    f.runs
        .iter()
        .flat_map(|r| img[r.offset as usize..r.end() as usize].iter().copied())
        .collect()
}

fn find<'a>(found: &'a [Found], folder: Option<&str>, name: &str) -> &'a Found {
    found
        .iter()
        .find(|f| f.name == name && f.folder.as_deref() == folder)
        .unwrap_or_else(|| {
            let all: Vec<_> = found.iter().map(|f| (&f.folder, &f.name)).collect();
            panic!("{folder:?}/{name} not found in {all:?}")
        })
}

/// Files on the card: (folder, name, content).
fn camera_files() -> Vec<(&'static str, &'static str, Vec<u8>)> {
    vec![
        ("DCIM/100CANON", "IMG_0001.JPG", content(1, 20_000)),
        ("DCIM/100CANON", "IMG_0003.CR3", content(3, 3_000)),
        (
            "DCIM/100CANON",
            "A long holiday name with spaces.jpg",
            content(4, 7_777),
        ),
        ("Documents/Deep/Deeper", "notes.txt", content(5, 1_234)),
    ]
}

/// Builds the test card: live files, a fragmented file, then deletions.
fn build(layout: &Layout) -> Vec<u8> {
    let mut img = vec![0u8; layout.size];
    format(&mut img, layout);
    with_fs(&mut img, |fs| {
        let root = fs.root_dir();
        root.create_dir("DCIM").unwrap();
        root.create_dir("DCIM/100CANON").unwrap();
        root.create_dir("Documents").unwrap();
        root.create_dir("Documents/Deep").unwrap();
        root.create_dir("Documents/Deep/Deeper").unwrap();
        root.create_dir("Old").unwrap();
        for (folder, name, data) in camera_files() {
            write(fs, &format!("{folder}/{name}"), &data);
        }
        // A fragmented live file: write it, write another file after it, then append.
        let frag = content(8, 9_000);
        write(fs, "frag.bin", &frag[..3_000]);
        write(fs, "after.bin", &content(7, 3_000));
        let mut file = root.open_file("frag.bin").unwrap();
        file.seek(SeekFrom::End(0)).unwrap();
        file.write_all(&frag[3_000..]).unwrap();
        drop(file);
        // Files deleted later.
        write(fs, "DCIM/100CANON/IMG_0002.JPG", &content(2, 5_000));
        write(fs, "Documents/Long deleted report.pdf", &content(9, 4_321));
        write(fs, "Old/kept in old folder.txt", &content(10, 2_000));
        root.remove("DCIM/100CANON/IMG_0002.JPG").unwrap();
        root.remove("Documents/Long deleted report.pdf").unwrap();
        root.remove("Old/kept in old folder.txt").unwrap();
        root.remove("Old").unwrap();
    });
    img
}

#[test]
fn finds_live_and_deleted_files() {
    for layout in layouts() {
        let img = build(&layout);
        let (report, found) = scan(&img);
        assert!(report.complete);
        assert_eq!(report.volumes.len(), 1, "{}", layout.format);
        assert_eq!(report.volumes[0].format, layout.format);
        assert_eq!(report.volumes[0].offset, 0);

        for (folder, name, data) in camera_files() {
            let f = find(&found, Some(folder), name);
            assert!(!f.deleted, "{name}");
            assert_eq!(f.origin, Origin::FileSystem);
            assert_eq!(f.verdict, Verdict::NotChecked);
            assert!(f.name_is_original);
            assert_eq!(f.modified.as_deref(), Some("2024-05-06 07:08:10"));
            assert_eq!(bytes_of(&img, f), data, "{} {name}", layout.format);
        }
        let jpg = find(&found, Some("DCIM/100CANON"), "IMG_0001.JPG");
        assert_eq!(
            (jpg.ext.as_str(), jpg.kind),
            ("jpg", oopsie_recovery::model::Kind::Photo)
        );

        let frag = find(&found, None, "frag.bin");
        assert!(frag.runs.len() >= 2, "frag.bin should be fragmented");
        assert_eq!(bytes_of(&img, frag), content(8, 9_000));
        assert_eq!(
            bytes_of(&img, find(&found, None, "after.bin")),
            content(7, 3_000)
        );

        // fatfs writes a long name for every file, so deleted names survive whole. (A deleted
        // short name with no long name loses its first character; the unit tests cover that.)
        let deleted = [
            ("DCIM/100CANON", "IMG_0002.JPG", content(2, 5_000)),
            ("Documents", "Long deleted report.pdf", content(9, 4_321)),
            ("Old", "kept in old folder.txt", content(10, 2_000)),
        ];
        for (folder, name, data) in deleted {
            let f = find(&found, Some(folder), name);
            assert!(f.deleted, "{name}");
            assert_eq!(bytes_of(&img, f), data, "{} {name}", layout.format);
        }
        let ids: std::collections::HashSet<u64> = found.iter().map(|f| f.id).collect();
        assert_eq!(ids.len(), found.len());
        assert_eq!(report.volumes[0].files, found.len() as u64);
    }
}

#[test]
fn quick_format_leaves_camera_folders_for_the_orphan_search() {
    for layout in layouts() {
        let mut img = build(&layout);
        format(&mut img, &layout);
        let (report, found) = scan(&img);
        assert_eq!(report.volumes[0].files, 0, "{}", layout.format);
        assert!(report.volumes[0].orphan_files > 0);
        for (folder, name, data) in camera_files() {
            let folder = if folder.starts_with("DCIM") {
                folder.to_string()
            } else {
                // Documents' own entry was in the wiped root, so its name is gone.
                folder.replacen("Documents", "Found folder 1", 1)
            };
            let f = find(&found, Some(&folder), name);
            assert_eq!(f.origin, Origin::Orphan);
            assert!(f.deleted);
            assert_eq!(bytes_of(&img, f), data, "{} {name}", layout.format);
        }
        let ids: std::collections::HashSet<u64> = found.iter().map(|f| f.id).collect();
        assert_eq!(ids.len(), found.len());
    }
}

/// The deep search marks sectors that look like folders as it reads; naming from those marks
/// must find every orphaned file the full folder search finds, wherever it sits.
#[test]
fn folder_marks_from_a_full_read_find_the_same_orphans() {
    for layout in layouts() {
        let mut img = build(&layout);
        format(&mut img, &layout);
        let (_, full) = scan(&img);
        let marks: std::collections::BTreeSet<u64> = img
            .chunks(512)
            .enumerate()
            .filter(|(_, s)| looks_like_folder(s))
            .map(|(i, _)| i as u64 * 512)
            .collect();
        assert!(!marks.is_empty(), "{}", layout.format);
        let src = MemSource(img.clone());
        let mut hinted = Vec::new();
        scan_names_at(&src, &marks, &|| false, &mut |f| hinted.push(f)).unwrap();
        let key = |f: &Found| (f.folder.clone(), f.name.clone(), f.first_offset());
        let mut a: Vec<_> = full.iter().map(key).collect();
        let mut b: Vec<_> = hinted.iter().map(key).collect();
        a.sort();
        b.sort();
        assert_eq!(a, b, "{}", layout.format);
        // Marks alone, with no folder among them, find nothing orphaned.
        let mut none = Vec::new();
        scan_names_at(&src, &Default::default(), &|| false, &mut |f| none.push(f)).unwrap();
        assert!(none.iter().all(|f| f.origin != Origin::Orphan));
    }
}

#[test]
fn looks_like_folder_ignores_ordinary_data() {
    assert!(!looks_like_folder(&[0u8; 512]));
    assert!(!looks_like_folder(&content(1, 512)));
    assert!(!looks_like_folder(&[0xFFu8; 512]));
}

#[test]
fn reads_partitions_in_mbr_and_gpt_tables() {
    let layout = &layouts()[1];
    let vol = build(layout);
    let start = 2048usize * 512;

    // MBR: the volume as the second primary partition.
    let mut disk = vec![0u8; start + vol.len()];
    disk[start..].copy_from_slice(&vol);
    let e = 446 + 16;
    disk[e + 4] = 0x06;
    disk[e + 8..e + 12].copy_from_slice(&2048u32.to_le_bytes());
    disk[e + 12..e + 16].copy_from_slice(&((vol.len() / 512) as u32).to_le_bytes());
    disk[510] = 0x55;
    disk[511] = 0xAA;
    let (report, found) = scan(&disk);
    assert_eq!(report.volumes.len(), 1);
    assert_eq!(report.volumes[0].offset, start as u64);
    let f = find(&found, Some("DCIM/100CANON"), "IMG_0001.JPG");
    assert_eq!(bytes_of(&disk, f), content(1, 20_000));

    // GPT: protective MBR, header at LBA 1, entries at LBA 2.
    let mut disk = vec![0u8; start + vol.len() + 64 * 1024];
    disk[start..start + vol.len()].copy_from_slice(&vol);
    disk[446 + 4] = 0xEE;
    disk[446 + 8..446 + 12].copy_from_slice(&1u32.to_le_bytes());
    disk[446 + 12..446 + 16].copy_from_slice(&u32::MAX.to_le_bytes());
    disk[510] = 0x55;
    disk[511] = 0xAA;
    let h = 512;
    disk[h..h + 8].copy_from_slice(b"EFI PART");
    disk[h + 72..h + 80].copy_from_slice(&2u64.to_le_bytes());
    disk[h + 80..h + 84].copy_from_slice(&4u32.to_le_bytes());
    disk[h + 84..h + 88].copy_from_slice(&128u32.to_le_bytes());
    let p = 1024;
    disk[p..p + 16].copy_from_slice(&[0xA2; 16]);
    disk[p + 32..p + 40].copy_from_slice(&2048u64.to_le_bytes());
    let last = 2048 + (vol.len() / 512) as u64 - 1;
    disk[p + 40..p + 48].copy_from_slice(&last.to_le_bytes());
    let (report, found) = scan(&disk);
    assert_eq!(report.volumes.len(), 1);
    assert_eq!(report.volumes[0].offset, start as u64);
    let f = find(&found, Some("Documents"), "Long deleted report.pdf");
    assert_eq!(bytes_of(&disk, f), content(9, 4_321));
}

#[test]
fn fat32_backup_boot_sector_stands_in_for_a_damaged_one() {
    let layout = &layouts()[2];
    let vol = build(layout);
    let start = 2048usize * 512;
    let mut disk = vec![0u8; start + vol.len()];
    disk[start..].copy_from_slice(&vol);
    disk[start..start + 512].fill(0);
    disk[446 + 4] = 0x0C;
    disk[446 + 8..446 + 12].copy_from_slice(&2048u32.to_le_bytes());
    disk[446 + 12..446 + 16].copy_from_slice(&((vol.len() / 512) as u32).to_le_bytes());
    disk[510] = 0x55;
    disk[511] = 0xAA;
    let (report, found) = scan(&disk);
    assert_eq!(report.volumes.len(), 1);
    assert_eq!(report.volumes[0].format, "FAT32");
    let f = find(&found, Some("DCIM/100CANON"), "IMG_0003.CR3");
    assert_eq!(bytes_of(&disk, f), content(3, 3_000));
}

#[test]
fn mangled_fat_images_never_panic() {
    let layout = &layouts()[0];
    let img = build(layout);
    let mut seed = 0x1234_5678_9ABC_DEF1u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    // The boot sector, both FATs, the root directory and the first folders.
    let region = 64 * 1024;
    for _ in 0..300 {
        let mut m = img.clone();
        for _ in 0..1 + next() % 24 {
            let at = (next() % region) as usize;
            m[at] = next() as u8;
        }
        let src = MemSource(m);
        let report = scan_names(&src, &|| false, &mut |_| {}).unwrap();
        assert!(report.complete);
    }
}
