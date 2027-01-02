//! Stage, validate and apply `init`; see the design spec's Behavior section.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use super::plan::{
    append_bench, find_target, patch_crates_io, preflight, validate_name, workspace_declares,
    GitRef, GpuiSource, Target, GPUI_REQ,
};
use super::templates::{render_bench, render_workflow};
use super::Options;
use crate::doctor::run_cargo_raw;

const MANUAL_STEPS: &str = "see the README for the manual setup steps";
const KIT_VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn run(opts: &Options) -> Result<i32, String> {
    validate_name(&opts.name)?;
    let manifest_arg = opts.manifest_path.as_ref();
    check_cargo_add()?;
    let meta_text = cargo(
        &["metadata", "--format-version", "1", "--no-deps"],
        manifest_arg,
        None,
    )?;
    let target = find_target(&meta_text, opts.package.as_deref())?;
    let meta: Value = serde_json::from_str(&meta_text)
        .map_err(|e| format!("parsing cargo metadata output: {e}"))?;
    let pkg_manifest = read(&target.manifest)?;
    preflight(&target, &opts.name, &|p| p.exists(), &pkg_manifest)?;

    let stage = Stage::create(&meta, &target)?;
    println!("staging in {}", stage.root.display());
    let staged_pkg = stage.map(&target.manifest)?;
    let staged_root = stage.map(&target.workspace_root.join("Cargo.toml"))?;
    let stage_cwd = stage.map(&target.workspace_root)?;
    let stage_err = |step: &str, e: String| {
        format!(
            "{step} failed in the staging copy, nothing was changed in your project: {e}\n\
             if this is not a network or feature problem, {MANUAL_STEPS}"
        )
    };

    let kit = format!("gpui_benchkit@{KIT_VERSION}");
    let gpui_req = format!("gpui@{GPUI_REQ}");
    let platform_req = format!("gpui_platform@{GPUI_REQ}");
    let mut adds: Vec<Vec<String>> =
        vec![add_args(&target.package, &[&kit, "--features", "bench"])];
    let root_text = read(&target.workspace_root.join("Cargo.toml"))?;
    let inherit_gpui = workspace_declares(&root_text, "gpui");
    let inherit_platform = workspace_declares(&root_text, "gpui_platform");
    match &target.gpui {
        // Without a source, cargo keeps `workspace = true` on the member line.
        _ if inherit_gpui || inherit_platform => {
            let gpui_args: &[&str] = if inherit_gpui {
                &["gpui", "--features", "bench-support"]
            } else {
                &[&gpui_req, "--features", "bench-support"]
            };
            let platform_args: &[&str] = if inherit_platform {
                &["gpui_platform", "--features", "font-kit"]
            } else {
                &[&platform_req, "--features", "font-kit"]
            };
            adds.push(add_args(&target.package, gpui_args));
            adds.push(add_args(&target.package, platform_args));
        }
        GpuiSource::CratesIo { .. } => {
            adds.push(add_args(
                &target.package,
                &[&gpui_req, "--features", "bench-support"],
            ));
            adds.push(add_args(
                &target.package,
                &[&platform_req, "--features", "font-kit"],
            ));
        }
        GpuiSource::Git { url, reference, .. } => {
            let mut gpui = vec!["gpui", "--features", "bench-support"];
            let mut platform = vec!["gpui_platform", "--features", "font-kit"];
            for args in [&mut gpui, &mut platform] {
                args.extend(["--git", url]);
                match reference {
                    GitRef::Rev(v) => args.extend(["--rev", v]),
                    GitRef::Branch(v) => args.extend(["--branch", v]),
                    GitRef::Tag(v) => args.extend(["--tag", v]),
                    GitRef::DefaultBranch => {}
                }
            }
            adds.push(add_args(&target.package, &gpui));
            adds.push(add_args(&target.package, &platform));
        }
    }
    let fail_at = std::env::var("GPUI_BENCHKIT_INIT_FAIL_AT") // test-only hook
        .ok()
        .and_then(|v| v.parse::<usize>().ok());
    for (i, args) in adds.iter().enumerate() {
        let shown = args.join(" ");
        println!("cargo {shown}");
        if fail_at == Some(i + 1) {
            return Err(stage_err(
                &format!("`cargo {shown}`"),
                "forced failure (GPUI_BENCHKIT_INIT_FAIL_AT)".into(),
            ));
        }
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        cargo(&refs, Some(&staged_pkg), Some(&stage_cwd))
            .map_err(|e| stage_err(&format!("`cargo {shown}`"), e))?;
    }

    println!("append [[bench]] {}", opts.name);
    let staged_pkg_text = append_bench(&read(&staged_pkg)?, &opts.name);
    write(&staged_pkg, &staged_pkg_text)?;
    // Metadata fails on a declared [[bench]] whose file is missing.
    let staged_bench = stage.map(&target.package_dir)?.join("benches");
    fs::create_dir_all(&staged_bench)
        .map_err(|e| format!("creating {}: {e}", staged_bench.display()))?;
    write(&staged_bench.join(format!("{}.rs", opts.name)), "")?;
    if let GpuiSource::Git { url, reference, .. } = &target.gpui {
        println!("patch [patch.crates-io] for gpui and gpui_platform");
        let root_text = read(&staged_root)?;
        if let Some(patched) = patch_crates_io(&root_text, url, reference)? {
            write(&staged_root, &patched)?;
        }
    }

    println!("validating resolution");
    let full = cargo(
        &["metadata", "--format-version", "1"],
        Some(&staged_pkg),
        Some(&stage_cwd),
    )
    .map_err(|e| stage_err("`cargo metadata`", e))?;
    check_resolution(&full, &target.package)?;

    let bench_rel = relative_slash(&target.package_dir, &target.workspace_root)
        .map(|d| {
            if d.is_empty() {
                format!("benches/{}.rs", opts.name)
            } else {
                format!("{d}/benches/{}.rs", opts.name)
            }
        })
        .ok_or("package directory is outside the workspace root")?;
    let bench_path = target
        .package_dir
        .join("benches")
        .join(format!("{}.rs", opts.name));
    let workflow_path = target.workspace_root.join(".github/workflows/bench.yml");
    let bench_src = render_bench(&opts.name);
    let workflow_src = render_workflow(&target.package, &opts.name, &bench_rel, KIT_VERSION);

    let mut manifests: Vec<(PathBuf, String, String)> = Vec::new();
    let mut add_manifest = |real: &Path, staged: &Path| -> Result<(), String> {
        let (old, new) = (read(real)?, read(staged)?);
        if old != new {
            manifests.push((real.to_path_buf(), old, new));
        }
        Ok(())
    };
    add_manifest(&target.manifest, &staged_pkg)?;
    if staged_root != staged_pkg {
        add_manifest(&target.workspace_root.join("Cargo.toml"), &staged_root)?;
    }

    if opts.dry_run {
        for (path, old, new) in &manifests {
            print!("{}", manifest_diff(&path.display().to_string(), old, new));
        }
        for (path, src) in [(&bench_path, &bench_src), (&workflow_path, &workflow_src)] {
            println!("--- new file {}\n{src}", path.display());
        }
        println!("dry run: nothing was changed");
        return Ok(0);
    }

    let mut changes: Vec<Change> = manifests
        .into_iter()
        .map(|(path, _, new)| Change {
            path,
            contents: new.into_bytes(),
        })
        .collect();
    changes.push(Change {
        path: bench_path,
        contents: bench_src.into_bytes(),
    });
    changes.push(Change {
        path: workflow_path,
        contents: workflow_src.into_bytes(),
    });
    let real_lock = target.workspace_root.join("Cargo.lock");
    if real_lock.exists() {
        let contents = fs::read(stage.map(&real_lock)?)
            .map_err(|e| format!("reading staged Cargo.lock: {e}"))?;
        changes.push(Change {
            path: real_lock,
            contents,
        });
    }
    for change in &changes {
        println!("write {}", change.path.display());
    }
    apply(&changes)?;
    println!(
        "next: cargo bench -p {} --bench {} -- --test",
        target.package, opts.name
    );
    Ok(0)
}

