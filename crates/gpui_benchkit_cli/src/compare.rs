use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::results::RESULTS_SCHEMA;

#[derive(Debug, Clone)]
pub struct Options {
    pub base: PathBuf,
    pub new: PathBuf,
    pub threshold_pct: f64,
    pub noise_floor_ms: f64,
    pub gpu: bool,
    pub force: bool,
    pub markdown: bool,
}

impl Options {
    pub fn new(base: PathBuf, new: PathBuf) -> Self {
        Options {
            base,
            new,
            threshold_pct: 5.0,
            noise_floor_ms: 0.05,
            gpu: false,
            force: false,
            markdown: false,
        }
    }
}

struct Metric {
    key: &'static str,
    is_ms: bool,
    gpu_only: bool,
    /// Null in both documents skips the metric; null only in NEW is an error, only in BASE is shown as new.
    optional: bool,
    /// Must be a non-negative integer, as `report` writes it.
    count: bool,
    /// Must be finite and non-negative.
    non_negative: bool,
}

const METRICS: [Metric; 7] = [
    Metric {
        key: "cpu_excl_mean_ms",
        is_ms: true,
        gpu_only: false,
        optional: false,
        count: false,
        non_negative: false,
    },
    Metric {
        key: "allocs_per_frame",
        is_ms: false,
        gpu_only: false,
        optional: false,
        count: false,
        non_negative: true,
    },
    Metric {
        key: "bytes_per_frame",
        is_ms: false,
        gpu_only: false,
        optional: true,
        count: false,
        non_negative: true,
    },
    Metric {
        key: "gpu_mean_ms",
        is_ms: true,
        gpu_only: true,
        optional: false,
        count: false,
        non_negative: false,
    },
    Metric {
        key: "input_latency_p50_ms",
        is_ms: true,
        gpu_only: false,
        optional: true,
        count: false,
        non_negative: false,
    },
    Metric {
        key: "input_latency_p99_ms",
        is_ms: true,
        gpu_only: false,
        optional: true,
        count: false,
        non_negative: false,
    },
    Metric {
        key: "batches",
        is_ms: false,
        gpu_only: false,
        optional: true,
        count: true,
        non_negative: false,
    },
];

struct Row {
    scenario: String,
    metric: &'static str,
    /// None when the baseline predates the metric; such a row is shown, never gated.
    base: Option<f64>,
    new: f64,
    regressed: bool,
    /// The whole scenario is missing from BASE.
    new_scenario: bool,
}

fn load(path: &Path) -> Result<Value, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("parsing {}: {e}", path.display()))
}

fn scenarios<'a>(doc: &'a Value, label: &str) -> Result<BTreeMap<String, &'a Value>, String> {
    let rows = doc
        .get("scenarios")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{label}: missing `scenarios` array"))?;
    let mut map = BTreeMap::new();
    for row in rows {
        let part = |k: &str| {
            row.get(k)
                .and_then(Value::as_str)
                .ok_or_else(|| format!("{label}: scenario missing string `{k}`"))
        };
        let key = format!("{}/{}", part("group")?, part("name")?);
        if map.insert(key.clone(), row).is_some() {
            return Err(format!("{label}: duplicate scenario {key}"));
        }
    }
    Ok(map)
}

/// Plain numbers (cpu) or `{"value": n}` objects (stderr-sourced); null or absent is None.
fn metric_value(row: &Value, key: &str) -> Result<Option<f64>, String> {
    let field = match row.get(key) {
        None | Some(Value::Null) => return Ok(None),
        Some(f) => f,
    };
    let number = field.get("value").unwrap_or(field);
    number
        .as_f64()
        .map(Some)
        .ok_or_else(|| format!("`{key}` is not a number: {field}"))
}

fn count_value(row: &Value, key: &str) -> Result<Option<f64>, String> {
    let field = match row.get(key) {
        None | Some(Value::Null) => return Ok(None),
        Some(f) => f,
    };
    field
        .as_u64()
        .map(|n| Some(n as f64))
        .ok_or_else(|| format!("`{key}` must be a non-negative integer: {field}"))
}

fn non_negative_value(row: &Value, key: &str) -> Result<Option<f64>, String> {
    let value = metric_value(row, key)?;
    match value {
        Some(v) if !v.is_finite() || v < 0.0 => {
            Err(format!("`{key}` must be a non-negative finite number: {v}"))
        }
        _ => Ok(value),
    }
}

fn required(
    row: &Value,
    side: &str,
    scenario: &str,
    metric: &Metric,
    path: &Path,
) -> Result<f64, String> {
    let key = metric.key;
    let value = if metric.non_negative {
        non_negative_value(row, key)
    } else {
        metric_value(row, key)
    };
    value
        .map_err(|e| format!("{scenario}: {side} {e}"))?
        .ok_or_else(|| {
            format!(
                "{scenario}: gated metric `{key}` is null in {side} ({}); rerun the report with the data it needs",
                path.display()
            )
        })
}

