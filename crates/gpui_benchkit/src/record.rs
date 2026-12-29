use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::check::Cadence;
use crate::input::{quantile, InputStats};
use crate::json::Json;

/// Measurements for one scenario, merged across invocations.
#[derive(Debug, Clone)]
pub(crate) struct ScenarioRecord {
    /// Criterion group name.
    pub group: String,
    /// Scenario name.
    pub scenario: String,
    /// Measured frames.
    pub frames: u64,
    /// Wall time excluded from measurement, in nanoseconds.
    pub excluded_ns: u128,
    /// Scene primitive counts by kind.
    pub primitives: BTreeMap<&'static str, u64>,
    /// Draw batches in the scene; `None` when the scenario never rendered one.
    pub batches: Option<u64>,
    /// Cadence observed, if one was declared.
    pub cadence: Option<Cadence>,
    /// Declared per-frame budget in ms; `report` enforces it against gpui's dirty-to-draw p95.
    pub budget_ms: Option<f64>,
    /// Scaling curve this scenario belongs to: `(series, entities)`.
    pub scaling: Option<(String, u64)>,
    /// Input dispatched during measurement; `Some` only when the scenario declared `inputs`.
    pub inputs: Option<InputStats>,
    /// Names of the checks that ran.
    pub checks: Vec<&'static str>,
    /// Number of invocations merged into this record.
    pub invocations: u32,
}

type Key = (String, String);

static ACCUMULATED: Mutex<BTreeMap<Key, ScenarioRecord>> = Mutex::new(BTreeMap::new());

/// Process-wide id: unix nanos at first call.
pub fn run_id() -> u128 {
    static ID: OnceLock<u128> = OnceLock::new();
    *ID.get_or_init(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    })
}

/// `CARGO_TARGET_DIR`, else `target` beside the nearest `Cargo.lock` above the manifest dir.
pub fn target_dir() -> io::Result<PathBuf> {
    if let Some(dir) = std::env::var_os("CARGO_TARGET_DIR") {
        return Ok(PathBuf::from(dir));
    }
    let manifest = std::env::var_os("CARGO_MANIFEST_DIR").ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "neither CARGO_TARGET_DIR nor CARGO_MANIFEST_DIR is set",
        )
    })?;
    let start = PathBuf::from(manifest);
    lock_dir(&start)
        .map(|dir| dir.join("target"))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("no Cargo.lock found above {}", start.display()),
            )
        })
}

/// Nearest ancestor of `start` (inclusive) holding a `Cargo.lock`, as cargo resolves it.
fn lock_dir(start: &Path) -> Option<&Path> {
    start
        .ancestors()
        .find(|dir| dir.join("Cargo.lock").is_file())
}

/// Canonical workspace root of the running bench, from its runtime `CARGO_MANIFEST_DIR`
/// (the compile-time value would be this crate's). `None` when it cannot be resolved.
fn workspace_root() -> Option<PathBuf> {
    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR")?);
    lock_dir(&manifest)?.canonicalize().ok()
}

/// Side-file schema; `report` refuses any other. Additive keys (`workspace`) do not bump it.
pub const SIDE_SCHEMA: i128 = 3;

/// `BENCH_MEASUREMENT` unit that gpui's primary metric is analyzed in; only wall time is reportable.
pub fn measurement() -> String {
    measurement_from(std::env::var_os("BENCH_MEASUREMENT"))
}

fn measurement_from(value: Option<std::ffi::OsString>) -> String {
    value.map_or_else(
        || "wall-time".to_string(),
        |v| v.to_string_lossy().into_owned(),
    )
}

/// Printed to stderr after each record so `report` can bind a gpui report block to this run.
pub fn run_marker(group: &str, scenario: &str) -> String {
    format!("gpui-benchkit: run {} {group}/{scenario}", run_id())
}

const MAX_COMPONENT_BYTES: usize = 64;
const UNSAFE_CHARS: &str = "/\\?\"*<>:|^";