fn check_cargo_add() -> Result<(), String> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    match Command::new(&cargo).args(["add", "--help"]).output() {
        Err(e) => Err(format!("cannot run {cargo} ({e}); is it on PATH?")),
        Ok(out) if !out.status.success() => Err(format!(
            "this cargo has no `cargo add` (needs 1.62+); upgrade cargo\n{}",
            String::from_utf8_lossy(&out.stderr).trim_end()
        )),
        Ok(_) => Ok(()),
    }
}

fn add_args(package: &str, rest: &[&str]) -> Vec<String> {
    ["add", "--dev", "-p", package]
        .into_iter()
        .chain(rest.iter().copied())
        .map(String::from)
        .collect()
}

fn cargo(args: &[&str], manifest: Option<&PathBuf>, cwd: Option<&Path>) -> Result<String, String> {
    run_cargo_raw(args, manifest, cwd).map_err(|(message, _)| message)
}

fn read(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map_err(|e| format!("reading {}: {e}", path.display()))
}

fn write(path: &Path, contents: &str) -> Result<(), String> {
    fs::write(path, contents).map_err(|e| format!("writing {}: {e}", path.display()))
}

fn relative_slash(path: &Path, base: &Path) -> Option<String> {
    let rel = path.strip_prefix(base).ok()?;
    let parts: Vec<_> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    Some(parts.join("/"))
}

