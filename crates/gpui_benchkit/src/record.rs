use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::check::Cadence;
use crate::json::Json;

#[derive(Debug, Clone)]
pub struct ScenarioRecord {
    pub group: String,
    pub scenario: String,
    pub frames: u64,
    pub excluded_ns: u128,
    pub primitives: BTreeMap<&'static str, u64>,
    pub cadence: Option<Cadence>,
    pub checks: Vec<&'static str>,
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
    start
        .ancestors()
        .find(|dir| dir.join("Cargo.lock").is_file())
        .map(|dir| dir.join("target"))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("no Cargo.lock found above {}", start.display()),
            )
        })
}

pub fn record(rec: ScenarioRecord) -> io::Result<PathBuf> {
    record_in(&target_dir()?, rec)
}

pub fn record_in(target: &Path, rec: ScenarioRecord) -> io::Result<PathBuf> {
    let dir = target.join("benchkit").join(&rec.group);
    let path = dir.join(format!("{}.json", rec.scenario));
    let tmp = dir.join(format!("{}.json.tmp", rec.scenario));

    // The lock is held through the write so snapshots reach disk in merge order.
    let mut map = ACCUMULATED.lock().unwrap_or_else(|e| e.into_inner());
    let entry = map
        .entry((rec.group.clone(), rec.scenario.clone()))
        .or_insert_with(|| ScenarioRecord {
            invocations: 0,
            frames: 0,
            excluded_ns: 0,
            primitives: BTreeMap::new(),
            cadence: None,
            checks: Vec::new(),
            ..rec.clone()
        });
    merge_into(entry, &rec);
    let mut text = String::new();
    to_json(entry).write(&mut text);

    fs::create_dir_all(&dir)?;
    fs::write(&tmp, text)?;
    fs::rename(&tmp, &path)?;
    Ok(path)
}

fn merge_into(acc: &mut ScenarioRecord, rec: &ScenarioRecord) {
    acc.frames += rec.frames;
    acc.excluded_ns += rec.excluded_ns;
    acc.invocations += rec.invocations.max(1);
    for (kind, n) in &rec.primitives {
        let slot = acc.primitives.entry(kind).or_insert(0);
        *slot = (*slot).max(*n);
    }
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
}

fn to_json(rec: &ScenarioRecord) -> Json {
    let cadence = match &rec.cadence {
        None => Json::Null,
        Some(c) => Json::Obj(vec![
            ("pushes".into(), Json::Int(c.pushes().into())),
            ("span".into(), Json::Int(c.span().into())),
            (
                "ratio".into(),
                c.ratio().map_or(Json::Null, |r| Json::Num(r.into())),
            ),
            ("ok".into(), c.ok().map_or(Json::Null, Json::Bool)),
        ]),
    };
    Json::Obj(vec![
        ("schema".into(), Json::Int(1)),
        ("run_id".into(), Json::Str(run_id().to_string())),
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
        ("cadence".into(), cadence),
        (
            "checks".into(),
            Json::Arr(rec.checks.iter().map(|c| Json::Str((*c).into())).collect()),
        ),
    ])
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
            cadence: None,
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
    fn primitives_take_max_and_cadence_sums() {
        let dir = temp("prim");
        let mut a = rec("g", "prim", 1);
        a.primitives.insert("quads", 100);
        let mut c = Cadence::new(1.0, 0.1);
        for f in 0..5 {
            c.observe(f + 1, f);
        }
        a.cadence = Some(c.clone());
        record_in(&dir, a).unwrap();
        let mut b = rec("g", "prim", 1);
        b.primitives.insert("quads", 60);
        b.cadence = Some(c);
        let text = fs::read_to_string(record_in(&dir, b).unwrap()).unwrap();
        assert!(text.contains("\"primitives\":{\"quads\":100}"), "{text}");
        assert!(
            text.contains("\"cadence\":{\"pushes\":8,\"span\":8,\"ratio\":1,\"ok\":true}"),
            "{text}"
        );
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
    fn target_dir_prefers_env_else_cargo_lock() {
        // Workspace Cargo.lock lives above this crate's manifest dir.
        if std::env::var_os("CARGO_TARGET_DIR").is_none() {
            let t = target_dir().unwrap();
            assert!(t.ends_with("target"));
            assert!(t.parent().unwrap().join("Cargo.lock").is_file());
        }
    }
}
