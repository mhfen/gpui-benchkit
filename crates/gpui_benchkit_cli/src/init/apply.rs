//! Stage, validate and apply `init`; see the design spec's Behavior section.

use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use super::plan::{
    append_bench, bench_rel, crate_deps, dev_dep_args, find_target, patch_crates_io, preflight,
    validate_name, workspace_declares, GpuiSource, Target,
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
    let root_manifest_path = target.workspace_root.join("Cargo.toml");
    let root_text = read(&root_manifest_path)?;
    let real_lock = target.workspace_root.join("Cargo.lock");
    let lock_snapshot = match fs::read(&real_lock) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("reading {}: {e}", real_lock.display())),
    };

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
    let mut adds: Vec<Vec<String>> = vec![add_args(
        &target.package,
        vec![kit, "--features".into(), "bench".into()],
    )];
    let mut patch_source = match &target.gpui {
        GpuiSource::Git { url, reference, .. } => Some((url.clone(), reference.clone())),
        GpuiSource::CratesIo { .. } => None,
    };
    for (krate, feature) in [("gpui", "bench-support"), ("gpui_platform", "font-kit")] {
        let deps = crate_deps(&meta, &target.package, krate);
        // A git-pinned crate needs the [patch] so the kit resolves to the same source.
        if let (None, Some(GpuiSource::Git { url, reference, .. })) = (&patch_source, &deps.normal)
        {
            patch_source = Some((url.clone(), reference.clone()));
        }
        let mut rest = dev_dep_args(
            krate,
            deps.has_dev,
            workspace_declares(&root_text, krate),
            deps.normal.as_ref(),
            &target.gpui,
        );
        rest.extend(["--features".to_string(), feature.to_string()]);
        adds.push(add_args(&target.package, rest));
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
    if let Some((url, reference)) = &patch_source {
        println!("patch [patch.crates-io] for gpui and gpui_platform");
        let staged_root_text = read(&staged_root)?;
        if let Some(patched) = patch_crates_io(&staged_root_text, url, reference)? {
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

    let bench_rel = bench_rel(&target, &opts.name)?;
    let bench_path = target
        .package_dir
        .join("benches")
        .join(format!("{}.rs", opts.name));
    let workflow_path = target.workspace_root.join(".github/workflows/bench.yml");
    let bench_src = render_bench(&opts.name);
    let workflow_src = render_workflow(&target.package, &opts.name, &bench_rel, KIT_VERSION);

    let mut manifests: Vec<(PathBuf, String, String)> = Vec::new();
    let mut add_manifest = |real: &Path, old: &str, staged: &Path| -> Result<(), String> {
        let new = read(staged)?;
        if old != new {
            manifests.push((real.to_path_buf(), old.to_string(), new));
        }
        Ok(())
    };
    add_manifest(&target.manifest, &pkg_manifest, &staged_pkg)?;
    if staged_root != staged_pkg {
        add_manifest(&root_manifest_path, &root_text, &staged_root)?;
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
        .map(|(path, old, new)| Change {
            path,
            contents: new.into_bytes(),
            expected: Some(old.into_bytes()),
        })
        .collect();
    changes.push(Change {
        path: bench_path,
        contents: bench_src.into_bytes(),
        expected: None,
    });
    changes.push(Change {
        path: workflow_path,
        contents: workflow_src.into_bytes(),
        expected: None,
    });
    if let Some(expected) = lock_snapshot {
        let contents = fs::read(stage.map(&real_lock)?)
            .map_err(|e| format!("reading staged Cargo.lock: {e}"))?;
        changes.push(Change {
            path: real_lock,
            contents,
            expected: Some(expected),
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

fn add_args(package: &str, rest: Vec<String>) -> Vec<String> {
    ["add", "--dev", "-p", package]
        .into_iter()
        .map(String::from)
        .chain(rest)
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
    /// `Some` replaces an existing file that must still hold these bytes; `None` creates it.
    expected: Option<Vec<u8>>,
}

/// Creates each missing ancestor of `dir` one level at a time, recording those it made.
fn create_dirs(dir: &Path, created: &mut Vec<PathBuf>) -> Result<(), String> {
    let mut missing: Vec<&Path> = dir.ancestors().take_while(|a| !a.exists()).collect();
    missing.reverse();
    for d in missing {
        match fs::create_dir(d) {
            Ok(()) => created.push(d.to_path_buf()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("creating {}: {e}", d.display())),
        }
    }
    Ok(())
}

type WriteFn = fn(&mut fs::File, &[u8]) -> std::io::Result<()>;

fn write_all_bytes(file: &mut fs::File, contents: &[u8]) -> std::io::Result<()> {
    file.write_all(contents)
}

/// A file this call created is removed again if writing its contents fails.
fn write_change(change: &Change, write: WriteFn) -> Result<(), String> {
    let mut opts = fs::OpenOptions::new();
    match change.expected {
        Some(_) => opts.write(true).truncate(true),
        None => opts.write(true).create_new(true),
    };
    let path = &change.path;
    let mut file = opts.open(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => format!(
            "{} appeared after the preflight check (a file or symlink); nothing was \
             overwritten, remove it or pass a different --name",
            path.display()
        ),
        _ => format!("writing {}: {e}", path.display()),
    })?;
    write(&mut file, &change.contents).map_err(|e| {
        let mut msg = format!("writing {}: {e}", path.display());
        if change.expected.is_none() {
            if let Err(rm) = fs::remove_file(path) {
                msg.push_str(&format!(
                    "\ncould not remove partial {}: {rm}",
                    path.display()
                ));
            }
        }
        msg
    })
}

/// Writes every change; on any error restores replaced files and removes only the
/// files and directories this run created.
fn apply(changes: &[Change]) -> Result<(), String> {
    apply_with(changes, write_all_bytes)
}

fn apply_with(changes: &[Change], write: WriteFn) -> Result<(), String> {
    for change in changes {
        let Some(expected) = &change.expected else {
            continue;
        };
        let now = fs::read(&change.path).map_err(|e| {
            format!(
                "reading {}: {e}; nothing was written, rerun init",
                change.path.display()
            )
        })?;
        if &now != expected {
            return Err(format!(
                "{} changed while init was running; nothing was written, rerun init",
                change.path.display()
            ));
        }
    }

    let mut done: Vec<(&Path, Option<&Vec<u8>>)> = Vec::new();
    let mut created_dirs: Vec<PathBuf> = Vec::new();
    let result = (|| -> Result<(), String> {
        for change in changes {
            if let Some(parent) = change.path.parent() {
                create_dirs(parent, &mut created_dirs)?;
            }
            match &change.expected {
                Some(old) => {
                    done.push((&change.path, Some(old)));
                    write_change(change, write)?;
                }
                None => {
                    write_change(change, write)?;
                    done.push((&change.path, None));
                }
            }
        }
        Ok(())
    })();
    let Err(err) = result else {
        return Ok(());
    };
    let mut notes = Vec::new();
    for (path, old) in done.iter().rev() {
        let restored = match old {
            Some(bytes) => fs::write(path, bytes),
            None => fs::remove_file(path),
        };
        if let Err(e) = restored {
            notes.push(format!("could not restore {}: {e}", path.display()));
        }
    }
    for dir in created_dirs.iter().rev() {
        if let Err(e) = fs::remove_dir(dir) {
            notes.push(format!("could not remove {}: {e}", dir.display()));
        }
    }
    let paths: Vec<String> = done.iter().map(|(p, _)| p.display().to_string()).collect();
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

    fn create(path: PathBuf, contents: &[u8]) -> Change {
        Change {
            path,
            contents: contents.to_vec(),
            expected: None,
        }
    }

    fn replace(path: PathBuf, old: &[u8], contents: &[u8]) -> Change {
        Change {
            path,
            contents: contents.to_vec(),
            expected: Some(old.to_vec()),
        }
    }

    #[test]
    fn apply_rolls_back_on_write_failure() {
        let dir = scratch("rollback");
        let manifest = dir.join("Cargo.toml");
        fs::write(&manifest, "old").unwrap();
        // A regular file where a directory is needed makes the last write fail.
        let blocker = dir.join("blocker");
        fs::write(&blocker, "x").unwrap();
        let changes = [
            replace(manifest.clone(), b"old", b"new"),
            create(dir.join("benches/frame.rs"), b"bench"),
            create(blocker.join("bench.yml"), b"wf"),
        ];
        let err = apply(&changes).unwrap_err();
        assert!(err.contains("restored"), "{err}");
        assert_eq!(fs::read_to_string(&manifest).unwrap(), "old");
        assert!(!dir.join("benches").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rollback_keeps_preexisting_dirs_and_unrelated_files() {
        let dir = scratch("keepdir");
        fs::create_dir_all(dir.join("benches")).unwrap();
        fs::write(dir.join("benches/other.rs"), "mine").unwrap();
        let blocker = dir.join("blocker");
        fs::write(&blocker, "x").unwrap();
        let changes = [
            create(dir.join("benches/frame.rs"), b"bench"),
            create(dir.join(".github/workflows/bench.yml"), b"wf"),
            create(blocker.join("x"), b"fail"),
        ];
        apply(&changes).unwrap_err();
        assert_eq!(
            fs::read_to_string(dir.join("benches/other.rs")).unwrap(),
            "mine"
        );
        assert!(!dir.join("benches/frame.rs").exists());
        assert!(dir.join("benches").is_dir());
        assert!(!dir.join(".github").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rollback_keeps_preexisting_dir_that_gained_a_file() {
        let dir = scratch("nonempty");
        let blocker = dir.join("blocker");
        fs::write(&blocker, "x").unwrap();
        let changes = [
            create(dir.join(".github/workflows/bench.yml"), b"wf"),
            create(blocker.join("x"), b"fail"),
        ];
        fs::create_dir_all(dir.join(".github")).unwrap();
        fs::write(dir.join(".github/keep.txt"), "mine").unwrap();
        apply(&changes).unwrap_err();
        assert_eq!(
            fs::read_to_string(dir.join(".github/keep.txt")).unwrap(),
            "mine"
        );
        assert!(!dir.join(".github/workflows").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rollback_keeps_created_dir_that_gained_a_foreign_file() {
        let dir = scratch("foreign");
        let changes = [
            create(dir.join("newdir/a.rs"), b"a"),
            create(dir.join("newdir/b.rs"), b"b"),
        ];
        // Stands in for another process dropping a file into the new dir mid-run.
        fn foreign_then_fail(file: &mut fs::File, contents: &[u8]) -> std::io::Result<()> {
            if contents == b"b" {
                let dir = std::env::var_os("BENCHKIT_TEST_DIR").unwrap();
                fs::write(Path::new(&dir).join("newdir/foreign.txt"), "theirs")?;
                return Err(std::io::Error::other("disk full"));
            }
            file.write_all(contents)
        }
        std::env::set_var("BENCHKIT_TEST_DIR", &dir);
        let err = apply_with(&changes, foreign_then_fail).unwrap_err();
        assert!(err.contains("could not remove"), "{err}");
        assert_eq!(
            fs::read_to_string(dir.join("newdir/foreign.txt")).unwrap(),
            "theirs"
        );
        assert!(!dir.join("newdir/a.rs").exists());
        assert!(!dir.join("newdir/b.rs").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn failed_write_after_create_leaves_no_partial_file() {
        let dir = scratch("partial");
        fn half_then_fail(file: &mut fs::File, contents: &[u8]) -> std::io::Result<()> {
            file.write_all(&contents[..1])?;
            Err(std::io::Error::other("disk full"))
        }
        let changes = [create(dir.join("benches/frame.rs"), b"bench")];
        let err = apply_with(&changes, half_then_fail).unwrap_err();
        assert!(err.contains("disk full"), "{err}");
        assert!(!dir.join("benches/frame.rs").exists());
        assert!(!dir.join("benches").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn apply_refuses_file_created_after_preflight() {
        let dir = scratch("late");
        let manifest = dir.join("Cargo.toml");
        fs::write(&manifest, "old").unwrap();
        fs::create_dir_all(dir.join("benches")).unwrap();
        fs::write(dir.join("benches/frame.rs"), "theirs").unwrap();
        let changes = [
            replace(manifest.clone(), b"old", b"new"),
            create(dir.join("benches/frame.rs"), b"bench"),
        ];
        let err = apply(&changes).unwrap_err();
        assert!(err.contains("appeared after"), "{err}");
        assert_eq!(fs::read_to_string(&manifest).unwrap(), "old");
        assert_eq!(
            fs::read_to_string(dir.join("benches/frame.rs")).unwrap(),
            "theirs"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn apply_refuses_dangling_symlink() {
        let dir = scratch("link");
        fs::create_dir_all(dir.join("benches")).unwrap();
        let outside = dir.join("outside.rs");
        let link = dir.join("benches/frame.rs");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        let err = apply(&[create(link.clone(), b"bench")]).unwrap_err();
        assert!(err.contains("appeared after"), "{err}");
        assert!(!outside.exists(), "wrote through the symlink");
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn apply_aborts_when_manifest_changed_after_staging() {
        let dir = scratch("stale");
        let manifest = dir.join("Cargo.toml");
        fs::write(&manifest, "edited by user").unwrap();
        let changes = [
            replace(manifest.clone(), b"old", b"new"),
            create(dir.join("benches/frame.rs"), b"bench"),
        ];
        let err = apply(&changes).unwrap_err();
        assert!(err.contains("changed while init was running"), "{err}");
        assert_eq!(fs::read_to_string(&manifest).unwrap(), "edited by user");
        assert!(!dir.join("benches").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn apply_writes_all_changes() {
        let dir = scratch("ok");
        apply(&[create(dir.join(".github/workflows/bench.yml"), b"wf")]).unwrap();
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
