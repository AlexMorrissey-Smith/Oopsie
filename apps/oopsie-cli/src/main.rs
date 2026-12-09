//! `oopsie-cli`: list drives, scan, and recover from the command line.
//!
//! Also runs as the deep-search worker when started with `--carve-worker` (see
//! `oopsie_recovery::carve`), and as the Linux permission helper with `--open-helper`.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use clap::{Parser, Subcommand, ValueEnum};
use oopsie_recovery::model::{Found, ScanEvent, Stage};
use oopsie_recovery::naming::Layout;
use oopsie_recovery::recover::{self, Go, RecoverOptions};
use oopsie_recovery::scan::{ScanJob, ScanOptions, ScanTarget};
use oopsie_recovery::{carve, drives};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Parser)]
#[command(name = "oopsie-cli", version, about = "Find and recover lost files")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List the drives Oopsie can look at.
    List {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Look for lost files on a drive or disk image and list them.
    Scan {
        /// A drive (`/dev/disk4`) or a disk image file.
        source: String,
        /// Only look for files the drive still has names for.
        #[arg(long)]
        names_only: bool,
        /// Look only for these file types (e.g. `jpg,tif,mov`).
        #[arg(long, value_delimiter = ',')]
        types: Vec<String>,
        /// Print one JSON line per file found.
        #[arg(long)]
        json: bool,
    },
    /// Scan, then save every file that opens fine into a folder.
    Recover {
        /// A drive (`/dev/disk4`) or a disk image file.
        source: String,
        /// The folder to save into. Must not be on the source.
        #[arg(long)]
        to: PathBuf,
        /// Only look for files the drive still has names for.
        #[arg(long)]
        names_only: bool,
        /// Look only for these file types.
        #[arg(long, value_delimiter = ',')]
        types: Vec<String>,
        /// Also save files that might not open.
        #[arg(long)]
        all: bool,
        /// How to arrange the saved files.
        #[arg(long, value_enum, default_value_t = LayoutArg::Folders)]
        layout: LayoutArg,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum LayoutArg {
    Folders,
    Dates,
    Flat,
}

fn main() -> ExitCode {
    let mut args = std::env::args();
    match args.nth(1).as_deref() {
        Some(carve::WORKER_FLAG) => return ExitCode::from(carve::worker_main() as u8),
        #[cfg(unix)]
        Some("--open-helper") => {
            let path = args.next().unwrap_or_default();
            return match oopsie_platform::run_open_helper(&path) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => ExitCode::FAILURE,
            };
        }
        _ => {}
    }
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<(), String> {
    match cli.command {
        Command::List { json } => {
            let list = drives::list().map_err(|e| format!("Couldn't list drives: {e}"))?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&list).map_err(|e| e.to_string())?
                );
            } else {
                for d in list {
                    println!(
                        "{:<22} {:<28} {:>9}  {:?}{}",
                        d.path,
                        d.name,
                        recover::human_size(d.size),
                        d.kind,
                        if d.is_boot { " (start-up drive)" } else { "" }
                    );
                }
            }
            Ok(())
        }
        Command::Scan {
            source,
            names_only,
            types,
            json,
        } => {
            let found = scan(&source, names_only, types, !json)?;
            if json {
                for f in found.values() {
                    println!("{}", serde_json::to_string(f).map_err(|e| e.to_string())?);
                }
            } else {
                summarise(found.values());
            }
            Ok(())
        }
        Command::Recover {
            source,
            to,
            names_only,
            types,
            all,
            layout,
        } => {
            let found = scan(&source, names_only, types, true)?;
            let pick: Vec<&Found> = found
                .values()
                .filter(|f| all || f.verdict.is_good())
                .collect();
            let need: u64 = pick.iter().map(|f| f.size).sum();
            let (mounts, disk) = source_mounts(&source);
            recover::check_destination(&to, &mounts, disk.as_deref(), need)
                .map_err(|p| p.to_string())?;
            let target = target_for(&source);
            let src: std::sync::Arc<dyn oopsie_recovery::source::BlockSource> = match target {
                ScanTarget::Image(p) => std::sync::Arc::new(
                    oopsie_recovery::source::ImageSource::open(&p).map_err(|e| e.to_string())?,
                ),
                ScanTarget::Drive { path, prompt } => std::sync::Arc::new(
                    oopsie_recovery::device::DeviceSource::open(&path, &prompt)
                        .map_err(|e| e.to_string())?,
                ),
            };
            let layout = match layout {
                LayoutArg::Folders => Layout::KeepFolders,
                LayoutArg::Dates => Layout::ByDate,
                LayoutArg::Flat => Layout::Flat,
            };
            let opts = RecoverOptions {
                dest: to.clone(),
                layout,
            };
            let receipt = recover::recover(src.as_ref(), &pick, &opts, &mut |done, total, _| {
                eprint!("\rSaving {done} of {total}");
                Go::On
            })
            .map_err(|e| e.to_string())?;
            eprintln!();
            let text = receipt.to_text(&source);
            std::fs::write(to.join("Oopsie receipt.txt"), &text).map_err(|e| e.to_string())?;
            println!(
                "Saved {} files ({}) to {}. {} couldn't be saved.",
                receipt.saved.len(),
                recover::human_size(receipt.bytes()),
                to.display(),
                receipt.failed.len()
            );
            Ok(())
        }
    }
}