/// Temp copy of the workspace skeleton; removed on drop.
struct Stage {
    root: PathBuf,
    base: PathBuf,
}

impl Drop for Stage {
    fn drop(&mut self) {
        if let Err(e) = fs::remove_dir_all(&self.root) {
            eprintln!("warning: could not remove {}: {e}", self.root.display());
        }
    }
}

impl Stage {
    fn create(meta: &Value, target: &Target) -> Result<Stage, String> {
        let packages = meta
            .get("packages")
            .and_then(Value::as_array)
            .ok_or("cargo metadata output has no `packages`")?;
        let member_dirs: BTreeSet<PathBuf> = packages
            .iter()
            .filter_map(|p| p.get("manifest_path").and_then(Value::as_str))
            .filter_map(|m| Path::new(m).parent().map(Path::to_path_buf))
            .collect();
        let external: BTreeSet<PathBuf> = packages
            .iter()
            .flat_map(|p| {
                p.get("dependencies")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
            })
            .filter_map(|d| d.get("path").and_then(Value::as_str))
            .map(PathBuf::from)
            .filter(|p| !member_dirs.contains(p))
            .collect();

        let base = external
            .iter()
            .fold(target.workspace_root.clone(), |acc, p| {
                common_ancestor(&acc, p)
            });
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let root =
            std::env::temp_dir().join(format!("gpui-benchkit-init-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&root).map_err(|e| format!("creating {}: {e}", root.display()))?;
        let stage = Stage { root, base };

        let ws = &target.workspace_root;
        for name in [
            "Cargo.toml",
            "Cargo.lock",
            "rust-toolchain",
            "rust-toolchain.toml",
        ] {
            stage.copy_file_if_exists(&ws.join(name))?;
        }
        let cargo_dir = ws.join(".cargo");
        if cargo_dir.is_dir() {
            copy_dir(&cargo_dir, &stage.map(&cargo_dir)?)?;
        }
        for dir in &member_dirs {
            stage.copy_file_if_exists(&dir.join("Cargo.toml"))?;
        }
        for src in packages
            .iter()
            .flat_map(|p| {
                p.get("targets")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
            })
            .filter_map(|t| t.get("src_path").and_then(Value::as_str))
        {
            let staged = stage.map(Path::new(src))?;
            make_parent(&staged)?;
            fs::write(&staged, "").map_err(|e| format!("writing {}: {e}", staged.display()))?;
        }
        for dir in &external {
            copy_dir(dir, &stage.map(dir)?)?;
        }
        Ok(stage)
    }

    fn map(&self, real: &Path) -> Result<PathBuf, String> {
        let rel = real
            .strip_prefix(&self.base)
            .map_err(|_| format!("{} is outside the staging base", real.display()))?;
        Ok(self.root.join(rel))
    }

    fn copy_file_if_exists(&self, real: &Path) -> Result<(), String> {
        if !real.is_file() {
            return Ok(());
        }
        let staged = self.map(real)?;
        make_parent(&staged)?;
        fs::copy(real, &staged)
            .map(|_| ())
            .map_err(|e| format!("copying {}: {e}", real.display()))
    }
}

fn make_parent(path: &Path) -> Result<(), String> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    fs::create_dir_all(parent).map_err(|e| format!("creating {}: {e}", parent.display()))
}

fn common_ancestor(a: &Path, b: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for (x, y) in a.components().zip(b.components()) {
        if x != y {
            break;
        }
        out.push(x.as_os_str());
    }
    if out.as_os_str().is_empty()
        || matches!(out.components().next_back(), Some(Component::Prefix(_)))
    {
        out.push(Component::RootDir.as_os_str());
    }
    out
}

/// Recursive copy skipping `target/` and `.git/`; symlinks are not followed.
fn copy_dir(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| format!("creating {}: {e}", dst.display()))?;
    let entries = fs::read_dir(src).map_err(|e| format!("reading {}: {e}", src.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("reading {}: {e}", src.display()))?;
        let name = entry.file_name();
        if name == "target" || name == ".git" {
            continue;
        }
        let kind = entry
            .file_type()
            .map_err(|e| format!("reading {}: {e}", entry.path().display()))?;
        let to = dst.join(&name);
        if kind.is_dir() {
            copy_dir(&entry.path(), &to)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), &to)
                .map_err(|e| format!("copying {}: {e}", entry.path().display()))?;
        }
    }
    Ok(())
}