fn check_headers(base: &Value, new: &Value, opts: &Options) -> Result<(), String> {
    let schema = |d: &Value, label: &str| {
        d.get("schema")
            .and_then(Value::as_u64)
            .ok_or_else(|| format!("{label}: missing numeric `schema`"))
    };
    let (bs, ns) = (schema(base, "BASE")?, schema(new, "NEW")?);
    if bs != ns {
        return Err(format!("schema differs: BASE {bs}, NEW {ns}"));
    }
    if bs != RESULTS_SCHEMA {
        return Err(format!(
            "unsupported schema {bs} (this build reads {RESULTS_SCHEMA})"
        ));
    }
    if opts.force {
        return Ok(());
    }
    if let Some(e) = gpu_mismatch(base, new) {
        return Err(e);
    }
    for field in ["machine", "gpui_rev"] {
        let (b, n) = (without_gpu(base.get(field)), without_gpu(new.get(field)));
        if b != n {
            return Err(format!(
                "`{field}` differs: BASE {}, NEW {}; pass --force to compare anyway",
                b.map_or("missing".into(), |v| v.to_string()),
                n.map_or("missing".into(), |v| v.to_string())
            ));
        }
    }
    Ok(())
}

/// `machine` without `gpu`, which has its own check so older results lacking it still compare.
fn without_gpu(field: Option<&Value>) -> Option<Value> {
    let mut field = field?.clone();
    if let Some(machine) = field.as_object_mut() {
        machine.remove("gpu");
    }
    Some(field)
}

fn machine_gpu(doc: &Value) -> Option<&Value> {
    doc.get("machine")?.get("gpu").filter(|g| !g.is_null())
}

fn gpu_mismatch(base: &Value, new: &Value) -> Option<String> {
    let (b, n) = (machine_gpu(base)?, machine_gpu(new)?);
    (b != n).then(|| {
        format!("`machine.gpu` differs: BASE {b}, NEW {n}; pass --force to compare anyway")
    })
}

/// Set when either side lacks `machine.gpu`, so the GPU was not checked.
fn gpu_unchecked_note(base: &Value, new: &Value, opts: &Options) -> Option<&'static str> {
    if opts.force || (machine_gpu(base).is_some() && machine_gpu(new).is_some()) {
        return None;
    }
    Some("`machine.gpu` is missing from BASE or NEW (older results or undetected); GPU was not checked.")
}

fn regressed(base: f64, new: f64, metric: &Metric, opts: &Options) -> bool {
    let over_threshold = new > base * (1.0 + opts.threshold_pct / 100.0);
    let over_floor = !metric.is_ms || new - base > opts.noise_floor_ms;
    over_threshold && over_floor
}

fn evaluate(base: &Value, new: &Value, opts: &Options) -> Result<Vec<Row>, String> {
    check_headers(base, new, opts)?;
    let base_rows = scenarios(base, "BASE")?;
    let new_rows = scenarios(new, "NEW")?;
    let mut rows = Vec::new();
    for (name, base_row) in &base_rows {
        let new_row = new_rows
            .get(name)
            .ok_or_else(|| format!("scenario {name} is in BASE but missing from NEW"))?;
        for metric in METRICS.iter().filter(|m| opts.gpu || !m.gpu_only) {
            if metric.optional {
                let (b, n) = (
                    present(base_row, "BASE", name, metric)?,
                    present(new_row, "NEW", name, metric)?,
                );
                match (b, n) {
                    (None, None) => continue,
                    (Some(b), Some(n)) => {
                        rows.push(Row {
                            scenario: name.clone(),
                            metric: metric.key,
                            base: Some(b),
                            new: n,
                            regressed: regressed(b, n, metric, opts),
                            new_scenario: false,
                        });
                        continue;
                    }
                    (None, Some(n)) => {
                        rows.push(Row {
                            scenario: name.clone(),
                            metric: metric.key,
                            base: None,
                            new: n,
                            regressed: false,
                            new_scenario: false,
                        });
                        continue;
                    }
                    (Some(_), None) => {
                        return Err(format!(
                            "{name}: `{}` is in BASE but not NEW; the two runs recorded different data",
                            metric.key
                        ));
                    }
                }
            }
            let b = required(base_row, "BASE", name, metric, &opts.base)?;
            let n = required(new_row, "NEW", name, metric, &opts.new)?;
            rows.push(Row {
                scenario: name.clone(),
                metric: metric.key,
                base: Some(b),
                new: n,
                regressed: regressed(b, n, metric, opts),
                new_scenario: false,
            });
        }
    }
    for (name, new_row) in new_rows.iter().filter(|(n, _)| !base_rows.contains_key(*n)) {
        for metric in METRICS.iter().filter(|m| opts.gpu || !m.gpu_only) {
            let n = if metric.optional {
                match present(new_row, "NEW", name, metric)? {
                    Some(n) => n,
                    None => continue,
                }
            } else {
                required(new_row, "NEW", name, metric, &opts.new)?
            };
            rows.push(Row {
                scenario: name.clone(),
                metric: metric.key,
                base: None,
                new: n,
                regressed: false,
                new_scenario: true,
            });
        }
    }
    Ok(rows)
}

fn present(
    row: &Value,
    side: &str,
    scenario: &str,
    metric: &Metric,
) -> Result<Option<f64>, String> {
    let value = if metric.count {
        count_value(row, metric.key)
    } else if metric.non_negative {
        non_negative_value(row, metric.key)
    } else {
        metric_value(row, metric.key)
    };
    value.map_err(|e| format!("{scenario}: {side} {e}"))
}

