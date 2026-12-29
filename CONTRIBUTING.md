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
- **Changelog:** user-visible changes add a line under `Unreleased` in `CHANGELOG.md`.
- **Commits:** [Conventional Commits](https://www.conventionalcommits.org), imperative and short. PRs are squash-merged.

## New gpui version

1. Bump the `gpui` and `gpui_platform` versions in `Cargo.toml`; `cargo update -p gpui -p gpui_platform`.
2. Run the checks above and the README quickstart.
3. Add a row to `COMPATIBILITY.md`.

The nightly CI job builds against gpui `main` via `[patch.crates-io]` and flags breakage early. If `main` breaks the kit and the fix won't build on the released gpui, `master` moves to `main` and the README says so.

## Releasing

1. Bump `version` in `[workspace.package]`, the `gpui_benchkit` dependency version in `crates/gpui_benchkit_overlay/Cargo.toml` (same number), the default `cli-version` in `action.yml` and the version in the README's PRs example; add a `COMPATIBILITY.md` row.
2. In `CHANGELOG.md`, rename `Unreleased` to the new version and date, add a fresh `Unreleased`, and update the compare links.
3. `cargo publish -p gpui_benchkit --dry-run` and the same for `gpui_benchkit_cli` and `gpui_benchkit_overlay`. The overlay dry run fails until the new `gpui_benchkit` is on crates.io (the overlay needs its `scene` feature), so run it after the publish.
4. Merge, then `cargo publish -p gpui_benchkit`, followed by `cargo publish -p gpui_benchkit_cli` and `cargo publish -p gpui_benchkit_overlay`. The overlay depends on `gpui_benchkit`, so `gpui_benchkit` goes first.
5. Tag `vX.Y.Z` and create a GitHub release from the changelog entry. On the release form, tick "Publish this Action to the GitHub Marketplace" with primary category Continuous integration; the first time, the account owner accepts the Marketplace Developer Agreement (two-factor authentication required).

## Security

Report vulnerabilities privately; see [SECURITY.md](SECURITY.md).
