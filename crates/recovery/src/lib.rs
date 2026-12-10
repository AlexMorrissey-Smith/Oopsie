//! Oopsie's recovery library.
//!
//! Finds lost files on a drive or disk image and copies them somewhere safe. It reads the
//! source only (`AGENTS.md §2.1`) and has no UI code, so any front end can drive it.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable
)]

pub mod camera_numbers;
pub mod carve;
pub mod device;
pub mod drives;
pub mod fs;
pub mod hidden;
pub mod image;
pub mod model;
pub mod naming;
pub mod partition;
pub mod preview;
pub mod recover;
pub mod repair;
pub mod scan;
pub mod source;