/// Notes for scenarios and metrics that only NEW has.
fn new_metric_notes(rows: &[Row]) -> Vec<String> {
    let mut scenarios: Vec<&str> = rows
        .iter()
        .filter(|r| r.new_scenario)
        .map(|r| r.scenario.as_str())
        .collect();
    scenarios.dedup();
    let mut notes = Vec::new();
    if !scenarios.is_empty() {
        notes.push(format!(
            "{} scenario(s) new in NEW; not gated until the baseline has them.",
            scenarios.len()
        ));
    }
    notes.extend(METRICS.iter().filter_map(|m| {
        let n = rows
            .iter()
            .filter(|r| r.metric == m.key && r.base.is_none() && !r.new_scenario)
            .count();
        (n > 0).then(|| {
            format!(
                "`{}` is new in NEW for {n} scenario(s); not gated until the baseline has it.",
                m.key
            )
        })
    }));
    notes
}

fn base_cell(base: Option<f64>) -> String {
    base.map_or("—".into(), |b| format!("{b:.4}"))
}

fn delta_pct(base: Option<f64>, new: f64) -> String {
    let Some(base) = base else {
        return "—".into();
    };
    if base == 0.0 {
        return if new == 0.0 {
            "0.0%".into()
        } else {
            "n/a".into()
        };
    }
    format!("{:+.1}%", (new - base) / base * 100.0)
}

fn table(rows: &[Row]) -> String {
    let mut out = format!(
        "{:<32} {:<18} {:>12} {:>12} {:>9}  verdict\n",
        "scenario", "metric", "base", "new", "delta"
    );
    for r in rows {
        let verdict = match (r.regressed, r.base) {
            (true, _) => "REGRESSION",
            (false, None) => "new",
            (false, Some(_)) => "ok",
        };
        out.push_str(&format!(
            "{:<32} {:<18} {:>12} {:>12.4} {:>9}  {}\n",
            r.scenario,
            r.metric,
            base_cell(r.base),
            r.new,
            delta_pct(r.base, r.new),
            verdict
        ));
    }
    for note in new_metric_notes(rows) {
        out.push_str(&format!("note: {note}\n"));
    }
    out
}

fn escape_md(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' | '|' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '&' | '~' => {
                out.push('\\');
                out.push(c);
            }
            '\n' | '\r' => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

fn markdown_notes(opts: &Options) -> Vec<&'static str> {
    let mut notes = Vec::new();
    if !opts.gpu {
        notes.push("GPU time is not gated (pass `--gpu`).");
    }
    if opts.force {
        notes.push("`--force`: machine and gpui revision were not checked.");
    }
    notes
}

fn markdown(rows: &[Row], opts: &Options, gpu_note: Option<&str>) -> String {
    let regressions = rows.iter().filter(|r| r.regressed).count();
    let mut out = match regressions {
        0 => "### ✅ no regressions\n\n".to_string(),
        1 => "### ❌ 1 regression\n\n".to_string(),
        n => format!("### ❌ {n} regressions\n\n"),
    };
    out.push_str("| scenario | metric | base | new | delta | verdict |\n");
    out.push_str("| --- | --- | ---: | ---: | ---: | --- |\n");
    for r in rows {
        let verdict = match (r.regressed, r.base) {
            (true, _) => "❌ **regression**",
            (false, None) => "🆕 new",
            (false, Some(_)) => "ok",
        };
        out.push_str(&format!(
            "| {} | `{}` | {} | {:.4} | {} | {} |\n",
            escape_md(&r.scenario),
            r.metric,
            base_cell(r.base),
            r.new,
            delta_pct(r.base, r.new),
            verdict
        ));
    }
    let notes = markdown_notes(opts)
        .into_iter()
        .map(String::from)
        .chain(new_metric_notes(rows))
        .chain(gpu_note.map(String::from));
    for note in notes {
        out.push_str(&format!("\n> {note}\n"));
    }
    out
}

fn markdown_refusal(error: &str) -> String {
    let longest_run = error
        .split(|c| c != '`')
        .map(str::len)
        .max()
        .unwrap_or_default();
    let fence = "`".repeat(longest_run.max(2) + 1);
    format!("### ⚠️ compare refused\n\n{fence}\n{error}\n{fence}\n")
}

/// Markdown for an error raised before any rows exist; usage text is dropped.
pub fn markdown_error(error: &str) -> String {
    markdown_refusal(error.split("\nusage:").next().unwrap_or(error))
}

/// Stdout text and the process exit code: 0 clean, 1 regression.
fn execute(opts: &Options) -> (String, Result<i32, String>) {
    let refuse = |e: String| {
        let out = if opts.markdown {
            markdown_refusal(&e)
        } else {
            String::new()
        };
        (out, Err(e))
    };
    if !opts.threshold_pct.is_finite() || opts.threshold_pct < 0.0 {
        return refuse(format!("invalid --threshold {}", opts.threshold_pct));
    }
    if !opts.noise_floor_ms.is_finite() || opts.noise_floor_ms < 0.0 {
        return refuse(format!("invalid --noise-floor-ms {}", opts.noise_floor_ms));
    }
    let evaluated = load(&opts.base)
        .and_then(|base| Ok((base, load(&opts.new)?)))
        .and_then(|(base, new)| {
            let rows = evaluate(&base, &new, opts)?;
            Ok((rows, gpu_unchecked_note(&base, &new, opts)))
        });
    let (rows, gpu_note) = match evaluated {
        Ok(v) => v,
        Err(e) => return refuse(e),
    };
    let out = if opts.markdown {
        markdown(&rows, opts, gpu_note)
    } else {
        if let Some(note) = gpu_note {
            eprintln!("note: {note}");
        }
        table(&rows)
    };
    (out, Ok(i32::from(rows.iter().any(|r| r.regressed))))
}

