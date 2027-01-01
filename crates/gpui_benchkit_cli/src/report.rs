use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::criterion;
use crate::results::{self, RESULTS_SCHEMA};
use crate::scaling::{self, Sample};
use crate::stderr::{self, StderrStats};

#[derive(Debug, Clone)]
pub struct Options {
    /// Explicit `--target`; wins over `target_env`.
    pub target: Option<PathBuf>,
    /// `CARGO_TARGET_DIR`, passed in so it is testable; else `<workspace>/target`.
    pub target_env: Option<PathBuf>,
    /// Explicit `Cargo.lock`; else the nearest one above the current directory.
    pub lockfile: Option<PathBuf>,
    pub log: Option<PathBuf>,
    pub out: Option<PathBuf>,
    pub allow_mixed: bool,
    pub no_git: bool,
    /// Last-segment slope over first-segment slope that flags a scaling series as superlinear.
    pub scaling_factor: f64,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            target: None,
            target_env: None,
            lockfile: None,
            log: None,
            out: None,
            allow_mixed: false,
            no_git: false,
            scaling_factor: scaling::DEFAULT_FACTOR,
        }
    }
}

#[derive(Debug)]
pub struct Failure {
    pub scenario: String,
    pub check: String,
    pub detail: String,
}

#[derive(Debug)]
pub struct Outcome {
    pub results: Value,
    /// The resolved target dir.
    pub target: PathBuf,
    pub failures: Vec<Failure>,
    /// Scenarios over their declared budget; their numbers are still written.
    pub over_budget: Vec<Failure>,
    pub warnings: Vec<String>,
    pub scaling: Vec<scaling::Series>,
}

/// Side-file schema this report reads; written by `gpui_benchkit::record::SIDE_SCHEMA`.
const SIDE_SCHEMA: u64 = 3;
/// The only measurement whose primary metric is time, which the `*_ms` fields assume.
const WALL_TIME: &str = "wall-time";

struct DeclaredCadence {
    pushes: u64,
    span: u64,
    min_pushes: u64,
    ok: Option<bool>,
}

struct DeclaredInputs {
    min_response: f64,
    input_frames: u64,
    responded: u64,
    dispatched: u64,
    latency_p50_ns: Option<f64>,
    latency_p99_ns: Option<f64>,
    dispatch_p99_ns: Option<f64>,
}

/// Why declared inputs have no proof, if they have none.
fn unproven_inputs(i: &DeclaredInputs) -> Option<String> {
    if i.dispatched == 0 || i.input_frames == 0 {
        return Some("declared inputs but none were dispatched in measured frames".into());
    }
    if (i.responded as f64) < i.input_frames as f64 * i.min_response {
        return Some(format!(
            "{} of {} input frames redrew, need {:.0}%; the events missed their target \
             or the handlers did not invalidate",
            i.responded,
            i.input_frames,
            i.min_response * 100.
        ));
    }
    None
}

struct Side {
    group: String,
    name: String,
    run_id: String,
    /// Workspace root the bench ran in; absent in side files from before the key existed.
    workspace: Option<PathBuf>,
    measurement: String,
    cadence: Option<DeclaredCadence>,
    cadence_raw: Value,
    inputs: Option<DeclaredInputs>,
    inputs_raw: Value,
    budget_ms: Option<f64>,
    scaling: Option<(String, u64)>,
    frames: u64,
    excluded_ns: f64,
    primitives: Value,
    batches: Option<u64>,
    checks: Value,
    failed: Option<(String, String)>,
}

fn side_files(target: &Path) -> Result<Vec<PathBuf>, String> {
    let root = target.join("benchkit");
    let groups = fs::read_dir(&root).map_err(|e| {
        format!(
            "cannot read {} (run the benches first): {e}",
            root.display()
        )
    })?;
    let mut files = Vec::new();
    for group in groups {
        let group = group.map_err(|e| format!("reading {}: {e}", root.display()))?;
        if !group.path().is_dir() {
            continue;
        }
        let entries = fs::read_dir(group.path())
            .map_err(|e| format!("reading {}: {e}", group.path().display()))?;
        for entry in entries {
            let path = entry
                .map_err(|e| format!("reading {}: {e}", group.path().display()))?
                .path();
            if path.extension().is_some_and(|x| x == "json") {
                files.push(path);
            }
        }
    }
    files.sort();
    Ok(files)
}

fn read_side(path: &Path) -> Result<Side, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    let v: Value =
        serde_json::from_str(&text).map_err(|e| format!("parsing {}: {e}", path.display()))?;
    let str_field = |f: &str| {
        v.get(f)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| format!("{}: missing string `{f}`", path.display()))
    };
    let num_field = |f: &str| {
        v.get(f)
            .and_then(Value::as_f64)
            .ok_or_else(|| format!("{}: missing number `{f}`", path.display()))
    };
    let schema = num_field("schema")? as u64;
    if schema != SIDE_SCHEMA {
        return Err(format!(
            "{}: side-file schema {schema}, this gpui-benchkit reads {SIDE_SCHEMA}; \
             rerun the benches with a matching gpui_benchkit",
            path.display()
        ));
    }
    let cadence = match v.get("cadence") {
        None | Some(Value::Null) => None,
        Some(c) => {
            let count = |f: &str| {
                c.get(f)
                    .and_then(Value::as_u64)
                    .ok_or_else(|| format!("{}: cadence is missing integer `{f}`", path.display()))
            };
            Some(DeclaredCadence {
                pushes: count("pushes")?,
                span: count("span")?,
                min_pushes: count("min_pushes")?,
                ok: c.get("ok").and_then(Value::as_bool),
            })
        }
    };
    let inputs = match v.get("inputs") {
        None | Some(Value::Null) => None,
        Some(i) => Some(read_inputs(i).map_err(|e| format!("{}: {e}", path.display()))?),
    };
    let budget_ms =
        match v.get("budget_ms") {
            None | Some(Value::Null) => None,
            Some(b) => Some(b.as_f64().filter(|b| *b > 0.).ok_or_else(|| {
                format!("{}: `budget_ms` must be a positive number", path.display())
            })?),
        };
    let scaling = match (v.get("series"), v.get("entities")) {
        (None | Some(Value::Null), None | Some(Value::Null)) => None,
        (Some(series), Some(entities)) => {
            let series = series.as_str().filter(|s| !s.is_empty());
            let entities = entities.as_u64().filter(|e| *e > 0);
            match (series, entities) {
                (Some(s), Some(e)) => Some((s.to_string(), e)),
                _ => {
                    return Err(format!(
                        "{}: `series` must be a non-empty string and `entities` a positive integer",
                        path.display()
                    ))
                }
            }
        }
        _ => {
            return Err(format!(
                "{}: `series` and `entities` must be set together",
                path.display()
            ))
        }
    };
    let failed = match v.get("failed") {
        None | Some(Value::Null) => None,
        Some(f) => {
            let part = |k: &str| f.get(k).and_then(Value::as_str).unwrap_or("?").to_string();
            Some((part("check"), part("detail")))
        }
    };
    Ok(Side {
        group: str_field("group")?,
        name: str_field("scenario")?,
        run_id: str_field("run_id")?,
        workspace: match v.get("workspace") {
            None | Some(Value::Null) => None,
            Some(w) => Some(PathBuf::from(w.as_str().ok_or_else(|| {
                format!("{}: `workspace` must be a string", path.display())
            })?)),
        },
        measurement: str_field("measurement")?,
        cadence,
        cadence_raw: v.get("cadence").cloned().unwrap_or(Value::Null),
        inputs,
        inputs_raw: v.get("inputs").cloned().unwrap_or(Value::Null),
        budget_ms,
        scaling,
        frames: num_field("frames")? as u64,
        excluded_ns: num_field("excluded_ns")?,
        primitives: v.get("primitives").cloned().unwrap_or_else(|| json!({})),
        batches: match v.get("batches") {
            None | Some(Value::Null) => None,
            Some(b) => Some(b.as_u64().ok_or_else(|| {
                format!(
                    "{}: `batches` must be a non-negative integer",
                    path.display()
                )
            })?),
        },
        checks: v.get("checks").cloned().unwrap_or_else(|| json!([])),
        failed,
    })
}

