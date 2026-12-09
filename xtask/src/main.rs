//! Project tasks: `cargo xtask <task>`.
//!
//! - `bundle`: builds the release app and wraps it as `target/Oopsie.app` (macOS). Set
//!   `OOPSIE_SIGN_ID` to a Developer ID identity to sign it for distribution.
//! - `copy-lint`: fails if words a photographer wouldn't know appear in main-path UI text
//!   (`AGENTS.md §2.3`).
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

fn main() -> ExitCode {
    let task = std::env::args().nth(1).unwrap_or_default();
    let result = match task.as_str() {
        "bundle" => bundle(),
        "copy-lint" => copy_lint(),
        _ => Err(format!("unknown task `{task}`; tasks: bundle, copy-lint")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------------------------

/// Words that must not appear in text a photographer sees on the main path.
const BANNED: &[&str] = &[
    "partition",
    "file system",
    "filesystem",
    "sector",
    "carve",
    "carving",
    "exfat",
    "fat32",
    "ntfs",
    "apfs",
    "/dev",
    "inode",
    "cluster",
    "bytes",
    "mft",
    "volume",
    "mount",
    "scan",
    "error",
    "invalid",
    "failed",
    "...",
    "\u{2026}",
];

/// Files whose text is on the main path. For `screens.rs`, only the part before the expert
/// screens (`fn more(`) counts.
const MAIN_PATH: &[(&str, Option<&str>)] = &[
    ("crates/ui/src/screens.rs", Some("fn more(")),
    ("crates/ui/src/words.rs", Some("#[cfg(test)]")),
    ("crates/ui/src/app.rs", Some("#[cfg(test)]")),
    ("crates/recovery/src/recover.rs", Some("#[cfg(test)]")),
];

/// Plain-language messages the recovery crate shows on the main path live in `Display` impls;
/// only those string literals are checked in `recover.rs`.
fn copy_lint() -> Result<(), String> {
    let mut problems = Vec::new();
    for (file, stop) in MAIN_PATH {
        let path = root().join(file);
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let text = match stop {
            Some(s) => text.split(s).next().unwrap_or_default().to_string(),
            None => text,
        };
        let only_display = file.ends_with("recover.rs");
        let mut in_display = false;
        for (n, line) in text.lines().enumerate() {
            let trimmed = line.trim_start();
            if only_display {
                if trimmed.starts_with("impl std::fmt::Display")
                    || trimmed.starts_with("impl fmt::Display")
                {
                    in_display = true;
                } else if line.starts_with('}') {
                    in_display = false;
                }
                if !in_display {
                    continue;
                }
            }
            // Internal strings (paths, folder names) opt out with a marker comment.
            if trimmed.starts_with("//") || line.contains("// copy-lint: not shown") {
                continue;
            }
            for literal in literals(line) {
                let lower = literal.to_lowercase();
                for word in BANNED {
                    if contains_word(&lower, word) {
                        problems.push(format!("{file}:{}: \"{word}\" in {literal:?}", n + 1));
                    }
                }
            }
        }
    }
    if problems.is_empty() {
        println!("copy-lint: main-path text is plain.");
        Ok(())
    } else {
        Err(format!(
            "copy-lint: {} problem(s)\n{}",
            problems.len(),
            problems.join("\n")
        ))
    }
}

/// The string literals on one line (ignores escaped quotes and raw strings, which UI text
/// doesn't use).
fn literals(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut inside = false;
    let mut escaped = false;
    for c in line.chars() {
        if inside {
            if escaped {
                escaped = false;
                cur.push(c);
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                inside = false;
                out.push(std::mem::take(&mut cur));
            } else {
                cur.push(c);
            }
        } else if c == '"' {
            inside = true;
        }
    }
    out
}

/// True when `word` appears in `text` on word boundaries (punctuation-only words match
/// anywhere).
fn contains_word(text: &str, word: &str) -> bool {
    if !word.chars().any(char::is_alphanumeric) {
        return text.contains(word);
    }
    let mut from = 0;
    while let Some(i) = text.get(from..).and_then(|t| t.find(word)) {
        let start = from + i;
        let end = start + word.len();
        let before = text.get(..start).and_then(|t| t.chars().last());
        let after = text.get(end..).and_then(|t| t.chars().next());
        let edge = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric());
        // Allow plural and verb endings ("scans", "scanned") to count as the same word.
        let after_ok = edge(after) || matches!(after, Some('s' | 'e' | 'n' | 'i'));
        if edge(before) && after_ok {
            return true;
        }
        from = end;
    }
    false
}

// ---------------------------------------------------------------------------------------------

fn run(cmd: &mut Command) -> Result<(), String> {
    let status = cmd
        .status()
        .map_err(|e| format!("couldn't run {cmd:?}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{cmd:?} failed with {status}"))
    }
}

fn bundle() -> Result<(), String> {
    if !cfg!(target_os = "macos") {
        return Err(
            "bundle makes a macOS .app; on other systems use `cargo build --release -p oopsie`."
                .into(),
        );
    }
    let root = root();
    run(Command::new(env!("CARGO")).current_dir(&root).args([
        "build",
        "--release",
        "-p",
        "oopsie",
    ]))?;
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target"));
    let app = target.join("Oopsie.app");
    let contents = app.join("Contents");
    if app.exists() {
        std::fs::remove_dir_all(&app)
            .map_err(|e| format!("couldn't clear {}: {e}", app.display()))?;
    }
    for dir in [contents.join("MacOS"), contents.join("Resources")] {
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let exe = target.join("release/oopsie");
    std::fs::copy(&exe, contents.join("MacOS/Oopsie"))
        .map_err(|e| format!("{}: {e}", exe.display()))?;
    let icon = root.join("apps/oopsie/assets/Oopsie.icns");
    let icon_key = if icon.exists() {
        std::fs::copy(&icon, contents.join("Resources/Oopsie.icns"))
            .map_err(|e| format!("{}: {e}", icon.display()))?;
        "\t<key>CFBundleIconFile</key>\n\t<string>Oopsie</string>\n"
    } else {
        ""
    };
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleName</key>
	<string>Oopsie</string>
	<key>CFBundleDisplayName</key>
	<string>Oopsie</string>
	<key>CFBundleIdentifier</key>
	<string>io.github.alexmorrissey-smith.oopsie</string>
	<key>CFBundleExecutable</key>
	<string>Oopsie</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleShortVersionString</key>
	<string>{version}</string>
	<key>CFBundleVersion</key>
	<string>{version}</string>
{icon_key}	<key>LSMinimumSystemVersion</key>
	<string>12.0</string>
	<key>LSApplicationCategoryType</key>
	<string>public.app-category.utilities</string>
	<key>NSHighResolutionCapable</key>
	<true/>
	<key>NSRemovableVolumesUsageDescription</key>
	<string>Oopsie reads memory cards and USB drives to find photos and files that were deleted. It never changes them.</string>
	<key>NSPicturesFolderUsageDescription</key>
	<string>Oopsie saves the photos it gets back into your Pictures folder.</string>
	<key>NSHumanReadableCopyright</key>
	<string>Free software under the GNU GPL, version 3 or later.</string>
</dict>
</plist>
"#,
        version = env!("CARGO_PKG_VERSION"),
    );
    std::fs::write(contents.join("Info.plist"), plist).map_err(|e| format!("Info.plist: {e}"))?;
    // With OOPSIE_SIGN_ID set (a "Developer ID Application: ..." identity in the keychain), sign
    // for distribution: hardened runtime and a secure timestamp. Otherwise sign ad hoc, so macOS
    // keeps permission answers between launches of the same build.
    match std::env::var("OOPSIE_SIGN_ID")
        .ok()
        .filter(|s| !s.is_empty())
    {
        Some(id) => {
            run(Command::new("codesign")
                .args(["--force", "--options", "runtime", "--timestamp", "--sign"])
                .arg(&id)
                .arg(&app))?;
            run(Command::new("codesign")
                .args(["--verify", "--strict", "--verbose=2"])
                .arg(&app))?;
        }
        None => run(Command::new("codesign")
            .args(["--force", "--sign", "-"])
            .arg(&app))?,
    }
    println!("{}", app.display());
    Ok(())
}
