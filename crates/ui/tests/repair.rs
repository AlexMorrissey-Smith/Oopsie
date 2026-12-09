//! Partition-table repair from the More options screen: only on disk images, only after the
//! name is typed, and always with a backup of the old first sector.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use oopsie_recovery::model::{Chance, Drive, DriveKind};
use oopsie_recovery::partition::{TableKind, read_table};
use oopsie_recovery::source::ImageSource;
use oopsie_ui::App;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const MIB: usize = 1024 * 1024;

/// A 16 MiB image with a FAT16 volume at 1 MiB and nothing in the first sector, as after a
/// wiped partition table.
fn wiped_image(dir: &Path) -> PathBuf {
    let mut img = vec![0u8; 16 * MIB];
    let vol = img.get_mut(MIB..9 * MIB).unwrap();
    fatfs::format_volume(
        Cursor::new(vol),
        fatfs::FormatVolumeOptions::new().fat_type(fatfs::FatType::Fat16),
    )
    .unwrap();
    let path = dir.join("card.img");
    std::fs::write(&path, &img).unwrap();
    path
}

fn app_for(path: &Path, kind: DriveKind) -> App {
    let mut app = App::new(
        PathBuf::from("/nonexistent"),
        oopsie_recovery::scan::no_inspector(),
    );
    app.set_drives(Vec::new());
    app.chosen = Some(Drive {
        path: path.to_string_lossy().into_owned(),
        name: "card.img".into(),
        kind,
        size: 16 * MIB as u64,
        format: None,
        mount_point: None,
        chance: Chance::Good,
        is_boot: false,
    });
    app
}

fn wait_for_lost(app: &mut App) {
    let start = Instant::now();
    app.find_lost();
    while app.finding_lost() {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "the search didn't finish"
        );
        app.tick();
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn repairs_an_image_after_typed_confirmation() {
    let dir = tempfile::tempdir().unwrap();
    let path = wiped_image(dir.path());
    let before = std::fs::read(&path).unwrap();
    let mut app = app_for(&path, DriveKind::DiskImage);
    wait_for_lost(&mut app);
    let lost = app.lost.clone().unwrap();
    let v = lost
        .iter()
        .find(|v| v.offset == MIB as u64)
        .expect("volume at 1 MiB")
        .clone();
    assert!(!v.listed);
    assert!(app.can_repair());

    app.begin_repair(v);
    let backup = dir.path().join("backups/first sector.bin");
    app.repair.as_mut().unwrap().backup = backup.clone();

    // Wrong name: nothing happens.
    app.repair.as_mut().unwrap().typed = "card".into();
    app.apply_repair();
    assert!(app.repair.as_ref().unwrap().result.is_none());
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(!backup.exists());

    // Right name: backup written, table repaired, nothing past the first sector touched.
    app.repair.as_mut().unwrap().typed = "card.img".into();
    app.apply_repair();
    assert!(
        matches!(app.repair.as_ref().unwrap().result, Some(Ok(()))),
        "{:?}",
        app.repair
    );
    assert_eq!(std::fs::read(&backup).unwrap(), before[..512].to_vec());
    let after = std::fs::read(&path).unwrap();
    assert_eq!(after[512..], before[512..]);
    let table = read_table(&ImageSource::open(&path).unwrap());
    assert_eq!(table.kind, TableKind::Mbr);
    assert!(table.entries.iter().any(|e| e.start == MIB as u64));
}

#[test]
fn never_repairs_a_drive() {
    let dir = tempfile::tempdir().unwrap();
    let path = wiped_image(dir.path());
    let before = std::fs::read(&path).unwrap();
    // The same bytes, presented as a card: repair must refuse.
    let mut app = app_for(&path, DriveKind::MemoryCard);
    assert!(!app.can_repair());
    let mut lost_app = app_for(&path, DriveKind::DiskImage);
    wait_for_lost(&mut lost_app);
    let v = lost_app.lost.unwrap().into_iter().next().unwrap();
    app.begin_repair(v);
    app.repair.as_mut().unwrap().backup = dir.path().join("b.bin");
    app.repair.as_mut().unwrap().typed = "card.img".into();
    app.apply_repair();
    assert!(app.repair.as_ref().unwrap().result.is_none());
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn repair_screens_draw() {
    let Some(shots) = std::env::var_os("OOPSIE_SHOTS") else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let path = wiped_image(dir.path());
    let mut app = app_for(&path, DriveKind::DiskImage);
    wait_for_lost(&mut app);
    app.screen = oopsie_ui::app::Screen::LostParts;
    for (name, confirm) in [("12-lost-parts", false), ("13-repair", true)] {
        let mut a = app_for(&path, DriveKind::DiskImage);
        a.screen = oopsie_ui::app::Screen::LostParts;
        a.lost = app.lost.clone();
        if confirm {
            a.begin_repair(a.lost.clone().unwrap().remove(0));
        }
        let mut h = egui_kittest::Harness::builder()
            .with_size([1180.0, 760.0])
            .with_pixels_per_point(2.0)
            .build_eframe(move |cc| {
                oopsie_ui::setup(&cc.egui_ctx);
                a
            });
        for _ in 0..8 {
            h.step();
        }
        let out = PathBuf::from(&shots);
        std::fs::create_dir_all(&out).unwrap();
        h.render()
            .unwrap()
            .save(out.join(format!("{name}.png")))
            .unwrap();
    }
}
