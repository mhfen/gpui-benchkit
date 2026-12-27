use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::criterion;
use crate::results::{self, RESULTS_SCHEMA};
use crate::stderr::{self, StderrStats};

#[derive(Debug, Clone, Default)]
pub struct Options {
    pub target: PathBuf,
    pub log: Option<PathBuf>,
    pub out: Option<PathBuf>,
    pub allow_mixed: bool,
    pub no_git: bool,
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
    pub failures: Vec<Failure>,
    pub warnings: Vec<String>,
}

struct Side {
    group: String,
    name: String,
    run_id: String,
    frames: u64,
    excluded_ns: f64,
    primitives: Value,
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
        frames: num_field("frames")? as u64,
        excluded_ns: num_field("excluded_ns")?,
        primitives: v.get("primitives").cloned().unwrap_or_else(|| json!({})),
        checks: v.get("checks").cloned().unwrap_or_else(|| json!([])),
        failed,
    })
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

pub fn build(opts: &Options) -> Result<Outcome, String> {
    let workspace = opts
        .target
        .canonicalize()
        .map_err(|e| format!("target dir {}: {e}", opts.target.display()))?
        .parent()
        .map(Path::to_path_buf)
        .ok_or("target dir has no parent")?;
    let lock_path = workspace.join("Cargo.lock");
    let lock = fs::read_to_string(&lock_path)
        .map_err(|e| format!("reading {}: {e}", lock_path.display()))?;
    let gpui_rev = results::gpui_rev(&lock)?;
    let git_rev = if opts.no_git {
        Value::Null
    } else {
        json!(results::git_rev(&workspace)?)
    };

    let sides = side_files(&opts.target)?
        .iter()
        .map(|p| read_side(p))
        .collect::<Result<Vec<_>, _>>()?;
    if sides.is_empty() {
        return Err(format!(
            "no side files under {}/benchkit",
            opts.target.display()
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

    let mut warnings = Vec::new();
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

    let failures: Vec<Failure> = sides
        .iter()
        .filter_map(|s| {
            s.failed.as_ref().map(|(check, detail)| Failure {
                scenario: format!("{}/{}", s.group, s.name),
                check: check.clone(),
                detail: detail.clone(),
            })
        })
        .collect();

    let log: BTreeMap<String, StderrStats> = match &opts.log {
        Some(path) => stderr::parse(
            &fs::read_to_string(path).map_err(|e| format!("reading {}: {e}", path.display()))?,
        )?,
        None => BTreeMap::new(),
    };

    let criterion_dir = opts.target.join("criterion");
    let mut rows = Vec::new();
    let mut skipped = Vec::new();
    for side in sides.iter().filter(|s| s.failed.is_none()) {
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
            (_, Some(s)) => s.clone(),
            (Some(path), None) => {
                return Err(format!("{key}: no GPUI report block in {}", path.display()))
            }
            (None, None) => StderrStats::default(),
        };
        let cpu_mean_ms = cpu.mean_ns / 1e6;
        let excluded = if side.frames == 0 {
            0.0
        } else {
            side.excluded_ns / side.frames as f64 / 1e6
        };
        rows.push(json!({
            "group": side.group,
            "name": side.name,
            "run_id": side.run_id,
            "frames": side.frames,
            "cpu_mean_ms": cpu_mean_ms,
            "cpu_p95_ms": cpu.p95_ns / 1e6,
            "excluded_ms_per_frame": excluded,
            "cpu_excl_mean_ms": cpu_mean_ms - excluded,
            "gpu_mean_ms": sourced(stats.gpu_mean_ns.map(|ns| ns / 1e6)),
            "allocs_per_frame": sourced(stats.allocs_per_frame),
            "bytes_per_frame": sourced(stats.bytes_per_frame),
            "primitives": side.primitives,
            "checks": side.checks,
        }));
    }

    let created = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| format!("system clock before epoch: {e}"))?
        .as_secs();
    let results = json!({
        "schema": RESULTS_SCHEMA,
        "created": created,
        "git_rev": git_rev,
        "gpui_rev": gpui_rev,
        "machine": {
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "model": results::machine_model(),
        },
        "notes": {
            "allocs_per_frame": "GPUI's per-iteration median; one iteration is one frame in bench_view",
        },
        "scenarios": rows,
        "skipped": skipped,
    });
    Ok(Outcome {
        results,
        failures,
        warnings,
    })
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
    let out = opts
        .out
        .clone()
        .unwrap_or_else(|| opts.target.join("benchkit/results.json"));
    let text = serde_json::to_string_pretty(&outcome.results)
        .map_err(|e| format!("serializing results: {e}"))?;
    fs::write(&out, text + "\n").map_err(|e| format!("writing {}: {e}", out.display()))?;
    println!("wrote {}", out.display());
    Ok(0)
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
                "{{\"schema\":1,\"run_id\":\"{run_id}\",\"group\":\"Demo\",\"scenario\":\"{scenario}\",\"frames\":100,\"excluded_ns\":50000000,\"invocations\":2,\"primitives\":{{\"quads\":5}},\"cadence\":null,\"checks\":[\"validate_pre\"]{failed}}}"
            ),
        )
        .unwrap();
    }

    fn opts(root: &Path) -> Options {
        Options {
            target: root.join("target"),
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
        fs::write(&log, include_str!("../tests/fixtures/demo-plain-2000.log")).unwrap();
        let mut o = opts(&root);
        o.log = Some(log);
        let out = build(&o).unwrap();
        let row = &out.results["scenarios"][0];
        assert_eq!(row["cpu_mean_ms"], 2.0);
        assert_eq!(row["cpu_p95_ms"], 19.0);
        assert_eq!(row["excluded_ms_per_frame"], 0.5);
        assert_eq!(row["cpu_excl_mean_ms"], 1.5);
        assert_eq!(
            row["gpu_mean_ms"],
            json!({"value": 0.248, "source": "stderr"})
        );
        assert_eq!(row["allocs_per_frame"]["value"], 7.102);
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
        fs::write(&log, include_str!("../tests/fixtures/demo-plain-2000.log")).unwrap();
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
}