fn check_resolution(full_metadata: &str, package: &str) -> Result<(), String> {
    let v: Value = serde_json::from_str(full_metadata)
        .map_err(|e| format!("parsing staged cargo metadata: {e}"))?;
    let id_of = |name: &str| -> Result<String, String> {
        v.get("packages")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|p| p.get("name").and_then(Value::as_str) == Some(name))
            .and_then(|p| p.get("id").and_then(Value::as_str))
            .map(String::from)
            .ok_or_else(|| format!("staged resolution has no package `{name}`"))
    };
    let dep_id = |node_id: &str, dep: &str| -> Option<String> {
        v.get("resolve")?
            .get("nodes")?
            .as_array()?
            .iter()
            .find(|n| n.get("id").and_then(Value::as_str) == Some(node_id))?
            .get("deps")?
            .as_array()?
            .iter()
            .find(|d| d.get("name").and_then(Value::as_str) == Some(dep))?
            .get("pkg")
            .and_then(Value::as_str)
            .map(String::from)
    };
    let app = id_of(package)?;
    let kit = id_of("gpui_benchkit")?;
    for dep in ["gpui", "gpui_platform"] {
        let ours = dep_id(&app, dep);
        let theirs = dep_id(&kit, dep);
        match (ours, theirs) {
            (Some(a), Some(b)) if a == b => {}
            (Some(a), Some(b)) => {
                return Err(format!(
                    "`{package}` and gpui_benchkit resolve `{dep}` to different packages:\n  \
                     {package}: {a}\n  gpui_benchkit: {b}\nnothing was changed; {MANUAL_STEPS}"
                ));
            }
            (None, _) => {
                return Err(format!(
                    "`{package}` does not depend on `{dep}` after staging; nothing was changed; \
                     {MANUAL_STEPS}"
                ));
            }
            // The kit only reaches gpui_platform through its `bench` feature; without
            // that edge there is nothing to compare.
            (Some(_), None) if dep == "gpui_platform" => {}
            (Some(_), None) => {
                return Err(format!(
                    "gpui_benchkit has no `{dep}` dependency in the staged resolution; \
                     nothing was changed; {MANUAL_STEPS}"
                ));
            }
        }
    }
    Ok(())
}

struct Change {
    path: PathBuf,
    contents: Vec<u8>,
}

/// Writes every change, restoring all backups and removing created files on any error.
fn apply(changes: &[Change]) -> Result<(), String> {
    let mut backups: Vec<(PathBuf, Option<Vec<u8>>)> = Vec::new();
    let mut created_dirs: Vec<PathBuf> = Vec::new();
    let result = (|| -> Result<(), String> {
        for change in changes {
            let backup = match fs::read(&change.path) {
                Ok(bytes) => Some(bytes),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(format!("reading {}: {e}", change.path.display())),
            };
            backups.push((change.path.clone(), backup));
            if let Some(parent) = change.path.parent() {
                let first_missing = parent.ancestors().take_while(|a| !a.exists()).last();
                if let Some(dir) = first_missing {
                    created_dirs.push(dir.to_path_buf());
                }
                fs::create_dir_all(parent)
                    .map_err(|e| format!("creating {}: {e}", parent.display()))?;
            }
            fs::write(&change.path, &change.contents)
                .map_err(|e| format!("writing {}: {e}", change.path.display()))?;
        }
        Ok(())
    })();
    let Err(err) = result else {
        return Ok(());
    };
    let mut notes = Vec::new();
    for (path, backup) in backups.iter().rev() {
        let restored = match backup {
            Some(bytes) => fs::write(path, bytes),
            None => match fs::remove_file(path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                other => other,
            },
        };
        if let Err(e) = restored {
            notes.push(format!("could not restore {}: {e}", path.display()));
        }
    }
    for dir in created_dirs.iter().rev() {
        if let Err(e) = fs::remove_dir_all(dir) {
            if e.kind() != std::io::ErrorKind::NotFound {
                notes.push(format!("could not remove {}: {e}", dir.display()));
            }
        }
    }
    let paths: Vec<String> = backups
        .iter()
        .map(|(p, _)| p.display().to_string())
        .collect();
    println!("rolled back: {}", paths.join(", "));
    let mut msg = format!("{err}; your project was restored, check it with git status");
    for note in notes {
        msg.push_str(&format!("\n{note}"));
    }
    Err(msg)
}

