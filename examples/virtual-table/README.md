# virtual-table example

A virtualized table (`uniform_list`, live-updating rows) benched end to end with gpui-benchkit. Copy this crate's shape into your app.

## 1. Add the dependencies

```toml
[dependencies]
gpui = "0.3"

[dev-dependencies]
gpui_benchkit = { version = "0.2", features = ["bench"] }
gpui_platform = { version = "0.3", features = ["font-kit"] }

[[bench]]
name = "table"
harness = false
```

Here `Cargo.toml` uses `gpui_benchkit = { path = "../../crates/gpui_benchkit", features = ["bench"] }` instead of the crates.io line above.

## 2. Write a scenario

`benches/table.rs` holds three scenarios over the view in `src/lib.rs`:

- `Table/rows-1000` and `Table/rows-100000`: scroll while 50 rows tick per frame. `.cadence(1., 0.25)` proves the feed ran, `.budget_ms(16.7)` fails `report` over 60 Hz, `.scaling("rows", n)` plots cost against row count.
- `TableInput/rows-10000`: hover and click rows; `.inputs(1.0)` requires every input frame to redraw.

Each scenario's `validate` closure proves the view did real work (rows rendered, glyphs painted, selection painted). A table that renders nothing panics with `validate_pre failed: only 0 rows rendered`.

Keep `ScenarioSpec::new(group, name)` equal to the bench attribute's `group` and the input's `Display`.

## 3. Run, report, compare

```sh
cargo bench -p virtual_table_example --bench table 2>&1 | tee target/bench.log
cargo install gpui_benchkit_cli
gpui-benchkit report --log target/bench.log
cp target/benchkit/results.json baseline.json
# change code, rerun the bench and report, then:
gpui-benchkit compare baseline.json target/benchkit/results.json
```

Check wiring without timing anything (CI does this): `cargo bench -p virtual_table_example --bench table -- --test`.

## Sample output

Apple Silicon Mac, release build; yours will differ.

```text
$ gpui-benchkit report --log target/bench.log
scaling Table/rows
  entities  frame_ms  ms/1k (from previous)
      1000     0.429  -
    100000     0.400  -0.0003
wrote target/benchkit/results.json

$ gpui-benchkit compare baseline.json target/benchkit/results.json
scenario                         metric                     base          new     delta  verdict
Table/rows-1000                  cpu_excl_mean_ms         0.4292       0.4292     +0.0%  ok
Table/rows-100000                cpu_excl_mean_ms         0.3999       0.3999     +0.0%  ok
TableInput/rows-10000            cpu_excl_mean_ms         0.2287       0.2287     +0.0%  ok
TableInput/rows-10000            input_latency_p99_ms     0.2536       0.2536     +0.0%  ok
```

Flat cost from 1k to 100k rows is the point of virtualization; a regression to non-virtualized rendering would show as a superlinear scaling flag.
