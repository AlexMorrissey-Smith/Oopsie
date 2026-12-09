# AGENTS.md: rules for agents and contributors

Oopsie is a free, open-source file recovery app. It wraps the TestDisk/PhotoRec engine (GPL) and native Rust file system readers in a guided interface that a photographer with no technical knowledge can use. `CLAUDE.md` imports this file. Section numbers never change; code cites them as `AGENTS.md §n`.

## 1. Where things are

- `crates/recovery`: `oopsie-recovery`, the recovery library. No UI code, and no dependency on the app. Alter will copy it unchanged, so keep it self-contained.
- `crates/engine-sys`: TestDisk/PhotoRec C code (vendored under `vendor/testdisk`), compiled with the `cc` crate, plus the carve shim.
- `crates/platform`: the small amount of unsafe platform code: raw device access and file-descriptor passing.
- `crates/ui-kit`: theme tokens, fonts, icons and widgets. Its API mirrors Alter's `ui-base`, so screens can move across.
- `crates/ui`: the screens.
- `apps/oopsie`: the desktop app. `apps/oopsie-cli`: a command-line front end for scripting and tests.
- `xtask`: `cargo xtask bundle` (macOS `.app`) and `cargo xtask copy-lint`.
- Design: `docs/design.md`. Usability bar: `docs/usability-check.md`. Open-source survey: `docs/open-source-survey.md`.

## 2. Golden rules

### 2.1 Never write to the source

Every scan and recovery reads the source drive only. Sources expose `read_at` and nothing else. Recovered files never go to the source volume: the recover step refuses that destination, and so does the carve staging folder. The one exception is partition repair. It backs up what it changes, asks for typed confirmation, and lives behind "More options".

### 2.2 Never crash

Production code contains no `unwrap`, `expect`, `panic!`, `unreachable!`, `todo!` or `unimplemented!`. Crate roots carry the deny set. Treat every number read from a disk as hostile: use checked maths, cap allocations, and bound loops and recursion. `unsafe` is only allowed in `engine-sys` and `platform`, and each block needs a `// SAFETY:` comment.

### 2.3 Plain language for everyone

The main path uses no technical words. `cargo xtask copy-lint` fails if a banned word ("partition", "file system", "sector", "carve", "exFAT", "/dev" and others) appears in main-path UI text. Expert tools sit behind "More options". UI text uses sentence case, active verbs and no ellipses. Every problem screen names one next action.

### 2.4 Tests are the gate

Every change has tests. File system readers get synthetic round-trip images: build an image, delete files, format it, recover. Carving gets byte-exact hash checks. UI gets `egui_kittest` tests.

### 2.5 Licences

The app is GPL-3.0-or-later. Every dependency must be GPL-3.0-compatible. Never link GPL-incompatible code; for example, The Sleuth Kit's CPL/IPL parts are out. Record each non-trivial dependency in `ATTRIBUTION.md`.

### 2.6 Caveman chat

Chat replies are terse caveman mode. Code, comments, docs and commit messages use normal prose.

## 3. Workflow

- Run `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` before each commit.
- Commit messages are imperative and in normal prose. Never use `--no-verify`. Never force-push `main`.
- Add one short entry per session to `log/devlog.md`. The log is append-only; don't read it at startup.
- No private photos in git. Tests build their own data.