fn manifest_diff(path: &str, old: &str, new: &str) -> String {
    format!("--- {path}\n{}", line_diff(old, new))
}

/// Removed lines are prefixed `-`, added `+`; unchanged lines are omitted.
fn line_diff(old: &str, new: &str) -> String {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let mut lcs = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            lcs[i][j] = if a[i] == b[j] {
                lcs[i + 1][j + 1] + 1
            } else {
                lcs[i + 1][j].max(lcs[i][j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut out = String::new();
    while i < a.len() || j < b.len() {
        if i < a.len() && j < b.len() && a[i] == b[j] {
            i += 1;
            j += 1;
        } else if i < a.len() && (j == b.len() || lcs[i + 1][j] >= lcs[i][j + 1]) {
            out.push_str(&format!("-{}\n", a[i]));
            i += 1;
        } else {
            out.push_str(&format!("+{}\n", b[j]));
            j += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_diff_added_and_removed() {
        let old = "a\nb\nc\nd\n";
        let new = "a\nx\nc\nd\ne\n";
        assert_eq!(line_diff(old, new), "-b\n+x\n+e\n");
    }

    #[test]
    fn dry_run_diff_shows_changed_line() {
        let old = "[dev-dependencies]\ngpui = \"0.3\"\n";
        let new =
            "[dev-dependencies]\ngpui = { version = \"0.3\", features = [\"bench-support\"] }\n";
        assert_eq!(
            manifest_diff("Cargo.toml", old, new),
            "--- Cargo.toml\n-gpui = \"0.3\"\n+gpui = { version = \"0.3\", features = [\"bench-support\"] }\n"
        );
    }

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "gpui-benchkit-apply-test-{tag}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn apply_rolls_back_on_write_failure() {
        let dir = scratch("rollback");
        let manifest = dir.join("Cargo.toml");
        fs::write(&manifest, "old").unwrap();
        // A regular file where a directory is needed makes the third write fail.
        let blocker = dir.join("blocker");
        fs::write(&blocker, "x").unwrap();
        let changes = [
            Change {
                path: manifest.clone(),
                contents: b"new".to_vec(),
            },
            Change {
                path: dir.join("benches/frame.rs"),
                contents: b"bench".to_vec(),
            },
            Change {
                path: blocker.join("bench.yml"),
                contents: b"wf".to_vec(),
            },
        ];
        let err = apply(&changes).unwrap_err();
        assert!(err.contains("restored"), "{err}");
        assert_eq!(fs::read_to_string(&manifest).unwrap(), "old");
        assert!(!dir.join("benches").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn apply_writes_all_changes() {
        let dir = scratch("ok");
        let changes = [Change {
            path: dir.join(".github/workflows/bench.yml"),
            contents: b"wf".to_vec(),
        }];
        apply(&changes).unwrap();
        assert_eq!(
            fs::read_to_string(dir.join(".github/workflows/bench.yml")).unwrap(),
            "wf"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn common_ancestor_of_sibling_dirs() {
        assert_eq!(
            common_ancestor(Path::new("/a/b/app"), Path::new("/a/lib")),
            PathBuf::from("/a")
        );
    }

    #[test]
    fn resolution_mismatch_names_both_ids() {
        let meta = r#"{"packages":[{"name":"app","id":"app 1"},{"name":"gpui_benchkit","id":"kit 1"}],
            "resolve":{"nodes":[
              {"id":"app 1","deps":[{"name":"gpui","pkg":"gpui A"},{"name":"gpui_platform","pkg":"plat A"}]},
              {"id":"kit 1","deps":[{"name":"gpui","pkg":"gpui B"},{"name":"gpui_platform","pkg":"plat A"}]}]}}"#;
        let err = check_resolution(meta, "app").unwrap_err();
        assert!(err.contains("gpui A") && err.contains("gpui B"), "{err}");
        let ok = meta.replace("gpui B", "gpui A");
        check_resolution(&ok, "app").unwrap();
    }
}
