//! Drives the real binary against temp cargo apps. All need network.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

const TOOLCHAIN: &str = "1.100.0";

fn kit_path() -> String {
    fs::canonicalize(concat!(env!("CARGO_MANIFEST_DIR"), "/../gpui_benchkit"))
        .unwrap()
        .display()
        .to_string()
}

fn patch_table() -> String {
    format!(
        "\n[patch.crates-io]\ngpui_benchkit = {{ path = \"{}\" }}\n",
        kit_path()
    )
}

/// Temp dir removed on drop, so failed assertions still clean up.
struct Temp(PathBuf);

impl Temp {
    fn new(label: &str) -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "gpui-benchkit-init-{label}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Temp(dir)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn cargo() -> Command {
    let mut c = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    c.env("RUSTUP_TOOLCHAIN", TOOLCHAIN);
    c
}

fn init_cmd(cwd: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_gpui-benchkit"));
    c.current_dir(cwd)
        .env("RUSTUP_TOOLCHAIN", TOOLCHAIN)
        .arg("init")
        .args(args);
    c
}

fn run(mut c: Command) -> Output {
    c.output().unwrap()
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// `cargo new` an app and append `deps` under `[dependencies]` plus the kit patch.
fn new_app(parent: &Path, name: &str, deps: &str, patch: bool) -> PathBuf {
    let out = run({
        let mut c = cargo();
        c.current_dir(parent)
            .args(["new", "--vcs", "none", "--bin", name]);
        c
    });
    assert!(out.status.success(), "cargo new: {}", text(&out.stderr));
    let dir = parent.join(name);
    let mut manifest = fs::read_to_string(dir.join("Cargo.toml")).unwrap();
    manifest.push_str(deps);
    if patch {
        manifest.push_str(&patch_table());
    }
    fs::write(dir.join("Cargo.toml"), manifest).unwrap();
    dir
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(dir: &Path, root: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                out.insert(path.strip_prefix(root).unwrap().to_path_buf(), Vec::new());
                walk(&path, root, out);
            } else {
                out.insert(
                    path.strip_prefix(root).unwrap().to_path_buf(),
                    fs::read(&path).unwrap(),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

#[test]
#[ignore = "network"]
fn dry_run_without_lockfile_changes_nothing() {
    let tmp = Temp::new("dry");
    let app = new_app(&tmp.0, "app", "gpui = \"0.3\"\n", true);
    let before = snapshot(&app);

    let out = run(init_cmd(&app, &["--dry-run"]));
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{stdout}{}", text(&out.stderr));
    assert!(stdout.contains("+[[bench]]"), "{stdout}");
    assert_eq!(snapshot(&app), before);
    assert!(!app.join("Cargo.lock").exists());
}

#[test]
#[ignore = "network"]
fn forced_failure_rolls_back() {
    let tmp = Temp::new("fail");
    let app = new_app(&tmp.0, "app", "gpui = \"0.3\"\n", true);
    let before = snapshot(&app);

    let out = run({
        let mut c = init_cmd(&app, &[]);
        c.env("GPUI_BENCHKIT_INIT_FAIL_AT", "2");
        c
    });
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stdout));
    assert!(
        text(&out.stderr).contains("error:"),
        "{}",
        text(&out.stderr)
    );
    assert!(
        text(&out.stderr).contains("forced failure"),
        "{}",
        text(&out.stderr)
    );
    assert_eq!(snapshot(&app), before);
}

#[test]
fn missing_cargo_reports_spawn_failure() {
    let tmp = Temp::new("nocargo");
    let app = new_app(&tmp.0, "app", "gpui = \"0.3\"\n", true);
    let out = run({
        let mut c = init_cmd(&app, &[]);
        c.env("CARGO", "/nonexistent");
        c
    });
    assert_eq!(out.status.code(), Some(2));
    let err = text(&out.stderr);
    assert!(err.contains("cannot run /nonexistent"), "{err}");
    assert!(!err.contains("needs 1.62"), "{err}");
}

#[test]
fn bad_name_rejected_before_cargo() {
    let tmp = Temp::new("name");
    let app = new_app(&tmp.0, "app", "gpui = \"0.3\"\n", true);
    for bad in ["../frame", "a;b"] {
        let out = run({
            let mut c = init_cmd(&app, &["--name", bad]);
            c.env("CARGO", "/nonexistent");
            c
        });
        assert_eq!(out.status.code(), Some(2), "{bad}");
        assert!(
            text(&out.stderr).contains("[A-Za-z0-9][A-Za-z0-9_-]*"),
            "{bad}: {}",
            text(&out.stderr)
        );
    }
}

#[test]
#[ignore = "network"]
fn git_pinned_abbreviated_rev_with_existing_patch() {
    let tmp = Temp::new("git");
    let git = "{ git = \"https://github.com/zed-industries/gpui\", rev = \"dae5f99\" }";
    let deps = format!("gpui = {git}\ngpui_platform = {git}\n");
    let app = new_app(&tmp.0, "app", &deps, true);

    let out = run(init_cmd(&app, &[]));
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}{}",
        text(&out.stdout),
        text(&out.stderr)
    );

    let manifest = fs::read_to_string(app.join("Cargo.toml")).unwrap();
    let section = |name: &str| -> String {
        manifest
            .split("\n[")
            .find(|s| s.trim_start_matches('[').starts_with(&format!("{name}]")))
            .unwrap_or_else(|| panic!("no [{name}] in {manifest}"))
            .to_string()
    };
    let url = "git = \"https://github.com/zed-industries/gpui\"";
    let dev = section("dev-dependencies");
    let patch = section("patch.crates-io");
    for (what, body) in [("dev-dependencies", &dev), ("patch.crates-io", &patch)] {
        for krate in ["gpui", "gpui_platform"] {
            let line = body
                .lines()
                .find(|l| l.starts_with(&format!("{krate} =")))
                .unwrap_or_else(|| panic!("no {krate} in [{what}]:\n{body}"));
            assert!(
                line.contains(url) && line.contains("rev = \"dae5f99\""),
                "[{what}] {line}"
            );
        }
    }
    let has_sha = manifest
        .split(|c: char| !c.is_ascii_hexdigit())
        .any(|w| w.len() == 40);
    assert!(!has_sha, "resolved SHA leaked into manifest:\n{manifest}");
    assert_eq!(
        manifest.matches("[patch.crates-io]").count(),
        1,
        "{manifest}"
    );

    assert_same_gpui(&app);
}