/// A group or scenario name becomes a directory and file name here and under criterion's output;
/// anything criterion would rewrite or truncate makes the two sides disagree.
pub fn check_component(kind: &str, name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err(format!("{kind} name is empty"));
    }
    if name.len() > MAX_COMPONENT_BYTES {
        return Err(format!(
            "{kind} name `{name}` is {} bytes; criterion truncates names over {MAX_COMPONENT_BYTES}",
            name.len()
        ));
    }
    if name.contains("..") {
        return Err(format!("{kind} name `{name}` contains `..`"));
    }
    if let Some(c) = name.chars().find(|c| UNSAFE_CHARS.contains(*c)) {
        return Err(format!(
            "{kind} name `{name}` contains `{c}`, which criterion rewrites in file names"
        ));
    }
    Ok(())
}

fn check_key(group: &str, scenario: &str) -> io::Result<()> {
    check_component("group", group)
        .and(check_component("scenario", scenario))
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))
}

/// Merges `rec` into the process-wide record and writes its side file under the cargo target directory.
#[cfg(feature = "bench")]
pub(crate) fn record(rec: ScenarioRecord) -> io::Result<PathBuf> {
    record_in(&target_dir()?, rec)
}

/// Failure markers per scenario; always locked after `ACCUMULATED`.
static FAILED: Mutex<BTreeMap<Key, (String, String)>> = Mutex::new(BTreeMap::new());

#[cfg(any(test, feature = "bench"))]
fn blank(rec: &ScenarioRecord) -> ScenarioRecord {
    ScenarioRecord {
        invocations: 0,
        frames: 0,
        excluded_ns: 0,
        primitives: BTreeMap::new(),
        batches: None,
        cadence: None,
        inputs: None,
        checks: Vec::new(),
        ..rec.clone()
    }
}

/// Like [`record`], writing under `target` instead.
#[cfg(any(test, feature = "bench"))]
pub(crate) fn record_in(target: &Path, rec: ScenarioRecord) -> io::Result<PathBuf> {
    check_key(&rec.group, &rec.scenario)?;
    // The lock is held through the write so snapshots reach disk in merge order.
    let mut map = ACCUMULATED.lock().unwrap_or_else(|e| e.into_inner());
    let key = (rec.group.clone(), rec.scenario.clone());
    let entry = map.entry(key.clone()).or_insert_with(|| blank(&rec));
    merge_into(entry, &rec);
    let failed = FAILED.lock().unwrap_or_else(|e| e.into_inner());
    write_side(target, entry, failed.get(&key))
}

/// Marks a scenario as failed in its side file under the cargo target directory.
pub fn mark_failed(group: &str, scenario: &str, check: &str, detail: &str) -> io::Result<PathBuf> {
    mark_failed_in(&target_dir()?, group, scenario, check, detail)
}

/// Rewrites the side file with a `failed` marker that later records never clear.
pub fn mark_failed_in(
    target: &Path,
    group: &str,
    scenario: &str,
    check: &str,
    detail: &str,
) -> io::Result<PathBuf> {
    check_key(group, scenario)?;
    let mut map = ACCUMULATED.lock().unwrap_or_else(|e| e.into_inner());
    let key = (group.to_string(), scenario.to_string());
    let mut failed = FAILED.lock().unwrap_or_else(|e| e.into_inner());
    // The first failure is the one kept.
    let marker = failed
        .entry(key.clone())
        .or_insert_with(|| (check.to_string(), detail.to_string()))
        .clone();
    let entry = map.entry(key).or_insert_with(|| ScenarioRecord {
        group: group.to_string(),
        scenario: scenario.to_string(),
        frames: 0,
        excluded_ns: 0,
        primitives: BTreeMap::new(),
        batches: None,
        cadence: None,
        budget_ms: None,
        scaling: None,
        inputs: None,
        checks: Vec::new(),
        invocations: 0,
    });
    write_side(target, entry, Some(&marker))
}

fn write_side(
    target: &Path,
    entry: &ScenarioRecord,
    failed: Option<&(String, String)>,
) -> io::Result<PathBuf> {
    let dir = target.join("benchkit").join(&entry.group);
    let path = dir.join(format!("{}.json", entry.scenario));
    let tmp = dir.join(format!("{}.json.tmp", entry.scenario));
    let mut text = String::new();
    to_json(entry, failed).write(&mut text);

    fs::create_dir_all(&dir)?;
    fs::write(&tmp, text)?;
    fs::rename(&tmp, &path)?;
    Ok(path)
}