fn read_inputs(i: &Value) -> Result<DeclaredInputs, String> {
    let count = |f: &str| {
        i.get(f)
            .and_then(Value::as_u64)
            .ok_or_else(|| format!("inputs is missing integer `{f}`"))
    };
    let quantile =
        |block: &str, q: &str| i.get(block).and_then(|b| b.get(q)).and_then(Value::as_f64);
    let dispatched = i
        .get("dispatched")
        .and_then(Value::as_object)
        .ok_or("inputs is missing object `dispatched`")?
        .values()
        .map(|n| n.as_u64().ok_or("inputs.dispatched holds a non-integer"))
        .sum::<Result<u64, _>>()?;
    Ok(DeclaredInputs {
        min_response: i
            .get("min_response")
            .and_then(Value::as_f64)
            .filter(|r| *r > 0. && *r <= 1.)
            .ok_or("inputs.min_response must be in (0, 1]")?,
        input_frames: count("input_frames")?,
        responded: count("responded")?,
        dispatched,
        latency_p50_ns: quantile("latency_ns", "p50"),
        latency_p99_ns: quantile("latency_ns", "p99"),
        dispatch_p99_ns: quantile("dispatch_ns", "p99"),
    })
}

fn ms(ns: Option<f64>) -> Value {
    ns.map_or(Value::Null, |ns| json!(ns / 1e6))
}

fn sourced(value: Option<f64>) -> Value {
    value.map_or(Value::Null, |v| json!({ "value": v, "source": "stderr" }))
}

fn is_stale(run_id: &str, criterion_modified: SystemTime) -> Result<bool, String> {
    let run_ns: u128 = run_id
        .parse()
        .map_err(|e| format!("run_id `{run_id}` is not unix nanos: {e}"))?;
    let modified_ns = criterion_modified
        .duration_since(UNIX_EPOCH)
        .map_err(|e| format!("criterion mtime before epoch: {e}"))?
        .as_nanos();
    Ok(run_ns > modified_ns)
}

/// `--lockfile`, else the nearest `Cargo.lock` at or above `cwd`, as cargo resolves it.
fn resolve_lockfile(explicit: Option<&Path>, cwd: &Path) -> Result<PathBuf, String> {
    if let Some(path) = explicit {
        return Ok(path.to_path_buf());
    }
    cwd.ancestors()
        .map(|dir| dir.join("Cargo.lock"))
        .find(|lock| lock.is_file())
        .ok_or_else(|| {
            format!(
                "no Cargo.lock found in {} or any parent; run from your workspace or pass --lockfile PATH",
                cwd.display()
            )
        })
}

/// `--target`, else `CARGO_TARGET_DIR` (where the library writes), else `<workspace>/target`.
fn resolve_target(opts: &Options, workspace: &Path) -> PathBuf {
    opts.target
        .clone()
        .or_else(|| opts.target_env.clone())
        .unwrap_or_else(|| workspace.join("target"))
}

/// `null` plus a stderr note when the GPU cannot be identified; never a guess.
fn gpu_json(gpu: Result<results::Gpu, String>) -> Value {
    match gpu {
        Ok(gpu) => gpu.to_json(),
        Err(e) => {
            eprintln!("gpui-benchkit: machine.gpu is null: {e}");
            Value::Null
        }
    }
}

