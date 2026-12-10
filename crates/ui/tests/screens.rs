//! Renders every screen with made-up data, and walks the main path by clicking.
//!
//! Set `OOPSIE_SHOTS=<folder>` to also save each screen as a PNG for review.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use oopsie_recovery::model::{
    Chance, Drive, DriveKind, Found, Kind, Origin, PhotoInfo, Run, ScanEvent, Stage, Verdict,
};
use oopsie_ui::App;
use oopsie_ui::app::Screen;
use std::path::PathBuf;

fn drives() -> Vec<Drive> {
    vec![
        Drive {
            path: "/dev/disk4".into(),
            name: "EOS_DIGITAL".into(),
            kind: DriveKind::MemoryCard,
            size: 63_864_569_856,
            format: Some("exFAT".into()),
            mount_point: Some("/Volumes/EOS_DIGITAL".into()),
            chance: Chance::Good,
            is_boot: false,
        },
        Drive {
            path: "/dev/disk5".into(),
            name: "Backup stick".into(),
            kind: DriveKind::UsbDrive,
            size: 32_000_000_000,
            format: None,
            mount_point: None,
            chance: Chance::Good,
            is_boot: false,
        },
        Drive {
            path: "/dev/disk0".into(),
            name: "APPLE SSD".into(),
            kind: DriveKind::ThisComputer,
            size: 1_000_555_581_440,
            format: None,
            mount_point: None,
            chance: Chance::Low,
            is_boot: true,
        },
    ]
}

fn thumb(dir: &std::path::Path, id: u64) -> PathBuf {
    // A soft landscape-ish gradient, different per file.
    let mut img = image::RgbImage::new(240, 160);
    let hue = (id * 37 % 360) as f32;
    for (x, y, p) in img.enumerate_pixels_mut() {
        let sky = y < 70;
        let k = x as f32 / 240.0;
        let base = if sky {
            [120.0 + 60.0 * k, 150.0 + 40.0 * k, 190.0]
        } else {
            [70.0 + hue / 6.0, 90.0 + 30.0 * k, 60.0]
        };
        *p = image::Rgb([base[0] as u8, base[1] as u8, base[2] as u8]);
    }
    let path = dir.join(format!("{id}.jpg"));
    img.save(&path).unwrap();
    path
}

fn found(
    id: u64,
    day: &str,
    kind: Kind,
    ext: &str,
    verdict: Verdict,
    thumb: Option<PathBuf>,
) -> Found {
    Found {
        id,
        name: format!("IMG_{:04}.{}", 400 + id, ext.to_ascii_uppercase()),
        name_is_original: true,
        folder: Some("DCIM/100CANON".into()),
        ext: ext.into(),
        kind,
        size: 24_000_000,
        runs: vec![Run {
            offset: id * 180_000_000,
            len: 24_000_000,
        }],
        origin: Origin::FileSystem,
        deleted: true,
        modified: None,
        photo: Some(PhotoInfo {
            taken: Some(format!("{day} 10:42:07")),
            camera: Some("Canon EOS R6".into()),
            ..Default::default()
        }),
        verdict,
        thumb,
    }
}

fn app_with_scan(dir: &std::path::Path, fraction: f64, done: bool, bad: bool) -> App {
    let mut app = App::new(
        PathBuf::from("/nonexistent"),
        oopsie_recovery::scan::no_inspector(),
    );
    app.set_drives(drives());
    app.chosen = Some(drives()[0].clone());
    app.feed(ScanEvent::Stage(Stage::Deep));
    for id in 1..=40u64 {
        let day = if id <= 24 { "2026-03-14" } else { "2026-03-13" };
        let kind = if id % 13 == 0 { Kind::Video } else { Kind::Raw };
        let ext = if kind == Kind::Video { "mp4" } else { "cr3" };
        let verdict = if id % 17 == 0 {
            Verdict::PartlyDamaged("Part of the photo is missing".into())
        } else {
            Verdict::OpensFine
        };
        app.feed(ScanEvent::Found(Box::new(found(
            id,
            day,
            kind,
            ext,
            verdict,
            Some(thumb(dir, id)),
        ))));
    }
    if bad {
        for i in 0..20u64 {
            app.feed(ScanEvent::ReadError {
                offset: 30_000_000_000 + i * 900_000_000,
                len: 4096,
            });
        }
    }
    app.feed(ScanEvent::Progress {
        fraction,
        offset: (fraction * 63_864_569_856.0) as u64,
        total: 63_864_569_856,
    });
    if done {
        app.feed(ScanEvent::Done { complete: true });
    }
    app
}

fn harness(app: App) -> Harness<'static, App> {
    let mut h = Harness::builder()
        .with_size([1180.0, 760.0])
        .with_pixels_per_point(2.0)
        .build_eframe(move |cc| {
            oopsie_ui::setup(&cc.egui_ctx);
            app
        });
    for _ in 0..6 {
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
    h
}

fn shot(h: &mut Harness<'static, App>, name: &str) {
    if let Some(dir) = std::env::var_os("OOPSIE_SHOTS") {
        let dir = PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        let img = h.render().unwrap();
        img.save(dir.join(format!("{name}.png"))).unwrap();
    }
}