/// Asserts the app and the kit resolve one `gpui` package each, and the same one.
fn assert_same_gpui(dir: &Path) {
    let meta = run({
        let mut c = cargo();
        c.current_dir(dir)
            .args(["metadata", "--format-version", "1"]);
        c
    });
    assert!(meta.status.success(), "{}", text(&meta.stderr));
    let meta: serde_json::Value = serde_json::from_slice(&meta.stdout).unwrap();
    let nodes = meta["resolve"]["nodes"].as_array().unwrap();
    let gpui_dep_of = |pkg: &str| -> Vec<String> {
        let node = nodes
            .iter()
            .find(|n| n["id"].as_str().unwrap().contains(pkg))
            .unwrap_or_else(|| panic!("no node for {pkg}"));
        node["deps"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|d| d["name"] == "gpui")
            .map(|d| d["pkg"].as_str().unwrap().to_string())
            .collect()
    };
    let app_gpui = gpui_dep_of("/app#");
    let kit_gpui = gpui_dep_of("/gpui_benchkit#");
    assert_eq!(app_gpui.len(), 1, "{app_gpui:?}");
    assert_eq!(app_gpui, kit_gpui);
}

const GIT_GPUI: &str = "{ git = \"https://github.com/zed-industries/gpui\", rev = \"dae5f99\" }";

/// A one-member workspace at `ws/app` with the given root and app dependency tables.
fn mixed_workspace(tmp: &Temp, ws_deps: &str, app_deps: &str) -> PathBuf {
    let root = tmp.0.join("ws");
    fs::create_dir_all(root.join("app/src")).unwrap();
    fs::write(root.join("app/src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(
        root.join("Cargo.toml"),
        format!(
            "[workspace]\nmembers = [\"app\"]\nresolver = \"2\"\n\n[workspace.dependencies]\n{ws_deps}{}",
            patch_table()
        ),
    )
    .unwrap();
    fs::write(
        root.join("app/Cargo.toml"),
        format!(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n{app_deps}"
        ),
    )
    .unwrap();
    root
}

fn init_ok(root: &Path) {
    let out = run(init_cmd(root, &["-p", "app"]));
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}{}",
        text(&out.stdout),
        text(&out.stderr)
    );
}

#[test]
#[ignore = "network"]
fn init_mixed_workspace_platform_app_git_gpui() {
    let tmp = Temp::new("mixed1");
    let root = mixed_workspace(
        &tmp,
        "gpui_platform = \"0.3\"\n",
        &format!("gpui = {GIT_GPUI}\n"),
    );
    init_ok(&root);
    assert_same_gpui(&root);
}

#[test]
#[ignore = "network"]
fn init_mixed_workspace_gpui_app_git_platform() {
    let tmp = Temp::new("mixed2");
    let root = mixed_workspace(
        &tmp,
        "gpui = \"0.3\"\n",
        &format!("gpui.workspace = true\ngpui_platform = {GIT_GPUI}\n"),
    );
    init_ok(&root);
    assert_same_gpui(&root);
}

