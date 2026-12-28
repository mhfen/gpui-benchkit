# Contributing

## Build and test

```sh
cargo test --workspace --all-features
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo fmt --check
cargo bench -p gpui_benchkit --features bench --bench demo -- --test
```

All four must pass; CI runs them on macOS and Linux.

## Rules

- **Dependencies:** library depends on `gpui` and `gpui_platform` only; CLI adds `serde_json` only. New dependencies need a strong case in the PR.
- **Tests:** every fix and feature comes with a test that fails without it.
- **Numbers can't lie:** a reported figure must be backed by a check that ran. Anything parsed rather than read from an API is labeled `"source": "stderr"`.
- **Commits:** [Conventional Commits](https://www.conventionalcommits.org), imperative and short. PRs are squash-merged.

## New gpui rev

1. Bump `rev` for `gpui` and `gpui_platform` in `Cargo.toml`; `cargo update -p gpui -p gpui_platform`.
2. Run the checks above and the README quickstart.
3. Add a row to `COMPATIBILITY.md`.

The nightly CI job builds against gpui `main` and flags breakage early.

## Security

Report vulnerabilities privately; see [SECURITY.md](SECURITY.md).