fn target_for(source: &str) -> ScanTarget {
    let p = Path::new(source);
    if p.is_file() {
        ScanTarget::Image(p.to_path_buf())
    } else {
        ScanTarget::Drive {
            path: source.to_string(),
            prompt:
                "Oopsie needs your permission to read this drive. It never changes anything on it."
                    .into(),
        }
    }
}

fn source_mounts(source: &str) -> (Vec<PathBuf>, Option<String>) {
    if Path::new(source).is_file() {
        return (Vec::new(), None);
    }
    let mounts = drives::list()
        .unwrap_or_default()
        .into_iter()
        .filter(|d| d.path == source)
        .filter_map(|d| d.mount_point.map(PathBuf::from))
        .collect();
    (mounts, Some(source.to_string()))
}

fn scan(
    source: &str,
    names_only: bool,
    types: Vec<String>,
    show_progress: bool,
) -> Result<BTreeMap<u64, Found>, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let work = std::env::temp_dir().join(format!("oopsie-cli-{}", std::process::id()));
    let job = ScanJob::start(
        &target_for(source),
        ScanOptions {
            worker_exe: exe,
            work_dir: work.clone(),
            names_only,
            only_types: types,
            inspector: oopsie_recovery::scan::default_inspector(),
        },
    )
    .map_err(|e| format!("Couldn't open {source}: {e}"))?;
    let mut found = BTreeMap::new();
    let mut failed = None;
    for ev in job.events().iter() {
        match ev {
            ScanEvent::Found(f) | ScanEvent::Updated(f) => {
                found.insert(f.id, *f);
            }
            ScanEvent::Progress { fraction, .. } if show_progress => {
                eprint!(
                    "\rLooked through {:>3.0}%, found {}",
                    fraction * 100.0,
                    found.len()
                );
            }
            ScanEvent::Stage(Stage::Checking) if show_progress => eprint!("\rChecking files      "),
            ScanEvent::Failed(e) => failed = Some(e),
            ScanEvent::Done { .. } => break,
            _ => {}
        }
    }
    if show_progress {
        eprintln!();
    }
    drop(job);
    let _ = std::fs::remove_dir_all(&work);
    if let Some(e) = failed
        && found.is_empty()
    {
        return Err(e);
    }
    Ok(found)
}

fn summarise<'a>(found: impl Iterator<Item = &'a Found>) {
    let mut by_kind: BTreeMap<String, (usize, u64)> = BTreeMap::new();
    let mut named = 0;
    for f in found {
        let e = by_kind.entry(format!("{:?}", f.kind)).or_default();
        e.0 += 1;
        e.1 += f.size;
        if f.name_is_original {
            named += 1;
        }
    }
    for (k, (n, bytes)) in &by_kind {
        println!("{k:<10} {n:>6}  {}", recover::human_size(*bytes));
    }
    println!("{named} with their original names.");
}
