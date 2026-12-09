# Contributing

Read `AGENTS.md` first: it has the rules every change follows. In short:

- The recovery library never writes to the source drive.
- No panics in production code.
- No technical words in the main UI path. `cargo xtask copy-lint` checks this.
- Every change comes with tests.

Before you open a pull request, run:

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```
