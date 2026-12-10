//! Checks camera-number learning against real camera files (passes on an EOS R6 Mark III; an
//! EOS R5 keeps its count elsewhere and gets no names yet). Set `OOPSIE_CAMERA_DIR` to a
//! folder of photos straight off a card; the test is skipped when it isn't set.

use oopsie_recovery::camera_numbers::CameraNumbers;
use oopsie_recovery::model::{Found, Kind, Origin, Verdict};
use oopsie_recovery::preview::inspect;

#[test]
fn real_files_name_themselves_from_their_count() {
    let Ok(dir) = std::env::var("OOPSIE_CAMERA_DIR") else {
        eprintln!("skipped: OOPSIE_CAMERA_DIR not set");
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let mut files: Vec<Found> = Vec::new();
    let mut paths: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("cr3")))
        .collect();
    paths.sort();
    for (i, p) in paths.iter().take(12).enumerate() {
        let data = std::fs::read(p).unwrap();
        let ins = inspect(&data, Some(p), "cr3", &tmp.path().join(format!("{i}.jpg")));
        files.push(Found {
            id: i as u64,
            name: p.file_name().unwrap().to_string_lossy().into(),
            name_is_original: true,
            folder: None,
            ext: "cr3".into(),
            kind: Kind::Raw,
            size: data.len() as u64,
            runs: vec![],
            origin: Origin::FileSystem,
            deleted: false,
            modified: None,
            photo: ins.photo,
            verdict: Verdict::OpensFine,
            thumb: None,
        });
    }
    assert!(files.len() >= 5, "need at least 5 files");
    // Learn from all but the last; then pretend the last lost its name.
    let mut n = CameraNumbers::default();
    let (named, lost) = files.split_at(files.len() - 1);
    for f in named {
        n.learn(f);
    }
    let mut lost = lost[0].clone();
    let real = lost.name.clone();
    lost.name = "2026-01-01 00.00.00.cr3".into();
    lost.name_is_original = false;
    assert!(n.apply(&mut lost), "no name made for {real}");
    assert_eq!(lost.name, real);
}