#[test]
fn every_screen_draws() {
    let dir = tempfile::tempdir().unwrap();
    let screens = [
        (Screen::Start, "01-start", 0.0, false, false),
        (Screen::Help, "02-help", 0.0, false, false),
        (Screen::WhatHappened, "03-what-happened", 0.0, false, false),
        (Screen::Permission, "04-permission", 0.0, false, false),
        (Screen::Scanning, "05-scanning", 0.71, false, false),
        (Screen::Results, "06-results", 0.71, false, false),
        (Screen::Save, "07-save", 1.0, true, false),
        (Screen::Failing, "09-failing", 0.4, false, true),
        (Screen::ThisComputer, "10-this-computer", 0.0, false, false),
        (Screen::More, "11-more", 0.0, false, false),
    ];
    for (screen, name, fraction, done, bad) in screens {
        let mut app = if matches!(
            screen,
            Screen::Start | Screen::Help | Screen::ThisComputer | Screen::More
        ) {
            let mut a = App::new(
                PathBuf::from("/nonexistent"),
                oopsie_recovery::scan::no_inspector(),
            );
            a.set_drives(drives());
            a
        } else {
            app_with_scan(dir.path(), fraction, done, bad)
        };
        app.screen = screen;
        let mut h = harness(app);
        for _ in 0..10 {
            h.step();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        shot(&mut h, name);
    }
}

#[test]
fn done_screen_lists_what_failed() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_with_scan(dir.path(), 1.0, true, false);
    app.receipt = Some(oopsie_recovery::recover::Receipt {
        dest: dir
            .path()
            .join("Pictures/Recovered by Oopsie/14 March 2026"),
        saved: (1..=38)
            .map(|id| oopsie_recovery::recover::Saved {
                id,
                path: dir.path().join(format!("{id}.cr3")),
                size: 24_000_000,
                sha256: String::new(),
                has_gaps: false,
            })
            .collect(),
        failed: vec![
            oopsie_recovery::recover::Failed {
                id: 39,
                name: "IMG_0215.CR3".into(),
                reason: "Part of the photo was already replaced by a newer one.".into(),
            },
            oopsie_recovery::recover::Failed {
                id: 40,
                name: "MVI_0220.MP4".into(),
                reason: "The card couldn't be read in one spot.".into(),
            },
        ],
        stopped: false,
    });
    app.screen = Screen::Done;
    let mut h = harness(app);
    h.get_by_label("Recover something else");
    shot(&mut h, "08-done");
}

#[test]
fn main_path_by_clicking() {
    let mut app = App::new(
        PathBuf::from("/nonexistent"),
        oopsie_recovery::scan::no_inspector(),
    );
    app.set_drives(drives());
    let mut h = harness(app);
    h.get_by_label("My card isn't here").click();
    h.step();
    h.step();
    assert_eq!(h.state().screen, Screen::Help);
    h.get_by_label("Back").click();
    h.step();
    h.step();
    assert_eq!(h.state().screen, Screen::Start);
    h.get_by_label("More options").click();
    h.step();
    h.step();
    assert_eq!(h.state().screen, Screen::More);
}

#[test]
fn results_start_with_nothing_chosen() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_with_scan(dir.path(), 1.0, true, false);
    app.screen = Screen::Results;
    let mut h = harness(app);
    assert!(h.state().picked.is_empty());
    shot(&mut h, "06b-results-nothing-chosen");

    // Two of the 40 might not open (ids 17 and 34), so "all" means 38.
    h.get_by_label("Choose all 38 that open fine").click();
    h.step();
    h.step();
    assert_eq!(h.state().picked.len(), 38);
    assert!(!h.state().picked.contains(&17));
    shot(&mut h, "06c-results-all-chosen");

    h.get_by_label("Clear").click();
    h.step();
    h.step();
    assert!(h.state().picked.is_empty());

    // The newest day comes first: 24 files on 14 March, one of them (17) damaged.
    h.get_all_by_label("Choose these").next().unwrap().click();
    h.step();
    h.step();
    assert_eq!(h.state().picked.len(), 23);
}

#[test]
fn space_looks_closer_without_choosing() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_with_scan(dir.path(), 1.0, true, false);
    app.screen = Screen::Results;
    let mut h = harness(app);

    // Space over a photo looks at it.
    h.get_by_label("IMG_0402.CR3").hover();
    h.step();
    h.key_press(eframe::egui::Key::Space);
    h.step();
    assert_eq!(h.state().look_asked, Some(2));
    assert!(h.state().picked.is_empty());

    // After a click, Space looks at the clicked one, and the click's tick stays as it was.
    h.get_by_label("IMG_0405.CR3").click();
    h.step();
    h.step();
    assert!(h.state().picked.contains(&5));
    h.key_press(eframe::egui::Key::Space);
    h.step();
    h.step();
    assert_eq!(h.state().look_asked, Some(5));
    assert_eq!(h.state().picked.len(), 1);
}

#[test]
fn files_still_on_the_card_are_hidden_until_asked_for() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_with_scan(dir.path(), 1.0, true, false);
    let mut live = found(
        41,
        "2026-03-14",
        Kind::Raw,
        "cr3",
        Verdict::OpensFine,
        Some(thumb(dir.path(), 41)),
    );
    live.deleted = false;
    live.name = "IMG_0441.CR3".into();
    app.feed(ScanEvent::Found(Box::new(live)));
    app.screen = Screen::Results;
    let mut h = harness(app);
    h.step();

    assert!(h.query_by_label("IMG_0441.CR3").is_none());
    h.state_mut().pick_all_good();
    assert!(!h.state().picked.contains(&41));
    h.state_mut().picked.clear();

    h.get_by_label("Also show the 1 file still on the card")
        .click();
    h.step();
    h.step();
    assert!(h.state().show_on_card);
    assert!(h.query_by_label("IMG_0441.CR3").is_some());
}