#[test]
#[ignore = "network"]
fn init_keeps_exact_dev_dependency_pin() {
    let tmp = Temp::new("pin");
    let app = new_app(
        &tmp.0,
        "app",
        "gpui = \"0.3\"\n\n[dev-dependencies]\ngpui = \"=0.3.0\"\n",
        true,
    );
    let out = run(init_cmd(&app, &[]));
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}{}",
        text(&out.stdout),
        text(&out.stderr)
    );
    let manifest = fs::read_to_string(app.join("Cargo.toml")).unwrap();
    let dev = manifest.split("[dev-dependencies]").nth(1).unwrap();
    let line = dev
        .lines()
        .find(|l| l.starts_with("gpui "))
        .unwrap_or_else(|| panic!("no gpui in {manifest}"));
    assert!(line.contains("=0.3.0"), "{line}");
    assert!(line.contains("bench-support"), "{line}");
}

#[test]
#[ignore = "network"]
fn init_respects_manifest_path() {
    let tmp = Temp::new("mpath");
    let root = tmp.0.join("ws");
    fs::create_dir_all(root.join("crates/app/src")).unwrap();
    fs::write(root.join("crates/app/src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(
        root.join("Cargo.toml"),
        format!(
            "[workspace]\nmembers = [\"crates/app\"]\nresolver = \"2\"\n{}",
            patch_table()
        ),
    )
    .unwrap();
    fs::write(
        root.join("crates/app/Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\ngpui = \"0.3\"\n",
    )
    .unwrap();

    let manifest = root.join("Cargo.toml");
    let out = run(init_cmd(
        &tmp.0,
        &["--manifest-path", manifest.to_str().unwrap(), "-p", "app"],
    ));
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}{}",
        text(&out.stdout),
        text(&out.stderr)
    );
    assert!(root.join("crates/app/benches/frame.rs").is_file());
    assert!(root.join(".github/workflows/bench.yml").is_file());
    assert!(!tmp.0.join(".github").exists());
}

#[test]
#[ignore = "network"]
fn init_workspace_inherited_gpui() {
    let tmp = Temp::new("inherit");
    let root = tmp.0.join("ws");
    fs::create_dir_all(root.join("crates/app/src")).unwrap();
    fs::write(root.join("crates/app/src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(
        root.join("Cargo.toml"),
        format!(
            "[workspace]\nmembers = [\"crates/app\"]\nresolver = \"2\"\n\n[workspace.dependencies]\ngpui = \"0.3\"\n{}",
            patch_table()
        ),
    )
    .unwrap();
    fs::write(
        root.join("crates/app/Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\ngpui.workspace = true\n",
    )
    .unwrap();

    let out = run(init_cmd(&root, &["-p", "app"]));
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}{}",
        text(&out.stdout),
        text(&out.stderr)
    );
    assert!(root.join("crates/app/benches/frame.rs").is_file());
}

#[test]
#[ignore = "network"]
fn init_keeps_workspace_inherited_dev_deps() {
    let tmp = Temp::new("keep");
    let root = tmp.0.join("ws");
    fs::create_dir_all(root.join("app/src")).unwrap();
    fs::write(root.join("app/src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(
        root.join("Cargo.toml"),
        format!(
            "[workspace]\nmembers = [\"app\"]\nresolver = \"2\"\n\n[workspace.dependencies]\ngpui = \"0.3\"\ngpui_platform = \"0.3\"\n{}",
            patch_table()
        ),
    )
    .unwrap();
    fs::write(
        root.join("app/Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\ngpui.workspace = true\n\n[dev-dependencies]\ngpui = { workspace = true, features = [\"test-support\"] }\n",
    )
    .unwrap();

    let out = run(init_cmd(&root, &["-p", "app"]));
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}{}",
        text(&out.stdout),
        text(&out.stderr)
    );
    let manifest = fs::read_to_string(root.join("app/Cargo.toml")).unwrap();
    let dev = manifest.split("[dev-dependencies]").nth(1).unwrap();
    let line = |name: &str| -> String {
        dev.lines()
            .find(|l| l.trim_start().starts_with(&format!("{name} ")))
            .unwrap_or_else(|| panic!("no {name} in {manifest}"))
            .to_string()
    };
    let gpui = line("gpui");
    assert!(gpui.contains("workspace = true"), "{gpui}");
    assert!(
        gpui.contains("bench-support") && gpui.contains("test-support"),
        "{gpui}"
    );
    let platform = line("gpui_platform");
    assert!(platform.contains("workspace = true"), "{platform}");
}