/// Returns the process exit code: 0 clean, 1 regression.
pub fn run(opts: &Options) -> Result<i32, String> {
    let (out, code) = execute(opts);
    print!("{out}");
    code
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn temp(name: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "benchkit-compare-{name}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn row(name: &str, cpu: f64, allocs: Value, gpu: Value) -> Value {
        json!({"group": "Demo", "name": name, "cpu_excl_mean_ms": cpu,
               "allocs_per_frame": allocs, "gpu_mean_ms": gpu})
    }

    fn sourced(v: f64) -> Value {
        json!({"value": v, "source": "stderr"})
    }

    fn doc(rows: Vec<Value>) -> Value {
        json!({"schema": 1, "gpui_rev": "abc", "machine": {"os": "macos", "model": "M1"},
               "scenarios": rows})
    }

    fn simple(cpu: f64) -> Value {
        doc(vec![row("a", cpu, sourced(7.0), sourced(0.2))])
    }

    fn exec(base: &Value, new: &Value, tweak: impl FnOnce(&mut Options)) -> Result<i32, String> {
        let dir = temp("run");
        fs::write(dir.join("base.json"), base.to_string()).unwrap();
        fs::write(dir.join("new.json"), new.to_string()).unwrap();
        let mut o = Options::new(dir.join("base.json"), dir.join("new.json"));
        tweak(&mut o);
        run(&o)
    }

    #[test]
    fn compare_flags_regression() {
        assert_eq!(exec(&simple(10.0), &simple(10.6), |_| {}), Ok(1));
        assert_eq!(exec(&simple(10.0), &simple(10.4), |_| {}), Ok(0));
    }

    fn with_input(mut doc: Value, p50: f64, p99: f64) -> Value {
        doc["scenarios"][0]["input_latency_p50_ms"] = json!(p50);
        doc["scenarios"][0]["input_latency_p99_ms"] = json!(p99);
        doc
    }

    #[test]
    fn compare_gates_input_latency_p99() {
        let base = with_input(simple(10.0), 1.0, 2.0);
        assert_eq!(
            exec(&base, &with_input(simple(10.0), 1.0, 2.05), |_| {}),
            Ok(0)
        );
        assert_eq!(
            exec(&base, &with_input(simple(10.0), 1.0, 2.5), |_| {}),
            Ok(1)
        );
    }

    #[test]
    fn compare_skips_input_metrics_absent_in_both_and_errors_on_base_only() {
        assert_eq!(exec(&simple(10.0), &simple(10.0), |_| {}), Ok(0));
        let err = exec(&with_input(simple(10.0), 1.0, 2.0), &simple(10.0), |_| {}).unwrap_err();
        assert!(
            err.contains("input_latency_p50_ms") && err.contains("in BASE but not NEW"),
            "{err}"
        );
    }

    fn run_on_disk(base: &Value, new: &Value, markdown: bool) -> (String, Result<i32, String>) {
        let dir = temp("out");
        fs::write(dir.join("base.json"), base.to_string()).unwrap();
        fs::write(dir.join("new.json"), new.to_string()).unwrap();
        let mut o = Options::new(dir.join("base.json"), dir.join("new.json"));
        o.markdown = markdown;
        execute(&o)
    }

    #[test]
    fn compare_shows_input_latency_only_in_new_as_new() {
        let (out, code) = run_on_disk(
            &simple(10.0),
            &with_input(simple(10.0), 900.0, 999.0),
            false,
        );
        assert_eq!(code, Ok(0));
        for key in ["input_latency_p50_ms", "input_latency_p99_ms"] {
            let line = out
                .lines()
                .find(|l| l.contains(key) && l.contains("Demo/a"))
                .unwrap();
            assert!(line.contains('—') && line.ends_with("new"), "{line}");
        }
        assert!(
            out.contains("note: `input_latency_p50_ms` is new in NEW for 1 scenario(s); not gated until the baseline has it."),
            "{out}"
        );
    }

    fn with_batches(mut doc: Value, batches: u64) -> Value {
        doc["scenarios"][0]["batches"] = json!(batches);
        doc
    }

    #[test]
    fn compare_gates_batches_without_noise_floor() {
        let base = with_batches(simple(10.0), 20);
        let same = with_batches(simple(10.0), 20);
        assert_eq!(exec(&base, &same, |o| o.noise_floor_ms = 100.0), Ok(0));
        let more = with_batches(simple(10.0), 30);
        assert_eq!(exec(&base, &more, |o| o.noise_floor_ms = 100.0), Ok(1));
    }

    #[test]
    fn compare_refuses_invalid_batch_counts_in_either_file() {
        let good = with_batches(simple(10.0), 20);
        for bad in [json!(-1), json!(1.5)] {
            let mut doc = simple(10.0);
            doc["scenarios"][0]["batches"] = bad.clone();
            for (base, new, side) in [(&good, &doc, "NEW"), (&doc, &good, "BASE")] {
                let err = exec(base, new, |_| {}).unwrap_err();
                assert!(
                    err.contains(&format!(
                        "a: {side} `batches` must be a non-negative integer: {bad}"
                    )),
                    "{err}"
                );
            }
        }
    }

    #[test]
    fn compare_errors_when_batches_are_in_base_only() {
        for new in [simple(10.0), with_batches_null(simple(10.0))] {
            let err = exec(&with_batches(simple(10.0), 20), &new, |_| {}).unwrap_err();
            assert!(
                err.contains("`batches`") && err.contains("in BASE but not NEW"),
                "{err}"
            );
        }
    }

    fn with_batches_null(mut doc: Value) -> Value {
        doc["scenarios"][0]["batches"] = Value::Null;
        doc
    }

    #[test]
    fn compare_shows_batches_only_in_new_without_gating() {
        for base in [simple(10.0), with_batches_null(simple(10.0))] {
            let new = with_batches(simple(10.0), 1_000_000);
            assert_eq!(exec(&base, &new, |_| {}), Ok(0));
            let (out, code) = run_on_disk(&base, &new, false);
            assert_eq!(code, Ok(0));
            let line = out.lines().find(|l| l.contains("batches")).unwrap();
            assert!(
                line.contains("Demo/a") && line.contains("1000000.0000") && line.contains('—'),
                "{line}"
            );
            assert!(line.ends_with("  new"), "{line}");
            assert!(
                out.ends_with("note: `batches` is new in NEW for 1 scenario(s); not gated until the baseline has it.\n"),
                "{out}"
            );
            assert!(!out.contains("REGRESSION"), "{out}");
        }
    }

    #[test]
    fn markdown_shows_new_metric_row_and_note() {
        let new = with_batches(simple(10.0), 1_000_000);
        let (out, code) = run_on_disk(&simple(10.0), &new, true);
        assert_eq!(code, Ok(0));
        assert!(out.starts_with("### ✅ no regressions"), "{out}");
        assert!(
            out.contains("| Demo/a | `batches` | — | 1000000.0000 | — | 🆕 new |"),
            "{out}"
        );
        assert!(
            out.contains("\n> `batches` is new in NEW for 1 scenario(s); not gated until the baseline has it.\n"),
            "{out}"
        );
    }

    #[test]
    fn new_metric_note_counts_scenarios_and_keeps_other_gating() {
        let base = doc(vec![
            row("a", 10.0, sourced(7.0), sourced(0.2)),
            row("b", 10.0, sourced(7.0), sourced(0.2)),
            row("c", 10.0, sourced(7.0), sourced(0.2)),
        ]);
        let mut new = base.clone();
        for i in [0, 1] {
            new["scenarios"][i]["batches"] = json!(5);
        }
        new["scenarios"][2]["cpu_excl_mean_ms"] = json!(20.0);
        let (out, code) = run_on_disk(&base, &new, false);
        assert_eq!(code, Ok(1));
        assert!(
            out.contains("`batches` is new in NEW for 2 scenario(s)"),
            "{out}"
        );
        assert_eq!(out.matches("is new in NEW").count(), 1, "{out}");
    }

    #[test]
    fn scenario_only_in_new_is_shown_as_new_and_never_gated() {
        let note = "2 scenario(s) new in NEW; not gated until the baseline has them.";
        let mut new = simple(10.0);
        let scenarios = new["scenarios"].as_array_mut().unwrap();
        let mut extra = row("extra", 9999.0, sourced(7e6), sourced(0.2));
        extra["batches"] = json!(5_000_000);
        scenarios.push(extra);
        scenarios.push(row("extra2", 1.0, sourced(1.0), sourced(0.2)));
        let (out, code) = run_on_disk(&simple(10.0), &new, false);
        assert_eq!(code, Ok(0));
        for metric in ["cpu_excl_mean_ms", "allocs_per_frame", "batches"] {
            let line = out
                .lines()
                .find(|l| l.contains("Demo/extra ") && l.contains(metric))
                .unwrap_or_else(|| panic!("{metric}: {out}"));
            assert!(line.contains('—') && line.ends_with("  new"), "{line}");
        }
        assert!(
            !out.contains("REGRESSION") && !out.contains("gpu_mean_ms"),
            "{out}"
        );
        assert_eq!(out.matches("note: ").count(), 1, "{out}");
        assert!(out.ends_with(&format!("note: {note}\n")), "{out}");
        let (md, code) = run_on_disk(&simple(10.0), &new, true);
        assert_eq!(code, Ok(0));
        assert!(md.starts_with("### ✅ no regressions"), "{md}");
        assert!(
            md.contains("| Demo/extra | `cpu_excl_mean_ms` | — | 9999.0000 | — | 🆕 new |"),
            "{md}"
        );
        assert!(md.contains(&format!("\n> {note}\n")), "{md}");
    }

    #[test]
    fn scenario_only_in_new_must_have_the_required_metrics() {
        let with_extra = |extra: Value| {
            let mut new = simple(10.0);
            new["scenarios"].as_array_mut().unwrap().push(extra);
            new
        };
        let no_allocs = with_extra(row("extra", 1.0, Value::Null, sourced(0.2)));
        let err = exec(&simple(10.0), &no_allocs, |_| {}).unwrap_err();
        assert!(
            err.contains("Demo/extra") && err.contains("`allocs_per_frame` is null in NEW"),
            "{err}"
        );

        let no_gpu = with_extra(row("extra", 1.0, sourced(1.0), Value::Null));
        assert_eq!(exec(&simple(10.0), &no_gpu, |_| {}), Ok(0));
        let err = exec(&simple(10.0), &no_gpu, |o| o.gpu = true).unwrap_err();
        assert!(
            err.contains("Demo/extra") && err.contains("`gpu_mean_ms` is null in NEW"),
            "{err}"
        );

        let empty = with_extra(json!({"group": "Demo", "name": "extra"}));
        let err = exec(&simple(10.0), &empty, |_| {}).unwrap_err();
        assert!(
            err.contains("Demo/extra") && err.contains("`cpu_excl_mean_ms` is null in NEW"),
            "{err}"
        );
    }

    #[test]
    fn scenario_only_in_base_still_errors() {
        let mut base = simple(10.0);
        base["scenarios"].as_array_mut().unwrap().push(row(
            "gone",
            1.0,
            sourced(1.0),
            sourced(0.2),
        ));
        let err = exec(&base, &simple(10.0), |_| {}).unwrap_err();
        assert!(
            err.contains("Demo/gone") && err.contains("missing from NEW"),
            "{err}"
        );
    }

    fn with_bytes(mut doc: Value, bytes: Value) -> Value {
        doc["scenarios"][0]["bytes_per_frame"] = bytes;
        doc
    }

    #[test]
    fn compare_gates_bytes_alone_without_noise_floor() {
        let base = with_bytes(simple(10.0), sourced(1000.0));
        let same = with_bytes(simple(10.0), sourced(1040.0));
        assert_eq!(exec(&base, &same, |o| o.noise_floor_ms = 100.0), Ok(0));
        let more = with_bytes(simple(10.0), sourced(1060.0));
        assert_eq!(exec(&base, &more, |o| o.noise_floor_ms = 100.0), Ok(1));
        let rows = evaluate(&base, &more, &Options::new("b".into(), "n".into())).unwrap();
        let flagged: Vec<_> = rows
            .iter()
            .filter(|r| r.regressed)
            .map(|r| r.metric)
            .collect();
        assert_eq!(flagged, ["bytes_per_frame"]);
    }

    #[test]
    fn compare_skips_bytes_absent_in_both_errors_on_base_only_and_shows_new_only() {
        let with = with_bytes(simple(10.0), sourced(1000.0));
        let null = with_bytes(simple(10.0), Value::Null);
        assert_eq!(exec(&null, &simple(10.0), |_| {}), Ok(0));
        for (base, new) in [(&with, &simple(10.0)), (&with, &null)] {
            let err = exec(base, new, |_| {}).unwrap_err();
            assert!(
                err.contains("`bytes_per_frame` is in BASE but not NEW"),
                "{err}"
            );
        }
        let (out, code) = run_on_disk(&simple(10.0), &with, false);
        assert_eq!(code, Ok(0));
        assert!(
            out.contains("`bytes_per_frame` is new in NEW for 1 scenario(s)"),
            "{out}"
        );
    }

    #[test]
    fn compare_refuses_invalid_bytes_in_either_file() {
        let good = with_bytes(simple(10.0), sourced(1000.0));
        for bad in [json!(-1.0), json!({"value": -8.5}), json!("lots")] {
            let doc = with_bytes(simple(10.0), bad.clone());
            for (base, new, side) in [(&good, &doc, "NEW"), (&doc, &good, "BASE")] {
                let err = exec(base, new, |_| {}).unwrap_err();
                assert!(
                    err.contains(&format!("a: {side} `bytes_per_frame`")),
                    "{bad}: {err}"
                );
            }
        }
    }

    #[test]
    fn compare_refuses_negative_allocs_in_either_file() {
        let bad = doc(vec![row("a", 10.0, sourced(-3.0), sourced(0.2))]);
        for (base, new, side) in [(&simple(10.0), &bad, "NEW"), (&bad, &simple(10.0), "BASE")] {
            let err = exec(base, new, |_| {}).unwrap_err();
            assert!(
                err.contains(&format!(
                    "a: {side} `allocs_per_frame` must be a non-negative finite number"
                )),
                "{err}"
            );
        }
    }

    #[test]
    fn compare_noise_floor() {
        assert_eq!(exec(&simple(0.02), &simple(0.03), |_| {}), Ok(0));
        assert_eq!(
            exec(&simple(0.02), &simple(0.03), |o| o.noise_floor_ms = 0.0),
            Ok(1)
        );
    }

    #[test]
    fn compare_allocs_ignore_noise_floor() {
        let new = doc(vec![row("a", 10.0, sourced(8.0), sourced(0.2))]);
        assert_eq!(
            exec(&simple(10.0), &new, |o| o.noise_floor_ms = 100.0),
            Ok(1)
        );
    }

    #[test]
    fn compare_gpu_gated_only_with_flag() {
        let new = doc(vec![row("a", 10.0, sourced(7.0), sourced(0.9))]);
        assert_eq!(exec(&simple(10.0), &new, |_| {}), Ok(0));
        assert_eq!(exec(&simple(10.0), &new, |o| o.gpu = true), Ok(1));
    }

    #[test]
    fn compare_refuses_machine_mismatch() {
        let mut other = simple(10.0);
        other["machine"]["model"] = json!("M3");
        let err = exec(&simple(10.0), &other, |_| {}).unwrap_err();
        assert!(err.contains("machine"), "{err}");
        assert_eq!(exec(&simple(10.0), &other, |o| o.force = true), Ok(0));
        let mut slow = simple(12.0);
        slow["machine"]["model"] = json!("M3");
        assert_eq!(exec(&simple(10.0), &slow, |o| o.force = true), Ok(1));
    }

    fn with_gpu(mut d: Value, gpu: Value) -> Value {
        d["machine"]["gpu"] = gpu;
        d
    }

    fn gpu(name: &str, driver: &str) -> Value {
        json!({"name": name, "driver": driver})
    }

    #[test]
    fn compare_refuses_gpu_name_or_driver_mismatch_and_force_overrides() {
        let base = with_gpu(simple(10.0), gpu("Iris Xe", "Mesa 23.2"));
        for other in [gpu("UHD 620", "Mesa 23.2"), gpu("Iris Xe", "Mesa 24.0")] {
            let new = with_gpu(simple(10.0), other);
            let err = exec(&base, &new, |_| {}).unwrap_err();
            assert!(err.contains("machine.gpu"), "{err}");
            assert_eq!(exec(&base, &new, |o| o.force = true), Ok(0));
        }
    }

    #[test]
    fn compare_accepts_matching_gpu() {
        let g = gpu("Iris Xe", "Mesa 23.2");
        let (a, b) = (with_gpu(simple(10.0), g.clone()), with_gpu(simple(10.0), g));
        assert_eq!(exec(&a, &b, |_| {}), Ok(0));
    }

    #[test]
    fn compare_notes_but_does_not_refuse_absent_or_null_gpu() {
        let with = with_gpu(simple(10.0), gpu("Iris Xe", "Mesa 23.2"));
        let null = with_gpu(simple(10.0), Value::Null);
        for (a, b) in [
            (&with, &simple(10.0)),
            (&simple(10.0), &with),
            (&with, &null),
        ] {
            assert_eq!(exec(a, b, |_| {}), Ok(0));
            assert!(gpu_unchecked_note(a, b, &Options::new("b".into(), "n".into())).is_some());
        }
        let both = gpu_unchecked_note(&with, &with, &Options::new("b".into(), "n".into()));
        assert!(both.is_none());
    }

    #[test]
    fn markdown_carries_gpu_unchecked_note() {
        let opts = md_opts();
        let rows = evaluate(&simple(10.0), &simple(10.0), &opts).unwrap();
        let note = gpu_unchecked_note(&simple(10.0), &simple(10.0), &opts);
        assert!(markdown(&rows, &opts, note).contains("GPU was not checked"));
    }

    #[test]
    fn compare_refuses_vulkaninfo_driver_version_change() {
        let summary = |version: &str| {
            format!("GPU0:\n\tdriverVersion = {version}\n\tdeviceType = PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU\n\tdeviceName = Intel(R) Graphics\n\tdriverName = Intel\n\tdriverInfo =\n")
        };
        let gpu = |v: &str| {
            crate::results::parse_vulkaninfo(&summary(v))
                .unwrap()
                .to_json()
        };
        let base = with_gpu(simple(10.0), gpu("23.2.1"));
        let new = with_gpu(simple(10.0), gpu("24.0.0"));
        let err = exec(&base, &new, |_| {}).unwrap_err();
        assert!(err.contains("machine.gpu"), "{err}");
    }

    #[test]
    fn compare_refuses_gpui_rev_mismatch() {
        let mut other = simple(10.0);
        other["gpui_rev"] = json!("def");
        let err = exec(&simple(10.0), &other, |_| {}).unwrap_err();
        assert!(err.contains("gpui_rev"), "{err}");
    }

    #[test]
    fn compare_refuses_schema_mismatch() {
        let mut other = simple(10.0);
        other["schema"] = json!(2);
        let err = exec(&simple(10.0), &other, |o| o.force = true).unwrap_err();
        assert!(err.contains("schema"), "{err}");
    }

    #[test]
    fn compare_missing_scenario_is_error() {
        let base = doc(vec![
            row("a", 1.0, sourced(1.0), Value::Null),
            row("b", 1.0, sourced(1.0), Value::Null),
        ]);
        let new = doc(vec![row("a", 1.0, sourced(1.0), Value::Null)]);
        let err = exec(&base, &new, |_| {}).unwrap_err();
        assert!(
            err.contains("Demo/b") && err.contains("missing from NEW"),
            "{err}"
        );
    }

    #[test]
    fn compare_null_gated_metric_is_error() {
        let nulled = doc(vec![row("a", 10.0, Value::Null, sourced(0.2))]);
        for (base, new, side) in [
            (&nulled, &simple(10.0), "BASE"),
            (&simple(10.0), &nulled, "NEW"),
        ] {
            let err = exec(base, new, |_| {}).unwrap_err();
            assert!(
                err.contains("Demo/a") && err.contains("allocs_per_frame") && err.contains(side),
                "{err}"
            );
        }
    }

    #[test]
    fn compare_null_gpu_is_error_only_with_flag() {
        let no_gpu = doc(vec![row("a", 10.0, sourced(7.0), Value::Null)]);
        assert_eq!(exec(&no_gpu, &no_gpu, |_| {}), Ok(0));
        let err = exec(&no_gpu, &no_gpu, |o| o.gpu = true).unwrap_err();
        assert!(err.contains("gpu_mean_ms"), "{err}");
    }

    #[test]
    fn compare_zero_base_regresses_on_any_increase() {
        let base = doc(vec![row("a", 10.0, sourced(0.0), Value::Null)]);
        let new = doc(vec![row("a", 10.0, sourced(1.0), Value::Null)]);
        assert_eq!(exec(&base, &new, |_| {}), Ok(1));
    }

    #[test]
    fn table_has_row_per_metric_with_verdict() {
        let rows = evaluate(
            &simple(10.0),
            &simple(10.6),
            &Options::new("b".into(), "n".into()),
        )
        .unwrap();
        let text = table(&rows);
        assert_eq!(rows.len(), 2);
        assert!(
            text.contains("cpu_excl_mean_ms")
                && text.contains("+6.0%")
                && text.contains("REGRESSION"),
            "{text}"
        );
        assert!(
            text.contains("allocs_per_frame") && text.contains("ok"),
            "{text}"
        );
    }

    fn md_opts() -> Options {
        Options {
            markdown: true,
            ..Options::new("b".into(), "n".into())
        }
    }

    fn two_metric_rows(new_cpu: f64) -> Vec<Row> {
        evaluate(&simple(10.0), &simple(new_cpu), &md_opts()).unwrap()
    }

    #[test]
    fn markdown_regression_has_header_table_and_verdicts() {
        let text = markdown(&two_metric_rows(10.6), &md_opts(), None);
        let expected = "### ❌ 1 regression\n\n\
            | scenario | metric | base | new | delta | verdict |\n\
            | --- | --- | ---: | ---: | ---: | --- |\n\
            | Demo/a | `cpu_excl_mean_ms` | 10.0000 | 10.6000 | +6.0% | ❌ **regression** |\n\
            | Demo/a | `allocs_per_frame` | 7.0000 | 7.0000 | +0.0% | ok |\n\
            \n> GPU time is not gated (pass `--gpu`).\n";
        assert_eq!(text, expected);
    }

    #[test]
    fn markdown_clean_run_says_no_regressions() {
        let text = markdown(&two_metric_rows(10.0), &md_opts(), None);
        assert!(text.starts_with("### ✅ no regressions\n"), "{text}");
        assert!(!text.contains("regression**"), "{text}");
    }

    #[test]
    fn markdown_counts_plural_regressions_and_notes_gpu_and_force() {
        let new = doc(vec![row("a", 20.0, sourced(9.0), sourced(0.2))]);
        let opts = Options {
            gpu: true,
            force: true,
            ..md_opts()
        };
        let text = markdown(&evaluate(&simple(10.0), &new, &opts).unwrap(), &opts, None);
        assert!(text.starts_with("### ❌ 2 regressions\n"), "{text}");
        assert!(!text.contains("not gated"), "{text}");
        assert!(text.contains("`--force`"), "{text}");
        assert!(text.contains("`gpu_mean_ms`"), "{text}");
    }

    #[test]
    fn markdown_escapes_pipes_and_newlines_in_scenario_names() {
        let mut base = simple(10.0);
        base["scenarios"][0]["name"] = json!("a|b\n<x>");
        let rows = evaluate(&base, &base, &md_opts()).unwrap();
        let text = markdown(&rows, &md_opts(), None);
        assert!(text.contains("| Demo/a\\|b \\<x\\> |"), "{text}");
        for line in text.lines().filter(|l| l.starts_with("| Demo")) {
            assert_eq!(line.replace("\\|", "").matches('|').count(), 7, "{line}");
        }
    }

    #[test]
    fn markdown_refusal_fences_the_error_past_any_backtick_run() {
        let text = markdown_refusal("`machine` differs\nsecond | ```line");
        assert_eq!(
            text,
            "### ⚠️ compare refused\n\n````\n`machine` differs\nsecond | ```line\n````\n"
        );
    }

    #[test]
    fn markdown_keeps_exit_codes() {
        let tweak = |o: &mut Options| o.markdown = true;
        assert_eq!(exec(&simple(10.0), &simple(10.6), tweak), Ok(1));
        assert_eq!(exec(&simple(10.0), &simple(10.4), tweak), Ok(0));
        let mut other = simple(10.0);
        other["machine"]["model"] = json!("M3");
        let err = exec(&simple(10.0), &other, tweak).unwrap_err();
        assert!(err.contains("machine"), "{err}");
    }

    #[test]
    fn markdown_refuses_invalid_numeric_options_with_exit_2_text() {
        let dir = temp("invalid");
        fs::write(dir.join("b.json"), simple(10.0).to_string()).unwrap();
        let opts = Options {
            threshold_pct: -1.0,
            markdown: true,
            ..Options::new(dir.join("b.json"), dir.join("b.json"))
        };
        let (out, code) = execute(&opts);
        assert_eq!(
            out,
            "### ⚠️ compare refused\n\n```\ninvalid --threshold -1\n```\n"
        );
        assert_eq!(code, Err("invalid --threshold -1".into()));
        let opts = Options {
            threshold_pct: 5.0,
            noise_floor_ms: -0.5,
            ..opts
        };
        assert!(execute(&opts).0.contains("invalid --noise-floor-ms -0.5"));
        let plain = Options {
            markdown: false,
            ..opts
        };
        assert_eq!(execute(&plain).0, "");
    }

    #[test]
    fn markdown_error_drops_usage_text() {
        let text = markdown_error("unknown argument `--x`\nusage: gpui-benchkit report");
        assert_eq!(
            text,
            "### ⚠️ compare refused\n\n```\nunknown argument `--x`\n```\n"
        );
    }

    #[test]
    fn markdown_renders_bytes_per_frame() {
        let with_bytes = |bytes: f64| {
            let mut d = simple(10.0);
            d["scenarios"][0]["bytes_per_frame"] = sourced(bytes);
            d
        };
        let rows = evaluate(&with_bytes(1000.0), &with_bytes(1200.0), &md_opts()).unwrap();
        let text = markdown(&rows, &md_opts(), None);
        assert!(text.starts_with("### ❌ 1 regression\n"), "{text}");
        assert!(
            text.contains("| Demo/a | `bytes_per_frame` | 1000.0000 | 1200.0000 | +20.0% | ❌ **regression** |"),
            "{text}"
        );
    }
}
