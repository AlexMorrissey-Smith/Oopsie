//! Project tasks: `cargo xtask <task>`.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

fn main() {
    let task = std::env::args().nth(1).unwrap_or_default();
    eprintln!("unknown task `{task}`; tasks: bundle, copy-lint");
    std::process::exit(2);
}