pub fn build(opts: &Options) -> Result<Outcome, String> {
    let cwd = std::env::current_dir().map_err(|e| format!("current directory: {e}"))?;
    let lock_path = resolve_lockfile(opts.lockfile.as_deref(), &cwd)?
        .canonicalize()
        .map_err(|e| format!("lockfile: {e}"))?;
    let workspace = lock_path
        .parent()
        .map(Path::to_path_buf)
        .ok_or("lockfile has no parent")?;
    let lock = fs::read_to_string(&lock_path)
        .map_err(|e| format!("reading {}: {e}", lock_path.display()))?;
    let gpui_rev = results::gpui_rev(&lock)?;
    let git_rev = if opts.no_git {
        Value::Null
    } else {
        json!(results::git_rev(&workspace)?)
    };

    let target = resolve_target(opts, &workspace);
    let all = side_files(&target)?
        .iter()
        .map(|p| read_side(p))
        .collect::<Result<Vec<_>, _>>()?;
    let total = all.len();
    let sides: Vec<Side> = all
        .into_iter()
        .filter(|s| {
            s.workspace
                .as_ref()
                .is_none_or(|w| w.canonicalize().as_ref().unwrap_or(w) == &workspace)
        })
        .collect();
    let mut warnings = Vec::new();
    if sides.len() < total {
        warnings.push(format!(
            "skipped {} of {total} side files written for other workspaces (this one: {})",
            total - sides.len(),
            workspace.display()
        ));
    }
    if sides.is_empty() {
        return Err(format!(
            "no side files under {}/benchkit for workspace {}",
            target.display(),
            workspace.display()
        ));
    }

    let mut run_ids: Vec<&str> = sides.iter().map(|s| s.run_id.as_str()).collect();
    run_ids.sort_unstable();
    run_ids.dedup();
    if run_ids.len() > 1 && !opts.allow_mixed {
        return Err(format!(
            "side files come from {} different runs ({}); rerun all benches or pass --allow-mixed",
            run_ids.len(),
            run_ids.join(", ")
        ));
    }

    if run_ids.len() > 1 {
        for id in &run_ids {
            let names: Vec<String> = sides
                .iter()
                .filter(|s| s.run_id == *id)
                .map(|s| format!("{}/{}", s.group, s.name))
                .collect();
            warnings.push(format!(
                "mixed runs allowed: run {id}: {}",
                names.join(", ")
            ));
        }
        warnings.push("mixed runs: staleness is only checked per scenario, not across runs".into());
    }

    if let Some(s) = sides.iter().find(|s| s.measurement != WALL_TIME) {
        return Err(format!(
            "{}/{}: recorded under BENCH_MEASUREMENT={}, but cpu_*_ms fields assume {WALL_TIME}; \
             rerun the benches without BENCH_MEASUREMENT",
            s.group, s.name, s.measurement
        ));
    }

    let mut failures: Vec<Failure> = sides
        .iter()
        .filter_map(|s| {
            s.failed.as_ref().map(|(check, detail)| Failure {
                scenario: format!("{}/{}", s.group, s.name),
                check: check.clone(),
                detail: detail.clone(),
            })
        })
        .collect();
    for side in sides.iter().filter(|s| s.failed.is_none()) {
        if let Some(detail) = side.inputs.as_ref().and_then(unproven_inputs) {
            failures.push(Failure {
                scenario: format!("{}/{}", side.group, side.name),
                check: "input_response".into(),
                detail,
            });
        }
        if let Some(detail) = side.cadence.as_ref().and_then(unproven) {
            failures.push(Failure {
                scenario: format!("{}/{}", side.group, side.name),
                check: "cadence".into(),
                detail,
            });
        }
    }
    let provable: Vec<&Side> = sides
        .iter()
        .filter(|s| s.failed.is_none() && s.cadence.as_ref().and_then(unproven).is_none())
        .collect();

    let wanted: BTreeSet<String> = provable
        .iter()
        .map(|s| format!("{}/{}", s.group, s.name))
        .collect();
    let log: BTreeMap<String, StderrStats> = match &opts.log {
        Some(path) => stderr::parse(
            &fs::read_to_string(path).map_err(|e| format!("reading {}: {e}", path.display()))?,
            &wanted,
        )?,
        None => BTreeMap::new(),
    };

    let criterion_dir = target.join("criterion");
    let mut rows = Vec::new();
    let mut over_budget = Vec::new();
    let mut skipped = Vec::new();
    let mut samples = Vec::new();
    for side in provable {
        let key = format!("{}/{}", side.group, side.name);
        let cpu = criterion::read(&criterion_dir, &side.group, &side.name)?;
        if is_stale(&side.run_id, cpu.modified)? {
            warnings.push(format!(
                "skipped {key}: criterion data is older than run {}",
                side.run_id
            ));
            skipped.push(key);
            continue;
        }
        let stats = log.get(&key);
        let stats = match (&opts.log, stats) {
            (Some(path), Some(s)) => {
                if s.run_id.as_deref() != Some(side.run_id.as_str()) {
                    return Err(format!(
                        "{key}: side file is from run {}, but the report block in {} is bound to {}; \
                         the log is from another run",
                        side.run_id,
                        path.display(),
                        s.run_id
                            .as_deref()
                            .map_or("no run marker".to_string(), |id| format!("run {id}"))
                    ));
                }
                s.clone()
            }
            (None, Some(s)) => s.clone(),
            (Some(path), None) => {
                return Err(format!("{key}: no GPUI report block in {}", path.display()))
            }
            (None, None) => StderrStats::default(),
        };
        let budget = match side.budget_ms {
            None => Value::Null,
            Some(budget_ms) => match stats.frame_p95_ns {
                None => {
                    failures.push(Failure {
                        scenario: key,
                        check: "budget".into(),
                        detail: format!(
                            "declared {budget_ms} ms but unproven: no `window dirty-to-draw` p95 \
                             (pass the run's stderr with --log)"
                        ),
                    });
                    continue;
                }
                Some(p95_ns) => {
                    // gpui prints microsecond precision; compare there so 16.7 vs 16.700ms is equal.
                    let ok = p95_ns.round() <= (budget_ms * 1e6).round();
                    if !ok {
                        over_budget.push(Failure {
                            scenario: key.clone(),
                            check: "budget".into(),
                            detail: format!(
                                "p95 frame time {:.3} ms exceeds the {budget_ms} ms budget",
                                p95_ns / 1e6
                            ),
                        });
                    }
                    json!({ "budget_ms": budget_ms, "frame_p95_ms": p95_ns / 1e6, "ok": ok })
                }
            },
        };
        let cpu_mean_ms = cpu.mean_ns / 1e6;
        let excluded = if side.frames == 0 {
            0.0
        } else {
            side.excluded_ns / side.frames as f64 / 1e6
        };
        if let Some((series, entities)) = &side.scaling {
            samples.push(Sample {
                group: side.group.clone(),
                series: series.clone(),
                scenario: side.name.clone(),
                entities: *entities,
                frame_ms: cpu_mean_ms - excluded,
            });
        }
        rows.push(json!({
            "group": side.group,
            "name": side.name,
            "run_id": side.run_id,
            "frames": side.frames,
            "cpu_mean_ms": cpu_mean_ms,
            "cpu_sample_p95_ms": cpu.p95_ns / 1e6,
            "excluded_ms_per_frame": excluded,
            "cpu_excl_mean_ms": cpu_mean_ms - excluded,
            "frame_p95_ms": sourced(stats.frame_p95_ns.map(|ns| ns / 1e6)),
            "budget": budget,
            "scaling": side.scaling.as_ref().map(|(series, entities)| json!({ "series": series, "entities": entities })),
            "gpu_mean_ms": sourced(stats.gpu_mean_ns.map(|ns| ns / 1e6)),
            "allocs_per_frame": sourced(stats.allocs_per_frame),
            "bytes_per_frame": sourced(stats.bytes_per_frame),
            "primitives": side.primitives,
            "batches": side.batches,
            "cadence": side.cadence_raw,
            "inputs": side.inputs_raw,
            "input_latency_p50_ms": ms(side.inputs.as_ref().and_then(|i| i.latency_p50_ns)),
            "input_latency_p99_ms": ms(side.inputs.as_ref().and_then(|i| i.latency_p99_ns)),
            "dispatch_p99_ms": ms(side.inputs.as_ref().and_then(|i| i.dispatch_p99_ns)),
            "checks": side.checks,
        }));
    }

    let scaling = scaling::analyze(samples, opts.scaling_factor)?;
    let created = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| format!("system clock before epoch: {e}"))?
        .as_secs();
    let (model, gpu) = results::machine();
    let results = json!({
        "schema": RESULTS_SCHEMA,
        "created": created,
        "git_rev": git_rev,
        "gpui_rev": gpui_rev,
        "machine": {
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "model": model,
            "gpu": gpu_json(gpu),
        },
        "notes": {
            "allocs_per_frame": "GPUI's per-iteration median; one iteration is one frame in bench_view",
            "bytes_per_frame": "GPUI's per-iteration median of allocated bytes, normalized like allocs_per_frame",
            "frame_p95_ms": "95th percentile of GPUI's per-frame window dirty-to-draw time over all observed iterations, including Criterion warmup/calibration",
            "cpu_sample_p95_ms": "95th percentile (nearest rank) of criterion's per-sample mean frame time; each sample averages many frames, so this is not a frame-time percentile",
        },
        "scenarios": rows,
        "scaling": scaling::to_json(&scaling, opts.scaling_factor),
        "skipped": skipped,
    });
    Ok(Outcome {
        results,
        target,
        failures,
        over_budget,
        warnings,
        scaling,
    })
}

