//! Oopsie's look: theme tokens (`docs/design.md`), the system font, drawn objects and widgets.
//!
//! The module names and main calls mirror Alter's `ui-base` (`theme::current`,
//! `theme::set_current`, `fonts`, `widgets`) so screens can move across later.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![forbid(unsafe_code)]

pub mod draw;
pub mod fonts;
pub mod theme;
pub mod widgets;

pub use eframe::egui;