#[cfg(any(test, feature = "bench"))]
fn merge_into(acc: &mut ScenarioRecord, rec: &ScenarioRecord) {
    acc.frames += rec.frames;
    acc.excluded_ns += rec.excluded_ns;
    acc.invocations += rec.invocations.max(1);
    for (kind, n) in &rec.primitives {
        let slot = acc.primitives.entry(kind).or_insert(0);
        *slot = (*slot).max(*n);
    }
    acc.batches = acc.batches.max(rec.batches);
    for check in &rec.checks {
        if !acc.checks.contains(check) {
            acc.checks.push(check);
        }
    }
    // Only finished per-invocation cadences are merged; never observe on the accumulator.
    match (&mut acc.cadence, &rec.cadence) {
        (Some(a), Some(b)) => a.merge(b),
        (None, Some(b)) => acc.cadence = Some(b.clone()),
        _ => {}
    }
    match (&mut acc.inputs, &rec.inputs) {
        (Some(a), Some(b)) => a.merge(b),
        (None, Some(b)) => acc.inputs = Some(b.clone()),
        _ => {}
    }
}

fn inputs_json(inputs: &InputStats) -> Json {
    let ints = |pairs: &[(&str, Option<u64>)]| {
        Json::Obj(
            pairs
                .iter()
                .map(|(k, v)| {
                    (
                        (*k).to_string(),
                        v.map_or(Json::Null, |v| Json::Int(v.into())),
                    )
                })
                .collect(),
        )
    };
    let q = |samples: &[u64], q: f64| quantile(samples, q);
    let max = |samples: &[u64]| samples.iter().copied().max();
    let (lat, dis) = (&inputs.latency_ns, &inputs.dispatch_ns);
    Json::Obj(vec![
        (
            "min_response".into(),
            Json::Num(inputs.min_response.to_string().parse().unwrap_or(0.)),
        ),
        (
            "dispatched".into(),
            ints(&[
                ("moves", Some(inputs.moves)),
                ("downs", Some(inputs.downs)),
                ("ups", Some(inputs.ups)),
                ("scrolls", Some(inputs.scrolls)),
                ("other", Some(inputs.other)),
            ]),
        ),
        ("input_frames".into(), Json::Int(inputs.input_frames.into())),
        ("responded".into(), Json::Int(inputs.responded().into())),
        (
            "latency_ns".into(),
            ints(&[
                ("p50", q(lat, 0.5)),
                ("p90", q(lat, 0.9)),
                ("p99", q(lat, 0.99)),
                ("max", max(lat)),
            ]),
        ),
        (
            "dispatch_ns".into(),
            ints(&[
                ("p50", q(dis, 0.5)),
                ("p99", q(dis, 0.99)),
                ("max", max(dis)),
            ]),
        ),
    ])
}