/// Why a declared cadence has no proof, if it has none.
fn unproven(c: &DeclaredCadence) -> Option<String> {
    if c.pushes >= c.min_pushes && c.ok == Some(true) {
        return None;
    }
    Some(format!(
        "declared but unproven: {} pushes over {} frames (need {} and a passing ratio, ok={:?}); \
         feed Frame::tick or run longer",
        c.pushes, c.span, c.min_pushes, c.ok
    ))
}

/// Returns the process exit code.
pub fn run(opts: &Options) -> Result<i32, String> {
    let outcome = build(opts)?;
    for w in &outcome.warnings {
        eprintln!("warning: {w}");
    }
    if !outcome.failures.is_empty() {
        eprintln!("failed scenarios (no results written):");
        for f in &outcome.failures {
            eprintln!("  {}: {} ({})", f.scenario, f.check, f.detail);
        }
        return Ok(1);
    }
    for f in &outcome.over_budget {
        eprintln!("over budget: {}: {}", f.scenario, f.detail);
    }
    eprint!("{}", scaling::render(&outcome.scaling, opts.scaling_factor));
    let out = opts
        .out
        .clone()
        .unwrap_or_else(|| outcome.target.join("benchkit/results.json"));
    let text = serde_json::to_string_pretty(&outcome.results)
        .map_err(|e| format!("serializing results: {e}"))?;
    fs::write(&out, text + "\n").map_err(|e| format!("writing {}: {e}", out.display()))?;
    println!("wrote {}", out.display());
    Ok(i32::from(!outcome.over_budget.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::criterion::tests::{temp, write_criterion};

    fn workspace(name: &str) -> PathBuf {
        let root = temp(name);
        fs::write(
            root.join("Cargo.lock"),
            "[[package]]\nname = \"gpui\"\nsource = \"git+https://x/gpui?rev=abc#abc123\"\n",
        )
        .unwrap();
        fs::create_dir_all(root.join("target")).unwrap();
        root
    }

    fn side(root: &Path, scenario: &str, run_id: &str, failed: bool) {
        side_with(root, scenario, run_id, failed, "wall-time", "null", 3);
    }

    fn side_with(
        root: &Path,
        scenario: &str,
        run_id: &str,
        failed: bool,
        measurement: &str,
        cadence: &str,
        schema: u32,
    ) {
        let dir = root.join("target/benchkit/Demo");
        fs::create_dir_all(&dir).unwrap();
        let failed = if failed {
            ",\"failed\":{\"check\":\"validate_post\",\"detail\":\"1 quad\"}"
        } else {
            ""
        };
        fs::write(
            dir.join(format!("{scenario}.json")),
            format!(
                "{{\"schema\":{schema},\"run_id\":\"{run_id}\",\"measurement\":\"{measurement}\",\"group\":\"Demo\",\"scenario\":\"{scenario}\",\"frames\":100,\"excluded_ns\":50000000,\"invocations\":2,\"primitives\":{{\"quads\":5}},\"cadence\":{cadence},\"checks\":[\"validate_pre\"]{failed}}}"
            ),
        )
        .unwrap();
    }

    fn with_marker(run_id: &str, key: &str) -> String {
        format!(
            "gpui-benchkit: run {run_id} {key}\n{}",
            include_str!("../tests/fixtures/demo-plain-2000.log")
        )
    }

    fn opts(root: &Path) -> Options {
        Options {
            target: Some(root.join("target")),
            lockfile: Some(root.join("Cargo.lock")),
            no_git: true,
            ..Options::default()
        }
    }

    fn crit(root: &Path, scenario: &str) {
        write_criterion(
            &root.join("target/criterion"),
            "Demo",
            "scenario",
            scenario,
            2e6,
        );
    }

    fn tag_workspace(root: &Path, scenario: &str, workspace: &Path) {
        let path = root.join(format!("target/benchkit/Demo/{scenario}.json"));
        let text = fs::read_to_string(&path).unwrap();
        let key = format!("{{\"workspace\":{:?},", workspace.to_str().unwrap());
        fs::write(&path, text.replacen('{', &key, 1)).unwrap();
    }

    #[test]
    fn gpu_json_records_gpu_or_null() {
        let gpu = results::Gpu {
            name: "Apple M1".into(),
            driver: "metal4".into(),
        };
        assert_eq!(
            gpu_json(Ok(gpu)),
            json!({"name": "Apple M1", "driver": "metal4"})
        );
        assert_eq!(gpu_json(Err("no vulkaninfo".into())), Value::Null);
    }

    #[test]
    fn target_defaults_to_env_then_workspace_and_flag_wins() {
        let ws = Path::new("/ws");
        let mut o = Options::default();
        assert_eq!(resolve_target(&o, ws), Path::new("/ws/target"));
        o.target_env = Some("/shared".into());
        assert_eq!(resolve_target(&o, ws), Path::new("/shared"));
        o.target = Some("/flag".into());
        assert_eq!(resolve_target(&o, ws), Path::new("/flag"));
    }

    #[test]
    fn build_uses_env_target_when_no_flag() {
        let root = workspace("env-target");
        side(&root, "a", "1", false);
        crit(&root, "a");
        let shared = temp("env-target-shared").join("t");
        fs::rename(root.join("target"), &shared).unwrap();
        let mut o = opts(&root);
        o.target = None;
        o.target_env = Some(shared.clone());
        let out = build(&o).unwrap();
        assert_eq!(out.target, shared);
        assert_eq!(out.results["scenarios"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn build_defaults_to_workspace_target_without_env() {
        let root = workspace("no-env-target");
        side(&root, "a", "1", false);
        crit(&root, "a");
        let mut o = opts(&root);
        o.target = None;
        let out = build(&o).unwrap();
        assert_eq!(out.target, root.canonicalize().unwrap().join("target"));
    }

    #[test]
    fn lockfile_is_found_from_nested_cwd() {
        let root = workspace("lock-nested");
        let nested = root.join("crates/app/src");
        fs::create_dir_all(&nested).unwrap();
        let found = resolve_lockfile(None, &nested).unwrap();
        assert_eq!(found, root.join("Cargo.lock"));
    }

    #[test]
    fn explicit_lockfile_overrides_cwd_search() {
        let root = workspace("lock-explicit");
        let other = temp("lock-other").join("Cargo.lock");
        let found = resolve_lockfile(Some(&other), &root).unwrap();
        assert_eq!(found, other);
    }

    #[test]
    fn missing_lockfile_names_flag_and_search_dir() {
        let bare = temp("lock-missing");
        let err = resolve_lockfile(None, &bare).unwrap_err();
        assert!(err.contains("--lockfile"), "{err}");
        assert!(err.contains(bare.to_str().unwrap()), "{err}");
    }

    #[test]
    fn relocated_target_reports_with_lockfile_elsewhere() {
        let root = workspace("relocated");
        side(&root, "a", "1", false);
        crit(&root, "a");
        let shared = temp("relocated-shared").join("target");
        fs::rename(root.join("target"), &shared).unwrap();
        let mut o = opts(&root);
        o.target = Some(shared);
        let out = build(&o).unwrap();
        assert_eq!(out.results["gpui_rev"], "abc123");
        assert_eq!(out.results["scenarios"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn shared_target_reports_only_current_workspace() {
        let mine = workspace("ws-mine");
        let theirs = workspace("ws-theirs");
        side(&mine, "mine", "1", false);
        side(&mine, "theirs", "2", false);
        crit(&mine, "mine");
        crit(&mine, "theirs");
        tag_workspace(&mine, "mine", &mine.canonicalize().unwrap());
        tag_workspace(&mine, "theirs", &theirs.canonicalize().unwrap());

        let out = build(&opts(&mine)).unwrap();
        let names: Vec<_> = out.results["scenarios"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["mine"]);
        assert!(
            out.warnings
                .iter()
                .any(|w| w.starts_with("skipped 1 of 2 side files")),
            "{:?}",
            out.warnings
        );
        assert!(!out.warnings.iter().any(|w| w.contains("mixed")));
    }

    #[test]
    fn side_files_of_no_matching_workspace_are_an_error() {
        let mine = workspace("ws-none-mine");
        let theirs = workspace("ws-none-theirs");
        side(&mine, "x", "1", false);
        tag_workspace(&mine, "x", &theirs.canonicalize().unwrap());
        let err = build(&opts(&mine)).unwrap_err();
        assert!(err.contains("no side files"), "{err}");
    }

    #[test]
    fn legacy_side_file_without_workspace_is_accepted() {
        let mine = workspace("ws-legacy");
        let theirs = workspace("ws-legacy-other");
        side(&mine, "legacy", "1", false);
        side(&mine, "other", "1", false);
        crit(&mine, "legacy");
        tag_workspace(&mine, "other", &theirs.canonicalize().unwrap());
        let out = build(&opts(&mine)).unwrap();
        assert_eq!(out.results["scenarios"][0]["name"], "legacy");
        assert_eq!(out.results["scenarios"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn report_refuses_mixed_runs() {
        let root = workspace("mixed");
        side(&root, "a", "1", false);
        side(&root, "b", "2", false);
        crit(&root, "a");
        crit(&root, "b");
        let err = build(&opts(&root)).unwrap_err();
        assert!(err.contains("--allow-mixed"), "{err}");

        let mut o = opts(&root);
        o.allow_mixed = true;
        let out = build(&o).unwrap();
        let rows = out.results["scenarios"].as_array().unwrap();
        let ids: Vec<_> = rows.iter().map(|r| r["run_id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["1", "2"]);
        let joined = out.warnings.join("\n");
        assert!(
            joined.contains("run 1: Demo/a") && joined.contains("run 2: Demo/b"),
            "{joined}"
        );
    }

    #[test]
    fn report_skips_stale_criterion() {
        let root = workspace("stale");
        let future = (SystemTime::now() + std::time::Duration::from_secs(60))
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        side(&root, "old", &future.to_string(), false);
        side(&root, "fresh", "1", false);
        crit(&root, "old");
        crit(&root, "fresh");
        let mut o = opts(&root);
        o.allow_mixed = true;
        let out = build(&o).unwrap();
        assert_eq!(out.results["skipped"], json!(["Demo/old"]));
        let names: Vec<_> = out.results["scenarios"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["fresh"]);
        assert!(out
            .warnings
            .iter()
            .any(|w| w.starts_with("skipped Demo/old")));
    }

    #[test]
    fn report_merges_sources_into_row() {
        let root = workspace("merge");
        side(&root, "plain-2000", "1", false);
        crit(&root, "plain-2000");
        let log = root.join("run.log");
        fs::write(&log, with_marker("1", "Demo/plain-2000")).unwrap();
        let mut o = opts(&root);
        o.log = Some(log);
        let out = build(&o).unwrap();
        let row = &out.results["scenarios"][0];
        assert_eq!(row["cpu_mean_ms"], 2.0);
        assert_eq!(row["cpu_sample_p95_ms"], 19.0);
        assert_eq!(row["excluded_ms_per_frame"], 0.5);
        assert_eq!(row["cpu_excl_mean_ms"], 1.5);
        assert_eq!(
            row["gpu_mean_ms"],
            json!({"value": 0.248, "source": "stderr"})
        );
        assert_eq!(row["allocs_per_frame"]["value"], 7.102);
        assert_eq!(
            row["bytes_per_frame"],
            json!({"value": 878.688, "source": "stderr"})
        );
        assert_eq!(row["primitives"]["quads"], 5);
        assert_eq!(out.results["gpui_rev"], "abc123");
        assert_eq!(out.results["schema"], 1);
    }

    #[test]
    fn report_errors_when_scenario_missing_from_log() {
        let root = workspace("nolog");
        side(&root, "other", "1", false);
        crit(&root, "other");
        let log = root.join("run.log");
        fs::write(&log, with_marker("1", "Demo/plain-2000")).unwrap();
        let mut o = opts(&root);
        o.log = Some(log);
        let err = build(&o).unwrap_err();
        assert!(
            err.contains("Demo/other") && err.contains("no GPUI report"),
            "{err}"
        );
    }

    #[test]
    fn report_lists_failed_scenarios_and_omits_their_numbers() {
        let root = workspace("failed");
        side(&root, "good", "1", false);
        side(&root, "bad", "1", true);
        crit(&root, "good");
        crit(&root, "bad");
        let out = build(&opts(&root)).unwrap();
        assert_eq!(out.failures.len(), 1);
        let f = &out.failures[0];
        assert_eq!(
            (f.scenario.as_str(), f.check.as_str(), f.detail.as_str()),
            ("Demo/bad", "validate_post", "1 quad")
        );
        assert!(!out.results.to_string().contains("\"bad\""));
        assert_eq!(run(&opts(&root)).unwrap(), 1);
        assert!(!root.join("target/benchkit/results.json").exists());
    }

    #[test]
    fn report_writes_results_file() {
        let root = workspace("write");
        side(&root, "a", "1", false);
        crit(&root, "a");
        assert_eq!(run(&opts(&root)).unwrap(), 0);
        let text = fs::read_to_string(root.join("target/benchkit/results.json")).unwrap();
        assert!(serde_json::from_str::<Value>(&text).is_ok());
    }

    fn cadence(pushes: u64, ok: &str) -> String {
        format!(
            "{{\"expected\":0.25,\"tolerance\":0.25,\"min_pushes\":4,\"pushes\":{pushes},\"span\":{},\"ratio\":0.25,\"ok\":{ok}}}",
            pushes * 4
        )
    }

    #[test]
    fn report_refuses_unproven_declared_cadence() {
        for (pushes, ok) in [(0, "null"), (3, "null"), (9, "false")] {
            let root = workspace("cadence-bad");
            side_with(&root, "c", "1", false, "wall-time", &cadence(pushes, ok), 3);
            crit(&root, "c");
            let out = build(&opts(&root)).unwrap();
            assert_eq!(out.failures.len(), 1, "{pushes} {ok}");
            let f = &out.failures[0];
            assert_eq!(
                (f.scenario.as_str(), f.check.as_str()),
                ("Demo/c", "cadence")
            );
            assert!(f.detail.contains("declared but unproven"), "{}", f.detail);
            assert_eq!(run(&opts(&root)).unwrap(), 1);
            assert!(!root.join("target/benchkit/results.json").exists());
        }
    }

    fn side_inputs(root: &Path, scenario: &str, inputs: &str) {
        side_with(root, scenario, "1", false, "wall-time", "null", 3);
        let path = root.join(format!("target/benchkit/Demo/{scenario}.json"));
        let text = fs::read_to_string(&path).unwrap();
        fs::write(
            &path,
            text.replace(
                "\"cadence\":null",
                &format!("\"inputs\":{inputs},\"cadence\":null"),
            ),
        )
        .unwrap();
    }

    fn inputs(frames: u64, responded: u64, moves: u64) -> String {
        format!(
            "{{\"min_response\":1,\"dispatched\":{{\"moves\":{moves},\"downs\":0,\"ups\":0,\"scrolls\":0,\"other\":0}},\"input_frames\":{frames},\"responded\":{responded},\"latency_ns\":{{\"p50\":100000,\"p90\":150000,\"p99\":300000,\"max\":400000}},\"dispatch_ns\":{{\"p50\":5000,\"p99\":9000,\"max\":9500}}}}"
        )
    }

    #[test]
    fn report_carries_input_latency_in_ms() {
        let root = workspace("inputs-ok");
        side_inputs(&root, "i", &inputs(10, 10, 10));
        crit(&root, "i");
        let out = build(&opts(&root)).unwrap();
        assert!(out.failures.is_empty(), "{:?}", out.failures);
        let row = &out.results["scenarios"][0];
        assert_eq!(row["input_latency_p50_ms"], 0.1);
        assert_eq!(row["input_latency_p99_ms"], 0.3);
        assert_eq!(row["dispatch_p99_ms"], 0.009);
        assert_eq!(row["inputs"]["responded"], 10);
    }

    #[test]
    fn report_refuses_inputs_that_never_redrew_or_never_ran() {
        for (frames, responded, moves, want) in [
            (10, 4, 10, "4 of 10 input frames redrew"),
            (0, 0, 0, "none were dispatched"),
        ] {
            let root = workspace("inputs-bad");
            side_inputs(&root, "i", &inputs(frames, responded, moves));
            crit(&root, "i");
            let out = build(&opts(&root)).unwrap();
            assert_eq!(out.failures.len(), 1, "{want}");
            assert_eq!(out.failures[0].check, "input_response");
            assert!(
                out.failures[0].detail.contains(want),
                "{:?}",
                out.failures[0]
            );
        }
    }

    #[test]
    fn report_carries_batches_and_nulls_legacy_side_files() {
        let root = workspace("batches");
        side_with(&root, "b", "1", false, "wall-time", "null", 3);
        side_with(&root, "legacy", "1", false, "wall-time", "null", 3);
        let path = root.join("target/benchkit/Demo/b.json");
        let text = fs::read_to_string(&path).unwrap();
        fs::write(
            &path,
            text.replace("\"cadence\":null", "\"batches\":42,\"cadence\":null"),
        )
        .unwrap();
        crit(&root, "b");
        crit(&root, "legacy");
        let out = build(&opts(&root)).unwrap();
        let rows = out.results["scenarios"].as_array().unwrap();
        let batches =
            |name: &str| rows.iter().find(|r| r["name"] == name).unwrap()["batches"].clone();
        assert_eq!(batches("b"), 42);
        assert!(batches("legacy").is_null());
    }

    #[test]
    fn report_leaves_input_metrics_null_without_inputs() {
        let root = workspace("inputs-none");
        side_with(&root, "n", "1", false, "wall-time", "null", 3);
        crit(&root, "n");
        let row = build(&opts(&root)).unwrap().results["scenarios"][0].clone();
        assert!(row["inputs"].is_null() && row["input_latency_p99_ms"].is_null());
    }

    #[test]
    fn report_accepts_proven_cadence_and_carries_it() {
        let root = workspace("cadence-ok");
        side_with(&root, "c", "1", false, "wall-time", &cadence(4, "true"), 3);
        crit(&root, "c");
        let out = build(&opts(&root)).unwrap();
        assert!(out.failures.is_empty());
        assert_eq!(out.results["scenarios"][0]["cadence"]["pushes"], 4);
    }

    #[test]
    fn report_refuses_other_side_schemas() {
        let root = workspace("schema");
        side_with(&root, "old", "1", false, "wall-time", "null", 1);
        crit(&root, "old");
        let err = build(&opts(&root)).unwrap_err();
        assert!(err.contains("schema 1") && err.contains("reads 3"), "{err}");
    }

    #[test]
    fn report_refuses_non_time_measurement() {
        let root = workspace("measurement");
        side_with(&root, "m", "1", false, "instructions", "null", 3);
        crit(&root, "m");
        let err = build(&opts(&root)).unwrap_err();
        assert!(err.contains("BENCH_MEASUREMENT=instructions"), "{err}");
    }

    #[test]
    fn report_ignores_log_blocks_of_scenarios_it_does_not_report() {
        let root = workspace("full-log");
        side(&root, "plain-2000", "1", false);
        crit(&root, "plain-2000");
        let iter_block = "GPUI bench report (all observed iterations): Sim/step/enemies/500\n  allocations per iteration: median 3.000 allocations (min 3, max 3, samples 2)\n  allocated bytes per iteration: median 64.000 bytes (min 64, max 64, samples 2)\n";
        let log = root.join("run.log");
        fs::write(
            &log,
            format!("{iter_block}{}", with_marker("1", "Demo/plain-2000")),
        )
        .unwrap();
        let mut o = opts(&root);
        o.log = Some(log);
        let out = build(&o).unwrap();
        assert_eq!(out.results["scenarios"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn report_binds_log_to_the_run() {
        let root = workspace("bind");
        side(&root, "plain-2000", "2", false);
        crit(&root, "plain-2000");
        let log = root.join("run.log");
        let mut o = opts(&root);
        o.log = Some(log.clone());

        fs::write(&log, with_marker("1", "Demo/plain-2000")).unwrap();
        let err = build(&o).unwrap_err();
        assert!(
            err.contains("run 1") && err.contains("another run"),
            "{err}"
        );

        fs::write(&log, include_str!("../tests/fixtures/demo-plain-2000.log")).unwrap();
        let err = build(&o).unwrap_err();
        assert!(err.contains("no run marker"), "{err}");

        fs::write(&log, with_marker("2", "Demo/plain-2000")).unwrap();
        assert!(build(&o).is_ok());
    }

    #[test]
    fn report_rejects_concatenated_logs() {
        let root = workspace("concat");
        side(&root, "plain-2000", "2", false);
        crit(&root, "plain-2000");
        let log = root.join("run.log");
        let one = with_marker("2", "Demo/plain-2000");
        fs::write(
            &log,
            format!("{}{one}", with_marker("1", "Demo/plain-2000")),
        )
        .unwrap();
        let mut o = opts(&root);
        o.log = Some(log);
        assert!(build(&o).unwrap_err().contains("more than one"));
    }

    fn set_budget(root: &Path, scenario: &str, budget: &str) {
        let path = root.join(format!("target/benchkit/Demo/{scenario}.json"));
        let text = fs::read_to_string(&path).unwrap();
        let with = format!("\"invocations\":2,\"budget_ms\":{budget},");
        fs::write(path, text.replace("\"invocations\":2,", &with)).unwrap();
    }

    fn budgeted(name: &str, budget: &str) -> (PathBuf, Options) {
        let root = workspace(name);
        side(&root, "plain-2000", "1", false);
        set_budget(&root, "plain-2000", budget);
        crit(&root, "plain-2000");
        let log = root.join("run.log");
        fs::write(&log, with_marker("1", "Demo/plain-2000")).unwrap();
        let mut o = opts(&root);
        o.log = Some(log);
        (root, o)
    }

    // The fixture's dirty-to-draw p95 is 0.574ms.
    #[test]
    fn report_passes_budget_above_and_exactly_at_p95() {
        for budget in ["1.0", "0.574"] {
            let (root, o) = budgeted("budget-ok", budget);
            let out = build(&o).unwrap();
            assert!(
                out.failures.is_empty() && out.over_budget.is_empty(),
                "{budget}"
            );
            let row = &out.results["scenarios"][0];
            assert_eq!(
                row["frame_p95_ms"],
                json!({"value": 0.574, "source": "stderr"})
            );
            assert_eq!(row["budget"]["ok"], true, "{budget}");
            assert_eq!(row["budget"]["frame_p95_ms"], 0.574);
            assert_eq!(run(&o).unwrap(), 0);
            assert!(root.join("target/benchkit/results.json").exists());
        }
    }

    #[test]
    fn report_over_budget_writes_results_and_exits_one() {
        let (root, o) = budgeted("budget-over", "0.573");
        let out = build(&o).unwrap();
        assert!(out.failures.is_empty());
        assert_eq!(out.over_budget.len(), 1);
        let f = &out.over_budget[0];
        assert_eq!(
            (f.scenario.as_str(), f.check.as_str()),
            ("Demo/plain-2000", "budget")
        );
        assert!(
            f.detail.contains("0.574") && f.detail.contains("0.573"),
            "{}",
            f.detail
        );
        assert_eq!(run(&o).unwrap(), 1);
        let text = fs::read_to_string(root.join("target/benchkit/results.json")).unwrap();
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            v["scenarios"][0]["budget"],
            json!({"budget_ms": 0.573, "frame_p95_ms": 0.574, "ok": false})
        );
    }

    #[test]
    fn report_refuses_budget_without_log() {
        let (root, mut o) = budgeted("budget-nolog", "16.7");
        o.log = None;
        let out = build(&o).unwrap();
        assert_eq!(out.failures.len(), 1);
        let f = &out.failures[0];
        assert_eq!(
            (f.scenario.as_str(), f.check.as_str()),
            ("Demo/plain-2000", "budget")
        );
        assert!(
            f.detail.contains("unproven") && f.detail.contains("--log"),
            "{}",
            f.detail
        );
        assert_eq!(run(&o).unwrap(), 1);
        assert!(!root.join("target/benchkit/results.json").exists());
    }

    #[test]
    fn report_refuses_budget_when_log_has_no_dirty_to_draw() {
        let (root, o) = budgeted("budget-nop95", "16.7");
        let log = o.log.as_ref().unwrap();
        let text = fs::read_to_string(log)
            .unwrap()
            .replace("window dirty-to-draw:", "window other:");
        fs::write(log, text).unwrap();
        let out = build(&o).unwrap();
        assert_eq!(out.failures.len(), 1, "{:?}", out.failures);
        assert_eq!(run(&o).unwrap(), 1);
        assert!(!root.join("target/benchkit/results.json").exists());
    }

    #[test]
    fn report_without_budget_has_null_budget_and_needs_no_log() {
        let root = workspace("budget-none");
        side(&root, "plain-2000", "1", false);
        crit(&root, "plain-2000");
        let log = root.join("run.log");
        fs::write(&log, with_marker("1", "Demo/plain-2000")).unwrap();
        let mut o = opts(&root);
        o.log = Some(log);
        let out = build(&o).unwrap();
        let row = &out.results["scenarios"][0];
        assert_eq!(row["budget"], Value::Null);
        assert_eq!(row["frame_p95_ms"]["value"], 0.574);
        o.log = None;
        assert!(build(&o).unwrap().failures.is_empty());
    }

    #[test]
    fn report_rejects_malformed_budget() {
        for bad in ["0", "-1", "\"fast\""] {
            let (_root, o) = budgeted("budget-bad", bad);
            let err = build(&o).unwrap_err();
            assert!(err.contains("budget_ms"), "{bad}: {err}");
        }
    }

    fn set_scaling(root: &Path, scenario: &str, series: &str, entities: &str) {
        let path = root.join(format!("target/benchkit/Demo/{scenario}.json"));
        let text = fs::read_to_string(&path).unwrap();
        let with = format!("\"invocations\":2,\"series\":{series},\"entities\":{entities},");
        fs::write(path, text.replace("\"invocations\":2,", &with)).unwrap();
    }

    // Mean frame time per scenario is (mean_ns - 0.5ms excluded) with write_criterion's mean.
    fn curve(name: &str, points: &[(&str, u64, f64)]) -> (PathBuf, Options) {
        let root = workspace(name);
        for (scenario, entities, mean_ns) in points {
            side(&root, scenario, "1", false);
            set_scaling(&root, scenario, "\"canvas\"", &entities.to_string());
            write_criterion(
                &root.join("target/criterion"),
                "Demo",
                "scenario",
                scenario,
                *mean_ns,
            );
        }
        let o = opts(&root);
        (root, o)
    }

    #[test]
    fn report_writes_scaling_series_from_excluded_mean() {
        // 0.5ms/frame excluded: frame_ms = mean - 0.5.
        let (_root, o) = curve(
            "scaling-quad",
            &[
                ("n3", 3000, 9.5e6),
                ("n1", 1000, 1.5e6),
                ("n2", 2000, 4.5e6),
            ],
        );
        let out = build(&o).unwrap();
        let s = &out.results["scaling"][0];
        assert_eq!(
            (s["group"].as_str(), s["series"].as_str()),
            (Some("Demo"), Some("canvas"))
        );
        let entities: Vec<_> = s["points"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["entities"].as_u64().unwrap())
            .collect();
        assert_eq!(entities, [1000, 2000, 3000]);
        assert_eq!(s["points"][0]["frame_ms"], 1.0);
        assert_eq!(s["slopes_ms_per_1k"], json!([3.0, 5.0]));
        assert_eq!(s["superlinear"], true);
        assert_eq!(s["factor"], 1.5);
        assert_eq!(
            out.results["scenarios"][0]["scaling"],
            json!({"series": "canvas", "entities": 1000})
        );
        assert!(out.failures.is_empty() && out.over_budget.is_empty());
    }

    #[test]
    fn report_scaling_factor_option_changes_the_flag() {
        let (_root, mut o) = curve(
            "scaling-factor",
            &[
                ("n1", 1000, 1.5e6),
                ("n2", 2000, 4.5e6),
                ("n3", 3000, 9.5e6),
            ],
        );
        o.scaling_factor = 2.0;
        let out = build(&o).unwrap();
        assert_eq!(out.results["scaling"][0]["superlinear"], false);
        assert_eq!(out.results["scaling"][0]["factor"], 2.0);
    }

    #[test]
    fn report_without_scaling_has_empty_scaling_array() {
        let root = workspace("scaling-none");
        side(&root, "a", "1", false);
        crit(&root, "a");
        let out = build(&opts(&root)).unwrap();
        assert_eq!(out.results["scaling"], json!([]));
        assert_eq!(out.results["scenarios"][0]["scaling"], Value::Null);
    }

    #[test]
    fn report_refuses_duplicate_entities_in_a_series() {
        let (_root, o) = curve("scaling-dup", &[("a", 1000, 1e6), ("b", 1000, 2e6)]);
        let err = build(&o).unwrap_err();
        assert!(err.contains("Demo/canvas") && err.contains("1000"), "{err}");
    }

    #[test]
    fn report_rejects_malformed_scaling_fields() {
        for (series, entities) in [
            ("\"s\"", "0"),
            ("\"\"", "5"),
            ("\"s\"", "null"),
            ("null", "5"),
            ("\"s\"", "\"5\""),
            ("\"s\"", "-3"),
        ] {
            let root = workspace("scaling-bad");
            side(&root, "a", "1", false);
            set_scaling(&root, "a", series, entities);
            crit(&root, "a");
            let err = build(&opts(&root)).unwrap_err();
            assert!(err.contains("series"), "{series} {entities}: {err}");
        }
    }
}
