use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub struct CpuStats {
    pub mean_ns: f64,
    pub p95_ns: f64,
    pub samples: usize,
    /// Modification time of `estimates.json`, for staleness checks.
    pub modified: SystemTime,
}

/// Finds `<dir>/<group>/<exactly one dir>/<scenario>/new`; the gpui macro inserts the input name.
fn locate(dir: &Path, group: &str, scenario: &str) -> Result<PathBuf, String> {
    let group_dir = dir.join(group);
    let entries = fs::read_dir(&group_dir).map_err(|e| {
        format!(
            "cannot read criterion group dir {}: {e}. ScenarioSpec group must equal \
             `#[gpui::bench(group = ..)]`",
            group_dir.display()
        )
    })?;
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("reading {}: {e}", group_dir.display()))?;
        let new = entry.path().join(scenario).join("new");
        if new.is_dir() {
            found.push(new);
        }
    }
    found.sort();
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => Err(format!(
            "no criterion data for {group}/{scenario}: expected {}/<input>/{scenario}/new. \
             ScenarioSpec group must equal `#[gpui::bench(group = ..)]` and its name the input's `Display`",
            group_dir.display()
        )),
        _ => Err(format!(
            "ambiguous criterion data for {group}/{scenario}: {}",
            found
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

fn read_json(path: &Path) -> Result<Value, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("parsing {}: {e}", path.display()))
}

fn numbers(value: &Value, field: &str, path: &Path) -> Result<Vec<f64>, String> {
    value
        .get(field)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{}: missing array `{field}`", path.display()))?
        .iter()
        .map(|v| {
            v.as_f64()
                .ok_or_else(|| format!("{}: non-number in `{field}`", path.display()))
        })
        .collect()
}

pub fn read(dir: &Path, group: &str, scenario: &str) -> Result<CpuStats, String> {
    let new = locate(dir, group, scenario)?;
    let estimates_path = new.join("estimates.json");
    let estimates = read_json(&estimates_path)?;
    let mean_ns = estimates
        .pointer("/mean/point_estimate")
        .and_then(Value::as_f64)
        .ok_or_else(|| format!("{}: missing mean.point_estimate", estimates_path.display()))?;
    let modified = fs::metadata(&estimates_path)
        .and_then(|m| m.modified())
        .map_err(|e| format!("mtime of {}: {e}", estimates_path.display()))?;

    let sample_path = new.join("sample.json");
    let sample = read_json(&sample_path)?;
    let iters = numbers(&sample, "iters", &sample_path)?;
    let times = numbers(&sample, "times", &sample_path)?;
    if iters.len() != times.len() || iters.is_empty() {
        return Err(format!(
            "{}: iters/times lengths {}/{} (need equal, non-empty)",
            sample_path.display(),
            iters.len(),
            times.len()
        ));
    }
    let mut per_iter: Vec<f64> = times.iter().zip(&iters).map(|(t, i)| t / i).collect();
    per_iter.sort_by(f64::total_cmp);
    let rank = (0.95 * per_iter.len() as f64).ceil() as usize;
    Ok(CpuStats {
        mean_ns,
        p95_ns: per_iter[rank.clamp(1, per_iter.len()) - 1],
        samples: per_iter.len(),
        modified,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "benchkit-cli-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    pub fn write_criterion(root: &Path, group: &str, input: &str, scenario: &str, mean: f64) {
        let new = root.join(group).join(input).join(scenario).join("new");
        fs::create_dir_all(&new).unwrap();
        fs::write(
            new.join("estimates.json"),
            format!("{{\"mean\":{{\"point_estimate\":{mean}}}}}"),
        )
        .unwrap();
        let iters = vec!["1"; 20].join(",");
        let times: Vec<String> = (1..=20).map(|i| (i * 1_000_000).to_string()).collect();
        fs::write(
            new.join("sample.json"),
            format!("{{\"iters\":[{iters}],\"times\":[{}]}}", times.join(",")),
        )
        .unwrap();
    }

    #[test]
    fn criterion_mean_and_p95() {
        let root = temp("crit");
        write_criterion(&root, "Demo", "scenario", "s", 2_000_000.0);
        let stats = read(&root, "Demo", "s").unwrap();
        assert_eq!(stats.mean_ns / 1e6, 2.0);
        assert_eq!(stats.p95_ns / 1e6, 19.0);
        assert_eq!(stats.samples, 20);
    }

    #[test]
    fn criterion_p95_divides_by_iters() {
        let root = temp("crit-iters");
        write_criterion(&root, "Demo", "scenario", "s", 1.0);
        let new = root.join("Demo/scenario/s/new");
        let iters = vec!["2"; 20].join(",");
        let times: Vec<String> = (1..=20).map(|i| (i * 2_000_000).to_string()).collect();
        fs::write(
            new.join("sample.json"),
            format!("{{\"iters\":[{iters}],\"times\":[{}]}}", times.join(",")),
        )
        .unwrap();
        assert_eq!(read(&root, "Demo", "s").unwrap().p95_ns / 1e6, 19.0);
    }

    #[test]
    fn criterion_ambiguous_and_missing_are_errors() {
        let root = temp("crit-amb");
        write_criterion(&root, "Demo", "a", "s", 1.0);
        write_criterion(&root, "Demo", "b", "s", 1.0);
        let err = read(&root, "Demo", "s").unwrap_err();
        for input in ["a", "b"] {
            let path = root.join("Demo").join(input).join("s").join("new");
            assert!(err.contains(path.to_string_lossy().as_ref()), "{err}");
        }
        assert!(err.contains("ambiguous"), "{err}");
        let err = read(&root, "Demo", "nope").unwrap_err();
        assert!(err.contains("no criterion data"), "{err}");
        assert!(err.contains("`Display`"), "{err}");
    }
}
