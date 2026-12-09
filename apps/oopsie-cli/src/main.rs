//! `oopsie-cli`: scan and recover from the command line.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use clap::Parser;

#[derive(Parser)]
#[command(name = "oopsie-cli", version, about = "Find and recover lost files")]
struct Cli {}

fn main() {
    let _ = Cli::parse();
}