fn to_json(rec: &ScenarioRecord, failed: Option<&(String, String)>) -> Json {
    // f32 settings print as written (1/6 is not widened to 0.1666666716...).
    let shortest = |v: f32| Json::Num(v.to_string().parse().unwrap_or(f64::from(v)));
    let cadence = match &rec.cadence {
        None => Json::Null,
        Some(c) => Json::Obj(vec![
            ("expected".into(), shortest(c.expected_per_frame())),
            ("tolerance".into(), shortest(c.tolerance())),
            ("min_pushes".into(), Json::Int(c.min_pushes().into())),
            ("pushes".into(), Json::Int(c.pushes().into())),
            ("span".into(), Json::Int(c.span().into())),
            ("ratio".into(), c.ratio().map_or(Json::Null, Json::Num)),
            ("ok".into(), c.ok().map_or(Json::Null, Json::Bool)),
        ]),
    };
    let workspace = workspace_root().map_or(Json::Null, |w| Json::Str(w.to_string_lossy().into()));
    let mut fields = vec![
        ("schema".into(), Json::Int(SIDE_SCHEMA)),
        ("run_id".into(), Json::Str(run_id().to_string())),
        ("workspace".into(), workspace),
        ("measurement".into(), Json::Str(measurement())),
        ("group".into(), Json::Str(rec.group.clone())),
        ("scenario".into(), Json::Str(rec.scenario.clone())),
        ("frames".into(), Json::Int(rec.frames.into())),
        ("excluded_ns".into(), Json::Int(rec.excluded_ns as i128)),
        ("invocations".into(), Json::Int(rec.invocations.into())),
        (
            "primitives".into(),
            Json::Obj(
                rec.primitives
                    .iter()
                    .map(|(k, v)| ((*k).to_string(), Json::Int((*v).into())))
                    .collect(),
            ),
        ),
        (
            "batches".into(),
            rec.batches.map_or(Json::Null, |b| Json::Int(b.into())),
        ),
        ("cadence".into(), cadence),
        (
            "inputs".into(),
            rec.inputs.as_ref().map_or(Json::Null, inputs_json),
        ),
        (
            "budget_ms".into(),
            rec.budget_ms.map_or(Json::Null, Json::Num),
        ),
        (
            "series".into(),
            rec.scaling
                .as_ref()
                .map_or(Json::Null, |(s, _)| Json::Str(s.clone())),
        ),
        (
            "entities".into(),
            rec.scaling
                .as_ref()
                .map_or(Json::Null, |(_, e)| Json::Int((*e).into())),
        ),
        (
            "checks".into(),
            Json::Arr(rec.checks.iter().map(|c| Json::Str((*c).into())).collect()),
        ),
    ];
    if let Some((check, detail)) = failed {
        fields.push((
            "failed".into(),
            Json::Obj(vec![
                ("check".into(), Json::Str(check.clone())),
                ("detail".into(), Json::Str(detail.clone())),
            ]),
        ));
    }
    Json::Obj(fields)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("benchkit-{name}-{}", run_id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn rec(group: &str, scenario: &str, frames: u64) -> ScenarioRecord {
        ScenarioRecord {
            group: group.into(),
            scenario: scenario.into(),
            frames,
            excluded_ns: 7,
            primitives: BTreeMap::new(),
            batches: None,
            cadence: None,
            budget_ms: None,
            scaling: None,
            inputs: None,
            checks: vec!["quads"],
            invocations: 1,
        }
    }

    #[test]
    fn record_merges_invocations() {
        let dir = temp("merge");
        record_in(&dir, rec("g", "merge", 10)).unwrap();
        let path = record_in(&dir, rec("g", "merge", 5)).unwrap();
        let text = fs::read_to_string(path).unwrap();
        assert!(text.contains("\"frames\":15"), "{text}");
        assert!(text.contains("\"invocations\":2"), "{text}");
        assert!(text.contains("\"excluded_ns\":14"), "{text}");
        assert!(text.contains("\"checks\":[\"quads\"]"), "{text}");
        let id = format!("\"run_id\":\"{}\"", run_id());
        assert!(text.contains(&id), "{text}");
    }

    #[test]
    fn inputs_merge_across_invocations_and_serialize_quantiles() {
        let dir = temp("inputs");
        let inputs = |latency: Vec<u64>| {
            let mut s = InputStats::new(0.5);
            s.moves = latency.len() as u64;
            s.input_frames = latency.len() as u64;
            s.dispatch_ns = vec![10; latency.len()];
            s.latency_ns = latency;
            s
        };
        let mut a = rec("g", "inputs", 4);
        a.inputs = Some(inputs(vec![100, 200]));
        let mut b = rec("g", "inputs", 4);
        b.inputs = Some(inputs(vec![300, 400]));
        record_in(&dir, a).unwrap();
        let text = fs::read_to_string(record_in(&dir, b).unwrap()).unwrap();
        for want in [
            "\"min_response\":0.5",
            "\"dispatched\":{\"moves\":4",
            "\"input_frames\":4,\"responded\":4",
            "\"latency_ns\":{\"p50\":200,\"p90\":400,\"p99\":400,\"max\":400}",
            "\"dispatch_ns\":{\"p50\":10,\"p99\":10,\"max\":10}",
        ] {
            assert!(text.contains(want), "{want} not in {text}");
        }
        let plain = fs::read_to_string(record_in(&dir, rec("g", "plain", 1)).unwrap()).unwrap();
        assert!(plain.contains("\"inputs\":null"), "{plain}");
    }

    #[test]
    fn mark_failed_survives_later_records() {
        let dir = temp("failed");
        record_in(&dir, rec("g", "failed", 3)).unwrap();
        let text = fs::read_to_string(
            mark_failed_in(&dir, "g", "failed", "validate_post", "only \"1\" quad").unwrap(),
        )
        .unwrap();
        assert!(
            text.contains(
                "\"failed\":{\"check\":\"validate_post\",\"detail\":\"only \\\"1\\\" quad\"}"
            ),
            "{text}"
        );
        let path = record_in(&dir, rec("g", "failed", 4)).unwrap();
        let text = fs::read_to_string(path).unwrap();
        assert!(
            text.contains("\"failed\":{\"check\":\"validate_post\""),
            "{text}"
        );
        assert!(text.contains("\"frames\":7"), "{text}");
    }

    #[test]
    fn mark_failed_without_prior_record_writes_file() {
        let dir = temp("failed-fresh");
        let path = mark_failed_in(&dir, "g", "fresh", "validate_pre", "x").unwrap();
        let text = fs::read_to_string(path).unwrap();
        assert!(
            text.contains("\"frames\":0") && text.contains("\"failed\""),
            "{text}"
        );
    }

    #[test]
    fn unsafe_names_are_rejected_before_any_write() {
        let dir = temp("unsafe");
        for bad in [
            "a/b", "a\\b", "..", "x..y", "q?", "a:b", "a*", "a|b", "a^b", "a<b", "",
        ] {
            assert!(check_component("scenario", bad).is_err(), "{bad:?}");
            let err = record_in(&dir, rec("g", bad, 1)).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{bad:?}");
            assert!(mark_failed_in(&dir, bad, "s", "c", "d").is_err(), "{bad:?}");
        }
        assert!(!dir.join("benchkit").exists());
        assert!(check_component("scenario", &"x".repeat(64)).is_ok());
        let long = check_component("scenario", &"x".repeat(65)).unwrap_err();
        assert!(long.contains("65 bytes"), "{long}");
        assert!(check_component("scenario", "plain-2000").is_ok());
    }

    #[test]
    fn record_atomic_no_tmp_left() {
        let dir = temp("atomic");
        let path = record_in(&dir, rec("g", "atomic", 1)).unwrap();
        let leftovers = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().is_some_and(|x| x == "tmp"))
            .count();
        assert_eq!(leftovers, 0);
        assert_eq!(path, dir.join("benchkit/g/atomic.json"));
    }

    #[test]
    fn batches_take_max_and_absent_is_null() {
        let dir = temp("batches");
        let text = fs::read_to_string(record_in(&dir, rec("g", "batches", 1)).unwrap()).unwrap();
        assert!(text.contains("\"batches\":null"), "{text}");
        let mut a = rec("g", "batches", 1);
        a.batches = Some(12);
        record_in(&dir, a).unwrap();
        let mut b = rec("g", "batches", 1);
        b.batches = Some(7);
        let text = fs::read_to_string(record_in(&dir, b).unwrap()).unwrap();
        assert!(text.contains("\"batches\":12"), "{text}");
    }

    #[test]
    fn primitives_take_max_and_cadence_sums() {
        let dir = temp("prim");
        let mut a = rec("g", "prim", 1);
        a.primitives.insert("quads", 100);
        let mut c = Cadence::new(1.0, 0.25);
        for f in 0..6 {
            c.observe(f + 1, f);
        }
        a.cadence = Some(c.clone());
        record_in(&dir, a).unwrap();
        let mut b = rec("g", "prim", 1);
        b.primitives.insert("quads", 60);
        b.cadence = Some(c);
        let text = fs::read_to_string(record_in(&dir, b).unwrap()).unwrap();
        assert!(text.contains("\"primitives\":{\"quads\":100}"), "{text}");
        assert!(text.contains("\"schema\":3"), "{text}");
        assert!(
            text.contains(
                "\"cadence\":{\"expected\":1,\"tolerance\":0.25,\"min_pushes\":4,\"pushes\":8,\"span\":8,\"ratio\":1,\"ok\":true}"
            ),
            "{text}"
        );
    }

    #[test]
    fn measurement_defaults_to_wall_time_and_is_written() {
        assert_eq!(measurement_from(None), "wall-time");
        assert_eq!(measurement_from(Some("cycles".into())), "cycles");
        let dir = temp("measurement");
        let text = fs::read_to_string(record_in(&dir, rec("g", "meas", 1)).unwrap()).unwrap();
        assert!(
            text.contains(&format!("\"measurement\":\"{}\"", measurement())),
            "{text}"
        );
    }

    #[test]
    fn run_marker_names_run_and_key() {
        assert_eq!(
            run_marker("Demo", "plain-2000"),
            format!("gpui-benchkit: run {} Demo/plain-2000", run_id())
        );
    }

    #[test]
    fn declared_cadence_is_never_null_and_expected_is_not_widened() {
        let dir = temp("declared");
        let mut r = rec("g", "declared", 1);
        r.cadence = Some(Cadence::new(1.0 / 6.0, 0.25));
        let text = fs::read_to_string(record_in(&dir, r).unwrap()).unwrap();
        assert!(
            text.contains("\"expected\":0.16666667,\"tolerance\":0.25,\"min_pushes\":4,\"pushes\":0,\"span\":0,\"ratio\":null,\"ok\":null"),
            "{text}"
        );
    }

    #[test]
    fn budget_is_written_and_survives_merging() {
        let dir = temp("budget");
        let mut a = rec("g", "budget", 1);
        a.budget_ms = Some(16.7);
        record_in(&dir, a).unwrap();
        let mut b = rec("g", "budget", 1);
        b.budget_ms = Some(16.7);
        let text = fs::read_to_string(record_in(&dir, b).unwrap()).unwrap();
        assert!(text.contains("\"budget_ms\":16.7"), "{text}");
        let none = fs::read_to_string(record_in(&dir, rec("g", "nobudget", 1)).unwrap()).unwrap();
        assert!(none.contains("\"budget_ms\":null"), "{none}");
    }

    #[test]
    fn scaling_is_written_and_survives_merging() {
        let dir = temp("scaling");
        let mut a = rec("g", "curve-500", 1);
        a.scaling = Some(("canvas".into(), 500));
        record_in(&dir, a.clone()).unwrap();
        let text = fs::read_to_string(record_in(&dir, a).unwrap()).unwrap();
        assert!(
            text.contains("\"series\":\"canvas\",\"entities\":500"),
            "{text}"
        );
        let none = fs::read_to_string(record_in(&dir, rec("g", "flat", 1)).unwrap()).unwrap();
        assert!(none.contains("\"series\":null,\"entities\":null"), "{none}");
    }

    #[test]
    fn record_concurrent_same_key() {
        let dir = temp("concurrent");
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let dir = dir.clone();
                std::thread::spawn(move || {
                    (0..10)
                        .map(|_| record_in(&dir, rec("g", "concurrent", 2)))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        for h in handles {
            for r in h.join().unwrap() {
                r.unwrap();
            }
        }
        let text = fs::read_to_string(dir.join("benchkit/g/concurrent.json")).unwrap();
        assert!(text.contains("\"frames\":160"), "{text}");
        assert!(text.contains("\"invocations\":80"), "{text}");
    }

    #[test]
    fn side_file_records_workspace_root() {
        let dir = temp("workspace-key");
        let path = record_in(&dir, rec("g", "ws", 1)).unwrap();
        let text = fs::read_to_string(path).unwrap();
        let root = workspace_root().expect("tests run under cargo");
        assert!(root.join("Cargo.lock").is_file());
        let mut expected = String::new();
        Json::Str(root.to_string_lossy().into()).write(&mut expected);
        assert!(
            text.contains(&format!("\"workspace\":{expected}")),
            "{text}"
        );
    }

    #[test]
    fn lock_dir_finds_nearest_lock_above_start() {
        let root = temp("lock-dir");
        let nested = root.join("a/b");
        fs::create_dir_all(&nested).unwrap();
        fs::write(root.join("Cargo.lock"), "").unwrap();
        assert_eq!(lock_dir(&nested), Some(root.as_path()));
        assert_eq!(lock_dir(&root), Some(root.as_path()));
    }

    #[test]
    fn target_dir_prefers_env_else_cargo_lock() {
        // Workspace Cargo.lock lives above this crate's manifest dir.
        if std::env::var_os("CARGO_TARGET_DIR").is_none() {
            let t = target_dir().unwrap();
            assert!(t.ends_with("target"));
            assert!(t.parent().unwrap().join("Cargo.lock").is_file());
        }
    }
}
